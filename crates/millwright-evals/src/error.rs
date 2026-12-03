//! Error types for the eval harness.

use std::path::PathBuf;

use thiserror::Error;

/// Failures loading a corpus, running checks, judging results, or comparing baselines.
#[derive(Debug, Error)]
pub enum EvalError {
    /// Reading or writing an eval file or scratch repository failed.
    #[error("cannot access `{}`: {source}", path.display())]
    Io {
        /// Affected path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// Parsing a corpus manifest, task definition, recorded result, or baseline failed.
    #[error("invalid eval file `{}`: {message}", path.display())]
    Parse {
        /// File that failed to parse.
        path: PathBuf,
        /// Parse error detail.
        message: String,
    },
    /// Corpus validation failed (for example invalid factory directory or fixture digest mismatch).
    #[error("invalid eval corpus: {0}")]
    InvalidCorpus(String),
    /// Rendering an agent prompt template failed.
    #[error("prompt render failed for task `{task_id}`: {source}")]
    Prompt {
        /// Task identifier.
        task_id: String,
        /// Underlying render failure.
        source: millwright_config::prompt::PromptError,
    },
    /// Resolving agent limits failed.
    #[error("invalid limits for stage `{stage}`: {source}")]
    Limits {
        /// Stage identifier.
        stage: String,
        /// Underlying limit parse error.
        source: millwright_run::limits::LimitError,
    },
    /// Running the agent or judge failed.
    #[error("execution error: {0}")]
    Execution(String),
}
