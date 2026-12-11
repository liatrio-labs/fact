//! Reads the event that started a job (`GITHUB_EVENT_NAME` and the file at
//! `GITHUB_EVENT_PATH`) into what the signal job needs, and finds the task it is about.
//!
//! Nothing here trusts the payload for anything but naming things: who acted and what changed.
//! Whether that person may do it is asked of GitHub by the signal job.

use serde_json::Value;

/// What happened, in the words of the factory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    Labeled(String),
    Unlabeled(String),
    Comment {
        author: String,
        body: String,
    },
    PullClosed {
        merged: bool,
    },
    PullChanged {
        number: u64,
        base: String,
        head: String,
    },
    Review {
        reviewer: String,
        state: String,
    },
    Other,
}

/// One event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) kind: Kind,
    /// The login of the person or bot that caused it.
    pub(crate) sender: String,
    /// The issue number, when the event is about an issue.
    issue: Option<u64>,
    /// The head branch and the body, when the event is about a pull request.
    pull: Option<(String, String)>,
    /// The number of the pull request, when the event is about one.
    pub(crate) pull_number: Option<u64>,
    /// The task a forwarded event names.
    dispatched: Option<u64>,
    /// The pull request in a target repository that a forwarded event names. The job reads it
    /// from that repository, because the event says nothing that can be trusted.
    forwarded: Option<Forwarded>,
}

impl Seen {
    /// A label that a person put on a task, found by reading the task's events.
    pub(crate) fn labeled(actor: &str, label: &str) -> Self {
        Self {
            kind: Kind::Labeled(label.to_owned()),
            ..Self::comment(actor, "")
        }
    }

    /// A comment that a person wrote on a task, found by reading the task rather than by an
    /// event.
    pub(crate) fn comment(author: &str, body: &str) -> Self {
        Self {
            kind: Kind::Comment {
                author: author.to_owned(),
                body: body.to_owned(),
            },
            sender: author.to_owned(),
            issue: None,
            pull: None,
            pull_number: None,
            dispatched: None,
            forwarded: None,
        }
    }
}

/// The identifiers that a forwarding job sends: a pull request in a target repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Forwarded {
    pub(crate) repository: String,
    pub(crate) number: u64,
}

/// The events that `fact run forward` sends.
const FORWARDED_EVENTS: [&str; 4] = [
    "pull_request",
    "pull_request_review",
    "check_suite",
    "issue_comment",
];

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

/// Reads an event. An event that is not one the factory acts on is `Kind::Other`.
pub(crate) fn read(name: &str, payload: &Value) -> Seen {
    let action = text(payload, "/action").unwrap_or_default();
    let sender = text(payload, "/sender/login")
        .unwrap_or_default()
        .to_owned();
    let issue = payload.pointer("/issue/number").and_then(Value::as_u64);
    let pull = payload.get("pull_request").map(|pull| {
        (
            text(pull, "/head/ref").unwrap_or_default().to_owned(),
            text(pull, "/body").unwrap_or_default().to_owned(),
        )
    });
    let pull_number = payload
        .pointer("/pull_request/number")
        .and_then(Value::as_u64);
    let label = text(payload, "/label/name").map(str::to_owned);
    let kind = match (name, action) {
        ("issues", "labeled") => label.map_or(Kind::Other, Kind::Labeled),
        ("issues", "unlabeled") => label.map_or(Kind::Other, Kind::Unlabeled),
        ("issue_comment", "created") if payload.pointer("/issue/pull_request").is_none() => {
            Kind::Comment {
                author: text(payload, "/comment/user/login")
                    .unwrap_or_default()
                    .to_owned(),
                body: text(payload, "/comment/body")
                    .unwrap_or_default()
                    .to_owned(),
            }
        }
        ("pull_request", "edited") if payload.pointer("/changes/base").is_none() => Kind::Other,
        ("pull_request", "opened" | "reopened" | "edited" | "synchronize" | "ready_for_review") => {
            Kind::PullChanged {
                number: pull_number.unwrap_or_default(),
                base: text(payload, "/pull_request/base/sha")
                    .unwrap_or_default()
                    .to_owned(),
                head: text(payload, "/pull_request/head/sha")
                    .unwrap_or_default()
                    .to_owned(),
            }
        }
        ("pull_request", "closed") => Kind::PullClosed {
            merged: payload
                .pointer("/pull_request/merged")
                .and_then(Value::as_bool)
                == Some(true),
        },
        ("pull_request_review", "submitted") => Kind::Review {
            reviewer: text(payload, "/review/user/login")
                .unwrap_or_default()
                .to_owned(),
            state: text(payload, "/review/state")
                .unwrap_or_default()
                .to_lowercase(),
        },
        _ => Kind::Other,
    };
    let forwarded = (name == "workflow_dispatch")
        .then(|| forwarded(payload))
        .flatten();
    let dispatched = (name == "workflow_dispatch" && forwarded.is_none())
        .then(|| dispatch_item(payload))
        .flatten();
    Seen {
        kind,
        sender,
        issue,
        pull,
        pull_number,
        dispatched,
        forwarded,
    }
}

/// The pull request that a `workflow_dispatch` forwarded from another repository, when it names
/// one: the repository is not the one the workflow runs in, and the event is one that a
/// forwarding job sends.
fn forwarded(payload: &Value) -> Option<Forwarded> {
    let repository = text(payload, "/inputs/repository")?;
    let home = text(payload, "/repository/full_name");
    if home.is_some_and(|home| home.eq_ignore_ascii_case(repository)) {
        return None;
    }
    if !FORWARDED_EVENTS.contains(&text(payload, "/inputs/event")?) {
        return None;
    }
    let number = payload
        .pointer("/inputs/number")
        .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))?;
    Some(Forwarded {
        repository: repository.to_owned(),
        number,
    })
}

impl Seen {
    /// The event as the pull request says it now, read from its repository: a closed pull
    /// request is closed or merged, and a review that decided is a review. Anything else is
    /// `Kind::Other`, which only makes the job look at the task again.
    pub(crate) fn from_pull(branch: &str, body: &str, kind: Kind, sender: &str) -> Self {
        Self {
            kind,
            sender: sender.to_owned(),
            issue: None,
            pull: Some((branch.to_owned(), body.to_owned())),
            dispatched: None,
            forwarded: None,
            pull_number: None,
        }
    }

    /// The pull request in another repository that a forwarding job named, if it did.
    pub(crate) fn forwarded(&self) -> Option<&Forwarded> {
        self.forwarded.as_ref()
    }

    /// The task this event is about: the issue itself, or the task a pull request names with
    /// the marker `<!-- fact:item 42 -->` on a branch under `fact/`.
    pub(crate) fn item(&self) -> Option<u64> {
        if self.dispatched.is_some() {
            return self.dispatched;
        }
        if let Some((branch, body)) = &self.pull {
            return branch.starts_with("fact/").then(|| marked(body)).flatten();
        }
        self.issue
    }
}

/// The task a `workflow_dispatch` names: `item` for a run that someone started by hand, or
/// `number` for an event that was forwarded for an issue. A forwarded pull request carries only
/// its own number, which is not the task, so it names none.
fn dispatch_item(payload: &Value) -> Option<u64> {
    let number = |pointer: &str| {
        payload
            .pointer(pointer)
            .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
    };
    number("/inputs/item").or_else(|| {
        let event = text(payload, "/inputs/event")?;
        matches!(event, "issues" | "issue_comment")
            .then(|| number("/inputs/number"))
            .flatten()
    })
}

fn marked(body: &str) -> Option<u64> {
    let rest = body.split("<!-- fact:item ").nth(1)?;
    let (number, _) = rest.split_once(" -->")?;
    number.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_label_event_names_the_label_the_issue_and_the_sender() {
        let seen = read(
            "issues",
            &json!({ "action": "labeled", "label": { "name": "factory" },
                     "issue": { "number": 7 }, "sender": { "login": "alice" } }),
        );
        assert_eq!(seen.kind, Kind::Labeled("factory".into()));
        assert_eq!((seen.sender.as_str(), seen.item()), ("alice", Some(7)));
    }

    #[test]
    fn a_comment_on_an_issue_is_a_comment_and_one_on_a_pull_request_is_not() {
        let on_issue = json!({ "action": "created", "issue": { "number": 7 },
            "comment": { "body": "/fact approve", "user": { "login": "alice" } },
            "sender": { "login": "alice" } });
        assert_eq!(
            read("issue_comment", &on_issue).kind,
            Kind::Comment {
                author: "alice".into(),
                body: "/fact approve".into()
            }
        );
        let mut on_pull = on_issue;
        on_pull["issue"]["pull_request"] = json!({ "url": "x" });
        assert_eq!(read("issue_comment", &on_pull).kind, Kind::Other);
    }

    #[test]
    fn a_pull_request_names_its_task_by_branch_and_marker() {
        let event = |branch: &str, body: &str| {
            read(
                "pull_request",
                &json!({ "action": "closed", "sender": { "login": "bob" },
                         "pull_request": { "merged": true, "head": { "ref": branch }, "body": body } }),
            )
        };
        let seen = event("fact/7-add-thing", "Closes #7\n<!-- fact:item 7 -->");
        assert_eq!(
            (seen.kind.clone(), seen.item()),
            (Kind::PullClosed { merged: true }, Some(7))
        );
        assert_eq!(event("feature/x", "<!-- fact:item 7 -->").item(), None);
        assert_eq!(event("fact/7-add-thing", "no marker").item(), None);
        assert_eq!(
            event("fact/7-add-thing", "<!-- fact:item nope -->").item(),
            None
        );
    }

    #[test]
    fn a_review_carries_its_state_in_lowercase() {
        let seen = read(
            "pull_request_review",
            &json!({ "action": "submitted", "sender": { "login": "rae" },
                     "review": { "state": "CHANGES_REQUESTED", "user": { "login": "rae" } },
                     "pull_request": { "head": { "ref": "fact/7-x" }, "body": "<!-- fact:item 7 -->" } }),
        );
        assert_eq!(
            seen.kind,
            Kind::Review {
                reviewer: "rae".into(),
                state: "changes_requested".into()
            }
        );
        assert_eq!(seen.item(), Some(7));
    }

    #[test]
    fn a_forwarded_event_names_its_task_in_an_input() {
        let seen = read(
            "workflow_dispatch",
            &json!({ "inputs": { "item": "12" }, "sender": { "login": "x" } }),
        );
        assert_eq!(seen.item(), Some(12));
    }

    #[test]
    fn a_forwarded_issue_event_names_its_task_by_number_and_a_pull_request_names_none() {
        let issue = read(
            "workflow_dispatch",
            &json!({ "inputs": { "repository": "a/b", "number": "9", "event": "issues" } }),
        );
        assert_eq!(issue.item(), Some(9));
        let pull = read(
            "workflow_dispatch",
            &json!({ "inputs": { "repository": "a/b", "number": "9", "event": "pull_request" } }),
        );
        assert_eq!(pull.item(), None);
    }

    #[test]
    fn events_the_factory_does_not_act_on_are_other() {
        assert_eq!(read("push", &json!({})).kind, Kind::Other);
        assert_eq!(
            read("issues", &json!({ "action": "edited" })).kind,
            Kind::Other
        );
        assert_eq!(
            read("issues", &json!({ "action": "labeled" })).kind,
            Kind::Other
        );
    }
}
