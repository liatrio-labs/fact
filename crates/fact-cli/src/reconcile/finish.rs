//! Only the workflow job, never a provider-side agent, can own an in-progress finish.
use fact_adapters::{ProjectToolProvider, ProviderError, RunCx, TaskId};
use fact_run::finish::{self, Recovery};
use fact_run::reconcile::PollTarget;
use fact_run::stage::fail_interrupted;
use fact_run::{Decision, Phase, Status, TaskRecord};

use super::{Entry, Facts, Poll, Report, Skipped, stale};
use crate::{stage, task, workflow};

pub(super) const WORKFLOW: &str = "github-actions";

struct Change {
    action: &'static str,
    record: TaskRecord,
    alert: Option<String>,
    retry: bool,
}

async fn inspect(
    facts: &Facts<'_>,
    record: &TaskRecord,
    cx: &RunCx,
    poll: &impl Poll,
    clock: &dyn Fn() -> u64,
) -> Option<Change> {
    let observed = match record.finish.as_ref() {
        Some(job) if job.matches(record) && !job.owner.is_empty() && job.requested_at.is_none() => {
            let target = PollTarget {
                stage: &record.stage,
                provider: WORKFLOW,
                run: &job.owner,
            };
            // An unavailable API and an unknown run both start the same durable interval.
            poll.status(cx, &target).await.unwrap_or(None)
        }
        _ => None,
    };
    let safe = facts
        .resolved
        .agents
        .iter()
        .find(|a| a.id == record.stage)
        .is_some_and(|agent| stage::can_resume(agent, record));
    let now = clock();
    let mut next = record.clone();
    let (action, alert, retry) = match finish::observe(record, observed.as_ref(), safe, now) {
        Recovery::Leave => return None,
        Recovery::Observe(since) => {
            next.finish.as_mut()?.unknown_since = since;
            ("finish-observed", None, false)
        }
        Recovery::Resume => {
            let job = next.finish.as_mut()?;
            job.requested_at = Some(now);
            job.unknown_since = None;
            next.log(&fact_run::time::format_utc(now), "finish_requested", "");
            ("finish-requested", None, true)
        }
        Recovery::Hold(reason) => {
            next = fail_interrupted(record, reason, now).ok()?;
            (
                "finish-held",
                Some(format!(
                    "Stage `{}` needs inspection. {reason}",
                    record.stage
                )),
                false,
            )
        }
    };
    Some(Change {
        action,
        record: next,
        alert,
        retry,
    })
}

/// Handle a definition mismatch or an interrupted finish before startup retries or catch-up.
pub(super) async fn handle(
    facts: &Facts<'_>,
    id: &TaskId,
    record: &TaskRecord,
    poll: &impl Poll,
    clock: &dyn Fn() -> u64,
    report: &mut Report,
) -> Result<bool, ProviderError> {
    if !matches!(
        record.status,
        Status::Running | Status::Waiting | Status::Queued
    ) || workflow::awaits_target(facts.shape, record)
    {
        return Ok(false);
    }
    let cx = RunCx::factory();
    let item = id.as_str().to_owned();
    let change = if let Err(why) =
        workflow::destination(facts.shape, &facts.workflow, &facts.repository, record)
    {
        if record.status == Status::Queued {
            report.skipped.push(Skipped {
                item,
                why: why.to_owned(),
            });
            return Ok(true);
        }
        Change {
            action: "workflow-paused",
            record: workflow::pause(record, why, clock()),
            alert: Some(why.to_owned()),
            retry: false,
        }
    } else if record.status == Status::Running
        && matches!(record.phase, Some(Phase::Outputs | Phase::HooksAfter))
    {
        let Some(change) = inspect(facts, record, &cx, poll, clock).await else {
            return Ok(true);
        };
        change
    } else {
        return Ok(false);
    };
    if !facts.dry_run {
        if let Some(why) = stale(facts, &cx, id, record).await? {
            report.skipped.push(Skipped {
                item,
                why: why.to_owned(),
            });
            return Ok(true);
        }
        if change.alert.is_none() && !change.retry {
            facts.adapter.write_record(&cx, id, &change.record).await?;
        } else {
            let decision = Decision {
                record: Some(change.record.clone()),
                replies: change.alert.into_iter().collect(),
                retrigger: change.retry,
                ..Decision::default()
            };
            task::apply(facts, id, &decision, Some(&change.record)).await?;
        }
    }
    report.changed.push(Entry {
        item,
        action: change.action,
        stage: change.record.stage,
        status: change.record.status.to_string(),
    });
    Ok(true)
}
