//! The drift check of `mw reconcile` (`docs/specs/0005-state-and-reconcile.md`, "Drift").
//!
//! It runs the read-only part of `mw plan --refresh-only` and keeps one factory task in step
//! with the result: opened or updated while the factory has drifted, closed when it has not. It
//! never fixes drift. A check that cannot read the repository is skipped; it never fails the run.

use millwright_adapters::http::block_on;
use millwright_adapters::issues::DriftWrite;
use millwright_adapters::{ProviderError, RunCx};
use millwright_config::policy::RepoName;
use serde::Serialize;

use crate::plan::{self, Computed, render};
use crate::task::Facts;
use crate::workflows;

const CLEARED: &str = "The factory matches its agent files again, so mw closed this task.";

/// What the drift check came to.
#[derive(Debug, Serialize)]
pub(super) struct Drift {
    /// `opened`, `updated`, `unchanged`, `closed` or `none`; a dry run says what it would do.
    pub(super) action: &'static str,
    /// The drift task, when there is one.
    pub(super) issue: Option<String>,
    /// How many resources differ from their declared state.
    pub(super) changes: usize,
}

impl Drift {
    /// The line that the human output shows.
    pub(super) fn line(&self, dry_run: bool) -> String {
        let issue = self
            .issue
            .as_ref()
            .map_or_else(String::new, |number| format!(" #{number}"));
        let would = if dry_run { "would be " } else { "" };
        match self.action {
            "closed" => {
                format!("  Drift: the drift task{issue} {would}closed; the factory is clean.")
            }
            "unchanged" => format!(
                "  Drift: {} to restore; the drift task{issue} already shows them.",
                changes(self.changes)
            ),
            action => format!(
                "  Drift: {} to restore; the drift task{issue} {would}{action}.",
                changes(self.changes)
            ),
        }
    }
}

fn changes(count: usize) -> String {
    format!("{count} {}", if count == 1 { "change" } else { "changes" })
}

/// Why the check did not run, for the line on stderr.
pub(super) type Skipped = String;

pub(super) fn check(facts: &Facts<'_>) -> Result<Drift, Skipped> {
    let Some(repo) = RepoName::parse(&facts.repository) else {
        return Err(format!("`{}` is not owner/name", facts.repository));
    };
    let local = workflows::prepare(facts.found, facts.shape, &repo)
        .map_err(|_| "the generated files could not be prepared".to_owned())?;
    let remote = plan::read_remote(facts.client, &repo, true, None, false, &facts.shape.repos)
        .map_err(|(diagnostic, _)| diagnostic.summary().to_owned())?;
    let computed = Computed::new(facts.shape, &remote, &local, &[], true);
    let changes = computed.plan.changes.len();
    let model = computed.model(&facts.repository, facts.shape, None, true, 0);
    let text = render::markdown(&model).join("\n");
    let cx = RunCx::factory();
    let written = block_on(async {
        let known = facts.adapter.drift_task(&cx).await?;
        if changes == 0 {
            return Ok(match known {
                None => none(),
                Some(number) if facts.dry_run => shown("closed", number, 0),
                Some(_) => {
                    let closed = facts.adapter.clear_drift(&cx, CLEARED).await?;
                    shown("closed", closed.unwrap_or_default(), 0)
                }
            });
        }
        if facts.dry_run {
            let action = if known.is_some() { "updated" } else { "opened" };
            return Ok(shown(action, known.unwrap_or_default(), changes));
        }
        let written = facts.adapter.report_drift(&cx, &text).await?;
        let action = match written {
            DriftWrite::Created(_) => "opened",
            DriftWrite::Updated(_) => "updated",
            DriftWrite::Unchanged(_) => "unchanged",
        };
        Ok::<_, ProviderError>(shown(action, written.number(), changes))
    });
    written
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

fn none() -> Drift {
    Drift {
        action: "none",
        issue: None,
        changes: 0,
    }
}

fn shown(action: &'static str, number: u64, changes: usize) -> Drift {
    Drift {
        action,
        issue: (number > 0).then(|| number.to_string()),
        changes,
    }
}
