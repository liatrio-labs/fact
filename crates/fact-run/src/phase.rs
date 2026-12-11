//! The stage phase machine.

use std::fmt;

/// Where a stage is. The task record stores it so a stage can span several jobs and survive
/// restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Phase {
    ApprovalBefore,
    HooksBefore,
    Agent,
    Outputs,
    HooksAfter,
    ApprovalAfter,
}

impl Phase {
    pub const ALL: [Phase; 6] = [
        Phase::ApprovalBefore,
        Phase::HooksBefore,
        Phase::Agent,
        Phase::Outputs,
        Phase::HooksAfter,
        Phase::ApprovalAfter,
    ];

    /// The name the task record stores.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::ApprovalBefore => "approval.before",
            Phase::HooksBefore => "hooks.before",
            Phase::Agent => "agent",
            Phase::Outputs => "outputs",
            Phase::HooksAfter => "hooks.after",
            Phase::ApprovalAfter => "approval.after",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Phase> {
        Phase::ALL.into_iter().find(|phase| phase.as_str() == text)
    }

    /// The first phase of a stage.
    #[must_use]
    pub fn start(approval_before: bool) -> Phase {
        if approval_before {
            Phase::ApprovalBefore
        } else {
            Phase::HooksBefore
        }
    }

    /// A waiting phase holds no job: the signal job records the awaited event and re-triggers
    /// the stage.
    #[must_use]
    pub fn waits(self) -> bool {
        matches!(self, Phase::ApprovalBefore | Phase::ApprovalAfter)
    }

    /// Whether the phase may write to the project tool (asking approvers, setting the status, hook
    /// actions, applying outputs). Only the agent phase may not, and it never shares a job with a
    /// phase that does, so the agent never holds a write token.
    #[must_use]
    pub fn writes(self) -> bool {
        self != Phase::Agent
    }
}

impl serde::Serialize for Phase {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for Phase {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Phase::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("`{text}` is not a phase")))
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a stage ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    Rejected,
    Failed,
    /// The agent's own outcome, which the stage's triggers then route.
    Agent,
    Done,
    ChangesRequested,
}

/// What happened within a phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhaseEvent {
    Approved,
    Rejected,
    ChangesRequested,
    /// All hooks passed; `cooldown_over` is whether the agent's cooldown has passed.
    HooksPassed {
        cooldown_over: bool,
    },
    HookFailed,
    /// The agent's result was recorded.
    AgentFinished,
    /// A limit (timeout, turns, budget, loops) ended the agent.
    LimitHit,
    /// The allowed writes were applied and the staged ones recorded.
    WritesApplied,
    /// The after hooks ran; `approval_after` is whether the result is success-like and the
    /// stage sets `approval.after`.
    AfterHooksDone {
        approval_after: bool,
    },
}

impl PhaseEvent {
    pub const ALL: [PhaseEvent; 11] = [
        PhaseEvent::Approved,
        PhaseEvent::Rejected,
        PhaseEvent::ChangesRequested,
        PhaseEvent::HooksPassed {
            cooldown_over: true,
        },
        PhaseEvent::HooksPassed {
            cooldown_over: false,
        },
        PhaseEvent::HookFailed,
        PhaseEvent::AgentFinished,
        PhaseEvent::LimitHit,
        PhaseEvent::WritesApplied,
        PhaseEvent::AfterHooksDone {
            approval_after: true,
        },
        PhaseEvent::AfterHooksDone {
            approval_after: false,
        },
    ];
}

/// What the stage does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhaseStep {
    Enter(Phase),
    /// Stay in the phase and queue the task until the cooldown is over (status `queued`).
    Defer,
    Finish(Outcome),
}

/// An event that the current phase does not expect. Callers log it and write nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnexpectedPhaseEvent {
    pub phase: Phase,
    pub event: PhaseEvent,
}

impl fmt::Display for UnexpectedPhaseEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not expected in phase {}",
            self.event, self.phase
        )
    }
}

impl std::error::Error for UnexpectedPhaseEvent {}

/// The next step after `event` in `phase`.
// One arm per edge of the diagram, so the table reads like it; equal results stay separate.
#[allow(clippy::match_same_arms)]
pub fn step(phase: Phase, event: PhaseEvent) -> Result<PhaseStep, UnexpectedPhaseEvent> {
    use PhaseEvent as E;
    use PhaseStep::{Defer, Enter, Finish};

    let next = match (phase, event) {
        (Phase::ApprovalBefore, E::Approved) => Enter(Phase::HooksBefore),
        (Phase::ApprovalBefore, E::Rejected) => Finish(Outcome::Rejected),
        (
            Phase::HooksBefore,
            E::HooksPassed {
                cooldown_over: true,
            },
        ) => Enter(Phase::Agent),
        (
            Phase::HooksBefore,
            E::HooksPassed {
                cooldown_over: false,
            },
        ) => Defer,
        (Phase::HooksBefore, E::HookFailed) => Finish(Outcome::Failed),
        (Phase::Agent, E::AgentFinished) => Enter(Phase::Outputs),
        (Phase::Agent, E::LimitHit) => Finish(Outcome::Failed),
        (Phase::Outputs, E::WritesApplied) => Enter(Phase::HooksAfter),
        (
            Phase::HooksAfter,
            E::AfterHooksDone {
                approval_after: true,
            },
        ) => Enter(Phase::ApprovalAfter),
        (
            Phase::HooksAfter,
            E::AfterHooksDone {
                approval_after: false,
            },
        ) => Finish(Outcome::Agent),
        (Phase::ApprovalAfter, E::Approved) => Finish(Outcome::Done),
        (Phase::ApprovalAfter, E::Rejected) => Finish(Outcome::Rejected),
        (Phase::ApprovalAfter, E::ChangesRequested) => Finish(Outcome::ChangesRequested),
        _ => return Err(UnexpectedPhaseEvent { phase, event }),
    };
    Ok(next)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn any_event() -> impl Strategy<Value = PhaseEvent> {
        prop::sample::select(PhaseEvent::ALL.to_vec())
    }

    #[test]
    fn names_round_trip() {
        for phase in Phase::ALL {
            assert_eq!(Phase::parse(phase.as_str()), Some(phase));
        }
        assert_eq!(Phase::parse("hooks_before"), None);
    }

    #[test]
    fn a_stage_starts_at_its_first_gate_or_its_hooks() {
        assert_eq!(Phase::start(true), Phase::ApprovalBefore);
        assert_eq!(Phase::start(false), Phase::HooksBefore);
    }

    #[test]
    fn only_the_agent_phase_cannot_write() {
        let cannot: Vec<Phase> = Phase::ALL
            .into_iter()
            .filter(|phase| !phase.writes())
            .collect();
        assert_eq!(cannot, vec![Phase::Agent]);
        assert!(Phase::ApprovalBefore.waits() && Phase::ApprovalAfter.waits());
        assert!(Phase::ApprovalBefore.writes() && Phase::ApprovalAfter.writes());
    }

    #[test]
    fn the_happy_path_walks_every_phase_in_order() {
        let events = [
            PhaseEvent::Approved,
            PhaseEvent::HooksPassed {
                cooldown_over: true,
            },
            PhaseEvent::AgentFinished,
            PhaseEvent::WritesApplied,
            PhaseEvent::AfterHooksDone {
                approval_after: true,
            },
            PhaseEvent::Approved,
        ];
        let mut phase = Phase::start(true);
        let mut seen = vec![phase];
        let mut outcome = None;
        for event in events {
            match step(phase, event) {
                Ok(PhaseStep::Enter(next)) => {
                    phase = next;
                    seen.push(next);
                }
                Ok(PhaseStep::Finish(done)) => outcome = Some(done),
                other => assert!(other.is_ok(), "{other:?}"),
            }
        }
        assert_eq!(seen, Phase::ALL.to_vec());
        assert_eq!(outcome, Some(Outcome::Done));
    }

    #[test]
    fn a_cooldown_defers_without_leaving_the_phase() {
        let deferred = step(
            Phase::HooksBefore,
            PhaseEvent::HooksPassed {
                cooldown_over: false,
            },
        );
        assert_eq!(deferred, Ok(PhaseStep::Defer));
    }

    proptest! {
        #[test]
        fn phases_only_move_forward_and_stages_end(
            approval_before in any::<bool>(),
            events in prop::collection::vec(any_event(), 0..60),
        ) {
            let mut phase = Phase::start(approval_before);
            for event in events {
                match step(phase, event) {
                    Ok(PhaseStep::Enter(next)) => {
                        prop_assert!(next > phase, "{phase} went back to {next}");
                        phase = next;
                    }
                    Ok(PhaseStep::Defer) => {
                        prop_assert_eq!(phase, Phase::HooksBefore);
                    }
                    Ok(PhaseStep::Finish(_)) => {
                        // A finished stage is not stepped again; the next stage starts a new walk.
                        break;
                    }
                    Err(_) => {}
                }
            }
        }

        #[test]
        fn only_the_gates_and_the_agent_result_end_a_stage_well(event in any_event()) {
            for phase in Phase::ALL {
                if let Ok(PhaseStep::Finish(Outcome::Failed)) = step(phase, event) {
                    prop_assert!(matches!(event, PhaseEvent::HookFailed | PhaseEvent::LimitHit));
                }
            }
        }
    }
}
