use std::time::Duration;

use proptest::prelude::*;

use super::*;
use crate::limits::RunLimits;
use crate::record::{Approval, MAX_EVENTS};
use crate::signal::{Context, Incoming, Permission, Person, Target, decide};

const NOW: Seconds = 1_796_200_000;

fn limits() -> RunLimits {
    RunLimits {
        timeout: Some(Duration::from_secs(600)),
        max_turns: Some(25),
        budget: None,
        cooldown: Some(Duration::from_secs(60)),
    }
}

fn config<'a>(routes: &'a [StageRoute<'a>]) -> StageConfig<'a> {
    StageConfig {
        id: "coder",
        provider: "claude-code-action",
        has_approval_before: false,
        has_approval_after: false,
        limits: limits(),
        routes,
    }
}

fn running(stage: &str) -> TaskRecord {
    TaskRecord::new("acme-web", "acme/web#7", stage)
}

#[test]
fn prepare_rejects_terminal_paused_failed_mismatched_and_duplicate_attempts() {
    let routes = [];
    let cfg = config(&routes);

    assert_eq!(
        decide_prepare(Some("coder"), None, &cfg, NOW),
        PrepareDecision::Ignore("the task is not in the factory".to_owned())
    );

    for status in [Status::Done, Status::Closed, Status::Paused, Status::Failed] {
        let mut rec = running("coder");
        rec.status = status;
        assert!(matches!(
            decide_prepare(Some("coder"), Some(&rec), &cfg, NOW),
            PrepareDecision::Ignore(_)
        ));
    }

    let other_stage = running("planner");
    assert!(matches!(
        decide_prepare(Some("coder"), Some(&other_stage), &cfg, NOW),
        PrepareDecision::Ignore(_)
    ));

    let rec = running("coder");
    assert!(matches!(
        decide_prepare(Some("planner"), Some(&rec), &cfg, NOW),
        PrepareDecision::Ignore(_)
    ));

    let mut finished = running("coder");
    finished.current_mut().attempts = 1;
    finished.current_mut().outcome = Some("done".to_owned());
    assert_eq!(
        decide_prepare(Some("coder"), Some(&finished), &cfg, NOW),
        PrepareDecision::Ignore("this attempt is already recorded as finished".to_owned())
    );
}

#[test]
fn prepare_agent_and_finish_enforce_phase_isolation() {
    let routes = [StageRoute {
        outcome: "done",
        to: "reviewer",
        max_loops: None,
    }];
    let mut cfg = config(&routes);
    cfg.has_approval_before = true;
    cfg.has_approval_after = true;

    let mut rec = running("coder");
    assert_eq!(
        decide_prepare(Some("coder"), Some(&rec), &cfg, NOW),
        PrepareDecision::AskApprovalBefore
    );
    // Agent cannot run before prepare moves into Phase::Agent.
    assert!(matches!(
        decide_agent(Some("coder"), Some(&rec), "coder"),
        AgentDecision::Ignore(_)
    ));

    // Step 4: ApprovalBefore -> Waiting
    rec = begin_approval_before(&rec, NOW).expect("approval_before");
    assert_eq!(rec.phase, Some(Phase::ApprovalBefore));
    assert_eq!(rec.status, Status::Waiting);

    // Signal approves gate -> status Running with approval_before filled.
    rec.status = Status::Running;
    rec.current_mut().approval_before = Some(Approval {
        by: "alice".to_owned(),
        at: format_utc(NOW + 10),
    });
    assert_eq!(
        decide_prepare(Some("coder"), Some(&rec), &cfg, NOW + 10),
        PrepareDecision::RunBeforeHooks
    );

    // Step 4+5 before hooks -> Agent
    rec = begin_hooks_before(&rec, NOW + 11).expect("hooks_before");
    let (rec_agent, next) =
        complete_before_hooks(&rec, true, None, &cfg, Some("fact/7-task"), NOW + 12)
            .expect("complete_before_hooks");
    assert_eq!(next, NextJob::Agent);
    assert_eq!(rec_agent.phase, Some(Phase::Agent));
    assert_eq!(rec_agent.agent_runs, 1);
    assert_eq!(
        decide_agent(Some("coder"), Some(&rec_agent), "coder"),
        AgentDecision::Run
    );
    // Another prepare trigger while Agent is running is ignored.
    assert!(matches!(
        decide_prepare(Some("coder"), Some(&rec_agent), &cfg, NOW + 15),
        PrepareDecision::Ignore(_)
    ));

    // Finish runs Outputs -> HooksAfter -> ApprovalAfter.
    assert_eq!(
        decide_finish(Some("coder"), Some(&rec_agent), "coder"),
        FinishDecision::ApplyAgentResult
    );
    let result = AgentResult {
        outcome: "done".to_owned(),
        summary: Some("Implemented feature".to_owned()),
        writes: vec![],
        cost_usd: Some(0.42),
        failure_reason: None,
    };
    let (with_outputs, ok) = begin_outputs(&rec_agent, &result, NOW + 30).expect("begin_outputs");
    assert!(ok);
    assert_eq!(with_outputs.phase, Some(Phase::Outputs));
    assert!((with_outputs.cost_usd_today - 0.42).abs() < f64::EPSILON);

    let with_after = begin_hooks_after(&with_outputs, vec![], NOW + 31).expect("hooks_after");
    let wait_after = complete_stage(&with_after, true, None, &cfg, NOW + 32).expect("wait_after");
    assert_eq!(wait_after.disposition, FinishDisposition::WaitApprovalAfter);
    assert_eq!(wait_after.record.phase, Some(Phase::ApprovalAfter));
    assert_eq!(wait_after.record.status, Status::Waiting);

    // ApprovalAfter approved by signal -> prepare passes straight to finish.
    let mut approved_after = wait_after.record;
    approved_after.status = Status::Running;
    approved_after.current_mut().approval_after = Some(Approval {
        by: "mia".to_owned(),
        at: format_utc(NOW + 40),
    });
    assert_eq!(
        decide_prepare(Some("coder"), Some(&approved_after), &cfg, NOW + 40),
        PrepareDecision::PassThroughFinish
    );
    assert_eq!(
        decide_finish(Some("coder"), Some(&approved_after), "coder"),
        FinishDecision::ResumeAfterApproval
    );

    let final_outcome =
        complete_stage(&approved_after, true, None, &cfg, NOW + 41).expect("complete");
    assert_eq!(final_outcome.disposition, FinishDisposition::TriggeredStage);
    assert_eq!(final_outcome.emitted_outcome.as_deref(), Some("coder.done"));
    assert_eq!(final_outcome.move_marker_to.as_deref(), Some("reviewer"));
    assert_eq!(final_outcome.record.stage, "reviewer");
    assert_eq!(final_outcome.record.phase, None);
    assert_eq!(final_outcome.record.attempt, 1);
}

#[test]
fn cooldown_defers_and_unqueues_once_elapsed() {
    let routes = [];
    let cfg = config(&routes);
    let mut rec = running("coder");
    rec.current_mut().last_run_ended_at = Some(format_utc(NOW));
    rec = begin_hooks_before(&rec, NOW + 10).expect("hooks_before");

    let (deferred, next) =
        complete_before_hooks(&rec, true, None, &cfg, None, NOW + 20).expect("defer");
    assert_eq!(next, NextJob::None);
    assert_eq!(deferred.status, Status::Queued);
    assert_eq!(deferred.phase, Some(Phase::HooksBefore));

    // Before cooldown (60s) -> prepare ignores.
    assert!(matches!(
        decide_prepare(Some("queued"), Some(&deferred), &cfg, NOW + 59),
        PrepareDecision::Ignore(_)
    ));

    // After cooldown -> prepare resumes HooksBefore and enters Agent.
    assert_eq!(
        decide_prepare(Some("queued"), Some(&deferred), &cfg, NOW + 60),
        PrepareDecision::RunBeforeHooks
    );
    let resumed = begin_hooks_before(&deferred, NOW + 60).expect("resume");
    let (agent_rec, next) =
        complete_before_hooks(&resumed, true, None, &cfg, None, NOW + 60).expect("enter");
    assert_eq!(next, NextJob::Agent);
    assert_eq!(agent_rec.status, Status::Running);
    assert_eq!(agent_rec.phase, Some(Phase::Agent));
}

#[test]
fn needs_info_pauses_and_resumes_cleanly_via_signal_reply() {
    let routes = [];
    let cfg = config(&routes);
    let mut rec = running("coder");
    rec = begin_hooks_before(&rec, NOW).expect("hooks_before");
    let (rec, _) = complete_before_hooks(&rec, true, None, &cfg, None, NOW + 1).expect("agent");

    let result = AgentResult {
        outcome: "needs-info".to_owned(),
        summary: Some("Which region?".to_owned()),
        writes: vec![],
        cost_usd: None,
        failure_reason: None,
    };
    let (rec, ok) = begin_outputs(&rec, &result, NOW + 10).expect("outputs");
    assert!(ok);
    let rec = begin_hooks_after(&rec, vec![], NOW + 11).expect("after");
    let wait = complete_stage(&rec, true, None, &cfg, NOW + 12).expect("wait");
    assert_eq!(wait.disposition, FinishDisposition::WaitNeedsInfo);
    assert_eq!(wait.record.status, Status::Waiting);
    assert_eq!(wait.record.phase, Some(Phase::Agent));

    // Human replies on issue -> signal::decide wakes it up.
    let cx = Context {
        factory: "acme-web",
        item: "acme/web#7",
        intake_stage: "coder",
        stages: &["coder"],
        queue_intake: false,
        gate: None,
        rejected_routes: false,
        changes_routes: false,
        now: NOW + 30,
        target: Target::Home,
        starts: &[],
    };
    let person = Person {
        login: "alice".to_owned(),
        permission: Permission::Write,
        approver: true,
    };
    let decision = decide(
        Some(&wait.record),
        &Incoming::Comment {
            by: person,
            trusted: true,
            body: "Use us-east-1.".to_owned(),
        },
        &cx,
    );
    assert!(decision.retrigger);
    let woken = decision.record.expect("woken");
    assert_eq!(woken.status, Status::Running);

    assert_eq!(
        decide_prepare(Some("coder"), Some(&woken), &cfg, NOW + 35),
        PrepareDecision::RunBeforeHooks
    );
    let restarted = begin_hooks_before(&woken, NOW + 36).expect("restart");
    assert_eq!(restarted.attempt, 2);
    assert_eq!(restarted.stages["coder"].outcome, None);
}

fn run_stage_pass(
    rec: &TaskRecord,
    cfg: &StageConfig<'_>,
    outcome: &str,
    t: Seconds,
) -> FinishOutcome {
    let rec = begin_hooks_before(rec, t).expect("hooks");
    let (rec, _) = complete_before_hooks(&rec, true, None, cfg, None, t + 1).expect("agent");
    let (rec, _) = begin_outputs(
        &rec,
        &AgentResult {
            outcome: outcome.to_owned(),
            summary: Some("step".to_owned()),
            writes: vec![],
            cost_usd: None,
            failure_reason: None,
        },
        t + 4,
    )
    .expect("outputs");
    let rec = begin_hooks_after(&rec, vec![], t + 5).expect("after");
    complete_stage(&rec, true, None, cfg, t + 6).expect("complete")
}

#[test]
fn review_loop_enforces_max_loops_and_clears_stale_gate_state() {
    let coder_routes = [StageRoute {
        outcome: "done",
        to: "reviewer",
        max_loops: None,
    }];
    let reviewer_routes = [StageRoute {
        outcome: "changes-requested",
        to: "coder",
        max_loops: Some(1),
    }];
    let coder_cfg = StageConfig {
        id: "coder",
        provider: "claude-code-action",
        has_approval_before: true,
        has_approval_after: false,
        limits: limits(),
        routes: &coder_routes,
    };
    let reviewer_cfg = StageConfig {
        id: "reviewer",
        provider: "claude-code-action",
        has_approval_before: false,
        has_approval_after: false,
        limits: limits(),
        routes: &reviewer_routes,
    };

    // Pass 1: coder -> reviewer -> changes-requested -> coder (firing #1 allowed).
    let mut rec = running("coder");
    rec.current_mut().approval_before = Some(Approval {
        by: "alice".to_owned(),
        at: format_utc(NOW),
    });
    let to_reviewer = run_stage_pass(&rec, &coder_cfg, "done", NOW + 1);
    assert_eq!(to_reviewer.record.stage, "reviewer");

    let back_to_coder = run_stage_pass(
        &to_reviewer.record,
        &reviewer_cfg,
        "changes-requested",
        NOW + 10,
    );
    assert_eq!(back_to_coder.disposition, FinishDisposition::TriggeredStage);
    assert_eq!(back_to_coder.record.stage, "coder");
    assert_eq!(back_to_coder.record.attempt, 2);

    // Coder attempt 2 must require fresh approval_before instead of reusing attempt 1's approval.
    let reentered = begin_hooks_before(&back_to_coder.record, NOW + 100).expect("reenter");
    assert_eq!(reentered.stages["coder"].approval_before, None);

    // Complete coder attempt 2 -> reviewer -> changes-requested again (firing #2 exceeds max-loops: 1).
    let mut to_rev2 = run_stage_pass(&reentered, &coder_cfg, "done", NOW + 101);
    for _ in 0..MAX_EVENTS {
        to_rev2
            .record
            .log(&format_utc(NOW + 108), "commented", "alice");
    }
    let saved = serde_json::to_string(&to_rev2.record).expect("saved");
    let restored = serde_json::from_str(&saved).expect("restored");
    let capped = run_stage_pass(&restored, &reviewer_cfg, "changes-requested", NOW + 110);
    assert_eq!(capped.disposition, FinishDisposition::Failed);
    assert_eq!(capped.record.status, Status::Failed);
    assert_eq!(capped.move_marker_to, None);
    assert_eq!(capped.record.route_counts, to_rev2.record.route_counts);
    assert!(
        capped.record.stages["reviewer"]
            .summary
            .as_deref()
            .is_some_and(|s| s.contains("max-loops"))
    );
}

#[test]
fn legacy_edge_counts_are_recovered_before_rotation_and_kept_per_route() {
    let bounded = [
        StageRoute {
            outcome: "done",
            to: "reviewer",
            max_loops: Some(2),
        },
        StageRoute {
            outcome: "rejected",
            to: "reviewer",
            max_loops: Some(1),
        },
    ];
    let cfg = config(&bounded);
    let mut record = running("coder");
    record.log(&format_utc(NOW), "edge:coder.done->reviewer", "");
    record.log(&format_utc(NOW), "edge:coder.done->planner", "");
    for _ in 0..MAX_EVENTS - 3 {
        record.log(&format_utc(NOW), "commented", "alice");
    }
    assert_eq!(record.route_counts, None);
    let crossed = run_stage_pass(&record, &cfg, "done", NOW + 10);
    assert_eq!(crossed.move_marker_to.as_deref(), Some("reviewer"));
    let counts = crossed.record.route_counts.expect("migrated");
    assert_eq!(counts["edge:coder.done->reviewer"], 2);
    assert_eq!(counts["edge:coder.done->planner"], 1);

    let other = run_stage_pass(&record, &cfg, "rejected", NOW + 10);
    assert_eq!(other.move_marker_to.as_deref(), Some("reviewer"));
    let counts = other.record.route_counts.expect("migrated");
    assert_eq!(counts["edge:coder.done->reviewer"], 1);
    assert_eq!(counts["edge:coder.rejected->reviewer"], 1);
}

#[test]
fn an_already_full_legacy_log_holds_a_bounded_route_but_permits_an_unbounded_one() {
    let mut record = running("coder");
    record.events =
        vec![crate::LogEntry(format_utc(NOW), "commented".into(), "alice".into()); MAX_EVENTS];
    let routes = [
        StageRoute {
            outcome: "done",
            to: "reviewer",
            max_loops: Some(2),
        },
        StageRoute {
            outcome: "rejected",
            to: "planner",
            max_loops: None,
        },
    ];
    let cfg = config(&routes);
    let held = run_stage_pass(&record, &cfg, "done", NOW + 10);
    assert_eq!(held.disposition, FinishDisposition::Failed);
    assert_eq!(held.move_marker_to, None);
    assert_eq!(held.record.route_counts, None);
    insta::assert_snapshot!(
        held.record.stages["coder"].summary.as_deref().expect("inspection reason"),
        @"cannot check max-loops (2) on coder.done -> reviewer because history is incomplete. Inspect the task before retrying."
    );
    let accepted = run_stage_pass(&record, &cfg, "rejected", NOW + 10);
    assert_eq!(accepted.move_marker_to.as_deref(), Some("planner"));
    assert_eq!(accepted.record.route_counts, None);
}

#[test]
fn replay_of_a_success_or_limit_hit_cannot_move_or_replace_its_charge() {
    let mut record = running("coder");
    record.phase = Some(Phase::Agent);
    let mut result = AgentResult {
        outcome: "done".into(),
        summary: None,
        writes: vec![],
        cost_usd: Some(0.004),
        failure_reason: None,
    };
    for reason in [None, Some("budget".to_owned())] {
        result.failure_reason = reason;
        let (first, proceed) = begin_outputs(&record, &result, NOW).expect("receipt");
        assert_eq!(proceed, result.failure_reason.is_none());
        let saved = serde_json::to_string(&first).expect("saved");
        let restored = serde_json::from_str(&saved).expect("restored");
        let (again, _) = begin_outputs(&restored, &result, NOW + 1).expect("replay");
        assert_eq!(again, first);
        let mut second = TaskRecord::new("acme-web", "acme/web#8", "coder");
        second.record_charge(NOW, 0.004);
        let usage = |now| crate::FactoryUsage::from_records(None, &[&again, &second], now);
        assert_eq!(
            usage(NOW + 86_400)
                .spend_today
                .expect("two receipts")
                .cents(),
            1
        );
        assert_eq!(usage(NOW + 86_401).spend_today, None);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolFault {
    Step1Credentials,
    Step2Read,
    Step3Decide,
    Step4WriteIntentHooksBefore,
    Step4WriteIntentAgent,
    Step5CrashBeforeFinish,
    Step5CrashPastDeadlineMissing,
    Step5CrashPastDeadlineActive,
    Step5CrashPastDeadlineFinished,
    Step6aCrashInOutputs,
    Step6aCrashInHooksAfter,
    Step6bCrashBeforeMarkerMove,
}

fn crashed_state(
    fault: ProtocolFault,
    cfg: &StageConfig<'_>,
) -> (&'static str, TaskRecord, ProviderRunState, Seconds) {
    let initial = running("coder");
    let agent_result = AgentResult {
        outcome: "done".to_owned(),
        summary: Some("Finished".to_owned()),
        writes: vec![],
        cost_usd: Some(0.25),
        failure_reason: None,
    };
    let entered_agent = |rec: &TaskRecord| {
        let rec = begin_hooks_before(rec, NOW).expect("hooks");
        complete_before_hooks(&rec, true, None, cfg, None, NOW + 1)
            .expect("agent")
            .0
    };
    match fault {
        ProtocolFault::Step1Credentials | ProtocolFault::Step2Read | ProtocolFault::Step3Decide => {
            ("coder", initial, ProviderRunState::Missing, NOW + 5)
        }
        ProtocolFault::Step4WriteIntentHooksBefore => (
            "coder",
            begin_hooks_before(&initial, NOW).expect("hooks"),
            ProviderRunState::Missing,
            NOW + 5,
        ),
        ProtocolFault::Step4WriteIntentAgent => (
            "coder",
            entered_agent(&initial),
            ProviderRunState::Missing,
            NOW + 5,
        ),
        ProtocolFault::Step5CrashBeforeFinish => (
            "coder",
            entered_agent(&initial),
            ProviderRunState::Active,
            NOW + 100,
        ),
        ProtocolFault::Step5CrashPastDeadlineMissing => (
            "coder",
            entered_agent(&initial),
            ProviderRunState::Missing,
            NOW + 700,
        ),
        ProtocolFault::Step5CrashPastDeadlineActive => (
            "coder",
            entered_agent(&initial),
            ProviderRunState::Active,
            NOW + 700,
        ),
        ProtocolFault::Step5CrashPastDeadlineFinished => (
            "coder",
            entered_agent(&initial),
            ProviderRunState::Finished(agent_result),
            NOW + 700,
        ),
        ProtocolFault::Step6aCrashInOutputs => {
            let (rec, _) =
                begin_outputs(&entered_agent(&initial), &agent_result, NOW + 20).expect("outputs");
            (
                "coder",
                rec,
                ProviderRunState::Finished(agent_result),
                NOW + 30,
            )
        }
        ProtocolFault::Step6aCrashInHooksAfter => {
            let (rec, _) =
                begin_outputs(&entered_agent(&initial), &agent_result, NOW + 20).expect("outputs");
            let rec = begin_hooks_after(&rec, vec![], NOW + 21).expect("after");
            (
                "coder",
                rec,
                ProviderRunState::Finished(agent_result),
                NOW + 30,
            )
        }
        ProtocolFault::Step6bCrashBeforeMarkerMove => {
            let (rec, _) =
                begin_outputs(&entered_agent(&initial), &agent_result, NOW + 20).expect("outputs");
            let rec = begin_hooks_after(&rec, vec![], NOW + 21).expect("after");
            let done = complete_stage(&rec, true, None, cfg, NOW + 22).expect("complete");
            (
                "coder",
                done.record,
                ProviderRunState::Finished(agent_result),
                NOW + 30,
            )
        }
    }
}

#[test]
fn fault_injection_at_every_protocol_step_reconciles_cleanly() {
    let routes = [StageRoute {
        outcome: "done",
        to: "reviewer",
        max_loops: None,
    }];
    let cfg = config(&routes);

    for fault in [
        ProtocolFault::Step1Credentials,
        ProtocolFault::Step2Read,
        ProtocolFault::Step3Decide,
        ProtocolFault::Step4WriteIntentHooksBefore,
        ProtocolFault::Step4WriteIntentAgent,
        ProtocolFault::Step5CrashBeforeFinish,
        ProtocolFault::Step5CrashPastDeadlineMissing,
        ProtocolFault::Step5CrashPastDeadlineActive,
        ProtocolFault::Step5CrashPastDeadlineFinished,
        ProtocolFault::Step6aCrashInOutputs,
        ProtocolFault::Step6aCrashInHooksAfter,
        ProtocolFault::Step6bCrashBeforeMarkerMove,
    ] {
        let (marker, persisted, provider_state, check_now) = crashed_state(fault, &cfg);
        let action = reconcile_interrupted(
            Some(marker),
            Some(&persisted),
            &cfg,
            &provider_state,
            check_now,
        )
        .expect("reconcile succeeds");

        match fault {
            ProtocolFault::Step1Credentials
            | ProtocolFault::Step2Read
            | ProtocolFault::Step3Decide
            | ProtocolFault::Step4WriteIntentHooksBefore
            | ProtocolFault::Step4WriteIntentAgent => assert_eq!(
                action,
                ReconcileAction::Retrigger {
                    stage: "coder".to_owned()
                },
                "{fault:?}"
            ),
            ProtocolFault::Step5CrashBeforeFinish => {
                assert_eq!(action, ReconcileAction::Nothing, "{fault:?}");
            }
            ProtocolFault::Step5CrashPastDeadlineMissing => match action {
                ReconcileAction::Fail { record, reason } => {
                    assert_eq!(reason, "interrupted");
                    assert_eq!(record.status, Status::Failed);
                }
                other => panic!("{fault:?}: unexpected {other:?}"),
            },
            ProtocolFault::Step5CrashPastDeadlineActive => match action {
                ReconcileAction::Fail { record, reason } => {
                    assert_eq!(reason, "timeout");
                    assert_eq!(record.status, Status::Failed);
                }
                other => panic!("{fault:?}: unexpected {other:?}"),
            },
            ProtocolFault::Step6aCrashInOutputs => match action {
                ReconcileAction::Fail { record, reason } => {
                    assert_eq!(reason, OUTPUTS_CUT_OFF);
                    assert_eq!(record.status, Status::Failed);
                    assert_eq!(record.phase, None);
                }
                other => panic!("{fault:?}: unexpected {other:?}"),
            },
            ProtocolFault::Step5CrashPastDeadlineFinished
            | ProtocolFault::Step6aCrashInHooksAfter => match action {
                ReconcileAction::Complete { finish } => {
                    assert_eq!(finish.disposition, FinishDisposition::TriggeredStage);
                    assert_eq!(finish.move_marker_to.as_deref(), Some("reviewer"));
                }
                other => panic!("{fault:?}: unexpected {other:?}"),
            },
            ProtocolFault::Step6bCrashBeforeMarkerMove => assert_eq!(
                action,
                ReconcileAction::MoveMarker {
                    to: "reviewer".to_owned()
                }
            ),
        }
    }
}

fn any_phase() -> impl Strategy<Value = Option<Phase>> {
    prop_oneof![
        Just(None),
        Just(Some(Phase::ApprovalBefore)),
        Just(Some(Phase::HooksBefore)),
        Just(Some(Phase::Agent)),
        Just(Some(Phase::Outputs)),
        Just(Some(Phase::HooksAfter)),
        Just(Some(Phase::ApprovalAfter)),
    ]
}

fn any_status() -> impl Strategy<Value = Status> {
    prop::sample::select(vec![
        Status::Queued,
        Status::Running,
        Status::Waiting,
        Status::Failed,
        Status::Paused,
        Status::Done,
        Status::Closed,
    ])
}

proptest! {
    #[test]
    fn agent_only_runs_when_stage_status_phase_and_marker_all_match(
        stage in prop::sample::select(vec!["coder", "reviewer"]),
        marker in prop::sample::select(vec![None, Some("coder"), Some("reviewer"), Some("queued")]),
        phase in any_phase(),
        status in any_status(),
    ) {
        let mut rec = running(stage);
        rec.phase = phase;
        rec.status = status;
        let decision = decide_agent(marker, Some(&rec), "coder");
        let expected_ok = stage == "coder"
            && status == Status::Running
            && phase == Some(Phase::Agent)
            && matches!(marker, None | Some("coder" | "queued"));
        prop_assert_eq!(decision == AgentDecision::Run, expected_ok);
    }

    #[test]
    fn reconcile_is_always_defined_and_safe(
        phase in any_phase(),
        status in any_status(),
        elapsed in 0u64..1200,
    ) {
        let routes = [StageRoute {
            outcome: "done",
            to: "reviewer",
            max_loops: None,
        }];
        let cfg = config(&routes);
        let mut rec = running("coder");
        rec.phase = phase;
        rec.status = status;
        rec.current_mut().started_at = Some(format_utc(NOW));
        rec.current_mut().deadline = Some(format_utc(NOW + 600));
        if phase == Some(Phase::Outputs) || phase == Some(Phase::HooksAfter) {
            rec.current_mut().outcome = Some("done".to_owned());
        }
        let action = reconcile_interrupted(
            Some("coder"),
            Some(&rec),
            &cfg,
            &ProviderRunState::Missing,
            NOW + elapsed,
        )
        .expect("reconcile never fails on valid record");

        if status.is_terminal() || matches!(status, Status::Paused | Status::Failed) {
            prop_assert_eq!(action, ReconcileAction::Nothing);
        }
    }
}

#[test]
fn a_new_attempt_of_a_looped_stage_starts_with_no_writes() {
    let mut finished = running("coder");
    finished.phase = None;
    finished.attempt = 2;
    let current = finished.current_mut();
    current.attempts = 1;
    current.outcome = Some("changes-requested".to_owned());
    current.writes.push(WriteRecord {
        kind: "comment".to_owned(),
        id: Some("2291".to_owned()),
        applied: true,
        staged: false,
        rejected: None,
    });

    let next = begin_hooks_before(&finished, NOW).expect("second attempt starts");

    assert_eq!(next.attempt, 2);
    assert_eq!(next.stages["coder"].writes.len(), 0);
}
