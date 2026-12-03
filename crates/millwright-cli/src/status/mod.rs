//! `mw status`: what the factory has in flight (`docs/specs/0003-cli-ux.md`, "`mw status`").
//!
//! The command reads the stage markers, the task records, and the titles of the tasks through
//! the coordination adapter, and writes nothing. `mw status <item>` shows one task stage by
//! stage. `--watch` reads again every 10 seconds.

mod view;

use std::io::{IsTerminal, Write};
use std::time::Duration;

use millwright_adapters::issues::RecordState;
use millwright_adapters::{
    CoordinationProvider, ProviderError, RunCx, StageStatus, TaskId, TaskRecord,
};
use millwright_config::plan::FactoryShape;
use millwright_run::Status;
use millwright_run::time::format_utc;
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, StatusArgs};
use crate::output::Output;
use crate::task::{self, Facts};
use view::Entry;

const NOT_IN_FACTORY: u8 = 1;
const WEEK: u64 = 7 * 86_400;
const REFRESH: Duration = Duration::from_secs(10);
const DEFAULT_WIDTH: usize = 100;

/// How often to read again. `rounds` is `None` for as long as the person watches.
pub(crate) struct Watch {
    pub(crate) rounds: Option<usize>,
    pub(crate) redraw: bool,
}

pub(crate) fn run<O: Write, E: Write>(
    args: &StatusArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let watch = Watch {
        rounds: None,
        redraw: std::io::stdout().is_terminal(),
    };
    run_with_deps(args, global, &AuthDeps::live(), &watch, output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &StatusArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    watch: &Watch,
    output: &mut Output<O, E>,
) -> u8 {
    task::with_tasks("mw status", global, deps, false, output, |facts, output| {
        show(args, global, deps, watch, facts, output)
    })
}

fn show<O: Write, E: Write>(
    args: &StatusArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    watch: &Watch,
    facts: &Facts<'_>,
    output: &mut Output<O, E>,
) -> u8 {
    let mut round = 0;
    loop {
        let now = task::now(deps);
        let code = match task::run_async(read(facts, args, now), output) {
            Ok(Ok(entries)) => print(
                args,
                global,
                facts,
                &entries,
                now,
                watch.redraw && round > 0,
                output,
            ),
            Ok(Err(Failure::NotInFactory(item))) => {
                output.diagnostic(&task::not_in_factory(&item));
                return NOT_IN_FACTORY;
            }
            Ok(Err(Failure::Provider(error))) => return task::failed(&error, output),
            Err(code) => return code,
        };
        round += 1;
        if !args.watch || watch.rounds.is_some_and(|limit| round >= limit) || code != 0 {
            return code;
        }
        if let Err(code) = task::run_async(deps.sleeper.sleep(REFRESH), output) {
            return code;
        }
    }
}

enum Failure {
    NotInFactory(String),
    Provider(ProviderError),
}

impl From<ProviderError> for Failure {
    fn from(error: ProviderError) -> Self {
        Failure::Provider(error)
    }
}

async fn listed_ids(
    facts: &Facts<'_>,
    cx: &RunCx,
    all: bool,
    now: u64,
) -> Result<Vec<TaskId>, Failure> {
    let mut listed = facts.adapter.in_flight(cx).await?;
    if all {
        let since = format_utc(now.saturating_sub(WEEK));
        listed.extend(facts.adapter.finished(cx, &since[..10]).await?);
    }
    let mut ids: Vec<TaskId> = listed.into_iter().map(|task| task.id).collect();
    ids.sort_by_key(|id| id.as_str().parse::<u64>().unwrap_or(u64::MAX));
    ids.dedup();
    Ok(ids)
}

async fn read(facts: &Facts<'_>, args: &StatusArgs, now: u64) -> Result<Vec<Entry>, Failure> {
    let cx = RunCx::factory();
    let ids = if let Some(item) = &args.item {
        vec![TaskId::new(item.trim_start_matches('#'))]
    } else {
        listed_ids(facts, &cx, args.all, now).await?
    };
    let mut entries = Vec::new();
    for id in ids {
        let entry = entry_of(facts, &cx, &id, args.item.is_some()).await?;
        if args
            .stage
            .as_ref()
            .is_none_or(|stage| *stage == entry.stage)
        {
            entries.push(entry);
        }
    }
    Ok(entries)
}

async fn entry_of(
    facts: &Facts<'_>,
    cx: &RunCx,
    id: &TaskId,
    must_exist: bool,
) -> Result<Entry, Failure> {
    let missing = || Failure::NotInFactory(id.as_str().to_owned());
    let task = match facts.adapter.task(cx, id).await {
        Ok(task) => task,
        Err(ProviderError::NotFound { .. }) if must_exist => return Err(missing()),
        Err(error) => return Err(error.into()),
    };
    let (record, note) = match facts.adapter.record_state(cx, id).await? {
        RecordState::Read(record) => (Some(*record), None),
        RecordState::Missing if must_exist => return Err(missing()),
        RecordState::Missing => (None, Some("no task record".to_owned())),
        RecordState::Unreadable(why) => (None, Some(why)),
    };
    let marker = task.stage;
    let (stage, status) = match (&record, marker) {
        (Some(record), _) => (record.stage.clone(), record.status),
        (None, Some(marker)) => (marker.stage.as_str().to_owned(), status_of(marker.status)),
        (None, None) => ("-".to_owned(), Status::Closed),
    };
    Ok(Entry {
        id: id.as_str().to_owned(),
        title: task.title,
        stage,
        status,
        record,
        note,
    })
}

fn status_of(status: StageStatus) -> Status {
    match status {
        StageStatus::Queued => Status::Queued,
        StageStatus::Running => Status::Running,
        StageStatus::Waiting => Status::Waiting,
        StageStatus::Failed => Status::Failed,
        StageStatus::Paused => Status::Paused,
        StageStatus::Done => Status::Done,
        StageStatus::Closed => Status::Closed,
    }
}

fn print<O: Write, E: Write>(
    args: &StatusArgs,
    global: &GlobalArgs,
    facts: &Facts<'_>,
    entries: &[Entry],
    now: u64,
    redraw: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if global.json {
        let document = Document::new(facts, entries, now, args.item.is_some());
        output.result(&serde_json::to_string(&document).unwrap_or_default());
        return 0;
    }
    if redraw {
        output.redraw();
    }
    let width = output.width().unwrap_or(DEFAULT_WIDTH);
    output.result(&format!(
        "{} · factory {} · mw {}",
        facts.repository,
        facts.shape.name.as_deref().unwrap_or("-"),
        env!("CARGO_PKG_VERSION")
    ));
    output.result("");
    match entries {
        [one] if args.item.is_some() => {
            let link = format!("https://github.com/{}/issues/{}", facts.repository, one.id);
            for line in view::render_item(one, facts.shape, now, &link, width) {
                output.result(&line);
            }
        }
        [] => output.result("  Nothing is in flight."),
        _ => {
            for line in view::render_list(entries, facts.shape, now, width) {
                output.result(&line);
            }
            output.result("");
            output.result(&view::summary(entries));
        }
    }
    if args.watch {
        output.result("");
    }
    0
}

#[derive(Serialize)]
struct Document<'a> {
    schema: &'static str,
    mw_version: &'static str,
    repository: &'a str,
    factory: Option<&'a str>,
    at: String,
    items: Vec<Item<'a>>,
    counts: Counts,
}

#[derive(Serialize)]
struct Counts {
    total: usize,
    queued: usize,
    running: usize,
    waiting: usize,
    failed: usize,
    paused: usize,
    done: usize,
}

#[derive(Serialize)]
struct Item<'a> {
    #[serde(rename = "item")]
    id: &'a str,
    title: &'a str,
    stage: &'a str,
    status: Status,
    phase: Option<&'static str>,
    attempt: Option<u32>,
    last_event_at: Option<&'a str>,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    stages: Option<Vec<StageItem<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<&'a str>,
}

#[derive(Serialize)]
struct StageItem<'a> {
    id: &'a str,
    description: &'a str,
    state: &'static str,
    outcome: Option<&'a str>,
    attempts: u32,
    run: Option<&'a str>,
    cost_usd: Option<f64>,
    writes: Vec<WriteItem<'a>>,
}

#[derive(Serialize)]
struct WriteItem<'a> {
    kind: &'a str,
    applied: bool,
    staged: bool,
    rejected: Option<&'a str>,
}

impl<'a> Document<'a> {
    fn new(facts: &'a Facts<'_>, entries: &'a [Entry], now: u64, detailed: bool) -> Self {
        let count = |status: Status| entries.iter().filter(|e| e.status == status).count();
        Document {
            schema: "mw.status/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            repository: &facts.repository,
            factory: facts.shape.name.as_deref(),
            at: format_utc(now),
            items: entries
                .iter()
                .map(|entry| Item::new(entry, facts.shape, now, detailed))
                .collect(),
            counts: Counts {
                total: entries.len(),
                queued: count(Status::Queued),
                running: count(Status::Running),
                waiting: count(Status::Waiting),
                failed: count(Status::Failed),
                paused: count(Status::Paused),
                done: count(Status::Done),
            },
        }
    }
}

impl<'a> Item<'a> {
    fn new(entry: &'a Entry, shape: &'a FactoryShape, now: u64, detailed: bool) -> Self {
        let record = entry.record.as_ref();
        Item {
            id: &entry.id,
            title: &entry.title,
            stage: &entry.stage,
            status: entry.status,
            phase: record
                .and_then(|r| r.phase)
                .map(millwright_run::Phase::as_str),
            attempt: record.map(|r| r.attempt),
            last_event_at: record
                .and_then(|r| r.events.last())
                .map(|entry| entry.0.as_str()),
            detail: view::detail(entry, shape, now),
            stages: record
                .filter(|_| detailed)
                .map(|record| stages(record, shape)),
            note: entry.note.as_deref(),
        }
    }
}

fn stages<'a>(record: &'a TaskRecord, shape: &'a FactoryShape) -> Vec<StageItem<'a>> {
    shape
        .agents
        .iter()
        .map(|agent| {
            let have = record.stages.get(&agent.id);
            let here = agent.id == record.stage;
            let state = if here {
                "current"
            } else if have.is_some_and(|stage| stage.outcome.is_some()) {
                "done"
            } else {
                "pending"
            };
            StageItem {
                id: &agent.id,
                description: &agent.description,
                state,
                outcome: have.and_then(|stage| stage.outcome.as_deref()),
                attempts: have.map_or(0, |stage| stage.attempts),
                run: have.and_then(|stage| stage.run.as_deref()),
                cost_usd: have.and_then(|stage| stage.cost_usd),
                writes: have
                    .map(|stage| {
                        stage
                            .writes
                            .iter()
                            .map(|write| WriteItem {
                                kind: &write.kind,
                                applied: write.applied,
                                staged: write.staged,
                                rejected: write.rejected.as_deref(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
