//! Cursor automation mode as pure functions.
//!
//! In this mode a Cursor Automation owns the trigger of a stage. mw makes the trigger fire by
//! setting the run marker of the stage, and it sees the agent's writes only after they happened.
//! The decisions here are the ones that must hold whatever the project tool is: when the marker may be
//! set, that it is set once per attempt, which observed writes exceed `outputs`, and how a task
//! ends when they do or when the automation runs a stale prompt. See
//! `docs/specs/0004-providers.md#cursor-automation-mode`.

use crate::limits::Seconds;
use crate::outputs::{Policy, Rejected};
use crate::phase::Phase;
use crate::record::{Pause, TaskRecord};
use crate::stage::{StageTransitionError, fail_interrupted};
use crate::status::{Status, TaskEvent, next_status};
use crate::time::format_utc;
use millwright_config::outputs::{Decision, Kind, Proposal, Reason, decide};

/// The prefix of the run marker label.
pub const MARKER_PREFIX: &str = "mw:run:";

/// The failure reason of a stage whose automation runs a prompt that is not the one in the lock.
pub const STALE_REASON: &str = "automation-stale";

/// The run marker of an agent: the label that the automation's trigger watches.
#[must_use]
pub fn run_marker(agent: &str) -> String {
    format!("{MARKER_PREFIX}{agent}")
}

/// What the task record keeps in `run` for the stage when the marker was set for `attempt`.
#[must_use]
pub fn marker_note(attempt: u32) -> String {
    format!("run-marker:{attempt}")
}

/// What to do about the run marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkerStep {
    /// Set the marker now.
    Set,
    /// The marker was already set for this attempt. Do nothing, or the automation fires twice.
    AlreadySet,
    /// The gates have not passed, or the task is not running. Do not set the marker.
    Wait(String),
}

/// Whether the marker of the current stage may be set, given the record.
///
/// The marker is set only once the stage is in its `agent` phase, which the phase machine enters
/// after `approval.before` and `hooks.before` pass, and only while the task is running.
#[must_use]
pub fn marker_step(record: &TaskRecord) -> MarkerStep {
    if record.status != Status::Running {
        return MarkerStep::Wait(format!("the task is {}", record.status));
    }
    if record.phase != Some(Phase::Agent) {
        return MarkerStep::Wait("the gates of the stage have not passed".to_owned());
    }
    let noted = record
        .stages
        .get(&record.stage)
        .and_then(|stage| stage.run.as_deref());
    if noted == Some(marker_note(record.attempt).as_str()) {
        MarkerStep::AlreadySet
    } else {
        MarkerStep::Set
    }
}

/// The record after the marker was set: the stage notes it, so a retry of the job does not set it
/// again for the same attempt.
#[must_use]
pub fn note_marker(record: &TaskRecord, now: Seconds) -> TaskRecord {
    let mut updated = record.clone();
    let note = marker_note(updated.attempt);
    let label = run_marker(&updated.stage);
    updated.current_mut().run = Some(note);
    updated.log(&format_utc(now), &format!("run marker {label} set"), "");
    updated
}

/// Whether the task waits for the automation's result: running in the `agent` phase of its stage
/// with the marker set for this attempt.
#[must_use]
pub fn awaits_result(record: &TaskRecord) -> bool {
    record.status == Status::Running
        && record.phase == Some(Phase::Agent)
        && marker_step(record) == MarkerStep::AlreadySet
}

/// A write that the automation made, as found on the project tool after the fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// The output kind: `comment`, `open-pr`, `review`, or `add-labels`. Anything else, such as a
    /// push to a protected branch or a deleted label, is an excess by definition.
    pub kind: String,
    /// The labels of an `add-labels` write.
    pub labels: Vec<String>,
}

/// An observed write that `outputs` does not allow, and why.
pub type Excess = Rejected;

/// The observed writes that the file's `outputs` do not allow: kinds it does not declare, labels
/// outside the allowlist, and writes past `max`. Staged kinds count as allowed, because the
/// agent already made the write and there is nothing left to stage.
#[must_use]
pub fn audit(policy: &Policy, observed: &[Observed]) -> Vec<Excess> {
    let mut excess = Vec::new();
    let mut known = Vec::new();
    let mut proposals = Vec::new();
    for (index, write) in observed.iter().enumerate() {
        if let Some(kind) = Kind::from_name(&write.kind) {
            known.push(index);
            proposals.push(Proposal {
                kind,
                labels: write.labels.clone(),
            });
        } else {
            excess.push(Rejected {
                kind: write.kind.clone(),
                reason: "that is not an output kind".to_owned(),
            });
        }
    }
    for (decision, index) in decide(policy.rules(), &proposals).into_iter().zip(known) {
        if let Decision::Reject(reason) = decision {
            excess.push(Rejected {
                kind: observed[index].kind.clone(),
                reason: reason_text(&reason),
            });
        }
    }
    excess
}

fn reason_text(reason: &Reason) -> String {
    match reason {
        Reason::Undeclared => "the agent file does not declare this output".to_owned(),
        Reason::LabelNotAllowed(label) => format!("the label `{label}` is not in the allowlist"),
        Reason::OverMax => "the file's `max` for this output is used up".to_owned(),
    }
}

/// The pause for a task whose automation wrote more than `outputs` allows. A person with `write`
/// access looks at what it did, then resumes.
#[must_use]
pub fn excess_pause(excess: &[Excess]) -> Pause {
    let list = excess
        .iter()
        .map(|item| format!("{} ({})", item.kind, item.reason))
        .collect::<Vec<_>>()
        .join("; ");
    Pause {
        reason: format!("the automation wrote more than `outputs` allows: {list}"),
        resume_role: "write".to_owned(),
    }
}

/// The record of a task paused for excess writes.
///
/// # Errors
///
/// The task is not in a status that can be paused.
pub fn pause_for_excess(
    record: &TaskRecord,
    excess: &[Excess],
    now: Seconds,
) -> Result<TaskRecord, StageTransitionError> {
    let mut updated = record.clone();
    updated.status = next_status(Some(updated.status), TaskEvent::Pause)
        .map_err(|err| StageTransitionError::Status(err.to_string()))?;
    let pause = excess_pause(excess);
    updated.log(&format_utc(now), &pause.reason, "");
    updated.pause = Some(pause);
    Ok(updated)
}

/// The summary of a stage that failed because the automation runs a stale prompt.
#[must_use]
pub fn stale_summary(agent: &str, detail: &str) -> String {
    format!("{STALE_REASON}: the automation for `{agent}` {detail}")
}

/// The record of a stage that failed with reason `automation-stale`.
///
/// # Errors
///
/// The task is not in a status that can fail.
pub fn fail_stale(
    record: &TaskRecord,
    detail: &str,
    now: Seconds,
) -> Result<TaskRecord, StageTransitionError> {
    fail_interrupted(record, &stale_summary(&record.stage, detail), now)
}

#[cfg(test)]
mod tests;
