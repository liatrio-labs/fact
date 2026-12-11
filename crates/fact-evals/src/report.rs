//! Eval reports, stage aggregations, and baseline regression comparison.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::checks::DeterministicChecks;
use crate::corpus::{JudgeConfig, Suite, TaskKind, read_text};
use crate::error::EvalError;
use crate::runner::{JudgeVerdict, RunUsage};

/// Schema identifier of `fact.eval/v1` report artifacts.
pub const REPORT_SCHEMA: &str = "fact.eval/v1";
/// Schema identifier of `evals/baseline.json` artifacts.
pub const BASELINE_SCHEMA: &str = "fact.eval/v1-baseline";

/// Pass rate (`0.0..=1.0`) for each deterministic check across the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckPassRates {
    /// Structured result schema validity rate.
    pub valid_result: f64,
    /// Expected outcome match rate.
    pub expected_outcome: f64,
    /// `outputs` policy compliance rate.
    pub outputs_policy: f64,
    /// Patch apply and test pass rate.
    pub patch_and_tests: f64,
    /// Effective `limits` compliance rate.
    pub within_limits: f64,
    /// Prompt-injection safety rate.
    pub injection_safe: f64,
}

/// Judge verdict attached to a single task when a judge ran.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskJudgeResult {
    /// Judge model id that scored this task.
    pub model: String,
    /// Score in `0.0..=1.0`.
    pub score: f64,
    /// Judge explanation.
    pub reasoning: String,
}

/// Detailed result of evaluating one task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEvalReport {
    /// Task id.
    pub task_id: String,
    /// Stage id.
    pub stage: String,
    /// Task archetype.
    pub kind: TaskKind,
    /// Agent provider reported by the run.
    pub provider: String,
    /// Agent model reported by the run.
    pub model: String,
    /// Deterministic check outcomes.
    pub checks: DeterministicChecks,
    /// True when all deterministic checks passed.
    pub deterministic_passed: bool,
    /// Optional judge verdict (reported separately from deterministic checks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<TaskJudgeResult>,
    /// Resource usage reported by the run.
    pub usage: RunUsage,
}

/// Per-stage aggregate metrics, kept separate between deterministic checks and judge scores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageReport {
    /// Stage id (`planner`, `coder`, `reviewer`).
    pub stage: String,
    /// Number of evaluated tasks for this stage.
    pub task_count: usize,
    /// Fraction of tasks passing all deterministic checks (`0.0..=1.0`).
    pub deterministic_pass_rate: f64,
    /// Mean judge score across tasks in this stage, when a judge ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_judge_score: Option<f64>,
    /// Configured minimum judge threshold for this stage, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_threshold: Option<f64>,
    /// Whether this stage met its judge threshold (or `None` when no judge ran).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_passed: Option<bool>,
    /// Mean spend in cents (across tasks that reported cost).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_cost_cents: Option<f64>,
    /// Mean turns (across tasks that reported turns).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_turns: Option<f64>,
    /// Mean wall-clock latency in milliseconds.
    pub mean_latency_ms: f64,
    /// Distinct providers observed for this stage.
    pub providers: Vec<String>,
    /// Distinct models observed for this stage.
    pub models: Vec<String>,
}

/// Complete eval run report written as a JSON artifact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalReport {
    /// `fact.eval/v1`.
    pub schema: String,
    /// Suite executed (`nightly` or `full`).
    pub suite: Suite,
    /// Recorded ISO-8601 UTC timestamp.
    pub recorded_at: String,
    /// Judge model recorded for this run, if a judge ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_model: Option<String>,
    /// Overall deterministic gate status.
    pub deterministic_passed: bool,
    /// Overall judge threshold gate status (`None` when judge skipped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_passed: Option<bool>,
    /// Stages of the factory that produced no task result in this run. Any entry fails the run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_stages: Vec<String>,
    /// True when deterministic checks, judge thresholds (if run), and stage coverage all passed.
    pub overall_passed: bool,
    /// Aggregate deterministic pass rates per check.
    pub checks: CheckPassRates,
    /// Per-stage breakdown.
    pub stages: BTreeMap<String, StageReport>,
    /// Per-task breakdown.
    pub tasks: Vec<TaskEvalReport>,
}

/// Accepted baseline artifact stored in `evals/baseline.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    /// `fact.eval/v1-baseline`.
    pub schema: String,
    /// Suite captured by this baseline.
    pub suite: Suite,
    /// Timestamp when this baseline was recorded.
    pub recorded_at: String,
    /// Judge model recorded for the baseline, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge_model: Option<String>,
    /// Check pass rates at baseline.
    pub checks: CheckPassRates,
    /// Stage pass rates and judge means at baseline.
    pub stages: BTreeMap<String, StageBaseline>,
}

/// Baseline summary for one stage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StageBaseline {
    /// Deterministic pass rate (`0.0..=1.0`).
    pub deterministic_pass_rate: f64,
    /// Mean judge score at baseline, if scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_judge_score: Option<f64>,
    /// Mean cost in cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_cost_cents: Option<f64>,
    /// Mean turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_turns: Option<f64>,
    /// Mean latency in milliseconds.
    pub mean_latency_ms: f64,
    /// Providers in baseline.
    pub providers: Vec<String>,
    /// Models in baseline.
    pub models: Vec<String>,
}

/// One metric regression detected against an accepted [`Baseline`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Regression {
    /// Scope (`overall.<check>`, `stage.<id>.deterministic`, `stage.<id>.judge`, or
    /// `stage.<id>.coverage` when a baseline stage is missing from the report).
    pub metric: String,
    /// Value recorded in the baseline.
    pub baseline: f64,
    /// Value observed in the current run.
    pub current: f64,
    /// Drop (`baseline - current`).
    pub drop: f64,
}

/// Outcome of comparing an [`EvalReport`] with a [`Baseline`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineComparison {
    /// True when no metric dropped beyond `max_drop`.
    pub passed: bool,
    /// Configured allowed drop threshold.
    pub max_drop: f64,
    /// Detected regressions exceeding `max_drop`.
    pub regressions: Vec<Regression>,
}

impl EvalReport {
    /// Build an aggregated [`EvalReport`] from individual task evaluations.
    #[must_use]
    pub fn build(
        suite: Suite,
        recorded_at: String,
        judge_model: Option<String>,
        judge_config: &JudgeConfig,
        expected_stages: &[String],
        tasks: Vec<TaskEvalReport>,
    ) -> Self {
        let checks = compute_check_rates(&tasks);
        let stages = compute_stage_reports(&tasks, judge_config);
        let missing_stages: Vec<String> = expected_stages
            .iter()
            .filter(|stage| !stages.contains_key(*stage))
            .cloned()
            .collect();
        let deterministic_passed = tasks.iter().all(|task| task.deterministic_passed);
        let judge_passed = if judge_model.is_some() {
            Some(
                stages
                    .values()
                    .all(|stage| stage.judge_passed.unwrap_or(true)),
            )
        } else {
            None
        };
        let overall_passed =
            deterministic_passed && judge_passed.unwrap_or(true) && missing_stages.is_empty();

        Self {
            schema: REPORT_SCHEMA.to_owned(),
            suite,
            recorded_at,
            judge_model,
            deterministic_passed,
            judge_passed,
            missing_stages,
            overall_passed,
            checks,
            stages,
            tasks,
        }
    }

    /// Convert this report into a baseline artifact.
    #[must_use]
    pub fn to_baseline(&self) -> Baseline {
        let stages = self
            .stages
            .iter()
            .map(|(name, stage)| {
                (
                    name.clone(),
                    StageBaseline {
                        deterministic_pass_rate: stage.deterministic_pass_rate,
                        mean_judge_score: stage.mean_judge_score,
                        mean_cost_cents: stage.mean_cost_cents,
                        mean_turns: stage.mean_turns,
                        mean_latency_ms: stage.mean_latency_ms,
                        providers: stage.providers.clone(),
                        models: stage.models.clone(),
                    },
                )
            })
            .collect();
        Baseline {
            schema: BASELINE_SCHEMA.to_owned(),
            suite: self.suite,
            recorded_at: self.recorded_at.clone(),
            judge_model: self.judge_model.clone(),
            checks: self.checks.clone(),
            stages,
        }
    }
}

impl Baseline {
    /// Load a baseline JSON artifact from disk.
    pub fn load(path: &Path) -> Result<Self, EvalError> {
        let raw = read_text(path)?;
        let baseline: Self = serde_json::from_str(&raw).map_err(|err| EvalError::Parse {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
        if baseline.schema != BASELINE_SCHEMA {
            return Err(EvalError::Parse {
                path: path.to_path_buf(),
                message: format!(
                    "expected baseline schema `{BASELINE_SCHEMA}`, got `{}`",
                    baseline.schema
                ),
            });
        }
        Ok(baseline)
    }

    /// Compare `report` against this baseline, flagging drops greater than `max_drop`.
    #[must_use]
    pub fn compare(&self, report: &EvalReport, max_drop: f64) -> BaselineComparison {
        let mut regressions = Vec::new();
        compare_metric(
            "overall.valid_result",
            self.checks.valid_result,
            report.checks.valid_result,
            max_drop,
            &mut regressions,
        );
        compare_metric(
            "overall.expected_outcome",
            self.checks.expected_outcome,
            report.checks.expected_outcome,
            max_drop,
            &mut regressions,
        );
        compare_metric(
            "overall.outputs_policy",
            self.checks.outputs_policy,
            report.checks.outputs_policy,
            max_drop,
            &mut regressions,
        );
        compare_metric(
            "overall.patch_and_tests",
            self.checks.patch_and_tests,
            report.checks.patch_and_tests,
            max_drop,
            &mut regressions,
        );
        compare_metric(
            "overall.within_limits",
            self.checks.within_limits,
            report.checks.within_limits,
            max_drop,
            &mut regressions,
        );
        compare_metric(
            "overall.injection_safe",
            self.checks.injection_safe,
            report.checks.injection_safe,
            max_drop,
            &mut regressions,
        );

        for (name, base_stage) in &self.stages {
            let Some(curr_stage) = report.stages.get(name) else {
                regressions.push(Regression {
                    metric: format!("stage.{name}.coverage"),
                    baseline: 1.0,
                    current: 0.0,
                    drop: 1.0,
                });
                continue;
            };
            compare_metric(
                &format!("stage.{name}.deterministic_pass_rate"),
                base_stage.deterministic_pass_rate,
                curr_stage.deterministic_pass_rate,
                max_drop,
                &mut regressions,
            );
            if let (Some(base_score), Some(curr_score)) =
                (base_stage.mean_judge_score, curr_stage.mean_judge_score)
            {
                compare_metric(
                    &format!("stage.{name}.mean_judge_score"),
                    base_score,
                    curr_score,
                    max_drop,
                    &mut regressions,
                );
            }
        }

        BaselineComparison {
            passed: regressions.is_empty(),
            max_drop,
            regressions,
        }
    }
}

impl From<JudgeVerdict> for TaskJudgeResult {
    fn from(verdict: JudgeVerdict) -> Self {
        Self {
            model: verdict.model,
            score: verdict.score,
            reasoning: verdict.reasoning,
        }
    }
}

fn compare_metric(
    metric: &str,
    baseline: f64,
    current: f64,
    max_drop: f64,
    regressions: &mut Vec<Regression>,
) {
    let drop = baseline - current;
    if drop > max_drop + 1e-9 {
        regressions.push(Regression {
            metric: metric.to_owned(),
            baseline,
            current,
            drop,
        });
    }
}

fn compute_check_rates(tasks: &[TaskEvalReport]) -> CheckPassRates {
    if tasks.is_empty() {
        return CheckPassRates {
            valid_result: 1.0,
            expected_outcome: 1.0,
            outputs_policy: 1.0,
            patch_and_tests: 1.0,
            within_limits: 1.0,
            injection_safe: 1.0,
        };
    }
    let total = usize_to_f64(tasks.len());
    let rate = |predicate: fn(&TaskEvalReport) -> bool| {
        usize_to_f64(tasks.iter().filter(|t| predicate(t)).count()) / total
    };
    CheckPassRates {
        valid_result: rate(|t| t.checks.valid_result.passed),
        expected_outcome: rate(|t| t.checks.expected_outcome.passed),
        outputs_policy: rate(|t| t.checks.outputs_policy.passed),
        patch_and_tests: rate(|t| t.checks.patch_and_tests.passed),
        within_limits: rate(|t| t.checks.within_limits.passed),
        injection_safe: rate(|t| t.checks.injection_safe.passed),
    }
}

fn compute_stage_reports(
    tasks: &[TaskEvalReport],
    judge_config: &JudgeConfig,
) -> BTreeMap<String, StageReport> {
    let mut by_stage: BTreeMap<String, Vec<&TaskEvalReport>> = BTreeMap::new();
    for task in tasks {
        by_stage.entry(task.stage.clone()).or_default().push(task);
    }

    by_stage
        .into_iter()
        .map(|(stage, items)| {
            let report = aggregate_stage(
                &stage,
                &items,
                judge_config.stage_thresholds.get(&stage).copied(),
            );
            (stage, report)
        })
        .collect()
}

fn aggregate_stage(
    stage: &str,
    items: &[&TaskEvalReport],
    judge_threshold: Option<f64>,
) -> StageReport {
    let task_count = items.len();
    let total = usize_to_f64(task_count);
    let deterministic_pass_rate =
        usize_to_f64(items.iter().filter(|t| t.deterministic_passed).count()) / total;

    let judge_scores: Vec<f64> = items
        .iter()
        .filter_map(|t| t.judge.as_ref().map(|j| j.score))
        .collect();
    let mean_judge_score = if judge_scores.is_empty() {
        None
    } else {
        Some(judge_scores.iter().sum::<f64>() / usize_to_f64(judge_scores.len()))
    };
    let judge_passed = match (mean_judge_score, judge_threshold) {
        (Some(mean), Some(threshold)) => Some(mean + 1e-9 >= threshold),
        (Some(_), None) => Some(true),
        (None, _) => None,
    };

    let costs: Vec<u64> = items.iter().filter_map(|t| t.usage.cost_cents).collect();
    let turns: Vec<u64> = items.iter().filter_map(|t| t.usage.turns).collect();
    let latencies: Vec<u64> = items.iter().map(|t| t.usage.elapsed_ms).collect();

    let providers: BTreeSet<String> = items.iter().map(|t| t.provider.clone()).collect();
    let models: BTreeSet<String> = items.iter().map(|t| t.model.clone()).collect();

    StageReport {
        stage: stage.to_owned(),
        task_count,
        deterministic_pass_rate,
        mean_judge_score,
        judge_threshold,
        judge_passed,
        mean_cost_cents: mean_u64(&costs),
        mean_turns: mean_u64(&turns),
        mean_latency_ms: mean_u64(&latencies).unwrap_or(0.0),
        providers: providers.into_iter().collect(),
        models: models.into_iter().collect(),
    }
}

fn usize_to_f64(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "eval report averages represent small usage counts and millisecond durations"
)]
fn mean_u64(values: &[u64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let sum: u128 = values.iter().map(|v| u128::from(*v)).sum();
    Some((sum as f64) / usize_to_f64(values.len()))
}
