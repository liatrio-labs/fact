//! The org policy (`docs/specs/0008-guardrails.md`): the file format, the values that rules
//! test, and the evaluation. Everything here is pure. Finding and fetching the file happens in
//! the CLI.

pub mod date;
pub mod evaluate;
pub mod facts;
pub mod model;
pub mod parse;
pub mod repo;
pub mod schema;

pub use date::Date;
pub use evaluate::{Context, Evaluation, evaluate};
pub use facts::Facts;
pub use model::{Policy, Waiver};
pub use parse::parse;
pub use repo::{RepoGlob, RepoName};
pub use semver::Version;
