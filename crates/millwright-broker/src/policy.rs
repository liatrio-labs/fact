//! Broker policy rules: repository ID matching, workflow allowlist, branch/environment
//! enforcement, fork/event rejection, and per-workflow least privilege.

use std::collections::BTreeMap;

use thiserror::Error;

use crate::github::RepositoryMeta;
use crate::oidc::VerifiedClaims;

/// Default GitHub Actions environment required for broker token minting.
pub const DEFAULT_ALLOWED_ENVIRONMENT: &str = "mw-agents";

/// Why a verified OIDC token was rejected by broker policy.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PolicyError {
    /// `event_name` is `pull_request_target`.
    #[error("pull_request_target is not allowed")]
    PullRequestTarget,
    /// The token comes from a pull-request ref or fork context.
    #[error("fork and pull-request contexts are not allowed")]
    ForkContext,
    /// `environment` does not match the required GitHub environment (`mw-agents`).
    #[error("required environment '{expected}' is missing or does not match")]
    WrongEnvironment {
        /// Expected environment name.
        expected: String,
    },
    /// GitHub's repository record does not match the OIDC `repository_id` or `repository_owner_id`.
    #[error("repository or owner ID does not match the OIDC token")]
    IdentityMismatch,
    /// `ref` is not `refs/heads/<default_branch>`.
    #[error("workflow must run on the repository default branch")]
    NotDefaultBranch,
    /// `job_workflow_ref` is not a local millwright workflow on the default branch.
    #[error("job_workflow_ref is not an allowed local millwright workflow on the default branch")]
    DisallowedWorkflow,
}

impl PolicyError {
    /// Short machine-readable reason code for audit logs.
    #[must_use]
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::PullRequestTarget => "pull_request_target_rejected",
            Self::ForkContext => "fork_context_rejected",
            Self::WrongEnvironment { .. } => "wrong_environment",
            Self::IdentityMismatch => "identity_mismatch",
            Self::NotDefaultBranch => "not_default_branch",
            Self::DisallowedWorkflow => "disallowed_workflow",
        }
    }
}

/// Checks claims that can be rejected before contacting GitHub (Rule 5 and environment check).
pub fn precheck_claims(
    claims: &VerifiedClaims,
    required_environment: &str,
) -> Result<(), PolicyError> {
    if claims
        .event_name
        .eq_ignore_ascii_case("pull_request_target")
    {
        return Err(PolicyError::PullRequestTarget);
    }
    if claims.ref_name.starts_with("refs/pull/") {
        return Err(PolicyError::ForkContext);
    }
    if claims
        .head_ref
        .as_deref()
        .is_some_and(|head| !head.is_empty())
    {
        return Err(PolicyError::ForkContext);
    }
    if let Some(head_repo_id) = claims.head_repository_id
        && head_repo_id != claims.repository_id
    {
        return Err(PolicyError::ForkContext);
    }
    if claims.environment.as_deref() != Some(required_environment) {
        return Err(PolicyError::WrongEnvironment {
            expected: required_environment.to_owned(),
        });
    }
    Ok(())
}

/// Validates claims against GitHub's authoritative repository metadata (Rules 2, 4, 6) and returns
/// the least-privilege permission map for the workflow.
pub fn authorize_workflow(
    claims: &VerifiedClaims,
    repo: &RepositoryMeta,
    installation_account_id: u64,
    read_only: bool,
) -> Result<BTreeMap<String, String>, PolicyError> {
    // Rule 2: match strictly on numeric IDs, never names.
    if repo.id != claims.repository_id
        || repo.owner_id != claims.repository_owner_id
        || installation_account_id != claims.repository_owner_id
    {
        return Err(PolicyError::IdentityMismatch);
    }

    let expected_ref = format!("refs/heads/{}", repo.default_branch);
    if claims.ref_name != expected_ref {
        return Err(PolicyError::NotDefaultBranch);
    }

    // Rule 4: job_workflow_ref must be a local millwright workflow in the same repo on default_branch.
    let (workflow_path, workflow_ref) = claims
        .job_workflow_ref
        .rsplit_once('@')
        .ok_or(PolicyError::DisallowedWorkflow)?;
    if workflow_ref != expected_ref {
        return Err(PolicyError::DisallowedWorkflow);
    }

    let Some((workflow_repo, filename)) = workflow_path.split_once("/.github/workflows/") else {
        return Err(PolicyError::DisallowedWorkflow);
    };
    if !workflow_repo.eq_ignore_ascii_case(&repo.full_name) {
        return Err(PolicyError::DisallowedWorkflow);
    }
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return Err(PolicyError::DisallowedWorkflow);
    }

    // Rule 6: least privilege per workflow, with optional read-only narrowing.
    workflow_permissions(filename, read_only).ok_or(PolicyError::DisallowedWorkflow)
}

/// Maps each allowlisted millwright workflow file to its minimal GitHub App permissions.
///
/// Setting `read_only` strictly narrows every `"write"` scope to `"read"`.
#[must_use]
pub fn workflow_permissions(filename: &str, read_only: bool) -> Option<BTreeMap<String, String>> {
    let entries: &[(&str, &str)] = match filename {
        "mw-signal.yml" | "mw-reconcile.yml" => &[
            ("actions", "read"),
            ("checks", "read"),
            ("issues", "write"),
            ("pull_requests", "read"),
        ],
        "mw-stage-triage.yml" => &[("issues", "write")],
        "mw-stage-planner.yml" => &[("contents", "read"), ("issues", "write")],
        "mw-stage-reviewer.yml" => &[
            ("actions", "read"),
            ("checks", "read"),
            ("contents", "read"),
            ("issues", "write"),
            ("pull_requests", "write"),
        ],
        "mw-stage-coder.yml" => &[
            ("actions", "read"),
            ("checks", "read"),
            ("contents", "write"),
            ("issues", "write"),
            ("pull_requests", "write"),
        ],
        _ => return None,
    };

    let mut permissions = BTreeMap::new();
    for (scope, level) in entries {
        let effective = if read_only && *level == "write" {
            "read"
        } else {
            *level
        };
        permissions.insert((*scope).to_owned(), effective.to_owned());
    }
    Some(permissions)
}
