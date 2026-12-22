//! The run-time state machines of fact, as pure functions.
//!
//! A task has a [`Status`]; within a stage it has a [`Phase`]. Both machines are defined by the
//! diagrams in `docs/specs/0005-state-and-reconcile.md` (Task state machine, Stage phases), and
//! `tests/spec.rs` checks that the code and the diagrams agree. Nothing here reads or writes a
//! project tool: the stage runner (slice 24) reads the current state, asks these functions what is
//! legal, and writes the result.

pub mod automation;
pub mod comment;
pub mod finish;
pub mod guard;
pub mod limits;
pub mod outputs;
pub mod phase;
pub mod reconcile;
pub mod record;
pub mod signal;
pub mod stage;
pub mod status;
pub mod time;

pub use limits::{
    Breach, FactoryLimits, FactoryUsage, Intake, LimitError, LimitTexts, RunLimits, Seconds, Stop,
    Usage, admit_run, breach, cooldown_over, cooldown_remaining, deadline, intake, timed_out,
};
pub use phase::{Outcome, Phase, PhaseEvent, PhaseStep, UnexpectedPhaseEvent, step};
pub use record::{Approval, LogEntry, Pause, StageRecord, TaskRecord, WriteRecord};
pub use signal::{
    Command, Context, Decision, Gate, Incoming, Permission, Person, Review, Target, WaitFor, decide,
};
pub use status::{IllegalTransition, Status, TaskEvent, next_status};
