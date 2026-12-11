//! Output permission narrowing and `outputs::apply` enforcement against the stateful fake of
//! GitHub. Token minting and workflow-role scope ceilings are enforced by `fact-broker`
//! (tested in `fact-broker/tests/broker_security.rs`).
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use fact_adapters::http::block_on as drive;
use fact_adapters::issues::GitHubIssues;
use fact_adapters::outputs::{Grant, Landing, OutputPermissionError, apply, outputs_permissions};
use fact_adapters::repository::GitHubRepository;
use fact_adapters::{GitHubClient, RunCx, SecretString, TaskId};
use fact_run::outputs::{self, Item, Kind, Policy, PullPolicy, Rule};
use fact_testkit::github::FakeGitHub;

const FACTORY: &str = "fact[bot]";

fn world() -> FakeGitHub {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(FACTORY);
    fake.put_issue(7, "Add a thing");
    fake
}

fn client_of(fake: &FakeGitHub) -> GitHubClient {
    GitHubClient::with_transport(
        SecretString::new("test-token".to_owned()),
        Arc::new(fake.clone()),
    )
}

fn policy() -> Policy {
    let rule = |kind, max, labels: &[&str]| Rule {
        kind,
        max,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        staged: false,
    };
    Policy::new(
        vec![
            rule(Kind::Comment, 2, &[]),
            rule(Kind::OpenPr, 1, &["fact"]),
        ],
        Some(PullPolicy {
            labels: vec!["fact".to_owned()],
            draft: true,
            branch: "fact/{item.key}-{item.slug}".to_owned(),
        }),
    )
}

#[test]
fn the_outputs_permissions_hold_what_the_declared_kinds_need_and_no_more() {
    let perms = outputs_permissions(["issues:write"]).expect("valid");
    let expected = BTreeMap::from([
        ("issues".to_owned(), "write".to_owned()),
        ("metadata".to_owned(), "read".to_owned()),
    ]);
    assert_eq!(perms, expected);

    let grant = Grant::from_permissions(&perms);
    assert!(grant.holds("issues:write"));
    assert!(grant.holds("issues:read"));
    assert!(!grant.holds("contents:write"));
    assert!(!grant.holds("pull_requests:write"));
}

#[test]
fn the_outputs_step_applies_through_a_grant_that_holds_only_the_output_permissions() {
    let fake = world();
    fake.put_branch("fact/7-add-a-thing");
    let perms = outputs_permissions(["contents:write", "pull_requests:write"]).expect("valid");
    let client = client_of(&fake);
    let issues = GitHubIssues::new(client.duplicate(), "acme", "web", FACTORY);
    let repo = GitHubRepository::new(client, "acme", "web");
    let grant = Grant::from_permissions(&perms);
    let cx = RunCx::factory();
    let task = TaskId::new("7");
    let landing = Landing {
        project_tool: &issues,
        repository: Some(&repo),
        task: &task,
        base: "main",
        pull: None,
        identity: &cx,
        grant: &grant,
    };
    let document = outputs::parse(
        r#"{"outcome":"done","writes":[
            {"kind":"open-pr","title":"Add a thing","body":"Why."},
            {"kind":"comment","body":"Opened."}]}"#,
    )
    .expect("parses");
    let checked = outputs::check(
        &policy(),
        &document,
        &Item {
            key: "7",
            slug: "add-a-thing",
        },
    );
    let applied = drive(apply(&landing, &checked)).expect("runs");

    let shape: Vec<_> = applied
        .records
        .iter()
        .map(|record| (record.kind.as_str(), record.applied))
        .collect();
    assert_eq!(shape, [("open-pr", true), ("comment", false)]);
    assert!(
        applied.records[1]
            .rejected
            .as_deref()
            .is_some_and(|reason| reason.contains("lacks `issues:write`")),
        "{:?}",
        applied.records
    );
    assert_eq!(fake.pulls().len(), 1);
    assert_eq!(fake.pull_labels(1), ["fact"]);
    assert_eq!(fake.issue_comments(7).len(), 0);
    assert!(
        fake.requests()
            .iter()
            .all(|request| !request.contains("/issues/7/comments")),
        "the comment was not attempted: {:?}",
        fake.requests()
    );
}

#[test]
fn a_scope_that_no_output_kind_needs_is_refused() {
    for need in ["administration:write", "workflows:write", "actions:write"] {
        let refused = outputs_permissions([need]).expect_err("refused");
        assert!(matches!(refused, OutputPermissionError(_)), "{refused:?}");
    }
}
