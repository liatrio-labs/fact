//! The outputs step: what an agent proposed, and what mw lets through
//! (`docs/specs/0002-agent-files.md`, "Outputs (safe outputs)").
//!
//! An agent returns a result document. [`check`] decides each proposed write against the
//! `outputs` of its file: the kind is declared, the count is within `max`, labels are in the
//! allowlist, the branch matches the template, and the text is redacted and size-limited. Every
//! write ends up applied, staged, or rejected, and nothing else. The decision is a pure function,
//! so the same document gives the same answer in the step, in `mw plan`, and in tests.

use millwright_config::outputs::{Decision, Proposal, Reason, decide};
pub use millwright_config::outputs::{Kind, Rule};
use millwright_config::plan::{AgentShape, DEFAULT_BRANCH};
use millwright_diag::redact;
use serde::Deserialize;

use crate::record::WriteRecord;

/// The longest text of one write, in bytes. GitHub accepts 65,536 characters in a comment.
pub const MAX_TEXT: usize = 60_000;

/// The longest result document mw reads, in bytes.
pub const MAX_DOCUMENT: usize = 1 << 20;

/// The longest summary that goes into the task record, in bytes.
pub const MAX_SUMMARY: usize = 2_000;

/// The longest title of a pull request, in characters.
pub const MAX_TITLE: usize = 200;

const TRUNCATED: &str = "\n\n[cut by millwright: too long]";

/// One write as the agent proposed it. Fields that a kind does not use are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Proposed {
    /// The output kind: `comment`, `open-pr`, `review`, or `add-labels`.
    pub kind: String,
    /// The text of a comment, a pull request, or a review.
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    /// The verdict of a review: `approve`, `comment`, or `request-changes`.
    #[serde(default)]
    pub verdict: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ResultDocument {
    /// How the stage ended: `done`, or one of the outcomes its file declares.
    pub outcome: String,
    /// A short account for the next stage and the status comment.
    #[serde(default)]
    pub summary: Option<String>,
    /// The writes the agent proposes.
    #[serde(default)]
    pub writes: Vec<Proposed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultError {
    TooLarge(usize),
    Malformed(String),
}

impl std::fmt::Display for ResultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(size) => write!(
                f,
                "the result document is {size} bytes, and the limit is {MAX_DOCUMENT}"
            ),
            Self::Malformed(why) => write!(f, "the result document is not valid: {why}"),
        }
    }
}

impl std::error::Error for ResultError {}

pub fn parse(text: &str) -> Result<ResultDocument, ResultError> {
    if text.len() > MAX_DOCUMENT {
        return Err(ResultError::TooLarge(text.len()));
    }
    serde_json::from_str(text).map_err(|error| ResultError::Malformed(error.to_string()))
}

/// The JSON Schema of the result document for one agent: only the kinds its file declares, the
/// label allowlists, and the sizes `check` enforces. An agent that is held to it cannot propose
/// what `check` would reject for being the wrong shape, so a rejection is left to the limits and
/// the allowlists that only the step can judge.
#[must_use]
pub fn result_schema(policy: &Policy) -> serde_json::Value {
    use serde_json::{Value, json};

    let text = |limit: usize| json!({ "type": "string", "maxLength": limit });
    let variants: Vec<Value> = policy
        .rules()
        .iter()
        .map(|rule| match rule.kind {
            Kind::Comment => json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "body"],
                "properties": { "kind": { "const": "comment" }, "body": text(MAX_TEXT) },
            }),
            Kind::OpenPr => json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "title", "body"],
                "properties": {
                    "kind": { "const": "open-pr" },
                    "title": text(MAX_TITLE),
                    "body": text(MAX_TEXT),
                    "branch": { "type": "string" },
                },
            }),
            Kind::Review => json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "verdict", "body"],
                "properties": {
                    "kind": { "const": "review" },
                    "verdict": { "enum": ["approve", "comment", "request-changes"] },
                    "body": text(MAX_TEXT),
                },
            }),
            Kind::AddLabels => {
                let item = if rule.labels.is_empty() {
                    json!({ "type": "string" })
                } else {
                    json!({ "enum": rule.labels })
                };
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["kind", "labels"],
                    "properties": {
                        "kind": { "const": "add-labels" },
                        "labels": { "type": "array", "minItems": 1, "items": item },
                    },
                })
            }
        })
        .collect();
    let most: u64 = policy.rules().iter().map(|rule| rule.max).sum();
    let writes = if variants.is_empty() {
        json!({ "type": "array", "maxItems": 0 })
    } else {
        json!({ "type": "array", "maxItems": most, "items": { "anyOf": variants } })
    };
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["outcome"],
        "properties": {
            "outcome": { "type": "string", "minLength": 1 },
            "summary": text(MAX_SUMMARY),
            "writes": writes,
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    Comment,
    RequestChanges,
}

impl Verdict {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "approve" => Some(Self::Approve),
            "comment" => Some(Self::Comment),
            "request-changes" => Some(Self::RequestChanges),
            _ => None,
        }
    }
}

/// A write that passed the checks. Its text is redacted and within the limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
    /// A comment on the task.
    Comment { body: String },
    /// A pull request from the agent's branch.
    OpenPr {
        title: String,
        body: String,
        /// The branch, which matches the template of the file.
        branch: String,
        /// The labels that the file puts on the pull request.
        labels: Vec<String>,
        draft: bool,
    },
    /// A review of the task's pull request.
    Review { verdict: Verdict, body: String },
    /// Labels on the task, all from the allowlist.
    AddLabels { labels: Vec<String> },
}

impl Write {
    #[must_use]
    pub const fn kind(&self) -> Kind {
        match self {
            Self::Comment { .. } => Kind::Comment,
            Self::OpenPr { .. } => Kind::OpenPr,
            Self::Review { .. } => Kind::Review,
            Self::AddLabels { .. } => Kind::AddLabels,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    /// The kind the agent named.
    pub kind: String,
    /// Why, in a sentence for the status comment.
    pub reason: String,
}

/// The `open-pr` settings of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullPolicy {
    /// The labels that go on the pull request.
    pub labels: Vec<String>,
    pub draft: bool,
    /// The template of the branch, from `branch`.
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    rules: Vec<Rule>,
    pull: Option<PullPolicy>,
}

impl Policy {
    /// The policy of one agent, from what the plan reads out of its file.
    #[must_use]
    pub fn from_agent(agent: &AgentShape) -> Self {
        let mut rules = Vec::new();
        let mut pull = None;
        for write in &agent.writes {
            let Some(kind) = Kind::from_name(&write.kind) else {
                continue;
            };
            rules.push(Rule {
                kind,
                max: write.max.parse().unwrap_or(1),
                labels: write.labels.clone(),
                staged: write.staged,
            });
            if kind == Kind::OpenPr {
                pull = Some(PullPolicy {
                    labels: write.labels.clone(),
                    draft: write.draft,
                    branch: if write.branch.is_empty() {
                        DEFAULT_BRANCH.to_owned()
                    } else {
                        write.branch.clone()
                    },
                });
            }
        }
        Policy { rules, pull }
    }

    /// A policy from its parts, for callers that have no agent shape.
    #[must_use]
    pub fn new(rules: Vec<Rule>, pull: Option<PullPolicy>) -> Self {
        Policy { rules, pull }
    }

    #[must_use]
    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }
}

/// What the branch template needs to know about the task.
#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    /// The task key, such as `38`.
    pub key: &'a str,
    /// The title as a slug, see [`slug`].
    pub slug: &'a str,
}

/// A title as a branch-name word list: lowercase letters and digits, joined by `-`, at most 40
/// characters.
#[must_use]
pub fn slug(title: &str) -> String {
    let mut slug = String::new();
    for word in title
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let next = slug.len() + usize::from(!slug.is_empty()) + word.len();
        if next > 40 {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_ascii_lowercase());
    }
    if slug.is_empty() {
        "task".to_owned()
    } else {
        slug
    }
}

/// The branch a template names for an item.
#[must_use]
pub fn branch_for(template: &str, item: &Item<'_>) -> String {
    template
        .replace("{item.key}", item.key)
        .replace("{item.slug}", item.slug)
}

/// The prefix that every branch of the factory has.
pub const BRANCH_PREFIX: &str = "mw/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// How the stage ended. `done` becomes `changes-requested` when a review asks for changes,
    /// and the outcome is `failed` when the document breaks a rule that fails the stage.
    pub outcome: String,
    /// The summary, redacted and cut to [`MAX_SUMMARY`].
    pub summary: Option<String>,
    /// Why the stage failed, when it did.
    pub failure: Option<String>,
    /// The writes to apply, in the order the agent proposed them.
    pub applied: Vec<Write>,
    /// The writes to record and show, and not apply.
    pub staged: Vec<Write>,
    /// The writes that were not accepted.
    pub rejected: Vec<Rejected>,
}

/// Checks every write of `document` against `policy`.
#[must_use]
pub fn check(policy: &Policy, document: &ResultDocument, item: &Item<'_>) -> Checked {
    let mut checked = Checked {
        outcome: document.outcome.clone(),
        summary: document
            .summary
            .as_deref()
            .map(|text| limit(&redact(text), MAX_SUMMARY)),
        failure: None,
        applied: Vec::new(),
        staged: Vec::new(),
        rejected: Vec::new(),
    };

    let known: Vec<(usize, Kind)> = document
        .writes
        .iter()
        .enumerate()
        .filter_map(|(index, write)| Kind::from_name(&write.kind).map(|kind| (index, kind)))
        .collect();
    let proposals: Vec<Proposal> = known
        .iter()
        .map(|(index, kind)| Proposal {
            kind: *kind,
            labels: if *kind == Kind::AddLabels {
                document.writes[*index].labels.clone()
            } else {
                Vec::new()
            },
        })
        .collect();
    let decisions = decide(policy.rules(), &proposals);

    let mut accepted_review_asks_for_changes = false;
    for (index, write) in document.writes.iter().enumerate() {
        let decision = known
            .iter()
            .position(|(at, _)| *at == index)
            .and_then(|position| decisions.get(position));
        let Some(decision) = decision else {
            checked.rejected.push(Rejected {
                kind: inert(&write.kind),
                reason: "that is not an output kind".to_owned(),
            });
            continue;
        };
        let staged = match decision {
            Decision::Reject(reason) => {
                checked.rejected.push(Rejected {
                    kind: inert(&write.kind),
                    reason: reason_text(reason),
                });
                continue;
            }
            Decision::Stage => true,
            Decision::Apply => false,
        };
        match build(policy, write, item) {
            Ok(built) => {
                if matches!(
                    built,
                    Write::Review {
                        verdict: Verdict::RequestChanges,
                        ..
                    }
                ) {
                    accepted_review_asks_for_changes = true;
                }
                if staged {
                    checked.staged.push(built);
                } else {
                    checked.applied.push(built);
                }
            }
            Err(Fault::Rejected(reason)) => checked.rejected.push(Rejected {
                kind: inert(&write.kind),
                reason,
            }),
            Err(Fault::Fails(reason)) => {
                checked.rejected.push(Rejected {
                    kind: inert(&write.kind),
                    reason: reason.clone(),
                });
                checked.failure.get_or_insert(reason);
            }
        }
    }

    if checked.failure.is_some() {
        "failed".clone_into(&mut checked.outcome);
    } else if accepted_review_asks_for_changes && checked.outcome == "done" {
        "changes-requested".clone_into(&mut checked.outcome);
    }
    checked
}

enum Fault {
    /// This write is not applied, and the stage goes on.
    Rejected(String),
    /// The document breaks a rule that fails the stage.
    Fails(String),
}

fn build(policy: &Policy, write: &Proposed, item: &Item<'_>) -> Result<Write, Fault> {
    let text = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| limit(&redact(text), MAX_TEXT))
    };
    let rejected = |reason: &str| Fault::Rejected(reason.to_owned());
    match Kind::from_name(&write.kind) {
        Some(Kind::Comment) => text(&write.body)
            .map(|body| Write::Comment { body })
            .ok_or_else(|| rejected("the comment has no text")),
        Some(Kind::AddLabels) => {
            if write.labels.is_empty() {
                Err(rejected("no labels were named"))
            } else {
                Ok(Write::AddLabels {
                    labels: write.labels.clone(),
                })
            }
        }
        Some(Kind::Review) => {
            let name = write.verdict.as_deref().unwrap_or_default();
            let Some(verdict) = Verdict::parse(name) else {
                return Err(Fault::Fails(format!(
                    "the review verdict `{}` is not approve, comment, or request-changes",
                    inert(name)
                )));
            };
            Ok(Write::Review {
                verdict,
                body: text(&write.body).unwrap_or_default(),
            })
        }
        Some(Kind::OpenPr) => {
            let pull = policy
                .pull
                .as_ref()
                .ok_or_else(|| rejected("the pull request has no settings"))?;
            let expected = branch_for(&pull.branch, item);
            if !expected.starts_with(BRANCH_PREFIX) {
                return Err(Fault::Rejected(format!(
                    "the branch `{}` does not start with `{BRANCH_PREFIX}`",
                    inert(&expected)
                )));
            }
            if let Some(branch) = write.branch.as_deref().filter(|branch| *branch != expected) {
                return Err(Fault::Rejected(format!(
                    "the branch `{}` does not match the template `{}`",
                    inert(branch),
                    inert(&pull.branch)
                )));
            }
            let title = text(&write.title)
                .map(|title| {
                    title
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(MAX_TITLE)
                        .collect::<String>()
                })
                .filter(|title| !title.is_empty())
                .ok_or_else(|| rejected("the pull request has no title"))?;
            Ok(Write::OpenPr {
                title,
                body: text(&write.body).unwrap_or_default(),
                branch: expected,
                labels: pull.labels.clone(),
                draft: pull.draft,
            })
        }
        None => Err(rejected("that is not an output kind")),
    }
}

fn reason_text(reason: &Reason) -> String {
    match reason {
        Reason::Undeclared => "the agent file does not declare this output".to_owned(),
        Reason::LabelNotAllowed(label) => {
            format!("the label `{}` is not in the allowlist", inert(label))
        }
        Reason::OverMax => "the file's `max` for this output is used up".to_owned(),
    }
}

/// A value of the agent's, as inert text for a status line: no markup, one line, short.
fn inert(value: &str) -> String {
    value
        .chars()
        .take(60)
        .map(|character| match character {
            '`' | '<' | '>' | '@' | '|' => '\'',
            other if other.is_control() => ' ',
            other => other,
        })
        .collect()
}

/// `text` cut to `max` bytes at a character boundary, with a note when it was cut.
fn limit(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max.saturating_sub(TRUNCATED.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATED}", &text[..end])
}

impl Checked {
    /// One record per write: applied writes with the ids that applying gave them (`ids` runs in
    /// the order of `applied`; a missing id leaves the write without one), then staged writes,
    /// then rejected ones.
    #[must_use]
    pub fn records(&self, ids: &[Option<String>]) -> Vec<WriteRecord> {
        let mut records = Vec::new();
        for (index, write) in self.applied.iter().enumerate() {
            records.push(WriteRecord {
                kind: write.kind().name().to_owned(),
                id: ids.get(index).cloned().flatten(),
                applied: true,
                staged: false,
                rejected: None,
            });
        }
        for write in &self.staged {
            records.push(WriteRecord {
                kind: write.kind().name().to_owned(),
                id: None,
                applied: false,
                staged: true,
                rejected: None,
            });
        }
        for write in &self.rejected {
            records.push(WriteRecord {
                kind: write.kind.clone(),
                id: None,
                applied: false,
                staged: false,
                rejected: Some(write.reason.clone()),
            });
        }
        records
    }
}

#[cfg(test)]
mod tests;
