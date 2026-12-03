//! `mw run signal`: the job that routes one event on one task
//! (`docs/specs/0004-providers.md`, "GitHub Actions event adapter").
//!
//! `--resolve` finds the task an event is about and prints its number. Without it, the job reads
//! the task record, asks GitHub who acted and what they may do, lets [`millwright_run::decide`]
//! say what follows, and applies that: the record, the marker, the replies, and the new start of
//! the stage's job. It never runs a stage's phases, because it holds none of the stage's secrets.

mod event;

use std::io::Write;
use std::path::Path;

use millwright_adapters::diff;
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::{
    Actor, Comment, CoordinationProvider, ProviderError, RunCx, Stage, StageMarker, StageStatus,
    TaskId, TaskRecord, Trust,
};
use millwright_config::SourceFile;
use millwright_config::plan::{AgentShape, FactoryShape, GateShape, authority_changes};
use millwright_diag::{Diagnostic, codes};
use millwright_run::guard::{Touch, factory_paths};
use millwright_run::limits::{FactoryLimits, FactoryUsage, Intake, intake};
use millwright_run::{
    Context, Gate, Incoming, Permission, Person, Review, Status, WaitFor, decide,
};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, RunSignalArgs};
use crate::output::Output;
use crate::plan;
use crate::policy::home_repo;
use crate::workflows::{root_of, within};
use event::{Kind, Seen};

const USAGE: u8 = 2;
const RUNTIME: u8 = 1;
const REMOTE: u8 = 5;

pub(crate) fn run<O: Write, E: Write>(
    args: &RunSignalArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(args, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &RunSignalArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    let seen = match read_event(deps) {
        Ok(seen) => seen,
        Err(diagnostic) => {
            output.diagnostic(&diagnostic);
            return USAGE;
        }
    };
    let item = args.item.or_else(|| seen.item());
    if args.resolve {
        return resolve(item, deps, output);
    }
    let Some(item) = item else {
        output.hint("  This event is not about a task, so there is nothing to do.");
        return 0;
    };
    if global.offline {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0707,
                "`mw run signal` reads GitHub and cannot run offline",
            )
            .help("run it without --offline"),
        );
        return 7;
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
        let dir = std::fs::canonicalize(&found.dir).unwrap_or_else(|_| found.dir.clone());
        let facts = Facts {
            adapter: &adapter,
            client: &client.client,
            owner: repo.owner(),
            name: repo.name(),
            directory: within(&root_of(&dir), &dir),
            shape,
            login: &login,
            repository: format!("{repo}"),
            now: now(deps),
            dry_run: args.run.dry_run,
        };
        let id = TaskId::new(item.to_string());
        let code = match block_on(handle(&facts, &id, &seen)) {
            Ok(Ok(outcome)) => report(&outcome, item, global.json, output),
            Ok(Err(error)) => failed(&error, output),
            Err(error) => {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                        .note(error.to_string()),
                );
                RUNTIME
            }
        };
        for line in client.traces() {
            output.hint(&line);
        }
        code
    })
}

fn read_event(deps: &AuthDeps) -> Result<Seen, Box<Diagnostic>> {
    let unreadable = |why: String| {
        Box::new(
            Diagnostic::new(
                &codes::MW0901,
                "the event that started this job cannot be read",
            )
            .note(why)
            .help("run `mw run signal` in a job that GitHub Actions started"),
        )
    };
    let name = deps
        .env
        .var("GITHUB_EVENT_NAME")
        .ok_or_else(|| unreadable("GITHUB_EVENT_NAME is not set".to_owned()))?;
    let path = deps
        .env
        .var("GITHUB_EVENT_PATH")
        .ok_or_else(|| unreadable("GITHUB_EVENT_PATH is not set".to_owned()))?;
    let text =
        std::fs::read_to_string(&path).map_err(|error| unreadable(format!("{path}: {error}")))?;
    let payload =
        serde_json::from_str(&text).map_err(|error| unreadable(format!("{path}: {error}")))?;
    Ok(event::read(&name, &payload))
}

fn resolve<O: Write, E: Write>(
    item: Option<u64>,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    let Some(item) = item else {
        return 0;
    };
    if let Some(file) = deps.env.var("GITHUB_OUTPUT")
        && let Ok(mut out) = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(Path::new(&file))
    {
        let _ = writeln!(out, "item={item}");
    }
    output.result(&item.to_string());
    0
}

fn now(deps: &AuthDeps) -> u64 {
    deps.clock
        .now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The login the factory's writes carry: `MW_FACTORY_LOGIN`, or the bot of the app by its slug.
fn factory_login(shape: &FactoryShape, deps: &AuthDeps) -> String {
    deps.env
        .var("MW_FACTORY_LOGIN")
        .unwrap_or_else(|| login_of(&shape.identity))
}

fn login_of(identity: &millwright_config::identity::IdentityShape) -> String {
    if identity.kind == millwright_config::identity::IdentityKind::ActionsToken {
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

fn flow(shape: &FactoryShape) -> Vec<(String, String)> {
    shape
        .agents
        .iter()
        .map(|agent| (agent.id.clone(), String::new()))
        .collect()
}

struct Facts<'a> {
    adapter: &'a GitHubIssues,
    client: &'a GitHubClient,
    owner: &'a str,
    name: &'a str,
    directory: String,
    shape: &'a FactoryShape,
    login: &'a str,
    repository: String,
    now: u64,
    dry_run: bool,
}

#[derive(Debug, Default, Serialize)]
struct Outcome {
    changed: bool,
    retriggered: bool,
    replies: usize,
    status: Option<String>,
    stage: Option<String>,
    ignored: Option<String>,
    command: Option<String>,
}

async fn handle(facts: &Facts<'_>, id: &TaskId, seen: &Seen) -> Result<Outcome, ProviderError> {
    let cx = RunCx::factory();
    let own_change = seen.sender == facts.login && !matches!(seen.kind, Kind::PullChanged { .. });
    if own_change {
        return Ok(Outcome {
            ignored: Some("the factory's own change".to_owned()),
            ..Outcome::default()
        });
    }
    let record = facts.adapter.record(&cx, id).await?;
    let gate = gate_of(facts.shape, record.as_ref());
    let Some(incoming) = incoming(facts, id, seen, gate.as_ref()).await? else {
        return Ok(Outcome {
            ignored: Some("this event is not a signal".to_owned()),
            ..Outcome::default()
        });
    };
    let stages: Vec<&str> = facts
        .shape
        .agents
        .iter()
        .map(|agent| agent.id.as_str())
        .collect();
    let item = format!("{}#{}", facts.repository, id.as_str());
    let agent = record.as_ref().and_then(|r| facts.shape.agent(&r.stage));
    let context = Context {
        factory: facts.shape.name.as_deref().unwrap_or("factory"),
        item: &item,
        intake_stage: stages.first().copied().unwrap_or_default(),
        stages: &stages,
        queue_intake: matches!(incoming, Incoming::Intake { .. }) && at_capacity(facts, id).await?,
        gate: gate.as_ref().map(|(gate, _)| gate),
        rejected_routes: agent.is_some_and(|a| a.on_rejected),
        changes_routes: agent.is_some_and(|a| a.on_changes_requested),
        now: facts.now,
    };
    let decision = decide(record.as_ref(), &incoming, &context);
    let mut outcome = Outcome {
        changed: decision.record.is_some(),
        replies: decision.replies.len(),
        ignored: decision.ignored.clone(),
        command: decision.command.clone(),
        ..Outcome::default()
    };
    let shown = decision.record.as_ref().or(record.as_ref());
    outcome.status = shown.map(|r| r.status.to_string());
    outcome.stage = shown.map(|r| r.stage.clone());
    if facts.dry_run {
        return Ok(outcome);
    }
    apply(facts, id, seen, &decision, shown, &mut outcome).await?;
    Ok(outcome)
}

async fn apply(
    facts: &Facts<'_>,
    id: &TaskId,
    seen: &Seen,
    decision: &millwright_run::Decision,
    shown: Option<&TaskRecord>,
    outcome: &mut Outcome,
) -> Result<(), ProviderError> {
    let cx = RunCx::factory();
    let adapter = facts.adapter;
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
    if let (Some(text), Some(number)) = (&decision.pull_reply, seen.pull_number) {
        adapter
            .reply(&cx, &TaskId::new(number.to_string()), text)
            .await?;
    }
    if decision.retrigger && !moved {
        adapter.retrigger(&cx, id).await?;
        outcome.retriggered = true;
    }
    outcome.retriggered |= decision.retrigger && moved;
    Ok(())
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

fn marker_of(record: &TaskRecord) -> StageMarker {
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

async fn at_capacity(facts: &Facts<'_>, id: &TaskId) -> Result<bool, ProviderError> {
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
fn gate_of(shape: &FactoryShape, record: Option<&TaskRecord>) -> Option<(Gate, Vec<String>)> {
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

async fn person(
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

async fn incoming(
    facts: &Facts<'_>,
    id: &TaskId,
    seen: &Seen,
    gate: Option<&(Gate, Vec<String>)>,
) -> Result<Option<Incoming>, ProviderError> {
    let cx = RunCx::factory();
    let by = || person(facts, &seen.sender, gate);
    Ok(match &seen.kind {
        Kind::Labeled(label) if *label == facts.shape.intake_label => {
            Some(Incoming::Intake { by: by().await? })
        }
        Kind::Labeled(label) if matches!(gate, Some((Gate { wait_for: WaitFor::Signal { approve, reject }, .. }, _)) if label == approve || label == reject) => {
            Some(Incoming::Label {
                by: by().await?,
                label: label.clone(),
            })
        }
        Kind::Labeled(label) | Kind::Unlabeled(label) if facts.adapter.owns_label(label) => {
            let added = matches!(seen.kind, Kind::Labeled(_));
            let shown = match facts.adapter.stage_of_label(label) {
                Some(stage) if added => Some(stage),
                _ => facts
                    .adapter
                    .task(&cx, id)
                    .await?
                    .stage
                    .map(|marker| marker.stage.as_str().to_owned()),
            };
            Some(Incoming::Marker {
                by: by().await?,
                factory: false,
                stage: shown,
            })
        }
        Kind::Comment { author, body } => {
            let trust = facts
                .adapter
                .comment_trust(
                    &cx,
                    &Comment {
                        author: Actor::new(author),
                        body: body.clone(),
                    },
                )
                .await?;
            Some(Incoming::Comment {
                by: person(facts, author, gate).await?,
                trusted: trust == Trust::Trusted,
                body: body.clone(),
            })
        }
        Kind::PullChanged { number, base, head } => Some(Incoming::Guard {
            touch: pull_touch(facts, *number, base, head).await?,
        }),
        Kind::PullClosed { merged: true } => Some(Incoming::PrMerged),
        Kind::PullClosed { merged: false } => Some(Incoming::PrClosed),
        Kind::Review { reviewer, state } => {
            let review = match state.as_str() {
                "approved" => Review::Approved,
                "changes_requested" => Review::ChangesRequested,
                _ => Review::Other,
            };
            Some(Incoming::PrReview {
                by: person(facts, reviewer, gate).await?,
                review,
            })
        }
        _ => None,
    })
}

/// What a pull request changes in the factory: the paths it touches below the workflows and the
/// factory directory, and the authority keys of the agent files it changes. A list GitHub cut
/// short, or files that do not read as a factory, leave the keys unnamed but still stop the task,
/// because the paths alone are enough to pause.
async fn pull_touch(
    facts: &Facts<'_>,
    number: u64,
    base: &str,
    head: &str,
) -> Result<Touch, ProviderError> {
    let failed = |error: millwright_adapters::github::GitHubError| ProviderError::Failed {
        reason: error.to_string(),
    };
    let Some(changed) = diff::changed_paths(facts.client, facts.owner, facts.name, number)
        .await
        .map_err(failed)?
    else {
        return Ok(Touch {
            paths: vec!["more files than GitHub lists for a pull request".to_owned()],
            keys: Vec::new(),
        });
    };
    let paths = factory_paths(changed.iter().map(String::as_str), &facts.directory);
    if paths.is_empty() {
        return Ok(Touch::default());
    }
    let in_factory_directory = paths.iter().any(|path| {
        !path
            .trim_start_matches("./")
            .to_ascii_lowercase()
            .starts_with(".github/workflows/")
    });
    if !in_factory_directory {
        return Ok(Touch {
            paths,
            keys: Vec::new(),
        });
    }
    let shape_at = |reference: &str| {
        let reference = reference.to_owned();
        async move {
            let files = diff::factory_files(
                facts.client,
                facts.owner,
                facts.name,
                &reference,
                &facts.directory,
            )
            .await
            .map_err(failed)?;
            Ok::<_, ProviderError>(files.and_then(|files| {
                let sources: Vec<SourceFile> = files
                    .into_iter()
                    .map(|(path, text)| SourceFile { path, text })
                    .collect();
                millwright_config::resolve(&sources).shape
            }))
        }
    };
    let keys = match (shape_at(base).await?, shape_at(head).await?) {
        (Some(before), Some(after)) => authority_changes(&before, &after)
            .iter()
            .map(Into::into)
            .collect(),
        _ => Vec::new(),
    };
    Ok(Touch { paths, keys })
}

fn report<O: Write, E: Write>(
    outcome: &Outcome,
    item: u64,
    json: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if json {
        #[derive(Serialize)]
        struct Document<'a> {
            schema: &'static str,
            item: u64,
            #[serde(flatten)]
            outcome: &'a Outcome,
        }
        let document = Document {
            schema: "mw.run.signal/v1",
            item,
            outcome,
        };
        output.result(&serde_json::to_string(&document).unwrap_or_default());
        return 0;
    }
    let line = match (&outcome.ignored, outcome.changed) {
        (Some(why), false) => format!("  #{item}: nothing to do ({why})"),
        (_, true) => format!(
            "  #{item}: now {} at {}{}",
            outcome.status.as_deref().unwrap_or("?"),
            outcome.stage.as_deref().unwrap_or("?"),
            if outcome.retriggered {
                ", stage job started again"
            } else {
                ""
            }
        ),
        (None, false) => format!("  #{item}: nothing to do"),
    };
    output.result(&line);
    0
}

fn failed<O: Write, E: Write>(error: &ProviderError, output: &mut Output<O, E>) -> u8 {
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

#[cfg(test)]
mod tests;
