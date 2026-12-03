//! The issues, comments, and collaborator permissions of the fake repository, and the search
//! over them. It answers like GitHub does for the calls the `github-issues` adapter makes.

use std::collections::{BTreeMap, BTreeSet};

use millwright_adapters::http::{HttpResponse, Method};
use serde_json::{Value, json};

use crate::github::{decode, not_found, reply};

/// The time of a comment that a test gave none.
const DEFAULT_TIME: &str = "2026-01-01T00:00:00Z";

/// A comment on a fake issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeComment {
    /// The comment id.
    pub id: u64,
    /// The login of its author.
    pub author: String,
    /// GitHub's `author_association`, for example `MEMBER` or `NONE`.
    pub association: String,
    /// The text.
    pub body: String,
    /// When it was written, as GitHub prints it: `2026-12-03T09:30:00Z`.
    pub created_at: String,
}

#[derive(Debug, Default)]
struct Issue {
    title: String,
    body: String,
    author: String,
    labels: BTreeSet<String>,
    assignees: BTreeSet<String>,
    comments: Vec<FakeComment>,
    events: Vec<(String, String, String)>,
    open: bool,
    pull: bool,
}

#[derive(Debug)]
pub(crate) struct IssueStore {
    issues: BTreeMap<u64, Issue>,
    roles: BTreeMap<String, String>,
    teams: BTreeSet<(String, String, String)>,
    factory: String,
    next_comment: u64,
    /// The search index has not caught up: search finds no issue.
    stale_search: bool,
}

impl Default for IssueStore {
    fn default() -> Self {
        Self {
            issues: BTreeMap::new(),
            roles: BTreeMap::new(),
            teams: BTreeSet::new(),
            factory: "millwright[bot]".to_owned(),
            next_comment: 1000,
            stale_search: false,
        }
    }
}

impl IssueStore {
    /// Makes search find nothing, as when GitHub's search index lags behind a label change.
    pub(crate) fn stale_search(&mut self) {
        self.stale_search = true;
    }

    /// The login of the factory identity.
    pub(crate) fn factory(&self) -> &str {
        &self.factory
    }

    /// True when issue `number` exists.
    pub(crate) fn has(&self, number: u64) -> bool {
        self.issues.contains_key(&number)
    }

    pub(crate) fn put_issue(&mut self, number: u64, title: &str, pull: bool) {
        self.issues.insert(
            number,
            Issue {
                title: title.to_owned(),
                open: true,
                pull,
                ..Issue::default()
            },
        );
    }

    /// `POST /issues`: a new open issue by the factory.
    pub(crate) fn create(&mut self, body: &Value) -> HttpResponse {
        let number = self.issues.keys().next_back().map_or(1, |last| last + 1);
        let text = |key: &str| {
            body.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        self.issues.insert(
            number,
            Issue {
                title: text("title"),
                body: text("body"),
                author: self.factory.clone(),
                open: true,
                ..Issue::default()
            },
        );
        reply(201, &self.issue_json(number))
    }

    fn edit(&mut self, number: u64, body: &Value) -> HttpResponse {
        if let Some(issue) = self.issues.get_mut(&number) {
            if let Some(title) = body.get("title").and_then(Value::as_str) {
                title.clone_into(&mut issue.title);
            }
            if let Some(text) = body.get("body").and_then(Value::as_str) {
                text.clone_into(&mut issue.body);
            }
            match body.get("state").and_then(Value::as_str) {
                Some("closed") => issue.open = false,
                Some("open") => issue.open = true,
                _ => {}
            }
        }
        reply(200, &self.issue_json(number))
    }

    pub(crate) fn body_of(&self, number: u64) -> Option<String> {
        self.issues.get(&number).map(|issue| issue.body.clone())
    }

    pub(crate) fn is_open(&self, number: u64) -> bool {
        self.issues.get(&number).is_some_and(|issue| issue.open)
    }

    pub(crate) fn numbered(&self, title: &str) -> Vec<u64> {
        self.issues
            .iter()
            .filter(|(_, issue)| issue.title == title)
            .map(|(number, _)| *number)
            .collect()
    }

    pub(crate) fn close(&mut self, number: u64) {
        if let Some(issue) = self.issues.get_mut(&number) {
            issue.open = false;
        }
    }

    pub(crate) fn labels(&self, number: u64) -> BTreeSet<String> {
        self.issues
            .get(&number)
            .map(|issue| issue.labels.clone())
            .unwrap_or_default()
    }

    pub(crate) fn put_label(&mut self, number: u64, label: &str) {
        if let Some(issue) = self.issues.get_mut(&number) {
            issue.labels.insert(label.to_owned());
        }
    }

    pub(crate) fn remove_label_of(&mut self, number: u64, label: &str) {
        if let Some(issue) = self.issues.get_mut(&number) {
            issue.labels.remove(label);
        }
    }

    pub(crate) fn assignees(&self, number: u64) -> BTreeSet<String> {
        self.issues
            .get(&number)
            .map(|issue| issue.assignees.clone())
            .unwrap_or_default()
    }

    pub(crate) fn put_role(&mut self, login: &str, role: &str) {
        self.roles.insert(login.to_owned(), role.to_owned());
    }

    pub(crate) fn put_team_member(&mut self, org: &str, team: &str, login: &str) {
        self.teams
            .insert((org.to_owned(), team.to_owned(), login.to_owned()));
    }

    pub(crate) fn membership(&self, rest: &str) -> HttpResponse {
        let parts: Vec<String> = rest.split('/').map(decode).collect();
        let [_, _, org, _, team, _, login] = parts.as_slice() else {
            return not_found();
        };
        if self
            .teams
            .contains(&(org.clone(), team.clone(), login.clone()))
        {
            reply(200, &json!({ "state": "active" }))
        } else {
            not_found()
        }
    }

    pub(crate) fn set_factory(&mut self, login: &str) {
        login.clone_into(&mut self.factory);
    }

    pub(crate) fn put_comment(
        &mut self,
        number: u64,
        author: &str,
        association: &str,
        body: &str,
    ) -> u64 {
        self.put_comment_at(number, author, association, body, DEFAULT_TIME)
    }

    pub(crate) fn put_comment_at(
        &mut self,
        number: u64,
        author: &str,
        association: &str,
        body: &str,
        created_at: &str,
    ) -> u64 {
        self.next_comment += 1;
        let id = self.next_comment;
        if let Some(issue) = self.issues.get_mut(&number) {
            issue.comments.push(FakeComment {
                id,
                author: author.to_owned(),
                association: association.to_owned(),
                body: body.to_owned(),
                created_at: created_at.to_owned(),
            });
        }
        id
    }

    pub(crate) fn put_label_event(&mut self, number: u64, actor: &str, label: &str) {
        self.put_label_event_at(number, actor, label, DEFAULT_TIME);
    }

    pub(crate) fn put_label_event_at(
        &mut self,
        number: u64,
        actor: &str,
        label: &str,
        created_at: &str,
    ) {
        if let Some(issue) = self.issues.get_mut(&number) {
            issue
                .events
                .push((actor.to_owned(), label.to_owned(), created_at.to_owned()));
        }
    }

    pub(crate) fn comments(&self, number: u64) -> Vec<FakeComment> {
        self.issues
            .get(&number)
            .map(|issue| issue.comments.clone())
            .unwrap_or_default()
    }

    pub(crate) fn route(
        &mut self,
        method: Method,
        rest: &str,
        query: &str,
        body: &Value,
    ) -> Option<HttpResponse> {
        if let Some(login) = rest
            .strip_prefix("/collaborators/")
            .and_then(|r| r.strip_suffix("/permission"))
        {
            return Some(self.permission(&decode(login)));
        }
        if rest == "/issues" && method == Method::Get {
            return Some(self.list(query));
        }
        let tail = rest.strip_prefix("/issues/")?;
        if let Some(id) = tail.strip_prefix("comments/") {
            return Some(self.edit_comment(method, id, body));
        }
        let (number, what) = tail.split_once('/').map_or((tail, ""), |(n, w)| (n, w));
        let number: u64 = number.parse().ok()?;
        if !self.issues.contains_key(&number) {
            return Some(not_found());
        }
        Some(match (method, what) {
            (Method::Get, "") => reply(200, &self.issue_json(number)),
            (Method::Patch, "") => self.edit(number, body),
            (Method::Get, "comments") => self.comments_page(number, query),
            (Method::Get, "events") => self.events_page(number, query),
            (Method::Post, "comments") => self.add_comment(number, body),
            (Method::Post, "labels") => self.add_labels(number, body),
            (Method::Post, "assignees") => self.add_assignees(number, body),
            (Method::Delete, other) if other.starts_with("labels/") => {
                self.remove_label(number, &decode(&other["labels/".len()..]))
            }
            _ => not_found(),
        })
    }

    fn permission(&self, login: &str) -> HttpResponse {
        let role = self.roles.get(login).map_or("none", String::as_str);
        let legacy = match role {
            "maintain" => "write",
            "triage" => "read",
            other => other,
        };
        reply(
            200,
            &json!({ "permission": legacy, "role_name": role, "user": { "login": login } }),
        )
    }

    fn issue_json(&self, number: u64) -> Value {
        let issue = &self.issues[&number];
        let mut value = json!({
            "number": number,
            "title": issue.title,
            "body": issue.body,
            "user": { "login": issue.author },
            "state": if issue.open { "open" } else { "closed" },
            "labels": issue.labels.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
            "assignees": issue.assignees.iter().map(|login| json!({ "login": login })).collect::<Vec<_>>(),
        });
        if issue.pull {
            value["pull_request"] = json!({ "url": "x" });
        }
        value
    }

    fn events_page(&self, number: u64, query: &str) -> HttpResponse {
        let items: Vec<Value> = self.issues[&number]
            .events
            .iter()
            .map(|(actor, label, at)| {
                json!({ "event": "labeled", "actor": { "login": actor }, "label": { "name": label }, "created_at": at })
            })
            .collect();
        reply(200, &Value::Array(page(&items, query)))
    }

    fn comments_page(&self, number: u64, query: &str) -> HttpResponse {
        let items: Vec<Value> = self.issues[&number]
            .comments
            .iter()
            .map(|comment| {
                json!({
                    "id": comment.id,
                    "body": comment.body,
                    "author_association": comment.association,
                    "created_at": comment.created_at,
                    "user": { "login": comment.author },
                })
            })
            .collect();
        reply(200, &Value::Array(page(&items, query)))
    }

    fn add_comment(&mut self, number: u64, body: &Value) -> HttpResponse {
        let text = body
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let factory = self.factory.clone();
        let id = self.put_comment(number, &factory, "MEMBER", &text);
        reply(201, &json!({ "id": id, "body": text }))
    }

    fn edit_comment(&mut self, method: Method, id: &str, body: &Value) -> HttpResponse {
        let Ok(id) = id.parse::<u64>() else {
            return not_found();
        };
        let factory = self.factory.clone();
        let found = self
            .issues
            .values_mut()
            .flat_map(|issue| issue.comments.iter_mut())
            .find(|c| c.id == id);
        let Some(found) = found else {
            return not_found();
        };
        if method != Method::Patch {
            return not_found();
        }
        if found.author != factory {
            return reply(
                403,
                &json!({ "message": "only the author may edit this comment" }),
            );
        }
        body.get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .clone_into(&mut found.body);
        reply(200, &json!({ "id": id, "body": found.body }))
    }

    fn add_labels(&mut self, number: u64, body: &Value) -> HttpResponse {
        let names = strings(body, "labels");
        let issue = self.issues.entry(number).or_default();
        issue.labels.extend(names);
        reply(
            200,
            &json!(
                issue
                    .labels
                    .iter()
                    .map(|name| json!({ "name": name }))
                    .collect::<Vec<_>>()
            ),
        )
    }

    fn remove_label(&mut self, number: u64, name: &str) -> HttpResponse {
        let issue = self.issues.entry(number).or_default();
        if issue.labels.remove(name) {
            reply(200, &json!([]))
        } else {
            reply(404, &json!({ "message": "Label does not exist" }))
        }
    }

    fn add_assignees(&mut self, number: u64, body: &Value) -> HttpResponse {
        let logins = strings(body, "assignees");
        let issue = self.issues.entry(number).or_default();
        issue.assignees.extend(logins);
        reply(201, &self.issue_json(number))
    }

    /// `GET /issues`: the issues and pull requests with every label in `labels`, read from the
    /// issues themselves rather than the search index.
    fn list(&self, query: &str) -> HttpResponse {
        let wanted: Vec<String> = raw_value(query, "labels")
            .map(|names| decode(&names).split(',').map(str::to_owned).collect())
            .unwrap_or_default();
        let state = raw_value(query, "state").unwrap_or_else(|| "open".to_owned());
        let items: Vec<Value> = self
            .issues
            .iter()
            .filter(|(_, issue)| match state.as_str() {
                "all" => true,
                "closed" => !issue.open,
                _ => issue.open,
            })
            .filter(|(_, issue)| wanted.iter().all(|label| issue.labels.contains(label)))
            .map(|(number, _)| self.issue_json(*number))
            .collect();
        reply(200, &Value::Array(page(&items, query)))
    }

    pub(crate) fn search(&self, query: &str) -> HttpResponse {
        if self.stale_search {
            return reply(200, &json!({ "total_count": 0, "items": [] }));
        }
        let q = raw_value(query, "q")
            .map(|text| decode(&text.replace('+', " ")))
            .unwrap_or_default();
        let wanted: BTreeSet<String> = q
            .split_once("label:\"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(names, _)| names.split(',').map(str::to_owned).collect())
            .unwrap_or_default();
        let open_only = q.split_whitespace().any(|word| word == "is:open");
        let title = q
            .split_once("in:title \"")
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(text, _)| text.to_owned());
        let items: Vec<Value> = self
            .issues
            .iter()
            .filter(|(_, issue)| !issue.pull && (issue.open || !open_only))
            .filter(|(_, issue)| match &title {
                Some(text) => issue.title.contains(text.as_str()),
                None => issue.labels.iter().any(|label| wanted.contains(label)),
            })
            .map(|(number, _)| self.issue_json(*number))
            .collect();
        reply(
            200,
            &json!({ "total_count": items.len(), "items": page(&items, query) }),
        )
    }
}

fn strings(body: &Value, key: &str) -> Vec<String> {
    body.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect()
}

fn raw_value(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")).map(str::to_owned))
}

fn page(items: &[Value], query: &str) -> Vec<Value> {
    let per: usize = raw_value(query, "per_page")
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let at: usize = raw_value(query, "page")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    items
        .iter()
        .skip(per * (at - 1))
        .take(per)
        .cloned()
        .collect()
}
