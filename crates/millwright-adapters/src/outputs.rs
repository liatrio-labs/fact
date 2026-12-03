//! Applying the writes that the outputs step accepted
//! (`docs/specs/0002-agent-files.md`, "Outputs (safe outputs)").
//!
//! [`apply`] runs with the credentials of the outputs step, which the stage runner narrows to the
//! permissions of the file's `outputs` (`AgentShape::permissions`). The caller names the
//! permissions its token holds in a [`Grant`]; a write whose kind needs more is not attempted, and
//! is recorded as rejected. Nothing the agent wrote reaches an adapter except through a
//! [`Write`] that `millwright_run::outputs::check` produced.

use std::collections::BTreeSet;

use millwright_run::WriteRecord;
use millwright_run::outputs::{Checked, Verdict as Wrote, Write};

use crate::model::{
    Actor, HookAction, NewPullRequest, PrRef, ProviderError, Review, RunCx, TaskId, Verdict,
};
use crate::provider::{CoordinationProvider, RepositoryProvider};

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

/// Where the writes land.
pub struct Landing<'a, C, R> {
    pub coordination: &'a C,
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
    C: CoordinationProvider + Comments,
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
    C: CoordinationProvider + Comments,
    R: RepositoryProvider,
{
    let cx = landing.identity;
    match write {
        Write::Comment { body } => {
            landing.coordination.comment(cx, landing.task, body).await?;
            Ok(None)
        }
        Write::AddLabels { labels } => {
            landing
                .coordination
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
