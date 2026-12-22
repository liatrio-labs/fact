//! `fact retry` and `fact cancel`: a person gives the commands `/fact retry` and `/fact cancel` from the
//! command line instead of a comment.
//!
//! They go through [`fact_run::decide`], the function that reads the same words in a
//! comment, so a command means the same thing in both places: only a failed task takes either,
//! and only someone with write access may give them.

use std::io::Write;

use fact_adapters::issues::RecordState;
use fact_adapters::{ProviderError, RunCx, TaskId, TaskRecord};
use fact_diag::{Diagnostic, codes};
use fact_run::{Context, Incoming, Permission, Target, decide};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, ItemArgs};
use crate::output::Output;
use crate::task::{self, Facts};

const NOT_IN_FACTORY: u8 = 1;
const REFUSED: u8 = 1;
const NO_PERMISSION: u8 = 4;

/// The two commands.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Retry,
    Cancel,
}

impl Verb {
    fn word(self) -> &'static str {
        match self {
            Verb::Retry => "retry",
            Verb::Cancel => "cancel",
        }
    }

    fn schema(self) -> &'static str {
        match self {
            Verb::Retry => "fact.retry/v1",
            Verb::Cancel => "fact.cancel/v1",
        }
    }
}

pub(crate) fn run<O: Write, E: Write>(
    verb: Verb,
    args: &ItemArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(verb, args, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    verb: Verb,
    args: &ItemArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    let what = format!("fact {}", verb.word());
    task::with_tasks(&what, global, deps, false, output, |facts, output| {
        let id = TaskId::new(args.item.trim_start_matches('#'));
        match task::run_async(act(facts, &id, verb), output) {
            Ok(Ok(Done::Changed(outcome))) => report(verb, &outcome, global.json, output),
            Ok(Ok(Done::Refused(code, diagnostic))) => {
                output.diagnostic(&diagnostic);
                code
            }
            Ok(Err(error)) => task::failed(&error, output),
            Err(code) => code,
        }
    })
}

#[derive(Debug, Serialize)]
struct Outcome {
    schema: &'static str,
    fact_version: &'static str,
    item: String,
    changed: bool,
    status: String,
    stage: String,
    retriggered: bool,
}

enum Done {
    Changed(Outcome),
    Refused(u8, Box<Diagnostic>),
}

async fn act(facts: &Facts<'_>, id: &TaskId, verb: Verb) -> Result<Done, ProviderError> {
    let cx = RunCx::factory();
    let record: TaskRecord = match facts.adapter.record_state(&cx, id).await {
        Ok(RecordState::Read(record)) => *record,
        Ok(RecordState::Missing) | Err(ProviderError::NotFound { .. }) => {
            return Ok(Done::Refused(
                NOT_IN_FACTORY,
                Box::new(task::not_in_factory(id.as_str())),
            ));
        }
        Ok(RecordState::Unreadable(why)) => {
            return Ok(Done::Refused(
                REFUSED,
                Box::new(
                    Diagnostic::new(
                        &codes::MW0902,
                        format!("the record of task #{} cannot be read", id.as_str()),
                    )
                    .note(why)
                    .help("run a fact that reads this record format"),
                ),
            ));
        }
        Err(error) => return Err(error),
    };
    let viewer = facts.adapter.viewer(&cx).await?;
    let by = task::person(facts, viewer.as_str(), None).await?;
    if by.permission < Permission::Write {
        return Ok(Done::Refused(
            NO_PERMISSION,
            Box::new(
                Diagnostic::new(
                    &codes::MW0904,
                    format!("@{} may not {} a task", by.login, verb.word()),
                )
                .note(format!(
                    "they have {} access, and the command needs write",
                    by.permission
                ))
                .help("sign in with an account that has write access: fact auth login github"),
            ),
        ));
    }
    let decision = command(facts, id, verb, by, &record);
    let Some(next) = decision.record.as_ref() else {
        let why = decision
            .ignored
            .clone()
            .unwrap_or_else(|| "nothing changed".to_owned());
        return Ok(Done::Refused(
            REFUSED,
            Box::new(
                Diagnostic::new(
                    &codes::MW0903,
                    format!("task #{} cannot {} now", id.as_str(), verb.word()),
                )
                .note(why)
                .help(format!(
                    "the task is {} at {}; `fact status {}` shows it",
                    record.status,
                    record.stage,
                    id.as_str()
                )),
            ),
        ));
    };
    if verb == Verb::Retry
        && let Err(reason) =
            crate::workflow::destination(facts.shape, &facts.workflow, &facts.repository, next)
    {
        return Ok(Done::Refused(
            REFUSED,
            Box::new(
                Diagnostic::new(
                    &codes::MW0903,
                    format!("task #{} cannot retry now", id.as_str()),
                )
                .note(reason),
            ),
        ));
    }
    let applied = task::apply(facts, id, &decision, Some(next)).await?;
    Ok(Done::Changed(Outcome {
        schema: verb.schema(),
        fact_version: env!("CARGO_PKG_VERSION"),
        item: id.as_str().to_owned(),
        changed: true,
        status: next.status.to_string(),
        stage: next.stage.clone(),
        retriggered: applied.retriggered,
    }))
}

fn command(
    facts: &Facts<'_>,
    id: &TaskId,
    verb: Verb,
    by: fact_run::Person,
    record: &TaskRecord,
) -> fact_run::Decision {
    let stages: Vec<&str> = facts.shape.agents.iter().map(|a| a.id.as_str()).collect();
    let item = format!("{}#{}", facts.repository, id.as_str());
    let context = Context {
        factory: facts.shape.name.as_deref().unwrap_or("factory"),
        item: &item,
        intake_stage: stages.first().copied().unwrap_or_default(),
        stages: &stages,
        queue_intake: false,
        gate: None,
        rejected_routes: false,
        changes_routes: false,
        now: facts.now,
        target: Target::Home,
        starts: &[],
    };
    let incoming = Incoming::Comment {
        by,
        trusted: true,
        body: format!("/fact {}", verb.word()),
    };
    decide(Some(record), &incoming, &context)
}

fn report<O: Write, E: Write>(
    verb: Verb,
    outcome: &Outcome,
    json: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if json {
        output.result(&serde_json::to_string(outcome).unwrap_or_default());
        return 0;
    }
    let again = if outcome.retriggered {
        ", stage job started again"
    } else {
        ""
    };
    output.result(&format!(
        "  #{}: {} done, now {} at {}{again}",
        outcome.item,
        verb.word(),
        outcome.status,
        outcome.stage
    ));
    0
}

#[cfg(test)]
mod tests;
