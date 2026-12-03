//! Neutral traits and types for executing stages and scoring outputs with a judge.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use millwright_config::outputs::Rule;
use millwright_run::limits::RunLimits;
use serde::{Deserialize, Serialize};

use crate::corpus::{TaskKind, read_text};
use crate::error::EvalError;

/// Inputs supplied to an [`AgentRunner`] for one eval task.
#[derive(Debug, Clone)]
pub struct StageRequest {
    /// Eval task identifier.
    pub task_id: String,
    /// Stage id (`planner`, `coder`, `reviewer`).
    pub stage: String,
    /// Task archetype.
    pub task_kind: TaskKind,
    /// Prompt rendered by `millwright_config::prompt::render`.
    pub rendered_prompt: String,
    /// Runner-owned git worktree initialized from the pinned fixture. The runner may edit it.
    /// The harness applies the returned patch to a separate pristine copy.
    pub scratch_dir: PathBuf,
    /// Effective stage run limits.
    pub limits: RunLimits,
    /// Effective stage `outputs` allowlist.
    pub allowed_outputs: Vec<Rule>,
}

/// A proposed write returned by an agent run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedWrite {
    /// Output kind (`comment`, `open-pr`, `review`, `add-labels`).
    pub kind: String,
    /// Optional title (for `open-pr`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Text body of comment/review/PR description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Labels proposed for `add-labels` or `open-pr`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Review verdict (`approve`, `request-changes`, `comment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Target branch for `open-pr`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// Resource usage reported by an agent run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunUsage {
    /// Elapsed wall-clock time in milliseconds.
    pub elapsed_ms: u64,
    /// Reported agent turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    /// Reported spend in US cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_cents: Option<u64>,
}

/// Structured output returned by running one stage on one eval task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRunResult {
    /// Whether the raw response parsed as a valid stage result document.
    #[serde(default = "default_true")]
    pub valid_schema: bool,
    /// Outcome (`done`, `needs-info`, `changes-requested`, etc.).
    pub outcome: String,
    /// Short summary recorded in the task record / handoff.
    pub summary: String,
    /// Proposed writes before `outputs` filtering.
    #[serde(default)]
    pub proposals: Vec<ProposedWrite>,
    /// Optional unified git diff produced by a coding stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// Usage metrics (latency, turns, cost).
    #[serde(default)]
    pub usage: RunUsage,
    /// Provider identifier recorded in the report.
    pub provider: String,
    /// Model identifier recorded in the report.
    pub model: String,
}

const fn default_true() -> bool {
    true
}

impl AgentRunResult {
    /// Parse a raw JSON agent result document and validate basic schema invariants.
    pub fn from_json(raw: &str) -> Result<Self, EvalError> {
        let mut parsed: Self = serde_json::from_str(raw)
            .map_err(|err| EvalError::Execution(format!("invalid agent result JSON: {err}")))?;
        if parsed.outcome.trim().is_empty()
            || parsed.provider.trim().is_empty()
            || parsed.model.trim().is_empty()
        {
            parsed.valid_schema = false;
        }
        Ok(parsed)
    }
}

/// Neutral runner interface for executing one stage in a scratch repository.
pub trait AgentRunner {
    /// Execute the stage for `request`.
    fn run_stage(&self, request: &StageRequest) -> Result<AgentRunResult, EvalError>;
}

/// Inputs passed to a [`Judge`] for grading one stage result against its rubric.
#[derive(Debug, Clone)]
pub struct JudgeRequest {
    /// Eval task identifier.
    pub task_id: String,
    /// Judge model id (`--judge-model` or `corpus.yaml` default).
    pub model: String,
    /// Stage id.
    pub stage: String,
    /// Stage rubric markdown text.
    pub rubric: String,
    /// Rendered prompt that was sent to the agent.
    pub rendered_prompt: String,
    /// Reference grading notes for the task.
    pub reference: String,
    /// Agent run output being scored.
    pub result: AgentRunResult,
}

/// Score returned by a [`Judge`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgeVerdict {
    /// Model that performed the grading.
    pub model: String,
    /// Score in `0.0..=1.0`.
    pub score: f64,
    /// Short justification from the judge.
    pub reasoning: String,
}

/// Neutral judge interface for scoring stage outputs.
pub trait Judge {
    /// Score `request`.
    fn score(&self, request: &JudgeRequest) -> Result<JudgeVerdict, EvalError>;
}

/// Offline [`AgentRunner`] backed by recorded JSON fixtures in `evals/recorded/`.
#[derive(Debug, Clone)]
pub struct RecordedAgentRunner {
    results: BTreeMap<String, AgentRunResult>,
}

impl RecordedAgentRunner {
    /// Load `<dir>/<task_id>.json` files for deterministic offline evaluation.
    pub fn load_dir(dir: &Path) -> Result<Self, EvalError> {
        let mut results = BTreeMap::new();
        let entries = std::fs::read_dir(dir).map_err(|source| EvalError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| EvalError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let raw = read_text(&path)?;
            let parsed: AgentRunResult =
                serde_json::from_str(&raw).map_err(|err| EvalError::Parse {
                    path: path.clone(),
                    message: err.to_string(),
                })?;
            results.insert(stem.to_owned(), parsed);
        }
        Ok(Self { results })
    }
}

impl AgentRunner for RecordedAgentRunner {
    fn run_stage(&self, request: &StageRequest) -> Result<AgentRunResult, EvalError> {
        self.results.get(&request.task_id).cloned().ok_or_else(|| {
            EvalError::Execution(format!(
                "no recorded agent result for task `{}`",
                request.task_id
            ))
        })
    }
}

/// Offline [`Judge`] backed by recorded JSON scores in `evals/recorded/judge/`.
#[derive(Debug, Clone)]
pub struct RecordedJudge {
    verdicts: BTreeMap<String, JudgeVerdict>,
}

impl RecordedJudge {
    /// Load `<dir>/<task_id>.json` verdicts if `dir` exists.
    pub fn load_dir(dir: &Path) -> Result<Self, EvalError> {
        let mut verdicts = BTreeMap::new();
        if !dir.exists() {
            return Ok(Self { verdicts });
        }
        let entries = std::fs::read_dir(dir).map_err(|source| EvalError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| EvalError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let raw = read_text(&path)?;
            let parsed: JudgeVerdict =
                serde_json::from_str(&raw).map_err(|err| EvalError::Parse {
                    path: path.clone(),
                    message: err.to_string(),
                })?;
            verdicts.insert(stem.to_owned(), parsed);
        }
        Ok(Self { verdicts })
    }
}

impl Judge for RecordedJudge {
    fn score(&self, request: &JudgeRequest) -> Result<JudgeVerdict, EvalError> {
        let mut verdict = self
            .verdicts
            .get(&request.task_id)
            .cloned()
            .ok_or_else(|| {
                EvalError::Execution(format!(
                    "no recorded judge verdict for task `{}`",
                    request.task_id
                ))
            })?;
        verdict.model.clone_from(&request.model);
        Ok(verdict)
    }
}
