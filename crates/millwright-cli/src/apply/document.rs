//! The JSON that `mw apply --json` prints.

use millwright_adapters::plan::Action;
use millwright_adapters::plan::apply::{Outcome, StepReport};
use serde::Serialize;

const SCHEMA: &str = "mw.apply/v1";

/// What an apply did, step by step.
#[derive(Debug, Serialize)]
pub(super) struct ApplyDocument {
    schema: &'static str,
    mw_version: &'static str,
    repository: String,
    apply_id: String,
    steps: Vec<Step>,
    summary: Summary,
}

#[derive(Debug, Serialize)]
struct Step {
    address: String,
    action: Action,
    status: &'static str,
    note: String,
}

#[derive(Debug, Serialize)]
struct Summary {
    done: usize,
    skipped: usize,
    blocked: usize,
}

impl ApplyDocument {
    pub(super) fn new(repository: &str, apply_id: &str, reports: Vec<StepReport>) -> Self {
        let steps: Vec<Step> = reports
            .into_iter()
            .map(|report| {
                let (status, note) = match report.outcome {
                    Outcome::Done(note) => ("done", note),
                    Outcome::Skipped(note) => ("skipped", note),
                    Outcome::Blocked(note) => ("blocked", note),
                };
                Step {
                    address: report.address.to_string(),
                    action: report.action,
                    status,
                    note,
                }
            })
            .collect();
        let count = |status: &str| steps.iter().filter(|step| step.status == status).count();
        let summary = Summary {
            done: count("done"),
            skipped: count("skipped"),
            blocked: count("blocked"),
        };
        Self {
            schema: SCHEMA,
            mw_version: env!("CARGO_PKG_VERSION"),
            repository: repository.to_owned(),
            apply_id: apply_id.to_owned(),
            steps,
            summary,
        }
    }
}
