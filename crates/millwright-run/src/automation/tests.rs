use super::*;
use crate::outputs::Policy;
use millwright_config::outputs::Rule;

const NOW: Seconds = 1_796_200_000;

fn policy() -> Policy {
    Policy::new(
        vec![
            Rule {
                kind: Kind::Review,
                max: 1,
                labels: Vec::new(),
                staged: false,
            },
            Rule {
                kind: Kind::Comment,
                max: 2,
                labels: Vec::new(),
                staged: false,
            },
            Rule {
                kind: Kind::AddLabels,
                max: 1,
                labels: vec!["reviewed".to_owned()],
                staged: false,
            },
        ],
        None,
    )
}

fn at(phase: Option<Phase>) -> TaskRecord {
    let mut record = TaskRecord::new("acme-web", "acme/web#7", "reviewer");
    record.phase = phase;
    record
}

fn seen(kind: &str) -> Observed {
    Observed {
        kind: kind.to_owned(),
        labels: Vec::new(),
    }
}

#[test]
fn the_marker_is_the_agent_id_under_the_run_prefix() {
    assert_eq!(run_marker("reviewer"), "mw:run:reviewer");
}

#[test]
fn the_marker_is_set_only_after_the_gates_pass() {
    for phase in [
        None,
        Some(Phase::ApprovalBefore),
        Some(Phase::HooksBefore),
        Some(Phase::Outputs),
        Some(Phase::HooksAfter),
        Some(Phase::ApprovalAfter),
    ] {
        assert!(
            matches!(marker_step(&at(phase)), MarkerStep::Wait(_)),
            "{phase:?}"
        );
    }
    assert_eq!(marker_step(&at(Some(Phase::Agent))), MarkerStep::Set);
}

#[test]
fn the_marker_is_not_set_for_a_task_that_is_not_running() {
    for status in [
        Status::Paused,
        Status::Failed,
        Status::Done,
        Status::Closed,
        Status::Waiting,
    ] {
        let mut record = at(Some(Phase::Agent));
        record.status = status;
        assert!(
            matches!(marker_step(&record), MarkerStep::Wait(_)),
            "{status:?}"
        );
    }
}

#[test]
fn the_marker_is_set_once_per_attempt() {
    let record = at(Some(Phase::Agent));
    let noted = note_marker(&record, NOW);
    assert_eq!(marker_step(&noted), MarkerStep::AlreadySet);
    assert_eq!(
        noted.stages["reviewer"].run.as_deref(),
        Some("run-marker:1")
    );
    assert!(
        noted
            .events
            .last()
            .is_some_and(|e| e.1.contains("mw:run:reviewer"))
    );

    let mut retried = noted;
    retried.attempt = 2;
    assert_eq!(marker_step(&retried), MarkerStep::Set);
}

#[test]
fn writes_within_outputs_are_not_an_excess() {
    let observed = [
        seen("review"),
        seen("comment"),
        Observed {
            kind: "add-labels".to_owned(),
            labels: vec!["reviewed".to_owned()],
        },
    ];
    assert_eq!(audit(&policy(), &observed), Vec::new());
}

#[test]
fn undeclared_over_max_unlisted_label_and_unknown_kinds_are_an_excess() {
    let observed = [
        seen("review"),
        seen("review"),
        seen("open-pr"),
        Observed {
            kind: "add-labels".to_owned(),
            labels: vec!["deploy".to_owned()],
        },
        seen("force-push"),
    ];
    let excess = audit(&policy(), &observed);
    let found: Vec<(&str, &str)> = excess
        .iter()
        .map(|item| (item.kind.as_str(), item.reason.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("force-push", "that is not an output kind"),
            ("review", "the file's `max` for this output is used up"),
            ("open-pr", "the agent file does not declare this output"),
            ("add-labels", "the label `deploy` is not in the allowlist"),
        ]
    );
}

#[test]
fn an_excess_pauses_a_running_task_for_a_person_with_write_access() {
    let mut record = at(Some(Phase::Agent));
    record.phase = Some(Phase::Agent);
    let excess = audit(&policy(), &[seen("open-pr")]);
    let paused = pause_for_excess(&record, &excess, NOW).expect("pauses");
    assert_eq!(paused.status, Status::Paused);
    let pause = paused.pause.expect("pause");
    assert_eq!(pause.resume_role, "write");
    assert!(pause.reason.contains("open-pr"), "{}", pause.reason);

    let mut done = at(None);
    done.status = Status::Done;
    assert!(pause_for_excess(&done, &excess, NOW).is_err());
}

#[test]
fn a_stale_prompt_fails_the_stage_with_its_reason() {
    let record = at(Some(Phase::Agent));
    let failed = fail_stale(&record, "runs an older prompt", NOW).expect("fails");
    assert_eq!(failed.status, Status::Failed);
    let stage = &failed.stages["reviewer"];
    assert_eq!(stage.outcome.as_deref(), Some("failed"));
    assert!(
        stage
            .summary
            .as_deref()
            .is_some_and(|text| text.starts_with("automation-stale: ")),
        "{stage:?}"
    );
}

#[test]
fn a_task_awaits_the_result_only_after_the_marker_was_set_for_this_attempt() {
    let mut record = TaskRecord::new("f", "o/r#1", "coder");
    record.status = Status::Running;
    record.phase = Some(Phase::Agent);
    assert!(!awaits_result(&record));
    record.current_mut().run = Some(marker_note(record.attempt));
    assert!(awaits_result(&record));
    record.attempt += 1;
    assert!(
        !awaits_result(&record),
        "a marker of an earlier attempt does not count"
    );
    record.attempt -= 1;
    record.status = Status::Paused;
    assert!(!awaits_result(&record));
}
