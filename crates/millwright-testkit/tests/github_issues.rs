//! The `github-issues` adapter against the stateful fake of GitHub.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use millwright_adapters::GitHubClient;
use millwright_adapters::capability::Capability;
use millwright_adapters::http::block_on as drive;
use millwright_adapters::issues::{GitHubIssues, ProjectTarget};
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
    fake.put_project("acme", 3, "Status", &["Todo", "In review", "Done"]);
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    (
        fake.clone(),
        GitHubIssues::new(client, "acme", "web", FACTORY)
            .with_project(ProjectTarget::new("acme", 3)),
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

fn set_status(issues: &GitHubIssues, name: &str) -> Result<(), ProviderError> {
    run(issues.hook(
        &RunCx::factory(),
        &task(),
        &HookAction::SetStatus(name.to_owned()),
    ))
}

#[test]
fn a_status_is_set_on_the_project_and_read_back_with_the_task() {
    let (fake, issues) = setup();
    set_status(&issues, "in review").expect("sets the status, in any case");
    assert_eq!(fake.project_status(7).as_deref(), Some("In review"));
    let read = run(issues.task(&RunCx::factory(), &task())).expect("task");
    assert_eq!(read.status.as_deref(), Some("In review"));
}

#[test]
fn a_task_that_is_not_on_the_project_is_added_once() {
    let (fake, issues) = setup();
    assert_eq!(fake.project_items(7), 0);
    set_status(&issues, "Todo").expect("adds and sets");
    set_status(&issues, "Done").expect("moves");
    set_status(&issues, "Done").expect("a repeat is safe");
    assert_eq!(fake.project_items(7), 1);
    assert_eq!(fake.project_status(7).as_deref(), Some("Done"));
}

#[test]
fn a_status_that_the_field_does_not_have_is_not_found() {
    let (fake, issues) = setup();
    let missing = set_status(&issues, "Blocked");
    assert!(
        matches!(missing, Err(ProviderError::NotFound { .. })),
        "{missing:?}"
    );
    assert_eq!(fake.project_items(7), 0, "nothing was added");
}

#[test]
fn another_field_name_is_used_when_the_project_names_it() {
    let (fake, issues) = setup();
    fake.put_project("acme", 4, "Stage", &["Build", "Ship"]);
    let issues = issues.with_project(ProjectTarget::new("acme", 4).with_field("Stage"));
    set_status(&issues, "ship").expect("sets");
    assert_eq!(fake.project_status(7).as_deref(), Some("Ship"));
    let wrong = issues.with_project(ProjectTarget::new("acme", 4).with_field("Status"));
    assert!(matches!(
        set_status(&wrong, "Ship"),
        Err(ProviderError::NotFound { .. })
    ));
}

#[test]
fn setting_a_status_without_a_project_is_refused_and_calls_nothing() {
    let (fake, issues) = setup();
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    let bare = GitHubIssues::new(client, "acme", "web", FACTORY);
    let before = fake.requests().len();
    let refused = set_status(&bare, "Done");
    assert!(
        matches!(refused, Err(ProviderError::Refused { .. })),
        "{refused:?}"
    );
    assert_eq!(fake.requests().len(), before);
    drop(issues);
}

#[test]
fn token_only_mode_cannot_set_a_status() {
    let (fake, issues) = token_only(None);
    let before = fake.requests().len();
    let refused = set_status(&issues, "Done");
    assert!(matches!(
        refused,
        Err(ProviderError::Unsupported {
            capability: Capability::StatusSet,
            ..
        })
    ));
    assert_eq!(fake.requests().len(), before);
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

const BOT: &str = "github-actions[bot]";
const STAGE_RUN: &str = "9001";

fn token_only(run_id: Option<&str>) -> (FakeGitHub, GitHubIssues) {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(BOT);
    fake.put_issue(7, "Add a thing");
    fake.put_role("alice", "write");
    fake.put_run_path(STAGE_RUN, ".github/workflows/mw-stage-coder.yml");
    fake.put_run_path("9002", ".github/workflows/build.yml");
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    let issues = GitHubIssues::new(client, "acme", "web", BOT);
    let issues = match run_id {
        Some(id) => issues.with_actions_run(id),
        None => issues.with_token_only(),
    };
    (fake, issues)
}

#[test]
fn the_adapter_in_token_only_mode_passes_the_coordination_conformance_suite() {
    let (fake, issues) = token_only(Some(STAGE_RUN));
    fake.put_role("mallory", "none");
    let mut fixtures = fixtures();
    fixtures.stranger = Actor::new("mallory");
    conformance::coordination(&issues, &fixtures)
        .into_result()
        .expect("conformance");
}

#[test]
fn a_record_is_stamped_with_the_run_that_wrote_it_and_read_back() {
    let (_fake, issues) = token_only(Some(STAGE_RUN));
    let record = TaskRecord::new("acme", "7", "coder");
    run(issues.write_record(&RunCx::factory(), &task(), &record)).expect("writes");
    let read = run(issues.record(&RunCx::factory(), &task()))
        .expect("reads")
        .expect("a record");
    assert_eq!(read.written_by_run.as_deref(), Some(STAGE_RUN));
    assert_eq!(read.stage, "coder");
}

#[test]
fn a_record_written_by_another_workflow_of_the_repository_is_ignored() {
    let (fake, issues) = token_only(Some(STAGE_RUN));
    let mut forged = TaskRecord::new("acme", "7", "forged");
    forged.written_by_run = Some("9002".to_owned());
    fake.put_comment(7, BOT, "NONE", &forged_state(&forged));
    assert_eq!(
        run(issues.record(&RunCx::factory(), &task())).expect("reads"),
        None
    );
}

#[test]
fn a_record_with_no_run_or_a_run_that_is_gone_is_ignored() {
    for stamp in [None, Some("4040".to_owned()), Some("../9001".to_owned())] {
        let (fake, issues) = token_only(None);
        let mut forged = TaskRecord::new("acme", "7", "forged");
        forged.written_by_run = stamp.clone();
        fake.put_comment(7, BOT, "NONE", &forged_state(&forged));
        assert_eq!(
            run(issues.record(&RunCx::factory(), &task())).expect("reads"),
            None,
            "{stamp:?}"
        );
        assert!(
            fake.requests().iter().all(|line| !line.contains("..")),
            "{stamp:?}"
        );
    }
}

#[test]
fn a_forged_record_does_not_hide_the_real_one() {
    let (fake, issues) = token_only(Some(STAGE_RUN));
    let mut forged = TaskRecord::new("acme", "7", "forged");
    forged.written_by_run = Some("9002".to_owned());
    fake.put_comment(7, BOT, "NONE", &forged_state(&forged));
    let real = TaskRecord::new("acme", "7", "coder");
    run(issues.write_record(&RunCx::factory(), &task(), &real)).expect("writes");
    assert_eq!(
        run(issues.record(&RunCx::factory(), &task()))
            .expect("reads")
            .map(|r| r.stage),
        Some("coder".to_owned())
    );
}

#[test]
fn an_app_adapter_reads_a_record_without_asking_about_runs() {
    let (fake, issues) = setup();
    let real = TaskRecord::new("acme", "7", "coder");
    run(issues.write_record(&RunCx::factory(), &task(), &real)).expect("writes");
    run(issues.record(&RunCx::factory(), &task())).expect("reads");
    assert!(
        fake.requests()
            .iter()
            .all(|line| !line.contains("/actions/"))
    );
}

#[test]
fn a_job_token_starts_the_next_stage_by_dispatch() {
    let (fake, issues) = token_only(Some(STAGE_RUN));
    run(issues.set_stage(
        &RunCx::factory(),
        &task(),
        &marker("coder", StageStatus::Running),
    ))
    .expect("moves");
    assert_eq!(
        fake.dispatches(),
        [(
            "mw-stage-coder.yml".to_owned(),
            serde_json::json!({ "ref": "main", "inputs": { "item": "7" } })
        )]
    );
    assert_eq!(
        fake.issue_labels(7).into_iter().collect::<Vec<_>>(),
        ["mw:running", "mw:stage:coder"]
    );
}

#[test]
fn moving_to_the_same_stage_again_dispatches_nothing() {
    let (fake, issues) = token_only(Some(STAGE_RUN));
    let running = marker("coder", StageStatus::Running);
    run(issues.set_stage(&RunCx::factory(), &task(), &running)).expect("first");
    run(issues.set_stage(&RunCx::factory(), &task(), &running)).expect("second");
    assert_eq!(fake.dispatches().len(), 1);
}

#[test]
fn a_queued_or_closed_task_has_no_workflow_to_dispatch() {
    let (fake, issues) = token_only(Some(STAGE_RUN));
    for status in [StageStatus::Queued, StageStatus::Closed] {
        run(issues.set_stage(&RunCx::factory(), &task(), &marker("coder", status))).expect("moves");
    }
    assert_eq!(fake.dispatches(), []);
}

#[test]
fn retrigger_dispatches_the_current_stage_and_leaves_the_labels() {
    let (fake, issues) = token_only(Some(STAGE_RUN));
    run(issues.set_stage(
        &RunCx::factory(),
        &task(),
        &marker("coder", StageStatus::Failed),
    ))
    .expect("moves");
    let before = fake.issue_labels(7);
    run(issues.retrigger(&RunCx::factory(), &task())).expect("retriggers");
    assert_eq!(fake.dispatches().len(), 2);
    assert_eq!(fake.issue_labels(7), before);
}

#[test]
fn a_person_or_an_app_retriggers_with_the_label_and_dispatches_nothing() {
    let (fake, issues) = setup();
    run(issues.set_stage(
        &RunCx::factory(),
        &task(),
        &marker("coder", StageStatus::Failed),
    ))
    .expect("moves");
    run(issues.retrigger(&RunCx::factory(), &task())).expect("retriggers");
    assert_eq!(fake.dispatches(), []);
    assert!(
        fake.requests()
            .iter()
            .any(|line| line.starts_with("DELETE") && line.contains("/labels/mw%3Astage%3Acoder"))
    );
}
