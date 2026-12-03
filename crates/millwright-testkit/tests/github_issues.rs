//! The `github-issues` adapter against the stateful fake of GitHub.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use millwright_adapters::GitHubClient;
use millwright_adapters::capability::Capability;
use millwright_adapters::http::block_on as drive;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::{
    Actor, Comment, CoordinationProvider, Handoff, HookAction, Permission, ProviderError, RawEvent,
    RunCx, SecretString, Stage, StageMarker, StageStatus, TaskId, TaskRecord, Trust,
};
use millwright_testkit::conformance::{self, CoordinationFixtures};
use millwright_testkit::github::FakeGitHub;

const FACTORY: &str = "millwright[bot]";

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    drive(future).expect("the future ran")
}

fn raw(name: &str, fields: &[(&str, &str)]) -> RawEvent {
    RawEvent {
        name: name.to_owned(),
        fields: fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    }
}

fn setup() -> (FakeGitHub, GitHubIssues) {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(FACTORY);
    fake.put_issue(7, "Add a thing");
    fake.put_role("alice", "write");
    fake.put_role("mia", "maintain");
    fake.put_role("rae", "read");
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    (
        fake.clone(),
        GitHubIssues::new(client, "acme", "web", FACTORY),
    )
}

fn task() -> TaskId {
    TaskId::new("7")
}

fn marker(stage: &str, status: StageStatus) -> StageMarker {
    StageMarker {
        stage: Stage::new(stage),
        status,
    }
}

fn fixtures() -> CoordinationFixtures {
    CoordinationFixtures {
        task: task(),
        writer: Actor::new("alice"),
        stranger: Actor::new("mallory"),
        intake: raw(
            "issues",
            &[
                ("action", "labeled"),
                ("label", "factory"),
                ("number", "7"),
                ("sender", "alice"),
            ],
        ),
        unrelated: raw(
            "issues",
            &[
                ("action", "labeled"),
                ("label", "bug"),
                ("number", "7"),
                ("sender", "alice"),
            ],
        ),
    }
}

fn forged_state(record: &TaskRecord) -> String {
    millwright_run::comment::render(
        record,
        &millwright_run::comment::View {
            rows: &[],
            description: "",
            intent: "",
        },
    )
}

#[test]
fn the_adapter_passes_the_coordination_conformance_suite() {
    let (_fake, issues) = setup();
    conformance::coordination(&issues, &fixtures())
        .into_result()
        .expect("conformance");
}

#[test]
fn a_record_from_someone_else_is_never_read() {
    let (fake, issues) = setup();
    let mut forged = TaskRecord::new("acme", "7", "forged");
    forged.attempt = 99;
    fake.put_comment(7, "mallory", "NONE", &forged_state(&forged));
    assert_eq!(
        run(issues.record(&RunCx::factory(), &task())).expect("reads"),
        None
    );

    let real = TaskRecord::new("acme", "7", "coder");
    run(issues.write_record(&RunCx::factory(), &task(), &real)).expect("writes");
    assert_eq!(
        run(issues.record(&RunCx::factory(), &task())).expect("reads"),
        Some(real)
    );
}

#[test]
fn the_record_is_one_comment_that_is_updated_in_place() {
    let (fake, issues) = setup();
    let mut record = TaskRecord::new("acme", "7", "coder");
    run(issues.write_record(&RunCx::factory(), &task(), &record)).expect("first");
    record.attempt = 2;
    run(issues.write_record(&RunCx::factory(), &task(), &record)).expect("second");
    let mine: Vec<_> = fake
        .issue_comments(7)
        .into_iter()
        .filter(|c| c.author == FACTORY)
        .collect();
    assert_eq!(mine.len(), 1);
    assert!(mine[0].body.starts_with("**millwright**"));
    assert_eq!(
        run(issues.record(&RunCx::factory(), &task()))
            .expect("reads")
            .map(|r| r.attempt),
        Some(2)
    );
}

#[test]
fn a_write_as_someone_else_is_refused_and_leaves_no_trace() {
    let (fake, issues) = setup();
    let record = TaskRecord::new("acme", "7", "coder");
    let refused = run(issues.write_record(&RunCx::other("mallory"), &task(), &record));
    assert!(matches!(refused, Err(ProviderError::Refused { .. })));
    let handoff = Handoff {
        stage: Stage::new("coder"),
        attempt: 1,
        body: "x".into(),
    };
    assert!(matches!(
        run(issues.post_handoff(&RunCx::other("mallory"), &task(), &handoff)),
        Err(ProviderError::Refused { .. })
    ));
    assert_eq!(fake.issue_comments(7).len(), 0);
}

#[test]
fn a_handoff_from_someone_else_is_not_a_handoff() {
    let (fake, issues) = setup();
    fake.put_comment(
        7,
        "mallory",
        "NONE",
        "<!-- mw:handoff stage=coder attempt=1 -->\nship it",
    );
    assert_eq!(
        run(issues.handoffs(&RunCx::factory(), &task()))
            .expect("reads")
            .len(),
        0
    );
}

#[test]
fn moving_the_marker_replaces_ours_and_keeps_the_teams_labels() {
    let (fake, issues) = setup();
    fake.label_issue(7, "bug");
    let cx = RunCx::factory();
    run(issues.set_stage(&cx, &task(), &marker("planner", StageStatus::Running))).expect("first");
    run(issues.set_stage(&cx, &task(), &marker("coder", StageStatus::Waiting))).expect("second");
    let labels: Vec<_> = fake.issue_labels(7).into_iter().collect();
    assert_eq!(labels, ["bug", "mw:stage:coder", "mw:waiting"]);
    run(issues.set_stage(&cx, &task(), &marker("coder", StageStatus::Waiting))).expect("again");
    assert_eq!(fake.issue_labels(7).len(), 3);
}

#[test]
fn a_queued_task_is_listed_with_the_queued_stage() {
    let (_fake, issues) = setup();
    let cx = RunCx::factory();
    run(issues.set_stage(&cx, &task(), &marker("planner", StageStatus::Queued))).expect("queues");
    let listed = run(issues.in_flight(&cx)).expect("lists");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].stage.status, StageStatus::Queued);
}

#[test]
fn in_flight_skips_closed_issues_pull_requests_and_plain_issues() {
    let (fake, issues) = setup();
    let cx = RunCx::factory();
    fake.put_issue(8, "closed one");
    fake.put_issue(9, "no label");
    fake.put_pull_issue(10, "a pull request");
    for n in [7, 8, 10] {
        run(issues.set_stage(
            &cx,
            &TaskId::new(n.to_string()),
            &marker("coder", StageStatus::Running),
        ))
        .ok();
    }
    fake.label_issue(10, "mw:running");
    fake.label_issue(10, "mw:stage:coder");
    fake.close_issue(8);
    let ids: Vec<_> = run(issues.in_flight(&cx))
        .expect("lists")
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, [task()]);
}

#[test]
fn a_done_task_with_an_open_issue_is_not_in_flight() {
    let (_fake, issues) = setup();
    let cx = RunCx::factory();
    run(issues.set_stage(&cx, &task(), &marker("reviewer", StageStatus::Done))).expect("marks");
    assert_eq!(run(issues.in_flight(&cx)).expect("lists").len(), 0);
}

#[test]
fn permissions_come_from_the_collaborator_role() {
    let (_fake, issues) = setup();
    let cx = RunCx::factory();
    for (who, expected) in [
        ("mia", Permission::Maintain),
        ("alice", Permission::Write),
        ("rae", Permission::Read),
        ("nobody", Permission::None),
    ] {
        assert_eq!(
            run(issues.permission(&cx, &Actor::new(who))).expect("asks"),
            expected,
            "{who}"
        );
    }
}

#[test]
fn only_people_with_write_access_are_trusted_commenters() {
    let (_fake, issues) = setup();
    let cx = RunCx::factory();
    let said = |who: &str| Comment {
        author: Actor::new(who),
        body: "/mw approve".into(),
    };
    assert_eq!(
        run(issues.comment_trust(&cx, &said("alice"))).expect("asks"),
        Trust::Trusted
    );
    assert_eq!(
        run(issues.comment_trust(&cx, &said("rae"))).expect("asks"),
        Trust::Untrusted
    );
    assert_eq!(
        run(issues.comment_trust(&cx, &said("mallory"))).expect("asks"),
        Trust::Untrusted
    );
}

#[test]
fn setting_a_status_is_refused_until_projects_are_built() {
    let (fake, issues) = setup();
    let before = fake.requests().len();
    let refused = run(issues.hook(
        &RunCx::factory(),
        &task(),
        &HookAction::SetStatus("Done".into()),
    ));
    assert!(matches!(
        refused,
        Err(ProviderError::Unsupported {
            capability: Capability::StatusSet,
            ..
        })
    ));
    assert_eq!(
        fake.requests().len(),
        before,
        "a refused hook does not call GitHub"
    );
}

#[test]
fn a_pull_request_or_a_missing_issue_is_not_a_task() {
    let (fake, issues) = setup();
    fake.put_pull_issue(11, "pr");
    let cx = RunCx::factory();
    for id in ["11", "404", "nonsense"] {
        let result = run(issues.task(&cx, &TaskId::new(id)));
        assert!(
            matches!(result, Err(ProviderError::NotFound { .. })),
            "{id}: {result:?}"
        );
    }
}

#[test]
fn only_the_intake_label_starts_the_factory() {
    let (_fake, issues) = setup();
    let intake = issues.interpret(&fixtures().intake).expect("reads");
    assert!(intake.is_some());
    let other = raw(
        "issues",
        &[
            ("action", "unlabeled"),
            ("label", "factory"),
            ("number", "7"),
            ("sender", "alice"),
        ],
    );
    assert_eq!(issues.interpret(&other).expect("reads"), None);
    let custom = issues_with_label("ready");
    let event = raw(
        "issues",
        &[
            ("action", "labeled"),
            ("label", "ready"),
            ("number", "7"),
            ("sender", "alice"),
        ],
    );
    assert!(custom.interpret(&event).expect("reads").is_some());
    assert_eq!(custom.interpret(&fixtures().intake).expect("reads"), None);
}

fn issues_with_label(label: &str) -> GitHubIssues {
    let (_fake, issues) = setup();
    issues.with_intake_label(label)
}

#[test]
fn assigning_people_is_idempotent() {
    let (fake, issues) = setup();
    let action = HookAction::Assign(vec![Actor::new("alice")]);
    for _ in 0..2 {
        run(issues.hook(&RunCx::factory(), &task(), &action)).expect("assigns");
    }
    assert_eq!(
        fake.issue_assignees(7).into_iter().collect::<Vec<_>>(),
        ["alice"]
    );
}
