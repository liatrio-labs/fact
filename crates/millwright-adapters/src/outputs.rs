//! Applying the writes that the outputs step accepted
//! (`docs/specs/0002-agent-files.md`, "Outputs (safe outputs)").
//!
//! [`apply`] runs with the credentials of the outputs step, which the stage runner narrows to the
//! permissions of the file's `outputs` (`AgentShape::permissions`). The caller names the
//! permissions its token holds in a [`Grant`]; a write whose kind needs more is not attempted, and
//! is recorded as rejected. Nothing the agent wrote reaches an adapter except through a
//! [`Write`] that `millwright_run::outputs::check` produced.

use std::collections::{BTreeMap, BTreeSet};

use millwright_run::WriteRecord;
use millwright_run::outputs::{Checked, Verdict as Wrote, Write};

use crate::app::{MintError, MintedToken, covers, mint_installation_token};
use crate::github::GitHubClient;
use crate::model::{
    Actor, HookAction, NewPullRequest, PrRef, ProviderError, Review, RunCx, TaskId, Verdict,
};
use crate::provider::{ProjectToolProvider, RepositoryProvider};

/// An adapter that can post a plain comment on a task.
#[expect(
    async_fn_in_trait,
    reason = "adapters are built in and called from one runtime; no caller needs a Send bound"
)]
pub trait Comments {
    /// Posts `text` on the task as the identity in `cx`.
    async fn comment(&self, cx: &RunCx, id: &TaskId, text: &str) -> Result<(), ProviderError>;
}

/// The permissions that the token of the outputs step holds, such as `issues:write`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grant(BTreeSet<String>);

impl Grant {
    #[must_use]
    pub fn new<'a>(permissions: impl IntoIterator<Item = &'a str>) -> Self {
        Grant(permissions.into_iter().map(str::to_owned).collect())
    }

    /// The first permission of `needed` that the grant lacks.
    fn lacks(&self, needed: &[&'static str]) -> Option<&'static str> {
        needed
            .iter()
            .copied()
            .find(|permission| !self.0.contains(*permission))
    }
}

impl Grant {
    /// The permissions that a minted token holds, as GitHub reports them. A token that can write a
    /// scope can read it too.
    #[must_use]
    pub fn of(token: &MintedToken) -> Self {
        let mut held = BTreeSet::new();
        for (scope, level) in &token.permissions {
            held.insert(format!("{scope}:{level}"));
            if level == "write" {
                held.insert(format!("{scope}:read"));
            }
        }
        Grant(held)
    }

    /// True when the grant holds `permission`, such as `issues:write`.
    #[must_use]
    pub fn holds(&self, permission: &str) -> bool {
        self.0.contains(permission)
    }
}

/// The scopes that an output kind can need. Nothing else belongs on the token of the outputs step.
const OUTPUT_SCOPES: [&str; 3] = ["issues", "contents", "pull_requests"];

/// The permissions of the token of the outputs step: `metadata: read`, and the permissions that
/// the declared output kinds need (`AgentShape::permissions`), such as `issues:write`. Nothing
/// that the agent file does not declare is on the token, and no permission outside the scopes of
/// the output kinds can be.
///
/// # Errors
///
/// [`MintError::NotAnOutputPermission`] for a scope that no output kind needs.
pub fn outputs_permissions<'a>(
    needs: impl IntoIterator<Item = &'a str>,
) -> Result<BTreeMap<String, String>, MintError> {
    let mut wanted = BTreeMap::from([("metadata".to_owned(), "read".to_owned())]);
    for need in needs {
        let (scope, level) = need.split_once(':').unwrap_or((need, "read"));
        if !OUTPUT_SCOPES.contains(&scope) {
            return Err(MintError::NotAnOutputPermission(scope.to_owned()));
        }
        let level = if level == "write" { "write" } else { "read" };
        let held = wanted
            .entry(scope.to_owned())
            .or_insert_with(|| level.to_owned());
        if !covers(held, level) {
            level.clone_into(held);
        }
    }
    Ok(wanted)
}

/// Mints the token of the outputs step for `owner/repo`: limited to this repository and to
/// [`outputs_permissions`] of `needs`. The agent never holds it, and the agent's secrets are not
/// in the job that does.
///
/// The token is checked against the request: a token that holds more than was asked for is not
/// returned.
///
/// # Errors
///
/// [`MintError::NotAnOutputPermission`] before any request, a [`MintError`] of
/// [`mint_installation_token`], and [`MintError::TooBroad`] for a token that holds more than the
/// request.
pub async fn mint_outputs_token<'a>(
    client: &GitHubClient,
    repository: (&str, &str),
    app_id: u64,
    pem: &str,
    now: u64,
    needs: impl IntoIterator<Item = &'a str>,
) -> Result<MintedToken, MintError> {
    let wanted = outputs_permissions(needs)?;
    let minted = mint_installation_token(client, repository, app_id, pem, now, &wanted).await?;
    for (scope, granted) in &minted.permissions {
        let asked = wanted.get(scope).map_or("none", String::as_str);
        if !covers(asked, granted) {
            return Err(MintError::TooBroad {
                scope: scope.clone(),
                requested: asked.to_owned(),
                granted: granted.clone(),
            });
        }
    }
    Ok(minted)
}

/// Where the writes land.
pub struct Landing<'a, C, R> {
    /// The project tool, where the task lives.
    pub project_tool: &'a C,
    /// The code host, when the factory has one for pull requests.
    pub repository: Option<&'a R>,
    pub task: &'a TaskId,
    /// The branch a pull request merges into.
    pub base: &'a str,
    /// The pull request that a review goes to: the task's own.
    pub pull: Option<&'a PrRef>,
    /// The identity of the outputs step.
    pub identity: &'a RunCx,
    pub grant: &'a Grant,
}

impl<C, R> std::fmt::Debug for Landing<'_, C, R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Landing")
            .field("task", &self.task)
            .field("base", &self.base)
            .field("grant", &self.grant)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// One record per write, applied then staged then rejected, with the writes that failed to
    /// apply moved to rejected with the reason.
    pub records: Vec<WriteRecord>,
    /// The number of writes that were accepted and then failed to apply.
    pub failed: usize,
}

fn needs(write: &Write) -> &'static [&'static str] {
    match write {
        Write::Comment { .. } | Write::AddLabels { .. } => &["issues:write"],
        Write::OpenPr { .. } => &["contents:write", "pull_requests:write"],
        Write::Review { .. } => &["pull_requests:write"],
    }
}

/// Applies the accepted writes of `checked` in order, then records all of them. A write that fails
/// stops nothing else: it is recorded as rejected with what went wrong, and the rest are tried.
pub async fn apply<C, R>(landing: &Landing<'_, C, R>, checked: &Checked) -> Applied
where
    C: ProjectToolProvider + Comments,
    R: RepositoryProvider,
{
    let mut records = Vec::new();
    let mut failed = 0;
    for write in &checked.applied {
        let kind = write.kind().name().to_owned();
        let outcome = match landing.grant.lacks(needs(write)) {
            Some(missing) => Err(format!("the token of the outputs step lacks `{missing}`")),
            None => one(landing, write).await.map_err(|error| error.to_string()),
        };
        match outcome {
            Ok(id) => records.push(WriteRecord {
                kind,
                id,
                applied: true,
                staged: false,
                rejected: None,
            }),
            Err(reason) => {
                failed += 1;
                records.push(WriteRecord {
                    kind,
                    id: None,
                    applied: false,
                    staged: false,
                    rejected: Some(reason),
                });
            }
        }
    }
    let rest = Checked {
        applied: Vec::new(),
        ..checked.clone()
    };
    records.extend(rest.records(&[]));
    Applied { records, failed }
}

async fn one<C, R>(
    landing: &Landing<'_, C, R>,
    write: &Write,
) -> Result<Option<String>, ProviderError>
where
    C: ProjectToolProvider + Comments,
    R: RepositoryProvider,
{
    let cx = landing.identity;
    match write {
        Write::Comment { body } => {
            landing.project_tool.comment(cx, landing.task, body).await?;
            Ok(None)
        }
        Write::AddLabels { labels } => {
            landing
                .project_tool
                .hook(cx, landing.task, &HookAction::AddLabels(labels.clone()))
                .await?;
            Ok(None)
        }
        Write::OpenPr {
            title,
            body,
            branch,
            labels,
            draft,
        } => {
            let repository = landing.repository.ok_or_else(no_repository)?;
            let opened = repository
                .open_pr(
                    cx,
                    &NewPullRequest {
                        branch: branch.clone(),
                        base: landing.base.to_owned(),
                        title: title.clone(),
                        body: marked(body, landing.task),
                        labels: labels.clone(),
                        draft: *draft,
                    },
                )
                .await?;
            Ok(Some(opened.as_str().to_owned()))
        }
        Write::Review { verdict, body } => {
            let repository = landing.repository.ok_or_else(no_repository)?;
            let pull = landing.pull.ok_or_else(|| ProviderError::NotFound {
                what: "the pull request of the task".to_owned(),
            })?;
            repository
                .review(
                    cx,
                    pull,
                    &Review {
                        author: Actor::new("millwright"),
                        verdict: match verdict {
                            Wrote::Approve => Verdict::Approve,
                            Wrote::Comment => Verdict::Comment,
                            Wrote::RequestChanges => Verdict::RequestChanges,
                        },
                        body: body.clone(),
                    },
                )
                .await?;
            Ok(None)
        }
    }
}

fn no_repository() -> ProviderError {
    ProviderError::Refused {
        reason: "the factory has no code host for pull requests".to_owned(),
    }
}

/// The pull request body with the marker that ties the pull request to its task. The signal job
/// finds the task of a pull request only by this marker.
fn marked(body: &str, task: &TaskId) -> String {
    let marker = format!("<!-- mw:item {} -->", task.as_str());
    if body.contains(&marker) {
        return body.to_owned();
    }
    if body.trim().is_empty() {
        return marker;
    }
    format!("{}\n\n{marker}", body.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permissions(needs: &[&str]) -> Vec<(String, String)> {
        outputs_permissions(needs.iter().copied())
            .expect("output scopes")
            .into_iter()
            .collect()
    }

    fn pair(scope: &str, level: &str) -> (String, String) {
        (scope.to_owned(), level.to_owned())
    }

    #[test]
    fn a_file_with_no_writes_gets_a_token_that_can_only_read_metadata() {
        assert_eq!(permissions(&[]), [pair("metadata", "read")]);
    }

    #[test]
    fn the_token_holds_what_the_declared_output_kinds_need_and_no_more() {
        assert_eq!(
            permissions(&["issues:write"]),
            [pair("issues", "write"), pair("metadata", "read")]
        );
        assert_eq!(
            permissions(&["contents:write", "pull_requests:write"]),
            [
                pair("contents", "write"),
                pair("metadata", "read"),
                pair("pull_requests", "write")
            ]
        );
    }

    #[test]
    fn a_scope_that_two_kinds_need_gets_the_higher_level_once() {
        assert_eq!(
            permissions(&["issues:read", "issues:write", "issues:read"]),
            [pair("issues", "write"), pair("metadata", "read")]
        );
    }

    #[test]
    fn a_scope_that_no_output_kind_needs_is_refused() {
        for scope in [
            "administration",
            "workflows",
            "secrets",
            "actions",
            "checks",
        ] {
            let refused =
                outputs_permissions([format!("{scope}:write").as_str()]).expect_err("refused");
            assert!(
                matches!(&refused, MintError::NotAnOutputPermission(name) if name == scope),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_token_that_can_write_a_scope_can_read_it() {
        let token = MintedToken {
            token: crate::SecretString::new("ghs_FAKE00000000000000000000000000000000"),
            expires_at: String::new(),
            permissions: BTreeMap::from([
                ("issues".to_owned(), "write".to_owned()),
                ("metadata".to_owned(), "read".to_owned()),
            ]),
            installation_id: 1,
        };
        let grant = Grant::of(&token);
        assert!(grant.holds("issues:write"));
        assert!(grant.holds("issues:read"));
        assert!(grant.holds("metadata:read"));
        assert!(!grant.holds("pull_requests:write"));
    }

    #[test]
    fn the_marker_is_added_once_to_any_body() {
        let task = TaskId::new("7");
        assert_eq!(marked("", &task), "<!-- mw:item 7 -->");
        assert_eq!(marked("  \n", &task), "<!-- mw:item 7 -->");
        assert_eq!(marked("Why.\n", &task), "Why.\n\n<!-- mw:item 7 -->");
        let once = marked("Why.", &task);
        assert_eq!(marked(&once, &task), once);
    }
}
