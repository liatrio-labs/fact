//! The run-time state machines of millwright, as pure functions.
//!
//! A task has a [`Status`]; within a stage it has a [`Phase`]. Both machines are defined by the
//! diagrams in `docs/specs/0005-state-and-reconcile.md` (Task state machine, Stage phases), and
//! `tests/spec.rs` checks that the code and the diagrams agree. Nothing here reads or writes a
//! tracker: the stage runner (slice 24) reads the current state, asks these functions what is
//! legal, and writes the result.

pub mod limits;
pub mod phase;
pub mod status;

pub use limits::{
    Breach, FactoryLimits, FactoryUsage, Intake, LimitError, LimitTexts, RunLimits, Seconds, Stop,
    Usage, admit_run, breach, cooldown_over, cooldown_remaining, deadline, intake, timed_out,
};
pub use phase::{Outcome, Phase, PhaseEvent, PhaseStep, UnexpectedPhaseEvent, step};
pub use status::{IllegalTransition, Status, TaskEvent, next_status};
