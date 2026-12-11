//! The task status machine.

use std::fmt;

/// Where a task is in its life. The adapter maps these to its system (GitHub: status labels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Status {
    Queued,
    Running,
    Waiting,
    Failed,
    Paused,
    Done,
    Closed,
}

impl Status {
    pub const ALL: [Status; 7] = [
        Status::Queued,
        Status::Running,
        Status::Waiting,
        Status::Failed,
        Status::Paused,
        Status::Done,
        Status::Closed,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Failed => "failed",
            Status::Paused => "paused",
            Status::Done => "done",
            Status::Closed => "closed",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Status> {
        Status::ALL
            .into_iter()
            .find(|status| status.as_str() == text)
    }

    /// A finished task never moves again.
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Status::Done | Status::Closed)
    }
}

impl serde::Serialize for Status {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for Status {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Status::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("`{text}` is not a status")))
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What happened to a task. Each event is legal from some statuses only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskEvent {
    /// Someone permitted started the task; `at_capacity` is `max-items-in-flight` reached.
    Intake { at_capacity: bool },
    /// Capacity freed up for a queued task (reconcile or a signal).
    CapacityFreed,
    /// The next stage's cooldown is not over.
    CooldownPending,
    /// An outcome triggered the next agent file.
    OutcomeTriggers,
    /// An approval gate was reached, or the agent returned `needs-info`.
    GateReached,
    /// Approved, or a trusted reply to `needs-info`.
    Approved,
    /// Rejected; `triggers_file` is whether an agent file is triggered by `rejected`.
    Rejected { triggers_file: bool },
    /// Failure, timeout, loop limit, budget, or a failed hook; also, from `waiting`, changes
    /// requested at `approval.after` when no file is triggered by them (`unhandled-changes`).
    Failed,
    /// `/fact retry` or `fact retry`.
    Retry,
    /// A person pauses the task.
    Pause,
    /// A person resumes the task; the current phase restarts.
    Resume,
    /// Outcome `done`, or approval after given; `triggers_file` is whether a file is triggered by it.
    Completed { triggers_file: bool },
    /// `/fact cancel` on a failed task.
    Cancel,
}

impl TaskEvent {
    /// One of each event with each flag, for tests and tooling that walk the machine.
    pub const ALL: [TaskEvent; 16] = [
        TaskEvent::Intake { at_capacity: false },
        TaskEvent::Intake { at_capacity: true },
        TaskEvent::CapacityFreed,
        TaskEvent::CooldownPending,
        TaskEvent::OutcomeTriggers,
        TaskEvent::GateReached,
        TaskEvent::Approved,
        TaskEvent::Rejected {
            triggers_file: false,
        },
        TaskEvent::Rejected {
            triggers_file: true,
        },
        TaskEvent::Failed,
        TaskEvent::Retry,
        TaskEvent::Pause,
        TaskEvent::Resume,
        TaskEvent::Completed {
            triggers_file: false,
        },
        TaskEvent::Completed {
            triggers_file: true,
        },
        TaskEvent::Cancel,
    ];
}

/// An event that the task's current status does not allow. Callers log it and write nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IllegalTransition {
    pub from: Option<Status>,
    pub event: TaskEvent,
}

impl fmt::Display for IllegalTransition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.from {
            Some(status) => write!(
                f,
                "{:?} is not legal for a task that is {status}",
                self.event
            ),
            None => write!(f, "{:?} is not legal before intake", self.event),
        }
    }
}

impl std::error::Error for IllegalTransition {}

/// The status after `event`, from `current` (`None` before intake).
// One arm per edge of the diagram, so the table reads like it; equal results stay separate.
#[allow(clippy::match_same_arms)]
pub fn next_status(current: Option<Status>, event: TaskEvent) -> Result<Status, IllegalTransition> {
    use Status::{Closed, Done, Failed, Paused, Queued, Running, Waiting};
    use TaskEvent as E;

    let next = match (current, event) {
        (None, E::Intake { at_capacity: true }) => Queued,
        (None, E::Intake { at_capacity: false }) => Running,
        (Some(Queued), E::CapacityFreed) => Running,
        (Some(Running), E::CooldownPending) => Queued,
        (Some(Running), E::OutcomeTriggers) => Running,
        (Some(Running), E::GateReached) => Waiting,
        (Some(Waiting), E::Approved) => Running,
        (
            Some(Waiting),
            E::Rejected {
                triggers_file: false,
            },
        ) => Closed,
        (
            Some(Waiting),
            E::Rejected {
                triggers_file: true,
            },
        ) => Running,
        (Some(Running | Waiting), E::Failed) => Failed,
        (Some(Failed), E::Retry) => Running,
        (Some(Running | Waiting), E::Pause) => Paused,
        (Some(Paused), E::Resume) => Running,
        (
            Some(Running | Waiting),
            E::Completed {
                triggers_file: false,
            },
        ) => Done,
        (
            Some(Running | Waiting),
            E::Completed {
                triggers_file: true,
            },
        ) => Running,
        (Some(Failed), E::Cancel) => Closed,
        _ => {
            return Err(IllegalTransition {
                from: current,
                event,
            });
        }
    };
    Ok(next)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn any_event() -> impl Strategy<Value = TaskEvent> {
        prop::sample::select(TaskEvent::ALL.to_vec())
    }

    #[test]
    fn names_round_trip() {
        for status in Status::ALL {
            assert_eq!(Status::parse(status.as_str()), Some(status));
        }
        assert_eq!(Status::parse("RUNNING"), None);
    }

    #[test]
    fn a_finished_task_never_moves() {
        for status in [Status::Done, Status::Closed] {
            for event in TaskEvent::ALL {
                assert!(
                    next_status(Some(status), event).is_err(),
                    "{status} accepted {event:?}"
                );
            }
        }
    }

    #[test]
    fn intake_is_the_only_way_in() {
        for event in TaskEvent::ALL {
            let allowed = next_status(None, event).is_ok();
            assert_eq!(
                allowed,
                matches!(event, TaskEvent::Intake { .. }),
                "{event:?}"
            );
        }
    }

    #[test]
    fn changes_requested_with_no_handler_fail_a_waiting_task() {
        assert_eq!(
            next_status(Some(Status::Waiting), TaskEvent::Failed),
            Ok(Status::Failed)
        );
    }

    #[test]
    fn a_failed_task_leaves_only_by_retry_or_cancel() {
        for event in TaskEvent::ALL {
            let allowed = next_status(Some(Status::Failed), event).is_ok();
            assert_eq!(
                allowed,
                matches!(event, TaskEvent::Retry | TaskEvent::Cancel),
                "{event:?}"
            );
        }
    }

    proptest! {
        #[test]
        fn terminal_states_stay_terminal(events in prop::collection::vec(any_event(), 0..40)) {
            let mut current = None;
            let mut finished = false;
            for event in events {
                if let Ok(next) = next_status(current, event) {
                    prop_assert!(!finished, "moved after finishing");
                    finished = next.is_terminal();
                    current = Some(next);
                }
            }
        }

        #[test]
        fn an_illegal_event_changes_nothing(
            events in prop::collection::vec(any_event(), 0..40),
            probe in any_event(),
        ) {
            let mut current = None;
            for event in events {
                if let Ok(next) = next_status(current, event) {
                    current = Some(next);
                }
            }
            if let Err(error) = next_status(current, probe) {
                prop_assert_eq!(error.from, current);
                prop_assert_eq!(error.event, probe);
            }
        }
    }
}
