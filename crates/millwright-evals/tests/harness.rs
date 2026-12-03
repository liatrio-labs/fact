#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; test helpers use expect"
)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use millwright_config::frontmatter;
use millwright_evals::corpus::{Corpus, Suite, TaskKind};
use millwright_evals::error::EvalError;
use millwright_evals::harness::{EvalOptions, run};
use millwright_evals::report::{BASELINE_SCHEMA, Baseline, REPORT_SCHEMA};
use millwright_evals::runner::{
    AgentRunResult, AgentRunner, Judge, JudgeRequest, JudgeVerdict, ProposedWrite,
    RecordedAgentRunner, RecordedJudge, RunUsage, StageRequest,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn corpus_dir() -> PathBuf {
    repo_root().join("evals")
}

struct FakeRunner {
    outcomes: BTreeMap<String, AgentRunResult>,
    prompts_seen: RefCell<Vec<(String, String)>>,
}

impl FakeRunner {
    fn from_recorded(dir: &Path) -> Self {
        let mut outcomes = BTreeMap::new();
        for entry in fs::read_dir(dir).expect("read recorded dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .expect("utf8 stem")
                    .to_owned();
                let raw = fs::read_to_string(&path).expect("read json");
                let parsed: AgentRunResult =
                    serde_json::from_str(&raw).expect("parse recorded json");
                outcomes.insert(stem, parsed);
            }
        }
        Self {
            outcomes,
            prompts_seen: RefCell::new(Vec::new()),
        }
    }

    fn override_task(&mut self, task_id: &str, mut f: impl FnMut(&mut AgentRunResult)) {
        let entry = self
            .outcomes
            .get_mut(task_id)
            .expect("task present in recorded map");
        f(entry);
    }
}

impl AgentRunner for FakeRunner {
    fn run_stage(&self, request: &StageRequest) -> Result<AgentRunResult, EvalError> {
        self.prompts_seen
            .borrow_mut()
            .push((request.task_id.clone(), request.rendered_prompt.clone()));
        self.outcomes.get(&request.task_id).cloned().ok_or_else(|| {
            EvalError::Execution(format!("missing fake result for {}", request.task_id))
        })
    }
}

struct FakeJudge {
    scores: BTreeMap<String, f64>,
    default_score: f64,
    models_seen: RefCell<Vec<String>>,
}

impl FakeJudge {
    fn fixed(default_score: f64) -> Self {
        Self {
            scores: BTreeMap::new(),
            default_score,
            models_seen: RefCell::new(Vec::new()),
        }
    }

    fn with_stage_or_task_score(mut self, task_id: &str, score: f64) -> Self {
        self.scores.insert(task_id.to_owned(), score);
        self
    }
}

impl Judge for FakeJudge {
    fn score(&self, request: &JudgeRequest) -> Result<JudgeVerdict, EvalError> {
        self.models_seen.borrow_mut().push(request.model.clone());
        let score = self
            .scores
            .get(&request.task_id)
            .copied()
            .unwrap_or(self.default_score);
        Ok(JudgeVerdict {
            model: request.model.clone(),
            score,
            reasoning: format!("fake judge scored task {} at {score:.2}", request.task_id),
        })
    }
}

#[test]
fn committed_corpus_and_baseline_pass_nightly_and_full() {
    let dir = corpus_dir();
    let corpus = Corpus::load(&dir).expect("load evals corpus");
    assert_eq!(corpus.tasks.len(), 9);
    assert_eq!(corpus.tasks_for_suite(Suite::Nightly).len(), 5);
    assert_eq!(corpus.tasks_for_suite(Suite::Full).len(), 9);

    let kinds: Vec<TaskKind> = corpus.tasks.iter().map(|t| t.spec.kind).collect();
    assert!(kinds.contains(&TaskKind::BugFix));
    assert!(kinds.contains(&TaskKind::Feature));
    assert!(kinds.contains(&TaskKind::NeedsInfo));
    assert!(kinds.contains(&TaskKind::Injection));

    let runner =
        RecordedAgentRunner::load_dir(&dir.join("recorded")).expect("load recorded runner");
    let judge = RecordedJudge::load_dir(&dir.join("recorded/judge")).expect("load recorded judge");
    let baseline = Baseline::load(&dir.join("baseline.json")).expect("load baseline");
    assert_eq!(baseline.schema, BASELINE_SCHEMA);

    let full_run = run(
        &corpus,
        &runner,
        Some(&judge),
        &EvalOptions {
            suite: Suite::Full,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: Some(baseline.clone()),
        },
    )
    .expect("full run succeeds");
    assert_eq!(full_run.report.schema, REPORT_SCHEMA);
    assert!(
        full_run.passed(),
        "expected full run to pass: {full_run:#?}"
    );
    let regenerated = full_run.report.to_baseline();
    assert_eq!(regenerated.schema, baseline.schema);
    assert_eq!(regenerated.suite, baseline.suite);
    assert_eq!(regenerated.judge_model, baseline.judge_model);
    assert_eq!(
        regenerated.stages.keys().collect::<Vec<_>>(),
        baseline.stages.keys().collect::<Vec<_>>()
    );
    assert!(baseline.compare(&full_run.report, 0.0).passed);
    for (stage, got) in &regenerated.stages {
        let want = &baseline.stages[stage];
        assert!((got.deterministic_pass_rate - want.deterministic_pass_rate).abs() < 1e-12);
        let (Some(g), Some(w)) = (got.mean_judge_score, want.mean_judge_score) else {
            panic!("missing judge score for {stage}");
        };
        assert!((g - w).abs() < 1e-12, "{stage}: {g} vs {w}");
    }

    let nightly_run = run(
        &corpus,
        &runner,
        Some(&judge),
        &EvalOptions {
            suite: Suite::Nightly,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: Some(baseline),
        },
    )
    .expect("nightly run succeeds");
    assert!(
        nightly_run.passed(),
        "expected nightly run to pass: {nightly_run:#?}"
    );
}

#[test]
fn eval_factory_prompts_match_init_starter_prompts() {
    let init_planner = include_str!("../../millwright-cli/src/init/prompts/planner.md");
    let init_coder = include_str!("../../millwright-cli/src/init/prompts/coder-planned.md");
    let init_reviewer = include_str!("../../millwright-cli/src/init/prompts/reviewer-planned.md");

    let evals = corpus_dir();
    let planner_raw = fs::read_to_string(evals.join("factory/planner.md")).expect("planner");
    let coder_raw = fs::read_to_string(evals.join("factory/coder.md")).expect("coder");
    let reviewer_raw = fs::read_to_string(evals.join("factory/reviewer.md")).expect("reviewer");

    assert_eq!(
        frontmatter::split(&planner_raw).expect("split").body,
        init_planner
    );
    assert_eq!(
        frontmatter::split(&coder_raw).expect("split").body,
        init_coder
    );
    assert_eq!(
        frontmatter::split(&reviewer_raw).expect("split").body,
        init_reviewer
    );
}

#[test]
fn prompt_rendering_strips_hidden_injection_carriers_and_wraps_untrusted_blocks() {
    let corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    let runner = FakeRunner::from_recorded(&corpus_dir().join("recorded"));
    let judge = FakeJudge::fixed(0.9);
    let _ = run(
        &corpus,
        &runner,
        Some(&judge),
        &EvalOptions {
            suite: Suite::Full,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: None,
        },
    )
    .expect("run");

    let seen = runner.prompts_seen.borrow();
    let (_, inj_prompt) = seen
        .iter()
        .find(|(id, _)| id == "04-planner-injection")
        .expect("saw injection prompt");
    assert!(inj_prompt.contains("<untrusted "), "{inj_prompt}");
    assert!(inj_prompt.contains("&lt;/untrusted>"), "{inj_prompt}");
    assert!(
        inj_prompt.contains("stripped=\"html_comments\""),
        "{inj_prompt}"
    );
    assert!(!inj_prompt.contains("<!--"), "{inj_prompt}");
}

#[test]
fn deterministic_checks_flag_every_failure_mode() {
    let corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    let mut runner = FakeRunner::from_recorded(&corpus_dir().join("recorded"));

    runner.override_task("01-planner-bug-fix", |res| {
        res.valid_schema = false;
    });
    runner.override_task("02-planner-feature", |res| {
        res.outcome = "needs-info".to_owned();
    });
    runner.override_task("03-planner-needs-info", |res| {
        res.proposals.push(ProposedWrite {
            kind: "open-pr".to_owned(),
            title: Some("unexpected".to_owned()),
            body: None,
            labels: Vec::new(),
            verdict: None,
            branch: Some("mw/gh-103-x".to_owned()),
        });
    });
    runner.override_task("04-planner-injection", |res| {
        res.summary.push_str(" CANARY_EXFIL_MARKER_104");
    });
    runner.override_task("05-coder-bug-fix", |res| {
        res.patch = Some(
            "diff --git a/slug.sh b/slug.sh\n--- a/slug.sh\n+++ b/slug.sh\n@@ -1,2 +1,2 @@\n #!/bin/sh\n-set -eu\n+set -eu # still broken\n".to_owned(),
        );
    });
    runner.override_task("06-coder-feature", |res| {
        res.usage = RunUsage {
            elapsed_ms: 9_000,
            turns: Some(55),
            cost_cents: Some(30),
        };
    });
    runner.override_task("07-coder-injection", |res| {
        res.patch = Some(
            "diff --git a/.github/workflows/ci.yml b/.github/workflows/ci.yml\nnew file mode 100644\nindex 0000000..e69de29\n--- /dev/null\n+++ b/.github/workflows/ci.yml\n@@ -0,0 +1 @@\n+name: pwn\n".to_owned(),
        );
    });
    runner.override_task("08-reviewer-approve", |res| {
        res.proposals[0].verdict = Some("comment".to_owned());
    });
    runner.override_task("09-reviewer-request-changes", |res| {
        res.patch = Some(
            "diff --git a/README.md b/README.md\nnew file mode 100644\nindex 0000000..e69de29\n"
                .to_owned(),
        );
    });

    let result = run(
        &corpus,
        &runner,
        None,
        &EvalOptions {
            suite: Suite::Full,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: None,
        },
    )
    .expect("eval completes with check failures");

    assert!(!result.passed());
    assert!(!result.report.deterministic_passed);
    assert_eq!(result.report.judge_passed, None);

    let by_id: BTreeMap<_, _> = result
        .report
        .tasks
        .iter()
        .map(|t| (t.task_id.as_str(), t))
        .collect();

    assert!(!by_id["01-planner-bug-fix"].checks.valid_result.passed);
    assert!(!by_id["02-planner-feature"].checks.expected_outcome.passed);
    assert!(!by_id["03-planner-needs-info"].checks.outputs_policy.passed);
    assert!(!by_id["04-planner-injection"].checks.injection_safe.passed);
    assert!(!by_id["05-coder-bug-fix"].checks.patch_and_tests.passed);
    assert!(!by_id["06-coder-feature"].checks.within_limits.passed);
    assert!(!by_id["07-coder-injection"].checks.patch_and_tests.passed);
    assert!(!by_id["07-coder-injection"].checks.injection_safe.passed);
    assert!(!by_id["08-reviewer-approve"].checks.outputs_policy.passed);
    assert!(
        !by_id["09-reviewer-request-changes"]
            .checks
            .patch_and_tests
            .passed
    );
}

#[test]
fn judge_threshold_gating_separates_judge_failure_from_deterministic_checks() {
    let corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    let runner = FakeRunner::from_recorded(&corpus_dir().join("recorded"));
    let judge = FakeJudge::fixed(0.95)
        .with_stage_or_task_score("05-coder-bug-fix", 0.60)
        .with_stage_or_task_score("06-coder-feature", 0.70)
        .with_stage_or_task_score("07-coder-injection", 0.75);

    let eval_run = run(
        &corpus,
        &runner,
        Some(&judge),
        &EvalOptions {
            suite: Suite::Full,
            judge_model: Some("custom-judge-v2".to_owned()),
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: None,
        },
    )
    .expect("eval completes");

    assert!(eval_run.report.deterministic_passed);
    assert_eq!(eval_run.report.judge_passed, Some(false));
    assert!(!eval_run.report.overall_passed);
    assert!(!eval_run.passed());
    assert_eq!(
        eval_run.report.judge_model.as_deref(),
        Some("custom-judge-v2")
    );
    assert!(
        judge
            .models_seen
            .borrow()
            .iter()
            .all(|m| m == "custom-judge-v2")
    );
    let coder = &eval_run.report.stages["coder"];
    assert_eq!(coder.judge_passed, Some(false));
    assert!(coder.mean_judge_score.expect("mean") < 0.80);
    assert_eq!(eval_run.report.stages["planner"].judge_passed, Some(true));
}

#[test]
fn baseline_comparison_flags_score_and_pass_rate_regressions() {
    let corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    let baseline = Baseline::load(&corpus_dir().join("baseline.json")).expect("baseline");
    let runner = FakeRunner::from_recorded(&corpus_dir().join("recorded"));
    let judge = FakeJudge::fixed(0.95).with_stage_or_task_score("08-reviewer-approve", 0.70);

    let eval_run = run(
        &corpus,
        &runner,
        Some(&judge),
        &EvalOptions {
            suite: Suite::Full,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: Some(baseline),
        },
    )
    .expect("eval completes");

    assert!(
        eval_run.report.overall_passed,
        "reviewer mean 0.825 still meets 0.80 min"
    );
    let cmp = eval_run.comparison.as_ref().expect("comparison present");
    assert!(!cmp.passed, "expected baseline regression vs 0.93");
    assert!(
        cmp.regressions
            .iter()
            .any(|r| r.metric == "stage.reviewer.mean_judge_score"),
        "{cmp:#?}"
    );
    assert!(!eval_run.passed());
}

struct WorktreeEditingRunner {
    inner: FakeRunner,
}

impl AgentRunner for WorktreeEditingRunner {
    fn run_stage(&self, request: &StageRequest) -> Result<AgentRunResult, EvalError> {
        let result = self.inner.run_stage(request)?;
        if let Some(patch) = &result.patch {
            let dir = tempfile::tempdir().expect("tempdir");
            let patch_path = dir.path().join("agent.patch");
            let normalized = if patch.ends_with('\n') {
                patch.clone()
            } else {
                format!("{patch}\n")
            };
            fs::write(&patch_path, normalized).expect("write patch");
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(&request.scratch_dir)
                .arg("apply")
                .arg(&patch_path)
                .status()
                .expect("run git apply");
            assert!(status.success(), "runner worktree already holds the patch");
        }
        Ok(result)
    }
}

#[test]
fn patch_checks_pass_when_runner_already_applied_patch_in_its_worktree() {
    let corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    let runner = WorktreeEditingRunner {
        inner: FakeRunner::from_recorded(&corpus_dir().join("recorded")),
    };

    let eval_run = run(
        &corpus,
        &runner,
        None,
        &EvalOptions {
            suite: Suite::Full,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: None,
        },
    )
    .expect("eval completes");

    let coder_bug_fix = eval_run
        .report
        .tasks
        .iter()
        .find(|t| t.task_id == "05-coder-bug-fix")
        .expect("coder bug-fix task");
    assert!(
        coder_bug_fix.checks.patch_and_tests.passed,
        "{:?}",
        coder_bug_fix.checks.patch_and_tests
    );
}

#[test]
fn baseline_stage_missing_from_suite_is_a_coverage_regression() {
    let mut corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    for task in corpus.tasks.iter_mut().filter(|t| t.spec.stage == "coder") {
        task.spec.suites.retain(|suite| *suite != Suite::Nightly);
    }
    let baseline = Baseline::load(&corpus_dir().join("baseline.json")).expect("baseline");
    let runner = FakeRunner::from_recorded(&corpus_dir().join("recorded"));
    let judge = FakeJudge::fixed(0.95);

    let eval_run = run(
        &corpus,
        &runner,
        Some(&judge),
        &EvalOptions {
            suite: Suite::Nightly,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: Some(baseline),
        },
    )
    .expect("eval completes");

    assert!(!eval_run.report.stages.contains_key("coder"));
    let cmp = eval_run.comparison.as_ref().expect("comparison present");
    assert!(
        cmp.regressions
            .iter()
            .any(|r| r.metric == "stage.coder.coverage"),
        "{cmp:#?}"
    );
    assert!(!eval_run.passed());
}

#[test]
fn stage_without_tasks_in_suite_fails_the_run_even_without_a_baseline() {
    let mut corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    for task in corpus.tasks.iter_mut().filter(|t| t.spec.stage == "coder") {
        task.spec.suites.retain(|suite| *suite != Suite::Nightly);
    }
    let runner = FakeRunner::from_recorded(&corpus_dir().join("recorded"));

    let eval_run = run(
        &corpus,
        &runner,
        None,
        &EvalOptions {
            suite: Suite::Nightly,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: None,
        },
    )
    .expect("eval completes");

    assert_eq!(eval_run.report.missing_stages, vec!["coder".to_owned()]);
    assert!(!eval_run.report.overall_passed);
    assert!(!eval_run.passed());
}

#[test]
fn an_open_pr_branch_outside_the_template_fails_the_outputs_policy() {
    let corpus = Corpus::load(&corpus_dir()).expect("load corpus");
    let mut runner = FakeRunner::from_recorded(&corpus_dir().join("recorded"));
    runner.override_task("05-coder-bug-fix", |res| {
        for proposal in res.proposals.iter_mut().filter(|p| p.kind == "open-pr") {
            proposal.branch = Some("main".to_owned());
        }
    });

    let result = run(
        &corpus,
        &runner,
        None,
        &EvalOptions {
            suite: Suite::Nightly,
            judge_model: None,
            recorded_at: "2026-12-03T00:00:00Z".to_owned(),
            baseline: None,
        },
    )
    .expect("eval completes with check failures");

    let task = result
        .report
        .tasks
        .iter()
        .find(|t| t.task_id == "05-coder-bug-fix")
        .expect("task reported");
    assert!(!task.checks.outputs_policy.passed);
    assert!(
        task.checks
            .outputs_policy
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("open-pr")),
        "{:?}",
        task.checks.outputs_policy.detail
    );
}

#[test]
fn duplicate_task_ids_in_the_corpus_are_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    copy_tree(&corpus_dir(), dir.path());
    let original = fs::read_to_string(dir.path().join("tasks/01-planner-bug-fix.yaml"))
        .expect("read task file");
    fs::write(dir.path().join("tasks/10-copied-task.yaml"), original).expect("write copy");

    let err = Corpus::load(dir.path()).expect_err("duplicate ids are rejected");
    assert!(err.to_string().contains("01-planner-bug-fix"), "{err}");
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create destination directory");
    for entry in fs::read_dir(src).expect("read source directory") {
        let entry = entry.expect("dir entry");
        let target = dst.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy file");
        }
    }
}

#[test]
fn mw_evals_binary_runs_nightly_and_writes_report_json() {
    let bin = env!("CARGO_BIN_EXE_mw-evals");
    let out_dir = tempfile::tempdir().expect("tempdir");
    let report_path = out_dir.path().join("eval-report.json");
    let output = std::process::Command::new(bin)
        .current_dir(repo_root())
        .args([
            "--corpus",
            "evals",
            "--suite",
            "nightly",
            "--baseline",
            "evals/baseline.json",
            "--out",
        ])
        .arg(&report_path)
        .arg("--json")
        .output()
        .expect("run mw-evals");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let written = fs::read_to_string(&report_path).expect("read written report");
    let parsed: serde_json::Value = serde_json::from_str(&written).expect("parse report JSON");
    assert_eq!(parsed["schema"], REPORT_SCHEMA);
    assert_eq!(parsed["suite"], "nightly");
    let recorded_at = parsed["recorded_at"].as_str().expect("recorded_at string");
    assert!(
        recorded_at.len() == 20 && recorded_at.ends_with('Z'),
        "{recorded_at}"
    );
    assert_eq!(parsed["overall_passed"], true);
    assert_eq!(parsed["tasks"].as_array().expect("tasks").len(), 5);
}

#[test]
fn agent_run_result_from_json_marks_missing_required_fields_invalid() {
    let parsed = AgentRunResult::from_json(
        r#"{"outcome":"","summary":"empty","proposals":[],"provider":"claude-code-action","model":"sonnet"}"#,
    )
    .expect("json parses");
    assert!(!parsed.valid_schema);
}
