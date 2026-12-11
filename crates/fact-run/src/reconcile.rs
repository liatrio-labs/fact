//! What `fact reconcile` does about one task, as a pure function of the record and the clock
//! (`docs/specs/0005-state-and-reconcile.md`, "Reconcile").
//!
//! Reconcile holds no state. It reads each task, asks [`decide`], and writes the answer the same
//! way a signal does, so a job that died or an event that was dropped costs one reconcile
//! interval and nothing else.

use crate::limits::{RunLimits, Seconds, cooldown_over, timed_out};
use crate::phase::Phase;
use crate::record::{StageRecord, TaskRecord};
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

/// Where a provider says an agent run stands. It mirrors the adapters' `RunStatus`, which this
/// crate cannot name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Polled {
    /// The run is still working.
    Active,
    /// The run ended without an error. Its result is applied by the finish job of the stage.
    Finished,
    /// The run ended in an error, with the reason that the provider gave.
    Failed(String),
    /// Someone stopped the run at the provider.
    Cancelled,
}

/// The run of a task that reconcile can ask its provider about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollTarget<'a> {
    /// The stage whose agent file names the provider.
    pub stage: &'a str,
    /// The provider named in the agent file, as the stage record keeps it.
    pub provider: &'a str,
    /// The provider's id of the run.
    pub run: &'a str,
}

/// The run to ask about: only a task that is `running` in the agent phase, with a provider and a
/// run recorded for its stage. Any other task has nothing at a provider that can change its fate.
#[must_use]
pub fn pollable(record: &TaskRecord) -> Option<PollTarget<'_>> {
    if record.status != Status::Running || record.phase != Some(Phase::Agent) {
        return None;
    }
    let stage = record.stages.get(&record.stage)?;
    let provider = stage.provider.as_deref().filter(|name| !name.is_empty())?;
    let run = stage.run.as_deref().filter(|id| !id.is_empty())?;
    Some(PollTarget {
        stage: &record.stage,
        provider,
        run,
    })
}

/// What reconcile needs to know about one task.
#[derive(Debug, Clone, Copy)]
pub struct Seen<'a> {
    pub record: &'a TaskRecord,
    /// The limits of the task's current stage.
    pub limits: &'a RunLimits,
    /// Whether `max-items-in-flight` leaves room for one more task.
    pub room: bool,
    /// What the provider said about the run of [`pollable`], or `None` when the task has no such
    /// run, the provider cannot say, or nobody asked.
    pub polled: Option<&'a Polled>,
    pub now: Seconds,
}

/// What reconcile did to a task, for its report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A running stage passed its deadline; the task failed with the reason `timeout`.
    TimedOut,
    /// A running task had no run for too long; its stage job starts again.
    Restarted,
    /// A running task was started again too often, or its run ended and its result never
    /// arrived; the task failed with `interrupted`.
    Interrupted,
    /// The provider says the run ended in an error; the task failed with that reason.
    RunFailed,
    /// The provider says the run was stopped; the task failed with the reason `cancelled`.
    RunCancelled,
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
            Action::RunFailed => "run-failed",
            Action::RunCancelled => "run-cancelled",
            Action::Started => "started",
        }
    }
}

/// The answer for one task: nothing to do (`action` is `None`), or what to write.
#[derive(Debug, Clone, PartialEq)]
pub struct Reconciled {
    pub action: Option<Action>,
    pub decision: Decision,
    /// Ask the provider to stop the run before the decision is written, because the stage ran
    /// past its deadline and the run is still working.
    pub cancel_run: bool,
}

impl Reconciled {
    fn leave() -> Reconciled {
        Reconciled {
            action: None,
            decision: Decision::default(),
            cancel_run: false,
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
    let late = timed_out(deadline, seen.now);
    let name = &seen.record.stage;
    match seen.polled {
        Some(Polled::Failed(why)) => {
            return fail(
                seen,
                Action::RunFailed,
                "run_failed",
                &format!(
                    "The agent run of the stage `{name}` ended with an error: {}. A person with write access can run it again with `/fact retry`.",
                    brief(why)
                ),
            );
        }
        Some(Polled::Cancelled) => {
            return fail(
                seen,
                Action::RunCancelled,
                "cancelled",
                &format!(
                    "The agent run of the stage `{name}` was stopped at its provider, so the task failed. A person with write access can run it again with `/fact retry`."
                ),
            );
        }
        Some(Polled::Finished) if late => {
            return fail(
                seen,
                Action::Interrupted,
                "interrupted",
                &format!(
                    "The agent run of the stage `{name}` finished, but its result was never applied, and the stage is past its deadline. A person with write access can run it again with `/fact retry`."
                ),
            );
        }
        Some(Polled::Active) if late => {
            let mut done = timeout(seen, stage, true);
            done.cancel_run = true;
            return done;
        }
        Some(Polled::Finished | Polled::Active) => return Reconciled::leave(),
        None => {}
    }
    if late {
        return timeout(seen, stage, false);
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
                "The job of the stage `{}` did not start after {MAX_RESTARTS} tries, so the task failed. Check the workflow runs, then run it again with `/fact retry`.",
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
        cancel_run: false,
    }
}

fn timeout(seen: &Seen<'_>, stage: Option<&StageRecord>, stopping: bool) -> Reconciled {
    let late = stage
        .and_then(|stage| stage.deadline.clone())
        .unwrap_or_default();
    let what = if stopping {
        "fact asked the provider to stop the agent run, so the task failed"
    } else {
        "fact cannot tell whether the agent finished, so the task failed"
    };
    fail(
        seen,
        Action::TimedOut,
        "timeout",
        &format!(
            "The stage `{}` ran past its deadline ({late}). {what}. A person with write access can run it again with `/fact retry`.",
            seen.record.stage
        ),
    )
}

/// The first line of what a provider said, cut to a length that fits a comment.
fn brief(why: &str) -> String {
    const MOST: usize = 200;
    let line = why.lines().next().unwrap_or_default().trim();
    let mut shown: String = line.chars().take(MOST).collect();
    if line.chars().count() > MOST {
        shown.push_str("...");
    }
    shown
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
        cancel_run: false,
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
        cancel_run: false,
    }
}

#[cfg(test)]
mod tests;
