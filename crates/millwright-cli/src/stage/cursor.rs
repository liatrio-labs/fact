//! The agent phase for `provider: cursor` in API mode: dispatch a cloud agent on the branch that
//! the prepare job created, with a client-chosen id, wait for its run to end, and turn its last message into the result
//! document that `collect` and `finish` read (`docs/specs/0004-providers.md#cursor-cloud-agents`).

use std::sync::Arc;
use std::time::Duration;

use millwright_adapters::cursor::{CursorAgents, CursorClient, extract_result};
use millwright_adapters::http::{HttpTransport, Method};
use millwright_adapters::provider::AgentProvider;
use millwright_adapters::secret::{SecretString, scrub_secrets};
use millwright_adapters::{
    AgentStage, Limits, ProviderError, RunCx, RunRef, RunStatus, Stage, TaskContext, TaskId,
};
use millwright_run::outputs::{Policy, result_schema};
use millwright_run::record::TaskRecord;
use serde_json::Value as Json;

use super::{PhaseRunArgs, StageEnv, StageError};

pub(super) const DEFAULT_KEY_NAME: &str = "MW_CURSOR_API_KEY";

const POLL: Duration = Duration::from_secs(15);

/// How the Cursor run ended, in the terms of the Actions step that the Claude path reads.
pub(super) struct Ended {
    pub conclusion: &'static str,
    pub output: String,
    pub message: Option<String>,
    pub agent: String,
    pub url: Option<String>,
}

pub(super) fn is_cursor(ctx: &PhaseRunArgs<'_>) -> bool {
    ctx.agent_shape.provider == "cursor" && !ctx.agent_shape.automation
}

fn key_name(ctx: &PhaseRunArgs<'_>) -> String {
    ctx.agent_shape
        .credentials
        .iter()
        .find(|(key, _)| key == "api-key")
        .map_or_else(|| DEFAULT_KEY_NAME.to_owned(), |(_, name)| name.clone())
}

pub(super) async fn create_branch(
    env: &StageEnv<'_>,
    owner: &str,
    repo: &str,
    branch: &str,
    from: &str,
) -> Result<(), StageError> {
    let failed = |reason: String| StageError::Provider(ProviderError::Failed { reason });
    let base = env
        .client
        .request(
            Method::Get,
            &format!("/repos/{owner}/{repo}/git/ref/heads/{from}"),
            None,
        )
        .await
        .map_err(|error| failed(format!("could not read the branch `{from}`: {error}")))?;
    let sha = serde_json::from_str::<Json>(&base.body)
        .ok()
        .and_then(|doc| {
            doc.pointer("/object/sha")
                .and_then(Json::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| failed(format!("the branch `{from}` has no commit")))?;
    let payload = serde_json::json!({ "ref": format!("refs/heads/{branch}"), "sha": sha });
    match env
        .client
        .request(
            Method::Post,
            &format!("/repos/{owner}/{repo}/git/refs"),
            Some(payload.to_string()),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(error) if error.to_string().contains("422") => Ok(()),
        Err(error) => Err(failed(format!(
            "could not create the branch `{branch}`: {error}"
        ))),
    }
}

pub(super) async fn run(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
    branch: &str,
    prompt: &str,
) -> Result<Ended, StageError> {
    let name = key_name(ctx);
    let key = ctx.deps.env.var(&name).filter(|key| !key.trim().is_empty());
    let Some(key) = key else {
        return Err(StageError::Runtime(format!(
            "the Cursor API key is not set: add the secret `{name}` to the agent job"
        )));
    };
    let transport: Option<Arc<dyn HttpTransport>> = ctx.deps.transport.clone();
    let secret = SecretString::new(key);
    let client = match transport {
        Some(transport) => CursorClient::with_transport(secret, transport),
        None => CursorClient::new(secret)
            .map_err(|error| StageError::Runtime(format!("the HTTP stack failed: {error}")))?,
    };
    let repo_url = format!(
        "https://github.com/{}/{}",
        ctx.repo.owner(),
        ctx.repo.name()
    );
    let policy = Policy::from_agent(ctx.agent_shape);
    let mut agents =
        CursorAgents::new(client, &repo_url).with_result_schema(result_schema(&policy));
    if let Some(model) = super::prompt::model_of(ctx.effective) {
        agents = agents.with_model(&model);
    }

    let limits = Limits {
        timeout: env.config.limits.timeout,
        max_turns: None,
        budget_cents: None,
    };
    let stage = AgentStage {
        stage: Stage::new(ctx.args.id.clone()),
        prompt: prompt.to_owned(),
        limits,
    };
    let task = TaskContext {
        task: TaskId::new(ctx.item.to_string()),
        attempt: record.attempt,
    };
    let mut dispatch = agents.prepare(&stage, &task)?;
    dispatch.branch = branch.to_owned();

    let cx = RunCx::factory();
    let run = agents.dispatch(&cx, &dispatch).await?;
    wait(ctx, &agents, &cx, &run, limits.timeout).await
}

async fn wait(
    ctx: &PhaseRunArgs<'_>,
    agents: &CursorAgents,
    cx: &RunCx,
    run: &RunRef,
    timeout: Option<Duration>,
) -> Result<Ended, StageError> {
    let started = ctx.deps.clock.now();
    loop {
        let report = agents.report(run).await?;
        let ended = |conclusion, output: String, message: Option<String>| Ended {
            conclusion,
            output,
            message,
            agent: run.as_str().to_owned(),
            url: report.url.clone(),
        };
        match &report.status {
            RunStatus::Finished => {
                let text = report.message.clone().unwrap_or_default();
                let output = extract_result(&text).map(|doc| doc.to_string());
                return Ok(ended("success", output.unwrap_or_default(), None));
            }
            RunStatus::Failed(reason) => {
                return Ok(ended("failure", String::new(), Some(scrub_secrets(reason))));
            }
            RunStatus::Cancelled => return Ok(ended("cancelled", String::new(), None)),
            RunStatus::Active => {}
        }
        let waited = ctx
            .deps
            .clock
            .now()
            .duration_since(started)
            .unwrap_or_default();
        if timeout.is_some_and(|limit| waited >= limit) {
            agents.cancel(cx, run).await?;
            return Ok(ended("timed_out", String::new(), None));
        }
        ctx.deps.sleeper.sleep(POLL).await;
    }
}
