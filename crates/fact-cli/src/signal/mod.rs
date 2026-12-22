//! `fact run signal`: the job that routes one event on one task
//! (`docs/specs/0004-providers.md`, "GitHub Actions event adapter").
//!
//! `--resolve` finds the task an event is about and prints its number. Without it, the job reads
//! the task record, asks GitHub who acted and what they may do, lets [`fact_run::decide`]
//! say what follows, and applies that: the record, the marker, the replies, and the new start of
//! the stage's job. It never runs a stage's phases, because it holds none of the stage's secrets.

mod event;

use std::io::Write;
use std::path::Path;

use fact_adapters::cursor::automation;
use fact_adapters::diff;
use fact_adapters::{Actor, Comment, ProjectToolProvider, ProviderError, RunCx, TaskId, Trust};
use fact_config::SourceFile;
use fact_config::plan::{authority_changes, repo_name};
use fact_config::policy::RepoName;
use fact_diag::Diagnostic;
use fact_run::guard::{Touch, factory_paths};
use fact_run::{Context, Gate, Incoming, Review, Target, WaitFor, decide};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, RunSignalArgs};
use crate::output::Output;
use crate::task::{self, Facts, at_capacity, gate_of, person};
use crate::workflow;
use event::Forwarded;
pub(crate) use event::{Kind, Seen};

const USAGE: u8 = 2;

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
    if let Some(pull) = seen.forwarded() {
        return forwarded(args, global, deps, pull, output);
    }
    let item = args.item.or_else(|| seen.item());
    if args.resolve {
        return resolve(item, deps, output);
    }
    let Some(item) = item else {
        output.hint("  This event is not about a task, so there is nothing to do.");
        return 0;
    };
    task::with_tasks(
        "fact run signal",
        global,
        deps,
        args.run.dry_run,
        output,
        |facts, output| {
            let id = TaskId::new(item.to_string());
            match task::run_async(handle(facts, &id, &seen, None, false), output) {
                Ok(Ok(outcome)) => report(&outcome, item, global.json, output),
                Ok(Err(error)) => task::failed(&error, output),
                Err(code) => code,
            }
        },
    )
}

fn read_event(deps: &AuthDeps) -> Result<Seen, Box<Diagnostic>> {
    let (name, payload) = crate::forward::load_event(deps, "fact run signal")?;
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

#[derive(Debug, Default, Serialize)]
pub(crate) struct Outcome {
    pub(crate) changed: bool,
    retriggered: bool,
    replies: usize,
    pub(crate) status: Option<String>,
    pub(crate) stage: Option<String>,
    ignored: Option<String>,
    command: Option<String>,
}

/// A pull request in a target repository that a forwarding job named. Nothing in the event is
/// trusted: the repository must be one of the factory's targets, and the pull request and its
/// reviews are read from that repository. A forged forward can only make this job look again.
fn forwarded<O: Write, E: Write>(
    args: &RunSignalArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    pull: &Forwarded,
    output: &mut Output<O, E>,
) -> u8 {
    task::with_tasks(
        "fact run signal",
        global,
        deps,
        args.run.dry_run,
        output,
        |facts, output| {
            let seen = match task::run_async(reread(facts, pull), output) {
                Ok(Ok(Some(seen))) => seen,
                Ok(Ok(None)) => {
                    output.hint(&format!(
                        "  {} is not a target repository of this factory, so the event is ignored.",
                        pull.repository
                    ));
                    return 0;
                }
                Ok(Err(error)) => {
                    let (diagnostic, exit) = crate::plan::remote_failure(&error);
                    output.diagnostic(&diagnostic);
                    return exit;
                }
                Err(code) => return code,
            };
            let item = seen.item();
            if args.resolve {
                return resolve(item, deps, output);
            }
            let Some(item) = item else {
                output.hint("  This pull request is not one that the factory opened, so there is nothing to do.");
                return 0;
            };
            if args.item.is_some_and(|given| given != item) {
                output.hint(
                    "  The pull request names another task than the one this job was started for.",
                );
                return 0;
            }
            let id = TaskId::new(item.to_string());
            match task::run_async(
                handle(facts, &id, &seen, Some(&pull.repository), false),
                output,
            ) {
                Ok(Ok(outcome)) => report(&outcome, item, global.json, output),
                Ok(Err(error)) => task::failed(&error, output),
                Err(code) => code,
            }
        },
    )
}

async fn reread(
    facts: &Facts<'_>,
    pull: &Forwarded,
) -> Result<Option<Seen>, fact_adapters::github::GitHubError> {
    let Some(name) = RepoName::parse(&pull.repository) else {
        return Ok(None);
    };
    let is_target = facts
        .shape
        .repos
        .iter()
        .any(|repo| RepoName::parse(repo).is_some_and(|target| target == name));
    if !is_target {
        return Ok(None);
    }
    let state =
        fact_adapters::pull::read(facts.client, name.owner(), name.name(), pull.number).await?;
    let (kind, sender) = match (&state.review, state.closed) {
        (_, true) => (
            Kind::PullClosed {
                merged: state.merged,
            },
            String::new(),
        ),
        (Some((reviewer, review)), false) => (
            Kind::Review {
                reviewer: reviewer.clone(),
                state: review.clone(),
            },
            reviewer.clone(),
        ),
        (None, false) => (Kind::Other, String::new()),
    };
    Ok(Some(Seen::from_pull(
        &state.head,
        &state.body,
        kind,
        &sender,
    )))
}

async fn check_saved(
    facts: &Facts<'_>,
    id: &TaskId,
    seen: &Seen,
    from: Option<&str>,
    only_changes: bool,
    current: &fact_run::TaskRecord,
) -> Result<Option<Outcome>, ProviderError> {
    let is_pull = matches!(
        seen.kind,
        Kind::PullClosed { .. } | Kind::PullChanged { .. } | Kind::Review { .. }
    );
    let saved = current.target.as_deref().unwrap_or(&facts.repository);
    // Reconcile already read the pull in its saved repository.
    let source = from.unwrap_or(&facts.repository);
    if is_pull && !only_changes && !saved.eq_ignore_ascii_case(source) {
        return Ok(Some(Outcome {
            ignored: Some(format!("the task does not work on {source}")),
            ..Outcome::default()
        }));
    }
    if workflow::awaits_target(facts.shape, current) {
        if !matches!(&seen.kind, Kind::Labeled(label) if facts.adapter.target_of_label(label).is_some())
        {
            return Ok(Some(Outcome {
                ignored: Some("waiting for a repository label".to_owned()),
                ..Outcome::default()
            }));
        }
        if let Err(reason) = workflow::check_identity(&facts.workflow, current) {
            return Ok(Some(Outcome {
                ignored: Some(reason.to_owned()),
                ..Outcome::default()
            }));
        }
    } else if !current.status.is_terminal()
        && let Err(reason) =
            workflow::destination(facts.shape, &facts.workflow, &facts.repository, current)
    {
        let changed = matches!(
            current.status,
            fact_run::Status::Running | fact_run::Status::Waiting
        );
        if changed && !facts.dry_run {
            let paused = workflow::pause(current, reason, facts.now);
            let decision = fact_run::Decision {
                record: Some(paused),
                replies: vec![reason.to_owned()],
                ..fact_run::Decision::default()
            };
            task::apply(facts, id, &decision, decision.record.as_ref()).await?;
        }
        return Ok(Some(Outcome {
            ignored: Some(reason.to_owned()),
            changed,
            stage: Some(current.stage.clone()),
            status: Some(if changed {
                "paused".to_owned()
            } else {
                current.status.to_string()
            }),
            ..Outcome::default()
        }));
    }
    Ok(None)
}

/// Reads one event for one task, decides, and writes the answer.
///
/// With `only_changes`, an event that would not change the record is dropped without a reply,
/// so that a job that reads old events again does not answer them twice.
pub(crate) async fn handle(
    facts: &Facts<'_>,
    id: &TaskId,
    seen: &Seen,
    from: Option<&str>,
    only_changes: bool,
) -> Result<Outcome, ProviderError> {
    let cx = RunCx::factory();
    let own_change = seen.sender == facts.login && !matches!(seen.kind, Kind::PullChanged { .. });
    if own_change {
        return Ok(Outcome {
            ignored: Some("the factory's own change".to_owned()),
            ..Outcome::default()
        });
    }
    let record = facts.adapter.record(&cx, id).await?;
    if let Some(current) = &record
        && let Some(stop) = check_saved(facts, id, seen, from, only_changes, current).await?
    {
        return Ok(stop);
    }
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
    let choice = choose_target(facts, id, &incoming).await?;
    if let Incoming::Target { repository, .. } = &incoming
        && !matches!(&choice, Choice::One(chosen) if chosen == repository)
    {
        return Ok(Outcome {
            ignored: Some("no single matching repository label".to_owned()),
            ..Outcome::default()
        });
    }
    let agent = record.as_ref().and_then(|r| facts.shape.agent(&r.stage));
    let starts: Vec<(&str, &str)> = facts
        .shape
        .agents
        .iter()
        .flat_map(|agent| {
            agent
                .commands
                .iter()
                .map(|word| (word.as_str(), agent.id.as_str()))
        })
        .collect();
    let context = Context {
        factory: facts.shape.name.as_deref().unwrap_or("factory"),
        item: &item,
        intake_stage: stages.first().copied().unwrap_or_default(),
        stages: &stages,
        queue_intake: matches!(incoming, Incoming::Intake { .. } | Incoming::Target { .. })
            && at_capacity(facts, id).await?,
        gate: gate.as_ref().map(|(gate, _)| gate),
        rejected_routes: agent.is_some_and(|a| a.on_rejected),
        changes_routes: agent.is_some_and(|a| a.on_changes_requested),
        now: facts.now,
        target: choice.as_target(),
        starts: &starts,
    };
    let mut decision = decide(record.as_ref(), &incoming, &context);
    if record.is_none()
        && let Some(new) = &mut decision.record
    {
        new.graph_digest = Some(facts.workflow.clone());
    }
    if only_changes && decision.record.is_none() {
        return Ok(Outcome {
            ignored: decision
                .ignored
                .or_else(|| Some("nothing to change".to_owned())),
            ..Outcome::default()
        });
    }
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
    outcome.retriggered = task::apply(facts, id, &decision, shown).await?.retriggered;
    if let (Some(text), Some(number)) = (&decision.pull_reply, seen.pull_number) {
        facts
            .adapter
            .reply(&RunCx::factory(), &TaskId::new(number.to_string()), text)
            .await?;
    }
    Ok(outcome)
}

/// Where a task that starts now works, owned so that the context can borrow it.
enum Choice {
    Home,
    One(String),
    Missing(Vec<String>),
}

impl Choice {
    fn as_target(&self) -> Target<'_> {
        match self {
            Self::Home => Target::Home,
            Self::One(repository) => Target::One(repository),
            Self::Missing(choices) => Target::Missing(choices),
        }
    }
}

/// The target repository of a task that starts: the only one the factory has, or the one that
/// the task's `repo:` label names. With several targets and no single label, the person is
/// asked.
async fn choose_target(
    facts: &Facts<'_>,
    id: &TaskId,
    incoming: &Incoming,
) -> Result<Choice, ProviderError> {
    let repos = &facts.shape.repos;
    match repos.as_slice() {
        [] => return Ok(Choice::Home),
        [only] => return Ok(Choice::One(only.clone())),
        _ => {}
    }
    if !matches!(incoming, Incoming::Intake { .. } | Incoming::Target { .. }) {
        return Ok(Choice::Home);
    }
    let named = facts.adapter.target_labels(id).await?;
    let chosen: Vec<&String> = repos
        .iter()
        .filter(|repo| {
            named
                .iter()
                .any(|name| name.eq_ignore_ascii_case(repo_name(repo)))
        })
        .collect();
    Ok(match chosen.as_slice() {
        [one] => Choice::One((*one).clone()),
        _ => Choice::Missing(
            repos
                .iter()
                .map(|repo| format!("{}repo:{}", facts.shape.label_prefix, repo_name(repo)))
                .collect(),
        ),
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
    if let Kind::Labeled(label) = &seen.kind
        && let Some(name) = facts.adapter.target_of_label(label)
    {
        let repository = facts
            .shape
            .repos
            .iter()
            .find(|repo| repo_name(repo).eq_ignore_ascii_case(&name));
        return Ok(match repository {
            Some(repository) => Some(Incoming::Target {
                by: by().await?,
                repository: repository.clone(),
            }),
            None => None,
        });
    }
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
        Kind::Comment { author, body }
            if automation::is_author(author) && automation::parse_result_comment(body).is_ok() =>
        {
            Some(Incoming::AutomationResult)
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
    let failed = |error: fact_adapters::github::GitHubError| ProviderError::Failed {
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
                fact_config::resolve(&sources).shape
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
            schema: "fact.run.signal/v1",
            item,
            outcome,
        };
        output.result(&serde_json::to_string(&document).unwrap_or_default());
        return 0;
    }
    let line = match (&outcome.ignored, outcome.changed) {
        (Some(why), false) => format!("  #{item}: nothing to do ({why})"),
        (Some(why), true) => format!("  #{item}: paused ({why})"),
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

#[cfg(test)]
mod tests;
