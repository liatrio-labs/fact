//! What the commands that act on tasks share: the issues adapter set up for the factory, who
//! the factory is, and how a decision of [`millwright_run::decide`] reaches the project tool.
//!
//! `mw run signal`, `mw retry`, and `mw cancel` all decide with the same pure function and
//! apply the answer the same way, so a command from a person and a comment from a person mean
//! the same thing.

use std::fs;
use std::io::Write;

use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::{
    Actor, ProjectToolProvider, ProviderError, RunCx, Stage, StageMarker, StageStatus, TaskId,
    TaskRecord,
};
use millwright_config::identity::IdentityKind;
use millwright_config::plan::{AgentShape, FactoryShape, GateShape};
use millwright_diag::{Diagnostic, codes};
use millwright_run::limits::{FactoryLimits, FactoryUsage, Intake, intake};
use millwright_run::{Decision, Gate, Permission, Person, Status, WaitFor};

use crate::auth::AuthDeps;
use crate::cli::GlobalArgs;
use crate::output::Output;
use crate::plan;
use crate::policy::home_repo;
use crate::validate::Discovered;
use crate::workflows::{root_of, within};

pub(crate) const RUNTIME: u8 = 1;
pub(crate) const REMOTE: u8 = 5;
const OFFLINE: u8 = 7;

/// Everything a command that acts on tasks needs to read or change one factory's tasks.
pub(crate) struct Facts<'a> {
    pub(crate) adapter: &'a GitHubIssues,
    pub(crate) found: &'a Discovered,
    pub(crate) client: &'a GitHubClient,
    pub(crate) owner: &'a str,
    pub(crate) name: &'a str,
    pub(crate) directory: String,
    pub(crate) shape: &'a FactoryShape,
    pub(crate) login: &'a str,
    pub(crate) repository: String,
    pub(crate) now: u64,
    pub(crate) dry_run: bool,
}

/// Finds the factory and its repository, signs in, and runs `then` with the tasks of that
/// repository. Prints why and returns the exit code when any of that fails. `what` names the
/// command, for the message that says it cannot run offline.
pub(crate) fn with_tasks<O: Write, E: Write>(
    what: &str,
    global: &GlobalArgs,
    deps: &AuthDeps,
    dry_run: bool,
    output: &mut Output<O, E>,
    then: impl FnOnce(&Facts<'_>, &mut Output<O, E>) -> u8,
) -> u8 {
    if global.offline {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0707,
                format!("`{what}` reads GitHub and cannot run offline"),
            )
            .help("run it without --offline"),
        );
        return OFFLINE;
    }
    plan::with_factory(global, output, |found, _resolved, shape, _graph, output| {
        let Some(repo) = home_repo(&found.dir, global.repo.as_deref()).or_else(|| {
            deps.env
                .var("GITHUB_REPOSITORY")
                .and_then(|name| millwright_config::policy::RepoName::parse(&name))
        }) else {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "cannot tell which repository to use").help(
                    "pass --repo owner/name, or run mw in a checkout that has an `origin` remote",
                ),
            );
            return RUNTIME;
        };
        let client = match plan::client(global, deps) {
            Ok(client) => client,
            Err((diagnostic, exit)) => {
                output.diagnostic(&diagnostic);
                return exit;
            }
        };
        let login = factory_login(shape, deps);
        let adapter =
            GitHubIssues::new(client.client.duplicate(), repo.owner(), repo.name(), &login)
                .with_prefix(&shape.label_prefix)
                .with_intake_label(&shape.intake_label)
                .with_flow(flow(shape));
        let dir = fs::canonicalize(&found.dir).unwrap_or_else(|_| found.dir.clone());
        let adapter = token_mode(adapter, shape, deps);
        let facts = Facts {
            adapter: &adapter,
            found,
            client: &client.client,
            owner: repo.owner(),
            name: repo.name(),
            directory: within(&root_of(&dir), &dir),
            shape,
            login: &login,
            repository: format!("{repo}"),
            now: now(deps),
            dry_run,
        };
        let code = then(&facts, output);
        for line in client.traces() {
            output.hint(&line);
        }
        code
    })
}

/// Runs a future to its end, or says why the async runtime could not start.
pub(crate) fn run_async<T, O: Write, E: Write>(
    future: impl std::future::Future<Output = T>,
    output: &mut Output<O, E>,
) -> Result<T, u8> {
    block_on(future).map_err(|error| {
        output.diagnostic(
            &Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                .note(error.to_string()),
        );
        RUNTIME
    })
}

pub(crate) fn now(deps: &AuthDeps) -> u64 {
    deps.clock
        .now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// In token-only mode the adapter trusts a record only when an `mw-*` run wrote it. Inside a
/// workflow run it also starts stages with `workflow_dispatch` and stamps its records with the
/// run, because a label that the job's own token adds starts nothing.
fn token_mode(adapter: GitHubIssues, shape: &FactoryShape, deps: &AuthDeps) -> GitHubIssues {
    if shape.identity.kind != IdentityKind::ActionsToken {
        return adapter;
    }
    let in_actions = deps.env.var("GITHUB_ACTIONS").as_deref() == Some("true");
    match deps.env.var("GITHUB_RUN_ID").filter(|_| in_actions) {
        Some(run) => adapter.with_actions_run(&run),
        None => adapter.with_token_only(),
    }
}

/// The login the factory's writes carry: `MW_FACTORY_LOGIN`, or the bot of the app by its slug.
pub(crate) fn factory_login(shape: &FactoryShape, deps: &AuthDeps) -> String {
    deps.env
        .var("MW_FACTORY_LOGIN")
        .unwrap_or_else(|| login_of(&shape.identity))
}

pub(crate) fn login_of(identity: &millwright_config::identity::IdentityShape) -> String {
    if identity.kind == IdentityKind::ActionsToken {
        return "github-actions[bot]".to_owned();
    }
    let mut slug = String::new();
    for c in identity.name.to_lowercase().chars() {
        let dash = !c.is_ascii_alphanumeric();
        if dash && (slug.is_empty() || slug.ends_with('-')) {
            continue;
        }
        slug.push(if dash { '-' } else { c });
    }
    format!("{}[bot]", slug.trim_end_matches('-'))
}

/// The stages in flow order with what each does, for the table of the state comment.
fn flow(shape: &FactoryShape) -> Vec<(String, String)> {
    shape
        .agents
        .iter()
        .map(|agent| (agent.id.clone(), agent.description.clone()))
        .collect()
}

/// What an exit code says about a failed adapter call, after printing the reason.
pub(crate) fn failed<O: Write, E: Write>(error: &ProviderError, output: &mut Output<O, E>) -> u8 {
    match error {
        ProviderError::NotFound { what } => {
            output.diagnostic(&Diagnostic::new(
                &codes::MW0706,
                format!("GitHub has no {what}"),
            ));
            REMOTE
        }
        ProviderError::Failed { reason } => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0706, "GitHub refused a request").note(reason.clone()),
            );
            REMOTE
        }
        other => {
            output.diagnostic(&Diagnostic::new(&codes::MW0003, other.to_string()));
            RUNTIME
        }
    }
}

/// The error for a task that has no record from the factory.
pub(crate) fn not_in_factory(item: &str) -> Diagnostic {
    Diagnostic::new(&codes::MW0902, format!("task #{item} is not in the factory"))
        .note("the issue has no task record from the factory")
        .help(
            "check the number; a person with write access starts the factory by adding the intake label",
        )
}

/// What applying a decision did.
#[derive(Debug, Default)]
pub(crate) struct Applied {
    pub(crate) retriggered: bool,
}

/// Writes what `decision` says: the record, the marker, the replies, and the new start of the
/// stage's job.
pub(crate) async fn apply(
    facts: &Facts<'_>,
    id: &TaskId,
    decision: &Decision,
    shown: Option<&TaskRecord>,
) -> Result<Applied, ProviderError> {
    let cx = RunCx::factory();
    let adapter = facts.adapter;
    let mut applied = Applied::default();
    if let Some(record) = &decision.record {
        adapter.write_record(&cx, id, record).await?;
    }
    let moved = if decision.record.is_some() || decision.revert_marker {
        match shown {
            Some(record) => project(adapter, &cx, id, record).await?,
            None => false,
        }
    } else {
        false
    };
    for reply in &decision.replies {
        adapter.reply(&cx, id, reply).await?;
    }
    if decision.retrigger && !moved {
        adapter.retrigger(&cx, id).await?;
    }
    applied.retriggered = decision.retrigger;
    Ok(applied)
}

/// Shows the record's stage and status as labels. True when the stage label is new, which
/// starts the stage's job by itself.
async fn project(
    adapter: &GitHubIssues,
    cx: &RunCx,
    id: &TaskId,
    record: &TaskRecord,
) -> Result<bool, ProviderError> {
    let before = adapter.task(cx, id).await?.stage.map(|marker| marker.stage);
    let marker = marker_of(record);
    adapter.set_stage(cx, id, &marker).await?;
    Ok(marker.status != StageStatus::Closed && before.as_ref() != Some(&marker.stage))
}

pub(crate) fn marker_of(record: &TaskRecord) -> StageMarker {
    let status = match record.status {
        Status::Queued => StageStatus::Queued,
        Status::Running => StageStatus::Running,
        Status::Waiting => StageStatus::Waiting,
        Status::Failed => StageStatus::Failed,
        Status::Paused => StageStatus::Paused,
        Status::Done => StageStatus::Done,
        Status::Closed => StageStatus::Closed,
    };
    StageMarker {
        stage: Stage::new(&record.stage),
        status,
    }
}

/// Whether `max-items-in-flight` is reached by tasks other than `id`.
pub(crate) async fn at_capacity(facts: &Facts<'_>, id: &TaskId) -> Result<bool, ProviderError> {
    let listed = facts.adapter.in_flight(&RunCx::factory()).await?;
    let running = listed
        .iter()
        .filter(|task| task.id != *id && task.stage.status != StageStatus::Queued)
        .count();
    let limits = FactoryLimits {
        max_items_in_flight: facts.shape.max_items_in_flight,
        ..FactoryLimits::default()
    };
    let usage = FactoryUsage {
        items_in_flight: running as u64,
        ..FactoryUsage::default()
    };
    Ok(intake(&limits, &usage) == Intake::Queue)
}

/// The gate the task waits at, with the approvers it names.
pub(crate) fn gate_of(
    shape: &FactoryShape,
    record: Option<&TaskRecord>,
) -> Option<(Gate, Vec<String>)> {
    use millwright_run::phase::Phase;
    let record = record?;
    let agent: &AgentShape = shape.agent(&record.stage)?;
    let gate: &GateShape = match record.phase? {
        Phase::ApprovalBefore => agent.gate_before.as_ref()?,
        Phase::ApprovalAfter => agent.gate_after.as_ref()?,
        _ => return None,
    };
    let wait_for = match gate.wait_for.as_str() {
        "signal" => WaitFor::Signal {
            approve: gate.approve_label.clone(),
            reject: gate.reject_label.clone(),
        },
        "pr-approval" => WaitFor::PrApproval,
        "pr-merged" => WaitFor::PrMerged,
        _ => WaitFor::Command,
    };
    let min_role = Permission::parse(&gate.min_role).unwrap_or(Permission::Write);
    Some((Gate { wait_for, min_role }, gate.approvers.clone()))
}

/// Who `login` is and what they may do on this repository.
pub(crate) async fn person(
    facts: &Facts<'_>,
    login: &str,
    gate: Option<&(Gate, Vec<String>)>,
) -> Result<Person, ProviderError> {
    let cx = RunCx::factory();
    let permission = facts.adapter.permission(&cx, &Actor::new(login)).await?;
    let approver = match gate {
        Some((_, approvers)) => facts.adapter.is_listed(login, approvers).await,
        None => true,
    };
    Ok(Person {
        login: login.to_owned(),
        permission,
        approver,
    })
}
