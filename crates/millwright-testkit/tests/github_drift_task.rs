//! The drift task of the `github-issues` adapter against the stateful fake of GitHub.
#![allow(clippy::expect_used)]

use std::sync::Arc;

use millwright_adapters::http::block_on as drive;
use millwright_adapters::issues::{DRIFT_TITLE, DriftWrite, GitHubIssues};
use millwright_adapters::{GitHubClient, Identity, ProviderError, RunCx, SecretString};
use millwright_testkit::github::FakeGitHub;

const FACTORY: &str = "millwright[bot]";

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    drive(future).expect("the future ran")
}

fn setup() -> (FakeGitHub, GitHubIssues) {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(FACTORY);
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    (
        fake.clone(),
        GitHubIssues::new(client, "acme", "web", FACTORY),
    )
}

#[test]
fn the_first_report_opens_one_task_that_is_not_a_factory_task() {
    let (fake, issues) = setup();
    let cx = RunCx::factory();
    assert_eq!(run(issues.drift_task(&cx)).expect("search"), None);
    let made = run(issues.report_drift(&cx, "the plan")).expect("created");
    let DriftWrite::Created(number) = made else {
        panic!("{made:?}");
    };
    assert_eq!(fake.issues_titled(DRIFT_TITLE), [number]);
    assert!(fake.issue_is_open(number));
    let body = fake.issue_body(number).expect("a body");
    assert!(body.starts_with("<!-- mw:drift -->\n"), "{body}");
    assert!(body.contains("the plan"), "{body}");
    assert_eq!(fake.issue_labels(number).len(), 0, "no intake label");
    assert_eq!(run(issues.drift_task(&cx)).expect("search"), Some(number));
}

#[test]
fn the_same_plan_twice_writes_once_and_a_new_plan_replaces_the_description() {
    let (fake, issues) = setup();
    let cx = RunCx::factory();
    let DriftWrite::Created(number) = run(issues.report_drift(&cx, "plan one")).expect("created")
    else {
        panic!("not created");
    };
    let writes = fake
        .requests()
        .iter()
        .filter(|line| !line.starts_with("GET "))
        .count();
    assert_eq!(
        run(issues.report_drift(&cx, "plan one")).expect("same"),
        DriftWrite::Unchanged(number)
    );
    assert_eq!(
        fake.requests()
            .iter()
            .filter(|line| !line.starts_with("GET "))
            .count(),
        writes,
        "an unchanged plan writes nothing"
    );
    assert_eq!(
        run(issues.report_drift(&cx, "plan two")).expect("new"),
        DriftWrite::Updated(number)
    );
    assert!(fake.issue_body(number).expect("body").contains("plan two"));
    assert_eq!(fake.issues_titled(DRIFT_TITLE), [number], "still one task");
}

#[test]
fn clearing_comments_and_closes_the_task_once() {
    let (fake, issues) = setup();
    let cx = RunCx::factory();
    let DriftWrite::Created(number) = run(issues.report_drift(&cx, "plan")).expect("created")
    else {
        panic!("not created");
    };
    assert_eq!(
        run(issues.clear_drift(&cx, "The drift is gone.")).expect("cleared"),
        Some(number)
    );
    assert!(!fake.issue_is_open(number));
    let comments = fake.issue_comments(number);
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].body, "The drift is gone.");
    assert_eq!(
        run(issues.clear_drift(&cx, "The drift is gone.")).expect("again"),
        None,
        "a closed task is not touched again"
    );
    assert_eq!(fake.issue_comments(number).len(), 1);
}

#[test]
fn a_new_task_opens_when_the_old_one_was_closed_by_a_person() {
    let (fake, issues) = setup();
    let cx = RunCx::factory();
    let DriftWrite::Created(first) = run(issues.report_drift(&cx, "plan")).expect("created") else {
        panic!("not created");
    };
    fake.close_issue(first);
    let DriftWrite::Created(second) = run(issues.report_drift(&cx, "plan")).expect("created")
    else {
        panic!("not created");
    };
    assert_ne!(first, second);
}

#[test]
fn an_issue_that_mw_did_not_create_is_never_changed() {
    let (fake, issues) = setup();
    let cx = RunCx::factory();
    fake.put_issue(3, DRIFT_TITLE);
    assert_eq!(
        run(issues.drift_task(&cx)).expect("search"),
        None,
        "a person's issue with the same title is not the task"
    );
    let DriftWrite::Created(number) = run(issues.report_drift(&cx, "plan")).expect("created")
    else {
        panic!("not created");
    };
    assert_ne!(number, 3);
    assert_eq!(fake.issue_body(3).as_deref(), Some(""));
    assert!(fake.issue_is_open(3));
    assert_eq!(
        run(issues.clear_drift(&cx, "gone")).expect("cleared"),
        Some(number)
    );
    assert!(fake.issue_is_open(3), "the person's issue stays open");
}

#[test]
fn only_the_factory_identity_writes_the_task() {
    let (fake, issues) = setup();
    let other = RunCx {
        identity: Identity::Other("mallory".to_owned()),
    };
    let refused = run(issues.report_drift(&other, "plan")).expect_err("refused");
    assert!(
        matches!(refused, ProviderError::Refused { .. }),
        "{refused:?}"
    );
    let refused = run(issues.clear_drift(&other, "gone")).expect_err("refused");
    assert!(
        matches!(refused, ProviderError::Refused { .. }),
        "{refused:?}"
    );
    assert_eq!(fake.issues_titled(DRIFT_TITLE), Vec::<u64>::new());
}
