//! Agent files and `_factory.md`: discovery, the frontmatter splitter, parsing, and the
//! validation layers that check them (`docs/specs/0002-agent-files.md`).
//!
//! Checks are pure functions over a list of [`SourceFile`]s. [`discover`] is the only module
//! that reads the file system.

pub mod agent;
pub mod capability;
pub mod discover;
pub mod factory;
pub mod frontmatter;
pub mod grammar;
pub mod graph;
pub mod identity;
pub mod inherit;
pub mod keys;
pub mod layers;
pub mod lint;
pub mod lock;
pub mod node;
pub mod ofs;
pub mod outputs;
pub mod parse;
pub mod plan;
pub mod policy;
pub mod prompt;
pub mod references;
pub mod schema;
mod semantics;
pub mod shape;
pub mod source;
pub mod targets;
pub mod trigger;

pub use layers::{Report, Resolved, SourceFile, resolve, resolve_with, validate};
