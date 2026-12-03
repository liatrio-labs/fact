//! Pull request state of [`FakeGitHub`]: a pull request that stands open, closed, or merged, its
//! labels, its reviews, and the check runs of its head commit.
//!
//! The answers follow GitHub where the code host adapter can notice the difference: a review of
//! your own pull request is `422` unless it only comments, a review that asks for changes or
//! comments needs a body, and a pull request cannot start from a branch that does not exist or
//! that already has an open pull request.

use serde_json::{Value, json};

use millwright_adapters::http::{HttpResponse, Method};

use super::{FakeGitHub, FakePull, State, ensure_main, not_found, reply, text};

/// Where a pull request of the fake stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakePullState {
    /// Open.
    Open,
    /// Closed without a merge.
    Closed,
    /// Merged.
    Merged,
}

/// A review on a pull request of the fake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeReview {
    /// Who reviewed.
    pub login: String,
    /// The state as GitHub names it: `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`,
    /// or `PENDING`.
    pub state: String,
    /// The text.
    pub body: String,
    /// When it was submitted, in UTC, as GitHub writes it.
    pub submitted_at: String,
}

/// A check run on the head commit of a pull request of the fake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeCheckRun {
    /// The name.
    pub name: String,
    /// `queued`, `in_progress`, or `completed`.
    pub status: String,
    /// The conclusion of a completed run, such as `success` or `failure`.
    pub conclusion: Option<String>,
}

const PER_PAGE: usize = 100;

/// When a review that the fake records without a time was submitted.
const DEFAULT_REVIEW_TIME: &str = "2026-01-01T00:00:00Z";

impl FakeGitHub {
    /// Makes the branch `name` exist, at the commit of the default branch.
    pub fn put_branch(&self, name: &str) {
        let mut state = self.lock();
        ensure_main(&mut state);
        let head = state.refs.get(super::MAIN_REF).cloned().unwrap_or_default();
        state.refs.insert(format!("refs/heads/{name}"), head);
    }

    /// True when the branch `name` exists.
    #[must_use]
    pub fn has_branch(&self, name: &str) -> bool {
        let mut state = self.lock();
        ensure_main(&mut state);
        state.refs.contains_key(&format!("refs/heads/{name}"))
    }

    /// Opens a pull request from `head` into `base` as somebody else would, and returns its
    /// number. The author is `author`.
    #[must_use]
    pub fn open_pull(&self, head: &str, base: &str, title: &str, author: &str) -> u64 {
        let mut state = self.lock();
        let number = new_pull(&mut state, head, base, title, "", false);
        if let Some(pull) = state.pulls.iter_mut().find(|pull| pull.number == number) {
            author.clone_into(&mut pull.author);
        }
        number
    }

    /// Someone else becomes the author of pull request `number`.
    pub fn put_pull_author(&self, number: u64, author: &str) {
        if let Some(pull) = self.lock().pulls.iter_mut().find(|p| p.number == number) {
            author.clone_into(&mut pull.author);
        }
    }

    /// A person merges pull request `number`, or closes it without a merge.
    pub fn close_pull(&self, number: u64, merged: bool) {
        let to = if merged {
            FakePullState::Merged
        } else {
            FakePullState::Closed
        };
        if let Some(pull) = self.lock().pulls.iter_mut().find(|p| p.number == number) {
            pull.state = to;
        }
    }

    /// A check run on the head commit of pull request `number`. `conclusion` is `None` while the
    /// run is not complete.
    pub fn put_check_run(&self, number: u64, name: &str, status: &str, conclusion: Option<&str>) {
        if let Some(pull) = self.lock().pulls.iter_mut().find(|p| p.number == number) {
            pull.checks.retain(|check| check.name != name);
            pull.checks.push(FakeCheckRun {
                name: name.to_owned(),
                status: status.to_owned(),
                conclusion: conclusion.map(str::to_owned),
            });
        }
    }

    /// The reviews of pull request `number`, oldest first.
    #[must_use]
    pub fn pull_reviews(&self, number: u64) -> Vec<FakeReview> {
        self.lock()
            .pulls
            .iter()
            .find(|pull| pull.number == number)
            .map(|pull| pull.reviews.clone())
            .unwrap_or_default()
    }

    /// The labels of pull request `number`.
    #[must_use]
    pub fn pull_labels(&self, number: u64) -> Vec<String> {
        self.lock()
            .pulls
            .iter()
            .find(|pull| pull.number == number)
            .map(|pull| pull.labels.clone())
            .unwrap_or_default()
    }
}

/// Adds a pull request that starts open, with a head commit of its own.
pub(super) fn new_pull(
    state: &mut State,
    head: &str,
    base: &str,
    title: &str,
    body: &str,
    draft: bool,
) -> u64 {
    let number = u64::try_from(state.pulls.len()).unwrap_or(0) + 1;
    let sha = state.sha();
    let author = state.issues.factory().to_owned();
    state.pulls.push(FakePull {
        number,
        title: title.to_owned(),
        head: head.to_owned(),
        base: base.to_owned(),
        body: body.to_owned(),
        author,
        draft,
        state: FakePullState::Open,
        sha,
        labels: Vec::new(),
        reviews: Vec::new(),
        checks: Vec::new(),
    });
    number
}

/// `POST /pulls`: the request a client sends to open a pull request.
pub(super) fn create(state: &mut State, body: &Value) -> HttpResponse {
    let head = text(body, "head").unwrap_or_default();
    let base = text(body, "base").unwrap_or_default();
    ensure_main(state);
    let exists = |name: &str| state.refs.contains_key(&format!("refs/heads/{name}"));
    if !exists(&head) || !exists(&base) {
        return reply(
            422,
            &json!({
                "message": "Validation Failed",
                "errors": [{ "resource": "PullRequest", "field": "head", "code": "invalid" }]
            }),
        );
    }
    if state
        .pulls
        .iter()
        .any(|pull| pull.head == head && pull.state == FakePullState::Open)
    {
        return reply(
            422,
            &json!({
                "message": "Validation Failed",
                "errors": [{
                    "resource": "PullRequest",
                    "code": "custom",
                    "message": format!("A pull request already exists for {head}.")
                }]
            }),
        );
    }
    let number = new_pull(
        state,
        &head,
        &base,
        &text(body, "title").unwrap_or_default(),
        &text(body, "body").unwrap_or_default(),
        body.get("draft").and_then(Value::as_bool).unwrap_or(false),
    );
    reply(
        201,
        &json!({ "number": number, "html_url": format!("https://github.example/pull/{number}") }),
    )
}

fn state_name(state: FakePullState) -> &'static str {
    match state {
        FakePullState::Open => "open",
        FakePullState::Closed | FakePullState::Merged => "closed",
    }
}

pub(super) fn pull_json(pull: &FakePull) -> Value {
    json!({
        "number": pull.number,
        "html_url": format!("https://github.example/pull/{}", pull.number),
        "title": pull.title,
        "body": pull.body,
        "state": state_name(pull.state),
        "merged": pull.state == FakePullState::Merged,
        "merged_at": (pull.state == FakePullState::Merged).then_some("2026-01-01T00:00:00Z"),
        "draft": pull.draft,
        "user": { "login": pull.author },
        "head": { "ref": pull.head, "sha": pull.sha },
        "base": { "ref": pull.base },
        "labels": pull.labels.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
    })
}

fn page_of(items: Vec<Value>, query: &str) -> HttpResponse {
    let number = |key: &str, default: usize| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{key}=")))
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let per_page = number("per_page", 30).clamp(1, PER_PAGE);
    let page = number("page", 1).max(1);
    let shown: Vec<Value> = items
        .into_iter()
        .skip((page - 1) * per_page)
        .take(per_page)
        .collect();
    reply(200, &Value::Array(shown))
}

/// `GET /pulls/{n}`, `GET /pulls/{n}/reviews`, `POST /pulls/{n}/reviews`, and
/// `GET /commits/{sha}/check-runs`. `None` for any other path.
pub(super) fn route(
    state: &mut State,
    method: Method,
    rest: &str,
    query: &str,
    body: &Value,
) -> Option<HttpResponse> {
    if let Some(sha) = rest
        .strip_prefix("/commits/")
        .and_then(|tail| tail.strip_suffix("/check-runs"))
        && method == Method::Get
    {
        return Some(check_runs(state, sha, query));
    }
    let tail = rest.strip_prefix("/pulls/")?;
    let (number, what) = tail.split_once('/').unwrap_or((tail, ""));
    if what == "files" {
        return None;
    }
    let number: u64 = number.parse().ok()?;
    let reviewer = state.issues.factory().to_owned();
    let Some(pull) = state.pulls.iter_mut().find(|pull| pull.number == number) else {
        return Some(not_found());
    };
    Some(match (method, what) {
        (Method::Get, "") => reply(200, &pull_json(pull)),
        (Method::Get, "reviews") => page_of(reviews_json(pull), query),
        (Method::Post, "reviews") => review(pull, &reviewer, body),
        _ => not_found(),
    })
}

fn reviews_json(pull: &FakePull) -> Vec<Value> {
    pull.reviews
        .iter()
        .map(|review| {
            json!({
                "user": { "login": review.login },
                "state": review.state,
                "body": review.body,
                "submitted_at": review.submitted_at,
            })
        })
        .collect()
}

fn review(pull: &mut FakePull, reviewer: &str, body: &Value) -> HttpResponse {
    let event = text(body, "event").unwrap_or_default();
    let text_of = text(body, "body").unwrap_or_default();
    let (state, needs_body) = match event.as_str() {
        "APPROVE" => ("APPROVED", false),
        "REQUEST_CHANGES" => ("CHANGES_REQUESTED", true),
        "COMMENT" => ("COMMENTED", true),
        _ => {
            return reply(
                422,
                &json!({ "message": "Unprocessable Entity: the review event is not valid" }),
            );
        }
    };
    if needs_body && text_of.trim().is_empty() {
        return reply(
            422,
            &json!({ "message": "Unprocessable Entity: Review body is required" }),
        );
    }
    if pull.author == reviewer && event != "COMMENT" {
        let what = if event == "APPROVE" {
            "approve"
        } else {
            "request changes on"
        };
        return reply(
            422,
            &json!({
                "message": format!("Unprocessable Entity: Can not {what} your own pull request")
            }),
        );
    }
    pull.reviews.push(FakeReview {
        login: reviewer.to_owned(),
        state: state.to_owned(),
        body: text_of,
        submitted_at: DEFAULT_REVIEW_TIME.to_owned(),
    });
    reply(200, &json!({ "state": state }))
}

fn check_runs(state: &State, sha: &str, query: &str) -> HttpResponse {
    let runs: Vec<Value> = state
        .pulls
        .iter()
        .filter(|pull| pull.sha == sha)
        .flat_map(|pull| pull.checks.iter())
        .map(|run| {
            json!({
                "name": run.name,
                "status": run.status,
                "conclusion": run.conclusion,
            })
        })
        .collect();
    let total = runs.len();
    let shown = page_of(runs, query);
    let items: Value = serde_json::from_str(&shown.body).unwrap_or(Value::Null);
    reply(200, &json!({ "total_count": total, "check_runs": items }))
}

/// `POST /issues/{n}/labels` for a pull request that no issue stands for, which is how a client
/// labels a pull request. `None` when the number is an issue, or no pull request has it.
pub(super) fn label(state: &mut State, rest: &str, body: &Value) -> Option<HttpResponse> {
    let tail = rest.strip_prefix("/issues/")?;
    let number: u64 = tail.strip_suffix("/labels")?.parse().ok()?;
    if state.issues.has(number) {
        return None;
    }
    let pull = state.pulls.iter_mut().find(|pull| pull.number == number)?;
    for name in body
        .get("labels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !pull.labels.iter().any(|held| held == name) {
            pull.labels.push(name.to_owned());
        }
    }
    Some(reply(
        200,
        &Value::Array(
            pull.labels
                .iter()
                .map(|name| json!({ "name": name }))
                .collect(),
        ),
    ))
}
