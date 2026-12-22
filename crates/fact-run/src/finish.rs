//! Durable evidence for the interval between applying outputs and saving the next stage.
use crate::limits::Seconds;
use crate::reconcile::Polled;
use crate::{Phase, Status, TaskRecord};
use serde::{Deserialize, Serialize};

pub const UNKNOWN_LIMIT: Seconds = 30 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishAttempt {
    pub stage: String,
    pub attempt: u32,
    pub owner: String,
    pub point: Checkpoint,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown_since: Option<Seconds>,
    /// A replacement job has been requested, but has not yet taken ownership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_at: Option<Seconds>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Checkpoint {
    Outputs,
    NextHook(usize),
    ApplyingHook(usize),
}

impl FinishAttempt {
    #[must_use]
    pub fn start(record: &TaskRecord, owner: String) -> Self {
        Self {
            stage: record.stage.clone(),
            attempt: record.attempt,
            owner,
            point: Checkpoint::Outputs,
            unknown_since: None,
            requested_at: None,
        }
    }

    #[must_use]
    pub fn matches(&self, record: &TaskRecord) -> bool {
        self.stage == record.stage
            && self.attempt == record.attempt
            && self.attempt > 0
            && matches!(
                (record.phase, self.point),
                (Some(Phase::Outputs), Checkpoint::Outputs)
                    | (
                        Some(Phase::HooksAfter),
                        Checkpoint::NextHook(_) | Checkpoint::ApplyingHook(_)
                    )
            )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Leave,
    Observe(Option<Seconds>),
    Resume,
    Hold(&'static str),
}

pub const MISSING_OWNER: &str = "The finish has no reliable owner or attempt. Inspect the task and its writes before continuing.";
pub const OUTPUT_UNKNOWN: &str = "The output job stopped before saving its writes. Inspect the destination for changes before retrying.";
pub const HOOK_UNKNOWN: &str =
    "An after-hook may already have run. Inspect the hook and its destination before retrying.";
pub const OWNER_UNKNOWN: &str = "The finish job has been unconfirmed for 30 minutes. Inspect its status and writes before continuing.";

/// The agent's deadline and provider cannot tell whether the separate finish job is still alive.
#[must_use]
pub fn observe(record: &TaskRecord, owner: Option<&Polled>, safe: bool, now: Seconds) -> Recovery {
    if record.status != Status::Running
        || !matches!(record.phase, Some(Phase::Outputs | Phase::HooksAfter))
    {
        return Recovery::Leave;
    }
    let Some(attempt) = record
        .finish
        .as_ref()
        .filter(|f| f.matches(record) && !f.owner.is_empty())
    else {
        return Recovery::Hold(MISSING_OWNER);
    };
    if let Some(at) = attempt.requested_at {
        return if now.saturating_sub(at) >= UNKNOWN_LIMIT {
            Recovery::Hold(OWNER_UNKNOWN)
        } else {
            Recovery::Leave
        };
    }
    match owner {
        Some(Polled::Active) if attempt.unknown_since.is_some() => Recovery::Observe(None),
        Some(Polled::Active) => Recovery::Leave,
        None => match attempt.unknown_since {
            None => Recovery::Observe(Some(now)),
            Some(at) if now.saturating_sub(at) >= UNKNOWN_LIMIT => Recovery::Hold(OWNER_UNKNOWN),
            Some(_) => Recovery::Leave,
        },
        Some(Polled::Finished | Polled::Cancelled | Polled::Failed(_)) => match attempt.point {
            Checkpoint::Outputs => Recovery::Hold(OUTPUT_UNKNOWN),
            _ if safe => Recovery::Resume,
            _ => Recovery::Hold(HOOK_UNKNOWN),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> TaskRecord {
        let mut record = TaskRecord::new("acme", "7", "review");
        record.phase = Some(Phase::Outputs);
        record.finish = Some(FinishAttempt::start(&record, "45".to_owned()));
        record
    }

    #[test]
    fn uncertainty_survives_restart_but_an_active_observation_resets_it() {
        let mut r = active();
        assert_eq!(observe(&r, None, false, 100), Recovery::Observe(Some(100)));
        r.finish.as_mut().unwrap().unknown_since = Some(100);
        let saved = serde_json::to_vec(&r).unwrap();
        let mut r: TaskRecord = serde_json::from_slice(&saved).unwrap();
        assert_eq!(observe(&r, None, false, 1899), Recovery::Leave);
        assert_eq!(
            observe(&r, None, false, 1900),
            Recovery::Hold(OWNER_UNKNOWN)
        );
        assert_eq!(
            observe(&r, Some(&Polled::Active), false, 1300),
            Recovery::Observe(None)
        );
        r.finish.as_mut().unwrap().unknown_since = None;
        assert_eq!(
            observe(&r, None, false, 1600),
            Recovery::Observe(Some(1600))
        );
        r.finish.as_mut().unwrap().unknown_since = Some(1600);
        assert_eq!(observe(&r, None, false, 1900), Recovery::Leave);
        assert_eq!(
            observe(&r, None, false, 3400),
            Recovery::Hold(OWNER_UNKNOWN)
        );
    }

    #[test]
    fn recovery_requires_saved_outputs_a_safe_step_and_a_matching_attempt() {
        let mut r = active();
        let lost = Some(&Polled::Cancelled);
        assert_eq!(observe(&r, lost, true, 100), Recovery::Hold(OUTPUT_UNKNOWN));
        r.phase = Some(Phase::HooksAfter);
        r.finish.as_mut().unwrap().point = Checkpoint::ApplyingHook(2);
        assert_eq!(observe(&r, lost, false, 100), Recovery::Hold(HOOK_UNKNOWN));
        assert_eq!(observe(&r, lost, true, 100), Recovery::Resume);
        r.finish.as_mut().unwrap().requested_at = Some(100);
        assert_eq!(observe(&r, lost, true, 101), Recovery::Leave);
        r.attempt += 1;
        assert_eq!(observe(&r, lost, true, 103), Recovery::Hold(MISSING_OWNER));
        r.status = Status::Paused;
        assert_eq!(observe(&r, lost, true, 2000), Recovery::Leave);
    }
}
