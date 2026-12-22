//! The factory limits that a run has to pass before the agent starts. `max-runs-per-item` needs
//! only the record of the task. `max-runs-per-day` and `budget-per-day` need the records of every
//! task that the factory touched in the last 24 hours, in flight or done.

use fact_adapters::issues::{GitHubIssues, RecordState};
use fact_adapters::{ProjectToolProvider, ProviderError, RunCx, TaskId};
use fact_config::plan::FactoryShape;
use fact_run::TaskRecord;
use fact_run::limits::{FactoryLimits, FactoryUsage, Seconds, admit_run};
use fact_run::time::format_utc;

const DAY: Seconds = 86_400;

/// The limits that this check applies. `max-items-in-flight` is checked at intake.
pub(super) fn factory_limits(shape: &FactoryShape) -> FactoryLimits {
    FactoryLimits {
        max_items_in_flight: None,
        max_runs_per_item: shape.max_runs_per_item,
        max_runs_per_day: shape.max_runs_per_day,
        budget_per_day: shape.budget_per_day,
    }
}

/// Refuses a run that the factory limits do not admit, with the summary that the stage records.
/// When a day limit is set and the records of the last day cannot be read, the run is refused,
/// because an unknown history cannot show that the limit holds.
pub(super) async fn admit_factory_run(
    adapter: &GitHubIssues,
    cx: &RunCx,
    shape: &FactoryShape,
    task_id: &TaskId,
    record: &TaskRecord,
    now: Seconds,
) -> Result<(), String> {
    let limits = factory_limits(shape);
    let history = if limits.max_runs_per_day.is_some() || limits.budget_per_day.is_some() {
        recent_records(adapter, cx, task_id, now, limits.budget_per_day.is_some())
            .await
            .map_err(|error| format!("could not read the runs of the last day: {error}"))?
    } else {
        Vec::new()
    };
    admit(&limits, record, &history, now)
}

/// The check itself, as a pure function. `history` holds the records of the other tasks.
pub(super) fn admit(
    limits: &FactoryLimits,
    record: &TaskRecord,
    history: &[TaskRecord],
    now: Seconds,
) -> Result<(), String> {
    let records: Vec<&TaskRecord> = history.iter().chain(std::iter::once(record)).collect();
    let usage = FactoryUsage::from_records(Some(record), &records, now);
    admit_run(limits, &usage).map_err(|stop| stop.summary(limits))
}

/// A missing record is outside the factory. An unreadable one leaves daily spending unknown.
async fn recent_records(
    adapter: &GitHubIssues,
    cx: &RunCx,
    current: &TaskId,
    now: Seconds,
    require_spend: bool,
) -> Result<Vec<TaskRecord>, ProviderError> {
    let since = format_utc(now.saturating_sub(DAY));
    let mut ids: Vec<TaskId> = adapter
        .in_flight(cx)
        .await?
        .into_iter()
        .map(|task| task.id)
        .collect();
    ids.extend(
        adapter
            .finished(cx, &since[..10])
            .await?
            .into_iter()
            .map(|task| task.id),
    );
    ids.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    ids.dedup();

    let mut records = Vec::new();
    for id in ids.into_iter().filter(|id| id != current) {
        match adapter.record_state(cx, &id).await? {
            RecordState::Read(record) => records.push(*record),
            RecordState::Unreadable(_) if require_spend => {
                return Err(ProviderError::Failed {
                    reason: format!(
                        "cannot check budget-per-day because task {} has an unreadable record. Inspect it before retrying.",
                        id.as_str()
                    ),
                });
            }
            RecordState::Missing | RecordState::Unreadable(_) => {}
        }
    }
    Ok(records)
}
