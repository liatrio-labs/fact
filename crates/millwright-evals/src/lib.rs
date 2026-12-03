//! Evaluation harness for millwright prompts and agent stages
//! (`docs/specs/0009-testing-and-evals.md`).
//!
//! Renders stage prompts with [`millwright_config::prompt`], runs stages against scratch
//! repositories through neutral [`AgentRunner`] and [`Judge`] traits, checks deterministic
//! rules (`outputs`, `limits`, patch application + fixture tests, prompt injection safety),
//! enforces per-stage judge thresholds, and tracks JSON baselines for regression detection.

pub mod checks;
pub mod corpus;
pub mod error;
pub mod harness;
pub mod report;
pub mod runner;

pub use checks::{CheckOutcome, DeterministicChecks};
pub use corpus::{Corpus, EvalTask, JudgeConfig, Suite, TaskKind, fixture_digest};
pub use error::EvalError;
pub use harness::{EvalOptions, run};
pub use report::{Baseline, BaselineComparison, EvalReport, Regression, StageReport};
pub use runner::{
    AgentRunResult, AgentRunner, Judge, JudgeRequest, JudgeVerdict, ProposedWrite,
    RecordedAgentRunner, RecordedJudge, RunUsage, StageRequest,
};
