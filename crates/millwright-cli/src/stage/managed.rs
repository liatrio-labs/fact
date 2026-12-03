//! The agent phase for `provider: claude-managed`: start a session of the stage's Managed Agent in
//! the factory's environment with the repository mounted read-only, follow its events into the
//! job log, and turn its last message into the result document that `collect` and `finish` read
//! (`docs/specs/0004-providers.md#claude-managed-agents`). The session writes nothing to GitHub;
//! the finish job does, with the App token.

use millwright_adapters::cursor::{extract_result, result_instructions};
use millwright_adapters::http::Method;
use millwright_adapters::managed::control::{agent_address, environment_address};
use millwright_adapters::managed::session::{self, Ending, Follow, SessionRequest};
use millwright_adapters::plan::inventory;
use millwright_adapters::secret::scrub_secrets;
use millwright_config::plan::MANAGED_PROVIDER;
use millwright_run::outputs::{Policy, result_schema};
use millwright_run::record::TaskRecord;

use super::{PhaseRunArgs, StageEnv, StageError};
use crate::anthropic;

/// How the session ended, in the terms of the Actions step that the Claude path reads.
pub(super) struct Ran {
    pub conclusion: &'static str,
    pub output: String,
    pub message: Option<String>,
    pub failure: Option<&'static str>,
    pub session: String,
}

pub(super) fn is_managed(ctx: &PhaseRunArgs<'_>) -> bool {
    ctx.agent_shape.provider == MANAGED_PROVIDER
}

/// The factory name that the plan addresses of its Managed Agents resources use.
pub(crate) fn factory_name(shape: &millwright_config::plan::FactoryShape) -> &str {
    shape.name.as_deref().unwrap_or("factory")
}

async fn ids(ctx: &PhaseRunArgs<'_>, env: &StageEnv<'_>) -> Result<(String, String), StageError> {
    let read = inventory::read(env.client, ctx.repo.owner(), ctx.repo.name())
        .await
        .map_err(|error| StageError::Runtime(format!("cannot read the inventory: {error}")))?
        .unwrap_or_default();
    let id_of = |address: millwright_adapters::plan::Address| {
        read.entries
            .iter()
            .find(|entry| entry.address == address)
            .and_then(|entry| entry.id.clone())
    };
    let agent = id_of(agent_address(&ctx.args.id)).ok_or_else(|| {
        StageError::Runtime(format!(
            "the Managed Agent for `{}` is not in the inventory: run `mw apply`",
            ctx.args.id
        ))
    })?;
    let environment = id_of(environment_address(factory_name(ctx.shape))).ok_or_else(|| {
        StageError::Runtime(
            "the factory's Managed Agents environment is not in the inventory: run `mw apply`"
                .to_owned(),
        )
    })?;
    Ok((agent, environment))
}

async fn branch_exists(ctx: &PhaseRunArgs<'_>, env: &StageEnv<'_>, branch: &str) -> bool {
    env.client
        .request(
            Method::Get,
            &format!(
                "/repos/{}/{}/git/ref/heads/{branch}",
                ctx.repo.owner(),
                ctx.repo.name()
            ),
            None,
        )
        .await
        .is_ok()
}

pub(super) async fn run(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
    branch: &str,
    prompt: &str,
    log: &mut dyn FnMut(&str),
) -> Result<Ran, StageError> {
    let Some(repo_token) = env.repo_token.clone() else {
        return Err(StageError::Runtime(
            "a claude-managed stage mounts the repository with the stage's read-only token: run it in GitHub Actions"
                .to_owned(),
        ));
    };
    let (agent, environment) = ids(ctx, env).await?;
    let client = anthropic::client(ctx.deps).map_err(StageError::Runtime)?;
    let policy = Policy::from_agent(ctx.agent_shape);
    let checkout = branch_exists(ctx, env, branch)
        .await
        .then(|| branch.to_owned());
    let factory = factory_name(ctx.shape);
    let request = SessionRequest {
        agent,
        environment,
        title: format!(
            "mw {factory} {} #{} attempt {}",
            ctx.args.id, ctx.item, record.attempt
        ),
        repo_url: format!(
            "https://github.com/{}/{}",
            ctx.repo.owner(),
            ctx.repo.name()
        ),
        repo_token,
        branch: checkout,
        prompt: format!(
            "{prompt}\n\n{}",
            result_instructions(&result_schema(&policy))
        ),
        budget_cents: ctx.agent_shape.budget_cents,
        metadata: vec![
            ("mw_factory".to_owned(), factory.to_owned()),
            ("mw_stage".to_owned(), ctx.args.id.clone()),
            ("mw_task".to_owned(), ctx.item.to_string()),
            ("mw_attempt".to_owned(), record.attempt.to_string()),
        ],
    };
    let failed = |error: millwright_adapters::managed::ApiError| {
        StageError::Runtime(scrub_secrets(&error.to_string()))
    };
    let id = session::start(&client, &request).await.map_err(failed)?;
    log(&format!(
        "session: {id} started with {}",
        client.credential_kind()
    ));
    let follow = Follow {
        client: &client,
        clock: &*ctx.deps.clock,
        sleeper: &*ctx.deps.sleeper,
        timeout: env.config.limits.timeout,
    };
    let followed = follow.run(&id, log).await.map_err(failed)?;
    if session::archive(&client, &id).await.is_err() {
        log("session: not archived; it is still running down");
    }
    let mut ran = Ran {
        conclusion: "success",
        output: String::new(),
        message: None,
        failure: None,
        session: followed.session,
    };
    match followed.ending {
        Ending::Finished => {
            let text = followed.message.unwrap_or_default();
            ran.output = extract_result(&text)
                .map(|doc| doc.to_string())
                .unwrap_or_default();
        }
        Ending::TimedOut => ran.conclusion = "timed_out",
        Ending::BudgetReached => {
            ran.conclusion = "failure";
            ran.message = Some("the session reached limits.budget".to_owned());
            ran.failure = Some("budget");
        }
        Ending::NeedsAction => {
            ran.conclusion = "failure";
            ran.message =
                Some("the session asked for a confirmation that no one can give".to_owned());
            ran.failure = Some("agent_failed");
        }
        Ending::Failed(reason) => {
            ran.conclusion = "failure";
            ran.message = Some(scrub_secrets(&reason));
            ran.failure = Some("agent_failed");
        }
    }
    Ok(ran)
}
