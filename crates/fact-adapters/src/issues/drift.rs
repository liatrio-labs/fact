//! The drift task: the one issue that `fact reconcile` keeps open while the factory has drifted
//! (`docs/specs/0005-state-and-reconcile.md`, "Drift").
//!
//! The issue is not a task: it has no intake label, so no signal picks it up. fact creates it,
//! updates its description, and closes it when the drift is gone. It never touches an issue that
//! it did not create: the author must be the factory identity and the description must start
//! with the marker.

use serde_json::{Value, json};

use super::{GitHubIssues, encode, factory_only};
use crate::http::Method;
use crate::model::{ProviderError, RunCx};

/// The title of the drift task.
pub const DRIFT_TITLE: &str = "fact: drift detected";

const MARKER: &str = "<!-- fact:drift -->";

/// What reporting drift did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftWrite {
    /// There was no drift task, and a new one was opened.
    Created(u64),
    /// The drift task showed another plan, and its description was replaced.
    Updated(u64),
    /// The drift task already shows this plan.
    Unchanged(u64),
}

impl DriftWrite {
    /// The issue number.
    #[must_use]
    pub fn number(self) -> u64 {
        match self {
            Self::Created(number) | Self::Updated(number) | Self::Unchanged(number) => number,
        }
    }
}

/// An open drift task of this factory.
struct Found {
    number: u64,
    body: String,
}

impl GitHubIssues {
    /// The number of the open drift task of this factory, if there is one. When a race left two,
    /// the older one.
    ///
    /// # Errors
    ///
    /// The issues cannot be searched.
    pub async fn drift_task(&self, _cx: &RunCx) -> Result<Option<u64>, ProviderError> {
        Ok(self.open_drift().await?.map(|found| found.number))
    }

    /// Opens the drift task with `plan` as its description, or replaces the description of the
    /// one that is open. Reporting the same plan twice writes once.
    ///
    /// # Errors
    ///
    /// The caller is not the factory identity, or GitHub refuses a call.
    pub async fn report_drift(&self, cx: &RunCx, plan: &str) -> Result<DriftWrite, ProviderError> {
        factory_only(cx, "the drift task")?;
        let body = format!("{MARKER}\n{plan}\n");
        match self.open_drift().await? {
            Some(found) if found.body.trim() == body.trim() => {
                Ok(DriftWrite::Unchanged(found.number))
            }
            Some(found) => {
                self.send(
                    Method::Patch,
                    &self.path(&format!("/issues/{}", found.number)),
                    Some(json!({ "body": body })),
                )
                .await?;
                Ok(DriftWrite::Updated(found.number))
            }
            None => {
                let made = self
                    .send(
                        Method::Post,
                        &self.path("/issues"),
                        Some(json!({ "title": DRIFT_TITLE, "body": body })),
                    )
                    .await?;
                let number = made.get("number").and_then(Value::as_u64).ok_or_else(|| {
                    ProviderError::Failed {
                        reason: "GitHub did not give the number of the new issue".to_owned(),
                    }
                })?;
                Ok(DriftWrite::Created(number))
            }
        }
    }

    /// Comments `note` on the open drift task and closes it. Returns its number, or `None` when
    /// there is none, so a second call changes nothing.
    ///
    /// # Errors
    ///
    /// The caller is not the factory identity, or GitHub refuses a call.
    pub async fn clear_drift(&self, cx: &RunCx, note: &str) -> Result<Option<u64>, ProviderError> {
        factory_only(cx, "the drift task")?;
        let Some(found) = self.open_drift().await? else {
            return Ok(None);
        };
        let issue = self.path(&format!("/issues/{}", found.number));
        self.send(
            Method::Post,
            &format!("{issue}/comments"),
            Some(json!({ "body": note })),
        )
        .await?;
        self.send(Method::Patch, &issue, Some(json!({ "state": "closed" })))
            .await?;
        Ok(Some(found.number))
    }

    async fn open_drift(&self) -> Result<Option<Found>, ProviderError> {
        let query = format!(
            "repo:{}/{} is:issue is:open in:title \"{DRIFT_TITLE}\"",
            self.owner, self.repo
        );
        let items = self
            .pages(
                &format!("/search/issues?q={}", encode(&query)),
                Some("items"),
            )
            .await?;
        let mut found: Vec<Found> = items
            .iter()
            .filter(|item| item.get("title").and_then(Value::as_str) == Some(DRIFT_TITLE))
            .filter(|item| item.get("pull_request").is_none())
            .filter(|item| self.is_factory(item))
            .filter_map(|item| {
                let body = item.get("body").and_then(Value::as_str).unwrap_or_default();
                body.starts_with(MARKER).then(|| Found {
                    number: item
                        .get("number")
                        .and_then(Value::as_u64)
                        .unwrap_or_default(),
                    body: body.to_owned(),
                })
            })
            .filter(|found| found.number > 0)
            .collect();
        found.sort_by_key(|found| found.number);
        Ok(found.into_iter().next())
    }
}
