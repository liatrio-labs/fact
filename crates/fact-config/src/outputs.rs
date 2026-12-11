//! The `outputs` of an agent file: the kinds of write it may propose, checked when the file is
//! read, and the pure rule that decides each proposed write (`docs/specs/0002-agent-files.md`,
//! "Outputs (safe outputs)"). The decision is reused when the outputs step runs.

use fact_diag::{Diagnostic, codes};

use crate::inherit::{EffectiveAgent, Plain, Setting, Value};
use crate::keys;
use crate::node::{Entry, Node};
use crate::shape::{self, check_count, key_range, value_range, wrong_type};
use crate::source::Source;

/// The output kinds that fact knows.
pub const KINDS: &[&str] = &["comment", "open-pr", "review", "add-labels"];
const OPTIONS: &[&str] = &["max", "labels", "staged", "draft", "branch"];
const MAX_WRITES: u64 = 10;
const BRANCH_PREFIX: &str = "fact/";

/// One of the output kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A comment on the task.
    Comment,
    /// A pull request from an `fact/` branch.
    OpenPr,
    /// A review on the task's pull request.
    Review,
    /// Labels on the task.
    AddLabels,
}

impl Kind {
    /// The kind with this name, as written in the file.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "comment" => Some(Self::Comment),
            "open-pr" => Some(Self::OpenPr),
            "review" => Some(Self::Review),
            "add-labels" => Some(Self::AddLabels),
            _ => None,
        }
    }

    /// The options that this kind takes.
    #[must_use]
    pub fn options(self) -> &'static [&'static str] {
        match self {
            Self::Comment | Self::Review => &["max", "staged"],
            Self::OpenPr => &["max", "labels", "staged", "draft", "branch"],
            Self::AddLabels => &["max", "labels", "staged"],
        }
    }

    /// The name of the kind, as written in the file.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Comment => "comment",
            Self::OpenPr => "open-pr",
            Self::Review => "review",
            Self::AddLabels => "add-labels",
        }
    }
}

/// A kind that an agent declares, with its options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The kind.
    pub kind: Kind,
    /// The most writes of this kind in one run.
    pub max: u64,
    /// For `add-labels`, the labels the agent may choose.
    pub labels: Vec<String>,
    /// Whether the writes are only previewed.
    pub staged: bool,
}

/// A write that an agent proposes in its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// The kind of the write.
    pub kind: Kind,
    /// The labels the write names, for `add-labels`.
    pub labels: Vec<String>,
}

/// What fact does with one proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Apply the write.
    Apply,
    /// Record the write, and show it, but do not apply it.
    Stage,
    /// Do not apply the write.
    Reject(Reason),
}

/// Why a proposal was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// The agent did not declare this kind.
    Undeclared,
    /// A label is not in the allowlist.
    LabelNotAllowed(String),
    /// The kind already has `max` writes in this run.
    OverMax,
}

/// Decides each proposal in order. A proposal that a rule accepts counts toward the rule's
/// `max`, whether it is applied or staged. The result has one decision per proposal.
#[must_use]
pub fn decide(rules: &[Rule], proposals: &[Proposal]) -> Vec<Decision> {
    let mut accepted: Vec<Kind> = Vec::new();
    let mut decisions = Vec::with_capacity(proposals.len());
    for proposal in proposals {
        let rule = rules.iter().find(|rule| rule.kind == proposal.kind);
        let decision = decide_one(rule, proposal, &accepted);
        if !matches!(decision, Decision::Reject(_)) {
            accepted.push(proposal.kind);
        }
        decisions.push(decision);
    }
    decisions
}

/// Extracts the effective [`Rule`] allowlist of an agent for run-time or eval checks.
#[must_use]
pub fn rules_for(agent: &EffectiveAgent) -> Vec<Rule> {
    let Some(Setting {
        value: Value::Map(kinds),
        ..
    }) = agent.get("outputs")
    else {
        return Vec::new();
    };
    kinds
        .iter()
        .filter_map(|entry| {
            let kind = Kind::from_name(&entry.key)?;
            let options: &[Setting] = match &entry.value {
                Value::Map(options) => options,
                Value::Plain(_) => &[],
            };
            let option = |name: &str| options.iter().find(|setting| setting.key == name);
            let max = option("max")
                .and_then(|setting| match &setting.value {
                    Value::Plain(Plain::Number(text)) => text.parse::<u64>().ok(),
                    _ => None,
                })
                .unwrap_or(1);
            let labels = option("labels")
                .and_then(|setting| match &setting.value {
                    Value::Plain(Plain::List(items)) => Some(
                        items
                            .iter()
                            .filter_map(|item| match item {
                                Plain::Text(text) => Some(text.clone()),
                                _ => None,
                            })
                            .collect(),
                    ),
                    _ => None,
                })
                .unwrap_or_default();
            let staged = matches!(
                option("staged").map(|setting| &setting.value),
                Some(Value::Plain(Plain::Bool(true)))
            );
            Some(Rule {
                kind,
                max,
                labels,
                staged,
            })
        })
        .collect()
}

fn decide_one(rule: Option<&Rule>, proposal: &Proposal, accepted: &[Kind]) -> Decision {
    let Some(rule) = rule else {
        return Decision::Reject(Reason::Undeclared);
    };
    if let Some(label) = proposal
        .labels
        .iter()
        .find(|label| !rule.labels.contains(label))
    {
        return Decision::Reject(Reason::LabelNotAllowed(label.clone()));
    }
    let used = accepted.iter().filter(|kind| **kind == rule.kind).count();
    if u64::try_from(used).unwrap_or(u64::MAX) >= rule.max {
        Decision::Reject(Reason::OverMax)
    } else if rule.staged {
        Decision::Stage
    } else {
        Decision::Apply
    }
}

/// Checks the `outputs` key of one agent file.
pub(crate) fn check(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let kinds = match &entry.value.value {
        Node::Map(kinds) => kinds,
        Node::Other(serde_json::Value::Null) => return,
        other => {
            findings.push(wrong_type(
                source,
                "outputs",
                value_range(source, entry),
                "a map of output kinds",
                other.kind(),
            ));
            return;
        }
    };
    for kind in kinds {
        check_kind(source, kind, findings);
    }
}

fn check_kind(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let name = entry.key.value.as_str();
    let range = key_range(source, entry);
    let Some(kind) = Kind::from_name(name) else {
        findings.push(unknown_kind(source, name, range));
        return;
    };
    let options: &[Entry] = match &entry.value.value {
        Node::Map(options) => options,
        Node::Other(serde_json::Value::Null) => &[],
        other => {
            findings.push(wrong_type(
                source,
                name,
                value_range(source, entry),
                "a map of options",
                other.kind(),
            ));
            return;
        }
    };

    for option in options {
        check_option(source, kind, option, findings);
    }

    if kind == Kind::AddLabels {
        let labels = options.iter().find(|option| option.key.value == "labels");
        let missing = labels.is_none_or(
            |option| matches!(&option.value.value, Node::List(items) if items.is_empty()),
        );
        if missing {
            findings.push(
                source
                    .finding(
                        &codes::MW0414,
                        "`add-labels` needs a `labels` allowlist",
                        range,
                    )
                    .help("list the labels the agent may choose, for example `labels: [needs-design]`"),
            );
        }
    }
}

fn check_option(source: &Source, kind: Kind, option: &Entry, findings: &mut Vec<Diagnostic>) {
    let key = option.key.value.as_str();
    match key {
        _ if keys::is_ignored(key) => {}
        "max" => check_max(source, kind, option, findings),
        "labels" => {
            if matches!(kind, Kind::Comment | Kind::Review) {
                findings.push(not_valid_on(source, option, kind));
            } else {
                check_labels(source, option, findings);
            }
        }
        "staged" => check_bool(source, option, findings),
        "draft" if kind == Kind::OpenPr => check_bool(source, option, findings),
        "branch" if kind == Kind::OpenPr => check_branch(source, option, findings),
        "draft" | "branch" => findings.push(not_valid_on(source, option, kind)),
        _ => findings.push(unknown_option(source, kind, option)),
    }
}

fn check_max(source: &Source, kind: Kind, option: &Entry, findings: &mut Vec<Diagnostic>) {
    let before = findings.len();
    check_count(source, option, findings);
    if findings.len() != before {
        return;
    }
    let Node::Other(serde_json::Value::Number(number)) = &option.value.value else {
        return;
    };
    let max = number.as_u64().unwrap_or(0);
    if !(1..=MAX_WRITES).contains(&max) {
        findings.push(
            source
                .finding(
                    &codes::MW0414,
                    format!("`max` is {max}, which is outside 1 to {MAX_WRITES}"),
                    value_range(source, option),
                )
                .help("write a number of writes per run from 1 to 10, for example `max: 1`"),
        );
    } else if kind == Kind::OpenPr && max != 1 {
        findings.push(
            source
                .finding(
                    &codes::MW0414,
                    format!(
                        "`open-pr` has `max: {max}`, but fact opens one pull request per run in v1"
                    ),
                    value_range(source, option),
                )
                .help("set `max: 1`, or leave `max` out"),
        );
    }
}

fn check_labels(source: &Source, option: &Entry, findings: &mut Vec<Diagnostic>) {
    match &option.value.value {
        Node::List(items) if items.iter().all(|item| matches!(item.value, Node::Text(_))) => {}
        other => findings.push(wrong_type(
            source,
            "labels",
            value_range(source, option),
            "a list of label names",
            other.kind(),
        )),
    }
}

fn check_bool(source: &Source, option: &Entry, findings: &mut Vec<Diagnostic>) {
    if !matches!(option.value.value, Node::Other(serde_json::Value::Bool(_))) {
        findings.push(wrong_type(
            source,
            option.key.value.as_str(),
            value_range(source, option),
            "true or false",
            option.value.value.kind(),
        ));
    }
}

fn check_branch(source: &Source, option: &Entry, findings: &mut Vec<Diagnostic>) {
    match shape::text(&option.value.value) {
        Some(template) if template.starts_with(BRANCH_PREFIX) => {}
        Some(template) => findings.push(
            source
                .finding(
                    &codes::MW0414,
                    format!("`branch` is `{template}`, which does not start with `{BRANCH_PREFIX}`"),
                    value_range(source, option),
                )
                .help("write a template that starts with `fact/`, for example `fact/{item.key}-{item.slug}`"),
        ),
        None => findings.push(wrong_type(
            source,
            "branch",
            value_range(source, option),
            "text",
            option.value.value.kind(),
        )),
    }
}

fn unknown_kind(source: &Source, name: &str, range: std::ops::Range<usize>) -> Diagnostic {
    let help = match keys::closest(name, KINDS) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!("the kinds are {}", KINDS.join(", ")),
    };
    source
        .finding(
            &codes::MW0414,
            format!("unknown output kind `{name}`"),
            range,
        )
        .help(help)
}

fn unknown_option(source: &Source, kind: Kind, option: &Entry) -> Diagnostic {
    let key = option.key.value.as_str();
    let help = match keys::closest(key, OPTIONS) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!("the options are {}", OPTIONS.join(", ")),
    };
    source
        .finding(
            &codes::MW0414,
            format!("unknown option `{key}` for `{}`", kind.name()),
            key_range(source, option),
        )
        .help(help)
}

fn not_valid_on(source: &Source, option: &Entry, kind: Kind) -> Diagnostic {
    let key = option.key.value.as_str();
    source
        .finding(
            &codes::MW0414,
            format!("`{key}` is not valid on `{}`", kind.name()),
            key_range(source, option),
        )
        .help(format!(
            "remove `{key}`; the options of `{}` are {}",
            kind.name(),
            kind.options().join(", ")
        ))
}
