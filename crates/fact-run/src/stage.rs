//! Stage transition protocol (`docs/specs/0005-state-and-reconcile.md`, "Run-time transition
//! protocol") as pure functions over the task record, stage marker, and clock.
//!
//! Every `fact run stage` phase and `fact reconcile` recovery check decides from the current
//! state here, writes intent before work, and moves the stage marker last.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::limits::{RunLimits, Seconds, cooldown_over, deadline, timed_out};
use crate::phase::{Outcome, Phase, PhaseEvent, PhaseStep, step};
use crate::record::{TaskRecord, WriteRecord};
use crate::status::{Status, TaskEvent, next_status};
use crate::time::{format_utc, parse_utc};

/// Which job of a stage is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobPhase {
    Prepare,
    Agent,
    Collect,
    Finish,
}

impl JobPhase {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Agent => "agent",
            Self::Collect => "collect",
            Self::Finish => "finish",
        }
    }
}

impl fmt::Display for JobPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `next` output that `prepare` emits to `$GITHUB_OUTPUT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NextJob {
    None,
    Agent,
    Finish,
}

impl NextJob {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Agent => "agent",
            Self::Finish => "finish",
        }
    }
}

/// One valid downstream edge from a stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageRoute<'a> {
    pub outcome: &'a str,
    pub to: &'a str,
    pub max_loops: Option<u64>,
}

/// Static configuration of one stage needed by the pure protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageConfig<'a> {
    pub id: &'a str,
    pub provider: &'a str,
    pub has_approval_before: bool,
    pub has_approval_after: bool,
    pub limits: RunLimits,
    pub routes: &'a [StageRoute<'a>],
}

/// What `prepare` should do after inspecting current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareDecision {
    Ignore(String),
    AskApprovalBefore,
    RunBeforeHooks,
    PassThroughFinish,
}

/// What `agent` should do after inspecting current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentDecision {
    Ignore(String),
    Run,
}

/// What `finish` should do after inspecting current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishDecision {
    Ignore(String),
    ApplyAgentResult,
    ResumeBeforeRejected,
    ResumeAfterApproval,
    ResumeAfterRejected,
    ResumeAfterChangesRequested,
}

/// Normalized result produced by `collect` (`.fact/result/result.json`) and consumed by `finish`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentResult {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<WriteRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
}

/// Final outcome of `finish`.
#[derive(Debug, Clone, PartialEq)]
pub struct FinishOutcome {
    pub record: TaskRecord,
    pub emitted_outcome: Option<String>,
    pub move_marker_to: Option<String>,
    pub disposition: FinishDisposition,
}

/// How `finish` left the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishDisposition {
    WaitApprovalAfter,
    WaitNeedsInfo,
    TriggeredStage,
    Done,
    Failed,
}

/// Errors returned when a pure stage transition violates the phase or status machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageTransitionError {
    Phase(String),
    Status(String),
}

impl fmt::Display for StageTransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Phase(msg) | Self::Status(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for StageTransitionError {}

/// Step 3 admission for `prepare`.
#[must_use]
pub fn decide_prepare(
    marker: Option<&str>,
    record: Option<&TaskRecord>,
    config: &StageConfig<'_>,
    now: Seconds,
) -> PrepareDecision {
    if let Some(reason) = common_reject(marker, record, config.id) {
        return PrepareDecision::Ignore(reason);
    }
    let Some(record) = record else {
        return PrepareDecision::Ignore("the task is not in the factory".to_owned());
    };
    let current = record.stages.get(config.id);
    match record.phase {
        None => {
            if record.status == Status::Queued {
                return PrepareDecision::Ignore(
                    "the task is queued waiting for factory capacity".to_owned(),
                );
            }
            if record.status == Status::Waiting {
                return PrepareDecision::Ignore("the task is waiting".to_owned());
            }
            if current
                .is_some_and(|stage| stage.attempts >= record.attempt && stage.outcome.is_some())
            {
                return PrepareDecision::Ignore(
                    "this attempt is already recorded as finished".to_owned(),
                );
            }
            match Phase::start(config.has_approval_before) {
                Phase::ApprovalBefore => PrepareDecision::AskApprovalBefore,
                Phase::HooksBefore => PrepareDecision::RunBeforeHooks,
                _ => PrepareDecision::Ignore("unexpected initial phase".to_owned()),
            }
        }
        Some(Phase::ApprovalBefore) => {
            if record.status == Status::Running
                && current.and_then(|s| s.approval_before.as_ref()).is_some()
                && step(Phase::ApprovalBefore, PhaseEvent::Approved).is_ok()
            {
                PrepareDecision::RunBeforeHooks
            } else if record.status == Status::Running
                && current.and_then(|s| s.outcome.as_deref()) == Some("rejected")
                && step(Phase::ApprovalBefore, PhaseEvent::Rejected).is_ok()
            {
                PrepareDecision::PassThroughFinish
            } else {
                PrepareDecision::Ignore("waiting for approval before the stage".to_owned())
            }
        }
        Some(Phase::HooksBefore) => match record.status {
            Status::Queued => {
                let last_ended = current
                    .and_then(|s| s.last_run_ended_at.as_deref())
                    .and_then(parse_utc);
                if cooldown_over(last_ended, &config.limits, now) {
                    PrepareDecision::RunBeforeHooks
                } else {
                    PrepareDecision::Ignore("cooling down before the next run".to_owned())
                }
            }
            Status::Running => PrepareDecision::RunBeforeHooks,
            _ => PrepareDecision::Ignore("the task is not running".to_owned()),
        },
        Some(Phase::Agent) => {
            if record.status == Status::Waiting {
                PrepareDecision::Ignore("waiting for a reply".to_owned())
            } else if record.status == Status::Running
                && current.and_then(|s| s.outcome.as_deref()) == Some("needs-info")
            {
                // Resumed by a human reply to a `needs-info` pause.
                PrepareDecision::RunBeforeHooks
            } else {
                PrepareDecision::Ignore("the agent phase is already running".to_owned())
            }
        }
        Some(Phase::Outputs | Phase::HooksAfter) => {
            if record.status == Status::Running {
                PrepareDecision::PassThroughFinish
            } else {
                PrepareDecision::Ignore("the task is not running".to_owned())
            }
        }
        Some(Phase::ApprovalAfter) => {
            if record.status != Status::Running {
                return PrepareDecision::Ignore("waiting for approval after the stage".to_owned());
            }
            let approved = current.and_then(|s| s.approval_after.as_ref()).is_some();
            let rejected = current.and_then(|s| s.outcome.as_deref()) == Some("rejected");
            let changes_requested =
                current.and_then(|s| s.outcome.as_deref()) == Some("changes-requested");
            if approved || rejected || changes_requested {
                PrepareDecision::PassThroughFinish
            } else {
                PrepareDecision::Ignore("waiting for approval after the stage".to_owned())
            }
        }
    }
}

/// Step 3 admission for `agent`.
#[must_use]
pub fn decide_agent(
    marker: Option<&str>,
    record: Option<&TaskRecord>,
    stage_id: &str,
) -> AgentDecision {
    if let Some(reason) = common_reject(marker, record, stage_id) {
        return AgentDecision::Ignore(reason);
    }
    let Some(record) = record else {
        return AgentDecision::Ignore("the task is not in the factory".to_owned());
    };
    if record.status != Status::Running {
        return AgentDecision::Ignore(format!("the task status is `{}`", record.status));
    }
    if record.phase != Some(Phase::Agent) {
        return AgentDecision::Ignore("the stage is not in the agent phase".to_owned());
    }
    AgentDecision::Run
}

/// Step 3 admission for `finish`.
#[must_use]
pub fn decide_finish(
    marker: Option<&str>,
    record: Option<&TaskRecord>,
    stage_id: &str,
) -> FinishDecision {
    if let Some(reason) = common_reject(marker, record, stage_id) {
        return FinishDecision::Ignore(reason);
    }
    let Some(record) = record else {
        return FinishDecision::Ignore("the task is not in the factory".to_owned());
    };
    if record.status != Status::Running {
        return FinishDecision::Ignore(format!("the task status is `{}`", record.status));
    }
    let current = record.stages.get(stage_id);
    match record.phase {
        Some(Phase::ApprovalBefore) => {
            if current.and_then(|s| s.outcome.as_deref()) == Some("rejected") {
                FinishDecision::ResumeBeforeRejected
            } else {
                FinishDecision::Ignore("waiting for approval before the stage".to_owned())
            }
        }
        Some(Phase::Agent | Phase::Outputs | Phase::HooksAfter) => FinishDecision::ApplyAgentResult,
        Some(Phase::ApprovalAfter) => {
            if current.and_then(|s| s.approval_after.as_ref()).is_some() {
                FinishDecision::ResumeAfterApproval
            } else if current.and_then(|s| s.outcome.as_deref()) == Some("rejected") {
                FinishDecision::ResumeAfterRejected
            } else if current.and_then(|s| s.outcome.as_deref()) == Some("changes-requested") {
                FinishDecision::ResumeAfterChangesRequested
            } else {
                FinishDecision::Ignore("waiting for approval after the stage".to_owned())
            }
        }
        _ => FinishDecision::Ignore("the stage is not ready to finish".to_owned()),
    }
}

fn common_reject(
    marker: Option<&str>,
    record: Option<&TaskRecord>,
    stage_id: &str,
) -> Option<String> {
    let record = record?;
    if record.status.is_terminal() {
        return Some("the task is already finished".to_owned());
    }
    if record.status == Status::Paused {
        return Some("the task is paused".to_owned());
    }
    if record.status == Status::Failed {
        return Some("the task is failed".to_owned());
    }
    if record.stage != stage_id {
        return Some(format!("the task is at stage `{}`", record.stage));
    }
    if let Some(shown) = marker
        && shown != stage_id
        && shown != "queued"
    {
        return Some(format!("the stage marker points to `{shown}`"));
    }
    None
}

/// Step 4 intent write before asking `approval.before`.
pub fn begin_approval_before(
    record: &TaskRecord,
    now: Seconds,
) -> Result<TaskRecord, StageTransitionError> {
    let mut updated = record.clone();
    updated.phase = Some(Phase::ApprovalBefore);
    updated.status = next_status(Some(updated.status), TaskEvent::GateReached)
        .map_err(|err| StageTransitionError::Status(err.to_string()))?;
    let attempt = updated.attempt;
    let current = updated.current_mut();
    current.attempts = attempt;
    current.outcome = None;
    current.approval_before = None;
    current.approval_after = None;
    updated.log(&format_utc(now), "approval_before", "");
    Ok(updated)
}

/// Step 4 intent write before running `hooks.before`.
pub fn begin_hooks_before(
    record: &TaskRecord,
    now: Seconds,
) -> Result<TaskRecord, StageTransitionError> {
    let mut updated = record.clone();
    if updated.status == Status::Queued {
        updated.status = next_status(Some(Status::Queued), TaskEvent::CapacityFreed)
            .map_err(|err| StageTransitionError::Status(err.to_string()))?;
    }
    let resuming_needs_info = updated.phase == Some(Phase::Agent)
        && updated
            .stages
            .get(&updated.stage)
            .and_then(|s| s.outcome.as_deref())
            == Some("needs-info");
    if resuming_needs_info {
        updated.attempt = updated.attempt.checked_add(1).ok_or_else(|| {
            StageTransitionError::Phase("the stage has no attempt numbers left".to_owned())
        })?;
    }
    let fresh_attempt = updated.phase.is_none() || resuming_needs_info;
    updated.phase = Some(Phase::HooksBefore);
    updated.status = Status::Running;
    let attempt = updated.attempt;
    let current = updated.current_mut();
    let prev_attempts = current.attempts;
    if fresh_attempt {
        current.outcome = None;
        current.writes.clear();
        current.approval_after = None;
        if resuming_needs_info || prev_attempts < attempt {
            current.approval_before = None;
        }
    }
    current.attempts = attempt;
    updated.log(&format_utc(now), "hooks_before", "");
    Ok(updated)
}

/// Outcome of step 5 (`hooks.before` + cooldown check): either enter `Agent`, defer as `Queued`,
/// or fail at `HooksBefore`.
pub fn complete_before_hooks(
    record: &TaskRecord,
    hooks_ok: bool,
    failure_summary: Option<String>,
    config: &StageConfig<'_>,
    branch: Option<&str>,
    now: Seconds,
) -> Result<(TaskRecord, NextJob), StageTransitionError> {
    let mut updated = record.clone();
    let ts = format_utc(now);
    if !hooks_ok {
        let _ = step(Phase::HooksBefore, PhaseEvent::HookFailed)
            .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
        updated.status = next_status(Some(updated.status), TaskEvent::Failed)
            .map_err(|err| StageTransitionError::Status(err.to_string()))?;
        updated.phase = None;
        let current = updated.current_mut();
        current.outcome = Some("failed".to_owned());
        current.summary = failure_summary.or_else(|| Some("before hook failed".to_owned()));
        current.last_run_ended_at = Some(ts.clone());
        updated.log(&ts, "hook_failed", "");
        return Ok((updated, NextJob::None));
    }

    let last_ended = updated
        .stages
        .get(config.id)
        .and_then(|s| s.last_run_ended_at.as_deref())
        .and_then(parse_utc);
    let ready = cooldown_over(last_ended, &config.limits, now);
    let next_step = step(
        Phase::HooksBefore,
        PhaseEvent::HooksPassed {
            cooldown_over: ready,
        },
    )
    .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
    match next_step {
        PhaseStep::Defer => {
            updated.phase = Some(Phase::HooksBefore);
            updated.status = next_status(Some(updated.status), TaskEvent::CooldownPending)
                .map_err(|err| StageTransitionError::Status(err.to_string()))?;
            updated.log(&ts, "cooldown_deferred", "");
            Ok((updated, NextJob::None))
        }
        PhaseStep::Enter(Phase::Agent) => {
            let until = deadline(now, &config.limits).map(format_utc);
            updated.phase = Some(Phase::Agent);
            updated.status = Status::Running;
            updated.agent_runs = updated.agent_runs.saturating_add(1);
            let current = updated.current_mut();
            current.provider = Some(config.provider.to_owned());
            if let Some(branch) = branch {
                current.branch = Some(branch.to_owned());
            }
            current.started_at = Some(ts.clone());
            current.deadline = until;
            updated.log(&ts, "agent_started", "");
            Ok((updated, NextJob::Agent))
        }
        other => Err(StageTransitionError::Phase(format!(
            "unexpected hooks.before step: {other:?}"
        ))),
    }
}

/// Step 4 intent write at start of `finish`: transitions `Agent` -> `Outputs` (or fails on limit).
pub fn begin_outputs(
    record: &TaskRecord,
    result: &AgentResult,
    now: Seconds,
) -> Result<(TaskRecord, bool), StageTransitionError> {
    let mut updated = record.clone();
    let ts = format_utc(now);
    if updated.phase == Some(Phase::Agent)
        && let Some(cost) = result.cost_usd
    {
        updated.record_charge(now, cost);
    }

    let limit_hit = matches!(
        result.failure_reason.as_deref(),
        Some("timeout" | "max-turns" | "budget" | "interrupted")
    );
    if limit_hit && updated.phase == Some(Phase::Agent) {
        let _ = step(Phase::Agent, PhaseEvent::LimitHit)
            .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
        updated.status = next_status(Some(updated.status), TaskEvent::Failed)
            .map_err(|err| StageTransitionError::Status(err.to_string()))?;
        updated.phase = None;
        let current = updated.current_mut();
        current.outcome = Some("failed".to_owned());
        current.summary = result
            .summary
            .clone()
            .or_else(|| result.failure_reason.clone());
        current.last_run_ended_at = Some(ts.clone());
        updated.log(&ts, result.failure_reason.as_deref().unwrap_or("limit"), "");
        return Ok((updated, false));
    }

    if updated.phase == Some(Phase::Agent) {
        let next = step(Phase::Agent, PhaseEvent::AgentFinished)
            .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
        if next != PhaseStep::Enter(Phase::Outputs) {
            return Err(StageTransitionError::Phase(format!(
                "unexpected agent step: {next:?}"
            )));
        }
        updated.phase = Some(Phase::Outputs);
        let current = updated.current_mut();
        current.last_run_ended_at = Some(ts.clone());
        current.outcome = Some(result.outcome.clone());
        if result.summary.is_some() {
            current.summary.clone_from(&result.summary);
        }
        updated.log(&ts, "agent_finished", "");
    }
    Ok((updated, true))
}

/// Step 4 intent write between `Outputs` and `HooksAfter`.
pub fn begin_hooks_after(
    record: &TaskRecord,
    writes: Vec<WriteRecord>,
    now: Seconds,
) -> Result<TaskRecord, StageTransitionError> {
    let mut updated = record.clone();
    if updated.phase == Some(Phase::Outputs) {
        let next = step(Phase::Outputs, PhaseEvent::WritesApplied)
            .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
        if next != PhaseStep::Enter(Phase::HooksAfter) {
            return Err(StageTransitionError::Phase(format!(
                "unexpected outputs step: {next:?}"
            )));
        }
        updated.phase = Some(Phase::HooksAfter);
    }
    if !writes.is_empty() {
        updated.current_mut().writes.extend(writes);
    }
    updated.log(&format_utc(now), "hooks_after", "");
    Ok(updated)
}

/// Step 6 result write after `hooks.after` or after a gate decision (`approval.before` or
/// `approval.after`).
pub fn complete_stage(
    record: &TaskRecord,
    after_hooks_ok: bool,
    hook_failure_summary: Option<String>,
    config: &StageConfig<'_>,
    now: Seconds,
) -> Result<FinishOutcome, StageTransitionError> {
    let mut updated = record.clone();
    let ts = format_utc(now);

    if updated.phase == Some(Phase::ApprovalBefore) {
        let next = step(Phase::ApprovalBefore, PhaseEvent::Rejected)
            .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
        if next != PhaseStep::Finish(Outcome::Rejected) {
            return Err(StageTransitionError::Phase(format!(
                "unexpected approval.before step: {next:?}"
            )));
        }
        return finish_with_outcome(updated, "rejected", config, now);
    }

    if updated.phase == Some(Phase::ApprovalAfter) {
        let current = updated.stages.get(config.id);
        if current.and_then(|s| s.approval_after.as_ref()).is_some() {
            let next = step(Phase::ApprovalAfter, PhaseEvent::Approved)
                .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
            if next != PhaseStep::Finish(Outcome::Done) {
                return Err(StageTransitionError::Phase(format!(
                    "unexpected approval.after step: {next:?}"
                )));
            }
            return finish_with_outcome(updated, "done", config, now);
        }
        if current.and_then(|s| s.outcome.as_deref()) == Some("rejected") {
            let next = step(Phase::ApprovalAfter, PhaseEvent::Rejected)
                .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
            if next != PhaseStep::Finish(Outcome::Rejected) {
                return Err(StageTransitionError::Phase(format!(
                    "unexpected approval.after step: {next:?}"
                )));
            }
            return finish_with_outcome(updated, "rejected", config, now);
        }
        if current.and_then(|s| s.outcome.as_deref()) == Some("changes-requested") {
            let next = step(Phase::ApprovalAfter, PhaseEvent::ChangesRequested)
                .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
            if next != PhaseStep::Finish(Outcome::ChangesRequested) {
                return Err(StageTransitionError::Phase(format!(
                    "unexpected approval.after step: {next:?}"
                )));
            }
            return finish_with_outcome(updated, "changes-requested", config, now);
        }
    }

    let agent_outcome = updated
        .stages
        .get(config.id)
        .and_then(|s| s.outcome.clone())
        .unwrap_or_else(|| "done".to_owned());

    if !after_hooks_ok {
        updated.status = next_status(Some(updated.status), TaskEvent::Failed)
            .map_err(|err| StageTransitionError::Status(err.to_string()))?;
        updated.phase = None;
        let summary = hook_failure_summary.unwrap_or_else(|| "after hook failed".to_owned());
        if updated.current_mut().summary.is_none() {
            updated.current_mut().summary = Some(summary);
        }
        updated.log(&ts, "hook_failed", "");
        return Ok(FinishOutcome {
            record: updated,
            emitted_outcome: None,
            move_marker_to: None,
            disposition: FinishDisposition::Failed,
        });
    }

    let success_like = agent_outcome == "done";
    let next = step(
        Phase::HooksAfter,
        PhaseEvent::AfterHooksDone {
            approval_after: config.has_approval_after && success_like,
        },
    )
    .map_err(|err| StageTransitionError::Phase(err.to_string()))?;

    match next {
        PhaseStep::Enter(Phase::ApprovalAfter) => {
            updated.phase = Some(Phase::ApprovalAfter);
            updated.status = next_status(Some(updated.status), TaskEvent::GateReached)
                .map_err(|err| StageTransitionError::Status(err.to_string()))?;
            updated.log(&ts, "approval_after", "");
            Ok(FinishOutcome {
                record: updated,
                emitted_outcome: None,
                move_marker_to: None,
                disposition: FinishDisposition::WaitApprovalAfter,
            })
        }
        PhaseStep::Finish(Outcome::Agent) => {
            finish_with_outcome(updated, &agent_outcome, config, now)
        }
        other => Err(StageTransitionError::Phase(format!(
            "unexpected hooks.after step: {other:?}"
        ))),
    }
}

fn finish_with_outcome(
    record: TaskRecord,
    outcome: &str,
    config: &StageConfig<'_>,
    now: Seconds,
) -> Result<FinishOutcome, StageTransitionError> {
    if let Some(route) = config.routes.iter().find(|route| route.outcome == outcome) {
        return finish_routed(record, outcome, route, config.id, now);
    }
    finish_unrouted(record, outcome, config.id, now)
}

fn finish_routed(
    mut record: TaskRecord,
    outcome: &str,
    route: &StageRoute<'_>,
    stage_id: &str,
    now: Seconds,
) -> Result<FinishOutcome, StageTransitionError> {
    let ts = format_utc(now);
    let tag = format!("edge:{stage_id}.{outcome}->{}", route.to);
    let fired = record
        .route_counts_mut()
        .map(|counts| counts.get(&tag).copied().unwrap_or_default());
    if let Some(max) = route.max_loops
        && fired.is_none_or(|count| count >= max)
    {
        record.status = next_status(Some(record.status), TaskEvent::Failed)
            .map_err(|err| StageTransitionError::Status(err.to_string()))?;
        record.phase = None;
        let edge = format!("{stage_id}.{outcome} -> {}", route.to);
        record.current_mut().summary = Some(if fired.is_none() {
            format!(
                "cannot check max-loops ({max}) on {edge} because history is incomplete. Inspect the task before retrying."
            )
        } else {
            format!("max-loops ({max}) reached on {edge}")
        });
        record.log(&ts, "max_loops", "");
        return Ok(FinishOutcome {
            record,
            emitted_outcome: Some(format!("{stage_id}.{outcome}")),
            move_marker_to: None,
            disposition: FinishDisposition::Failed,
        });
    }
    let task_event = match outcome {
        // A rejection handled by signal already moved the task from waiting to running.
        "rejected" if record.status == Status::Waiting => TaskEvent::Rejected {
            triggers_file: true,
        },
        "done" => TaskEvent::Completed {
            triggers_file: true,
        },
        _ => TaskEvent::OutcomeTriggers,
    };
    record.status = next_status(Some(record.status), task_event)
        .map_err(|err| StageTransitionError::Status(err.to_string()))?;
    let next_attempt = record.next_attempt_for(route.to).ok_or_else(|| {
        StageTransitionError::Phase("the next stage has no attempt numbers left".to_owned())
    })?;
    if let Some(counts) = &mut record.route_counts {
        let count = counts.entry(tag.clone()).or_default();
        *count = count.saturating_add(1);
    }
    record.log(&ts, &tag, "");
    route.to.clone_into(&mut record.stage);
    record.phase = None;
    record.attempt = next_attempt;
    Ok(FinishOutcome {
        record,
        emitted_outcome: Some(format!("{stage_id}.{outcome}")),
        move_marker_to: Some(route.to.to_owned()),
        disposition: FinishDisposition::TriggeredStage,
    })
}

fn finish_unrouted(
    mut record: TaskRecord,
    outcome: &str,
    stage_id: &str,
    now: Seconds,
) -> Result<FinishOutcome, StageTransitionError> {
    let ts = format_utc(now);
    let emitted = Some(format!("{stage_id}.{outcome}"));
    match outcome {
        "needs-info" => {
            record.status = next_status(Some(record.status), TaskEvent::GateReached)
                .map_err(|err| StageTransitionError::Status(err.to_string()))?;
            // Keep `phase = Some(Phase::Agent)` while waiting so a human reply re-opens it via signal.
            record.phase = Some(Phase::Agent);
            record.current_mut().deadline = None;
            record.log(&ts, "needs_info", "");
            Ok(FinishOutcome {
                record,
                emitted_outcome: emitted,
                move_marker_to: None,
                disposition: FinishDisposition::WaitNeedsInfo,
            })
        }
        "rejected" => {
            record.status = next_status(
                Some(record.status),
                TaskEvent::Rejected {
                    triggers_file: false,
                },
            )
            .map_err(|err| StageTransitionError::Status(err.to_string()))?;
            record.phase = None;
            record.log(&ts, outcome, "");
            Ok(FinishOutcome {
                record,
                emitted_outcome: emitted,
                move_marker_to: None,
                disposition: FinishDisposition::Done,
            })
        }
        "failed" => {
            record.status = next_status(Some(record.status), TaskEvent::Failed)
                .map_err(|err| StageTransitionError::Status(err.to_string()))?;
            record.phase = None;
            record.log(&ts, "failed", "");
            Ok(FinishOutcome {
                record,
                emitted_outcome: emitted,
                move_marker_to: None,
                disposition: FinishDisposition::Failed,
            })
        }
        _ => {
            record.status = next_status(
                Some(record.status),
                TaskEvent::Completed {
                    triggers_file: false,
                },
            )
            .map_err(|err| StageTransitionError::Status(err.to_string()))?;
            record.phase = None;
            record.log(&ts, outcome, "");
            Ok(FinishOutcome {
                record,
                emitted_outcome: emitted,
                move_marker_to: None,
                disposition: FinishDisposition::Done,
            })
        }
    }
}

/// Provider run state observed when reconciling an interrupted stage.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderRunState {
    Missing,
    Active,
    Finished(AgentResult),
    Failed(String),
}

/// Recovery action computed by [`reconcile_interrupted`].
#[derive(Debug, Clone, PartialEq)]
pub enum ReconcileAction {
    Nothing,
    Retrigger { stage: String },
    Complete { finish: FinishOutcome },
    Fail { record: TaskRecord, reason: String },
    MoveMarker { to: String },
}

/// Pure reconciliation of an interrupted stage after a crash at any step of the protocol.
pub fn reconcile_interrupted(
    marker: Option<&str>,
    record: Option<&TaskRecord>,
    config: &StageConfig<'_>,
    provider_state: &ProviderRunState,
    now: Seconds,
) -> Result<ReconcileAction, StageTransitionError> {
    let Some(record) = record else {
        return Ok(ReconcileAction::Nothing);
    };
    if record.status.is_terminal() || matches!(record.status, Status::Paused | Status::Failed) {
        return Ok(ReconcileAction::Nothing);
    }

    // Step 6 crash: record already moved to the next stage while the marker still shows the old one.
    if record.status == Status::Running
        && record.phase.is_none()
        && let Some(shown) = marker
        && shown != record.stage
        && shown != "queued"
        && record
            .stages
            .get(shown)
            .and_then(|s| s.outcome.as_ref())
            .is_some()
    {
        return Ok(ReconcileAction::MoveMarker {
            to: record.stage.clone(),
        });
    }

    if record.stage != config.id {
        return Ok(ReconcileAction::Nothing);
    }

    // Queued cooldown recovery.
    if record.status == Status::Queued && record.phase == Some(Phase::HooksBefore) {
        let last_ended = record
            .stages
            .get(config.id)
            .and_then(|s| s.last_run_ended_at.as_deref())
            .and_then(parse_utc);
        if cooldown_over(last_ended, &config.limits, now) {
            return Ok(ReconcileAction::Retrigger {
                stage: config.id.to_owned(),
            });
        }
        return Ok(ReconcileAction::Nothing);
    }

    if record.status != Status::Running {
        return Ok(ReconcileAction::Nothing);
    }

    match record.phase {
        None | Some(Phase::HooksBefore | Phase::ApprovalBefore | Phase::ApprovalAfter) => {
            Ok(ReconcileAction::Retrigger {
                stage: config.id.to_owned(),
            })
        }
        Some(Phase::Agent) => reconcile_agent_phase(record, config, provider_state, now),
        Some(Phase::Outputs) => Ok(ReconcileAction::Fail {
            record: fail_interrupted(record, OUTPUTS_CUT_OFF, now)?,
            reason: OUTPUTS_CUT_OFF.to_owned(),
        }),
        Some(Phase::HooksAfter) => {
            let with_hooks = begin_hooks_after(record, Vec::new(), now)?;
            let finish = complete_stage(&with_hooks, true, None, config, now)?;
            Ok(ReconcileAction::Complete { finish })
        }
    }
}

fn reconcile_agent_phase(
    record: &TaskRecord,
    config: &StageConfig<'_>,
    provider_state: &ProviderRunState,
    now: Seconds,
) -> Result<ReconcileAction, StageTransitionError> {
    if record
        .stages
        .get(config.id)
        .and_then(|s| s.outcome.as_deref())
        == Some("needs-info")
    {
        return Ok(ReconcileAction::Retrigger {
            stage: config.id.to_owned(),
        });
    }
    let deadline_at = record
        .stages
        .get(config.id)
        .and_then(|s| s.deadline.as_deref())
        .and_then(parse_utc);
    match provider_state {
        ProviderRunState::Finished(result) => {
            let (with_outputs, ok) = begin_outputs(record, result, now)?;
            if !ok {
                return Ok(ReconcileAction::Fail {
                    record: with_outputs,
                    reason: result
                        .failure_reason
                        .clone()
                        .unwrap_or_else(|| "limit".to_owned()),
                });
            }
            let with_hooks = begin_hooks_after(&with_outputs, Vec::new(), now)?;
            let finish = complete_stage(&with_hooks, true, None, config, now)?;
            Ok(ReconcileAction::Complete { finish })
        }
        ProviderRunState::Failed(reason) => Ok(ReconcileAction::Fail {
            record: fail_interrupted(record, reason, now)?,
            reason: reason.clone(),
        }),
        ProviderRunState::Missing | ProviderRunState::Active => {
            if timed_out(deadline_at, now) {
                let reason = if matches!(provider_state, ProviderRunState::Active) {
                    "timeout"
                } else {
                    "interrupted"
                };
                Ok(ReconcileAction::Fail {
                    record: fail_interrupted(record, reason, now)?,
                    reason: reason.to_owned(),
                })
            } else if matches!(provider_state, ProviderRunState::Missing) {
                Ok(ReconcileAction::Retrigger {
                    stage: config.id.to_owned(),
                })
            } else {
                Ok(ReconcileAction::Nothing)
            }
        }
    }
}

/// Why a stage that was cut off while it applied outputs fails instead of applying them again:
/// the record cannot say which writes already reached the code host, and repeating a comment,
/// review, or pull request is worse than asking for a retry.
pub const OUTPUTS_CUT_OFF: &str =
    "interrupted: finish was cut off while applying outputs, and some writes may have landed";

/// Fails the running stage of `record` as interrupted, with `reason` as its summary.
///
/// # Errors
///
/// The record is not in a state that can fail.
pub fn fail_interrupted(
    record: &TaskRecord,
    reason: &str,
    now: Seconds,
) -> Result<TaskRecord, StageTransitionError> {
    let mut updated = record.clone();
    let ts = format_utc(now);
    let _ = step(Phase::Agent, PhaseEvent::LimitHit)
        .map_err(|err| StageTransitionError::Phase(err.to_string()))?;
    updated.status = next_status(Some(updated.status), TaskEvent::Failed)
        .map_err(|err| StageTransitionError::Status(err.to_string()))?;
    updated.phase = None;
    let current = updated.current_mut();
    current.outcome = Some("failed".to_owned());
    current.summary = Some(reason.to_owned());
    current.last_run_ended_at = Some(ts.clone());
    updated.log(&ts, reason, "");
    Ok(updated)
}

#[cfg(test)]
mod tests;
