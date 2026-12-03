//! Orchestrates rendering prompts, running stages in scratch repositories, running
//! deterministic checks, optional LLM judging, and baseline comparison.

use millwright_config::inherit::EffectiveAgent;
use millwright_config::outputs::rules_for;
use millwright_config::plan::agent_shape;
use millwright_config::prompt::render;
use millwright_run::limits::{LimitTexts, RunLimits};
use millwright_run::outputs::Policy as OutputPolicy;

use crate::checks::{ScratchRepo, evaluate_deterministic};
use crate::corpus::{Corpus, EvalTask, Suite};
use crate::error::EvalError;
use crate::report::{Baseline, BaselineComparison, EvalReport, TaskEvalReport, TaskJudgeResult};
use crate::runner::{AgentRunner, Judge, JudgeRequest, StageRequest};

/// Options controlling one eval harness run.
#[derive(Debug, Clone)]
pub struct EvalOptions {
    /// Corpus suite (`nightly` or `full`).
    pub suite: Suite,
    /// Optional judge model override (`--judge-model`). Uses `corpus.yaml` when `None`.
    pub judge_model: Option<String>,
    /// Fixed ISO-8601 timestamp recorded into the report artifact.
    pub recorded_at: String,
    /// Optional baseline to compare the run against.
    pub baseline: Option<Baseline>,
}

/// Complete output of running [`run`].
#[derive(Debug, Clone)]
pub struct EvalRun {
    /// Generated JSON report.
    pub report: EvalReport,
    /// Comparison against `options.baseline`, when provided.
    pub comparison: Option<BaselineComparison>,
}

impl EvalRun {
    /// True when deterministic checks, judge stage thresholds (if run), and baseline
    /// regression checks all pass.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.report.overall_passed
            && self
                .comparison
                .as_ref()
                .is_none_or(|comparison| comparison.passed)
    }
}

/// Execute `options.suite` of `corpus` using `runner` and optional `judge`.
pub fn run(
    corpus: &Corpus,
    runner: &dyn AgentRunner,
    judge: Option<&dyn Judge>,
    options: &EvalOptions,
) -> Result<EvalRun, EvalError> {
    let selected = corpus.tasks_for_suite(options.suite);
    if selected.is_empty() {
        return Err(EvalError::InvalidCorpus(format!(
            "no tasks match suite `{}`",
            options.suite.as_str()
        )));
    }

    let judge_model = judge.map(|_| {
        options
            .judge_model
            .clone()
            .unwrap_or_else(|| corpus.judge.model.clone())
    });

    let mut task_reports = Vec::with_capacity(selected.len());
    for task in selected {
        let report = run_task(corpus, task, runner, judge, judge_model.as_deref())?;
        task_reports.push(report);
    }

    let expected_stages: Vec<String> = corpus.stages.keys().cloned().collect();
    let report = EvalReport::build(
        options.suite,
        options.recorded_at.clone(),
        judge_model,
        &corpus.judge,
        &expected_stages,
        task_reports,
    );
    let comparison = options
        .baseline
        .as_ref()
        .map(|baseline| baseline.compare(&report, corpus.judge.regression_threshold));

    Ok(EvalRun { report, comparison })
}

fn run_task(
    corpus: &Corpus,
    task: &EvalTask,
    runner: &dyn AgentRunner,
    judge: Option<&dyn Judge>,
    judge_model: Option<&str>,
) -> Result<TaskEvalReport, EvalError> {
    let stage = corpus
        .stages
        .get(&task.spec.stage)
        .ok_or_else(|| EvalError::InvalidCorpus(format!("missing stage `{}`", task.spec.stage)))?;
    let context = task.prompt_context(
        &corpus.factory_name,
        &corpus.repo_full_name,
        &stage.effective,
    );
    let rendered_prompt =
        render(&stage.prompt_body, &context).map_err(|source| EvalError::Prompt {
            task_id: task.spec.id.clone(),
            source,
        })?;

    let rules = rules_for(&stage.effective);
    let policy = OutputPolicy::from_agent(&agent_shape(&stage.effective));
    let limits = resolve_limits(&stage.effective)?;
    let runner_worktree = ScratchRepo::init_from(&task.fixture_dir)?;
    let scratch = ScratchRepo::init_from(&task.fixture_dir)?;

    let request = StageRequest {
        task_id: task.spec.id.clone(),
        stage: task.spec.stage.clone(),
        task_kind: task.spec.kind,
        rendered_prompt: rendered_prompt.clone(),
        scratch_dir: runner_worktree.path.clone(),
        limits,
        allowed_outputs: rules.clone(),
    };
    let result = runner.run_stage(&request)?;
    let checks = evaluate_deterministic(task, &policy, &limits, &result, &scratch);
    let deterministic_passed = checks.all_passed();

    let judge_result = match (judge, judge_model) {
        (Some(judge), Some(model)) => {
            let rubric = corpus
                .rubrics
                .get(&task.spec.stage)
                .cloned()
                .unwrap_or_default();
            let verdict = judge.score(&JudgeRequest {
                task_id: task.spec.id.clone(),
                model: model.to_owned(),
                stage: task.spec.stage.clone(),
                rubric,
                rendered_prompt,
                reference: task.spec.reference.clone(),
                result: result.clone(),
            })?;
            if !(0.0..=1.0).contains(&verdict.score) {
                return Err(EvalError::Execution(format!(
                    "judge score {} for task `{}` must be between 0.0 and 1.0",
                    verdict.score, task.spec.id
                )));
            }
            Some(TaskJudgeResult::from(verdict))
        }
        _ => None,
    };

    Ok(TaskEvalReport {
        task_id: task.spec.id.clone(),
        stage: task.spec.stage.clone(),
        kind: task.spec.kind,
        provider: result.provider,
        model: result.model,
        checks,
        deterministic_passed,
        judge: judge_result,
        usage: result.usage,
    })
}

fn resolve_limits(effective: &EffectiveAgent) -> Result<RunLimits, EvalError> {
    let timeout = effective.setting_scalar(&["limits", "timeout"]);
    let max_turns = effective.setting_scalar(&["limits", "max-turns"]);
    let budget = effective.setting_scalar(&["limits", "budget"]);
    let cooldown = effective.setting_scalar(&["limits", "cooldown"]);
    let texts = LimitTexts {
        timeout: timeout.as_deref(),
        max_turns: max_turns.as_deref(),
        budget: budget.as_deref(),
        cooldown: cooldown.as_deref(),
    };
    RunLimits::resolve(&texts).map_err(|source| EvalError::Limits {
        stage: effective.id.clone(),
        source,
    })
}
