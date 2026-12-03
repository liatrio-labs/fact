//! What `mw reconcile` does about one task, as a pure function of the record and the clock
//! (`docs/specs/0005-state-and-reconcile.md`, "Reconcile").
//!
//! Reconcile holds no state. It reads each task, asks [`decide`], and writes the answer the same
//! way a signal does, so a job that died or an event that was dropped costs one reconcile
//! interval and nothing else.

use crate::limits::{RunLimits, Seconds, cooldown_over, timed_out};
use crate::phase::Phase;
use crate::record::TaskRecord;
use crate::signal::Decision;
use crate::status::{Status, TaskEvent, next_status};
use crate::time::{format_utc, parse_utc};

/// How long a running task may show no sign of its stage job before reconcile starts the job
/// again. A job that was just started has not recorded its run yet.
pub const STARTUP_GRACE: Seconds = 15 * 60;

/// How many times in a row reconcile starts a stage job again before it gives up and fails the
/// task with the reason `interrupted`.
pub const MAX_RESTARTS: usize = 2;

const RESTARTED: &str = "restarted";

/// What reconcile needs to know about one task.
#[derive(Debug, Clone, Copy)]
pub struct Seen<'a> {
    pub record: &'a TaskRecord,
    /// The limits of the task's current stage.
    pub limits: &'a RunLimits,
    /// Whether `max-items-in-flight` leaves room for one more task.
    pub room: bool,
    pub now: Seconds,
}

/// What reconcile did to a task, for its report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A running stage passed its deadline; the task failed with the reason `timeout`.
    TimedOut,
    /// A running task had no run for too long; its stage job starts again.
    Restarted,
    /// A running task was started again too often; the task failed with `interrupted`.
    Interrupted,
    /// A queued task has room and its cooldown is over; it starts.
    Started,
}

impl Action {
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Action::TimedOut => "timed-out",
            Action::Restarted => "restarted",
            Action::Interrupted => "interrupted",
            Action::Started => "started",
        }
    }
}

/// The answer for one task: nothing to do (`action` is `None`), or what to write.
#[derive(Debug, Clone, PartialEq)]
pub struct Reconciled {
    pub action: Option<Action>,
    pub decision: Decision,
}

impl Reconciled {
    fn leave() -> Reconciled {
        Reconciled {
            action: None,
            decision: Decision::default(),
        }
    }
}

/// Decides what to do about one task. A task that is not `running` or `queued` is left alone:
/// the others wait for a person.
#[must_use]
pub fn decide(seen: &Seen<'_>) -> Reconciled {
    match seen.record.status {
        Status::Running => running(seen),
        Status::Queued => queued(seen),
        _ => Reconciled::leave(),
    }
}

fn running(seen: &Seen<'_>) -> Reconciled {
    let stage = seen.record.stages.get(&seen.record.stage);
    // The deadline limits the agent phase. After a retry, a resume, or the end of the agent, the
    // stage record may still hold the deadline of an earlier run.
    let deadline = stage
        .filter(|_| seen.record.phase == Some(Phase::Agent))
        .and_then(|stage| stage.deadline.as_deref())
        .and_then(parse_utc);
    if timed_out(deadline, seen.now) {
        let late = stage
            .and_then(|stage| stage.deadline.clone())
            .unwrap_or_default();
        return fail(
            seen,
            Action::TimedOut,
            "timeout",
            &format!(
                "The stage `{}` ran past its deadline ({late}). mw cannot tell whether the agent finished, so the task failed. A person with write access can run it again with `/mw retry`.",
                seen.record.stage
            ),
        );
    }
    if stage.is_some_and(|stage| stage.started_at.is_some()) {
        return Reconciled::leave();
    }
    let quiet_since = seen
        .record
        .events
        .last()
        .and_then(|entry| parse_utc(&entry.0))
        .unwrap_or(0);
    if seen.now.saturating_sub(quiet_since) < STARTUP_GRACE {
        return Reconciled::leave();
    }
    let restarts = seen
        .record
        .events
        .iter()
        .rev()
        .take_while(|entry| entry.1 == RESTARTED)
        .count();
    if restarts >= MAX_RESTARTS {
        return fail(
            seen,
            Action::Interrupted,
            "interrupted",
            &format!(
                "The job of the stage `{}` did not start after {MAX_RESTARTS} tries, so the task failed. Check the workflow runs, then run it again with `/mw retry`.",
                seen.record.stage
            ),
        );
    }
    let mut record = seen.record.clone();
    record.log(&format_utc(seen.now), RESTARTED, "");
    Reconciled {
        action: Some(Action::Restarted),
        decision: Decision {
            record: Some(record),
            retrigger: true,
            ..Decision::default()
        },
    }
}

fn fail(seen: &Seen<'_>, action: Action, reason: &str, reply: &str) -> Reconciled {
    let Ok(status) = next_status(Some(seen.record.status), TaskEvent::Failed) else {
        return Reconciled::leave();
    };
    let at = format_utc(seen.now);
    let mut record = seen.record.clone();
    record.status = status;
    record.current_mut().last_run_ended_at = Some(at.clone());
    record.log(&at, reason, "");
    Reconciled {
        action: Some(action),
        decision: Decision {
            record: Some(record),
            replies: vec![reply.to_owned()],
            ..Decision::default()
        },
    }
}

fn queued(seen: &Seen<'_>) -> Reconciled {
    let ended = seen
        .record
        .stages
        .get(&seen.record.stage)
        .and_then(|stage| stage.last_run_ended_at.as_deref())
        .and_then(parse_utc);
    if !seen.room || !cooldown_over(ended, seen.limits, seen.now) {
        return Reconciled::leave();
    }
    let Ok(status) = next_status(Some(Status::Queued), TaskEvent::CapacityFreed) else {
        return Reconciled::leave();
    };
    let mut record = seen.record.clone();
    record.status = status;
    record.log(&format_utc(seen.now), "started", "");
    Reconciled {
        action: Some(Action::Started),
        decision: Decision {
            record: Some(record),
            retrigger: true,
            ..Decision::default()
        },
    }
}

#[cfg(test)]
mod tests;
