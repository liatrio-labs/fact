//! Checkpoints around writes made by the finish job. A later job has no agent artifact.
use fact_run::finish::{Checkpoint, FinishAttempt, HOOK_UNKNOWN, MISSING_OWNER, OUTPUT_UNKNOWN};
use fact_run::stage::fail_interrupted;

use super::{
    AgentResult, EffectiveAgent, FinishPhaseOutcome, INTENT_PATH, IntentFile, PhaseRunArgs,
    ProjectToolProvider, RunCx, RunPhase, StageEnv, StageError, TaskId, TaskRecord,
    fetch_item_meta, finish_after_hooks, finish_limit_stop, hooks, workspace_root,
};

pub(super) fn owner(ctx: &PhaseRunArgs<'_>) -> Option<String> {
    ctx.deps
        .env
        .var("GITHUB_RUN_ID")
        .filter(|id| !id.is_empty())
}

pub(super) fn check_result(ctx: &PhaseRunArgs<'_>, record: &TaskRecord) -> Result<(), StageError> {
    let stage = record.stages.get(&record.stage);
    let run = stage.and_then(|stage| stage.workflow_run.as_deref());
    let path = workspace_root(ctx.found, ctx.global).join(INTENT_PATH);
    let intent = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<IntentFile>(&bytes).ok());
    if !intent.is_some_and(|intent| {
        intent.item == ctx.item
            && intent.stage == record.stage
            && intent.attempt == record.attempt
            && intent.graph_digest == ctx.workflow
            && intent.target == record.target
            && run == owner(ctx).as_deref()
    }) {
        return Err(StageError::Runtime(
            "the result does not belong to the current task, workflow, stage or attempt. Inspect the job artifact before finishing".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn begin(ctx: &PhaseRunArgs<'_>, record: &mut TaskRecord) {
    record.finish = Some(FinishAttempt::start(record, owner(ctx).unwrap_or_default()));
}

pub(super) fn point(record: &mut TaskRecord, next: Checkpoint) -> Result<(), StageError> {
    let finish = record
        .finish
        .as_mut()
        .ok_or_else(|| StageError::Runtime(MISSING_OWNER.to_owned()))?;
    finish.point = next;
    Ok(())
}

fn index(steps: &[hooks::HookStep], record: &TaskRecord) -> Option<usize> {
    let attempt = record.finish.as_ref().filter(|f| f.matches(record))?;
    record.stages.get(&record.stage)?.outcome.as_deref()?;
    match attempt.point {
        Checkpoint::NextHook(i) if i <= steps.len() => Some(i),
        Checkpoint::ApplyingHook(i)
            if matches!(steps.get(i)?.action, hooks::HookAction::Check(_)) =>
        {
            Some(i)
        }
        _ => None,
    }
}

pub(crate) fn can_resume(agent: &EffectiveAgent, record: &TaskRecord) -> bool {
    index(&hooks::parse(agent, "after"), record).is_some()
}

pub(super) async fn current(
    env: &StageEnv<'_>,
    cx: &RunCx,
    id: &TaskId,
    expected: &TaskRecord,
) -> Result<(), StageError> {
    if let Some(mut actual) = env.adapter.record(cx, id).await? {
        // The adapter stamps this field on token-only writes.
        actual.written_by_run.clone_from(&expected.written_by_run);
        if actual == *expected
            && env.adapter.task(cx, id).await?.stage.as_ref()
                == Some(&crate::task::marker_of(expected))
        {
            return Ok(());
        }
    }
    Err(StageError::Runtime(
        "the task changed during finish. Inspect the current task before continuing".to_owned(),
    ))
}

pub(super) async fn interrupted(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    id: &TaskId,
    record: &TaskRecord,
) -> Result<FinishPhaseOutcome, StageError> {
    let stage = record.stages.get(&record.stage);
    let result = AgentResult {
        outcome: stage
            .and_then(|stage| stage.outcome.clone())
            .unwrap_or_default(),
        summary: stage.and_then(|stage| stage.summary.clone()),
        cost_usd: None,
        failure_reason: None,
        writes: Vec::new(),
    };
    if let Some(saved) = &record.finish
        && match saved.requested_at {
            None => saved.owner != owner(ctx).unwrap_or_default(),
            Some(_) => owner(ctx).is_none_or(|run| run == saved.owner),
        }
    {
        return Err(StageError::Runtime(
            "another workflow owns this finish. Wait for reconciliation".to_owned(),
        ));
    }
    let reason = match &record.finish {
        Some(saved) if !saved.matches(record) => MISSING_OWNER,
        _ if record.phase == Some(RunPhase::Outputs) => OUTPUT_UNKNOWN,
        None => MISSING_OWNER,
        Some(_) if !can_resume(ctx.effective, record) => HOOK_UNKNOWN,
        Some(_) => {
            let run = owner(ctx).unwrap_or_default();
            let meta = fetch_item_meta(env.client, ctx, env.login).await?;
            let mut resumed = record.clone();
            if let Some(finish) = &mut resumed.finish {
                finish.owner = run;
                finish.unknown_since = None;
                finish.requested_at = None;
            }
            if resumed != *record {
                current(env, cx, id, record).await?;
                env.adapter.write_record(cx, id, &resumed).await?;
            }
            let writes = stage.map_or(&[][..], |stage| stage.writes.as_slice());
            return finish_after_hooks(ctx, env, cx, id, meta, &resumed, &result, writes).await;
        }
    };
    let failed = fail_interrupted(record, reason, env.now)
        .map_err(|e| StageError::Runtime(e.to_string()))?;
    current(env, cx, id, record).await?;
    env.adapter.write_record(cx, id, &failed).await?;
    finish_limit_stop(ctx, env.adapter, cx, id, &failed, &result).await
}

pub(super) async fn run_hooks(
    steps: &[hooks::HookStep],
    outcome: &str,
    hook_cx: &hooks::HookCx<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    id: &TaskId,
    record: &mut TaskRecord,
) -> Result<hooks::HookRunOutcome, StageError> {
    let start = index(steps, record).ok_or_else(|| StageError::Runtime(HOOK_UNKNOWN.to_owned()))?;
    let mut result = hooks::HookRunOutcome {
        passed: true,
        ..Default::default()
    };
    for (i, step) in steps.iter().enumerate().skip(start) {
        if step
            .when
            .as_ref()
            .is_some_and(|allowed| !allowed.iter().any(|s| s == outcome))
        {
            continue;
        }
        current(env, cx, id, record).await?;
        point(record, Checkpoint::ApplyingHook(i))?;
        env.adapter.write_record(cx, id, record).await?;
        current(env, cx, id, record).await?;
        result = hooks::execute(std::slice::from_ref(step), Some(outcome), hook_cx).await;
        if !result.passed {
            break;
        }
        current(env, cx, id, record).await?;
        point(record, Checkpoint::NextHook(i + 1))?;
        env.adapter.write_record(cx, id, record).await?;
    }
    current(env, cx, id, record).await?;
    Ok(result)
}

pub(super) async fn failed_outputs(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    id: &TaskId,
    record: &TaskRecord,
    result: &AgentResult,
    writes: Vec<fact_run::WriteRecord>,
) -> Result<FinishPhaseOutcome, StageError> {
    let mut failed = fail_interrupted(record, OUTPUT_UNKNOWN, env.now)
        .map_err(|e| StageError::Runtime(e.to_string()))?;
    failed.current_mut().writes = writes;
    current(env, cx, id, record).await?;
    env.adapter.write_record(cx, id, &failed).await?;
    finish_limit_stop(ctx, env.adapter, cx, id, &failed, result).await
}
