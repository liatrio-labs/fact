#![allow(clippy::expect_used)]

use std::sync::Arc;

use millwright_adapters::http::block_on as drive;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::outputs::{Grant, Landing, apply};
use millwright_adapters::{GitHubClient, PrRef, RunCx, SecretString, TaskId, Verdict};
use millwright_run::outputs::{self, Item, Kind, Policy, PullPolicy, Rule};
use millwright_testkit::fake::FakeRepository;
use millwright_testkit::github::FakeGitHub;

const FACTORY: &str = "millwright[bot]";

fn rule(kind: Kind, max: u64, labels: &[&str], staged: bool) -> Rule {
    Rule {
        kind,
        max,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        staged,
    }
}

fn policy() -> Policy {
    Policy::new(
        vec![
            rule(Kind::Comment, 2, &[], false),
            rule(Kind::AddLabels, 1, &["needs-tests"], false),
            rule(Kind::OpenPr, 1, &["mw"], false),
            rule(Kind::Review, 1, &[], false),
        ],
        Some(PullPolicy {
            labels: vec!["mw".to_owned()],
            draft: true,
            branch: "mw/{item.key}-{item.slug}".to_owned(),
        }),
    )
}

fn world() -> (FakeGitHub, GitHubIssues, FakeRepository) {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(FACTORY);
    fake.put_issue(7, "Add a thing");
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    (
        fake.clone(),
        GitHubIssues::new(client, "acme", "web", FACTORY),
        FakeRepository::new(),
    )
}

fn checked(text: &str) -> outputs::Checked {
    let document = outputs::parse(text).expect("parses");
    outputs::check(
        &policy(),
        &document,
        &Item {
            key: "7",
            slug: "add-a-thing",
        },
    )
}

const FULL_GRANT: [&str; 3] = ["issues:write", "contents:write", "pull_requests:write"];

#[test]
fn accepted_writes_land_and_each_is_recorded() {
    let (fake, issues, repo) = world();
    let cx = RunCx::factory();
    drive(millwright_adapters::RepositoryProvider::create_branch(
        &repo,
        &cx,
        "mw/7-add-a-thing",
        "main",
    ))
    .expect("runs")
    .expect("the finish job pushed the branch");
    let grant = Grant::new(FULL_GRANT);
    let task = TaskId::new("7");
    let pull = PrRef::new("pr-1");
    let landing = Landing {
        project_tool: &issues,
        repository: Some(&repo),
        task: &task,
        base: "main",
        pull: Some(&pull),
        identity: &cx,
        grant: &grant,
    };
    let result = checked(
        r#"{"outcome":"done","writes":[
            {"kind":"comment","body":"Done."},
            {"kind":"add-labels","labels":["needs-tests"]},
            {"kind":"open-pr","title":"Add a thing","body":"Why."},
            {"kind":"review","verdict":"approve","body":"Fine."},
            {"kind":"add-labels","labels":["admin"]}]}"#,
    );
    let applied = drive(apply(&landing, &result)).expect("runs");
    assert_eq!(applied.failed, 0, "{:?}", applied.records);
    let shape: Vec<_> = applied
        .records
        .iter()
        .map(|r| (r.kind.as_str(), r.applied, r.rejected.is_some()))
        .collect();
    assert_eq!(
        shape,
        [
            ("comment", true, false),
            ("add-labels", true, false),
            ("open-pr", true, false),
            ("review", true, false),
            ("add-labels", false, true),
        ]
    );
    assert!(fake.issue_labels(7).contains("needs-tests"));
    assert!(!fake.issue_labels(7).contains("admin"));
    assert_eq!(fake.issue_comments(7).len(), 1);
    let opened = repo.opened();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].branch, "mw/7-add-a-thing");
    assert_eq!(opened[0].labels, ["mw"]);
    assert!(opened[0].draft);
    assert_eq!(opened[0].body, "Why.\n\n<!-- mw:item 7 -->");
}

#[test]
fn a_write_the_token_cannot_make_is_not_attempted() {
    let (fake, issues, repo) = world();
    let cx = RunCx::factory();
    let grant = Grant::new(["issues:write"]);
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
    let result = checked(
        r#"{"outcome":"done","writes":[
            {"kind":"open-pr","title":"Add a thing"},{"kind":"comment","body":"Still here."}]}"#,
    );
    let applied = drive(apply(&landing, &result)).expect("runs");
    assert_eq!(applied.failed, 1);
    assert_eq!(repo.opened().len(), 0);
    assert!(
        applied.records[0]
            .rejected
            .as_deref()
            .is_some_and(|reason| reason.contains("contents:write"))
    );
    assert_eq!(fake.issue_comments(7).len(), 1);
}

#[test]
fn a_failed_write_is_recorded_as_rejected_and_the_rest_go_on() {
    let (fake, issues, repo) = world();
    let cx = RunCx::factory();
    let grant = Grant::new(FULL_GRANT);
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
    let result = checked(
        r#"{"outcome":"done","writes":[
            {"kind":"review","verdict":"comment","body":"No pull request yet."},{"kind":"comment","body":"Next."}]}"#,
    );
    let applied = drive(apply(&landing, &result)).expect("runs");
    assert_eq!(applied.failed, 1);
    assert_eq!(applied.records[1].kind, "comment");
    assert!(applied.records[1].applied);
    assert_eq!(fake.issue_comments(7).len(), 1);
}

#[test]
fn staged_writes_are_recorded_and_nothing_lands() {
    let (fake, issues, repo) = world();
    let staged_policy = Policy::new(vec![rule(Kind::Comment, 1, &[], true)], None);
    let document =
        outputs::parse(r#"{"outcome":"done","writes":[{"kind":"comment","body":"later"}]}"#)
            .expect("parses");
    let result = outputs::check(
        &staged_policy,
        &document,
        &Item {
            key: "7",
            slug: "x",
        },
    );
    let cx = RunCx::factory();
    let grant = Grant::new(FULL_GRANT);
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
    let applied = drive(apply(&landing, &result)).expect("runs");
    assert_eq!(applied.records.len(), 1);
    assert!(applied.records[0].staged && !applied.records[0].applied);
    assert_eq!(fake.issue_comments(7).len(), 0);
}

#[test]
fn only_the_factory_identity_may_write() {
    let (fake, issues, repo) = world();
    let cx = RunCx {
        identity: millwright_adapters::Identity::Other("mallory".to_owned()),
    };
    let grant = Grant::new(FULL_GRANT);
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
    let result = checked(r#"{"outcome":"done","writes":[{"kind":"comment","body":"hi"}]}"#);
    let applied = drive(apply(&landing, &result)).expect("runs");
    assert_eq!(applied.failed, 1);
    assert_eq!(fake.issue_comments(7).len(), 0);
}

#[test]
fn the_verdict_of_a_review_reaches_the_code_host() {
    let (_fake, issues, repo) = world();
    let cx = RunCx::factory();
    let grant = Grant::new(FULL_GRANT);
    let task = TaskId::new("7");
    let pull = PrRef::new("pr-1");
    let landing = Landing {
        project_tool: &issues,
        repository: Some(&repo),
        task: &task,
        base: "main",
        pull: Some(&pull),
        identity: &cx,
        grant: &grant,
    };
    let result = checked(
        r#"{"outcome":"done","writes":[{"kind":"review","verdict":"request-changes","body":"Needs tests."}]}"#,
    );
    assert_eq!(result.outcome, "changes-requested");
    drive(apply(&landing, &result)).expect("runs");
    let reviews = drive(millwright_adapters::RepositoryProvider::pr(
        &repo, &cx, &pull,
    ))
    .expect("runs")
    .expect("reads")
    .reviews;
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].verdict, Verdict::RequestChanges);
    assert_eq!(reviews[0].body, "Needs tests.");
}
