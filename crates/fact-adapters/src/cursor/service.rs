//! Direct Grok Build / Cursor `AutomationsService` Connect Unary JSON RPC client.
//!
//! Wire schema matches `aiserver.v1.AutomationsService` from
//! `cursor/terraform-provider-cursor` v0.8.0 (Apache-2.0):
//! - `POST /aiserver.v1.AutomationsService/CreateAutomation`
//! - `POST /aiserver.v1.AutomationsService/GetAutomation`
//! - `POST /aiserver.v1.AutomationsService/UpdateAutomation`
//! - `POST /aiserver.v1.AutomationsService/DeleteAutomation`

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::auth::DEFAULT_CURSOR_API_URL;
use super::automation::prompt_digest;
use crate::http::{HttpRequest, HttpTransport, Method, TransportError};
use crate::plan::Address;
use crate::secret::{SecretString, scrub_secrets};

/// Resource kind for Cursor automations in `fact` plans and inventory.
pub const AUTOMATION_KIND: &str = "automation";

/// Scope for team-owned automations running as the team service account.
pub const AUTOMATION_SCOPE_TEAM: &str = "AUTOMATION_SCOPE_TEAM";

const CREATE_PROCEDURE: &str = "/aiserver.v1.AutomationsService/CreateAutomation";
const GET_PROCEDURE: &str = "/aiserver.v1.AutomationsService/GetAutomation";
const UPDATE_PROCEDURE: &str = "/aiserver.v1.AutomationsService/UpdateAutomation";
const DELETE_PROCEDURE: &str = "/aiserver.v1.AutomationsService/DeleteAutomation";

/// Resource address for one stage's Cursor automation: `cursor.automation.<stage>`.
#[must_use]
pub fn automation_address(stage: &str) -> Address {
    Address::new(super::ADAPTER, AUTOMATION_KIND, stage)
}

/// A Connect RPC error from `AutomationsService`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Cursor AutomationsService {status} ({code}): {message}")]
pub struct ConnectError {
    /// HTTP status code, or `0` on transport failure.
    pub status: u16,
    /// Connect error code (for example `not_found`, `unauthenticated`, `permission_denied`).
    pub code: String,
    /// Redacted error message.
    pub message: String,
}

impl ConnectError {
    /// Returns `true` when the remote automation does not exist.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.status == 404 || self.code == "not_found"
    }

    /// Returns `true` when the bearer token was rejected or expired.
    #[must_use]
    pub fn is_unauthenticated(&self) -> bool {
        self.status == 401 || self.code == "unauthenticated"
    }
}

/// Empty JSON object `{}` used for protobuf messages with no fields (such as `GitPrAction` and
/// `ResolveReviewThreadsAction`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmptyObject {}

/// Pull request action for [`GitPullRequestEvent`] (`aiserver.v1.GitPullRequestAction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitPullRequestAction {
    /// Unspecified (server default legacy opened/pushed behavior).
    #[serde(rename = "GIT_PULL_REQUEST_ACTION_UNSPECIFIED")]
    Unspecified,
    /// Non-draft PR opened or marked ready for review.
    #[serde(rename = "GIT_PULL_REQUEST_ACTION_OPENED")]
    Opened,
    /// New commits pushed to PR (`synchronize`).
    #[serde(rename = "GIT_PULL_REQUEST_ACTION_PUSHED")]
    Pushed,
    /// PR merged.
    #[serde(rename = "GIT_PULL_REQUEST_ACTION_MERGED")]
    Merged,
    /// Top-level comment added to PR.
    #[serde(rename = "GIT_PULL_REQUEST_ACTION_COMMENTED")]
    Commented,
    /// Draft PR opened (non-draft PRs excluded).
    #[serde(rename = "GIT_PULL_REQUEST_ACTION_DRAFT_OPENED")]
    DraftOpened,
    /// PR closed without merging.
    #[serde(rename = "GIT_PULL_REQUEST_ACTION_CLOSED")]
    Closed,
}

impl GitPullRequestAction {
    const fn short_name(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::Opened => "opened",
            Self::Pushed => "pushed",
            Self::Merged => "merged",
            Self::Commented => "commented",
            Self::DraftOpened => "draft_opened",
            Self::Closed => "closed",
        }
    }
}

/// Unified GitHub label trigger for issues and pull requests (`aiserver.v1.GitLabelEvent`).
#[expect(
    clippy::struct_excessive_bools,
    reason = "matches upstream aiserver.v1.GitLabelEvent protobuf wire schema"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLabelEvent {
    /// Target repositories as `owner/name`.
    #[serde(default)]
    pub repos: Vec<String>,
    /// Label name that triggers the automation (case-insensitive on the server).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label_name: String,
    /// Fire when the label is added.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_added: bool,
    /// Fire when the label is removed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_removed: bool,
    /// Watch pull request label events.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pull_requests: bool,
    /// Watch issue label events.
    #[serde(default, skip_serializing_if = "is_false")]
    pub issues: bool,
}

/// Pull request lifecycle and top-level comment trigger (`aiserver.v1.GitPullRequestEvent`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPullRequestEvent {
    /// Target repositories as `owner/name`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// If `true`, do not trigger on draft pull requests.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore_draft_prs: bool,
    /// Which PR action triggers this automation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_action: Option<GitPullRequestAction>,
    /// Optional allowlist of commenter usernames (only used when `pr_action` is `Commented`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commenter_allowlist: Vec<String>,
    /// Optional case-insensitive filter on the comment body (only used when `pr_action` is `Commented`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment_contains: String,
    /// If `true`, `comment_contains` is treated as a case-insensitive regex.
    #[serde(default, skip_serializing_if = "is_false")]
    pub comment_contains_is_regex: bool,
}

/// Inline pull request diff review comment trigger (`aiserver.v1.GitPullRequestReviewCommentEvent`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPullRequestReviewCommentEvent {
    /// Target repositories as `owner/name`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Optional allowlist of commenter usernames.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commenter_allowlist: Vec<String>,
    /// Optional case-insensitive filter on the comment body.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment_contains: String,
    /// If `true`, `comment_contains` is treated as a case-insensitive regex.
    #[serde(default, skip_serializing_if = "is_false")]
    pub comment_contains_is_regex: bool,
}

/// Submitted pull request review trigger (`aiserver.v1.GitPullRequestReviewEvent`, GitHub only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPullRequestReviewEvent {
    /// Target repositories as `owner/name`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
    /// Fire when a review is submitted with state `APPROVED`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_approved: bool,
    /// Fire when a review is submitted with state `CHANGES_REQUESTED`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_changes_requested: bool,
    /// Fire when a review is submitted with state `COMMENTED`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub on_commented: bool,
}

/// Git trigger wrapper (`aiserver.v1.GitTrigger`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitTrigger {
    /// Issue/PR label change event (`oneof event` -> `label`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<GitLabelEvent>,
    /// Pull request lifecycle/comment event (`oneof event` -> `pullRequest`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<GitPullRequestEvent>,
    /// Inline PR diff review comment event (`oneof event` -> `pullRequestReviewComment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request_review_comment: Option<GitPullRequestReviewCommentEvent>,
    /// Submitted PR review event (`oneof event` -> `pullRequestReview`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request_review: Option<GitPullRequestReviewEvent>,
    /// Optional allowlist of git usernames permitted to trigger.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_allowlist: Vec<String>,
}

impl GitTrigger {
    /// Trigger when `label_name` is added to an issue in `repo`.
    #[must_use]
    pub fn issue_label_added(repo: impl Into<String>, label_name: impl Into<String>) -> Self {
        Self {
            label: Some(GitLabelEvent {
                repos: vec![repo.into()],
                label_name: label_name.into(),
                on_added: true,
                on_removed: false,
                pull_requests: false,
                issues: true,
            }),
            ..Self::default()
        }
    }

    /// Trigger when a top-level comment is added to a pull request in `repo`.
    #[must_use]
    pub fn pr_commented(repo: impl Into<String>, ignore_draft_prs: bool) -> Self {
        Self {
            pull_request: Some(GitPullRequestEvent {
                repos: vec![repo.into()],
                ignore_draft_prs,
                pr_action: Some(GitPullRequestAction::Commented),
                ..GitPullRequestEvent::default()
            }),
            ..Self::default()
        }
    }

    /// Trigger when an inline diff review comment is added to a pull request in `repo`.
    #[must_use]
    pub fn pr_review_comment(repo: impl Into<String>) -> Self {
        Self {
            pull_request_review_comment: Some(GitPullRequestReviewCommentEvent {
                repos: vec![repo.into()],
                ..GitPullRequestReviewCommentEvent::default()
            }),
            ..Self::default()
        }
    }

    /// Trigger when a pull request review is submitted in `repo`.
    #[must_use]
    pub fn pr_review_submitted(
        repo: impl Into<String>,
        on_approved: bool,
        on_changes_requested: bool,
        on_commented: bool,
    ) -> Self {
        Self {
            pull_request_review: Some(GitPullRequestReviewEvent {
                repos: vec![repo.into()],
                on_approved,
                on_changes_requested,
                on_commented,
            }),
            ..Self::default()
        }
    }

    fn first_repo(&self) -> Option<&str> {
        self.label
            .as_ref()
            .and_then(|e| e.repos.first())
            .or_else(|| self.pull_request.as_ref().and_then(|e| e.repos.first()))
            .or_else(|| {
                self.pull_request_review_comment
                    .as_ref()
                    .and_then(|e| e.repos.first())
            })
            .or_else(|| {
                self.pull_request_review
                    .as_ref()
                    .and_then(|e| e.repos.first())
            })
            .map(String::as_str)
    }

    fn canonical_summary(&self) -> Option<String> {
        let mut base = if let Some(label) = &self.label {
            let mut flags = Vec::new();
            if label.issues {
                flags.push("issues");
            }
            if label.pull_requests {
                flags.push("prs");
            }
            if label.on_added {
                flags.push("added");
            }
            if label.on_removed {
                flags.push("removed");
            }
            format!(
                "label:{}({};{})",
                label.label_name,
                label.repos.join("+"),
                flags.join(",")
            )
        } else if let Some(pr) = &self.pull_request {
            let action = pr
                .pr_action
                .map_or("default", GitPullRequestAction::short_name);
            let mut parts = vec![pr.repos.join("+")];
            if pr.ignore_draft_prs {
                parts.push("ignore_draft=true".to_owned());
            }
            if !pr.commenter_allowlist.is_empty() {
                parts.push(format!("commenters={}", pr.commenter_allowlist.join("+")));
            }
            if !pr.comment_contains.is_empty() {
                parts.push(format!("contains={}", pr.comment_contains));
                if pr.comment_contains_is_regex {
                    parts.push("regex=true".to_owned());
                }
            }
            format!("pr:{action}({})", parts.join(";"))
        } else if let Some(rc) = &self.pull_request_review_comment {
            let mut parts = vec![rc.repos.join("+")];
            if !rc.commenter_allowlist.is_empty() {
                parts.push(format!("commenters={}", rc.commenter_allowlist.join("+")));
            }
            if !rc.comment_contains.is_empty() {
                parts.push(format!("contains={}", rc.comment_contains));
                if rc.comment_contains_is_regex {
                    parts.push("regex=true".to_owned());
                }
            }
            format!("pr_review_comment({})", parts.join(";"))
        } else if let Some(review) = &self.pull_request_review {
            let mut states = Vec::new();
            if review.on_approved {
                states.push("approved");
            }
            if review.on_changes_requested {
                states.push("changes_requested");
            }
            if review.on_commented {
                states.push("commented");
            }
            format!("pr_review({};{})", review.repos.join("+"), states.join(","))
        } else {
            return None;
        };

        if !self.user_allowlist.is_empty() {
            let _ = write!(base, "[users={}]", self.user_allowlist.join("+"));
        }
        Some(base)
    }
}

/// Automation trigger (`aiserver.v1.Trigger`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trigger {
    /// Git trigger (`oneof trigger` -> `git`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitTrigger>,
}

/// Action enabling pull request comments and reviews (`aiserver.v1.PrCommentAction`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrCommentAction {
    /// Allow inline review comments.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_inline_comments: bool,
    /// Allow resolving stale review threads.
    #[serde(default, skip_serializing_if = "is_false")]
    pub resolve_stale_threads: bool,
    /// Allow approving pull requests.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_approve: bool,
}

/// Automation action (`aiserver.v1.Action`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Action {
    /// Allow creating a pull request (`oneof action` -> `gitPr`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_pr: Option<EmptyObject>,
    /// Allow commenting/reviewing on a pull request (`oneof action` -> `prComment`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_comment: Option<PrCommentAction>,
    /// Allow resolving pull request review threads (`oneof action` -> `resolveReviewThreads`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolve_review_threads: Option<EmptyObject>,
}

impl Action {
    /// Action enabling pull request creation.
    #[must_use]
    pub const fn git_pr() -> Self {
        Self {
            git_pr: Some(EmptyObject {}),
            pr_comment: None,
            resolve_review_threads: None,
        }
    }

    /// Action enabling pull request comments/reviews.
    #[must_use]
    pub const fn pr_comment(allow_inline_comments: bool, allow_approve: bool) -> Self {
        Self {
            git_pr: None,
            pr_comment: Some(PrCommentAction {
                allow_inline_comments,
                resolve_stale_threads: false,
                allow_approve,
            }),
            resolve_review_threads: None,
        }
    }

    /// Action enabling the agent to resolve pull request review threads.
    #[must_use]
    pub const fn resolve_review_threads() -> Self {
        Self {
            git_pr: None,
            pr_comment: None,
            resolve_review_threads: Some(EmptyObject {}),
        }
    }

    fn canonical_summary(&self) -> Option<String> {
        if self.git_pr.is_some() {
            return Some("git_pr".to_owned());
        }
        if let Some(comment) = &self.pr_comment {
            let mut flags = vec![
                format!("inline={}", comment.allow_inline_comments),
                format!("approve={}", comment.allow_approve),
            ];
            if comment.resolve_stale_threads {
                flags.push("resolve_stale=true".to_owned());
            }
            return Some(format!("pr_comment({})", flags.join(",")));
        }
        if self.resolve_review_threads.is_some() {
            return Some("resolve_review_threads".to_owned());
        }
        None
    }
}

/// Agent prompt entry (`aiserver.v1.Prompt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prompt {
    /// Prompt text passed to the cloud agent.
    #[serde(default)]
    pub prompt: String,
}

/// Automation workflow definition (`aiserver.v1.Workflow`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    /// Triggers that start this automation.
    #[serde(default)]
    pub triggers: Vec<Trigger>,
    /// Built-in actions available to the agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    /// Prompts executed by the agent.
    #[serde(default)]
    pub prompts: Vec<Prompt>,
    /// Optional model slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Request payload for `CreateAutomation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAutomationRequest {
    /// Display name of the automation.
    pub name: String,
    /// Workflow definition (triggers, actions, prompts, model).
    pub workflow: Workflow,
    /// Optional description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Visibility/execution scope (`AUTOMATION_SCOPE_TEAM`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Whether the automation is enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Request payload for `GetAutomation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetAutomationRequest {
    /// Automation UUID.
    pub automation_id: String,
}

/// Request payload for `UpdateAutomation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAutomationRequest {
    /// Automation UUID to update.
    pub automation_id: String,
    /// Updated name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Updated workflow definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<Workflow>,
    /// Updated enabled flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Updated description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Updated scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

/// Request payload for `DeleteAutomation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteAutomationRequest {
    /// Automation UUID to delete.
    pub automation_id: String,
}

/// Remote automation resource (`aiserver.v1.Automation`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Automation {
    /// Unique automation UUID.
    #[serde(default)]
    pub automation_id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Whether the automation is enabled.
    #[serde(default)]
    pub enabled: bool,
    /// Workflow definition.
    #[serde(default)]
    pub workflow: Option<Workflow>,
    /// Optional description.
    #[serde(default)]
    pub description: Option<String>,
    /// Scope string (for example `AUTOMATION_SCOPE_TEAM`).
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutomationWithOwner {
    workflow: Option<Automation>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateAutomationResponse {
    workflow: Option<AutomationWithOwner>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateAutomationResponse {
    workflow: Option<AutomationWithOwner>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetAutomationResponse {
    workflow: Option<AutomationWithOwner>,
}

#[derive(Debug, Deserialize)]
struct ConnectErrorBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

/// Desired specification of one stage's Grok Build automation.
#[expect(
    clippy::struct_excessive_bools,
    reason = "explicit per-capability flags keep AutomationSpec construction clear"
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationSpec {
    /// Stage id (for example `coder`, `planner`).
    pub stage: String,
    /// Display name (`fact / <factory> / <stage>`).
    pub name: String,
    /// Stage description.
    pub description: String,
    /// Target repository (`owner/name`).
    pub repo: String,
    /// Git triggers that start this automation (for example issue label + PR comment/review).
    pub triggers: Vec<GitTrigger>,
    /// Full prompt text.
    pub prompt: String,
    /// Optional model slug (`None` for default / `inherit`).
    pub model: Option<String>,
    /// Whether the stage declares `open-pr`.
    pub allow_git_pr: bool,
    /// Whether the stage declares `review` or `comment`.
    pub allow_pr_comment: bool,
    /// Whether inline diff review comments are enabled on `PrCommentAction`.
    pub allow_inline_comments: bool,
    /// Whether approving PRs is enabled on `PrCommentAction` (`false` by default).
    pub allow_approve: bool,
    /// Whether the stage can resolve PR review threads (`ResolveReviewThreadsAction`).
    pub resolve_review_threads: bool,
}

impl AutomationSpec {
    /// Build the Connect `Workflow` message for this stage.
    #[must_use]
    pub fn to_workflow(&self) -> Workflow {
        let mut actions = Vec::new();
        if self.allow_git_pr {
            actions.push(Action::git_pr());
        }
        if self.allow_pr_comment {
            actions.push(Action::pr_comment(
                self.allow_inline_comments,
                self.allow_approve,
            ));
        }
        if self.resolve_review_threads {
            actions.push(Action::resolve_review_threads());
        }
        let triggers = self
            .triggers
            .iter()
            .cloned()
            .map(|git| Trigger { git: Some(git) })
            .collect();
        Workflow {
            triggers,
            actions,
            prompts: vec![Prompt {
                prompt: self.prompt.clone(),
            }],
            model: self.model.clone(),
        }
    }

    /// Build a [`CreateAutomationRequest`] running as `AUTOMATION_SCOPE_TEAM`.
    #[must_use]
    pub fn to_create_request(&self) -> CreateAutomationRequest {
        CreateAutomationRequest {
            name: self.name.clone(),
            workflow: self.to_workflow(),
            description: (!self.description.is_empty()).then(|| self.description.clone()),
            scope: Some(AUTOMATION_SCOPE_TEAM.to_owned()),
            enabled: Some(true),
        }
    }

    /// Build an [`UpdateAutomationRequest`] for an existing `automation_id`.
    #[must_use]
    pub fn to_update_request(&self, automation_id: &str) -> UpdateAutomationRequest {
        UpdateAutomationRequest {
            automation_id: automation_id.to_owned(),
            name: Some(self.name.clone()),
            workflow: Some(self.to_workflow()),
            enabled: Some(true),
            description: (!self.description.is_empty()).then(|| self.description.clone()),
            scope: Some(AUTOMATION_SCOPE_TEAM.to_owned()),
        }
    }

    /// Plan fields used by `fact plan` and `fact apply` for idempotent diffing.
    #[must_use]
    pub fn fields(&self) -> BTreeMap<String, String> {
        let workflow = self.to_workflow();
        let mut fields = BTreeMap::new();
        fields.insert("name".to_owned(), self.name.clone());
        fields.insert("scope".to_owned(), AUTOMATION_SCOPE_TEAM.to_owned());
        fields.insert("enabled".to_owned(), "true".to_owned());
        fields.insert("repo".to_owned(), self.repo.clone());
        insert_workflow_fields(&mut fields, &workflow);
        if !self.description.is_empty() {
            fields.insert("description".to_owned(), self.description.clone());
        }
        fields
    }
}

fn insert_workflow_fields(fields: &mut BTreeMap<String, String>, workflow: &Workflow) {
    if !fields.contains_key("repo")
        && let Some(repo) = workflow
            .triggers
            .iter()
            .find_map(|trigger| trigger.git.as_ref().and_then(GitTrigger::first_repo))
    {
        fields.insert("repo".to_owned(), repo.to_owned());
    }
    if let Some(label) = workflow
        .triggers
        .iter()
        .find_map(|trigger| trigger.git.as_ref().and_then(|git| git.label.as_ref()))
    {
        fields.insert("trigger_label".to_owned(), label.label_name.clone());
    }
    let mut trigger_summaries: Vec<String> = workflow
        .triggers
        .iter()
        .filter_map(|trigger| trigger.git.as_ref().and_then(GitTrigger::canonical_summary))
        .collect();
    if !trigger_summaries.is_empty() {
        trigger_summaries.sort();
        fields.insert("triggers".to_owned(), trigger_summaries.join(", "));
    }
    let mut action_summaries: Vec<String> = workflow
        .actions
        .iter()
        .filter_map(Action::canonical_summary)
        .collect();
    if !action_summaries.is_empty() {
        action_summaries.sort();
        fields.insert("actions".to_owned(), action_summaries.join(", "));
    }
    if let Some(prompt) = workflow.prompts.first() {
        fields.insert("prompt_digest".to_owned(), prompt_digest(&prompt.prompt));
    }
    if let Some(model) = workflow
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        fields.insert("model".to_owned(), model.to_owned());
    }
}

/// Extract plan diff fields from a remote [`Automation`] returned by `GetAutomation`.
#[must_use]
pub fn remote_fields(automation: &Automation) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    fields.insert("name".to_owned(), automation.name.clone());
    fields.insert(
        "scope".to_owned(),
        automation
            .scope
            .clone()
            .unwrap_or_else(|| AUTOMATION_SCOPE_TEAM.to_owned()),
    );
    fields.insert("enabled".to_owned(), automation.enabled.to_string());
    if let Some(workflow) = &automation.workflow {
        insert_workflow_fields(&mut fields, workflow);
    }
    if let Some(description) = automation
        .description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        fields.insert("description".to_owned(), description.to_owned());
    }
    fields
}

/// Connect Unary JSON client for `aiserver.v1.AutomationsService`.
#[derive(Clone)]
pub struct AutomationsClient {
    base: String,
    access_token: SecretString,
    transport: Arc<dyn HttpTransport>,
}

impl std::fmt::Debug for AutomationsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutomationsClient")
            .field("base", &self.base)
            .field("access_token", &self.access_token)
            .finish_non_exhaustive()
    }
}

impl AutomationsClient {
    /// Create a live client targeting [`DEFAULT_CURSOR_API_URL`].
    ///
    /// # Errors
    ///
    /// Returns [`TransportError`] if the HTTP client cannot initialize.
    pub fn new(access_token: SecretString) -> Result<Self, TransportError> {
        Ok(Self::with_transport(
            access_token,
            Arc::new(crate::http::ReqwestTransport::new()?),
        ))
    }

    /// Create a client backed by a custom [`HttpTransport`] (for tests and replay).
    #[must_use]
    pub fn with_transport(access_token: SecretString, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            base: DEFAULT_CURSOR_API_URL.to_owned(),
            access_token,
            transport,
        }
    }

    /// Override the base URL (for tests or custom endpoints).
    #[must_use]
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        let base = base.into();
        base.trim_end_matches('/').clone_into(&mut self.base);
        self
    }

    /// Create a new automation via `CreateAutomation`.
    pub async fn create_automation(
        &self,
        request: &CreateAutomationRequest,
    ) -> Result<Automation, ConnectError> {
        let response: CreateAutomationResponse = self.call(CREATE_PROCEDURE, request).await?;
        response
            .workflow
            .and_then(|owner| owner.workflow)
            .ok_or_else(|| ConnectError {
                status: 200,
                code: "decode".to_owned(),
                message: "CreateAutomation response did not contain a workflow".to_owned(),
            })
    }

    /// Fetch an existing automation by UUID via `GetAutomation`.
    ///
    /// Returns `Ok(None)` when the server reports `not_found` (HTTP 404).
    pub async fn get_automation(
        &self,
        automation_id: &str,
    ) -> Result<Option<Automation>, ConnectError> {
        let req = GetAutomationRequest {
            automation_id: automation_id.to_owned(),
        };
        match self
            .call::<_, GetAutomationResponse>(GET_PROCEDURE, &req)
            .await
        {
            Ok(response) => Ok(response.workflow.and_then(|owner| owner.workflow)),
            Err(err) if err.is_not_found() => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Update an existing automation via `UpdateAutomation`.
    pub async fn update_automation(
        &self,
        request: &UpdateAutomationRequest,
    ) -> Result<Automation, ConnectError> {
        let response: UpdateAutomationResponse = self.call(UPDATE_PROCEDURE, request).await?;
        response
            .workflow
            .and_then(|owner| owner.workflow)
            .ok_or_else(|| ConnectError {
                status: 200,
                code: "decode".to_owned(),
                message: "UpdateAutomation response did not contain a workflow".to_owned(),
            })
    }

    /// Delete an automation by UUID via `DeleteAutomation`.
    ///
    /// Treats `not_found` (HTTP 404) as success so deletion is idempotent.
    pub async fn delete_automation(&self, automation_id: &str) -> Result<(), ConnectError> {
        let req = DeleteAutomationRequest {
            automation_id: automation_id.to_owned(),
        };
        match self
            .call::<_, serde_json::Value>(DELETE_PROCEDURE, &req)
            .await
        {
            Ok(_) => Ok(()),
            Err(err) if err.is_not_found() => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn call<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
        &self,
        procedure: &str,
        body: &Req,
    ) -> Result<Resp, ConnectError> {
        let url = format!("{}{procedure}", self.base);
        let request = HttpRequest::new(Method::Post, url)
            .header(
                "Authorization",
                format!("Bearer {}", self.access_token.expose()),
            )
            .header("Content-Type", "application/json")
            .header("Connect-Protocol-Version", "1")
            .header("Accept", "application/json")
            .header("User-Agent", format!("fact/{}", env!("CARGO_PKG_VERSION")))
            .json_body(body)
            .map_err(|err| ConnectError {
                status: 0,
                code: "encode".to_owned(),
                message: err.to_string(),
            })?;

        let response = self
            .transport
            .send(request)
            .await
            .map_err(|err| ConnectError {
                status: 0,
                code: "transport".to_owned(),
                message: fact_diag::redact(&scrub_secrets(&format!("{procedure}: {err}"))),
            })?;

        if (200..300).contains(&response.status) {
            let text = if response.body.trim().is_empty() {
                "{}"
            } else {
                &response.body
            };
            return serde_json::from_str(text).map_err(|err| ConnectError {
                status: response.status,
                code: "decode".to_owned(),
                message: format!("invalid JSON from {procedure}: {err}"),
            });
        }

        let parsed = serde_json::from_str::<ConnectErrorBody>(&response.body).ok();
        let code = parsed
            .as_ref()
            .map(|e| e.code.trim())
            .filter(|c| !c.is_empty())
            .unwrap_or("unknown")
            .to_owned();
        let message = parsed
            .as_ref()
            .map(|e| e.message.trim())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| response.body.trim());
        Err(ConnectError {
            status: response.status,
            code,
            message: fact_diag::redact(&scrub_secrets(message)),
        })
    }
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes &bool"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::http::{BoxFuture, HttpResponse};

    #[derive(Debug)]
    struct MockTransport {
        requests: Mutex<Vec<HttpRequest>>,
        responses: Mutex<Vec<HttpResponse>>,
    }

    impl MockTransport {
        fn new(responses: Vec<HttpResponse>) -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
                responses: Mutex::new(responses),
            })
        }

        fn requests(&self) -> Vec<HttpRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl HttpTransport for MockTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            self.requests.lock().unwrap().push(request);
            Box::pin(async move {
                let mut guard = self.responses.lock().unwrap();
                if guard.is_empty() {
                    Err(TransportError::ReplayMismatch {
                        message: "no more responses".to_owned(),
                    })
                } else {
                    Ok(guard.remove(0))
                }
            })
        }
    }

    fn sample_spec() -> AutomationSpec {
        AutomationSpec {
            stage: "coder".to_owned(),
            name: "fact acme-web coder".to_owned(),
            description: "Implement the issue and open a PR.".to_owned(),
            repo: "acme/web".to_owned(),
            triggers: vec![GitTrigger::issue_label_added("acme/web", "factory")],
            prompt: "Solve the issue cleanly.".to_owned(),
            model: Some("composer-2".to_owned()),
            allow_git_pr: true,
            allow_pr_comment: false,
            allow_inline_comments: false,
            allow_approve: false,
            resolve_review_threads: false,
        }
    }

    fn review_spec() -> AutomationSpec {
        AutomationSpec {
            stage: "review".to_owned(),
            name: "fact / acme-web / review".to_owned(),
            description: "Monitor the PR for review comments and submitted reviews.".to_owned(),
            repo: "acme/web".to_owned(),
            triggers: vec![
                GitTrigger::issue_label_added("acme/web", "fact:stage:review"),
                GitTrigger::pr_commented("acme/web", true),
                GitTrigger::pr_review_comment("acme/web"),
                GitTrigger::pr_review_submitted("acme/web", true, true, true),
            ],
            prompt: "Address review feedback cleanly.".to_owned(),
            model: Some("composer-2".to_owned()),
            allow_git_pr: false,
            allow_pr_comment: true,
            allow_inline_comments: true,
            allow_approve: false,
            resolve_review_threads: true,
        }
    }

    #[test]
    fn create_automation_sends_exact_connect_rpc_headers_and_protojson_payload() {
        let transport = MockTransport::new(vec![HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: r#"{
                "workflow": {
                    "workflow": {
                        "automationId": "auto-uuid-1",
                        "name": "fact acme-web coder",
                        "enabled": true,
                        "scope": "AUTOMATION_SCOPE_TEAM",
                        "description": "Implement the issue and open a PR.",
                        "workflow": {
                            "triggers": [{
                                "git": {
                                    "label": {
                                        "repos": ["acme/web"],
                                        "labelName": "factory",
                                        "onAdded": true,
                                        "issues": true
                                    }
                                }
                            }],
                            "actions": [{"gitPr": {}}],
                            "prompts": [{"prompt": "Solve the issue cleanly."}],
                            "model": "composer-2"
                        }
                    },
                    "userId": 42,
                    "ownerName": "Team Service Account"
                }
            }"#
            .to_owned(),
        }]);
        let client =
            AutomationsClient::with_transport(SecretString::new("sess_tok_1"), transport.clone());
        let spec = sample_spec();
        let created = crate::http::block_on(client.create_automation(&spec.to_create_request()))
            .unwrap()
            .unwrap();

        assert_eq!(created.automation_id, "auto-uuid-1");
        assert_eq!(created.scope.as_deref(), Some("AUTOMATION_SCOPE_TEAM"));
        assert_eq!(remote_fields(&created), spec.fields());

        let reqs = transport.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, Method::Post);
        assert_eq!(
            reqs[0].url,
            "https://api2.cursor.sh/aiserver.v1.AutomationsService/CreateAutomation"
        );
        assert_eq!(
            reqs[0].headers.get("authorization").map(String::as_str),
            Some("Bearer sess_tok_1")
        );
        assert_eq!(
            reqs[0]
                .headers
                .get("connect-protocol-version")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            reqs[0].headers.get("content-type").map(String::as_str),
            Some("application/json")
        );

        let body: serde_json::Value =
            serde_json::from_str(reqs[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(body["name"], "fact acme-web coder");
        assert_eq!(body["scope"], "AUTOMATION_SCOPE_TEAM");
        assert_eq!(body["enabled"], true);
        let label = &body["workflow"]["triggers"][0]["git"]["label"];
        assert_eq!(label["repos"], serde_json::json!(["acme/web"]));
        assert_eq!(label["labelName"], "factory");
        assert_eq!(label["onAdded"], true);
        assert_eq!(label["issues"], true);
        assert_eq!(
            body["workflow"]["actions"][0],
            serde_json::json!({"gitPr": {}})
        );
        assert_eq!(
            body["workflow"]["prompts"][0]["prompt"],
            "Solve the issue cleanly."
        );
        assert_eq!(body["workflow"]["model"], "composer-2");
    }

    #[test]
    fn get_update_and_delete_automation_match_connect_wire_contract() {
        let transport = MockTransport::new(vec![
            HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: r#"{"code":"not_found","message":"automation not found"}"#.to_owned(),
            },
            HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"{
                    "workflow": {
                        "workflow": {
                            "automationId": "auto-uuid-1",
                            "name": "fact acme-web coder",
                            "enabled": true,
                            "scope": "AUTOMATION_SCOPE_TEAM"
                        }
                    }
                }"#
                .to_owned(),
            },
            HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: "{}".to_owned(),
            },
        ]);
        let client =
            AutomationsClient::with_transport(SecretString::new("sess_tok_2"), transport.clone());
        let spec = sample_spec();

        let missing = crate::http::block_on(client.get_automation("auto-missing"))
            .unwrap()
            .unwrap();
        assert!(missing.is_none());

        let updated =
            crate::http::block_on(client.update_automation(&spec.to_update_request("auto-uuid-1")))
                .unwrap()
                .unwrap();
        assert_eq!(updated.automation_id, "auto-uuid-1");

        crate::http::block_on(client.delete_automation("auto-uuid-1"))
            .unwrap()
            .unwrap();

        let reqs = transport.requests();
        assert_eq!(reqs.len(), 3);
        assert!(
            reqs[0]
                .url
                .ends_with("/aiserver.v1.AutomationsService/GetAutomation")
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(reqs[0].body.as_deref().unwrap()).unwrap(),
            serde_json::json!({"automationId": "auto-missing"})
        );
        assert!(
            reqs[1]
                .url
                .ends_with("/aiserver.v1.AutomationsService/UpdateAutomation")
        );
        let update_body: serde_json::Value =
            serde_json::from_str(reqs[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(update_body["automationId"], "auto-uuid-1");
        assert!(
            reqs[2]
                .url
                .ends_with("/aiserver.v1.AutomationsService/DeleteAutomation")
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(reqs[2].body.as_deref().unwrap()).unwrap(),
            serde_json::json!({"automationId": "auto-uuid-1"})
        );
    }

    #[test]
    fn review_spec_serializes_pr_comment_inline_review_and_review_submitted_triggers() {
        let spec = review_spec();
        let req = spec.to_create_request();
        let body = serde_json::to_value(&req).unwrap();

        let triggers = body["workflow"]["triggers"].as_array().unwrap();
        assert_eq!(triggers.len(), 4);

        assert_eq!(
            triggers[0],
            serde_json::json!({
                "git": {
                    "label": {
                        "repos": ["acme/web"],
                        "labelName": "fact:stage:review",
                        "onAdded": true,
                        "issues": true
                    }
                }
            })
        );
        assert_eq!(
            triggers[1],
            serde_json::json!({
                "git": {
                    "pullRequest": {
                        "repos": ["acme/web"],
                        "ignoreDraftPrs": true,
                        "prAction": "GIT_PULL_REQUEST_ACTION_COMMENTED"
                    }
                }
            })
        );
        assert_eq!(
            triggers[2],
            serde_json::json!({
                "git": {
                    "pullRequestReviewComment": {
                        "repos": ["acme/web"]
                    }
                }
            })
        );
        assert_eq!(
            triggers[3],
            serde_json::json!({
                "git": {
                    "pullRequestReview": {
                        "repos": ["acme/web"],
                        "onApproved": true,
                        "onChangesRequested": true,
                        "onCommented": true
                    }
                }
            })
        );

        let actions = body["workflow"]["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 2);
        assert_eq!(
            actions[0],
            serde_json::json!({
                "prComment": {
                    "allowInlineComments": true
                }
            })
        );
        assert_eq!(actions[1], serde_json::json!({"resolveReviewThreads": {}}));
    }

    #[test]
    fn remote_fields_compare_full_trigger_list_order_independently_and_detect_drift() {
        let spec = review_spec();
        let mut reordered_workflow = spec.to_workflow();
        reordered_workflow.triggers.reverse();
        reordered_workflow.actions.reverse();

        let remote_same = Automation {
            automation_id: "auto-review-1".to_owned(),
            name: spec.name.clone(),
            enabled: true,
            workflow: Some(reordered_workflow),
            description: Some(spec.description.clone()),
            scope: Some(AUTOMATION_SCOPE_TEAM.to_owned()),
        };
        assert_eq!(remote_fields(&remote_same), spec.fields());

        // Legacy automation with only the label trigger drifts on `triggers` and `actions`.
        let mut legacy_workflow = spec.to_workflow();
        legacy_workflow.triggers.truncate(1);
        legacy_workflow
            .actions
            .retain(|a| a.resolve_review_threads.is_none());
        let remote_legacy = Automation {
            workflow: Some(legacy_workflow),
            ..remote_same
        };
        let legacy_fields = remote_fields(&remote_legacy);
        let desired_fields = spec.fields();
        assert_ne!(
            legacy_fields.get("triggers"),
            desired_fields.get("triggers")
        );
        assert_ne!(legacy_fields.get("actions"), desired_fields.get("actions"));
    }
}
