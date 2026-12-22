use super::*;

const STAGES: &[&str] = &["planner", "coder", "reviewer"];

fn person(login: &str, permission: Permission) -> Person {
    Person {
        login: login.to_owned(),
        permission,
        approver: true,
    }
}

fn writer() -> Person {
    person("wendy", Permission::Write)
}

fn cx(gate: Option<&Gate>) -> Context<'_> {
    Context {
        factory: "acme",
        item: "acme/app#7",
        intake_stage: "planner",
        stages: STAGES,
        queue_intake: false,
        gate,
        rejected_routes: false,
        changes_routes: false,
        now: 1_796_000_000,
        target: Target::Home,
        starts: &[("triage", "planner")],
    }
}

fn comment(by: Person, trusted: bool, body: &str) -> Incoming {
    Incoming::Comment {
        by,
        trusted,
        body: body.to_owned(),
    }
}

fn waiting(phase: Phase) -> TaskRecord {
    let mut record = TaskRecord::new("acme", "acme/app#7", "coder");
    record.status = Status::Waiting;
    record.phase = Some(phase);
    record
}

fn gate(wait_for: WaitFor) -> Gate {
    Gate {
        wait_for,
        min_role: Permission::Write,
    }
}

#[test]
fn commands_parse_from_the_start_of_a_line() {
    assert_eq!(Command::parse("/fact approve"), Some(Command::Approve));
    assert_eq!(
        Command::parse("looks good\n  /fact reject because"),
        Some(Command::Reject)
    );
    assert_eq!(
        Command::parse("/fact ship-it"),
        Some(Command::Other("ship-it".into()))
    );
    assert_eq!(Command::parse("please /fact approve"), None);
    assert_eq!(Command::parse("/mwapprove"), None);
    assert_eq!(Command::parse("/fact"), None);
    assert_eq!(Command::parse("/FACT approve"), None);
}

#[test]
fn permissions_order_and_parse() {
    assert!(Permission::Maintain > Permission::Write);
    assert!(Permission::Write > Permission::Read);
    for p in [
        Permission::None,
        Permission::Read,
        Permission::Write,
        Permission::Maintain,
        Permission::Admin,
    ] {
        assert_eq!(Permission::parse(p.as_str()), Some(p));
    }
    assert_eq!(Permission::parse("owner"), None);
}

#[test]
fn intake_by_a_writer_starts_the_task() {
    let d = decide(None, &Incoming::Intake { by: writer() }, &cx(None));
    let record = d.record.expect("a record");
    assert_eq!(
        (record.stage.as_str(), record.status),
        ("planner", Status::Running)
    );
    assert!(d.retrigger);
    assert_eq!(d.replies.len(), 0);
    assert_eq!(record.events.len(), 1);
}

#[test]
fn intake_below_write_is_refused_with_a_reason() {
    let d = decide(
        None,
        &Incoming::Intake {
            by: person("rae", Permission::Read),
        },
        &cx(None),
    );
    assert!(d.record.is_none());
    assert!(d.replies[0].contains("@rae needs write access"));
}

#[test]
fn intake_at_capacity_queues() {
    let mut context = cx(None);
    context.queue_intake = true;
    let d = decide(None, &Incoming::Intake { by: writer() }, &context);
    assert_eq!(d.record.expect("record").status, Status::Queued);
    assert!(!d.retrigger);
    assert!(d.replies[0].contains("queued"));
}

fn target_of(record: &TaskRecord) -> Option<&str> {
    record.target.as_deref()
}

#[test]
fn intake_for_one_repository_records_it() {
    let mut context = cx(None);
    context.target = Target::One("acme/api");
    let d = decide(None, &Incoming::Intake { by: writer() }, &context);
    let record = d.record.expect("a record");
    assert_eq!(target_of(&record), Some("acme/api"));
    assert_eq!(record.status, Status::Running);
    assert!(d.retrigger);
}

#[test]
fn intake_without_a_repository_waits_and_lists_the_choices() {
    let choices = ["fact:repo:api".to_owned(), "fact:repo:docs".to_owned()];
    let mut context = cx(None);
    context.target = Target::Missing(&choices);
    let d = decide(None, &Incoming::Intake { by: writer() }, &context);
    let record = d.record.expect("a record");
    assert_eq!((record.status, target_of(&record)), (Status::Waiting, None));
    assert!(!d.retrigger);
    assert!(d.replies[0].contains("`fact:repo:api`") && d.replies[0].contains("`fact:repo:docs`"));
}

fn without_repository() -> TaskRecord {
    let mut record = TaskRecord::new("acme", "acme/app#7", "planner");
    record.status = Status::Waiting;
    record
}

fn chosen(by: Person) -> Incoming {
    Incoming::Target {
        by,
        repository: "acme/docs".to_owned(),
    }
}

#[test]
fn a_writer_who_chooses_the_repository_starts_the_task() {
    let record = without_repository();
    let d = decide(Some(&record), &chosen(writer()), &cx(None));
    let next = d.record.expect("a record");
    assert_eq!(target_of(&next), Some("acme/docs"));
    assert_eq!(next.status, Status::Running);
    assert!(d.retrigger);
}

#[test]
fn the_choice_of_a_repository_below_write_is_refused() {
    let record = without_repository();
    let d = decide(
        Some(&record),
        &chosen(person("rae", Permission::Read)),
        &cx(None),
    );
    assert!(d.record.is_none());
    assert!(d.replies[0].contains("@rae needs write access"));
}

#[test]
fn the_choice_of_a_repository_changes_nothing_when_one_is_set_or_the_task_runs() {
    let mut set = without_repository();
    set.target = Some("acme/api".to_owned());
    let running = TaskRecord::new("acme", "acme/app#7", "planner");
    for record in [&set, &running] {
        let d = decide(Some(record), &chosen(writer()), &cx(None));
        assert!(d.record.is_none() && d.replies.is_empty() && d.ignored.is_some());
    }
}

#[test]
fn a_second_intake_is_ignored() {
    let record = TaskRecord::new("acme", "acme/app#7", "planner");
    let d = decide(Some(&record), &Incoming::Intake { by: writer() }, &cx(None));
    assert!(d.record.is_none() && d.replies.is_empty());
}

#[test]
fn events_for_a_task_that_never_started_are_ignored() {
    let d = decide(None, &comment(writer(), true, "/fact approve"), &cx(None));
    assert!(d.record.is_none() && d.ignored.is_some());
}

#[test]
fn approve_records_who_and_retriggers() {
    let record = waiting(Phase::ApprovalBefore);
    let g = gate(WaitFor::Command);
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact approve"),
        &cx(Some(&g)),
    );
    let next = d.record.expect("record");
    assert_eq!(next.status, Status::Running);
    assert_eq!(
        next.stages["coder"]
            .approval_before
            .as_ref()
            .map(|a| a.by.as_str()),
        Some("wendy")
    );
    assert!(d.retrigger);
}

#[test]
fn approve_after_is_recorded_in_its_own_slot() {
    let record = waiting(Phase::ApprovalAfter);
    let g = gate(WaitFor::Command);
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact approve"),
        &cx(Some(&g)),
    );
    let next = d.record.expect("record");
    assert!(next.stages["coder"].approval_after.is_some());
    assert!(next.stages["coder"].approval_before.is_none());
}

#[test]
fn approve_needs_the_gate_role() {
    let record = waiting(Phase::ApprovalBefore);
    let g = Gate {
        wait_for: WaitFor::Command,
        min_role: Permission::Maintain,
    };
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact approve"),
        &cx(Some(&g)),
    );
    assert!(d.record.is_none());
    assert!(d.replies[0].contains("needs maintain access"));
}

#[test]
fn approve_needs_to_be_a_listed_approver() {
    let record = waiting(Phase::ApprovalBefore);
    let g = gate(WaitFor::Command);
    let outsider = Person {
        approver: false,
        ..writer()
    };
    let d = decide(
        Some(&record),
        &comment(outsider, true, "/fact approve"),
        &cx(Some(&g)),
    );
    assert!(d.record.is_none());
    assert!(d.replies[0].contains("not one of the approvers"));
}

#[test]
fn an_untrusted_command_changes_nothing_and_says_nothing() {
    let record = waiting(Phase::ApprovalBefore);
    let g = gate(WaitFor::Command);
    let d = decide(
        Some(&record),
        &comment(person("mallory", Permission::None), false, "/fact approve"),
        &cx(Some(&g)),
    );
    assert!(d.record.is_none() && d.replies.is_empty() && !d.retrigger);
}

#[test]
fn approve_while_not_waiting_is_ignored() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let g = gate(WaitFor::Command);
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact approve"),
        &cx(Some(&g)),
    );
    assert!(d.record.is_none());
}

#[test]
fn a_command_does_not_decide_a_label_gate() {
    let record = waiting(Phase::ApprovalBefore);
    let g = gate(WaitFor::Signal {
        approve: "fact:approve".into(),
        reject: "fact:reject".into(),
    });
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact approve"),
        &cx(Some(&g)),
    );
    assert!(d.record.is_none());
    assert!(d.replies[0].contains("waits for a label"));
}

#[test]
fn the_signal_label_decides_a_label_gate() {
    let record = waiting(Phase::ApprovalBefore);
    let g = gate(WaitFor::Signal {
        approve: "fact:approve".into(),
        reject: "fact:reject".into(),
    });
    let approve = Incoming::Label {
        by: writer(),
        label: "fact:approve".into(),
    };
    assert_eq!(
        decide(Some(&record), &approve, &cx(Some(&g)))
            .record
            .expect("record")
            .status,
        Status::Running
    );
    let reject = Incoming::Label {
        by: writer(),
        label: "fact:reject".into(),
    };
    let d = decide(Some(&record), &reject, &cx(Some(&g)));
    assert_eq!(d.record.expect("record").status, Status::Closed);
    let other = Incoming::Label {
        by: writer(),
        label: "bug".into(),
    };
    assert!(
        decide(Some(&record), &other, &cx(Some(&g)))
            .record
            .is_none()
    );
}

#[test]
fn a_label_by_someone_below_the_role_is_refused() {
    let record = waiting(Phase::ApprovalBefore);
    let g = gate(WaitFor::Signal {
        approve: "fact:approve".into(),
        reject: "fact:reject".into(),
    });
    let label = Incoming::Label {
        by: person("rae", Permission::Read),
        label: "fact:approve".into(),
    };
    let d = decide(Some(&record), &label, &cx(Some(&g)));
    assert!(d.record.is_none() && !d.replies.is_empty());
}

#[test]
fn reject_closes_unless_a_stage_handles_it() {
    let record = waiting(Phase::ApprovalAfter);
    let g = gate(WaitFor::Command);
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact reject"),
        &cx(Some(&g)),
    );
    let next = d.record.expect("record");
    assert_eq!((next.status, d.retrigger), (Status::Closed, false));
    assert_eq!(next.stages["coder"].outcome.as_deref(), Some("rejected"));

    let mut routed = cx(Some(&g));
    routed.rejected_routes = true;
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact reject"),
        &routed,
    );
    assert_eq!(
        (d.record.expect("record").status, d.retrigger),
        (Status::Running, true)
    );
}

#[test]
fn pull_request_merge_and_close_decide_the_merge_gate() {
    let record = waiting(Phase::ApprovalAfter);
    let g = gate(WaitFor::PrMerged);
    let merged = decide(Some(&record), &Incoming::PrMerged, &cx(Some(&g)));
    assert_eq!(merged.record.expect("record").status, Status::Running);
    let closed = decide(Some(&record), &Incoming::PrClosed, &cx(Some(&g)));
    assert_eq!(closed.record.expect("record").status, Status::Closed);
    let wrong = gate(WaitFor::Command);
    assert!(
        decide(Some(&record), &Incoming::PrMerged, &cx(Some(&wrong)))
            .record
            .is_none()
    );
}

#[test]
fn reviews_decide_the_review_gate() {
    let record = waiting(Phase::ApprovalAfter);
    let g = gate(WaitFor::PrApproval);
    let approved = Incoming::PrReview {
        by: writer(),
        review: Review::Approved,
    };
    assert_eq!(
        decide(Some(&record), &approved, &cx(Some(&g)))
            .record
            .expect("record")
            .status,
        Status::Running
    );

    let changes = Incoming::PrReview {
        by: writer(),
        review: Review::ChangesRequested,
    };
    let unrouted = decide(Some(&record), &changes, &cx(Some(&g)));
    let next = unrouted.record.expect("record");
    assert_eq!(next.status, Status::Failed);
    assert_eq!(
        next.stages["coder"].outcome.as_deref(),
        Some("changes-requested")
    );

    let mut routed = cx(Some(&g));
    routed.changes_routes = true;
    let d = decide(Some(&record), &changes, &routed);
    assert_eq!(
        (d.record.expect("record").status, d.retrigger),
        (Status::Running, true)
    );

    let note = Incoming::PrReview {
        by: writer(),
        review: Review::Other,
    };
    assert!(decide(Some(&record), &note, &cx(Some(&g))).record.is_none());

    let reader = Incoming::PrReview {
        by: person("rae", Permission::Read),
        review: Review::Approved,
    };
    let d = decide(Some(&record), &reader, &cx(Some(&g)));
    assert!(d.record.is_none() && !d.replies.is_empty());
}

#[test]
fn retry_restarts_a_failed_stage_with_a_new_attempt() {
    let mut record = TaskRecord::new("acme", "acme/app#7", "coder");
    record.status = Status::Failed;
    record.phase = Some(Phase::Agent);
    record.current_mut().outcome = Some("failed".into());
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact retry"),
        &cx(None),
    );
    let next = d.record.expect("record");
    assert_eq!(
        (next.status, next.attempt, next.phase),
        (Status::Running, 2, None)
    );
    assert_eq!(next.stages["coder"].outcome, None);
    assert!(d.retrigger);
    let running = TaskRecord::new("acme", "acme/app#7", "coder");
    assert!(
        decide(
            Some(&running),
            &comment(writer(), true, "/fact retry"),
            &cx(None)
        )
        .record
        .is_none()
    );
}

#[test]
fn cancel_closes_a_failed_task() {
    let mut record = TaskRecord::new("acme", "acme/app#7", "coder");
    record.status = Status::Failed;
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact cancel"),
        &cx(None),
    );
    assert_eq!(d.record.expect("record").status, Status::Closed);
}

#[test]
fn pause_and_resume_round_trip() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let paused = decide(
        Some(&record),
        &comment(writer(), true, "/fact pause"),
        &cx(None),
    )
    .record
    .expect("record");
    assert_eq!(paused.status, Status::Paused);
    assert_eq!(
        paused.pause.as_ref().map(|p| p.resume_role.as_str()),
        Some("write")
    );
    let d = decide(
        Some(&paused),
        &comment(writer(), true, "/fact resume"),
        &cx(None),
    );
    let resumed = d.record.expect("record");
    assert_eq!(
        (resumed.status, resumed.pause.is_none(), d.retrigger),
        (Status::Running, true, true)
    );
}

#[test]
fn a_pause_from_a_change_of_authority_needs_maintain_to_resume() {
    let mut record = TaskRecord::new("acme", "acme/app#7", "coder");
    record.status = Status::Paused;
    record.pause = Some(Pause {
        reason: "authority changed".into(),
        resume_role: "maintain".into(),
    });
    let denied = decide(
        Some(&record),
        &comment(writer(), true, "/fact resume"),
        &cx(None),
    );
    assert!(denied.record.is_none() && denied.replies[0].contains("needs maintain access"));
    let ok = decide(
        Some(&record),
        &comment(person("mia", Permission::Maintain), true, "/fact resume"),
        &cx(None),
    );
    assert_eq!(ok.record.expect("record").status, Status::Running);
}

#[test]
fn other_commands_are_handed_to_stage_triggers() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let d = decide(
        Some(&record),
        &comment(writer(), true, "/fact ship-it"),
        &cx(None),
    );
    assert_eq!(d.command.as_deref(), Some("ship-it"));
    let untrusted = decide(
        Some(&record),
        &comment(writer(), false, "/fact ship-it"),
        &cx(None),
    );
    assert_eq!(untrusted.command, None);
}

#[test]
fn a_trusted_reply_resumes_a_task_waiting_for_information() {
    let record = waiting(Phase::Agent);
    let d = decide(
        Some(&record),
        &comment(writer(), true, "the answer is 42"),
        &cx(None),
    );
    assert_eq!(
        (d.record.expect("record").status, d.retrigger),
        (Status::Running, true)
    );
    let untrusted = decide(
        Some(&record),
        &comment(person("mallory", Permission::None), false, "42"),
        &cx(None),
    );
    assert!(untrusted.record.is_none());
    let chatter = decide(
        Some(&TaskRecord::new("a", "a/b#1", "coder")),
        &comment(writer(), true, "hello"),
        &cx(None),
    );
    assert!(chatter.record.is_none());
}

#[test]
fn a_marker_move_by_a_writer_is_a_manual_move() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let moved = Incoming::Marker {
        by: writer(),
        factory: false,
        stage: Some("reviewer".into()),
    };
    let d = decide(Some(&record), &moved, &cx(None));
    let next = d.record.expect("record");
    assert_eq!(
        (next.stage.as_str(), next.status, next.attempt),
        ("reviewer", Status::Running, 1)
    );
    assert!(!d.retrigger && !d.revert_marker);
    assert_eq!(
        next.events.last().map(|e| e.1.as_str()),
        Some("manual_move")
    );
}

#[test]
fn revisiting_a_stage_by_marker_or_command_preserves_its_prior_attempt() {
    let mut record = waiting(Phase::ApprovalAfter);
    let planner = record.stages.entry("planner".into()).or_default();
    planner.attempts = 3;
    planner.outcome = Some("done".into());
    let command_gate = gate(WaitFor::Command);
    for incoming in [
        Incoming::Marker {
            by: writer(),
            factory: false,
            stage: Some("planner".into()),
        },
        comment(writer(), true, "/fact triage"),
    ] {
        let decision = decide(Some(&record), &incoming, &cx(Some(&command_gate)));
        let next = decision.record.expect("move");
        assert_eq!((next.stage.as_str(), next.attempt), ("planner", 4));
        assert_eq!(next.stages["planner"].attempts, 3);
    }
}

#[test]
fn a_marker_move_below_write_is_reverted() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let moved = Incoming::Marker {
        by: person("rae", Permission::Read),
        factory: false,
        stage: Some("reviewer".into()),
    };
    let d = decide(Some(&record), &moved, &cx(None));
    assert!(d.record.is_none() && d.revert_marker && !d.replies.is_empty());
}

#[test]
fn the_factorys_own_marker_change_is_not_a_signal() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let own = Incoming::Marker {
        by: person("factory", Permission::Admin),
        factory: true,
        stage: Some("reviewer".into()),
    };
    let d = decide(Some(&record), &own, &cx(None));
    assert!(d.record.is_none() && !d.revert_marker);
}

#[test]
fn a_marker_for_an_unknown_stage_is_put_back() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let junk = Incoming::Marker {
        by: writer(),
        factory: false,
        stage: Some("nonsense".into()),
    };
    let d = decide(Some(&record), &junk, &cx(None));
    assert!(d.record.is_none() && d.revert_marker);
}

#[test]
fn nothing_changes_a_finished_task() {
    let mut record = TaskRecord::new("acme", "acme/app#7", "coder");
    record.status = Status::Done;
    for body in ["/fact retry", "/fact approve", "/fact cancel"] {
        let d = decide(Some(&record), &comment(writer(), true, body), &cx(None));
        assert!(d.record.is_none());
    }
}

fn touch() -> crate::guard::Touch {
    crate::guard::Touch {
        paths: vec![".fact/agents/coder.md".to_owned()],
        keys: vec![crate::guard::KeyChange {
            agent: "coder".to_owned(),
            key: "outputs.open-pr.max".to_owned(),
            before: Some("1".to_owned()),
            after: Some("3".to_owned()),
        }],
    }
}

#[test]
fn a_pull_request_that_changes_an_authority_key_pauses_the_task_and_names_the_key() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let d = decide(
        Some(&record),
        &Incoming::Guard { touch: touch() },
        &cx(None),
    );
    let next = d.record.expect("the task is paused");
    assert_eq!(next.status, Status::Paused);
    assert_eq!(
        next.pause.as_ref().map(|p| p.resume_role.as_str()),
        Some("maintain")
    );
    assert!(
        d.replies[0].contains("outputs.open-pr.max"),
        "{:?}",
        d.replies
    );
    assert_eq!(d.pull_reply.as_deref(), Some(d.replies[0].as_str()));
    assert!(!d.retrigger);
}

#[test]
fn only_maintain_lifts_a_factory_pause() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let paused = decide(
        Some(&record),
        &Incoming::Guard { touch: touch() },
        &cx(None),
    )
    .record
    .expect("paused");
    let resume = |by: Person| {
        decide(
            Some(&paused),
            &Incoming::Comment {
                by,
                trusted: true,
                body: "/fact resume".to_owned(),
            },
            &cx(None),
        )
    };
    let refused = resume(person("wendy", Permission::Write));
    assert!(refused.record.is_none());
    assert!(
        refused.replies[0].contains("maintain"),
        "{:?}",
        refused.replies
    );
    let lifted = resume(person("mia", Permission::Maintain));
    assert_eq!(lifted.record.expect("resumed").status, Status::Running);
}

#[test]
fn a_task_that_is_already_paused_or_over_is_left_alone() {
    for status in [Status::Paused, Status::Done, Status::Closed, Status::Failed] {
        let mut record = TaskRecord::new("acme", "acme/app#7", "coder");
        record.status = status;
        let d = decide(
            Some(&record),
            &Incoming::Guard { touch: touch() },
            &cx(None),
        );
        assert!(d.record.is_none(), "{status}");
        assert!(d.pull_reply.is_none(), "{status}");
    }
}

#[test]
fn a_change_that_leaves_the_factory_alone_is_ignored() {
    let record = TaskRecord::new("acme", "acme/app#7", "coder");
    let empty = Incoming::Guard {
        touch: crate::guard::Touch::default(),
    };
    assert!(decide(Some(&record), &empty, &cx(None)).record.is_none());
}

#[test]
fn an_automation_result_retriggers_only_a_task_that_waits_for_it() {
    let mut record = waiting(Phase::Agent);
    record.status = Status::Running;
    let decision = decide(Some(&record), &Incoming::AutomationResult, &cx(None));
    assert!(!decision.retrigger, "no run marker was set yet");
    record.current_mut().run = Some(crate::automation::marker_note(record.attempt));
    let decision = decide(Some(&record), &Incoming::AutomationResult, &cx(None));
    assert!(decision.retrigger);
    assert!(decision.record.is_none());
}

#[test]
fn a_command_that_a_stage_names_moves_a_task_waiting_after_its_stage_to_that_stage() {
    let command_gate = gate(WaitFor::Command);
    let record = waiting(Phase::ApprovalAfter);
    let decision = decide(
        Some(&record),
        &comment(writer(), true, "/fact triage"),
        &cx(Some(&command_gate)),
    );
    let next = decision.record.expect("the task moves");
    assert_eq!(next.stage, "planner");
    assert_eq!(next.phase, None);
    assert_eq!(next.status, Status::Running);
    assert_eq!(
        next.stages["coder"]
            .approval_after
            .as_ref()
            .map(|a| a.by.as_str()),
        Some("wendy"),
        "the command decided the gate of the stage it left"
    );
    assert!(decision.retrigger);
    assert_eq!(decision.command.as_deref(), Some("triage"));
}

#[test]
fn a_command_stage_does_not_start_before_a_gate_that_has_not_been_passed() {
    let command_gate = gate(WaitFor::Command);
    let before = waiting(Phase::ApprovalBefore);
    let decision = decide(
        Some(&before),
        &comment(writer(), true, "/fact triage"),
        &cx(Some(&command_gate)),
    );
    assert!(decision.record.is_none());
    assert!(!decision.retrigger);
    assert!(decision.ignored.is_some());

    let mut running = waiting(Phase::Agent);
    running.status = Status::Running;
    let decision = decide(
        Some(&running),
        &comment(writer(), true, "/fact triage"),
        &cx(None),
    );
    assert!(decision.record.is_none());
}

#[test]
fn a_command_stage_needs_the_person_who_may_decide_the_gate() {
    let command_gate = Gate {
        wait_for: WaitFor::Command,
        min_role: Permission::Maintain,
    };
    let record = waiting(Phase::ApprovalAfter);
    let refused = decide(
        Some(&record),
        &comment(writer(), true, "/fact triage"),
        &cx(Some(&command_gate)),
    );
    assert!(refused.record.is_none());
    assert_eq!(refused.replies.len(), 1);

    let untrusted = decide(
        Some(&record),
        &comment(writer(), false, "/fact triage"),
        &cx(Some(&command_gate)),
    );
    assert!(untrusted.record.is_none());

    let pr_gate = gate(WaitFor::PrMerged);
    let wrong = decide(
        Some(&record),
        &comment(writer(), true, "/fact triage"),
        &cx(Some(&pr_gate)),
    );
    assert!(
        wrong.record.is_none(),
        "a gate that waits for a merge is not moved by a comment"
    );
}

#[test]
fn a_word_that_no_stage_names_changes_nothing() {
    let command_gate = gate(WaitFor::Command);
    let record = waiting(Phase::ApprovalAfter);
    let decision = decide(
        Some(&record),
        &comment(writer(), true, "/fact polish"),
        &cx(Some(&command_gate)),
    );
    assert!(decision.record.is_none());
    assert_eq!(decision.command.as_deref(), Some("polish"));
}
