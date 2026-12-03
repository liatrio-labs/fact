//! A stage in Cursor automation mode: the prepare job sets the run marker that fires the
//! automation, and the finish job reads the result comment the agent left and audits the writes
//! it made on its own (`docs/specs/0004-providers.md#cursor-automation-mode`).

use millwright_adapters::cursor::automation::{
    AutomationResult, check_digest, is_author, parse_result_comment, prompt_digest,
};
use millwright_adapters::http::Method;
use millwright_adapters::{CoordinationProvider, ProviderError, RunCx, TaskId};
use millwright_run::automation::{
    Excess, MarkerStep, Observed, audit, marker_step, note_marker, run_marker,
};
use millwright_run::outputs::Policy;
use millwright_run::record::TaskRecord;
use serde_json::Value as Json;

use super::hooks::mentions_item;
use super::{PhaseRunArgs, StageEnv, StageError, prompt, read_prompt_body};

pub(super) fn is_automation(ctx: &PhaseRunArgs<'_>) -> bool {
    ctx.agent_shape.automation
}

pub(super) fn expected_digest(ctx: &PhaseRunArgs<'_>) -> Result<String, StageError> {
    let body = read_prompt_body(ctx)?;
    let rendered = prompt::render_static(
        &body,
        ctx.shape.name.as_deref().unwrap_or("factory"),
        &ctx.args.id,
        &ctx.agent_shape.description,
        &ctx.agent_shape.intent,
    )
    .map_err(|error| {
        StageError::Runtime(format!(
            "the prompt of an automation may use only `factory.*` and `stage.*`: {error}"
        ))
    })?;
    Ok(prompt_digest(&rendered))
}

pub(super) async fn set_marker(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
) -> Result<bool, StageError> {
    if marker_step(record) != MarkerStep::Set {
        return Ok(false);
    }
    let payload = serde_json::json!({ "labels": [run_marker(&ctx.args.id)] });
    env.client
        .request(
            Method::Post,
            &format!(
                "/repos/{}/{}/issues/{}/labels",
                ctx.repo.owner(),
                ctx.repo.name(),
                ctx.item
            ),
            Some(payload.to_string()),
        )
        .await
        .map_err(|error| {
            StageError::Provider(ProviderError::Failed {
                reason: format!("could not set the run marker: {error}"),
            })
        })?;
    let noted = note_marker(record, env.now);
    env.adapter.write_record(cx, task_id, &noted).await?;
    Ok(true)
}

pub(super) async fn clear_marker(ctx: &PhaseRunArgs<'_>, env: &StageEnv<'_>) {
    let _ = env
        .client
        .request(
            Method::Delete,
            &format!(
                "/repos/{}/{}/issues/{}/labels/{}",
                ctx.repo.owner(),
                ctx.repo.name(),
                ctx.item,
                run_marker(&ctx.args.id).replace(':', "%3A")
            ),
            None,
        )
        .await;
}

pub(super) struct Found {
    pub(super) result: AutomationResult,
    pub(super) comment: u64,
}

fn after(created: &str, floor: &str) -> bool {
    created.is_empty() || created >= floor
}

fn stage_floor(ctx: &PhaseRunArgs<'_>, record: &TaskRecord) -> String {
    record
        .stages
        .get(&ctx.args.id)
        .and_then(|stage| stage.started_at.clone())
        .unwrap_or_default()
}

async fn list(env: &StageEnv<'_>, path: &str) -> Result<Vec<Json>, StageError> {
    env.client
        .get_json::<Vec<Json>>(path)
        .await
        .map_err(|error| {
            StageError::Provider(ProviderError::Failed {
                reason: error.to_string(),
            })
        })
}

fn text<'a>(value: &'a Json, pointer: &str) -> &'a str {
    value
        .pointer(pointer)
        .and_then(Json::as_str)
        .unwrap_or_default()
}

pub(super) async fn latest_result(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
) -> Result<Option<Found>, StageError> {
    let floor = stage_floor(ctx, record);
    let comments = list(
        env,
        &format!(
            "/repos/{}/{}/issues/{}/comments?per_page=100",
            ctx.repo.owner(),
            ctx.repo.name(),
            ctx.item
        ),
    )
    .await?;
    Ok(comments.iter().rev().find_map(|comment| {
        if !is_author(text(comment, "/user/login")) || !after(text(comment, "/created_at"), &floor)
        {
            return None;
        }
        let result = parse_result_comment(text(comment, "/body")).ok()?;
        Some(Found {
            result,
            comment: comment.get("id").and_then(Json::as_u64).unwrap_or_default(),
        })
    }))
}

pub(super) fn stale(ctx: &PhaseRunArgs<'_>, expected: &str, found: &Found) -> Result<(), String> {
    check_digest(&ctx.args.id, expected, found.result.digest.as_deref())
        .map_err(|stale| stale.detail)
}

/// The writes that the automation made, found on the tracker: its comments except the result,
/// the pull requests it opened for the task, and the labels it added.
pub(super) async fn observed(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
    result_comment: u64,
) -> Result<Vec<Observed>, StageError> {
    let floor = stage_floor(ctx, record);
    let (owner, name, item) = (ctx.repo.owner(), ctx.repo.name(), ctx.item);
    let mut seen = Vec::new();
    let comments = list(
        env,
        &format!("/repos/{owner}/{name}/issues/{item}/comments?per_page=100"),
    )
    .await?;
    for comment in &comments {
        let id = comment.get("id").and_then(Json::as_u64).unwrap_or_default();
        if is_author(text(comment, "/user/login"))
            && id != result_comment
            && after(text(comment, "/created_at"), &floor)
        {
            seen.push(Observed {
                kind: "comment".to_owned(),
                labels: Vec::new(),
            });
        }
    }
    let pulls = list(
        env,
        &format!("/repos/{owner}/{name}/pulls?state=all&per_page=100"),
    )
    .await?;
    let marker = format!("<!-- mw:item {item} -->");
    for pull in &pulls {
        let body = text(pull, "/body");
        let about = text(pull, "/head/ref").starts_with(&format!("mw/{item}-"))
            || body.contains(&marker)
            || mentions_item(body, item);
        if about && is_author(text(pull, "/user/login")) && after(text(pull, "/created_at"), &floor)
        {
            seen.push(Observed {
                kind: "open-pr".to_owned(),
                labels: Vec::new(),
            });
        }
    }
    let events = list(
        env,
        &format!("/repos/{owner}/{name}/issues/{item}/events?per_page=100"),
    )
    .await?;
    for event in &events {
        if text(event, "/event") == "labeled"
            && is_author(text(event, "/actor/login"))
            && after(text(event, "/created_at"), &floor)
        {
            seen.push(Observed {
                kind: "add-labels".to_owned(),
                labels: vec![text(event, "/label/name").to_owned()],
            });
        }
    }
    Ok(seen)
}

pub(super) fn excess(ctx: &PhaseRunArgs<'_>, seen: &[Observed]) -> Vec<Excess> {
    audit(&Policy::from_agent(ctx.agent_shape), seen)
}
