//! `mw run stage <id>`: executes one job phase (`prepare`, `agent`, `collect`, `finish`) of one
//! stage for one task (`docs/specs/0004-providers.md`, `docs/specs/0005-state-and-reconcile.md`).

mod hooks;
mod prompt;
mod summary;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

use millwright_adapters::app::{
    MintError, MintedToken, StageJob, github_output_entry, mask_lines, mint_installation_token,
    stage_permissions,
};
use millwright_adapters::auth::resolve_github_token;
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::Method;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::pull::{self, FileChange};
use millwright_adapters::secret::{SecretString, scrub_secrets};
use millwright_adapters::{
    CoordinationProvider, ProviderError, RunCx, Stage, StageMarker, StageStatus, TaskId,
};
use millwright_config::grammar::{Amount, parse_duration};
use millwright_config::graph::{Graph, State as EdgeState};
use millwright_config::identity::IdentityKind;
use millwright_config::inherit::{EffectiveAgent, Plain, Setting, Value};
use millwright_config::plan::{AgentShape, FactoryShape, Write as AllowedWrite};
use millwright_config::policy::RepoName;
use millwright_config::{Resolved, frontmatter};
use millwright_diag::{Diagnostic, codes};
use millwright_run::limits::RunLimits;
use millwright_run::record::{TaskRecord, WriteRecord};
use millwright_run::stage::{
    AgentDecision, AgentResult, FinishDecision, FinishDisposition, NextJob, PrepareDecision,
    StageConfig, StageRoute, begin_approval_before, begin_hooks_after, begin_hooks_before,
    begin_outputs, complete_before_hooks, complete_stage, decide_agent, decide_finish,
    decide_prepare,
};
use millwright_run::status::Status;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, Phase, RunStageArgs};
use crate::output::Output;
use crate::plan;
use crate::policy::home_repo;
use crate::task;
use crate::validate::Discovered;

const USAGE: u8 = 2;
const AUTH_ERROR: u8 = 4;
const OFFLINE: u8 = 7;

const INTENT_PATH: &str = ".mw/result/intent.json";
const RESULT_PATH: &str = ".mw/result/result.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IntentFile {
    stage: String,
    item: u64,
    attempt: u32,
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
    body: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    pr: Option<u64>,
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    files: Vec<ProposedFile>,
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
    if matches!(args.phase, Some(Phase::Collect)) {
        return run_collect(args, global, deps, output);
    }
    if global.offline {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0707,
                "`mw run stage` reads GitHub and cannot run offline",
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
                    "pass --repo owner/name, or run mw in a checkout that has an `origin` remote",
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
                repo: &repo,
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
    repo: &'a RepoName,
    item: u64,
}

fn unknown_agent<O: Write, E: Write>(
    id: &str,
    resolved: &Resolved,
    output: &mut Output<O, E>,
) -> u8 {
    let ids: Vec<&str> = resolved.agents.iter().map(|a| a.id.as_str()).collect();
    let help = match millwright_config::keys::closest(id, &ids) {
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
        .var("MW_ITEM")
        .or_else(|| deps.env.var("MW_ITEM_ID"))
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
            let marker = "<!-- mw:item ";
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
    now: u64,
}

fn run_phase_with_factory<O: Write, E: Write>(
    ctx: &PhaseRunArgs<'_>,
    output: &mut Output<O, E>,
) -> u8 {
    let job = match ctx.phase {
        Phase::Agent => StageJob::Agent,
        Phase::Prepare | Phase::Collect => StageJob::Prepare,
        Phase::Finish => StageJob::Finish,
    };
    let (client, minted_token) = match acquire_client(job, ctx, output) {
        Ok(pair) => pair,
        Err((diag, code)) => {
            output.diagnostic(&diag);
            return code;
        }
    };
    if ctx.deps.env.var("GITHUB_ACTIONS").as_deref() == Some("true") || minted_token.is_some() {
        mask_stage_secrets(
            ctx.phase,
            ctx.agent_shape,
            ctx.deps,
            minted_token.as_ref(),
            output,
        );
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
        ctx.repo.owner(),
        ctx.repo.name(),
        &login,
    )
    .with_prefix(&ctx.shape.label_prefix)
    .with_intake_label(&ctx.shape.intake_label)
    .with_flow(flow);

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
    let env = StageEnv {
        client: &client,
        adapter: &adapter,
        login: &login,
        config: &stage_config,
        now,
    };

    match ctx.phase {
        Phase::Prepare => run_prepare_phase(ctx, &env, output),
        Phase::Agent => run_agent_phase(ctx, &env, minted_token.as_ref(), output),
        Phase::Collect => run_collect(ctx.args, ctx.global, ctx.deps, output),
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
    minted: Option<&MintedToken>,
    output: &mut Output<O, E>,
) -> u8 {
    let token_value = minted.map_or_else(
        || resolve_fallback_token(ctx.deps),
        |t| t.token.expose().to_owned(),
    );
    let outcome = match task::run_async(execute_agent(ctx, env, &token_value), output) {
        Ok(Ok(out)) => out,
        Ok(Err(error)) => return fail_stage(&error, output),
        Err(code) => return code,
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

fn acquire_client<O: Write, E: Write>(
    job: StageJob,
    ctx: &PhaseRunArgs<'_>,
    output: &mut Output<O, E>,
) -> Result<(GitHubClient, Option<MintedToken>), (Box<Diagnostic>, u8)> {
    let use_app = ctx.shape.identity.kind == IdentityKind::GithubApp
        && !ctx.args.run.local
        && !ctx.args.run.dry_run
        && ctx.deps.env.var("MW_APP_ID").is_some()
        && ctx.deps.env.var(plan::APP_KEY_ENV).is_some();
    if use_app {
        let raw_id = ctx.deps.env.var("MW_APP_ID").unwrap_or_default();
        let app_id = raw_id.trim().parse::<u64>().map_err(|_| {
            (
                Box::new(Diagnostic::new(
                    &codes::MW0003,
                    format!("invalid `MW_APP_ID` `{raw_id}`"),
                )),
                AUTH_ERROR,
            )
        })?;
        let key_raw = ctx.deps.env.var(plan::APP_KEY_ENV).unwrap_or_default();
        let pem = if key_raw.contains("-----BEGIN") {
            key_raw
        } else {
            fs::read_to_string(key_raw.trim()).map_err(|err| {
                (
                    Box::new(
                        Diagnostic::new(
                            &codes::MW0003,
                            format!("could not read {}", plan::APP_KEY_ENV),
                        )
                        .note(err.to_string()),
                    ),
                    AUTH_ERROR,
                )
            })?
        };
        let transport = ctx.deps.http_transport().map_err(|d| (d, task::RUNTIME))?;
        let base_client =
            GitHubClient::with_transport(SecretString::new(String::new()), transport.clone())
                .with_api_base_url(ctx.deps.api_base_url.clone())
                .with_clock(std::sync::Arc::clone(&ctx.deps.clock))
                .with_sleeper(std::sync::Arc::clone(&ctx.deps.sleeper))
                .with_jitter(std::sync::Arc::clone(&ctx.deps.jitter));

        let scope_set = scopes_for_job(job, ctx.agent_shape, ctx.graph);
        let scope_refs: Vec<&str> = scope_set.iter().map(String::as_str).collect();
        let reads_ci = reads_ci_logs(ctx.effective);
        let permissions = stage_permissions(job, &scope_refs, reads_ci);
        let now = task::now(ctx.deps);
        let minted = task::run_async(
            mint_installation_token(
                &base_client,
                (ctx.repo.owner(), ctx.repo.name()),
                app_id,
                &pem,
                now,
                &permissions,
            ),
            output,
        )
        .map_err(|code| {
            (
                Box::new(Diagnostic::new(
                    &codes::MW0003,
                    "could not run async runtime",
                )),
                code,
            )
        })?
        .map_err(|err| (mint_diagnostic(&err), AUTH_ERROR))?;

        let scoped_client = GitHubClient::with_transport(
            SecretString::new(minted.token.expose().to_owned()),
            transport,
        )
        .with_api_base_url(ctx.deps.api_base_url.clone())
        .with_clock(std::sync::Arc::clone(&ctx.deps.clock))
        .with_sleeper(std::sync::Arc::clone(&ctx.deps.sleeper))
        .with_jitter(std::sync::Arc::clone(&ctx.deps.jitter));
        return Ok((scoped_client, Some(minted)));
    }
    let client = plan::client(ctx.global, ctx.deps)?;
    Ok((client.client, None))
}

fn mint_diagnostic(error: &MintError) -> Box<Diagnostic> {
    Box::new(Diagnostic::new(&codes::MW0706, error.to_string()))
}

fn scopes_for_job(job: StageJob, agent_shape: &AgentShape, graph: &Graph) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    match job {
        StageJob::Prepare => {
            for s in &agent_shape.prepare {
                set.insert((*s).to_owned());
            }
        }
        StageJob::Agent => {}
        StageJob::Finish => {
            for s in &agent_shape.finish {
                set.insert((*s).to_owned());
            }
            let has_self_loop = graph.edges.iter().any(|e| {
                e.state == EdgeState::Valid && e.from == agent_shape.id && e.to == agent_shape.id
            });
            if has_self_loop {
                set.insert("actions:write".to_owned());
            }
        }
    }
    set
}

fn reads_ci_logs(effective: &EffectiveAgent) -> bool {
    let from_context = effective.get("context").is_some_and(|context| {
        matches!(
            &context.value,
            Value::Plain(Plain::List(items))
                if items.iter().any(|item| matches!(item, Plain::Text(s) if s == "ci-logs"))
        )
    });
    let from_hooks = ["before", "after"].into_iter().any(|phase| {
        hooks::parse(effective, phase).iter().any(
            |step| matches!(&step.action, hooks::HookAction::Check(name) if name == "ci-green"),
        )
    });
    from_context || from_hooks
}

fn mask_stage_secrets<O: Write, E: Write>(
    phase: Phase,
    agent_shape: &AgentShape,
    deps: &AuthDeps,
    minted: Option<&MintedToken>,
    output: &mut Output<O, E>,
) {
    if let Some(minted) = minted {
        for line in mask_lines([minted.token.expose()]).lines() {
            output.result(line);
        }
    }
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

fn resolve_fallback_token(deps: &AuthDeps) -> String {
    resolve_github_token(deps.env.as_ref(), deps.store.as_ref(), deps.gh.as_ref())
        .map(|resolved| resolved.token.expose().to_owned())
        .unwrap_or_default()
}

struct PrepareOutcome {
    next: NextJob,
    status: String,
    ignored: Option<String>,
    summary: Option<String>,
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
    match decide_prepare(marker.as_deref(), Some(&record), env.config, env.now) {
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
    }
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
    let item_meta = fetch_item_meta(env.client, ctx.repo, ctx.item, None, env.login).await;
    let branch = branch_for_task(ctx.item, &item_meta.title, &intent);
    let hook_out = run_before_hook_steps(ctx, env, &intent, item_meta, &branch, &steps).await;
    let (after_hooks, next) = complete_before_hooks(
        &intent,
        hook_out.passed,
        hook_out.failure_summary.clone(),
        env.config,
        Some(&branch),
        env.now,
    )
    .map_err(|err| StageError::Runtime(err.to_string()))?;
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
    let project = hooks::project_target(ctx.found);
    let hook_cx = hooks::HookCx {
        client: env.client,
        adapter: env.adapter,
        owner: ctx.repo.owner(),
        repo: ctx.repo.name(),
        item: ctx.item,
        item_kind: "issue",
        stage_id: &ctx.args.id,
        workdir: &workdir,
        deps: ctx.deps,
        project: project.as_ref(),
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
    token: &str,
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

    let body_template = read_prompt_body(ctx)?;
    let item_meta = fetch_item_meta(env.client, ctx.repo, ctx.item, None, env.login).await;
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
    let claude_args = prompt::claude_args(ctx.effective, &env.config.limits);
    write_agent_outputs(
        ctx,
        env.login,
        &record,
        &branch,
        &rendered_prompt,
        token,
        &claude_args,
    );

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
    Ok(AgentPhaseOutcome {
        status: "running".to_owned(),
        ignored: None,
        summary: Some(md),
    })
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

fn write_agent_outputs(
    ctx: &PhaseRunArgs<'_>,
    login: &str,
    record: &TaskRecord,
    branch: &str,
    rendered_prompt: &str,
    token: &str,
    claude_args: &str,
) {
    if ctx.args.run.dry_run {
        return;
    }
    write_github_output(ctx.deps, "prompt", rendered_prompt);
    write_github_output(ctx.deps, "token", token);
    write_github_output(ctx.deps, "allowed_bots", login);
    write_github_output(ctx.deps, "claude_args", claude_args);

    let intent = IntentFile {
        stage: ctx.args.id.clone(),
        item: ctx.item,
        attempt: record.attempt,
        branch: Some(branch.to_owned()),
    };
    if let Ok(json) = serde_json::to_string_pretty(&intent) {
        let root = workspace_root(ctx.found, ctx.global);
        let _ = write_local_file(root.join(INTENT_PATH), &json);
    }
}

fn run_collect<O: Write, E: Write>(
    args: &RunStageArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    let conclusion = deps
        .env
        .var("MW_AGENT_CONCLUSION")
        .unwrap_or_else(|| "success".to_owned());
    let raw_output = deps.env.var("MW_AGENT_OUTPUT").unwrap_or_default();
    let result = normalize_agent_result(&conclusion, &raw_output);
    let root = global
        .directory
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    if !args.run.dry_run
        && let Ok(text) = serde_json::to_string_pretty(&result)
    {
        let _ = write_local_file(root.join(RESULT_PATH), &text);
    }
    let intent_item = fs::read_to_string(root.join(INTENT_PATH))
        .ok()
        .and_then(|s| serde_json::from_str::<IntentFile>(&s).ok())
        .map(|i| i.item);
    let item = args
        .item
        .as_deref()
        .and_then(|s| s.trim().trim_start_matches('#').parse::<u64>().ok())
        .or(intent_item);

    let md = summary::render(&summary::SummaryInput {
        factory: "factory",
        stage: &args.id,
        phase: "collect",
        item: item.unwrap_or(0),
        attempt: 1,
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
            schema: "mw.run.stage/v1",
            stage: &args.id,
            phase: "collect",
            item,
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
                    outcome: "done".to_owned(),
                    summary: None,
                    writes: Vec::new(),
                    cost_usd: None,
                    failure_reason: None,
                };
            }
            match serde_json::from_str::<RawOutput>(raw_output) {
                Ok(parsed) => {
                    let outcome = parsed.outcome.unwrap_or_else(|| "done".to_owned());
                    let writes = parsed
                        .writes
                        .into_iter()
                        .map(|w| WriteRecord {
                            kind: w.kind,
                            id: w.pr.map(|n| format!("#{n}")),
                            applied: false,
                            staged: false,
                            rejected: None,
                        })
                        .collect();
                    AgentResult {
                        outcome,
                        summary: parsed.summary,
                        writes,
                        cost_usd: parsed.cost_usd,
                        failure_reason: None,
                    }
                }
                Err(_) => AgentResult {
                    outcome: "failed".to_owned(),
                    summary: Some("agent output was not valid JSON".to_owned()),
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
        FinishDecision::ApplyAgentResult => {
            finish_agent_result(ctx, env, &cx, &task_id, &record).await
        }
    }
}

async fn finish_agent_result(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
) -> Result<FinishPhaseOutcome, StageError> {
    let root = workspace_root(ctx.found, ctx.global);
    let result_text = fs::read_to_string(root.join(RESULT_PATH)).ok();
    let raw_output: Option<RawOutput> = result_text
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let agent_result: AgentResult = result_text
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| AgentResult {
            outcome: "failed".to_owned(),
            summary: Some("agent job produced no result".to_owned()),
            writes: Vec::new(),
            cost_usd: None,
            failure_reason: Some("interrupted".to_owned()),
        });

    if ctx.args.run.dry_run {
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
            writes: &agent_result.writes,
            note: None,
        });
        return Ok(FinishPhaseOutcome {
            status: record.status.to_string(),
            outcome: Some(agent_result.outcome),
            retriggered: false,
            ignored: None,
            summary: Some(md),
        });
    }

    let (after_outputs_rec, proceed) = begin_outputs(record, &agent_result, env.now)
        .map_err(|err| StageError::Runtime(err.to_string()))?;
    env.adapter
        .write_record(cx, task_id, &after_outputs_rec)
        .await?;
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

    let proposed = raw_output.map(|r| r.writes).unwrap_or_default();
    let applied_writes = apply_outputs(
        ctx,
        env.client,
        env.adapter,
        cx,
        task_id,
        &after_outputs_rec,
        &proposed,
    )
    .await;
    let after_hooks_rec = begin_hooks_after(&after_outputs_rec, applied_writes.clone(), env.now)
        .map_err(|err| StageError::Runtime(err.to_string()))?;
    env.adapter
        .write_record(cx, task_id, &after_hooks_rec)
        .await?;
    finish_after_hooks(
        ctx,
        env,
        cx,
        task_id,
        &after_hooks_rec,
        &agent_result,
        &applied_writes,
    )
    .await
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

async fn finish_after_hooks(
    ctx: &PhaseRunArgs<'_>,
    env: &StageEnv<'_>,
    cx: &RunCx,
    task_id: &TaskId,
    after_hooks_rec: &TaskRecord,
    agent_result: &AgentResult,
    applied_writes: &[WriteRecord],
) -> Result<FinishPhaseOutcome, StageError> {
    let steps = hooks::parse(ctx.effective, "after");
    let item_meta = fetch_item_meta(env.client, ctx.repo, ctx.item, None, env.login).await;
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
    let project = hooks::project_target(ctx.found);
    let hook_cx = hooks::HookCx {
        client: env.client,
        adapter: env.adapter,
        owner: ctx.repo.owner(),
        repo: ctx.repo.name(),
        item: ctx.item,
        item_kind: "issue",
        stage_id: &ctx.args.id,
        workdir: &workdir,
        deps: ctx.deps,
        project: project.as_ref(),
        vars: &vars,
    };
    let hook_out = hooks::execute(&steps, Some(&agent_result.outcome), &hook_cx).await;
    let finished = complete_stage(
        after_hooks_rec,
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
    finished: &millwright_run::stage::FinishOutcome,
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
    finished: &millwright_run::stage::FinishOutcome,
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
    finished: &millwright_run::stage::FinishOutcome,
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

async fn apply_outputs(
    ctx: &PhaseRunArgs<'_>,
    client: &GitHubClient,
    adapter: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
    proposed: &[ProposedWrite],
) -> Vec<WriteRecord> {
    if ctx.agent_shape.writes.is_empty() {
        return proposed
            .iter()
            .map(|w| WriteRecord {
                kind: w.kind.clone(),
                id: None,
                applied: false,
                staged: false,
                rejected: Some(
                    "outputs is not configured (missing outputs means no writes)".to_owned(),
                ),
            })
            .collect();
    }

    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut records = Vec::with_capacity(proposed.len());
    for write in proposed {
        if write.kind == "merge" {
            records.push(WriteRecord {
                kind: write.kind.clone(),
                id: None,
                applied: false,
                staged: false,
                rejected: Some("agents cannot merge pull requests; a human merges".to_owned()),
            });
            continue;
        }
        let Some(rule) = ctx.agent_shape.writes.iter().find(|r| r.kind == write.kind) else {
            records.push(WriteRecord {
                kind: write.kind.clone(),
                id: None,
                applied: false,
                staged: false,
                rejected: Some(format!("`outputs` does not allow `{}`", write.kind)),
            });
            continue;
        };
        let used = counts.entry(write.kind.clone()).or_insert(0);
        *used += 1;
        if let Ok(limit) = rule.max.parse::<usize>()
            && *used > limit
        {
            records.push(WriteRecord {
                kind: write.kind.clone(),
                id: None,
                applied: false,
                staged: false,
                rejected: Some(format!("exceeds `outputs.{}.max` ({limit})", write.kind)),
            });
            continue;
        }
        if rule.staged {
            records.push(WriteRecord {
                kind: write.kind.clone(),
                id: None,
                applied: false,
                staged: true,
                rejected: None,
            });
            continue;
        }
        records
            .push(execute_one_write(ctx, client, adapter, cx, task_id, record, write, rule).await);
    }
    records
}

#[allow(
    clippy::too_many_arguments,
    reason = "write execution needs tracker context, record, proposal, and allowlist rule"
)]
async fn execute_one_write(
    ctx: &PhaseRunArgs<'_>,
    client: &GitHubClient,
    adapter: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    record: &TaskRecord,
    write: &ProposedWrite,
    rule: &AllowedWrite,
) -> WriteRecord {
    match write.kind.as_str() {
        "comment" => {
            let body = write.body.as_deref().unwrap_or_default();
            if body.trim().is_empty() {
                return WriteRecord {
                    kind: "comment".to_owned(),
                    id: None,
                    applied: false,
                    staged: false,
                    rejected: Some("empty comment body".to_owned()),
                };
            }
            let safe = scrub_secrets(body);
            match adapter.reply(cx, task_id, &safe).await {
                Ok(()) => WriteRecord {
                    kind: "comment".to_owned(),
                    id: None,
                    applied: true,
                    staged: false,
                    rejected: None,
                },
                Err(err) => WriteRecord {
                    kind: "comment".to_owned(),
                    id: None,
                    applied: false,
                    staged: false,
                    rejected: Some(err.to_string()),
                },
            }
        }
        "add-labels" => {
            let disallowed: Vec<&str> = write
                .labels
                .iter()
                .filter(|label| !rule.labels.is_empty() && !rule.labels.contains(label))
                .map(String::as_str)
                .collect();
            if !disallowed.is_empty() {
                return WriteRecord {
                    kind: "add-labels".to_owned(),
                    id: None,
                    applied: false,
                    staged: false,
                    rejected: Some(format!(
                        "label(s) not in allowlist: {}",
                        disallowed.join(", ")
                    )),
                };
            }
            let payload = json!({ "labels": write.labels }).to_string();
            match client
                .request(
                    Method::Post,
                    &format!(
                        "/repos/{}/{}/issues/{}/labels",
                        ctx.repo.owner(),
                        ctx.repo.name(),
                        ctx.item
                    ),
                    Some(payload),
                )
                .await
            {
                Ok(_) => WriteRecord {
                    kind: "add-labels".to_owned(),
                    id: Some(write.labels.join(",")),
                    applied: true,
                    staged: false,
                    rejected: None,
                },
                Err(err) => WriteRecord {
                    kind: "add-labels".to_owned(),
                    id: None,
                    applied: false,
                    staged: false,
                    rejected: Some(err.to_string()),
                },
            }
        }
        "open-pr" => apply_open_pr(ctx, client, record, write, rule).await,
        "review" => apply_review(ctx, client, write).await,
        other => WriteRecord {
            kind: other.to_owned(),
            id: None,
            applied: false,
            staged: false,
            rejected: Some(format!("unsupported write kind `{other}`")),
        },
    }
}

async fn apply_open_pr(
    ctx: &PhaseRunArgs<'_>,
    client: &GitHubClient,
    record: &TaskRecord,
    write: &ProposedWrite,
    rule: &AllowedWrite,
) -> WriteRecord {
    let title = write
        .title
        .clone()
        .unwrap_or_else(|| format!("mw: {} (#{})", ctx.args.id, ctx.item));
    let mut body = write.body.clone().unwrap_or_default();
    let marker = format!("<!-- mw:item {} -->", ctx.item);
    if !body.contains(&marker) {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&marker);
    }
    let branch = write
        .branch
        .clone()
        .unwrap_or_else(|| branch_for_task(ctx.item, &title, record));
    if write.files.is_empty() {
        let base = match &write.base {
            Some(base) => base.clone(),
            None => client
                .repository(ctx.repo.owner(), ctx.repo.name())
                .await
                .map_or_else(|_| "main".to_owned(), |r| r.default_branch),
        };
        let payload = json!({
            "title": title,
            "body": body,
            "head": branch,
            "base": base,
            "draft": rule.draft,
        })
        .to_string();
        match client
            .request(
                Method::Post,
                &format!("/repos/{}/{}/pulls", ctx.repo.owner(), ctx.repo.name()),
                Some(payload),
            )
            .await
        {
            Ok(resp) => {
                let pr_num = serde_json::from_str::<Json>(&resp.body)
                    .ok()
                    .and_then(|v| v.get("number").and_then(Json::as_u64));
                WriteRecord {
                    kind: "open-pr".to_owned(),
                    id: pr_num.map(|n| format!("#{n}")),
                    applied: true,
                    staged: false,
                    rejected: None,
                }
            }
            Err(err) => WriteRecord {
                kind: "open-pr".to_owned(),
                id: None,
                applied: false,
                staged: false,
                rejected: Some(err.to_string()),
            },
        }
    } else {
        let files: Vec<FileChange> = write
            .files
            .iter()
            .map(|f| FileChange {
                path: f.path.clone(),
                text: f.text.clone(),
            })
            .collect();
        match pull::open(
            client,
            ctx.repo.owner(),
            ctx.repo.name(),
            &branch,
            &files,
            &title,
            &body,
        )
        .await
        {
            Ok(opened) => WriteRecord {
                kind: "open-pr".to_owned(),
                id: Some(format!("#{}", opened.number)),
                applied: true,
                staged: false,
                rejected: None,
            },
            Err(err) => WriteRecord {
                kind: "open-pr".to_owned(),
                id: None,
                applied: false,
                staged: false,
                rejected: Some(err.to_string()),
            },
        }
    }
}

async fn apply_review(
    ctx: &PhaseRunArgs<'_>,
    client: &GitHubClient,
    write: &ProposedWrite,
) -> WriteRecord {
    let Some(pr_num) = write.pr else {
        return WriteRecord {
            kind: "review".to_owned(),
            id: None,
            applied: false,
            staged: false,
            rejected: Some("review write missing `pr` number".to_owned()),
        };
    };
    let event = write.event.as_deref().unwrap_or("COMMENT");
    let body = scrub_secrets(write.body.as_deref().unwrap_or_default());
    let payload = json!({ "event": event, "body": body }).to_string();
    match client
        .request(
            Method::Post,
            &format!(
                "/repos/{}/{}/pulls/{pr_num}/reviews",
                ctx.repo.owner(),
                ctx.repo.name()
            ),
            Some(payload),
        )
        .await
    {
        Ok(_) => WriteRecord {
            kind: "review".to_owned(),
            id: Some(format!("#{pr_num}")),
            applied: true,
            staged: false,
            rejected: None,
        },
        Err(err) => WriteRecord {
            kind: "review".to_owned(),
            id: None,
            applied: false,
            staged: false,
            rejected: Some(err.to_string()),
        },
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
        let item_meta = fetch_item_meta(client, ctx.repo, ctx.item, None, "").await;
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
        "Stage `{}` is waiting for `{phase_name}` approval. Reply `/mw approve` or `/mw reject`.",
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
        .unwrap_or_else(|| format!("mw/{item}-{}", prompt::item_slug(title)))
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
            tracker: "github-issues".to_owned(),
            body: self.body,
            comments: self.comments,
        }
    }
}

async fn fetch_item_meta(
    client: &GitHubClient,
    repo: &RepoName,
    item: u64,
    default_branch_hint: Option<&str>,
    factory_login: &str,
) -> ItemMeta {
    let default_branch = match default_branch_hint {
        Some(b) => b.to_owned(),
        None => client
            .repository(repo.owner(), repo.name())
            .await
            .map_or_else(|_| "main".to_owned(), |info| info.default_branch),
    };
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
            if body.contains("<!-- mw:state") {
                return None;
            }
            Some(format!("{author}: {body}"))
        })
        .collect();
    ItemMeta {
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
    }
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
    let marker = format!("<!-- mw:item {item} -->");
    let found = pulls.into_iter().find(|pr| {
        let head = pr
            .pointer("/head/ref")
            .and_then(Json::as_str)
            .unwrap_or_default();
        let body = pr.get("body").and_then(Json::as_str).unwrap_or_default();
        head == branch || head.starts_with(&format!("mw/{item}-")) || body.contains(&marker)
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
    if let Ok(mut file) = fs::OpenOptions::new().append(true).create(true).open(path) {
        let entry = github_output_entry(name, value);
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
            schema: "mw.run.stage/v1",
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
            schema: "mw.run.stage/v1",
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
            schema: "mw.run.stage/v1",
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
