use std::time::Duration;

use super::*;
use crate::phase::Phase;
use crate::record::StageRecord;

const NOW: Seconds = 1_796_000_000;

fn at(seconds_ago: Seconds) -> String {
    format_utc(NOW - seconds_ago)
}

fn limits(cooldown: Option<u64>) -> RunLimits {
    RunLimits {
        cooldown: cooldown.map(Duration::from_secs),
        ..RunLimits::default()
    }
}

fn record(status: Status) -> TaskRecord {
    let mut record = TaskRecord::new("acme", "7", "coder");
    record.status = status;
    record
}

fn with_stage(mut record: TaskRecord, stage: StageRecord) -> TaskRecord {
    record.phase = Some(Phase::Agent);
    record.stages.insert("coder".to_owned(), stage);
    record
}

fn seen<'a>(record: &'a TaskRecord, limits: &'a RunLimits, room: bool) -> Seen<'a> {
    Seen {
        record,
        limits,
        room,
        polled: None,
        now: NOW,
    }
}

fn polled(record: &TaskRecord, state: &Polled) -> Reconciled {
    decide(&Seen {
        polled: Some(state),
        ..seen(record, &limits(Some(60)), true)
    })
}

/// A task running in the agent phase, with the run that the stage runner records.
fn with_run(deadline_ago: Option<Seconds>, ahead: Seconds) -> TaskRecord {
    with_stage(
        record(Status::Running),
        StageRecord {
            started_at: Some(at(600)),
            deadline: Some(deadline_ago.map_or_else(|| format_utc(NOW + ahead), at)),
            provider: Some("cursor".to_owned()),
            run: Some("bc-1".to_owned()),
            ..StageRecord::default()
        },
    )
}

fn run(record: &TaskRecord) -> Reconciled {
    decide(&seen(record, &limits(Some(60)), true))
}

#[test]
fn a_running_stage_past_its_deadline_fails_with_a_reason_and_a_reply() {
    let record = with_stage(
        record(Status::Running),
        StageRecord {
            started_at: Some(at(3600)),
            deadline: Some(at(60)),
            ..StageRecord::default()
        },
    );
    let done = run(&record);
    assert_eq!(done.action, Some(Action::TimedOut));
    let next = done.decision.record.expect("a record");
    assert_eq!(next.status, Status::Failed);
    assert_eq!(next.stages["coder"].last_run_ended_at, Some(at(0)));
    assert_eq!(next.events.last().map(|e| e.1.as_str()), Some("timeout"));
    assert!(done.decision.replies[0].contains("/fact retry"));
    assert!(!done.decision.retrigger);
}

#[test]
fn a_deadline_of_an_earlier_run_does_not_time_out_a_retried_task() {
    let mut retried = with_stage(
        record(Status::Running),
        StageRecord {
            started_at: Some(at(7200)),
            deadline: Some(at(3600)),
            ..StageRecord::default()
        },
    );
    retried.attempt = 2;
    retried.phase = None;
    retried.log(&at(30), "retry", "wendy");
    assert_eq!(run(&retried).action, None);
    for phase in [Phase::ApprovalAfter, Phase::HooksAfter, Phase::Outputs] {
        retried.phase = Some(phase);
        assert_eq!(run(&retried).action, None, "{phase:?}");
    }
}

#[test]
fn a_running_stage_before_its_deadline_is_left_alone() {
    let record = with_stage(
        record(Status::Running),
        StageRecord {
            started_at: Some(at(600)),
            deadline: Some(format_utc(NOW + 600)),
            ..StageRecord::default()
        },
    );
    assert_eq!(run(&record).action, None);
}

#[test]
fn the_deadline_is_judged_at_the_second() {
    let record = with_stage(
        record(Status::Running),
        StageRecord {
            started_at: Some(at(600)),
            deadline: Some(at(0)),
            ..StageRecord::default()
        },
    );
    assert_eq!(run(&record).action, Some(Action::TimedOut));
}

#[test]
fn a_running_task_with_no_run_and_a_recent_start_is_given_time() {
    let mut record = record(Status::Running);
    record.log(&at(60), "intake", "wendy");
    assert_eq!(run(&record).action, None);
}

#[test]
fn a_running_task_with_no_run_for_too_long_starts_its_job_again() {
    let mut record = record(Status::Running);
    record.log(&at(STARTUP_GRACE), "intake", "wendy");
    let done = run(&record);
    assert_eq!(done.action, Some(Action::Restarted));
    assert!(done.decision.retrigger);
    let next = done.decision.record.expect("a record");
    assert_eq!(next.status, Status::Running);
    assert_eq!(next.events.last().map(|e| e.1.as_str()), Some("restarted"));
}

#[test]
fn the_restart_is_given_its_own_grace_before_the_next() {
    let mut record = record(Status::Running);
    record.log(&at(STARTUP_GRACE * 3), "intake", "wendy");
    record.log(&at(60), "restarted", "");
    assert_eq!(run(&record).action, None);
}

#[test]
fn a_job_that_never_starts_fails_the_task_as_interrupted() {
    let mut record = record(Status::Running);
    record.log(&at(STARTUP_GRACE * 4), "intake", "wendy");
    for tries in 1..=MAX_RESTARTS {
        record.log(&at(STARTUP_GRACE * (4 - tries as u64)), "restarted", "");
    }
    let done = run(&record);
    assert_eq!(done.action, Some(Action::Interrupted));
    let next = done.decision.record.expect("a record");
    assert_eq!(next.status, Status::Failed);
    assert_eq!(
        next.events.last().map(|e| e.1.as_str()),
        Some("interrupted")
    );
    assert!(done.decision.replies[0].contains("did not start"));
}

#[test]
fn a_restart_count_stops_at_an_event_that_is_not_a_restart() {
    let mut record = record(Status::Running);
    for _ in 0..MAX_RESTARTS {
        record.log(&at(STARTUP_GRACE * 5), "restarted", "");
    }
    record.log(&at(STARTUP_GRACE * 2), "retry", "wendy");
    assert_eq!(run(&record).action, Some(Action::Restarted));
}

#[test]
fn a_running_task_with_a_recorded_run_is_left_alone() {
    let mut record = with_stage(
        record(Status::Running),
        StageRecord {
            started_at: Some(at(7200)),
            ..StageRecord::default()
        },
    );
    record.log(&at(7200), "intake", "wendy");
    assert_eq!(run(&record).action, None);
}

#[test]
fn a_queued_task_starts_when_there_is_room_and_no_cooldown() {
    let record = record(Status::Queued);
    let done = run(&record);
    assert_eq!(done.action, Some(Action::Started));
    assert!(done.decision.retrigger);
    assert_eq!(
        done.decision.record.map(|r| r.status),
        Some(Status::Running)
    );
}

#[test]
fn a_queued_task_waits_when_the_factory_is_full() {
    let record = record(Status::Queued);
    let done = decide(&seen(&record, &limits(Some(60)), false));
    assert_eq!(done.action, None);
    assert_eq!(done.decision, Decision::default());
}

#[test]
fn a_queued_task_waits_for_its_cooldown() {
    let fresh = with_stage(
        record(Status::Queued),
        StageRecord {
            last_run_ended_at: Some(at(30)),
            ..StageRecord::default()
        },
    );
    assert_eq!(run(&fresh).action, None);
    let over = with_stage(
        record(Status::Queued),
        StageRecord {
            last_run_ended_at: Some(at(60)),
            ..StageRecord::default()
        },
    );
    assert_eq!(run(&over).action, Some(Action::Started));
}

#[test]
fn no_cooldown_means_a_queued_task_starts_at_once() {
    let record = with_stage(
        record(Status::Queued),
        StageRecord {
            last_run_ended_at: Some(at(0)),
            ..StageRecord::default()
        },
    );
    let done = decide(&seen(&record, &limits(None), true));
    assert_eq!(done.action, Some(Action::Started));
}

#[test]
fn tasks_that_wait_for_a_person_or_are_finished_are_left_alone() {
    for status in [
        Status::Waiting,
        Status::Paused,
        Status::Failed,
        Status::Done,
        Status::Closed,
    ] {
        let mut stale = with_stage(
            record(status),
            StageRecord {
                deadline: Some(at(3600)),
                ..StageRecord::default()
            },
        );
        stale.log(&at(86_400), "intake", "wendy");
        assert_eq!(run(&stale).action, None, "{status}");
    }
}

#[test]
fn deciding_twice_on_the_result_changes_nothing_more() {
    let mut start = record(Status::Running);
    start.log(&at(STARTUP_GRACE), "intake", "wendy");
    let first = run(&start).decision.record.expect("a record");
    assert_eq!(run(&first).action, None);
    let failed = {
        let timed = with_stage(
            record(Status::Running),
            StageRecord {
                deadline: Some(at(1)),
                ..StageRecord::default()
            },
        );
        run(&timed).decision.record.expect("a record")
    };
    assert_eq!(run(&failed).action, None);
}

#[test]
fn only_a_running_agent_phase_with_a_provider_and_a_run_is_polled() {
    let running = with_run(None, 1800);
    assert_eq!(
        pollable(&running),
        Some(PollTarget {
            stage: &running.stage,
            provider: "cursor",
            run: "bc-1"
        })
    );
    let mut other_phase = running.clone();
    other_phase.phase = Some(Phase::Outputs);
    assert_eq!(pollable(&other_phase), None);
    let mut queued = running.clone();
    queued.status = Status::Queued;
    assert_eq!(pollable(&queued), None);
    for blank in [
        StageRecord {
            run: None,
            ..running.stages["coder"].clone()
        },
        StageRecord {
            run: Some(String::new()),
            ..running.stages["coder"].clone()
        },
        StageRecord {
            provider: None,
            ..running.stages["coder"].clone()
        },
    ] {
        assert_eq!(pollable(&with_stage(record(Status::Running), blank)), None);
    }
}

#[test]
fn a_run_that_the_provider_says_failed_fails_the_stage_with_the_reason() {
    let record = with_run(None, 1800);
    let why = Polled::Failed("the budget of the automation ran out\nsecond line".to_owned());
    let done = polled(&record, &why);
    assert_eq!(done.action, Some(Action::RunFailed));
    assert!(!done.cancel_run);
    let next = done.decision.record.expect("a record");
    assert_eq!(next.status, Status::Failed);
    assert_eq!(next.stages["coder"].last_run_ended_at, Some(at(0)));
    assert_eq!(next.events.last().map(|e| e.1.as_str()), Some("run_failed"));
    let reply = &done.decision.replies[0];
    assert!(
        reply.contains("the budget of the automation ran out"),
        "{reply}"
    );
    assert!(!reply.contains("second line"), "{reply}");
    assert!(reply.contains("/fact retry"), "{reply}");
}

#[test]
fn a_long_reason_from_the_provider_is_cut() {
    let record = with_run(None, 1800);
    let done = polled(&record, &Polled::Failed("x".repeat(5000)));
    let reply = &done.decision.replies[0];
    assert!(reply.len() < 600, "{}", reply.len());
    assert!(reply.contains("..."), "{reply}");
}

#[test]
fn a_run_that_was_stopped_at_the_provider_fails_the_stage_as_cancelled() {
    let record = with_run(None, 1800);
    let done = polled(&record, &Polled::Cancelled);
    assert_eq!(done.action, Some(Action::RunCancelled));
    let next = done.decision.record.expect("a record");
    assert_eq!(next.status, Status::Failed);
    assert_eq!(next.events.last().map(|e| e.1.as_str()), Some("cancelled"));
    assert!(done.decision.replies[0].contains("stopped at its provider"));
}

#[test]
fn a_run_that_is_still_working_is_left_alone_before_its_deadline() {
    let record = with_run(None, 1800);
    let done = polled(&record, &Polled::Active);
    assert_eq!(done.action, None);
    assert!(!done.cancel_run);
    assert_eq!(done.decision, Decision::default());
}

#[test]
fn a_run_that_is_still_working_past_the_deadline_is_stopped_and_the_stage_times_out() {
    let record = with_run(Some(60), 0);
    let done = polled(&record, &Polled::Active);
    assert_eq!(done.action, Some(Action::TimedOut));
    assert!(done.cancel_run);
    let next = done.decision.record.expect("a record");
    assert_eq!(next.status, Status::Failed);
    assert_eq!(next.events.last().map(|e| e.1.as_str()), Some("timeout"));
    assert!(done.decision.replies[0].contains("asked the provider to stop"));
}

#[test]
fn without_an_answer_from_the_provider_a_late_stage_times_out_without_a_stop() {
    let done = run(&with_run(Some(60), 0));
    assert_eq!(done.action, Some(Action::TimedOut));
    assert!(!done.cancel_run);
    assert!(done.decision.replies[0].contains("cannot tell whether the agent finished"));
}

#[test]
fn a_run_that_finished_waits_for_its_finish_job_until_the_deadline() {
    let waiting = polled(&with_run(None, 1800), &Polled::Finished);
    assert_eq!(waiting.action, None);
    assert_eq!(waiting.decision, Decision::default());
    let lost = polled(&with_run(Some(60), 0), &Polled::Finished);
    assert_eq!(lost.action, Some(Action::Interrupted));
    assert!(!lost.cancel_run);
    let next = lost.decision.record.expect("a record");
    assert_eq!(next.status, Status::Failed);
    assert_eq!(
        next.events.last().map(|e| e.1.as_str()),
        Some("interrupted")
    );
    assert!(lost.decision.replies[0].contains("never applied"));
}

#[test]
fn the_words_of_the_new_actions_are_stable() {
    assert_eq!(Action::RunFailed.word(), "run-failed");
    assert_eq!(Action::RunCancelled.word(), "run-cancelled");
}
