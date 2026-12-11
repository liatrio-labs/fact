//! Triggers: what starts a stage (`docs/specs/0002-agent-files.md`, "Triggers"). This module
//! reads the `trigger` setting of one agent file into [`Trigger`]s and checks its shape. The
//! graph rules in [`crate::graph`] run on what it returns.

use std::ops::Range;

use fact_diag::{Diagnostic, codes};
use serde_json::Value;

use crate::keys;
use crate::node::{Entry, Node};
use crate::parse::position;
use crate::shape::{key_range, value_range, wrong_type};
use crate::source::Source;

/// The keys of a trigger written as a map.
const MAP_KEYS: &[&str] = &["on", "max-loops", "command", "event", "schedule"];

/// Commands that fact itself handles. A trigger cannot reuse them.
const BUILT_IN_COMMANDS: &[&str] = &["approve", "reject", "retry", "pause", "resume", "cancel"];

/// The raw events that v1 accepts for `{ event: ... }`.
pub const EVENTS: &[&str] = &[
    "check_suite.completed",
    "pull_request.synchronize",
    "pull_request_review.submitted",
    "issue_comment.created",
];

/// What starts a stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A task entered the factory.
    Intake,
    /// Another stage finished with an outcome.
    After {
        /// The id of the stage that finishes.
        stage: String,
        /// The outcome, as written.
        outcome: String,
        /// How many times this edge may fire for one task.
        max_loops: Option<u64>,
    },
    /// A trusted comment, such as `/fact triage`.
    Command(String),
    /// A raw event from the repository or event adapter.
    Event(String),
    /// A cron schedule.
    Schedule(String),
}

/// One trigger, and where it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trigger {
    /// What the trigger is.
    pub kind: Kind,
    /// The byte range in the agent file that findings underline.
    pub at: Range<usize>,
}

/// The triggers of one file, and the shape findings.
#[derive(Debug, Default)]
pub struct Parsed {
    /// The triggers that were well formed, in file order.
    pub triggers: Vec<Trigger>,
    /// The shape findings.
    pub findings: Vec<Diagnostic>,
}

/// Reads the `trigger` entry of an agent file. A `null` is not an error here: it removes the
/// trigger, and the required-settings check reports the missing one.
#[must_use]
pub fn parse(source: &Source, entry: &Entry) -> Parsed {
    let mut parsed = Parsed::default();
    match &entry.value.value {
        Node::Other(Value::Null) => {}
        Node::List(items) if items.is_empty() => parsed.findings.push(
            source
                .finding(
                    &codes::MW0424,
                    "`trigger` is an empty list",
                    value_range(source, entry),
                )
                .help("list at least one trigger, or write a single trigger"),
        ),
        Node::List(items) => {
            for item in items {
                let at = source.value_range(position(&item.referenced));
                one(source, &item.value, at, &mut parsed);
            }
        }
        other => one(source, other, value_range(source, entry), &mut parsed),
    }
    parsed
}

fn one(source: &Source, node: &Node, at: Range<usize>, parsed: &mut Parsed) {
    match node {
        Node::Text(text) => match text_trigger(text) {
            Some(kind) => parsed.triggers.push(Trigger { kind, at }),
            None => parsed.findings.push(malformed(source, text, at)),
        },
        Node::Map(entries) => map_trigger(source, entries, &at, parsed),
        other => parsed.findings.push(wrong_type(
            source,
            "trigger",
            at,
            "text, or a map with `on`, `command`, `event`, or `schedule`",
            other.kind(),
        )),
    }
}

/// `intake`, or `<id>.<outcome>`. Whether the id and the outcome exist is a graph rule.
fn text_trigger(text: &str) -> Option<Kind> {
    if text == "intake" {
        return Some(Kind::Intake);
    }
    let (stage, outcome) = text.split_once('.')?;
    let word =
        |part: &str| !part.is_empty() && !part.chars().any(|c| c.is_whitespace() || c == '.');
    (word(stage) && word(outcome)).then(|| Kind::After {
        stage: stage.to_owned(),
        outcome: outcome.to_owned(),
        max_loops: None,
    })
}

fn malformed(source: &Source, text: &str, at: Range<usize>) -> Diagnostic {
    source
        .finding(
            &codes::MW0424,
            format!("`{}` is not a trigger", text.trim()),
            at,
        )
        .help("write `intake`, or `<agent>.<outcome>` such as `planner.done`")
}

#[derive(Default)]
struct MapEntries<'a> {
    on: Option<&'a Entry>,
    max_loops: Option<&'a Entry>,
    command: Option<&'a Entry>,
    event: Option<&'a Entry>,
    schedule: Option<&'a Entry>,
}

fn map_trigger(source: &Source, entries: &[Entry], at: &Range<usize>, parsed: &mut Parsed) {
    let mut found = MapEntries::default();
    for entry in entries {
        match entry.key.value.as_str() {
            "on" => found.on = Some(entry),
            "max-loops" => found.max_loops = Some(entry),
            "command" => found.command = Some(entry),
            "event" => found.event = Some(entry),
            "schedule" => found.schedule = Some(entry),
            key if keys::is_ignored(key) => {}
            key => parsed.findings.push(unknown_key(source, entry, key)),
        }
    }

    let forms = [found.on, found.command, found.event, found.schedule]
        .iter()
        .flatten()
        .count();
    if forms == 0 {
        parsed.findings.push(
            source
                .finding(
                    &codes::MW0424,
                    "a trigger map needs `on`, `command`, `event`, or `schedule`",
                    at.clone(),
                )
                .help("for example `{ on: planner.done, max-loops: 2 }`"),
        );
        return;
    }
    if forms > 1 {
        parsed.findings.push(
            source
                .finding(
                    &codes::MW0424,
                    "a trigger map takes only one of `on`, `command`, `event`, or `schedule`",
                    at.clone(),
                )
                .help("split it into a list with one trigger for each"),
        );
        return;
    }
    if let (Some(max_loops), None) = (found.max_loops, found.on) {
        parsed.findings.push(
            source
                .finding(
                    &codes::MW0424,
                    "`max-loops` only applies to an `on` trigger",
                    key_range(source, max_loops),
                )
                .help("remove `max-loops`, or write the trigger as `{ on: <agent>.<outcome>, max-loops: 2 }`"),
        );
        return;
    }

    if let Some(on) = found.on {
        on_trigger(source, on, found.max_loops, parsed);
    } else if let Some(entry) = found.command {
        text_form(source, entry, check_command, Kind::Command, parsed);
    } else if let Some(entry) = found.event {
        text_form(source, entry, check_event, Kind::Event, parsed);
    } else if let Some(entry) = found.schedule {
        text_form(source, entry, check_schedule, Kind::Schedule, parsed);
    }
}

fn unknown_key(source: &Source, entry: &Entry, key: &str) -> Diagnostic {
    let help = match keys::closest(key, MAP_KEYS) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!("a trigger map takes {}", MAP_KEYS.join(", ")),
    };
    source
        .finding(
            &codes::MW0410,
            format!("unknown trigger key `{key}`"),
            key_range(source, entry),
        )
        .help(help)
}

fn on_trigger(source: &Source, entry: &Entry, max_loops: Option<&Entry>, parsed: &mut Parsed) {
    let at = value_range(source, entry);
    match &entry.value.value {
        Node::Text(text) => match text_trigger(text) {
            Some(Kind::After { stage, outcome, .. }) => {
                let bound = max_loops.and_then(|entry| loops(source, entry, &mut parsed.findings));
                parsed.triggers.push(Trigger {
                    kind: Kind::After {
                        stage,
                        outcome,
                        max_loops: bound,
                    },
                    at,
                });
            }
            Some(_) => parsed.findings.push(
                source
                    .finding(&codes::MW0424, "`on` cannot be `intake`", at)
                    .help("write `trigger: intake` on its own, without a map"),
            ),
            None => parsed.findings.push(malformed(source, text, at)),
        },
        other => parsed.findings.push(wrong_type(
            source,
            "on",
            at,
            "text such as `planner.done`",
            other.kind(),
        )),
    }
}

/// The bound of `max-loops`: a whole number of at least 1.
fn loops(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) -> Option<u64> {
    let at = value_range(source, entry);
    match &entry.value.value {
        Node::Other(Value::Number(number)) => {
            match number.as_u64() {
                Some(0) => {
                    findings.push(
                    source
                        .finding(&codes::MW0424, "`max-loops` must be at least 1", at)
                        .help("write the number of times the edge may fire, such as `max-loops: 3`"),
                );
                    None
                }
                Some(bound) => Some(bound),
                None => {
                    findings.push(wrong_type(
                        source,
                        "max-loops",
                        at,
                        "a whole number",
                        "a number",
                    ));
                    None
                }
            }
        }
        other => {
            findings.push(wrong_type(
                source,
                "max-loops",
                at,
                "a whole number",
                other.kind(),
            ));
            None
        }
    }
}

fn text_form(
    source: &Source,
    entry: &Entry,
    check: fn(&str) -> Result<(), String>,
    make: fn(String) -> Kind,
    parsed: &mut Parsed,
) {
    let key = entry.key.value.as_str();
    let at = value_range(source, entry);
    match &entry.value.value {
        Node::Text(text) => match check(text) {
            Ok(()) => parsed.triggers.push(Trigger {
                kind: make(text.clone()),
                at,
            }),
            Err(help) => parsed.findings.push(
                source
                    .finding(&codes::MW0424, format!("`{key}: {text}` is not valid"), at)
                    .help(help),
            ),
        },
        other => parsed
            .findings
            .push(wrong_type(source, key, at, "text", other.kind())),
    }
}

fn check_command(text: &str) -> Result<(), String> {
    let word = text.strip_prefix("/fact ").filter(|word| {
        word.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && word
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    });
    match word {
        Some(word) if BUILT_IN_COMMANDS.contains(&word) => Err(format!(
            "`/fact {word}` is built in; choose another word for this command"
        )),
        Some(_) => Ok(()),
        None => Err("write the command as `/fact <word>`, such as `/fact triage`".to_owned()),
    }
}

fn check_event(text: &str) -> Result<(), String> {
    if EVENTS.contains(&text) {
        return Ok(());
    }
    Err(match keys::closest(text, EVENTS) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!("v1 accepts these events: {}", EVENTS.join(", ")),
    })
}

fn check_schedule(text: &str) -> Result<(), String> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    let plain = |field: &&str| {
        field
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '*' | '/' | ',' | '-' | '?'))
    };
    if fields.len() == 5 && fields.iter().all(plain) {
        Ok(())
    } else {
        Err("write a cron schedule with five fields, such as `0 9 * * 1`".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_forms_split_at_the_dot() {
        assert_eq!(text_trigger("intake"), Some(Kind::Intake));
        assert_eq!(
            text_trigger("planner.done"),
            Some(Kind::After {
                stage: "planner".to_owned(),
                outcome: "done".to_owned(),
                max_loops: None
            })
        );
        for bad in ["", "planner", ".done", "planner.", "a.b.c", "a b.done"] {
            assert_eq!(text_trigger(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn commands_are_a_word_that_mw_does_not_use() {
        assert!(check_command("/fact triage").is_ok());
        assert!(check_command("/fact approve").is_err());
        assert!(check_command("/fact").is_err());
        assert!(check_command("/fact Two Words").is_err());
        assert!(check_command("triage").is_err());
    }

    #[test]
    fn events_must_be_one_that_v1_supports() {
        assert!(check_event("check_suite.completed").is_ok());
        assert_eq!(
            check_event("check_suite.complete"),
            Err("did you mean `check_suite.completed`?".to_owned())
        );
        assert!(check_event("push").is_err());
    }

    #[test]
    fn schedules_have_five_fields() {
        assert!(check_schedule("0 9 * * 1").is_ok());
        assert!(check_schedule("*/15 * * * *").is_ok());
        assert!(check_schedule("0 9 * *").is_err());
        assert!(check_schedule("every day").is_err());
    }
}
