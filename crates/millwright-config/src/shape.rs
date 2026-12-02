//! Layer 3: the shape of each setting. Types, unknown and misplaced keys, `name` against the
//! file name, `description` and `intent`, and the duration and amount forms in `limits`.

use std::ops::Range;

use millwright_diag::{Diagnostic, codes};

use crate::agent::AgentFile;
use crate::grammar::{GrammarError, parse_amount, parse_duration};
use crate::keys::{self, AGENT_KEYS, AGENT_LIMIT_KEYS, FACTORY_KEYS, RENAMED_KEYS};
use crate::node::{Entry, Node};
use crate::outputs;
use crate::parse::position;
use crate::source::Source;
use crate::trigger;

/// The longest `description`, in characters.
pub const DESCRIPTION_LIMIT: usize = 120;
/// The longest `intent`, in characters.
pub const INTENT_LIMIT: usize = 500;

/// Checks every setting of one agent file.
#[must_use]
pub fn check(agent: &AgentFile) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    let mut described = false;
    for entry in &agent.entries {
        match entry.key.value.as_str() {
            "name" => check_name(agent, entry, &mut findings),
            "description" => {
                described = true;
                check_description(agent, entry, &mut findings);
            }
            "intent" => check_intent(agent, entry, &mut findings),
            "limits" => check_limits(&agent.source, entry, &mut findings),
            "profile" => check_text(&agent.source, entry, &mut findings),
            "outputs" => outputs::check(&agent.source, entry, &mut findings),
            "trigger" => findings.extend(trigger::parse(&agent.source, entry).findings),
            key if keys::is_agent_key(key) || keys::is_ignored(key) => {}
            _ => check_unknown(agent, entry, &mut findings),
        }
    }
    if !described {
        findings.push(
            agent
                .source
                .finding(
                    &codes::MW0413,
                    "`description` is missing",
                    agent.source.opening.clone(),
                )
                .help("add `description: <one line>` to the frontmatter"),
        );
    }
    findings
}

fn check_name(agent: &AgentFile, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let range = value_range(&agent.source, entry);
    match text(&entry.value.value) {
        Some(name) if name == agent.id => {}
        Some(name) => findings.push(
            agent
                .source
                .finding(
                    &codes::MW0409,
                    format!("`name` is `{name}`, but the file is `{}.md`", agent.id),
                    range,
                )
                .help("set `name` to the file name without `.md`, or remove `name`"),
        ),
        None => findings.push(wrong_type(
            &agent.source,
            "name",
            range,
            "text",
            entry.value.value.kind(),
        )),
    }
}

fn check_description(agent: &AgentFile, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let range = value_range(&agent.source, entry);
    match text(&entry.value.value) {
        Some(description) if description.trim_end().contains('\n') => findings.push(
            agent
                .source
                .finding(&codes::MW0413, "`description` must be one line", range)
                .help("join the text into one line of at most 120 characters; `intent` holds the longer explanation"),
        ),
        Some(description) if description.chars().count() > DESCRIPTION_LIMIT => findings.push(
            agent
                .source
                .finding(
                    &codes::MW0413,
                    format!(
                        "`description` is {} characters; the limit is {DESCRIPTION_LIMIT}",
                        description.chars().count()
                    ),
                    range,
                )
                .help("shorten it; `intent` holds the longer explanation"),
        ),
        Some(_) => {}
        None => findings.push(wrong_type(
            &agent.source, "description", range, "text", entry.value.value.kind())),
    }
}

fn check_intent(agent: &AgentFile, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let range = value_range(&agent.source, entry);
    match text(&entry.value.value) {
        Some(intent) if intent.trim_end().chars().count() > INTENT_LIMIT => findings.push(
            agent
                .source
                .finding(
                    &codes::MW0413,
                    format!(
                        "`intent` is {} characters; the limit is {INTENT_LIMIT}",
                        intent.trim_end().chars().count()
                    ),
                    range,
                )
                .help(
                    "shorten it to the reason the agent exists and what a good result looks like",
                ),
        ),
        Some(_) => {}
        None => findings.push(wrong_type(
            &agent.source,
            "intent",
            range,
            "text",
            entry.value.value.kind(),
        )),
    }
}

pub(crate) fn check_limits(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    match &entry.value.value {
        Node::Other(serde_json::Value::Null) => {}
        Node::Map(limits) => {
            for limit in limits {
                let key = limit.key.value.as_str();
                let removed = is_null(&limit.value.value);
                match key {
                    _ if keys::is_ignored(key) => {}
                    "timeout" | "cooldown" | "budget" | "max-turns" if removed => {}
                    "timeout" | "cooldown" => check_form(source, limit, Form::Duration, findings),
                    "budget" => check_form(source, limit, Form::Amount, findings),
                    "max-turns" => check_count(source, limit, findings),
                    _ => findings.push(unknown_limit(source, limit)),
                }
            }
        }
        other => findings.push(wrong_type(
            source,
            "limits",
            value_range(source, entry),
            "a map of limit settings",
            other.kind(),
        )),
    }
}

fn unknown_limit(source: &Source, entry: &Entry) -> Diagnostic {
    let key = entry.key.value.as_str();
    let help = match keys::closest(key, AGENT_LIMIT_KEYS) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!(
            "limits are {}; a key that starts with `x-` is ignored",
            AGENT_LIMIT_KEYS.join(", ")
        ),
    };
    source
        .finding(
            &codes::MW0410,
            format!("unknown limit `{key}`"),
            key_range(source, entry),
        )
        .help(help)
}

/// A whole number of turns.
pub(crate) fn check_count(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let is_count = matches!(
        &entry.value.value,
        Node::Other(serde_json::Value::Number(number)) if number.is_u64()
    );
    if !is_count {
        findings.push(wrong_type(
            source,
            entry.key.value.as_str(),
            value_range(source, entry),
            "a whole number",
            entry.value.value.kind(),
        ));
    }
}

fn is_null(node: &Node) -> bool {
    matches!(node, Node::Other(serde_json::Value::Null))
}

/// The two value forms that `limits` uses.
#[derive(Clone, Copy)]
pub(crate) enum Form {
    Duration,
    Amount,
}

impl Form {
    fn expected(self) -> &'static str {
        match self {
            Self::Duration => "a duration like `30m`, or `none`",
            Self::Amount => "an amount like `5usd`, or `none`",
        }
    }

    fn check(self, value: &str) -> Result<(), GrammarError> {
        match self {
            Self::Duration => parse_duration(value).map(drop),
            Self::Amount => parse_amount(value).map(drop),
        }
    }

    fn example(self) -> &'static str {
        match self {
            Self::Duration => "use a whole number and one unit: `s`, `m`, `h`, or `d`",
            Self::Amount => "use a number of dollars and `usd`, for example `5usd` or `0.50usd`",
        }
    }
}

pub(crate) fn check_form(
    source: &Source,
    entry: &Entry,
    form: Form,
    findings: &mut Vec<Diagnostic>,
) {
    let key = entry.key.value.as_str();
    let range = value_range(source, entry);
    match &entry.value.value {
        Node::Text(value) if value == "none" => {}
        Node::Text(value) => {
            if let Err(error) = form.check(value) {
                let summary = match error {
                    GrammarError::Overflow => format!("`{key}` is too large"),
                    GrammarError::Malformed { .. } => {
                        format!("`{key}` must be {}", form.expected())
                    }
                };
                let help = match error {
                    GrammarError::Malformed { hint: Some(hint) } => format!("write it as `{hint}`"),
                    GrammarError::Malformed { hint: None } | GrammarError::Overflow => {
                        form.example().to_owned()
                    }
                };
                findings.push(source.finding(&codes::MW0422, summary, range).help(help));
            }
        }
        other => findings.push(wrong_type(
            source,
            key,
            range,
            form.expected(),
            other.kind(),
        )),
    }
}

fn check_unknown(agent: &AgentFile, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let key = entry.key.value.as_str();
    let range = key_range(&agent.source, entry);
    if FACTORY_KEYS.contains(&key) {
        findings.push(
            agent
                .source
                .finding(
                    &codes::MW0410,
                    format!("`{key}` is a factory key, not an agent key"),
                    range,
                )
                .help(format!(
                    "move `{key}` to `_factory.md` in the same directory"
                )),
        );
        return;
    }
    if let Some((_, replacement)) = RENAMED_KEYS.iter().find(|(old, _)| *old == key) {
        findings.push(
            agent
                .source
                .finding(&codes::MW0410, format!("`{key}` is not an mw key"), range)
                .help(format!("use `{replacement}` instead")),
        );
        return;
    }
    let help = match keys::closest(key, AGENT_KEYS) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!(
            "remove `{key}`, or rename it to an agent key; a key that starts with `x-` is ignored"
        ),
    };
    findings.push(
        agent
            .source
            .finding(&codes::MW0410, format!("unknown agent key `{key}`"), range)
            .help(help),
    );
}

/// A setting that must be text.
/// Text, or `null`, which removes an inherited profile.
pub(crate) fn check_text(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    if text(&entry.value.value).is_none() && !is_null(&entry.value.value) {
        findings.push(wrong_type(
            source,
            entry.key.value.as_str(),
            value_range(source, entry),
            "text",
            entry.value.value.kind(),
        ));
    }
}

pub(crate) fn wrong_type(
    source: &Source,
    key: &str,
    range: Range<usize>,
    expected: &str,
    found: &str,
) -> Diagnostic {
    source
        .finding(&codes::MW0421, format!("`{key}` must be {expected}"), range)
        .note(format!("found {found}"))
}

pub(crate) fn text(node: &Node) -> Option<&str> {
    match node {
        Node::Text(text) => Some(text),
        _ => None,
    }
}

pub(crate) fn key_range(source: &Source, entry: &Entry) -> Range<usize> {
    source.key_range(position(&entry.key.referenced))
}

pub(crate) fn value_range(source: &Source, entry: &Entry) -> Range<usize> {
    source.value_range(position(&entry.value.referenced))
}
