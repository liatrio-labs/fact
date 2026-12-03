//! `mw reconcile`: the scheduled job that finds tasks the event jobs missed
//! (`docs/specs/0005-state-and-reconcile.md`, "Reconcile").
//!
//! It holds no state. For each task in flight, oldest first, it reads the record, asks
//! [`millwright_run::reconcile::decide`], and writes the answer the way a signal does. It stops
//! when the time budget is spent, so a large backlog does not make a long job.

use std::io::Write;
use std::time::Duration;

use millwright_adapters::issues::RecordState;
use millwright_adapters::{CoordinationProvider, ProviderError, RunCx, StageStatus};
use millwright_config::grammar::parse_duration;
use millwright_run::Command;
use millwright_run::limits::{FactoryLimits, FactoryUsage, Intake, RunLimits, intake};
use millwright_run::reconcile::{Action, Seen as Reading, decide, pollable};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, ReconcileArgs};
use crate::output::Output;
use crate::signal::{self, Seen};
use crate::task::{self, Facts};

mod poll;

use poll::{Poll, Providers};

/// How long one run may take when `--time-budget` does not say.
pub(crate) const DEFAULT_BUDGET: Duration = Duration::from_secs(5 * 60);

pub(crate) fn run<O: Write, E: Write>(
    args: &ReconcileArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(args, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &ReconcileArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    task::with_tasks(
        "mw reconcile",
        global,
        deps,
        args.dry_run,
        output,
        |facts, output| {
            let poll = Providers::new(facts.client, facts.owner, facts.name, facts.shape, deps);
            report_on(facts, args, global, deps, &poll, output)
        },
    )
}

/// `mw reconcile` with a poller that asks the providers where the agent runs stand.
#[cfg(test)]
pub(crate) fn run_with_poll<P: Poll, O: Write, E: Write>(
    args: &ReconcileArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    poll: &P,
    output: &mut Output<O, E>,
) -> u8 {
    task::with_tasks(
        "mw reconcile",
        global,
        deps,
        args.dry_run,
        output,
        |facts, output| report_on(facts, args, global, deps, poll, output),
    )
}

fn report_on<P: Poll, O: Write, E: Write>(
    facts: &Facts<'_>,
    args: &ReconcileArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    poll: &P,
    output: &mut Output<O, E>,
) -> u8 {
    let budget = args.time_budget.unwrap_or(DEFAULT_BUDGET);
    let clock = || task::now(deps);
    match task::run_async(reconcile(facts, budget, &clock, poll), output) {
        Ok(Ok(mut report)) => {
            match drift::check(facts) {
                Ok(drift) => report.drift = Some(drift),
                Err(why) => output.hint(&format!("  Drift check skipped ({why}).")),
            }
            print(&report, args.dry_run, global.json, output)
        }
        Ok(Err(error)) => task::failed(&error, output),
        Err(code) => code,
    }
}

/// What one task came to.
#[derive(Debug, Serialize)]
struct Entry {
    item: String,
    action: &'static str,
    stage: String,
    status: String,
}

#[derive(Debug, Serialize)]
struct Skipped {
    item: String,
    why: String,
}

#[derive(Debug, Default, Serialize)]
struct Report {
    checked: usize,
    changed: Vec<Entry>,
    /// Tasks whose record is missing or cannot be read, with the reason.
    skipped: Vec<Skipped>,
    /// The time budget ran out before every task was read.
    stopped: bool,
    /// Tasks that failed past their deadline while the provider refused to stop their run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    not_stopped: Vec<Skipped>,
    /// What the drift check did; absent when it could not read the repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    drift: Option<drift::Drift>,
}

async fn reconcile<P: Poll>(
    facts: &Facts<'_>,
    budget: Duration,
    clock: &dyn Fn() -> u64,
    poll: &P,
) -> Result<Report, ProviderError> {
    let cx = RunCx::factory();
    let started = clock();
    let mut listed = facts.adapter.in_flight(&cx).await?;
    listed.sort_by_key(|task| task.id.as_str().parse::<u64>().unwrap_or(u64::MAX));
    let mut running = listed
        .iter()
        .filter(|task| task.stage.status != StageStatus::Queued)
        .count() as u64;
    let mut report = Report::default();
    for task in listed {
        if clock().saturating_sub(started) >= budget.as_secs() {
            report.stopped = true;
            break;
        }
        report.checked += 1;
        let record = match facts.adapter.record_state(&cx, &task.id).await? {
            RecordState::Read(record) => *record,
            RecordState::Missing => {
                report.skipped.push(Skipped {
                    item: task.id.as_str().to_owned(),
                    why: "no task record".to_owned(),
                });
                continue;
            }
            RecordState::Unreadable(why) => {
                report.skipped.push(Skipped {
                    item: task.id.as_str().to_owned(),
                    why,
                });
                continue;
            }
        };
        if let Some(entry) = catch_up(facts, &task.id, &record).await? {
            report.changed.push(entry);
            continue;
        }
        let polled = match pollable(&record) {
            None => None,
            Some(target) => match poll.status(&cx, &target).await {
                Ok(state) => state,
                Err(error) => {
                    report.skipped.push(Skipped {
                        item: task.id.as_str().to_owned(),
                        why: format!("the provider did not answer: {error}"),
                    });
                    continue;
                }
            },
        };
        let limits = limits_of(facts, &record.stage);
        let seen = Reading {
            record: &record,
            limits: &limits,
            room: room(facts, running),
            polled: polled.as_ref(),
            now: clock(),
        };
        let done = decide(&seen);
        let Some(action) = done.action else { continue };
        if !facts.dry_run {
            if let Some(why) = stale(facts, &cx, &task.id, &record).await? {
                report.skipped.push(Skipped {
                    item: task.id.as_str().to_owned(),
                    why: why.to_owned(),
                });
                continue;
            }
            if done.cancel_run
                && let Some(target) = pollable(&record)
                && let Err(error) = poll.cancel(&cx, &target).await
            {
                report.not_stopped.push(Skipped {
                    item: task.id.as_str().to_owned(),
                    why: error.to_string(),
                });
            }
            task::apply(
                facts,
                &task.id,
                &done.decision,
                done.decision.record.as_ref(),
            )
            .await?;
        }
        if action == Action::Started {
            running += 1;
        }
        let shown = done.decision.record.as_ref().unwrap_or(&record);
        report.changed.push(Entry {
            item: task.id.as_str().to_owned(),
            action: action.word(),
            stage: shown.stage.clone(),
            status: shown.status.to_string(),
        });
    }
    Ok(report)
}

/// What people did to a task while no signal job was listening, handled the way a signal job
/// handles it, by the same rules. Reconcile reads what happened after the last line of the log of
/// the task, and the first thing that moves the task is applied; the line says `caught-up`. What
/// moves nothing (a person who may not approve, a pull request still open) gets no reply, so the
/// next run does not answer it again.
///
/// - A stage label that a person put on the task: the move that the signal job would have made.
///   This repairs a marker that was moved while the event source was down.
/// - At a gate that waits for a command: the first `/mw approve` or `/mw reject` comment.
/// - At a gate that waits for a label: the first approve or reject label a person put on.
/// - At a gate that waits for a merge: the merge of the pull request of the stage's branch.
///
/// A failure to read what a gate waits for leaves the
/// task for the next run.
async fn catch_up(
    facts: &Facts<'_>,
    id: &millwright_adapters::TaskId,
    record: &millwright_adapters::TaskRecord,
) -> Result<Option<Entry>, ProviderError> {
    let Some(since) = record.events.last().map(|event| event.0.as_str()) else {
        return Ok(None);
    };
    let labeled = facts.adapter.labeled_after(id, since).await?;
    let mut found: Vec<Seen> = Vec::new();
    if record.status == millwright_run::Status::Waiting
        && let Some((gate, _)) = task::gate_of(facts.shape, Some(record))
    {
        match &gate.wait_for {
            millwright_run::WaitFor::Command => {
                for (author, body) in facts.adapter.comments_after(id, since).await? {
                    if matches!(
                        Command::parse(&body),
                        Some(Command::Approve | Command::Reject)
                    ) {
                        found.push(Seen::comment(&author, &body));
                    }
                }
            }
            millwright_run::WaitFor::Signal { approve, reject } => {
                for (actor, label) in &labeled {
                    if label == approve || label == reject {
                        found.push(Seen::labeled(actor, label));
                    }
                }
            }
            millwright_run::WaitFor::PrMerged => found.extend(merged_pull(facts, record).await),
            millwright_run::WaitFor::PrApproval => {
                found.extend(reviewed_pull(facts, record, since).await);
            }
        }
    }
    for (actor, label) in &labeled {
        if facts.adapter.owns_label(label) {
            found.push(Seen::labeled(actor, label));
        }
    }
    for seen in found {
        let done = signal::handle(facts, id, &seen, None, true).await?;
        if !done.changed {
            continue;
        }
        return Ok(Some(Entry {
            item: id.as_str().to_owned(),
            action: "caught-up",
            stage: done.stage.unwrap_or_else(|| record.stage.clone()),
            status: done.status.unwrap_or_else(|| record.status.to_string()),
        }));
    }
    Ok(None)
}

/// The merge of the pull request that the stage's branch opened, as the event of a merge shows
/// it. `None` when the stage has no branch, the pull request is not merged, or GitHub does not
/// answer (the token of a job may not reach a target repository).
async fn merged_pull(facts: &Facts<'_>, record: &millwright_adapters::TaskRecord) -> Option<Seen> {
    let branch = record.stages.get(&record.stage)?.branch.as_deref()?;
    let repository = record.target.as_deref().unwrap_or(&facts.repository);
    let owner = repository.split_once('/')?.0;
    let pulls: Vec<serde_json::Value> = facts
        .client
        .get_json(&format!(
            "/repos/{repository}/pulls?state=closed&head={owner}:{branch}&per_page=30"
        ))
        .await
        .ok()?;
    let text = |pull: &serde_json::Value, key: &str| {
        pull.pointer(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    pulls
        .iter()
        .find(|pull| {
            text(pull, "/head/ref").as_deref() == Some(branch) && text(pull, "/merged_at").is_some()
        })
        .map(|pull| {
            let body = text(pull, "/body").unwrap_or_default();
            Seen::from_pull(branch, &body, signal::Kind::PullClosed { merged: true }, "")
        })
}

/// The latest review of the stage's open pull request that was submitted after the last line of
/// the log, as the review event shows it. A review that neither approves nor asks for changes
/// decides nothing. `None` when the stage has no open pull request or GitHub does not answer.
async fn reviewed_pull(
    facts: &Facts<'_>,
    record: &millwright_adapters::TaskRecord,
    since: &str,
) -> Option<Seen> {
    #[derive(serde::Deserialize)]
    struct Pull {
        number: u64,
        body: Option<String>,
        head: Head,
    }
    #[derive(serde::Deserialize)]
    struct Head {
        #[serde(rename = "ref")]
        name: String,
    }
    #[derive(serde::Deserialize)]
    struct Review {
        state: String,
        user: Option<User>,
        submitted_at: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct User {
        login: String,
    }
    let branch = record.stages.get(&record.stage)?.branch.as_deref()?;
    let repository = record.target.as_deref().unwrap_or(&facts.repository);
    let owner = repository.split_once('/')?.0;
    let pulls: Vec<Pull> = facts
        .client
        .get_json(&format!(
            "/repos/{repository}/pulls?state=open&head={owner}:{branch}&per_page=30"
        ))
        .await
        .ok()?;
    let pull = pulls.into_iter().find(|pull| pull.head.name == branch)?;
    let reviews: Vec<Review> = facts
        .client
        .get_json(&format!(
            "/repos/{repository}/pulls/{}/reviews?per_page=100",
            pull.number
        ))
        .await
        .ok()?;
    let (reviewer, state) = reviews
        .into_iter()
        .filter(|review| review.submitted_at.as_deref().is_some_and(|at| at > since))
        .filter_map(|review| {
            let state = match review.state.as_str() {
                "APPROVED" => "approved",
                "CHANGES_REQUESTED" => "changes_requested",
                _ => return None,
            };
            Some((review.user?.login, state))
        })
        .next_back()?;
    Some(Seen::from_pull(
        branch,
        pull.body.as_deref().unwrap_or_default(),
        signal::Kind::Review {
            reviewer: reviewer.clone(),
            state: state.to_owned(),
        },
        &reviewer,
    ))
}

/// Why the task must not be written now, or `None` when the record is still the one that was
/// decided on and the stage marker still shows it. Reconcile holds no lock on the task, so a
/// signal that wrote in between wins; and a marker that a person moved while the signal was lost
/// is theirs to keep, so reconcile leaves it for a signal.
async fn stale(
    facts: &Facts<'_>,
    cx: &RunCx,
    id: &millwright_adapters::TaskId,
    seen: &millwright_adapters::TaskRecord,
) -> Result<Option<&'static str>, ProviderError> {
    match facts.adapter.record_state(cx, id).await? {
        RecordState::Read(now) if *now == *seen => {}
        _ => return Ok(Some("the task changed while reconcile was reading it")),
    }
    let shown = facts.adapter.task(cx, id).await?.stage;
    let wanted = task::marker_of(seen);
    // A queued task shows the one label `stage:queued`, whatever its stage.
    let matches = shown.is_some_and(|shown| {
        shown.status == wanted.status
            && (wanted.status == StageStatus::Queued || shown.stage == wanted.stage)
    });
    Ok((!matches).then_some("its stage marker does not match its record"))
}

fn limits_of(facts: &Facts<'_>, stage: &str) -> RunLimits {
    let cooldown = facts
        .shape
        .agent(stage)
        .map_or(RunLimits::default().cooldown, |agent| {
            match agent.cooldown_seconds {
                0 => None,
                seconds => Some(Duration::from_secs(seconds)),
            }
        });
    RunLimits {
        cooldown,
        ..RunLimits::default()
    }
}

fn room(facts: &Facts<'_>, running: u64) -> bool {
    let limits = FactoryLimits {
        max_items_in_flight: facts.shape.max_items_in_flight,
        ..FactoryLimits::default()
    };
    let usage = FactoryUsage {
        items_in_flight: running,
        ..FactoryUsage::default()
    };
    intake(&limits, &usage) != Intake::Queue
}

/// The value of `--time-budget`: a duration that is at least one second.
pub(crate) fn parse_budget(text: &str) -> Result<Duration, String> {
    let duration = parse_duration(text)
        .map_err(|_| format!("`{text}` is not a duration; write it like `5m` or `90s`"))?;
    if duration.is_zero() {
        return Err("the time budget must be at least `1s`".to_owned());
    }
    Ok(duration)
}

fn print<O: Write, E: Write>(
    report: &Report,
    dry_run: bool,
    json: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if json {
        #[derive(Serialize)]
        struct Document<'a> {
            schema: &'static str,
            mw_version: &'static str,
            dry_run: bool,
            #[serde(flatten)]
            report: &'a Report,
        }
        let document = Document {
            schema: "mw.reconcile/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            dry_run,
            report,
        };
        output.result(&serde_json::to_string(&document).unwrap_or_default());
        return 0;
    }
    for entry in &report.changed {
        output.result(&format!(
            "  #{}: {}, now {} at {}",
            entry.item, entry.action, entry.status, entry.stage
        ));
    }
    for skipped in &report.skipped {
        output.hint(&format!("  #{}: skipped ({})", skipped.item, skipped.why));
    }
    for skipped in &report.not_stopped {
        output.hint(&format!(
            "  #{}: the provider did not stop the run ({})",
            skipped.item, skipped.why
        ));
    }
    if report.stopped {
        output.hint("  The time budget ran out; the next run goes on with the rest.");
    }
    if let Some(drift) = report.drift.as_ref().filter(|drift| drift.action != "none") {
        output.result(&drift.line(dry_run));
    }
    let would = if dry_run { "would change" } else { "changed" };
    output.result(&format!(
        "  Checked {} tasks, {would} {}.",
        report.checked,
        report.changed.len()
    ));
    0
}

mod drift;

#[cfg(test)]
mod tests;
