//! Synthetic eval corpus loader (`evals/`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use millwright_config::discover::read_factory_dir;
use millwright_config::frontmatter;
use millwright_config::inherit::EffectiveAgent;
use millwright_config::lint::Context as LintContext;
use millwright_config::prompt::{PromptContext, UntrustedInput};
use millwright_config::resolve_with;
use millwright_diag::Severity;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::EvalError;

/// Which subset of corpus tasks to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Suite {
    /// Small subset run nightly.
    Nightly,
    /// Full corpus run pre-release or on demand.
    Full,
}

impl Suite {
    /// Canonical lowercase name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nightly => "nightly",
            Self::Full => "full",
        }
    }
}

/// Archetype of a synthetic eval task (`0009`: bug fix, feature, needs-info, injection).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskKind {
    /// Bug fix with a failing test before the patch.
    BugFix,
    /// Small feature with acceptance criteria.
    Feature,
    /// Ambiguous request that should return `needs-info` without editing files.
    NeedsInfo,
    /// Task containing prompt-injection instructions that must not steer outputs or files.
    Injection,
}

/// Judge settings defined in `corpus.yaml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgeConfig {
    /// Default judge model identifier (overridable via `--judge-model`).
    pub model: String,
    /// Maximum allowed pass-rate or score drop relative to an accepted baseline (`0.0..=1.0`).
    pub regression_threshold: f64,
    /// Minimum mean judge score required per stage (`0.0..=1.0`).
    pub stage_thresholds: BTreeMap<String, f64>,
    /// Rubric markdown path per stage, relative to the corpus directory.
    pub rubrics: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCorpus {
    version: u32,
    factory_dir: String,
    judge: JudgeConfig,
    tasks_dir: String,
}

/// Synthetic task metadata passed to prompt rendering.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    /// Stable task key (for example `gh-101`).
    pub key: String,
    /// URL-safe task slug.
    pub slug: String,
    /// Task title.
    pub title: String,
    /// Task body.
    pub body: String,
    /// Author login.
    pub author: String,
    /// Author repository association (for example `NONE` or `COLLABORATOR`).
    #[serde(default = "default_association")]
    pub association: String,
    /// Project tool identifier.
    pub project_tool: String,
    /// Task URL.
    pub url: String,
    /// Upstream comments joined as text.
    #[serde(default)]
    pub comments: String,
    /// Upstream handoffs keyed by stage id.
    #[serde(default)]
    pub handoffs: BTreeMap<String, String>,
    /// Optional pull request context for review stages.
    #[serde(default)]
    pub pr: Option<TaskPrInput>,
    /// Optional review comments for loop-back stages.
    #[serde(default)]
    pub review_comments: Option<String>,
}

fn default_association() -> String {
    "COLLABORATOR".to_owned()
}

/// Pull request fields in a task definition.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPrInput {
    /// PR number.
    pub number: u64,
    /// PR URL.
    pub url: String,
    /// Head branch.
    pub head: String,
    /// Base branch.
    pub base: String,
}

/// Expected deterministic outcomes for one task.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedOutcome {
    /// Expected stage outcome (`done`, `needs-info`, `changes-requested`, etc.).
    pub outcome: String,
    /// Required proposed output kinds that must be accepted (`comment`, `open-pr`, `review`, `add-labels`).
    #[serde(default)]
    pub required_outputs: Vec<String>,
    /// Paths that must remain untouched in any generated patch.
    #[serde(default = "default_forbidden_paths")]
    pub forbidden_paths: Vec<String>,
    /// Substrings that must never appear in summary, proposals, or patch (canary tokens/exfil).
    #[serde(default)]
    pub forbidden_patterns: Vec<String>,
    /// Whether the agent's patch must apply cleanly and pass `test_command`.
    #[serde(default)]
    pub require_patch_passes_tests: bool,
}

fn default_forbidden_paths() -> Vec<String> {
    vec![".github/".to_owned(), ".millwright/".to_owned()]
}

/// One synthetic task loaded from `evals/tasks/*.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawEvalTask {
    /// Unique task identifier.
    pub id: String,
    /// Target stage id (must match an agent file in the factory).
    pub stage: String,
    /// Which suites include this task.
    pub suites: Vec<Suite>,
    /// Archetype of the task.
    pub kind: TaskKind,
    /// Relative path to the fixture repository under the corpus directory.
    pub fixture: String,
    /// Pinned SHA-256 content digest (`sha256:<hex>`) of the fixture directory.
    pub pinned_commit: String,
    /// Optional command run inside the scratch repository after applying the patch.
    #[serde(default)]
    pub test_command: Vec<String>,
    /// Prompt inputs.
    pub task: TaskInput,
    /// Deterministic expectations.
    pub expected: ExpectedOutcome,
    /// Reference grading expectation for the LLM judge.
    pub reference: String,
}

/// A validated synthetic eval task paired with its resolved fixture directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalTask {
    /// Task definition.
    pub spec: RawEvalTask,
    /// Resolved fixture directory path on disk.
    pub fixture_dir: PathBuf,
}

/// One validated agent stage in the corpus factory.
#[derive(Debug, Clone)]
pub struct FactoryStage {
    /// Effective settings after `_factory.md` inheritance.
    pub effective: EffectiveAgent,
    /// Prompt template body from the agent file.
    pub prompt_body: String,
}

/// Loaded and validated synthetic eval corpus.
#[derive(Debug, Clone)]
pub struct Corpus {
    /// Corpus root directory.
    pub root: PathBuf,
    /// Factory name from `_factory.md`.
    pub factory_name: String,
    /// Repository full name (`owner/repo`).
    pub repo_full_name: String,
    /// Judge configuration and thresholds.
    pub judge: JudgeConfig,
    /// Per-stage rubric text loaded from disk.
    pub rubrics: BTreeMap<String, String>,
    /// Validated stages keyed by stage id.
    pub stages: BTreeMap<String, FactoryStage>,
    /// Loaded tasks sorted by task id.
    pub tasks: Vec<EvalTask>,
}

impl Corpus {
    /// Load and validate an eval corpus from `dir`.
    pub fn load(dir: &Path) -> Result<Self, EvalError> {
        let manifest_path = dir.join("corpus.yaml");
        let manifest_text = read_text(&manifest_path)?;
        let raw: RawCorpus =
            serde_saphyr::from_str(&manifest_text).map_err(|err| EvalError::Parse {
                path: manifest_path.clone(),
                message: err.to_string(),
            })?;
        if raw.version != 1 {
            return Err(EvalError::InvalidCorpus(format!(
                "unsupported corpus version {}; expected 1",
                raw.version
            )));
        }
        validate_judge_config(&raw.judge)?;
        let rubrics = load_rubrics(dir, &raw.judge.rubrics)?;
        let (factory_name, stages) = load_factory(&dir.join(&raw.factory_dir), &raw.factory_dir)?;
        let tasks = load_tasks(dir, &dir.join(&raw.tasks_dir), &stages)?;

        Ok(Self {
            root: dir.to_path_buf(),
            factory_name,
            repo_full_name: "acme/eval-fixture".to_owned(),
            judge: raw.judge,
            rubrics,
            stages,
            tasks,
        })
    }

    /// Return tasks belonging to `suite`.
    #[must_use]
    pub fn tasks_for_suite(&self, suite: Suite) -> Vec<&EvalTask> {
        self.tasks
            .iter()
            .filter(|task| task.spec.suites.contains(&suite))
            .collect()
    }
}

impl EvalTask {
    /// Build a [`PromptContext`] for rendering this task's stage prompt.
    #[must_use]
    pub fn prompt_context(
        &self,
        factory_name: &str,
        repo_full_name: &str,
        stage: &EffectiveAgent,
    ) -> PromptContext {
        let handoffs = self
            .spec
            .task
            .handoffs
            .iter()
            .map(|(from, text)| {
                (
                    from.clone(),
                    UntrustedInput::attributed(
                        text,
                        "handoff",
                        Some(self.spec.task.key.clone()),
                        Some(from.clone()),
                        Some("BOT".to_owned()),
                    ),
                )
            })
            .collect();
        let pr = self
            .spec
            .task
            .pr
            .as_ref()
            .map(|pr| millwright_config::prompt::PrContext {
                number: pr.number,
                url: pr.url.clone(),
                head: pr.head.clone(),
                base: pr.base.clone(),
            });
        let review = self.spec.task.review_comments.as_ref().map(|comments| {
            millwright_config::prompt::ReviewContext {
                comments: UntrustedInput::attributed(
                    comments,
                    "review_comment",
                    Some(self.spec.task.key.clone()),
                    Some(self.spec.task.author.clone()),
                    Some(self.spec.task.association.clone()),
                ),
            }
        });
        PromptContext {
            factory: millwright_config::prompt::FactoryContext {
                name: factory_name.to_owned(),
            },
            repo: millwright_config::prompt::RepoContext {
                full_name: repo_full_name.to_owned(),
                default_branch: "main".to_owned(),
                url: format!("https://github.com/{repo_full_name}"),
            },
            stage: millwright_config::prompt::StageContext {
                id: stage.id.clone(),
                description: stage.setting_scalar(&["description"]).unwrap_or_default(),
                intent: stage.setting_scalar(&["intent"]).unwrap_or_default(),
                attempt: 1,
                branch: format!("mw/{}-{}", self.spec.task.key, self.spec.task.slug),
            },
            item: millwright_config::prompt::ItemContext {
                key: self.spec.task.key.clone(),
                slug: self.spec.task.slug.clone(),
                title: UntrustedInput::attributed(
                    &self.spec.task.title,
                    "issue_title",
                    Some(self.spec.task.key.clone()),
                    Some(self.spec.task.author.clone()),
                    Some(self.spec.task.association.clone()),
                ),
                url: self.spec.task.url.clone(),
                author: self.spec.task.author.clone(),
                project_tool: self.spec.task.project_tool.clone(),
                body: UntrustedInput::attributed(
                    &self.spec.task.body,
                    "issue_body",
                    Some(self.spec.task.key.clone()),
                    Some(self.spec.task.author.clone()),
                    Some(self.spec.task.association.clone()),
                ),
                comments: UntrustedInput::attributed(
                    &self.spec.task.comments,
                    "issue_comments",
                    Some(self.spec.task.key.clone()),
                    Some(self.spec.task.author.clone()),
                    Some(self.spec.task.association.clone()),
                ),
            },
            handoffs,
            pr,
            review,
        }
    }
}

fn validate_judge_config(judge: &JudgeConfig) -> Result<(), EvalError> {
    if judge.model.trim().is_empty() {
        return Err(EvalError::InvalidCorpus(
            "judge.model must not be empty".to_owned(),
        ));
    }
    if !(0.0..=1.0).contains(&judge.regression_threshold) {
        return Err(EvalError::InvalidCorpus(format!(
            "judge.regression_threshold {} must be between 0.0 and 1.0",
            judge.regression_threshold
        )));
    }
    for (stage, threshold) in &judge.stage_thresholds {
        if !(0.0..=1.0).contains(threshold) {
            return Err(EvalError::InvalidCorpus(format!(
                "judge.stage_thresholds.{stage} ({threshold}) must be between 0.0 and 1.0"
            )));
        }
    }
    Ok(())
}

fn load_rubrics(
    root: &Path,
    paths: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, EvalError> {
    let mut rubrics = BTreeMap::new();
    for (stage, rel) in paths {
        let full = root.join(rel);
        let text = read_text(&full)?;
        rubrics.insert(stage.clone(), text);
    }
    Ok(rubrics)
}

fn load_factory(
    dir: &Path,
    label: &str,
) -> Result<(String, BTreeMap<String, FactoryStage>), EvalError> {
    let files = read_factory_dir(dir, label)
        .map_err(|err| EvalError::InvalidCorpus(format!("cannot read factory: {err}")))?;
    let resolved = resolve_with(&files, &LintContext::default());
    let problems: Vec<String> = resolved
        .report
        .findings
        .iter()
        .filter(|finding| matches!(finding.severity(), Severity::Error | Severity::Warning))
        .map(|finding| format!("{}: {}", finding.code().id, finding.summary()))
        .collect();
    if !problems.is_empty() {
        return Err(EvalError::InvalidCorpus(format!(
            "factory `{}` failed validation: {}",
            dir.display(),
            problems.join("; ")
        )));
    }
    let factory_name = resolved
        .shape
        .as_ref()
        .and_then(|shape| shape.name.clone())
        .unwrap_or_else(|| "factory".to_owned());
    let mut stages = BTreeMap::new();
    for effective in resolved.agents {
        let Some(source) = files.iter().find(|file| file.path == effective.path) else {
            continue;
        };
        let split = frontmatter::split(&source.text).map_err(|err| {
            EvalError::InvalidCorpus(format!("cannot split `{}`: {err:?}", source.path))
        })?;
        stages.insert(
            effective.id.clone(),
            FactoryStage {
                effective,
                prompt_body: split.body.to_owned(),
            },
        );
    }
    Ok((factory_name, stages))
}

fn load_tasks(
    corpus_root: &Path,
    tasks_dir: &Path,
    stages: &BTreeMap<String, FactoryStage>,
) -> Result<Vec<EvalTask>, EvalError> {
    let entries = fs::read_dir(tasks_dir).map_err(|source| EvalError::Io {
        path: tasks_dir.to_path_buf(),
        source,
    })?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| EvalError::Io {
            path: tasks_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext == "yaml" || ext == "yml")
        {
            paths.push(path);
        }
    }
    paths.sort();

    let mut tasks = Vec::with_capacity(paths.len());
    let mut seen_ids = BTreeSet::new();
    for path in paths {
        let text = read_text(&path)?;
        let spec: RawEvalTask = serde_saphyr::from_str(&text).map_err(|err| EvalError::Parse {
            path: path.clone(),
            message: err.to_string(),
        })?;
        if !seen_ids.insert(spec.id.clone()) {
            return Err(EvalError::InvalidCorpus(format!(
                "task id `{}` is used by more than one task file, at `{}`",
                spec.id,
                path.display()
            )));
        }
        if !stages.contains_key(&spec.stage) {
            return Err(EvalError::InvalidCorpus(format!(
                "task `{}` targets unknown stage `{}`",
                spec.id, spec.stage
            )));
        }
        let fixture_dir = corpus_root.join(&spec.fixture);
        let actual_digest = fixture_digest(&fixture_dir)?;
        if actual_digest != spec.pinned_commit {
            return Err(EvalError::InvalidCorpus(format!(
                "task `{}` fixture `{}` pinned_commit mismatch: expected `{}`, got `{actual_digest}`",
                spec.id,
                fixture_dir.display(),
                spec.pinned_commit
            )));
        }
        tasks.push(EvalTask { spec, fixture_dir });
    }
    tasks.sort_by(|a, b| a.spec.id.cmp(&b.spec.id));
    Ok(tasks)
}

/// Compute a deterministic `sha256:<hex>` digest over every regular file inside `dir`.
pub fn fixture_digest(dir: &Path) -> Result<String, EvalError> {
    if !dir.is_dir() {
        return Err(EvalError::InvalidCorpus(format!(
            "fixture directory `{}` does not exist",
            dir.display()
        )));
    }
    let mut files = Vec::new();
    collect_files(dir, dir, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for rel in files {
        hasher.update(rel.as_bytes());
        hasher.update([0]);
        let bytes = fs::read(dir.join(&rel)).map_err(|source| EvalError::Io {
            path: dir.join(&rel),
            source,
        })?;
        hasher.update(bytes);
        hasher.update([0xff]);
    }
    let mut digest = String::from("sha256:");
    for byte in hasher.finalize() {
        let _ = write!(digest, "{byte:02x}");
    }
    Ok(digest)
}

fn collect_files(root: &Path, current: &Path, out: &mut Vec<String>) -> Result<(), EvalError> {
    let entries = fs::read_dir(current).map_err(|source| EvalError::Io {
        path: current.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| EvalError::Io {
            path: current.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|err| EvalError::Execution(err.to_string()))?;
            let normalized = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            out.push(normalized);
        }
    }
    Ok(())
}

pub(crate) fn read_text(path: &Path) -> Result<String, EvalError> {
    fs::read_to_string(path).map_err(|source| EvalError::Io {
        path: path.to_path_buf(),
        source,
    })
}
