//! The outputs step against the `github` code host adapter and the `github-issues` adapter, with
//! the stateful fake of GitHub underneath both.
#![allow(clippy::expect_used)]

use std::sync::Arc;

use millwright_adapters::http::block_on as drive;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::outputs::{Grant, Landing, apply};
use millwright_adapters::repository::GitHubRepository;
use millwright_adapters::{GitHubClient, PrRef, RepositoryProvider, RunCx, SecretString, TaskId};
use millwright_run::outputs::{self, Item, Kind, Policy, PullPolicy, Rule};
use millwright_testkit::github::FakeGitHub;

const FACTORY: &str = "millwright[bot]";
const FULL_GRANT: [&str; 3] = ["issues:write", "contents:write", "pull_requests:write"];

fn rule(kind: Kind, max: u64, labels: &[&str]) -> Rule {
    Rule {
        kind,
        max,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        staged: false,
    }
}

fn policy() -> Policy {
    Policy::new(
        vec![
            rule(Kind::Comment, 2, &[]),
            rule(Kind::OpenPr, 1, &["mw"]),
            rule(Kind::Review, 2, &[]),
        ],
        Some(PullPolicy {
            labels: vec!["mw".to_owned()],
            draft: true,
            branch: "mw/{item.key}-{item.slug}".to_owned(),
        }),
    )
}

fn world() -> (FakeGitHub, GitHubIssues, GitHubRepository) {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(FACTORY);
    fake.put_issue(7, "Add a thing");
    let client =
        || GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    (
        fake.clone(),
        GitHubIssues::new(client(), "acme", "web", FACTORY),
        GitHubRepository::new(client(), "acme", "web"),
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

#[test]
fn the_outputs_step_opens_the_pull_request_and_the_marker_ties_it_to_the_task() {
    let (fake, issues, repo) = world();
    let cx = RunCx::factory();
    drive(repo.create_branch(&cx, "mw/7-add-a-thing", "main"))
        .expect("runs")
        .expect("the finish job pushed the branch");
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
            {"kind":"comment","body":"Done."},
            {"kind":"open-pr","title":"Add a thing","body":"Why."}]}"#,
    );
    let applied = drive(apply(&landing, &result)).expect("runs");
    assert_eq!(applied.failed, 0, "{:?}", applied.records);
    let opened = applied
        .records
        .iter()
        .find(|record| record.kind == "open-pr")
        .and_then(|record| record.id.clone());
    assert_eq!(opened.as_deref(), Some("#1"));

    let pulls = fake.pulls();
    assert_eq!(pulls.len(), 1);
    assert_eq!(pulls[0].head, "mw/7-add-a-thing");
    assert_eq!(pulls[0].base, "main");
    assert!(pulls[0].draft);
    assert_eq!(pulls[0].body, "Why.\n\n<!-- mw:item 7 -->");
    assert_eq!(fake.pull_labels(1), ["mw"]);
    assert_eq!(fake.issue_comments(7).len(), 1);
}

#[test]
fn a_second_run_of_the_same_step_opens_no_second_pull_request() {
    let (fake, issues, repo) = world();
    let cx = RunCx::factory();
    drive(repo.create_branch(&cx, "mw/7-add-a-thing", "main"))
        .expect("runs")
        .expect("branch");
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
    let text = r#"{"outcome":"done","writes":[{"kind":"open-pr","title":"Add a thing"}]}"#;
    drive(apply(&landing, &checked(text))).expect("runs");
    let writes = fake.writes();
    let again = drive(apply(&landing, &checked(text))).expect("runs");
    assert_eq!(again.failed, 0, "{:?}", again.records);
    assert_eq!(fake.writes(), writes, "the second run wrote nothing");
    assert_eq!(fake.pulls().len(), 1);
}

#[test]
fn a_review_lands_on_the_pull_request_of_the_task_but_not_as_an_approval_of_its_own_work() {
    let (fake, issues, repo) = world();
    fake.put_branch("mw/7-add-a-thing");
    let cx = RunCx::factory();
    let number = fake.open_pull("mw/7-add-a-thing", "main", "Add a thing", FACTORY);
    let pull = PrRef::new(format!("#{number}"));
    let grant = Grant::new(FULL_GRANT);
    let task = TaskId::new("7");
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
            {"kind":"review","verdict":"comment","body":"Two nits."},
            {"kind":"review","verdict":"approve","body":"Good."}]}"#,
    );
    let applied = drive(apply(&landing, &result)).expect("runs");
    let shape: Vec<_> = applied
        .records
        .iter()
        .map(|record| {
            (
                record.kind.as_str(),
                record.applied,
                record.rejected.clone(),
            )
        })
        .collect();
    assert_eq!(shape[0], ("review", true, None));
    assert_eq!(shape[1].0, "review");
    assert!(!shape[1].1);
    assert!(
        shape[1]
            .2
            .as_deref()
            .is_some_and(|reason| reason.contains("your own pull request")),
        "{shape:?}"
    );
    assert_eq!(applied.failed, 1);
    let reviews = fake.pull_reviews(number);
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].body, "Two nits.");
}

#[test]
fn a_review_by_the_factory_of_a_pull_request_that_a_person_opened_can_approve() {
    let (fake, issues, repo) = world();
    fake.put_branch("mw/7-add-a-thing");
    let cx = RunCx::factory();
    let number = fake.open_pull("mw/7-add-a-thing", "main", "Add a thing", "alice");
    let pull = PrRef::new(format!("#{number}"));
    let grant = Grant::new(["pull_requests:write"]);
    let task = TaskId::new("7");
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
        r#"{"outcome":"done","writes":[{"kind":"review","verdict":"approve","body":"Good."}]}"#,
    );
    let applied = drive(apply(&landing, &result)).expect("runs");
    assert_eq!(applied.failed, 0, "{:?}", applied.records);
    assert_eq!(fake.pull_reviews(number)[0].state, "APPROVED");
}
