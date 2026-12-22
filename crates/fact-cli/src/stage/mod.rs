//! `fact run stage <id>`: executes one job phase (`prepare`, `agent`, `collect`, `finish`) of one
//! stage for one task (`docs/specs/0004-providers.md`, `docs/specs/0005-state-and-reconcile.md`).

mod admit;
mod automation;
mod cursor;
mod hooks;
mod lock;
mod managed;
mod policy;
mod prompt;
mod recovery;
pub(crate) use recovery::can_resume;
mod summary;
#[cfg(test)]
mod tests;

/// The provider name of the Claude action; its agent run is the workflow run of the stage.
const CLAUDE_PROVIDER: &str = "claude-code-action";

use std::fs;
use std::io::Write;
use std::path::PathBuf;

use fact_adapters::broker::TOKEN_FILE_ENV;
use fact_adapters::github::GitHubClient;
use fact_adapters::http::{Method, block_on};
use fact_adapters::issues::GitHubIssues;
use fact_adapters::outputs::{Grant, Landing, apply as apply_outputs_step};
use fact_adapters::pull::{self, FileChange};
use fact_adapters::secret::SecretString;
use fact_adapters::{
    Capability, CapabilityLevel, CapabilitySet, Check, Event, NewPullRequest, PrRef,
    ProjectToolProvider, Provider, ProviderError, ProviderKind, PullRequest, RawEvent,
    RepositoryProvider, Review, RunCx, Stage, StageMarker, StageStatus, TaskId, Verdict,
};
use fact_config::grammar::{Amount, parse_duration};
use fact_config::graph::{Graph, State as EdgeState};
use fact_config::identity::IdentityKind;
use fact_config::inherit::{EffectiveAgent, Plain, Setting, Value};
use fact_config::plan::{AgentShape, FactoryShape};
use fact_config::policy::RepoName;
use fact_config::{Resolved, frontmatter};
use fact_diag::{Diagnostic, codes};
use fact_run::limits::{RunLimits, Seconds, enforce_run_limits};
use fact_run::outputs::{
    Item as OutputItem, Policy as OutputPolicy, check as check_outputs, parse as parse_result_doc,
    slug as output_slug,
};
use fact_run::phase::Phase as RunPhase;
use fact_run::record::{TaskRecord, WriteRecord};
use fact_run::stage::{
    AgentDecision, AgentResult, FinishDecision, FinishDisposition, NextJob, PrepareDecision,
    StageConfig, StageRoute, begin_approval_before, begin_hooks_after, begin_hooks_before,
    begin_outputs, complete_before_hooks, complete_stage, decide_agent, decide_finish,
    decide_prepare,
};
use fact_run::status::Status;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, Phase, RunStageArgs};
use crate::output::Output;
use crate::plan;
use crate::policy::home_repo;
use crate::task;
use crate::validate::Discovered;
use crate::workflow;

const USAGE: u8 = 2;
const OFFLINE: u8 = 7;

const INTENT_PATH: &str = ".fact/result/intent.json";
const RESULT_PATH: &str = ".fact/result/result.json";
const RAW_RESULT_PATH: &str = ".fact/result/raw.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IntentFile {
    stage: String,
    item: u64,
    attempt: u32,
    graph_digest: String,
    target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct RawOutput {
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    writes: Vec<ProposedWrite>,
    #[serde(default)]
    cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProposedWrite {
    kind: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    files: Vec<ProposedFile>,
}

struct OpenPrFiles {
    branch: Option<String>,
    title: Option<String>,
    files: Vec<FileChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProposedFile {
    path: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct StageOutputDoc<'a> {
    schema: &'static str,
    stage: &'a str,
    phase: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    item: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ignored: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retriggered: Option<bool>,
}

pub(crate) fn run<O: Write, E: Write>(
    args: &RunStageArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(args, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &RunStageArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    if global.offline {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0707,
                "`fact run stage` reads GitHub and cannot run offline",
            )
            .help("run it without --offline"),
        );
        return OFFLINE;
    }

    let phase = args.phase.unwrap_or(Phase::Prepare);
    let mut exit = 0_u8;
    let ran = plan::with_factory(global, output, |found, resolved, shape, graph, output| {
        let Some(agent_shape) = shape.agent(&args.id) else {
            exit = unknown_agent(&args.id, resolved, output);
            return exit;
        };
        let Some(effective) = resolved.agents.iter().find(|a| a.id == args.id) else {
            exit = unknown_agent(&args.id, resolved, output);
            return exit;
        };
        let Some(repo) = home_repo(&found.dir, global.repo.as_deref()).or_else(|| {
            deps.env
                .var("GITHUB_REPOSITORY")
                .and_then(|name| RepoName::parse(&name))
        }) else {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "cannot tell which repository to use").help(
                    "pass --repo owner/name, or run fact in a checkout that has an `origin` remote",
                ),
            );
            return task::RUNTIME;
        };
        let item = match resolve_item(args, deps) {
            Ok(item) => item,
            Err(diag) => {
                output.diagnostic(&diag);
                return USAGE;
            }
        };
        let workflow = match workflow::digest(found, resolved) {
            Ok(workflow) => workflow,
            Err(message) => return fail_stage(&StageError::Runtime(message), output),
        };
        run_phase_with_factory(
            &PhaseRunArgs {
                args,
                phase,
                single_phase: args.phase.is_some(),
                global,
                deps,
                found,
                shape,
                graph,
                agent_shape,
                effective,
                facts: resolved.facts.as_ref(),
                home: &repo,
                repo: &repo,
                workflow: &workflow,
                item,
            },
            output,
        )
    });
    if ran != 0 { ran } else { exit }
}

fn workspace_root(found: &Discovered, global: &GlobalArgs) -> PathBuf {
    global.directory.clone().unwrap_or_else(|| {
        found
            .dir
            .parent()
            .and_then(|p| p.parent())
            .unwrap_or(&found.dir)
            .to_path_buf()
    })
}

struct PhaseRunArgs<'a> {
    args: &'a RunStageArgs,
    phase: Phase,
    single_phase: bool,
    global: &'a GlobalArgs,
    deps: &'a AuthDeps,
    found: &'a Discovered,
    shape: &'a FactoryShape,
    graph: &'a Graph,
    agent_shape: &'a AgentShape,
    effective: &'a EffectiveAgent,
    facts: Option<&'a fact_config::policy::Facts>,
    home: &'a RepoName,
    repo: &'a RepoName,
    workflow: &'a str,
    item: u64,
}

fn unknown_agent<O: Write, E: Write>(
    id: &str,
    resolved: &Resolved,
    output: &mut Output<O, E>,
) -> u8 {
    let ids: Vec<&str> = resolved.agents.iter().map(|a| a.id.as_str()).collect();
    let help = match fact_config::keys::closest(id, &ids) {
        Some(near) => format!("did you mean `{near}`?"),
        None => format!("the agents are: {}", ids.join(", ")),
    };
    output.diagnostic(&Diagnostic::new(&codes::MW0204, format!("unknown agent `{id}`")).help(help));
    USAGE
}

fn resolve_item(args: &RunStageArgs, deps: &AuthDeps) -> Result<u64, Box<Diagnostic>> {
    if let Some(raw) = &args.item {
        return raw
            .trim()
            .trim_start_matches('#')
            .parse::<u64>()
            .map_err(|_| {
                Box::new(
                    Diagnostic::new(&codes::MW0901, format!("invalid item `{raw}`"))
                        .help("pass `--item <number>` with a GitHub issue or pull request number"),
                )
            });
    }
    if let Some(raw) = deps
        .env
        .var("FACT_ITEM")
        .or_else(|| deps.env.var("FACT_ITEM_ID"))
        && let Ok(num) = raw.trim().trim_start_matches('#').parse::<u64>()
    {
        return Ok(num);
    }
    let path = deps.env.var("GITHUB_EVENT_PATH").ok_or_else(|| {
        Box::new(
            Diagnostic::new(&codes::MW0901, "missing `--item` and `GITHUB_EVENT_PATH`")
                .help("pass `--item <number>`, or run inside a GitHub Actions job"),
        )
    })?;
    let text = fs::read_to_string(&path).map_err(|err| {
        Box::new(
            Diagnostic::new(&codes::MW0901, format!("could not read {path}")).note(err.to_string()),
        )
    })?;
    let payload: Json = serde_json::from_str(&text).map_err(|err| {
        Box::new(
            Diagnostic::new(&codes::MW0901, format!("invalid event payload in {path}"))
                .note(err.to_string()),
        )
    })?;
    item_from_payload(&payload).ok_or_else(|| {
        Box::new(
            Diagnostic::new(&codes::MW0901, "the event does not name a task item")
                .help("pass `--item <number>`"),
        )
    })
}

fn item_from_payload(payload: &Json) -> Option<u64> {
    if let Some(n) = payload.pointer("/issue/number").and_then(Json::as_u64) {
        return Some(n);
    }
    if let Some(n) = payload.pointer("/inputs/item").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
    }) {
        return Some(n);
    }
    payload
        .pointer("/pull_request/body")
        .and_then(Json::as_str)
        .and_then(|body| {
            let marker = "<!-- fact:item ";
            let start = body.find(marker)? + marker.len();
            let rest = &body[start..];
            let end = rest.find(" -->")?;
            rest[..end].trim().parse::<u64>().ok()
        })
}

struct StageEnv<'a> {
    client: &'a GitHubClient,
    adapter: &'a GitHubIssues,
    login: &'a str,
    config: &'a StageConfig<'a>,
    grant: Grant,
    now: u64,
    repo_token: Option<SecretString>,
}

fn run_phase_with_factory<O: Write, E: Write>(
    ctx: &PhaseRunArgs<'_>,
    output: &mut Output<O, E>,
) -> u8 {
    let client = match plan::client(ctx.global, ctx.deps) {
        Ok(client) if matches!(ctx.phase, Phase::Finish) || !ctx.single_phase => {
            client.client.without_write_replay()
        }
        Ok(client) => client.client,
        Err((diag, code)) => {
            output.diagnostic(&diag);
            return code;
        }
    };
    if !ctx.global.json && ctx.deps.env.var("GITHUB_ACTIONS").as_deref() == Some("true") {
        mask_stage_secrets(ctx.phase, ctx.agent_shape, ctx.deps, output);
    }

    let login = task::factory_login(ctx.shape, ctx.deps);
    let flow: Vec<(String, String)> = ctx
        .shape
        .agents
        .iter()
        .map(|a| (a.id.clone(), a.description.clone()))
        .collect();
    let adapter = GitHubIssues::new(
        client.duplicate(),
        ctx.home.owner(),
        ctx.home.name(),
        &login,
    )
    .with_prefix(&ctx.shape.label_prefix)
    .with_intake_label(&ctx.shape.intake_label)
    .with_flow(flow);
    let adapter = task::token_mode(adapter, ctx.shape, ctx.deps);
    let adapter = match hooks::project_target(ctx.found) {
        Some(project) => adapter.with_project(project),
        None => adapter,
    };

    let now = task::now(ctx.deps);
    let limits = parse_run_limits(ctx.effective);
    let routes: Vec<StageRoute<'_>> = ctx
        .graph
        .edges
        .iter()
        .filter(|edge| edge.state == EdgeState::Valid && edge.from == ctx.args.id)
        .map(|edge| StageRoute {
            outcome: edge.outcome.as_str(),
            to: edge.to.as_str(),
            max_loops: edge.max_loops,
        })
        .collect();
    let stage_config = StageConfig {
        id: &ctx.args.id,
        provider: &ctx.agent_shape.provider,
        has_approval_before: ctx.agent_shape.gate_before.is_some(),
        has_approval_after: ctx.agent_shape.gate_after.is_some(),
        limits,
        routes: &routes,
    };
    let grant = Grant::new(["issues:write", "contents:write", "pull_requests:write"]);
    let repo_token = repo_token(ctx);
    let env = StageEnv {
        client: &client,
        adapter: &adapter,
        login: &login,
        config: &stage_config,
        grant,
        now,
        repo_token,
    };

    match ctx.phase {
        Phase::Prepare => run_prepare_phase(ctx, &env, output),
        Phase::Agent => run_agent_phase(ctx, &env, output),
        Phase::Collect => run_collect(ctx, &env, output),
        Phase::Finish => run_finish_phase(ctx, &env, output),
    }
}

fn run_prepare_phase<O: Write, E: Write>(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    output: &mut Output<O, E>,
) -> u8 {
    let outcome = match task::run_async(execute_prepare(ctx, env), output) {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => return fail_stage(&error, output),
        Err(code) => return code,
    };
    if let Some(summary) = &outcome.summary {
        write_step_summary(ctx.deps, summary);
    }
    if !ctx.single_phase && outcome.next == NextJob::Finish {
        return run_finish_phase(ctx, env, output);
    }
    if !ctx.args.run.dry_run {
        write_github_output(ctx.deps, "next", outcome.next.as_str());
    }
    report_prepare(&outcome, &ctx.args.id, ctx.item, ctx.global.json, output)
}

fn run_agent_phase<O: Write, E: Write>(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    output: &mut Output<O, E>,
) -> u8 {
    let ran = {
        let mut log = |line: &str| output.hint(line);
        block_on(execute_agent(ctx, env, &mut log))
    };
    let outcome = match ran {
        Ok(Ok(out)) => out,
        Ok(Err(error)) => return fail_stage(&error, output),
        Err(error) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                    .note(error.to_string()),
            );
            return task::RUNTIME;
        }
    };
    if let Some(summary) = &outcome.summary {
        write_step_summary(ctx.deps, summary);
    }
    report_agent(&outcome, &ctx.args.id, ctx.item, ctx.global.json, output)
}

fn run_finish_phase<O: Write, E: Write>(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    output: &mut Output<O, E>,
) -> u8 {
    let outcome = match task::run_async(execute_finish(ctx, env), output) {
        Ok(Ok(out)) => out,
        Ok(Err(error)) => return fail_stage(&error, output),
        Err(code) => return code,
    };
    if let Some(summary) = &outcome.summary {
        write_step_summary(ctx.deps, summary);
    }
    report_finish(&outcome, &ctx.args.id, ctx.item, ctx.global.json, output)
}

enum StageError {
    Provider(ProviderError),
    Runtime(String),
}

impl From<ProviderError> for StageError {
    fn from(value: ProviderError) -> Self {
        Self::Provider(value)
    }
}

fn fail_stage<O: Write, E: Write>(error: &StageError, output: &mut Output<O, E>) -> u8 {
    match error {
        StageError::Provider(err) => task::failed(err, output),
        StageError::Runtime(msg) => {
            output.diagnostic(&Diagnostic::new(&codes::MW0003, msg.clone()));
            task::RUNTIME
        }
    }
}

/// The token that a claude-managed session mounts the repository with: the broker-minted
/// read-only token from `FACT_TOKEN_FILE`, or in `actions-token` mode the job's own token.
/// Never a person's token.
fn repo_token(ctx: &PhaseRunArgs<'_>) -> Option<SecretString> {
    let in_job = ctx.deps.env.var("GITHUB_ACTIONS").as_deref() == Some("true");
    if !in_job {
        return None;
    }
    if ctx.shape.identity.uses_broker() {
        return ctx
            .deps
            .env
            .var(TOKEN_FILE_ENV)
            .and_then(|path| fs::read_to_string(path.trim()).ok())
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
            .map(SecretString::new);
    }
    (ctx.shape.identity.kind == IdentityKind::ActionsToken)
        .then(|| ctx.deps.env.var("GH_TOKEN"))
        .flatten()
        .filter(|token| !token.trim().is_empty())
        .map(SecretString::new)
}

fn mask_lines<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for value in values {
        for line in value.lines() {
            if !line.is_empty() {
                out.push_str("::add-mask::");
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

fn github_output_entry(name: &str, value: &str) -> Option<String> {
    if name.is_empty()
        || name
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    {
        return None;
    }
    if !value.contains('\n') && !value.contains('\r') {
        return Some(format!("{name}={value}\n"));
    }
    let mut delimiter = "FACT_EOF".to_owned();
    while value.contains(&delimiter) {
        delimiter.push('_');
    }
    Some(format!("{name}<<{delimiter}\n{value}\n{delimiter}\n"))
}

fn mask_stage_secrets<O: Write, E: Write>(
    phase: Phase,
    agent_shape: &AgentShape,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) {
    let names: &[String] = match phase {
        Phase::Prepare => &agent_shape.prepare_secrets,
        Phase::Agent => &agent_shape.secrets,
        Phase::Finish => &agent_shape.finish_secrets,
        Phase::Collect => &[],
    };
    for name in names {
        if let Some(value) = deps.env.var(name) {
            for line in mask_lines([value.as_str()]).lines() {
                output.result(line);
            }
        }
    }
}

struct PrepareOutcome {
    next: NextJob,
    status: String,
    ignored: Option<String>,
    summary: Option<String>,
}

async fn destination(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
) -> Result<RepoName, StageError> {
    let home = ctx.home.to_string();
    match workflow::destination(ctx.shape, ctx.workflow, &home, record) {
        Ok(repo) => Ok(repo),
        Err(reason) => {
            if matches!(ctx.phase, Phase::Prepare | Phase::Finish)
                && !ctx.args.run.dry_run
                && matches!(record.status, Status::Running | Status::Waiting)
                && !workflow::awaits_target(ctx.shape, record)
            {
                let id = TaskId::new(ctx.item.to_string());
                let cx = RunCx::factory();
                let paused = workflow::pause(record, reason, env.now);
                env.adapter.write_record(&cx, &id, &paused).await?;
                env.adapter
                    .set_stage(&cx, &id, &task::marker_of(&paused))
                    .await?;
                env.adapter.reply(&cx, &id, reason).await?;
            }
            Err(StageError::Runtime(format!("task #{}: {reason}", ctx.item)))
        }
    }
}

async fn execute_prepare(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
) -> Result<PrepareOutcome, StageError> {
    let cx = RunCx::factory();
    let task_id = TaskId::new(ctx.item.to_string());
    let marker = match env.adapter.task(&cx, &task_id).await {
        Ok(state) => state.stage.map(|m| m.stage.as_str().to_owned()),
        Err(ProviderError::NotFound { .. }) => {
            return Ok(PrepareOutcome {
                next: NextJob::None,
                status: "ignored".to_owned(),
                ignored: Some("the task is not in the factory".to_owned()),
                summary: None,
            });
        }
        Err(err) => return Err(err.into()),
    };
    let Some(record) = env.adapter.record(&cx, &task_id).await? else {
        return Ok(PrepareOutcome {
            next: NextJob::None,
            status: "ignored".to_owned(),
            ignored: Some("the task has no record".to_owned()),
            summary: None,
        });
    };
    if workflow::awaits_target(ctx.shape, &record) {
        return Ok(PrepareOutcome {
            next: NextJob::None,
            status: "waiting".to_owned(),
            ignored: Some("waiting for a repository label".to_owned()),
            summary: None,
        });
    }
    let repo = destination(ctx, env, &record).await?;
    let ctx = &PhaseRunArgs {
        repo: &repo,
        ..*ctx
    };
    if automation::is_automation(ctx)
        && record.stage == ctx.args.id
        && record.phase == Some(RunPhase::Agent)
        && !ctx.args.run.dry_run
        && let Some(outcome) = prepare_automation(ctx, env, &cx, &task_id, &record).await?
    {
        return Ok(outcome);
    }
    let outcome = match decide_prepare(marker.as_deref(), Some(&record), env.config, env.now) {
        PrepareDecision::Ignore(why) => Ok(PrepareOutcome {
            next: NextJob::None,
            status: "ignored".to_owned(),
            ignored: Some(why),
            summary: None,
        }),
        PrepareDecision::PassThroughFinish => Ok(PrepareOutcome {
            next: NextJob::Finish,
            status: record.status.to_string(),
            ignored: None,
            summary: None,
        }),
        PrepareDecision::AskApprovalBefore => {
            prepare_approval_before(ctx, env, &cx, &task_id, &record).await
        }
        PrepareDecision::RunBeforeHooks => {
            prepare_before_hooks(ctx, env, &cx, &task_id, &record).await
        }
    }?;
    if !matches!(outcome.next, NextJob::Agent) || ctx.args.run.dry_run {
        return Ok(outcome);
    }
    if cursor::is_cursor(ctx) {
        prepare_cursor_branch(ctx, env, &record).await?;
    }
    if automation::is_automation(ctx) {
        let started = env.adapter.record(&cx, &task_id).await?.unwrap_or(record);
        return prepare_automation(ctx, env, &cx, &task_id, &started)
            .await
            .map(|waiting| waiting.unwrap_or(outcome));
    }
    Ok(outcome)
}

async fn prepare_automation(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
) -> Result<Option<PrepareOutcome>, StageError> {
    let waiting = |summary: &str| PrepareOutcome {
        next: NextJob::None,
        status: "running".to_owned(),
        ignored: None,
        summary: Some(summary.to_owned()),
    };
    if automation::set_marker(ctx, env, cx, task_id, record).await? {
        return Ok(Some(waiting(
            "set the run marker; waiting for the automation",
        )));
    }
    if !fact_run::automation::awaits_result(record) {
        return Ok(None);
    }
    if automation::latest_result(ctx, env, record).await?.is_some() {
        return Ok(Some(PrepareOutcome {
            next: NextJob::Finish,
            status: "running".to_owned(),
            ignored: None,
            summary: None,
        }));
    }
    Ok(Some(waiting("waiting for the automation's result comment")))
}

async fn prepare_cursor_branch(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
) -> Result<(), StageError> {
    let meta = fetch_item_meta(env.client, ctx, env.login).await?;
    let branch = branch_for_task(ctx.item, &meta.title, record);
    cursor::create_branch(
        env,
        ctx.repo.owner(),
        ctx.repo.name(),
        &branch,
        &meta.default_branch,
    )
    .await
}

async fn prepare_approval_before(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
) -> Result<PrepareOutcome, StageError> {
    if ctx.args.run.dry_run {
        return Ok(PrepareOutcome {
            next: NextJob::None,
            status: "waiting".to_owned(),
            ignored: None,
            summary: Some(summary::render(&summary::SummaryInput {
                factory: ctx.shape.name.as_deref().unwrap_or("factory"),
                stage: &ctx.args.id,
                phase: "prepare (dry-run)",
                item: ctx.item,
                attempt: record.attempt,
                status: "waiting",
                outcome: None,
                summary: Some("would wait for approval before running"),
                cost_usd: None,
                writes: &[],
                note: None,
            })),
        });
    }
    let updated = begin_approval_before(record, env.now)
        .map_err(|err| StageError::Runtime(err.to_string()))?;
    env.adapter.write_record(cx, task_id, &updated).await?;
    let msg = render_gate_message(ctx, env.client, &updated, "before", None).await?;
    env.adapter.reply(cx, task_id, &msg).await?;
    env.adapter
        .set_stage(
            cx,
            task_id,
            &StageMarker {
                stage: Stage::new(&ctx.args.id),
                status: StageStatus::Waiting,
            },
        )
        .await?;
    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "prepare",
        item: ctx.item,
        attempt: updated.attempt,
        status: "waiting",
        outcome: None,
        summary: Some("Waiting for `approval.before`"),
        cost_usd: None,
        writes: &[],
        note: None,
    });
    Ok(PrepareOutcome {
        next: NextJob::None,
        status: "waiting".to_owned(),
        ignored: None,
        summary: Some(md),
    })
}

async fn prepare_before_hooks(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
) -> Result<PrepareOutcome, StageError> {
    if ctx.args.run.dry_run {
        return Ok(PrepareOutcome {
            next: NextJob::Agent,
            status: "running".to_owned(),
            ignored: None,
            summary: Some(summary::render(&summary::SummaryInput {
                factory: ctx.shape.name.as_deref().unwrap_or("factory"),
                stage: &ctx.args.id,
                phase: "prepare (dry-run)",
                item: ctx.item,
                attempt: record.attempt,
                status: "running",
                outcome: None,
                summary: Some("would run `hooks.before` and start agent"),
                cost_usd: None,
                writes: &[],
                note: None,
            })),
        });
    }
    let intent =
        begin_hooks_before(record, env.now).map_err(|err| StageError::Runtime(err.to_string()))?;
    env.adapter.write_record(cx, task_id, &intent).await?;

    let steps = hooks::parse(ctx.effective, "before");
    let item_meta = fetch_item_meta(env.client, ctx, env.login).await?;
    let branch = branch_for_task(ctx.item, &item_meta.title, &intent);
    let admitted = match lock::recheck(ctx).and_then(|()| policy::recheck(ctx, env)) {
        Ok(()) => {
            admit::admit_factory_run(env.adapter, cx, ctx.shape, task_id, &intent, env.now).await
        }
        Err(summary) => Err(summary),
    };
    let hook_out = match admitted {
        Err(summary) => hooks::HookRunOutcome {
            passed: false,
            failure_summary: Some(summary),
            executed: 0,
            masks: Vec::new(),
        },
        Ok(()) => run_before_hook_steps(ctx, env, &intent, item_meta, &branch, &steps).await,
    };
    let (mut after_hooks, next) = complete_before_hooks(
        &intent,
        hook_out.passed,
        hook_out.failure_summary.clone(),
        env.config,
        Some(&branch),
        env.now,
    )
    .map_err(|err| StageError::Runtime(err.to_string()))?;
    if matches!(next, NextJob::Agent) {
        after_hooks.finish = None;
        let run = recovery::owner(ctx);
        after_hooks.current_mut().workflow_run.clone_from(&run);
        if ctx.agent_shape.provider == CLAUDE_PROVIDER {
            after_hooks.current_mut().run = run;
        }
    }
    env.adapter.write_record(cx, task_id, &after_hooks).await?;

    apply_prepare_marker(
        ctx,
        env.adapter,
        cx,
        task_id,
        next,
        hook_out.passed,
        hook_out.failure_summary.as_deref(),
    )
    .await?;
    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "prepare",
        item: ctx.item,
        attempt: after_hooks.attempt,
        status: &after_hooks.status.to_string(),
        outcome: after_hooks
            .stages
            .get(&ctx.args.id)
            .and_then(|s| s.outcome.as_deref()),
        summary: hook_out.failure_summary.as_deref(),
        cost_usd: None,
        writes: &[],
        note: None,
    });
    Ok(PrepareOutcome {
        next,
        status: after_hooks.status.to_string(),
        ignored: None,
        summary: Some(md),
    })
}

/// Turns a run that spent more than its budget into a `budget` failure. The finish time is later
/// than the end of the run, so elapsed time is not checked here; the agent deadline covers it.
fn apply_spend_limit(agent_result: &mut AgentResult, limits: &RunLimits, now: Seconds) {
    if agent_result.failure_reason.is_some() {
        return;
    }
    if let Err(breach) = enforce_run_limits(limits, None, now, None, agent_result.cost_usd) {
        agent_result.failure_reason = Some(breach.reason().to_owned());
        agent_result.summary = Some(breach.summary());
    }
}

async fn run_before_hook_steps(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    intent: &TaskRecord,
    item_meta: ItemMeta,
    branch: &str,
    steps: &[hooks::HookStep],
) -> hooks::HookRunOutcome {
    let default_branch = item_meta.default_branch.clone();
    let repo_url = format!(
        "https://github.com/{}/{}",
        ctx.repo.owner(),
        ctx.repo.name()
    );
    let full_name = format!("{}/{}", ctx.repo.owner(), ctx.repo.name());
    let vars = prompt::TemplateVars {
        factory: prompt::FactoryVar {
            name: ctx.shape.name.as_deref().unwrap_or("factory"),
        },
        repo: prompt::RepoVar {
            full_name: &full_name,
            default_branch: &default_branch,
            url: &repo_url,
        },
        item: item_meta.into_var(ctx.item),
        stage: prompt::StageVar {
            id: &ctx.args.id,
            description: &ctx.agent_shape.description,
            intent: &ctx.agent_shape.intent,
            attempt: intent.attempt,
            branch,
            outcome: None,
        },
        handoffs: prompt::handoffs_of(Some(intent)),
        pr: None,
        review: None,
    };
    let workdir = workspace_root(ctx.found, ctx.global);
    let hook_cx = hooks::HookCx {
        client: env.client,
        adapter: env.adapter,
        home: ctx.home,
        code: ctx.repo,
        item: ctx.item,
        item_kind: "issue",
        stage_id: &ctx.args.id,
        workdir: &workdir,
        deps: ctx.deps,
        vars: &vars,
    };
    hooks::execute(steps, None, &hook_cx).await
}

async fn apply_prepare_marker(
    ctx: &PhaseRunArgs<'_>,
    adapter: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    next: NextJob,
    hooks_ok: bool,
    failure_summary: Option<&str>,
) -> Result<(), StageError> {
    match next {
        NextJob::None => {
            if hooks_ok {
                adapter
                    .set_stage(
                        cx,
                        task_id,
                        &StageMarker {
                            stage: Stage::new(&ctx.args.id),
                            status: StageStatus::Queued,
                        },
                    )
                    .await?;
            } else {
                let reason = failure_summary.unwrap_or("before hook failed");
                adapter
                    .reply(
                        cx,
                        task_id,
                        &format!(
                            "Stage `{}` failed in `hooks.before`:\n\n{reason}",
                            ctx.args.id
                        ),
                    )
                    .await?;
                adapter
                    .set_stage(
                        cx,
                        task_id,
                        &StageMarker {
                            stage: Stage::new(&ctx.args.id),
                            status: StageStatus::Failed,
                        },
                    )
                    .await?;
            }
        }
        NextJob::Agent => {
            adapter
                .set_stage(
                    cx,
                    task_id,
                    &StageMarker {
                        stage: Stage::new(&ctx.args.id),
                        status: StageStatus::Running,
                    },
                )
                .await?;
        }
        NextJob::Finish => {}
    }
    Ok(())
}

struct AgentPhaseOutcome {
    status: String,
    ignored: Option<String>,
    summary: Option<String>,
}

async fn execute_agent(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    log: &mut dyn FnMut(&str),
) -> Result<AgentPhaseOutcome, StageError> {
    let cx = RunCx::factory();
    let task_id = TaskId::new(ctx.item.to_string());
    let marker = match env.adapter.task(&cx, &task_id).await {
        Ok(state) => state.stage.map(|m| m.stage.as_str().to_owned()),
        Err(ProviderError::NotFound { .. }) => {
            return Ok(AgentPhaseOutcome {
                status: "ignored".to_owned(),
                ignored: Some("the task is not in the factory".to_owned()),
                summary: None,
            });
        }
        Err(err) => return Err(err.into()),
    };
    let Some(record) = env.adapter.record(&cx, &task_id).await? else {
        return Ok(AgentPhaseOutcome {
            status: "ignored".to_owned(),
            ignored: Some("the task has no record".to_owned()),
            summary: None,
        });
    };
    if let AgentDecision::Ignore(why) = decide_agent(marker.as_deref(), Some(&record), &ctx.args.id)
    {
        return Ok(AgentPhaseOutcome {
            status: "ignored".to_owned(),
            ignored: Some(why),
            summary: None,
        });
    }

    let owner = record
        .stages
        .get(&record.stage)
        .and_then(|stage| stage.workflow_run.as_ref());
    if owner != recovery::owner(ctx).as_ref() {
        return Err(StageError::Runtime(format!(
            "task #{} belongs to a different workflow run. Use the job that prepared this attempt",
            ctx.item
        )));
    }
    let repo = destination(ctx, env, &record).await?;
    let ctx = &PhaseRunArgs {
        repo: &repo,
        ..*ctx
    };
    policy::recheck(ctx, env).map_err(StageError::Runtime)?;
    let body_template = read_prompt_body(ctx)?;
    let item_meta = fetch_item_meta(env.client, ctx, env.login).await?;
    let branch = branch_for_task(ctx.item, &item_meta.title, &record);
    let default_branch = item_meta.default_branch.clone();
    let pr_var = fetch_pr_var(env.client, ctx.repo, ctx.item, &branch).await;
    let review_var = match &pr_var {
        Some(pr) => fetch_review_var(env.client, ctx.repo, pr.number).await,
        None => None,
    };
    let full_name = format!("{}/{}", ctx.repo.owner(), ctx.repo.name());
    let repo_url = format!("https://github.com/{full_name}");
    let vars = prompt::TemplateVars {
        factory: prompt::FactoryVar {
            name: ctx.shape.name.as_deref().unwrap_or("factory"),
        },
        repo: prompt::RepoVar {
            full_name: &full_name,
            default_branch: &default_branch,
            url: &repo_url,
        },
        item: item_meta.into_var(ctx.item),
        stage: prompt::StageVar {
            id: &ctx.args.id,
            description: &ctx.agent_shape.description,
            intent: &ctx.agent_shape.intent,
            attempt: record.attempt,
            branch: &branch,
            outcome: None,
        },
        handoffs: prompt::handoffs_of(Some(&record)),
        pr: pr_var,
        review: review_var,
    };
    let rendered_prompt = prompt::render(&body_template, &vars).map_err(StageError::Runtime)?;
    if !ctx.args.run.dry_run {
        save_intent(ctx, &record, &branch)?;
    }
    if cursor::is_cursor(ctx) {
        return execute_cursor_agent(ctx, env, &record, &branch, &rendered_prompt).await;
    }
    if managed::is_managed(ctx) {
        let run = AgentRun {
            record: &record,
            branch: &branch,
            prompt: &rendered_prompt,
        };
        return execute_managed_agent(ctx, env, &run, log).await;
    }
    write_agent_outputs(ctx, env, &record, &full_name, rendered_prompt);
    Ok(prepared_outcome(ctx, &record))
}

fn write_agent_outputs(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
    full_name: &str,
    rendered_prompt: String,
) {
    let claude_args = prompt::claude_args(ctx.effective, &env.config.limits);
    if !ctx.args.run.dry_run {
        let prompt = if record.target.is_some() {
            write_github_output(ctx.deps, "target", full_name);
            format!(
                "The code repository {full_name} is checked out under .fact/code/. Work in that directory and report paths relative to it.\n\n{rendered_prompt}"
            )
        } else {
            rendered_prompt
        };
        write_github_output(ctx.deps, "prompt", &prompt);
        write_github_output(ctx.deps, "allowed_bots", env.login);
        write_github_output(ctx.deps, "claude_args", &claude_args);
    }
}

fn prepared_outcome(ctx: &PhaseRunArgs<'_>, record: &TaskRecord) -> AgentPhaseOutcome {
    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "agent",
        item: ctx.item,
        attempt: record.attempt,
        status: "running",
        outcome: None,
        summary: Some("Prepared read-only context and agent prompt"),
        cost_usd: None,
        writes: &[],
        note: None,
    });
    AgentPhaseOutcome {
        status: "running".to_owned(),
        ignored: None,
        summary: Some(md),
    }
}

async fn execute_cursor_agent(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    record: &TaskRecord,
    branch: &str,
    prompt: &str,
) -> Result<AgentPhaseOutcome, StageError> {
    if ctx.args.run.dry_run {
        return Ok(AgentPhaseOutcome {
            status: "running".to_owned(),
            ignored: None,
            summary: Some(format!(
                "dry run: would dispatch a Cursor agent for `{}`",
                ctx.args.id
            )),
        });
    }
    let ended = cursor::run(ctx, env, record, branch, prompt).await?;
    let mut result = normalize_agent_result(ended.conclusion, &ended.output);
    if let Some(message) = &ended.message {
        result.summary = Some(format!("the Cursor run failed: {message}"));
        result.failure_reason = Some("agent_failed".to_owned());
    }
    let root = workspace_root(ctx.found, ctx.global);
    write_result_files(&root, &result, &ended.output);
    let cx = RunCx::factory();
    let task_id = TaskId::new(ctx.item.to_string());
    let mut noted = record.clone();
    let stage = noted.current_mut();
    stage.provider = Some("cursor".to_owned());
    stage.run = Some(ended.agent.clone());
    stage.branch = Some(branch.to_owned());
    env.adapter.write_record(&cx, &task_id, &noted).await?;

    let link = ended
        .url
        .as_deref()
        .map_or_else(String::new, |url| format!(" ({url})"));
    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "agent",
        item: ctx.item,
        attempt: record.attempt,
        status: "running",
        outcome: Some(&result.outcome),
        summary: Some(&format!(
            "Cursor agent `{}`{link} ended with `{}`",
            ended.agent, ended.conclusion
        )),
        cost_usd: None,
        writes: &[],
        note: None,
    });
    Ok(AgentPhaseOutcome {
        status: "running".to_owned(),
        ignored: None,
        summary: Some(md),
    })
}

struct AgentRun<'a> {
    record: &'a TaskRecord,
    branch: &'a str,
    prompt: &'a str,
}

async fn execute_managed_agent(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    run: &AgentRun<'_>,
    log: &mut dyn FnMut(&str),
) -> Result<AgentPhaseOutcome, StageError> {
    let AgentRun {
        record,
        branch,
        prompt,
    } = *run;
    if ctx.args.run.dry_run {
        return Ok(AgentPhaseOutcome {
            status: "running".to_owned(),
            ignored: None,
            summary: Some(format!(
                "dry run: would start a Claude Managed Agents session for `{}`",
                ctx.args.id
            )),
        });
    }
    let ran = managed::run(ctx, env, record, branch, prompt, log).await?;
    let mut result = normalize_agent_result(ran.conclusion, &ran.output);
    if let Some(message) = &ran.message {
        result.summary = Some(format!("the session failed: {message}"));
        result.failure_reason = ran.failure.map(str::to_owned);
    }
    let root = workspace_root(ctx.found, ctx.global);
    write_result_files(&root, &result, &ran.output);
    let cx = RunCx::factory();
    let task_id = TaskId::new(ctx.item.to_string());
    let mut noted = record.clone();
    let stage = noted.current_mut();
    stage.provider = Some(fact_config::plan::MANAGED_PROVIDER.to_owned());
    stage.run = Some(ran.session.clone());
    stage.branch = Some(branch.to_owned());
    env.adapter.write_record(&cx, &task_id, &noted).await?;

    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "agent",
        item: ctx.item,
        attempt: record.attempt,
        status: "running",
        outcome: Some(&result.outcome),
        summary: Some(&format!(
            "Claude Managed Agents session `{}` ended with `{}`",
            ran.session, ran.conclusion
        )),
        cost_usd: None,
        writes: &[],
        note: None,
    });
    Ok(AgentPhaseOutcome {
        status: "running".to_owned(),
        ignored: None,
        summary: Some(md),
    })
}

fn write_result_files(root: &std::path::Path, result: &AgentResult, raw_output: &str) {
    if let Ok(text) = serde_json::to_string_pretty(result) {
        let _ = write_local_file(root.join(RESULT_PATH), &text);
    }
    if result.failure_reason.is_none() && !raw_output.trim().is_empty() {
        let _ = write_local_file(root.join(RAW_RESULT_PATH), raw_output);
    } else {
        let _ = fs::remove_file(root.join(RAW_RESULT_PATH));
    }
}

fn read_prompt_body(ctx: &PhaseRunArgs<'_>) -> Result<String, StageError> {
    let source = ctx
        .found
        .files
        .iter()
        .find(|file| {
            file.path.ends_with(&format!("/{}.md", ctx.args.id))
                || std::path::Path::new(&file.path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    == Some(&ctx.args.id)
        })
        .ok_or_else(|| {
            StageError::Runtime(format!("agent file for `{}` not found", ctx.args.id))
        })?;
    let split =
        frontmatter::split(&source.text).map_err(|err| StageError::Runtime(format!("{err:?}")))?;
    Ok(split.body.to_owned())
}

fn save_intent(
    ctx: &PhaseRunArgs<'_>,
    record: &TaskRecord,
    branch: &str,
) -> Result<(), StageError> {
    let intent = IntentFile {
        stage: ctx.args.id.clone(),
        item: ctx.item,
        attempt: record.attempt,
        graph_digest: ctx.workflow.to_owned(),
        target: record.target.clone(),
        branch: Some(branch.to_owned()),
    };
    let root = workspace_root(ctx.found, ctx.global);
    let json = serde_json::to_string_pretty(&intent)
        .map_err(|err| StageError::Runtime(format!("cannot encode the stage intent: {err}")))?;
    write_local_file(root.join(INTENT_PATH), &json)
        .map_err(|err| StageError::Runtime(format!("cannot save {INTENT_PATH}: {err}")))
}

async fn check_collection(ctx: &PhaseRunArgs<'_>, env: &StageEnv<'_>) -> Result<u32, StageError> {
    let cx = RunCx::factory();
    let id = TaskId::new(ctx.item.to_string());
    let record = env.adapter.record(&cx, &id).await?.ok_or_else(|| {
        StageError::Runtime("cannot collect results without a saved task".to_owned())
    })?;
    destination(ctx, env, &record).await?;
    if record.stage != ctx.args.id
        || record.phase != Some(RunPhase::Agent)
        || record.status != Status::Running
    {
        return Err(StageError::Runtime(format!(
            "task #{} is not collecting results for this stage. Check the current attempt",
            ctx.item
        )));
    }
    recovery::check_result(ctx, &record)?;
    Ok(record.attempt)
}

fn run_collect<O: Write, E: Write>(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    output: &mut Output<O, E>,
) -> u8 {
    let attempt = match task::run_async(check_collection(ctx, env), output) {
        Ok(Ok(attempt)) => attempt,
        Ok(Err(error)) => return fail_stage(&error, output),
        Err(code) => return code,
    };
    let (args, global, deps) = (ctx.args, ctx.global, ctx.deps);
    let root = workspace_root(ctx.found, global);
    let reported = deps.env.var("FACT_AGENT_CONCLUSION");
    let written = if reported.is_none() && deps.env.var("FACT_AGENT_OUTPUT").is_none() {
        fs::read_to_string(root.join(RESULT_PATH))
            .ok()
            .and_then(|text| serde_json::from_str::<AgentResult>(&text).ok())
    } else {
        None
    };
    let conclusion = reported.unwrap_or_else(|| "success".to_owned());
    let result = written.unwrap_or_else(|| {
        let raw_output = deps.env.var("FACT_AGENT_OUTPUT").unwrap_or_default();
        let result = normalize_agent_result(&conclusion, &raw_output);
        if !args.run.dry_run {
            write_result_files(&root, &result, &raw_output);
        }
        result
    });
    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &args.id,
        phase: "collect",
        item: ctx.item,
        attempt,
        status: if result.outcome == "failed" {
            "failed"
        } else {
            "collected"
        },
        outcome: Some(&result.outcome),
        summary: result.summary.as_deref(),
        cost_usd: result.cost_usd,
        writes: &[],
        note: None,
    });
    write_step_summary(deps, &md);

    if global.json {
        let doc = StageOutputDoc {
            schema: "fact.run.stage/v1",
            stage: &args.id,
            phase: "collect",
            item: Some(ctx.item),
            next: None,
            outcome: Some(result.outcome),
            status: Some(conclusion),
            ignored: None,
            retriggered: None,
        };
        if let Ok(text) = serde_json::to_string_pretty(&doc) {
            output.result(&text);
        }
    } else {
        output.result(&format!(
            "  Collected `{}` outcome `{}`",
            args.id, result.outcome
        ));
    }
    0
}

fn normalize_agent_result(conclusion: &str, raw_output: &str) -> AgentResult {
    match conclusion {
        "cancelled" => AgentResult {
            outcome: "failed".to_owned(),
            summary: Some("agent job was cancelled".to_owned()),
            writes: Vec::new(),
            cost_usd: None,
            failure_reason: Some("interrupted".to_owned()),
        },
        "timed_out" => AgentResult {
            outcome: "failed".to_owned(),
            summary: Some("agent job timed out".to_owned()),
            writes: Vec::new(),
            cost_usd: None,
            failure_reason: Some("timeout".to_owned()),
        },
        "skipped" => AgentResult {
            outcome: "failed".to_owned(),
            summary: Some("agent job was skipped".to_owned()),
            writes: Vec::new(),
            cost_usd: None,
            failure_reason: Some("interrupted".to_owned()),
        },
        "failure" if raw_output.trim().is_empty() => AgentResult {
            outcome: "failed".to_owned(),
            summary: Some("agent step failed without output".to_owned()),
            writes: Vec::new(),
            cost_usd: None,
            failure_reason: Some("agent_failed".to_owned()),
        },
        _ => {
            if raw_output.trim().is_empty() {
                return AgentResult {
                    outcome: "failed".to_owned(),
                    summary: Some("the agent returned no structured result".to_owned()),
                    writes: Vec::new(),
                    cost_usd: None,
                    failure_reason: Some("invalid_output".to_owned()),
                };
            }
            match parse_result_doc(raw_output) {
                Ok(doc) => {
                    let raw_meta: Option<RawOutput> = serde_json::from_str(raw_output).ok();
                    let writes = doc
                        .writes
                        .into_iter()
                        .map(|w| WriteRecord {
                            kind: w.kind,
                            id: None,
                            applied: false,
                            staged: false,
                            rejected: None,
                        })
                        .collect();
                    AgentResult {
                        outcome: doc.outcome,
                        summary: doc.summary,
                        writes,
                        cost_usd: raw_meta.and_then(|r| r.cost_usd),
                        failure_reason: None,
                    }
                }
                Err(err) => AgentResult {
                    outcome: "failed".to_owned(),
                    summary: Some(err.to_string()),
                    writes: Vec::new(),
                    cost_usd: None,
                    failure_reason: Some("invalid_output".to_owned()),
                },
            }
        }
    }
}

struct FinishPhaseOutcome {
    status: String,
    outcome: Option<String>,
    retriggered: bool,
    ignored: Option<String>,
    summary: Option<String>,
}

async fn execute_finish(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
) -> Result<FinishPhaseOutcome, StageError> {
    let cx = RunCx::factory();
    let task_id = TaskId::new(ctx.item.to_string());
    let marker = match env.adapter.task(&cx, &task_id).await {
        Ok(state) => state.stage.map(|m| m.stage.as_str().to_owned()),
        Err(ProviderError::NotFound { .. }) => {
            return Ok(FinishPhaseOutcome {
                status: "ignored".to_owned(),
                outcome: None,
                retriggered: false,
                ignored: Some("the task is not in the factory".to_owned()),
                summary: None,
            });
        }
        Err(err) => return Err(err.into()),
    };
    let Some(record) = env.adapter.record(&cx, &task_id).await? else {
        return Ok(FinishPhaseOutcome {
            status: "ignored".to_owned(),
            outcome: None,
            retriggered: false,
            ignored: Some("the task has no record".to_owned()),
            summary: None,
        });
    };

    let repo = destination(ctx, env, &record).await?;
    let ctx = &PhaseRunArgs {
        repo: &repo,
        ..*ctx
    };
    policy::recheck(ctx, env).map_err(StageError::Runtime)?;
    match decide_finish(marker.as_deref(), Some(&record), &ctx.args.id) {
        FinishDecision::Ignore(why) => Ok(FinishPhaseOutcome {
            status: "ignored".to_owned(),
            outcome: None,
            retriggered: false,
            ignored: Some(why),
            summary: None,
        }),
        FinishDecision::ResumeBeforeRejected
        | FinishDecision::ResumeAfterApproval
        | FinishDecision::ResumeAfterRejected
        | FinishDecision::ResumeAfterChangesRequested => {
            if ctx.args.run.dry_run {
                return Ok(FinishPhaseOutcome {
                    status: record.status.to_string(),
                    outcome: record
                        .stages
                        .get(&ctx.args.id)
                        .and_then(|s| s.outcome.clone()),
                    retriggered: false,
                    ignored: None,
                    summary: None,
                });
            }
            let finished = complete_stage(&record, true, None, env.config, env.now)
                .map_err(|err| StageError::Runtime(err.to_string()))?;
            apply_finish_outcome(ctx, env.client, env.adapter, &cx, &task_id, &finished, &[]).await
        }
        FinishDecision::ApplyAgentResult
            if automation::is_automation(ctx) && record.phase == Some(RunPhase::Agent) =>
        {
            finish_automation_result(ctx, env, &cx, &task_id, &record).await
        }
        FinishDecision::ApplyAgentResult => {
            finish_agent_result(ctx, env, &cx, &task_id, &record).await
        }
    }
}

fn dry_run_finish(
    ctx: &PhaseRunArgs<'_>,
    record: &TaskRecord,
    agent_result: AgentResult,
    checked: Option<&fact_run::outputs::Checked>,
) -> FinishPhaseOutcome {
    let preview_writes = checked.map_or_else(|| agent_result.writes.clone(), |c| c.records(&[]));
    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "finish (dry-run)",
        item: ctx.item,
        attempt: record.attempt,
        status: &record.status.to_string(),
        outcome: Some(&agent_result.outcome),
        summary: agent_result.summary.as_deref(),
        cost_usd: agent_result.cost_usd,
        writes: &preview_writes,
        note: None,
    });
    FinishPhaseOutcome {
        status: record.status.to_string(),
        outcome: Some(agent_result.outcome),
        retriggered: false,
        ignored: None,
        summary: Some(md),
    }
}

fn parse_agent_result(text: Option<&str>) -> AgentResult {
    text.and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| AgentResult {
            outcome: "failed".to_owned(),
            summary: Some("agent job produced no result".to_owned()),
            writes: Vec::new(),
            cost_usd: None,
            failure_reason: Some("interrupted".to_owned()),
        })
}

async fn save_output_receipts(
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
    writes: Vec<WriteRecord>,
) -> Result<TaskRecord, StageError> {
    let mut after_hooks_rec = begin_hooks_after(record, writes, env.now)
        .map_err(|err| StageError::Runtime(err.to_string()))?;
    recovery::current(env, cx, task_id, record).await?;
    recovery::point(
        &mut after_hooks_rec,
        fact_run::finish::Checkpoint::NextHook(0),
    )?;
    env.adapter
        .write_record(cx, task_id, &after_hooks_rec)
        .await?;
    Ok(after_hooks_rec)
}

async fn save_output_intent(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
    agent_result: &AgentResult,
) -> Result<(TaskRecord, bool), StageError> {
    let (mut after_outputs_rec, proceed) = begin_outputs(record, agent_result, env.now)
        .map_err(|err| StageError::Runtime(err.to_string()))?;
    recovery::current(env, cx, task_id, record).await?;
    if after_outputs_rec.phase == Some(RunPhase::Outputs) {
        recovery::begin(ctx, &mut after_outputs_rec);
    }
    env.adapter
        .write_record(cx, task_id, &after_outputs_rec)
        .await?;
    Ok((after_outputs_rec, proceed))
}

async fn finish_automation_result(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
) -> Result<FinishPhaseOutcome, StageError> {
    let ignored = |why: &str| FinishPhaseOutcome {
        status: "ignored".to_owned(),
        outcome: None,
        retriggered: false,
        ignored: Some(why.to_owned()),
        summary: None,
    };
    let Some(found) = automation::latest_result(ctx, env, record).await? else {
        return Ok(ignored("the automation has left no result comment"));
    };
    if ctx.args.run.dry_run {
        return Ok(ignored("dry run: would check the automation's result"));
    }
    let expected = automation::expected_digest(ctx)?;
    let mut agent_result = AgentResult {
        outcome: found.result.document.outcome.clone(),
        summary: found.result.document.summary.clone(),
        writes: Vec::new(),
        cost_usd: None,
        failure_reason: None,
    };
    if let Err(detail) = automation::stale(ctx, &expected, &found) {
        let failed = fact_run::automation::fail_stale(record, &detail, env.now)
            .map_err(|err| StageError::Runtime(err.to_string()))?;
        env.adapter.write_record(cx, task_id, &failed).await?;
        automation::clear_marker(ctx, env).await;
        return finish_limit_stop(ctx, env.adapter, cx, task_id, &failed, &agent_result).await;
    }
    let seen = automation::observed(ctx, env, record, found.comment).await?;
    let excess = automation::excess(ctx, &seen);
    if !excess.is_empty() {
        let paused = fact_run::automation::pause_for_excess(record, &excess, env.now)
            .map_err(|err| StageError::Runtime(err.to_string()))?;
        env.adapter.write_record(cx, task_id, &paused).await?;
        automation::clear_marker(ctx, env).await;
        let reason = paused
            .pause
            .as_ref()
            .map_or_else(String::new, |p| p.reason.clone());
        env.adapter
            .reply(
                cx,
                task_id,
                &format!("Stage `{}` paused: {reason}", ctx.args.id),
            )
            .await?;
        return Ok(FinishPhaseOutcome {
            status: "paused".to_owned(),
            outcome: Some(agent_result.outcome),
            retriggered: false,
            ignored: None,
            summary: Some(reason),
        });
    }
    apply_spend_limit(&mut agent_result, &parse_run_limits(ctx.effective), env.now);
    let (after_outputs_rec, proceed) =
        save_output_intent(ctx, env, cx, task_id, record, &agent_result).await?;
    if !proceed {
        return finish_limit_stop(
            ctx,
            env.adapter,
            cx,
            task_id,
            &after_outputs_rec,
            &agent_result,
        )
        .await;
    }
    let item_meta = fetch_item_meta(env.client, ctx, env.login).await?;
    let after_hooks_rec =
        save_output_receipts(env, cx, task_id, &after_outputs_rec, Vec::new()).await?;
    automation::clear_marker(ctx, env).await;
    finish_after_hooks(
        ctx,
        env,
        cx,
        task_id,
        item_meta,
        &after_hooks_rec,
        &agent_result,
        &[],
    )
    .await
}

async fn finish_agent_result(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
) -> Result<FinishPhaseOutcome, StageError> {
    if !ctx.args.run.dry_run {
        if matches!(record.phase, Some(RunPhase::Outputs | RunPhase::HooksAfter)) {
            return recovery::interrupted(ctx, env, cx, task_id, record).await;
        }
        recovery::check_result(ctx, record)?;
    }
    let root = workspace_root(ctx.found, ctx.global);
    let result_text = fs::read_to_string(root.join(RESULT_PATH)).ok();
    let raw_text = fs::read_to_string(root.join(RAW_RESULT_PATH))
        .ok()
        .or_else(|| result_text.clone());
    let mut agent_result = parse_agent_result(result_text.as_deref());
    apply_spend_limit(&mut agent_result, &parse_run_limits(ctx.effective), env.now);

    let item_meta = fetch_item_meta(env.client, ctx, env.login).await?;
    let (checked_opt, raw_files) = prepare_checked_outputs(
        ctx.agent_shape,
        ctx.item,
        &item_meta.title,
        raw_text.as_deref(),
        &mut agent_result,
    );

    if ctx.args.run.dry_run {
        return Ok(dry_run_finish(
            ctx,
            record,
            agent_result,
            checked_opt.as_ref(),
        ));
    }

    let (after_outputs_rec, proceed) =
        save_output_intent(ctx, env, cx, task_id, record, &agent_result).await?;
    if !proceed {
        return finish_limit_stop(
            ctx,
            env.adapter,
            cx,
            task_id,
            &after_outputs_rec,
            &agent_result,
        )
        .await;
    }

    recovery::current(env, cx, task_id, &after_outputs_rec).await?;
    let applied = match checked_opt {
        Some(checked) => {
            apply_checked_outputs(
                ctx,
                env,
                &item_meta,
                &after_outputs_rec,
                &checked,
                raw_files,
            )
            .await
        }
        None => fact_adapters::outputs::Applied {
            records: Vec::new(),
            failed: 0,
        },
    };
    if applied.failed != 0 {
        return recovery::failed_outputs(
            ctx,
            env,
            cx,
            task_id,
            &after_outputs_rec,
            &agent_result,
            applied.records,
        )
        .await;
    }
    let applied_writes = applied.records;
    let after_hooks_rec =
        save_output_receipts(env, cx, task_id, &after_outputs_rec, applied_writes.clone()).await?;
    finish_after_hooks(
        ctx,
        env,
        cx,
        task_id,
        item_meta,
        &after_hooks_rec,
        &agent_result,
        &applied_writes,
    )
    .await
}

fn prepare_checked_outputs(
    agent_shape: &AgentShape,
    item: u64,
    title: &str,
    raw_text: Option<&str>,
    agent_result: &mut AgentResult,
) -> (Option<fact_run::outputs::Checked>, Vec<OpenPrFiles>) {
    if agent_result.failure_reason.is_some() {
        return (None, Vec::new());
    }
    let Some(text) = raw_text else {
        return (None, Vec::new());
    };
    let doc = match parse_result_doc(text) {
        Ok(doc) => doc,
        Err(err) => {
            "failed".clone_into(&mut agent_result.outcome);
            agent_result.summary = Some(err.to_string());
            agent_result.failure_reason = Some("invalid_output".to_owned());
            return (None, Vec::new());
        }
    };
    let raw_files = serde_json::from_str::<RawOutput>(text)
        .map(|raw| {
            raw.writes
                .into_iter()
                .filter(|w| w.kind == "open-pr")
                .map(|w| OpenPrFiles {
                    branch: w.branch,
                    title: w.title,
                    files: w
                        .files
                        .into_iter()
                        .map(|f| FileChange {
                            path: f.path,
                            text: f.text,
                        })
                        .collect(),
                })
                .collect()
        })
        .unwrap_or_default();
    let item_key = item.to_string();
    let slug = output_slug(title);
    let checked = check_outputs(
        &OutputPolicy::from_agent(agent_shape),
        &doc,
        &OutputItem {
            key: &item_key,
            slug: &slug,
        },
    );
    agent_result.outcome.clone_from(&checked.outcome);
    if checked.summary.is_some() {
        agent_result.summary.clone_from(&checked.summary);
    }
    if let Some(reason) = &checked.failure {
        agent_result.summary = Some(reason.clone());
        agent_result.failure_reason = Some("invalid_output".to_owned());
    }
    (Some(checked), raw_files)
}

async fn finish_limit_stop(
    ctx: &PhaseRunArgs<'_>,
    adapter: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
    agent_result: &AgentResult,
) -> Result<FinishPhaseOutcome, StageError> {
    let reason = record
        .stages
        .get(&ctx.args.id)
        .and_then(|s| s.summary.as_deref())
        .unwrap_or("run stopped on limit");
    adapter
        .reply(
            cx,
            task_id,
            &format!("Stage `{}` stopped: {reason}", ctx.args.id),
        )
        .await?;
    adapter
        .set_stage(
            cx,
            task_id,
            &StageMarker {
                stage: Stage::new(&ctx.args.id),
                status: StageStatus::Failed,
            },
        )
        .await?;
    let md = summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "finish",
        item: ctx.item,
        attempt: record.attempt,
        status: "failed",
        outcome: Some("failed"),
        summary: Some(reason),
        cost_usd: agent_result.cost_usd,
        writes: &[],
        note: None,
    });
    Ok(FinishPhaseOutcome {
        status: "failed".to_owned(),
        outcome: Some("failed".to_owned()),
        retriggered: false,
        ignored: None,
        summary: Some(md),
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "after-hooks receive already fetched item metadata to avoid a duplicate read"
)]
async fn finish_after_hooks(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    item_meta: ItemMeta,
    after_hooks_rec: &TaskRecord,
    agent_result: &AgentResult,
    applied_writes: &[WriteRecord],
) -> Result<FinishPhaseOutcome, StageError> {
    let steps = hooks::parse(ctx.effective, "after");
    let branch = branch_for_task(ctx.item, &item_meta.title, after_hooks_rec);
    let default_branch = item_meta.default_branch.clone();
    let pr_var = fetch_pr_var(env.client, ctx.repo, ctx.item, &branch).await;
    let full_name = format!("{}/{}", ctx.repo.owner(), ctx.repo.name());
    let repo_url = format!("https://github.com/{full_name}");
    let vars = prompt::TemplateVars {
        factory: prompt::FactoryVar {
            name: ctx.shape.name.as_deref().unwrap_or("factory"),
        },
        repo: prompt::RepoVar {
            full_name: &full_name,
            default_branch: &default_branch,
            url: &repo_url,
        },
        item: item_meta.into_var(ctx.item),
        stage: prompt::StageVar {
            id: &ctx.args.id,
            description: &ctx.agent_shape.description,
            intent: &ctx.agent_shape.intent,
            attempt: after_hooks_rec.attempt,
            branch: &branch,
            outcome: Some(&agent_result.outcome),
        },
        handoffs: prompt::handoffs_of(Some(after_hooks_rec)),
        pr: pr_var,
        review: None,
    };
    let workdir = workspace_root(ctx.found, ctx.global);
    let hook_cx = hooks::HookCx {
        client: env.client,
        adapter: env.adapter,
        home: ctx.home,
        code: ctx.repo,
        item: ctx.item,
        item_kind: "issue",
        stage_id: &ctx.args.id,
        workdir: &workdir,
        deps: ctx.deps,
        vars: &vars,
    };
    let mut checkpoint = after_hooks_rec.clone();
    let hook_out = recovery::run_hooks(
        &steps,
        &agent_result.outcome,
        &hook_cx,
        env,
        cx,
        task_id,
        &mut checkpoint,
    )
    .await?;
    checkpoint.finish = None;
    let finished = complete_stage(
        &checkpoint,
        hook_out.passed,
        hook_out.failure_summary.clone(),
        env.config,
        env.now,
    )
    .map_err(|err| StageError::Runtime(err.to_string()))?;

    let mut out = apply_finish_outcome(
        ctx,
        env.client,
        env.adapter,
        cx,
        task_id,
        &finished,
        applied_writes,
    )
    .await?;
    if let Some(reason) = &hook_out.failure_summary {
        let _ = env
            .adapter
            .reply(
                cx,
                task_id,
                &format!(
                    "Stage `{}` failed in `hooks.after`:\n\n{reason}",
                    ctx.args.id
                ),
            )
            .await;
    }
    out.summary = Some(render_finish_summary(
        ctx,
        &finished,
        agent_result.cost_usd,
        applied_writes,
        hook_out.failure_summary.as_deref(),
        &out,
    ));
    Ok(out)
}

async fn apply_finish_outcome(
    ctx: &PhaseRunArgs<'_>,
    client: &GitHubClient,
    adapter: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    finished: &fact_run::stage::FinishOutcome,
    applied_writes: &[WriteRecord],
) -> Result<FinishPhaseOutcome, StageError> {
    adapter.write_record(cx, task_id, &finished.record).await?;
    apply_finish_marker(ctx, client, adapter, cx, task_id, finished).await?;

    let out = FinishPhaseOutcome {
        status: finished.record.status.to_string(),
        outcome: finished.emitted_outcome.clone(),
        retriggered: finished.disposition == FinishDisposition::TriggeredStage,
        ignored: None,
        summary: None,
    };
    let md = render_finish_summary(
        ctx,
        finished,
        finished
            .record
            .stages
            .get(&ctx.args.id)
            .and_then(|s| s.cost_usd),
        applied_writes,
        None,
        &out,
    );
    Ok(FinishPhaseOutcome {
        summary: Some(md),
        ..out
    })
}

async fn apply_finish_marker(
    ctx: &PhaseRunArgs<'_>,
    client: &GitHubClient,
    adapter: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    finished: &fact_run::stage::FinishOutcome,
) -> Result<(), StageError> {
    let stage_summary = finished
        .record
        .stages
        .get(&ctx.args.id)
        .and_then(|s| s.summary.as_deref());
    match finished.disposition {
        FinishDisposition::WaitApprovalAfter => {
            let msg = render_gate_message(
                ctx,
                client,
                &finished.record,
                "after",
                finished.emitted_outcome.as_deref(),
            )
            .await?;
            adapter.reply(cx, task_id, &msg).await?;
            set_stage_status(adapter, cx, task_id, &ctx.args.id, StageStatus::Waiting).await?;
        }
        FinishDisposition::WaitNeedsInfo => {
            let summary =
                stage_summary.unwrap_or("The stage needs more information before continuing.");
            adapter
                .reply(
                    cx,
                    task_id,
                    &format!("Stage `{}` needs information:\n\n{summary}", ctx.args.id),
                )
                .await?;
            set_stage_status(adapter, cx, task_id, &ctx.args.id, StageStatus::Waiting).await?;
        }
        FinishDisposition::TriggeredStage => {
            if let Some(next_stage) = &finished.move_marker_to {
                set_stage_status(adapter, cx, task_id, next_stage, StageStatus::Running).await?;
                if next_stage == &ctx.args.id {
                    let _ = adapter.retrigger(cx, task_id).await;
                }
            }
        }
        FinishDisposition::Done => {
            let summary = stage_summary.unwrap_or("Stage finished.");
            adapter
                .reply(
                    cx,
                    task_id,
                    &format!("Stage `{}` finished: {summary}", ctx.args.id),
                )
                .await?;
            let status = if finished.record.status == Status::Closed {
                StageStatus::Closed
            } else {
                StageStatus::Done
            };
            set_stage_status(adapter, cx, task_id, &finished.record.stage, status).await?;
        }
        FinishDisposition::Failed => {
            set_stage_status(
                adapter,
                cx,
                task_id,
                &finished.record.stage,
                StageStatus::Failed,
            )
            .await?;
        }
    }
    Ok(())
}

async fn set_stage_status(
    adapter: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    stage: &str,
    status: StageStatus,
) -> Result<(), StageError> {
    adapter
        .set_stage(
            cx,
            task_id,
            &StageMarker {
                stage: Stage::new(stage),
                status,
            },
        )
        .await?;
    Ok(())
}

fn render_finish_summary(
    ctx: &PhaseRunArgs<'_>,
    finished: &fact_run::stage::FinishOutcome,
    cost_usd: Option<f64>,
    writes: &[WriteRecord],
    fallback_summary: Option<&str>,
    out: &FinishPhaseOutcome,
) -> String {
    let summary_text = finished
        .record
        .stages
        .get(&ctx.args.id)
        .and_then(|s| s.summary.as_deref())
        .or(fallback_summary);
    summary::render(&summary::SummaryInput {
        factory: ctx.shape.name.as_deref().unwrap_or("factory"),
        stage: &ctx.args.id,
        phase: "finish",
        item: ctx.item,
        attempt: finished.record.attempt,
        status: &out.status,
        outcome: out.outcome.as_deref(),
        summary: summary_text,
        cost_usd,
        writes,
        note: finished
            .move_marker_to
            .as_deref()
            .map(|to| format!("Next stage: `{to}`"))
            .as_deref(),
    })
}

async fn apply_checked_outputs(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    item_meta: &ItemMeta,
    record: &TaskRecord,
    checked: &fact_run::outputs::Checked,
    open_pr_files: Vec<OpenPrFiles>,
) -> fact_adapters::outputs::Applied {
    let branch = branch_for_task(ctx.item, &item_meta.title, record);
    let pr_ref = fetch_pr_var(env.client, ctx.repo, ctx.item, &branch)
        .await
        .map(|pr| PrRef::new(format!("#{}", pr.number)));
    let repo_adapter = StageRepo::new(env.client, ctx.repo.owner(), ctx.repo.name(), open_pr_files);
    let task_id = TaskId::new(ctx.item.to_string());
    let identity = RunCx::factory();
    let landing = Landing {
        project_tool: env.adapter,
        repository: Some(&repo_adapter),
        task: &task_id,
        base: &item_meta.default_branch,
        pull: pr_ref.as_ref(),
        identity: &identity,
        grant: &env.grant,
    };
    apply_outputs_step(&landing, checked).await
}

struct StageRepo<'a> {
    client: &'a GitHubClient,
    owner: &'a str,
    repo: &'a str,
    open_pr_files: std::sync::Mutex<Vec<OpenPrFiles>>,
    capabilities: CapabilitySet,
}

impl<'a> StageRepo<'a> {
    fn new(
        client: &'a GitHubClient,
        owner: &'a str,
        repo: &'a str,
        files: Vec<OpenPrFiles>,
    ) -> Self {
        let caps = Capability::for_kind(ProviderKind::Repository).map(|c| {
            let level = match c {
                Capability::PrOpen | Capability::PrReview => CapabilityLevel::Native,
                _ => CapabilityLevel::Unsupported,
            };
            (c, level)
        });
        Self {
            client,
            owner,
            repo,
            open_pr_files: std::sync::Mutex::new(files),
            capabilities: CapabilitySet::new(ProviderKind::Repository, caps).unwrap_or_else(|_| {
                CapabilitySet::uniform(ProviderKind::Repository, CapabilityLevel::Unsupported)
            }),
        }
    }

    fn take_files(&self, pr: &NewPullRequest) -> Vec<FileChange> {
        let Ok(mut entries) = self.open_pr_files.lock() else {
            return Vec::new();
        };
        let pos = entries
            .iter()
            .position(|entry| {
                let branch_ok = entry
                    .branch
                    .as_deref()
                    .is_none_or(|branch| branch == pr.branch);
                let title_ok = entry
                    .title
                    .as_deref()
                    .is_some_and(|title| title.trim() == pr.title);
                branch_ok && title_ok
            })
            .or_else(|| {
                entries.iter().position(|entry| {
                    entry
                        .branch
                        .as_deref()
                        .is_none_or(|branch| branch == pr.branch)
                })
            });
        pos.map_or_else(Vec::new, |idx| entries.remove(idx).files)
    }

    async fn add_pr_labels(&self, number: u64, labels: &[String]) -> Result<(), ProviderError> {
        if labels.is_empty() {
            return Ok(());
        }
        let payload = json!({ "labels": labels }).to_string();
        self.client
            .request(
                Method::Post,
                &format!("/repos/{}/{}/issues/{number}/labels", self.owner, self.repo),
                Some(payload),
            )
            .await
            .map_err(|err| ProviderError::Failed {
                reason: err.to_string(),
            })?;
        Ok(())
    }
}

impl Provider for StageRepo<'_> {
    fn id(&self) -> &'static str {
        "github-stage-outputs"
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Repository
    }

    fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
}

impl RepositoryProvider for StageRepo<'_> {
    fn create_branch(
        &self,
        _cx: &RunCx,
        _name: &str,
        _from: &str,
    ) -> impl std::future::Future<Output = Result<(), ProviderError>> {
        std::future::ready(Err(ProviderError::Unsupported {
            provider: self.id().to_owned(),
            capability: Capability::BranchCreate,
        }))
    }

    async fn open_pr(&self, _cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError> {
        let files = self.take_files(pr);
        if files.is_empty() {
            let payload = json!({
                "title": pr.title,
                "body": pr.body,
                "head": pr.branch,
                "base": pr.base,
                "draft": pr.draft,
            })
            .to_string();
            let resp = self
                .client
                .request(
                    Method::Post,
                    &format!("/repos/{}/{}/pulls", self.owner, self.repo),
                    Some(payload),
                )
                .await
                .map_err(|err| ProviderError::Failed {
                    reason: err.to_string(),
                })?;
            let Some(number) = serde_json::from_str::<Json>(&resp.body)
                .ok()
                .and_then(|v| v.get("number").and_then(Json::as_u64))
                .filter(|n| *n > 0)
            else {
                return Err(ProviderError::Failed {
                    reason: "GitHub pull request response missing number".to_owned(),
                });
            };
            self.add_pr_labels(number, &pr.labels).await?;
            Ok(PrRef::new(format!("#{number}")))
        } else {
            let opened = pull::open(
                self.client,
                self.owner,
                self.repo,
                &pr.branch,
                &files,
                pull::Proposal {
                    title: &pr.title,
                    body: &pr.body,
                    draft: pr.draft,
                },
            )
            .await
            .map_err(|err| ProviderError::Failed {
                reason: err.to_string(),
            })?;
            self.add_pr_labels(opened.number, &pr.labels).await?;
            Ok(PrRef::new(format!("#{}", opened.number)))
        }
    }

    fn pr(
        &self,
        _cx: &RunCx,
        _pr: &PrRef,
    ) -> impl std::future::Future<Output = Result<PullRequest, ProviderError>> {
        std::future::ready(Err(ProviderError::Unsupported {
            provider: self.id().to_owned(),
            capability: Capability::PrRead,
        }))
    }

    async fn review(&self, _cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError> {
        let number = pr
            .as_str()
            .trim_start_matches('#')
            .parse::<u64>()
            .map_err(|_| ProviderError::NotFound {
                what: format!("pull request `{}`", pr.as_str()),
            })?;
        let event = match review.verdict {
            Verdict::Approve => "APPROVE",
            Verdict::RequestChanges => "REQUEST_CHANGES",
            Verdict::Comment => "COMMENT",
        };
        let payload = json!({ "event": event, "body": review.body }).to_string();
        self.client
            .request(
                Method::Post,
                &format!("/repos/{}/{}/pulls/{number}/reviews", self.owner, self.repo),
                Some(payload),
            )
            .await
            .map_err(|err| ProviderError::Failed {
                reason: err.to_string(),
            })?;
        Ok(())
    }

    fn checks(
        &self,
        _cx: &RunCx,
        _pr: &PrRef,
    ) -> impl std::future::Future<Output = Result<Vec<Check>, ProviderError>> {
        std::future::ready(Err(ProviderError::Unsupported {
            provider: self.id().to_owned(),
            capability: Capability::ChecksRead,
        }))
    }

    fn interpret(&self, _raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        Err(ProviderError::Unsupported {
            provider: self.id().to_owned(),
            capability: Capability::EventsPush,
        })
    }
}

async fn render_gate_message(
    ctx: &PhaseRunArgs<'_>,
    client: &GitHubClient,
    record: &TaskRecord,
    phase_name: &str,
    outcome: Option<&str>,
) -> Result<String, StageError> {
    let template = gate_message_template(ctx.effective, phase_name);
    if let Some(template) = template {
        let item_meta = fetch_item_meta(client, ctx, "").await?;
        let branch = branch_for_task(ctx.item, &item_meta.title, record);
        let default_branch = item_meta.default_branch.clone();
        let vars = prompt::TemplateVars {
            factory: prompt::FactoryVar {
                name: ctx.shape.name.as_deref().unwrap_or("factory"),
            },
            repo: prompt::RepoVar {
                full_name: &format!("{}/{}", ctx.repo.owner(), ctx.repo.name()),
                default_branch: &default_branch,
                url: &format!(
                    "https://github.com/{}/{}",
                    ctx.repo.owner(),
                    ctx.repo.name()
                ),
            },
            item: item_meta.into_var(ctx.item),
            stage: prompt::StageVar {
                id: &ctx.args.id,
                description: &ctx.agent_shape.description,
                intent: &ctx.agent_shape.intent,
                attempt: record.attempt,
                branch: &branch,
                outcome,
            },
            handoffs: prompt::handoffs_of(Some(record)),
            pr: None,
            review: None,
        };
        if let Ok(rendered) = prompt::render(&template, &vars) {
            return Ok(rendered);
        }
    }
    Ok(format!(
        "Stage `{}` is waiting for `{phase_name}` approval. Reply `/fact approve` or `/fact reject`.",
        ctx.args.id
    ))
}

fn gate_message_template(effective: &EffectiveAgent, phase_name: &str) -> Option<String> {
    let gate = effective.get("approval")?;
    let Value::Map(phases) = &gate.value else {
        return None;
    };
    let phase = phases.iter().find(|s| s.key == phase_name)?;
    let Value::Map(fields) = &phase.value else {
        return None;
    };
    fields
        .iter()
        .find(|s| s.key == "message")
        .and_then(|s| match &s.value {
            Value::Plain(Plain::Text(text)) => Some(text.clone()),
            _ => None,
        })
}

fn branch_for_task(item: u64, title: &str, record: &TaskRecord) -> String {
    record
        .stages
        .values()
        .find_map(|s| s.branch.clone())
        .unwrap_or_else(|| format!("fact/{item}-{}", prompt::item_slug(title)))
}

struct ItemMeta {
    title: String,
    url: String,
    author: String,
    body: String,
    comments: Vec<String>,
    default_branch: String,
}

impl ItemMeta {
    fn into_var(self, item: u64) -> prompt::ItemVar {
        prompt::ItemVar {
            key: format!("#{item}"),
            slug: prompt::item_slug(&self.title),
            title: self.title,
            url: self.url,
            author: self.author,
            project_tool: "github-issues".to_owned(),
            body: self.body,
            comments: self.comments,
        }
    }
}

async fn fetch_item_meta(
    client: &GitHubClient,
    ctx: &PhaseRunArgs<'_>,
    factory_login: &str,
) -> Result<ItemMeta, StageError> {
    let repo = ctx.home;
    let item = ctx.item;
    let default_branch = client
        .repository(ctx.repo.owner(), ctx.repo.name())
        .await
        .map_err(|err| {
            StageError::Provider(ProviderError::Failed {
                reason: format!("cannot read the default branch of {}: {err}", ctx.repo),
            })
        })?
        .default_branch;
    let issue: Json = client
        .get_json(&format!(
            "/repos/{}/{}/issues/{item}",
            repo.owner(),
            repo.name()
        ))
        .await
        .unwrap_or(Json::Null);
    let raw_comments: Vec<Json> = client
        .get_json(&format!(
            "/repos/{}/{}/issues/{item}/comments?per_page=100",
            repo.owner(),
            repo.name()
        ))
        .await
        .unwrap_or_default();
    let comments = raw_comments
        .into_iter()
        .filter_map(|comment| {
            let author = comment.pointer("/user/login").and_then(Json::as_str)?;
            if author == factory_login {
                return None;
            }
            let body = comment.get("body").and_then(Json::as_str)?;
            if body.contains("<!-- fact:state") {
                return None;
            }
            Some(format!("{author}: {body}"))
        })
        .collect();
    Ok(ItemMeta {
        title: issue
            .get("title")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned(),
        url: issue.get("html_url").and_then(Json::as_str).map_or_else(
            || {
                format!(
                    "https://github.com/{}/{}/issues/{item}",
                    repo.owner(),
                    repo.name()
                )
            },
            str::to_owned,
        ),
        author: issue
            .pointer("/user/login")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned(),
        body: issue
            .get("body")
            .and_then(Json::as_str)
            .unwrap_or_default()
            .to_owned(),
        comments,
        default_branch,
    })
}

async fn fetch_pr_var(
    client: &GitHubClient,
    repo: &RepoName,
    item: u64,
    branch: &str,
) -> Option<prompt::PrVar> {
    let pulls: Vec<Json> = client
        .get_json(&format!(
            "/repos/{}/{}/pulls?state=open&per_page=100",
            repo.owner(),
            repo.name()
        ))
        .await
        .ok()?;
    let marker = format!("<!-- fact:item {item} -->");
    let found = pulls.into_iter().find(|pr| {
        let head = pr
            .pointer("/head/ref")
            .and_then(Json::as_str)
            .unwrap_or_default();
        let body = pr.get("body").and_then(Json::as_str).unwrap_or_default();
        head == branch || head.starts_with(&format!("fact/{item}-")) || body.contains(&marker)
    })?;
    Some(prompt::PrVar {
        number: found.get("number")?.as_u64()?,
        url: found.get("html_url")?.as_str()?.to_owned(),
        head: found.pointer("/head/ref")?.as_str()?.to_owned(),
        base: found.pointer("/base/ref")?.as_str()?.to_owned(),
    })
}

async fn fetch_review_var(
    client: &GitHubClient,
    repo: &RepoName,
    pr_number: u64,
) -> Option<prompt::ReviewVar> {
    let reviews: Vec<Json> = client
        .get_json(&format!(
            "/repos/{}/{}/pulls/{pr_number}/reviews?per_page=100",
            repo.owner(),
            repo.name()
        ))
        .await
        .ok()?;
    let comments: Vec<String> = reviews
        .into_iter()
        .filter_map(|r| {
            let body = r.get("body").and_then(Json::as_str)?.trim();
            if body.is_empty() {
                None
            } else {
                Some(body.to_owned())
            }
        })
        .collect();
    (!comments.is_empty()).then_some(prompt::ReviewVar { comments })
}

fn parse_run_limits(effective: &EffectiveAgent) -> RunLimits {
    let mut limits = RunLimits::default();
    let Some(setting) = effective.get("limits") else {
        return limits;
    };
    let Value::Map(entries) = &setting.value else {
        return limits;
    };
    for entry in entries {
        match entry.key.as_str() {
            "timeout" => {
                if let Some(text) = setting_text(entry)
                    && text != "none"
                    && let Ok(dur) = parse_duration(&text)
                {
                    limits.timeout = Some(dur);
                }
            }
            "max-turns" => {
                if let Value::Plain(Plain::Number(n)) = &entry.value
                    && let Ok(parsed) = n.parse::<u64>()
                {
                    limits.max_turns = Some(parsed);
                } else if let Some(text) = setting_text(entry)
                    && let Ok(n) = text.parse::<u64>()
                {
                    limits.max_turns = Some(n);
                }
            }
            "budget" => {
                if let Some(text) = setting_text(entry) {
                    limits.budget = parse_usd_amount(&text);
                }
            }
            "cooldown" => {
                if let Some(text) = setting_text(entry)
                    && text != "none"
                    && let Ok(dur) = parse_duration(&text)
                {
                    limits.cooldown = Some(dur);
                }
            }
            _ => {}
        }
    }
    limits
}

fn setting_text(setting: &Setting) -> Option<String> {
    match &setting.value {
        Value::Plain(Plain::Text(text)) => Some(text.clone()),
        _ => None,
    }
}

fn parse_usd_amount(raw: &str) -> Option<Amount> {
    let trimmed = raw.trim().strip_suffix("usd")?;
    let (dollars, cents) = match trimmed.split_once('.') {
        Some((d, c)) => {
            let d = d.parse::<u64>().ok()?;
            let c_num = match c.len() {
                1 => c.parse::<u64>().ok()? * 10,
                2 => c.parse::<u64>().ok()?,
                _ => return None,
            };
            (d, c_num)
        }
        None => (trimmed.parse::<u64>().ok()?, 0),
    };
    Some(Amount::from_cents(
        dollars.saturating_mul(100).saturating_add(cents),
    ))
}

fn write_github_output(deps: &AuthDeps, name: &str, value: &str) {
    let Some(path) = deps.env.var("GITHUB_OUTPUT") else {
        return;
    };
    let Some(entry) = github_output_entry(name, value) else {
        return;
    };
    if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(path) {
        let _ = file.write_all(entry.as_bytes());
    }
}

fn write_step_summary(deps: &AuthDeps, markdown: &str) {
    let Some(path) = deps.env.var("GITHUB_STEP_SUMMARY") else {
        return;
    };
    if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(path) {
        let _ = writeln!(file, "{markdown}");
    }
}

fn write_local_file(path: PathBuf, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

fn report_prepare<O: Write, E: Write>(
    out: &PrepareOutcome,
    stage: &str,
    item: u64,
    json_mode: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if json_mode {
        let doc = StageOutputDoc {
            schema: "fact.run.stage/v1",
            stage,
            phase: "prepare",
            item: Some(item),
            next: Some(out.next.as_str()),
            outcome: None,
            status: Some(out.status.clone()),
            ignored: out.ignored.clone(),
            retriggered: None,
        };
        if let Ok(text) = serde_json::to_string_pretty(&doc) {
            output.result(&text);
        }
        return 0;
    }
    if let Some(why) = &out.ignored {
        output.hint(&format!("  Ignored `{stage}` for #{item}: {why}."));
    } else {
        output.result(&format!(
            "  Prepared `{stage}` for #{item}: next=`{}` ({}).",
            out.next.as_str(),
            out.status
        ));
    }
    0
}

fn report_agent<O: Write, E: Write>(
    out: &AgentPhaseOutcome,
    stage: &str,
    item: u64,
    json_mode: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if json_mode {
        let doc = StageOutputDoc {
            schema: "fact.run.stage/v1",
            stage,
            phase: "agent",
            item: Some(item),
            next: None,
            outcome: None,
            status: Some(out.status.clone()),
            ignored: out.ignored.clone(),
            retriggered: None,
        };
        if let Ok(text) = serde_json::to_string_pretty(&doc) {
            output.result(&text);
        }
        return 0;
    }
    if let Some(why) = &out.ignored {
        output.hint(&format!(
            "  Ignored agent phase `{stage}` for #{item}: {why}."
        ));
    } else {
        output.result(&format!("  Prepared agent inputs for `{stage}` (#{item})."));
    }
    0
}

fn report_finish<O: Write, E: Write>(
    out: &FinishPhaseOutcome,
    stage: &str,
    item: u64,
    json_mode: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if json_mode {
        let doc = StageOutputDoc {
            schema: "fact.run.stage/v1",
            stage,
            phase: "finish",
            item: Some(item),
            next: None,
            outcome: out.outcome.clone(),
            status: Some(out.status.clone()),
            ignored: out.ignored.clone(),
            retriggered: Some(out.retriggered),
        };
        if let Ok(text) = serde_json::to_string_pretty(&doc) {
            output.result(&text);
        }
        return 0;
    }
    if let Some(why) = &out.ignored {
        output.hint(&format!("  Ignored finish `{stage}` for #{item}: {why}."));
    } else {
        output.result(&format!(
            "  Finished `{stage}` for #{item}: status={}{}.",
            out.status,
            out.outcome
                .as_deref()
                .map_or_else(String::new, |o| format!(", outcome={o}"))
        ));
    }
    0
}
