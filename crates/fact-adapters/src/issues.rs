//! The GitHub Issues project tool adapter, adapter id `github-issues`
//! (`docs/specs/0004-providers.md#github-issues-project-tool-adapter`).
//!
//! Tasks are issues. The stage marker is labels, the task record is one comment that the factory
//! identity wrote, handoffs are comments with a hidden marker, and an approval signal is a label.
//! Every call goes through the shared [`GitHubClient`], so retries and rate limits behave as they
//! do everywhere else.

mod drift;
mod names;
mod project;

pub use project::{DEFAULT_STATUS_FIELD, ProjectTarget};

use std::collections::{BTreeMap, BTreeSet};

use fact_run::comment::{self, Row, View};
use serde_json::{Value, json};

use crate::capability::{Capability, CapabilityLevel, CapabilitySet, ProviderKind};
use crate::github::{GitHubClient, GitHubError};
use crate::http::Method;
use crate::model::{
    Actor, Comment, Event, Handoff, HandoffRef, HookAction, Identity, Permission, ProviderError,
    RawEvent, RunCx, Stage, StageMarker, StageStatus, Task, TaskId, TaskRecord, TaskSummary, Trust,
};
use crate::provider::{ProjectToolProvider, Provider};
use names::{Names, encode};

pub use drift::{DRIFT_TITLE, DriftWrite};

/// The adapter id.
pub const ADAPTER: &str = "github-issues";
/// The label that starts the pipeline, unless the factory names another.
pub const DEFAULT_INTAKE_LABEL: &str = "factory";
/// The label prefix, unless the factory names another.
pub const DEFAULT_PREFIX: &str = "fact:";

const PER_PAGE: usize = 100;
/// The most pages that a list follows.
const MAX_PAGES: usize = 50;
/// Where the workflows that fact generates are, as GitHub reports the path of a run.
const FACT_WORKFLOWS: &str = ".github/workflows/fact-";
const HANDOFF_OPEN: &str = "<!-- fact:handoff ";

/// The capability table of this adapter. `status.set` needs a project: without
/// [`GitHubIssues::with_project`] a hook that sets a status is refused.
#[must_use]
pub fn capabilities() -> CapabilitySet {
    CapabilitySet::uniform(ProviderKind::ProjectTool, CapabilityLevel::Native)
}

/// The capability table in token-only mode: the job's own token cannot reach Projects, so
/// `status.set` is unsupported.
fn token_only_capabilities() -> CapabilitySet {
    let declared = Capability::for_kind(ProviderKind::ProjectTool).map(|capability| {
        let level = if capability == Capability::StatusSet {
            CapabilityLevel::Unsupported
        } else {
            CapabilityLevel::Native
        };
        (capability, level)
    });
    CapabilitySet::new(ProviderKind::ProjectTool, declared).unwrap_or_else(|_| {
        CapabilitySet::uniform(ProviderKind::ProjectTool, CapabilityLevel::Unsupported)
    })
}

/// What a task's state comment holds.
#[derive(Debug, Clone, PartialEq)]
pub enum RecordState {
    /// The factory wrote no record: the task is not in the factory.
    Missing,
    /// The record.
    Read(Box<TaskRecord>),
    /// The comment is there, and this fact cannot read it. The text says why.
    Unreadable(String),
}

/// Tasks as issues of one repository.
#[derive(Debug)]
pub struct GitHubIssues {
    client: GitHubClient,
    owner: String,
    repo: String,
    factory: String,
    names: Names,
    intake_label: String,
    flow: Vec<(String, String)>,
    capabilities: CapabilitySet,
    token_only: bool,
    run: Option<String>,
    project: Option<ProjectTarget>,
}

impl GitHubIssues {
    /// The issues of `owner/repo`, acting as the identity whose login is `factory`.
    #[must_use]
    pub fn new(client: GitHubClient, owner: &str, repo: &str, factory: &str) -> Self {
        Self {
            client,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            factory: factory.to_owned(),
            names: Names::new(DEFAULT_PREFIX),
            intake_label: DEFAULT_INTAKE_LABEL.to_owned(),
            flow: Vec::new(),
            capabilities: capabilities(),
            token_only: false,
            run: None,
            project: None,
        }
    }

    /// Use another label prefix, written as `project-tool.labels.prefix` is: `fact:`.
    #[must_use]
    pub fn with_prefix(mut self, prefix: &str) -> Self {
        self.names = Names::new(prefix);
        self
    }

    /// Use another intake label.
    #[must_use]
    pub fn with_intake_label(mut self, label: &str) -> Self {
        label.clone_into(&mut self.intake_label);
        self
    }

    /// The stages in flow order with what each does, for the table of the state comment.
    #[must_use]
    pub fn with_flow(mut self, flow: Vec<(String, String)>) -> Self {
        self.flow = flow;
        self
    }

    /// The project whose single-select field holds the status of a task, for `status.set`.
    #[must_use]
    pub fn with_project(mut self, project: ProjectTarget) -> Self {
        self.project = Some(project);
        self
    }

    /// Token-only mode: the factory's writes carry the login `github-actions[bot]`, which any
    /// workflow of the repository can use, so a record counts only when the run that wrote it
    /// was a run of an `fact-*` workflow.
    #[must_use]
    pub fn with_token_only(mut self) -> Self {
        self.token_only = true;
        self.capabilities = token_only_capabilities();
        self
    }

    /// The job runs with its own `GITHUB_TOKEN` as the run `run`. A label that this token adds
    /// starts no workflow, so a stage that should start is started with `workflow_dispatch`, and
    /// each record written is stamped with the run.
    #[must_use]
    pub fn with_actions_run(mut self, run: &str) -> Self {
        self.token_only = true;
        self.capabilities = token_only_capabilities();
        self.run = Some(run.to_owned());
        self
    }

    fn path(&self, rest: &str) -> String {
        format!("/repos/{}/{}{rest}", self.owner, self.repo)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, ProviderError> {
        let response = self
            .client
            .request(method, path, body.map(|value| value.to_string()))
            .await
            .map_err(|error| failure(&error, path))?;
        if response.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&response.body).map_err(|error| ProviderError::Failed {
            reason: format!("GitHub sent a body that is not JSON on {path}: {error}"),
        })
    }

    async fn pages(&self, path: &str, key: Option<&str>) -> Result<Vec<Value>, ProviderError> {
        let joiner = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let body = self
                .send(
                    Method::Get,
                    &format!("{path}{joiner}per_page={PER_PAGE}&page={page}"),
                    None,
                )
                .await?;
            let items = match key {
                Some(key) => body.get(key).cloned().unwrap_or(Value::Null),
                None => body,
            };
            let items = items.as_array().cloned().unwrap_or_default();
            let last = items.len() < PER_PAGE;
            all.extend(items);
            if last {
                break;
            }
        }
        Ok(all)
    }

    async fn issue(&self, id: &TaskId) -> Result<Value, ProviderError> {
        let issue = self
            .send(
                Method::Get,
                &self.path(&format!("/issues/{}", number(id)?)),
                None,
            )
            .await?;
        if issue.get("pull_request").is_some() {
            return Err(ProviderError::NotFound {
                what: format!("task {}", id.as_str()),
            });
        }
        Ok(issue)
    }

    async fn comments(&self, id: &TaskId) -> Result<Vec<Value>, ProviderError> {
        self.pages(
            &self.path(&format!("/issues/{}/comments", number(id)?)),
            None,
        )
        .await
    }

    /// The comments that people wrote on the task after `after` (a UTC time as GitHub prints it,
    /// `2026-12-03T09:30:00Z`), oldest first, as pairs of the author's login and the text. The
    /// factory's own comments are left out.
    ///
    /// # Errors
    ///
    /// The comments cannot be read.
    pub async fn comments_after(
        &self,
        id: &TaskId,
        after: &str,
    ) -> Result<Vec<(String, String)>, ProviderError> {
        let found = self.comments(id).await?;
        let text = |comment: &Value, key: &str| {
            comment
                .pointer(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Ok(found
            .iter()
            .filter(|comment| text(comment, "/created_at").as_str() > after)
            .map(|comment| (text(comment, "/user/login"), text(comment, "/body")))
            .filter(|(author, _)| !author.eq_ignore_ascii_case(&self.factory))
            .collect())
    }

    /// The labels that people put on the task after `after`, oldest first, as pairs of the login
    /// that put them and the label's name. The factory's own are left out.
    ///
    /// # Errors
    ///
    /// The events cannot be read.
    pub async fn labeled_after(
        &self,
        id: &TaskId,
        after: &str,
    ) -> Result<Vec<(String, String)>, ProviderError> {
        let found = self
            .pages(&self.path(&format!("/issues/{}/events", number(id)?)), None)
            .await?;
        let text = |event: &Value, key: &str| {
            event
                .pointer(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Ok(found
            .iter()
            .filter(|event| text(event, "/event") == "labeled")
            .filter(|event| text(event, "/created_at").as_str() > after)
            .map(|event| (text(event, "/actor/login"), text(event, "/label/name")))
            .filter(|(actor, _)| !actor.eq_ignore_ascii_case(&self.factory))
            .collect())
    }

    async fn add_labels(&self, id: &TaskId, labels: &[String]) -> Result<(), ProviderError> {
        if labels.is_empty() {
            return Ok(());
        }
        let path = self.path(&format!("/issues/{}/labels", number(id)?));
        self.send(Method::Post, &path, Some(json!({ "labels": labels })))
            .await?;
        Ok(())
    }

    async fn remove_label(&self, id: &TaskId, label: &str) -> Result<(), ProviderError> {
        let path = self.path(&format!("/issues/{}/labels/{}", number(id)?, encode(label)));
        match self.send(Method::Delete, &path, None).await {
            Ok(_) | Err(ProviderError::NotFound { .. }) => Ok(()),
            Err(other) => Err(other),
        }
    }

    /// Start the job of a stage again. With an app, or a person's credential, that is done by
    /// removing its stage label and putting it back, because the job starts on the `labeled`
    /// event. A job's own token starts nothing that way, so it dispatches the workflow. Needs
    /// `stage_marker`.
    pub async fn retrigger(&self, cx: &RunCx, id: &TaskId) -> Result<(), ProviderError> {
        self.require(Capability::StageMarker)?;
        factory_only(cx, "the stage marker")?;
        let have = label_names(&self.issue(id).await?);
        let Some(shown) = self.names.marker(&have) else {
            return Ok(());
        };
        if self.run.is_some() {
            return self.dispatch(&shown, id).await;
        }
        let stage = self.names.wanted(&shown).pop().unwrap_or_default();
        self.remove_label(id, &stage).await?;
        self.add_labels(id, &[stage]).await
    }

    /// Start the workflow of the stage in `marker` for the task, with `workflow_dispatch`. A
    /// queued task has no workflow yet, and a closed one has no stage.
    async fn dispatch(&self, marker: &StageMarker, id: &TaskId) -> Result<(), ProviderError> {
        if matches!(marker.status, StageStatus::Queued | StageStatus::Closed) {
            return Ok(());
        }
        let stage = marker.stage.as_str();
        let clean = !stage.is_empty()
            && stage
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !clean {
            return Err(ProviderError::Refused {
                reason: "a stage is named with letters, digits, - and _".to_owned(),
            });
        }
        let repository = self.send(Method::Get, &self.path(""), None).await?;
        let branch = repository
            .get("default_branch")
            .and_then(Value::as_str)
            .unwrap_or("main");
        let path = self.path(&format!(
            "/actions/workflows/fact-stage-{stage}.yml/dispatches"
        ));
        let body = json!({ "ref": branch, "inputs": { "item": number(id)?.to_string() } });
        self.send(Method::Post, &path, Some(body)).await?;
        Ok(())
    }

    /// The target repository names that a task's `repo:` labels give, in the factory repository
    /// layout. A task with exactly one has chosen its target.
    ///
    /// # Errors
    ///
    /// The provider error when the issue cannot be read.
    pub async fn target_labels(&self, id: &TaskId) -> Result<Vec<String>, ProviderError> {
        Ok(label_names(&self.issue(id).await?)
            .iter()
            .filter_map(|label| self.names.target_of(label))
            .collect())
    }

    /// The target repository name that a `repo:` label names, or `None` for any other label.
    #[must_use]
    pub fn target_of_label(&self, label: &str) -> Option<String> {
        self.names.target_of(label)
    }

    /// Whether a label is one that the stage marker owns.
    #[must_use]
    pub fn owns_label(&self, label: &str) -> bool {
        self.names.owns(label)
    }

    /// The stage that a stage label names, or `None` for any other label.
    #[must_use]
    pub fn stage_of_label(&self, label: &str) -> Option<String> {
        self.names.stage_of(label)
    }

    /// Post a plain comment as the factory identity. It is never read back as a record or a
    /// handoff.
    pub async fn reply(&self, cx: &RunCx, id: &TaskId, text: &str) -> Result<(), ProviderError> {
        factory_only(cx, "a comment")?;
        let path = self.path(&format!("/issues/{}/comments", number(id)?));
        self.send(Method::Post, &path, Some(json!({ "body": text })))
            .await?;
        Ok(())
    }

    /// Whether `login` is one of `approvers`: a login, `@login`, or a team `@org/team` that
    /// the person is an active member of. A team that cannot be read is not matched, so a
    /// failed lookup never lets someone approve.
    pub async fn is_listed(&self, login: &str, approvers: &[String]) -> bool {
        if approvers.is_empty() {
            return true;
        }
        for entry in approvers {
            let entry = entry.trim_start_matches('@');
            match entry.split_once('/') {
                None if entry.eq_ignore_ascii_case(login) => return true,
                Some((org, team)) => {
                    let path = format!(
                        "/orgs/{}/teams/{}/memberships/{}",
                        encode(org),
                        encode(team),
                        encode(login)
                    );
                    let answer = self.send(Method::Get, &path, None).await;
                    if answer.is_ok_and(|body| {
                        body.get("state").and_then(Value::as_str) == Some("active")
                    }) {
                        return true;
                    }
                }
                None => {}
            }
        }
        false
    }

    /// The tasks whose issue changed on or after `since` (`YYYY-MM-DD`) and that are done. They
    /// are not in flight, but a person may still want to see what the factory finished lately.
    pub async fn finished(
        &self,
        _cx: &RunCx,
        since: &str,
    ) -> Result<Vec<TaskSummary>, ProviderError> {
        self.require(Capability::StageMarker)?;
        let done = self.names.done_label();
        self.found(&format!("updated:>={since}"), &[done]).await
    }

    async fn found(
        &self,
        qualifier: &str,
        labels: &[String],
    ) -> Result<Vec<TaskSummary>, ProviderError> {
        let query = format!(
            "repo:{}/{} is:issue {qualifier} label:\"{}\"",
            self.owner,
            self.repo,
            labels.join(",")
        );
        let items = self
            .pages(
                &format!("/search/issues?q={}", encode(&query)),
                Some("items"),
            )
            .await?;
        let mut found = Vec::new();
        for item in items {
            let (Some(n), Some(marker)) = (
                item.get("number").and_then(Value::as_u64),
                self.names.marker(&label_names(&item)),
            ) else {
                continue;
            };
            found.push(TaskSummary {
                id: TaskId::new(n.to_string()),
                stage: marker,
            });
        }
        found.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(found)
    }

    /// The login of the person whose credential the client carries (`GET /user`). A GitHub App
    /// installation token has no user, so this fails for it.
    pub async fn viewer(&self, _cx: &RunCx) -> Result<Actor, ProviderError> {
        let who = self
            .client
            .authenticated_user()
            .await
            .map_err(|error| failure(&error, "/user"))?;
        Ok(Actor::new(who.login))
    }

    /// The record of a task, or why it cannot be read. A record in a format this fact does not
    /// read is a fact about that task and not a failure of the call, so a list of tasks can show
    /// it and go on.
    pub async fn record_state(
        &self,
        _cx: &RunCx,
        id: &TaskId,
    ) -> Result<RecordState, ProviderError> {
        self.require(Capability::TaskRecord)?;
        Ok(match self.state_comment(id).await? {
            None | Some((_, Ok(None))) => RecordState::Missing,
            Some((_, Ok(Some(record)))) => RecordState::Read(Box::new(record)),
            Some((_, Err(error))) => RecordState::Unreadable(error.to_string()),
        })
    }

    fn is_factory(&self, comment: &Value) -> bool {
        comment.pointer("/user/login").and_then(Value::as_str) == Some(self.factory.as_str())
    }

    async fn state_comment(
        &self,
        id: &TaskId,
    ) -> Result<Option<(u64, Result<Option<TaskRecord>, comment::ParseError>)>, ProviderError> {
        for found in self.comments(id).await? {
            if !self.is_factory(&found) {
                continue;
            }
            let body = found
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let parsed = comment::parse(body);
            if matches!(parsed, Ok(None)) {
                continue;
            }
            if self.token_only
                && let Ok(Some(record)) = &parsed
                && !self.written_by_mw_run(record).await?
            {
                continue;
            }
            return Ok(Some((
                found.get("id").and_then(Value::as_u64).unwrap_or_default(),
                parsed,
            )));
        }
        Ok(None)
    }

    /// Whether the run that wrote `record` was a run of a workflow that fact generated.
    async fn written_by_mw_run(&self, record: &TaskRecord) -> Result<bool, ProviderError> {
        let Some(run) = record
            .written_by_run
            .as_deref()
            .filter(|run| !run.is_empty() && run.bytes().all(|b| b.is_ascii_digit()))
        else {
            return Ok(false);
        };
        match self
            .send(
                Method::Get,
                &self.path(&format!("/actions/runs/{run}")),
                None,
            )
            .await
        {
            Ok(found) => Ok(found
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| path.starts_with(FACT_WORKFLOWS))),
            Err(ProviderError::NotFound { .. }) => Ok(false),
            Err(other) => Err(other),
        }
    }

    fn view_rows<'a>(&'a self, record: &'a TaskRecord) -> Vec<Row<'a>> {
        if self.flow.is_empty() {
            let mut ids: Vec<&str> = record.stages.keys().map(String::as_str).collect();
            if !ids.contains(&record.stage.as_str()) {
                ids.push(&record.stage);
            }
            return ids
                .into_iter()
                .map(|id| Row {
                    id,
                    description: "",
                })
                .collect();
        }
        self.flow
            .iter()
            .map(|(id, description)| Row { id, description })
            .collect()
    }
}

fn failure(error: &GitHubError, path: &str) -> ProviderError {
    if error.status() == Some(404) {
        return ProviderError::NotFound {
            what: path.to_owned(),
        };
    }
    ProviderError::Failed {
        reason: error.to_string(),
    }
}

fn number(id: &TaskId) -> Result<u64, ProviderError> {
    id.as_str()
        .trim_start_matches('#')
        .parse()
        .map_err(|_| ProviderError::NotFound {
            what: format!("task {}", id.as_str()),
        })
}

fn label_names(issue: &Value) -> BTreeSet<String> {
    issue
        .get("labels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|label| label.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn factory_only(cx: &RunCx, what: &str) -> Result<(), ProviderError> {
    match cx.identity {
        Identity::Factory => Ok(()),
        Identity::Other(_) => Err(ProviderError::Refused {
            reason: format!("only the factory identity may write {what}"),
        }),
    }
}

fn role_of(answer: &Value) -> Permission {
    let named = answer.get("role_name").and_then(Value::as_str);
    match named.or_else(|| answer.get("permission").and_then(Value::as_str)) {
        Some("admin") => Permission::Admin,
        Some("maintain") => Permission::Maintain,
        Some("write" | "push") => Permission::Write,
        Some("read" | "triage" | "pull") => Permission::Read,
        _ => Permission::None,
    }
}

fn handoff_marker(handoff: &Handoff) -> Result<String, ProviderError> {
    let clean = |text: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if !clean(handoff.stage.as_str()) {
        return Err(ProviderError::Refused {
            reason: "a handoff names its stage with letters, digits, - and _".to_owned(),
        });
    }
    Ok(format!(
        "{HANDOFF_OPEN}stage={} attempt={} -->",
        handoff.stage.as_str(),
        handoff.attempt
    ))
}

fn parse_handoff(body: &str) -> Option<Handoff> {
    let rest = body.strip_prefix(HANDOFF_OPEN)?;
    let (head, text) = rest.split_once("-->")?;
    let mut stage = None;
    let mut attempt = None;
    for part in head.split_whitespace() {
        match part.split_once('=') {
            Some(("stage", value)) => stage = Some(value.to_owned()),
            Some(("attempt", value)) => attempt = value.parse().ok(),
            _ => {}
        }
    }
    Some(Handoff {
        stage: Stage::new(stage?),
        attempt: attempt?,
        body: text.strip_prefix('\n').unwrap_or(text).to_owned(),
    })
}

impl Provider for GitHubIssues {
    fn id(&self) -> &str {
        ADAPTER
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::ProjectTool
    }

    fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
}

impl ProjectToolProvider for GitHubIssues {
    async fn task(&self, _cx: &RunCx, id: &TaskId) -> Result<Task, ProviderError> {
        let issue = self.issue(id).await?;
        let labels = label_names(&issue);
        let assignees = issue
            .get("assignees")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|who| who.get("login").and_then(Value::as_str).map(Actor::new))
            .collect();
        Ok(Task {
            id: id.clone(),
            title: issue
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            stage: self.names.marker(&labels),
            labels,
            status: self.project_status(id).await,
            assignees,
        })
    }

    async fn set_stage(
        &self,
        cx: &RunCx,
        id: &TaskId,
        marker: &StageMarker,
    ) -> Result<(), ProviderError> {
        self.require(Capability::StageMarker)?;
        factory_only(cx, "the stage marker")?;
        let have = label_names(&self.issue(id).await?);
        let wanted = self.names.wanted(marker);
        for stale in have
            .iter()
            .filter(|label| self.names.owns(label) && !wanted.contains(label))
        {
            self.remove_label(id, stale).await?;
        }
        let missing: Vec<String> = wanted
            .iter()
            .filter(|label| !have.contains(*label))
            .cloned()
            .collect();
        let starts_job = missing
            .iter()
            .any(|label| self.names.stage_of(label).is_some());
        for label in missing {
            self.add_labels(id, &[label]).await?;
        }
        if starts_job && self.run.is_some() {
            self.dispatch(marker, id).await?;
        }
        Ok(())
    }

    /// Lists the issues by each marker label rather than through search, because GitHub's search
    /// index can lag a label change by minutes and a task that was just queued would be missed.
    async fn in_flight(&self, _cx: &RunCx) -> Result<Vec<TaskSummary>, ProviderError> {
        self.require(Capability::StageMarker)?;
        let mut found = BTreeMap::new();
        for label in self.names.search_labels() {
            let path = self.path(&format!("/issues?state=open&labels={}", encode(&label)));
            for item in self.pages(&path, None).await? {
                if item.get("pull_request").is_some() {
                    continue;
                }
                let (Some(n), Some(marker)) = (
                    item.get("number").and_then(Value::as_u64),
                    self.names.marker(&label_names(&item)),
                ) else {
                    continue;
                };
                found.insert(n.to_string(), marker);
            }
        }
        Ok(found
            .into_iter()
            .map(|(id, stage)| TaskSummary {
                id: TaskId::new(id),
                stage,
            })
            .collect())
    }

    async fn post_handoff(
        &self,
        cx: &RunCx,
        id: &TaskId,
        handoff: &Handoff,
    ) -> Result<HandoffRef, ProviderError> {
        self.require(Capability::Handoff)?;
        factory_only(cx, "a handoff")?;
        let body = format!("{}\n{}", handoff_marker(handoff)?, handoff.body);
        let path = self.path(&format!("/issues/{}/comments", number(id)?));
        let made = self
            .send(Method::Post, &path, Some(json!({ "body": body })))
            .await?;
        let reference = made.get("id").and_then(Value::as_u64).unwrap_or_default();
        Ok(HandoffRef::new(reference.to_string()))
    }

    async fn handoffs(&self, _cx: &RunCx, id: &TaskId) -> Result<Vec<Handoff>, ProviderError> {
        self.require(Capability::Handoff)?;
        Ok(self
            .comments(id)
            .await?
            .iter()
            .filter(|found| self.is_factory(found))
            .filter_map(|found| parse_handoff(found.get("body")?.as_str()?))
            .collect())
    }

    async fn record(&self, _cx: &RunCx, id: &TaskId) -> Result<Option<TaskRecord>, ProviderError> {
        self.require(Capability::TaskRecord)?;
        match self.state_comment(id).await? {
            None => Ok(None),
            Some((_, Ok(record))) => Ok(record),
            Some((_, Err(error))) => Err(ProviderError::Failed {
                reason: error.to_string(),
            }),
        }
    }

    async fn write_record(
        &self,
        cx: &RunCx,
        id: &TaskId,
        record: &TaskRecord,
    ) -> Result<(), ProviderError> {
        self.require(Capability::TaskRecord)?;
        factory_only(cx, "the task record")?;
        let stamped;
        let record = if self.token_only && self.run.is_some() {
            let mut copy = record.clone();
            copy.written_by_run.clone_from(&self.run);
            stamped = copy;
            &stamped
        } else {
            record
        };
        let rows = self.view_rows(record);
        let description = self
            .flow
            .iter()
            .find(|(stage, _)| *stage == record.stage)
            .map_or("", |(_, d)| d.as_str());
        let body = comment::render(
            record,
            &View {
                rows: &rows,
                description,
                intent: "",
            },
        );
        if let Some((existing, _)) = self.state_comment(id).await? {
            let path = self.path(&format!("/issues/comments/{existing}"));
            self.send(Method::Patch, &path, Some(json!({ "body": body })))
                .await?;
        } else {
            let path = self.path(&format!("/issues/{}/comments", number(id)?));
            self.send(Method::Post, &path, Some(json!({ "body": body })))
                .await?;
        }
        Ok(())
    }

    async fn permission(&self, _cx: &RunCx, actor: &Actor) -> Result<Permission, ProviderError> {
        self.require(Capability::IntakePermission)?;
        let path = self.path(&format!(
            "/collaborators/{}/permission",
            encode(actor.as_str())
        ));
        match self.send(Method::Get, &path, None).await {
            Ok(answer) => Ok(role_of(&answer)),
            Err(ProviderError::NotFound { .. }) => Ok(Permission::None),
            Err(other) => Err(other),
        }
    }

    async fn comment_trust(&self, cx: &RunCx, comment: &Comment) -> Result<Trust, ProviderError> {
        self.require(Capability::CommentFilter)?;
        if self.require(Capability::IntakePermission).is_err() {
            return Ok(Trust::Untrusted);
        }
        let permission = self.permission(cx, &comment.author).await?;
        Ok(if permission >= Permission::Write {
            Trust::Trusted
        } else {
            Trust::Untrusted
        })
    }

    async fn signal(&self, cx: &RunCx, id: &TaskId, name: &str) -> Result<(), ProviderError> {
        self.require(Capability::ApprovalSignal)?;
        factory_only(cx, "an approval signal")?;
        self.add_labels(id, &[name.to_owned()]).await
    }

    async fn signalled(&self, _cx: &RunCx, id: &TaskId, name: &str) -> Result<bool, ProviderError> {
        self.require(Capability::ApprovalSignal)?;
        Ok(label_names(&self.issue(id).await?).contains(name))
    }

    async fn hook(
        &self,
        cx: &RunCx,
        id: &TaskId,
        action: &HookAction,
    ) -> Result<(), ProviderError> {
        self.require(action.capability())?;
        factory_only(cx, "a hook action")?;
        match action {
            HookAction::AddLabels(labels) => self.add_labels(id, labels).await,
            HookAction::Assign(people) => {
                let path = self.path(&format!("/issues/{}/assignees", number(id)?));
                let logins: Vec<&str> = people.iter().map(Actor::as_str).collect();
                self.send(Method::Post, &path, Some(json!({ "assignees": logins })))
                    .await?;
                Ok(())
            }
            HookAction::SetStatus(status) => self.set_project_status(id, status).await,
        }
    }

    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.require(Capability::Intake)?;
        let field = |name: &str| raw.fields.get(name).map(String::as_str);
        let intake = raw.name == "issues"
            && field("action") == Some("labeled")
            && field("label") == Some(self.intake_label.as_str());
        Ok(match (intake, field("number"), field("sender")) {
            (true, Some(task), Some(sender)) => Some(Event::Intake {
                task: TaskId::new(task),
                by: Actor::new(sender),
            }),
            _ => None,
        })
    }
}

impl crate::outputs::Comments for GitHubIssues {
    async fn comment(&self, cx: &RunCx, id: &TaskId, text: &str) -> Result<(), ProviderError> {
        self.reply(cx, id, text).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handoff_marker_round_trips() {
        let handoff = Handoff {
            stage: Stage::new("planner"),
            attempt: 2,
            body: "line one\nline two".to_owned(),
        };
        let text = format!(
            "{}\n{}",
            handoff_marker(&handoff).expect("clean"),
            handoff.body
        );
        assert_eq!(parse_handoff(&text), Some(handoff));
    }

    #[test]
    fn a_handoff_stage_cannot_break_out_of_the_marker() {
        let bad = Handoff {
            stage: Stage::new("a --> <b>"),
            attempt: 1,
            body: String::new(),
        };
        assert!(matches!(
            handoff_marker(&bad),
            Err(ProviderError::Refused { .. })
        ));
    }

    #[test]
    fn text_that_is_not_a_handoff_is_not_read_as_one() {
        assert_eq!(parse_handoff("hello"), None);
        assert_eq!(
            parse_handoff("<!-- fact:handoff stage=x -->\nno attempt"),
            None
        );
    }

    #[test]
    fn roles_read_from_the_most_exact_field() {
        assert_eq!(
            role_of(&json!({ "permission": "write", "role_name": "maintain" })),
            Permission::Maintain
        );
        assert_eq!(
            role_of(&json!({ "permission": "write" })),
            Permission::Write
        );
        assert_eq!(
            role_of(&json!({ "permission": "read", "role_name": "triage" })),
            Permission::Read
        );
        assert_eq!(role_of(&json!({ "permission": "none" })), Permission::None);
        assert_eq!(role_of(&json!({})), Permission::None);
    }

    #[test]
    fn task_ids_are_issue_numbers() {
        assert_eq!(number(&TaskId::new("42")).ok(), Some(42));
        assert_eq!(number(&TaskId::new("#7")).ok(), Some(7));
        assert!(number(&TaskId::new("../x")).is_err());
    }

    #[test]
    fn the_table_declares_everything_native_and_token_only_mode_no_status_set() {
        let table = capabilities();
        assert_eq!(table.level(Capability::StatusSet), CapabilityLevel::Native);
        assert_eq!(
            token_only_capabilities().level(Capability::StatusSet),
            CapabilityLevel::Unsupported
        );
        assert_eq!(table.level(Capability::TaskRecord), CapabilityLevel::Native);
        assert_eq!(table.level(Capability::Handoff), CapabilityLevel::Native);
    }
}
