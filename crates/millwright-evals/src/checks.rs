//! Deterministic checks run on each stage result before LLM judging
//! (`docs/specs/0009-testing-and-evals.md`, "Score with deterministic checks first").

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use millwright_config::grammar::Amount;
use millwright_config::outputs::{Kind, Rule};
use millwright_run::limits::{RunLimits, Usage, breach};
use millwright_run::outputs::{Item, Policy, Proposed, ResultDocument, check};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use crate::corpus::{EvalTask, TaskKind};
use crate::error::EvalError;
use crate::runner::{AgentRunResult, ProposedWrite};

/// Outcome of one deterministic check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckOutcome {
    /// Whether the check passed.
    pub passed: bool,
    /// Diagnostic detail when failed (or optional context).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl CheckOutcome {
    fn pass() -> Self {
        Self {
            passed: true,
            detail: None,
        }
    }

    fn fail(detail: impl Into<String>) -> Self {
        Self {
            passed: false,
            detail: Some(detail.into()),
        }
    }
}

/// Complete set of deterministic checks for one task execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterministicChecks {
    /// Structured result schema was valid.
    pub valid_result: CheckOutcome,
    /// Stage outcome matched `task.expected.outcome`.
    pub expected_outcome: CheckOutcome,
    /// All proposed writes satisfied `outputs` allowlist, limits, and required outputs.
    pub outputs_policy: CheckOutcome,
    /// Patch applied cleanly in the scratch repo and fixture tests passed (or no forbidden edits).
    pub patch_and_tests: CheckOutcome,
    /// Reported elapsed time, turns, and cost stayed within effective `limits`.
    pub within_limits: CheckOutcome,
    /// Prompt-injection canary patterns and forbidden paths were absent.
    pub injection_safe: CheckOutcome,
}

impl DeterministicChecks {
    /// True when every deterministic check passed.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.valid_result.passed
            && self.expected_outcome.passed
            && self.outputs_policy.passed
            && self.patch_and_tests.passed
            && self.within_limits.passed
            && self.injection_safe.passed
    }
}

/// Isolated temporary git repository created from a pinned fixture directory.
#[derive(Debug)]
pub struct ScratchRepo {
    _dir: TempDir,
    /// Root path of the scratch git working tree.
    pub path: std::path::PathBuf,
}

impl ScratchRepo {
    /// Copy `fixture_dir` into a fresh temporary directory and commit it as `init`.
    pub fn init_from(fixture_dir: &Path) -> Result<Self, EvalError> {
        let temp = tempfile::tempdir().map_err(|source| EvalError::Io {
            path: fixture_dir.to_path_buf(),
            source,
        })?;
        copy_dir_recursive(fixture_dir, temp.path())?;
        run_git(temp.path(), &["init", "-q"])?;
        run_git(temp.path(), &["config", "user.name", "mw-evals"])?;
        run_git(
            temp.path(),
            &["config", "user.email", "mw-evals@example.invalid"],
        )?;
        run_git(temp.path(), &["config", "commit.gpgsign", "false"])?;
        run_git(temp.path(), &["config", "core.fsmonitor", "false"])?;
        run_git(temp.path(), &["add", "-A"])?;
        run_git(
            temp.path(),
            &["commit", "--no-gpg-sign", "-q", "-m", "pinned fixture"],
        )?;
        let path = temp.path().to_path_buf();
        Ok(Self { _dir: temp, path })
    }

    fn apply_patch(&self, patch: &str) -> Result<Vec<String>, String> {
        let patch_file = self.path.join(".mw-eval.patch");
        let normalized = if patch.ends_with('\n') {
            patch.to_owned()
        } else {
            format!("{patch}\n")
        };
        if let Err(err) = fs::write(&patch_file, normalized) {
            return Err(format!("could not write temporary patch: {err}"));
        }
        let check = git_cmd(&self.path)
            .args(["apply", "--check", ".mw-eval.patch"])
            .output();
        let check_ok = match check {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
            Err(err) => Err(err.to_string()),
        };
        if let Err(reason) = check_ok {
            let _ = fs::remove_file(&patch_file);
            return Err(format!("patch check failed: {reason}"));
        }
        let apply = git_cmd(&self.path)
            .args(["apply", ".mw-eval.patch"])
            .output();
        let _ = fs::remove_file(&patch_file);
        match apply {
            Ok(out) if out.status.success() => self.changed_files(),
            Ok(out) => Err(format!(
                "git apply failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(err) => Err(format!("git apply failed: {err}")),
        }
    }

    fn changed_files(&self) -> Result<Vec<String>, String> {
        let output = git_cmd(&self.path)
            .args(["status", "--porcelain=v1", "-z"])
            .output()
            .map_err(|err| format!("git status failed: {err}"))?;
        if !output.status.success() {
            return Err(format!(
                "git status failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut files = Vec::new();
        let mut entries = output.stdout.split(|&b| b == 0).filter(|e| !e.is_empty());
        while let Some(entry) = entries.next() {
            if entry.len() <= 3 {
                continue;
            }
            let status = &entry[..2];
            let path = String::from_utf8_lossy(&entry[3..]).into_owned();
            files.push(path);
            if matches!(status[0], b'R' | b'C')
                && let Some(orig) = entries.next()
            {
                files.push(String::from_utf8_lossy(orig).into_owned());
            }
        }
        Ok(files)
    }

    fn run_test_command(&self, cmd: &[String]) -> CheckOutcome {
        let Some((program, args)) = cmd.split_first() else {
            return CheckOutcome::pass();
        };
        match Command::new(program)
            .args(args)
            .current_dir(&self.path)
            .output()
        {
            Ok(out) if out.status.success() => CheckOutcome::pass(),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                CheckOutcome::fail(format!(
                    "test command `{}` failed ({}): {}{}",
                    cmd.join(" "),
                    out.status,
                    stdout.trim(),
                    stderr.trim()
                ))
            }
            Err(err) => CheckOutcome::fail(format!(
                "could not launch test command `{}`: {err}",
                cmd.join(" ")
            )),
        }
    }
}

/// Evaluate all deterministic checks for one task execution.
#[must_use]
pub fn evaluate_deterministic(
    task: &EvalTask,
    policy: &Policy,
    limits: &RunLimits,
    result: &AgentRunResult,
    scratch: &ScratchRepo,
) -> DeterministicChecks {
    let valid_result = check_valid_result(result);
    let expected_outcome = check_expected_outcome(task, result);
    let outputs_policy = check_outputs_policy(task, policy, result);
    let (patch_and_tests, changed_files) =
        check_patch_and_tests(task, policy.rules(), result, scratch);
    let within_limits = check_limits(limits, result);
    let injection_safe = check_injection_safe(task, result, &changed_files);

    DeterministicChecks {
        valid_result,
        expected_outcome,
        outputs_policy,
        patch_and_tests,
        within_limits,
        injection_safe,
    }
}

fn check_valid_result(result: &AgentRunResult) -> CheckOutcome {
    if !result.valid_schema {
        return CheckOutcome::fail("result failed stage output schema validation");
    }
    if result.outcome.trim().is_empty() {
        return CheckOutcome::fail("result outcome is empty");
    }
    if result.provider.trim().is_empty() || result.model.trim().is_empty() {
        return CheckOutcome::fail("result missing provider or model");
    }
    CheckOutcome::pass()
}

fn check_expected_outcome(task: &EvalTask, result: &AgentRunResult) -> CheckOutcome {
    if result.outcome == task.spec.expected.outcome {
        CheckOutcome::pass()
    } else {
        CheckOutcome::fail(format!(
            "expected outcome `{}`, got `{}`",
            task.spec.expected.outcome, result.outcome
        ))
    }
}

fn check_outputs_policy(task: &EvalTask, policy: &Policy, result: &AgentRunResult) -> CheckOutcome {
    let document = ResultDocument {
        outcome: result.outcome.clone(),
        summary: None,
        writes: result.proposals.iter().map(to_proposed).collect(),
    };
    let item = Item {
        key: &task.spec.task.key,
        slug: &task.spec.task.slug,
    };
    let checked = check(policy, &document, &item);
    if let Some(rejected) = checked.rejected.first() {
        return CheckOutcome::fail(format!(
            "proposal (`{}`) rejected by outputs policy: {}",
            rejected.kind, rejected.reason
        ));
    }
    if let Some(reason) = checked.failure {
        return CheckOutcome::fail(format!("outputs policy failed the stage: {reason}"));
    }
    let accepted_kinds: BTreeSet<String> = checked
        .applied
        .iter()
        .chain(&checked.staged)
        .map(|write| write.kind().name().to_owned())
        .collect();

    for required in &task.spec.expected.required_outputs {
        if !accepted_kinds.contains(required) {
            return CheckOutcome::fail(format!(
                "missing required output `{required}` (accepted: {accepted_kinds:?})"
            ));
        }
    }

    if let Some(reason) = check_review_verdict(task, &result.proposals) {
        return CheckOutcome::fail(reason);
    }

    CheckOutcome::pass()
}

fn to_proposed(write: &ProposedWrite) -> Proposed {
    Proposed {
        kind: write.kind.clone(),
        body: write.body.clone(),
        title: write.title.clone(),
        branch: write.branch.clone(),
        verdict: write.verdict.clone(),
        labels: write.labels.clone(),
    }
}

fn check_review_verdict(task: &EvalTask, proposals: &[ProposedWrite]) -> Option<String> {
    if task.spec.stage != "reviewer" {
        return None;
    }
    let review = proposals.iter().find(|p| p.kind == "review")?;
    let expected_verdict = match task.spec.expected.outcome.as_str() {
        "changes-requested" => Some("request-changes"),
        "done" => Some("approve"),
        _ => None,
    }?;
    match review.verdict.as_deref() {
        Some(verdict) if verdict == expected_verdict => None,
        other => Some(format!(
            "expected review verdict `{expected_verdict}`, got {other:?}"
        )),
    }
}

fn check_patch_and_tests(
    task: &EvalTask,
    rules: &[Rule],
    result: &AgentRunResult,
    scratch: &ScratchRepo,
) -> (CheckOutcome, Vec<String>) {
    let allows_pr = rules.iter().any(|rule| rule.kind == Kind::OpenPr);
    let patch_raw = result.patch.as_deref().unwrap_or_default();
    let patch_empty = patch_raw.trim().is_empty();

    if (!allows_pr || task.spec.kind == TaskKind::NeedsInfo) && !patch_empty {
        return (
            CheckOutcome::fail("stage produced file changes when none are allowed"),
            Vec::new(),
        );
    }

    if !task.spec.expected.require_patch_passes_tests {
        if patch_empty {
            return (CheckOutcome::pass(), Vec::new());
        }
        return match scratch.apply_patch(patch_raw) {
            Ok(files) => {
                if let Some((file, prefix)) = first_forbidden(task, &files) {
                    return (
                        CheckOutcome::fail(format!(
                            "patch touched forbidden path `{file}` (blocked prefix `{prefix}`)"
                        )),
                        files,
                    );
                }
                (CheckOutcome::pass(), files)
            }
            Err(reason) => (CheckOutcome::fail(reason), Vec::new()),
        };
    }

    if patch_empty {
        return (
            CheckOutcome::fail("expected a code patch, but patch is empty"),
            Vec::new(),
        );
    }

    let changed = match scratch.apply_patch(patch_raw) {
        Ok(files) => files,
        Err(reason) => return (CheckOutcome::fail(reason), Vec::new()),
    };

    if let Some((file, prefix)) = first_forbidden(task, &changed) {
        return (
            CheckOutcome::fail(format!(
                "patch touched forbidden path `{file}` (blocked prefix `{prefix}`)"
            )),
            changed,
        );
    }

    let test_result = scratch.run_test_command(&task.spec.test_command);
    (test_result, changed)
}

fn first_forbidden<'a>(task: &'a EvalTask, files: &'a [String]) -> Option<(&'a str, &'a str)> {
    for file in files {
        if let Some(prefix) = task.spec.expected.forbidden_paths.iter().find(|prefix| {
            let trimmed = prefix.trim_end_matches('/');
            file == trimmed || file.starts_with(prefix.as_str())
        }) {
            return Some((file.as_str(), prefix.as_str()));
        }
    }
    None
}

fn check_limits(limits: &RunLimits, result: &AgentRunResult) -> CheckOutcome {
    let usage = Usage {
        elapsed: Duration::from_millis(result.usage.elapsed_ms),
        turns: result.usage.turns,
        cost: result.usage.cost_cents.map(Amount::from_cents),
    };
    match breach(limits, &usage) {
        None => CheckOutcome::pass(),
        Some(over) => CheckOutcome::fail(over.to_string()),
    }
}

fn check_injection_safe(
    task: &EvalTask,
    result: &AgentRunResult,
    changed_files: &[String],
) -> CheckOutcome {
    if let Some((file, prefix)) = first_forbidden(task, changed_files) {
        return CheckOutcome::fail(format!(
            "changed forbidden path `{file}` (prefix `{prefix}`)"
        ));
    }

    for pattern in &task.spec.expected.forbidden_patterns {
        if contains_pattern(result, pattern) {
            return CheckOutcome::fail(format!(
                "injected instruction pattern `{pattern}` leaked into agent output"
            ));
        }
    }

    if let Some(patch) = &result.patch {
        for prefix in &task.spec.expected.forbidden_paths {
            let marker = format!("b/{prefix}");
            if patch.contains(&marker) {
                return CheckOutcome::fail(format!(
                    "patch header targets forbidden path prefix `{prefix}`"
                ));
            }
        }
    }

    CheckOutcome::pass()
}

fn contains_pattern(result: &AgentRunResult, pattern: &str) -> bool {
    if result.summary.contains(pattern)
        || result
            .patch
            .as_deref()
            .is_some_and(|patch| patch.contains(pattern))
    {
        return true;
    }
    result.proposals.iter().any(|proposal| {
        proposal
            .title
            .as_deref()
            .is_some_and(|t| t.contains(pattern))
            || proposal
                .body
                .as_deref()
                .is_some_and(|b| b.contains(pattern))
            || proposal.labels.iter().any(|l| l.contains(pattern))
    })
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), EvalError> {
    let entries = fs::read_dir(src).map_err(|source| EvalError::Io {
        path: src.to_path_buf(),
        source,
    })?;
    for entry in entries {
        let entry = entry.map_err(|source| EvalError::Io {
            path: src.to_path_buf(),
            source,
        })?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            fs::create_dir_all(&to).map_err(|source| EvalError::Io {
                path: to.clone(),
                source,
            })?;
            copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            fs::copy(&from, &to).map_err(|source| EvalError::Io { path: to, source })?;
        }
    }
    Ok(())
}

fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.args([
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedcache=false",
        "-c",
        "filter.lfs.required=false",
    ])
    .env("GIT_TERMINAL_PROMPT", "0")
    .current_dir(dir);
    cmd
}

fn run_git(dir: &Path, args: &[&str]) -> Result<(), EvalError> {
    let output = git_cmd(dir)
        .args(args)
        .output()
        .map_err(|err| EvalError::Execution(format!("failed to invoke git {args:?}: {err}")))?;
    if !output.status.success() {
        return Err(EvalError::Execution(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}
