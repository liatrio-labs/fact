//! The `github` repository adapter against the stateful fake of GitHub.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use fact_adapters::capability::Capability;
use fact_adapters::http::{Method, block_on as drive};
use fact_adapters::model::{CheckState, NewPullRequest, PrState, Review, Verdict};
use fact_adapters::repository::GitHubRepository;
use fact_adapters::{
    Actor, GitHubClient, PrRef, Provider, ProviderError, RawEvent, RepositoryProvider, RunCx,
    SecretString,
};
use fact_testkit::conformance::{self, RepositoryFixtures};
use fact_testkit::github::{FakeGitHub, FakePullState};

const FACTORY: &str = "fact[bot]";

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    drive(future).expect("the future ran")
}

fn raw(name: &str, fields: &[(&str, &str)]) -> RawEvent {
    RawEvent {
        name: name.to_owned(),
        fields: fields
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    }
}

fn setup() -> (FakeGitHub, GitHubRepository) {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(FACTORY);
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    (fake.clone(), GitHubRepository::new(client, "acme", "web"))
}

fn request(branch: &str) -> NewPullRequest {
    NewPullRequest {
        branch: branch.to_owned(),
        base: "main".to_owned(),
        title: "Add a thing".to_owned(),
        body: "Why.".to_owned(),
        labels: vec!["fact:pr".to_owned()],
        draft: true,
    }
}

fn review(verdict: Verdict, body: &str) -> Review {
    Review {
        author: Actor::new("ignored"),
        verdict,
        body: body.to_owned(),
    }
}

fn cx() -> RunCx {
    RunCx::factory()
}

fn fixtures(fake: &FakeGitHub) -> RepositoryFixtures {
    fake.put_branch("fact/1-fix");
    fake.put_branch("fact/2-new");
    let number = fake.open_pull("fact/1-fix", "main", "Fix", "alice");
    assert_eq!(number, 1);
    RepositoryFixtures {
        base: "main".to_owned(),
        branch: "fact/1-fix".to_owned(),
        pr: PrRef::new("#1"),
        fresh_branch: "fact/2-new".to_owned(),
        opened: raw(
            "pull_request",
            &[("action", "opened"), ("branch", "fact/1-fix")],
        ),
        merged: raw(
            "pull_request",
            &[
                ("action", "closed"),
                ("merged", "true"),
                ("branch", "fact/1-fix"),
            ],
        ),
        reviewed: raw(
            "pull_request_review",
            &[("action", "submitted"), ("branch", "fact/1-fix")],
        ),
        unrelated: raw("push", &[("branch", "fact/1-fix")]),
    }
}

#[test]
fn the_adapter_passes_the_repository_conformance_suite() {
    let (fake, github) = setup();
    conformance::repository(&github, &fixtures(&fake))
        .into_result()
        .expect("conformance");
}

#[test]
fn a_branch_is_created_from_the_base_and_only_under_fact() {
    let (fake, github) = setup();
    run(github.create_branch(&cx(), "fact/7-fix", "main")).expect("created");
    assert!(fake.has_branch("fact/7-fix"));

    let writes = fake.writes();
    run(github.create_branch(&cx(), "fact/7-fix", "main")).expect("the second call is a no-op");
    assert_eq!(
        fake.writes() - writes,
        1,
        "the second call tried one create and stopped there"
    );

    let writes = fake.writes();
    let refused = run(github.create_branch(&cx(), "feature/x", "main")).expect_err("refused");
    assert!(
        matches!(refused, ProviderError::Refused { .. }),
        "{refused:?}"
    );
    assert!(!fake.has_branch("feature/x"));
    assert_eq!(fake.writes(), writes, "a refused branch reaches no write");

    let missing = run(github.create_branch(&cx(), "fact/8-fix", "nowhere")).expect_err("missing");
    assert!(
        matches!(missing, ProviderError::NotFound { .. }),
        "{missing:?}"
    );
}

#[test]
fn a_pull_request_carries_its_text_its_base_its_draft_flag_and_its_labels() {
    let (fake, github) = setup();
    fake.put_branch("fact/7-fix");
    let opened = run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("opened");
    assert_eq!(opened, PrRef::new("#1"));

    let pulls = fake.pulls();
    assert_eq!(pulls.len(), 1);
    let pull = &pulls[0];
    assert_eq!(
        (
            pull.title.as_str(),
            pull.body.as_str(),
            pull.head.as_str(),
            pull.base.as_str()
        ),
        ("Add a thing", "Why.", "fact/7-fix", "main")
    );
    assert!(pull.draft);
    assert_eq!(fake.pull_labels(1), ["fact:pr"]);
}

#[test]
fn opening_a_pull_request_again_changes_nothing() {
    let (fake, github) = setup();
    fake.put_branch("fact/7-fix");
    let first = run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("opened");
    let writes = fake.writes();
    let second = run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("found");
    assert_eq!(first, second);
    assert_eq!(fake.writes(), writes, "the second call wrote nothing");
    assert_eq!(fake.pulls().len(), 1);
}

#[test]
fn a_label_that_is_missing_from_an_open_pull_request_is_added_and_the_rest_are_not() {
    let (fake, github) = setup();
    fake.put_branch("fact/7-fix");
    run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("opened");
    let mut more = request("fact/7-fix");
    more.labels = vec!["fact:pr".to_owned(), "needs-review".to_owned()];
    run(github.open_pr(&cx(), &more)).expect("found");
    assert_eq!(fake.pull_labels(1), ["fact:pr", "needs-review"]);
}

#[test]
fn a_pull_request_that_was_merged_leaves_the_branch_free_for_a_new_one() {
    let (fake, github) = setup();
    fake.put_branch("fact/7-fix");
    let first = run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("opened");
    fake.close_pull(1, true);
    let second = run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("opened again");
    assert_ne!(first, second);
}

#[test]
fn a_pull_request_for_a_branch_that_does_not_exist_is_not_found() {
    let (fake, github) = setup();
    let missing = run(github.open_pr(&cx(), &request("fact/never"))).expect_err("missing");
    assert!(
        matches!(missing, ProviderError::NotFound { .. }),
        "{missing:?}"
    );
    assert_eq!(fake.pulls().len(), 0);
}

#[test]
fn a_pull_request_reads_back_its_branch_its_state_and_its_reviews() {
    let (fake, github) = setup();
    fixtures(&fake);
    let pr = PrRef::new("#1");
    let open = run(github.pr(&cx(), &pr)).expect("read");
    assert_eq!(
        (open.branch.as_str(), open.state),
        ("fact/1-fix", PrState::Open)
    );
    assert_eq!(open.reviews.len(), 0);

    run(github.review(&cx(), &pr, &review(Verdict::Approve, ""))).expect("approved");
    run(github.review(&cx(), &pr, &review(Verdict::Comment, "Looks fine."))).expect("commented");
    let reviewed = run(github.pr(&cx(), &pr)).expect("read");
    let seen: Vec<(Verdict, &str, &str)> = reviewed
        .reviews
        .iter()
        .map(|r| (r.verdict, r.author.as_str(), r.body.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            (Verdict::Approve, FACTORY, ""),
            (Verdict::Comment, FACTORY, "Looks fine.")
        ]
    );

    fake.close_pull(1, true);
    assert_eq!(
        run(github.pr(&cx(), &pr)).expect("read").state,
        PrState::Merged
    );
}

#[test]
fn a_pull_request_closed_without_a_merge_reads_as_closed() {
    let (fake, github) = setup();
    fixtures(&fake);
    fake.close_pull(1, false);
    let closed = run(github.pr(&cx(), &PrRef::new("#1"))).expect("read");
    assert_eq!(closed.state, PrState::Closed);
    assert_eq!(fake.pulls()[0].state, FakePullState::Closed);
}

#[test]
fn a_review_of_the_pull_request_the_factory_opened_can_only_comment() {
    let (fake, github) = setup();
    fake.put_branch("fact/7-fix");
    let pr = run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("opened");

    for verdict in [Verdict::Approve, Verdict::RequestChanges] {
        let refused = run(github.review(&cx(), &pr, &review(verdict, "x"))).expect_err("refused");
        match refused {
            ProviderError::Refused { reason } => {
                assert!(reason.contains("your own pull request"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
    }
    run(github.review(&cx(), &pr, &review(Verdict::Comment, "Noted."))).expect("comments");
    assert_eq!(fake.pull_reviews(1).len(), 1);
}

#[test]
fn a_review_that_asks_for_changes_needs_text() {
    let (fake, github) = setup();
    fixtures(&fake);
    let refused = run(github.review(
        &cx(),
        &PrRef::new("#1"),
        &review(Verdict::RequestChanges, " "),
    ))
    .expect_err("refused");
    assert!(
        matches!(refused, ProviderError::Refused { .. }),
        "{refused:?}"
    );
    assert_eq!(fake.pull_reviews(1).len(), 0);
}

#[test]
fn a_review_of_a_pull_request_that_does_not_exist_is_not_found() {
    let (_fake, github) = setup();
    let missing = run(github.review(&cx(), &PrRef::new("#9"), &review(Verdict::Comment, "x")))
        .expect_err("missing");
    assert!(
        matches!(missing, ProviderError::NotFound { .. }),
        "{missing:?}"
    );
    let odd = run(github.pr(&cx(), &PrRef::new("pr-x"))).expect_err("not a number");
    assert!(matches!(odd, ProviderError::NotFound { .. }), "{odd:?}");
}

#[test]
fn checks_are_read_from_the_check_runs_of_the_head_commit() {
    let (fake, github) = setup();
    fixtures(&fake);
    fake.put_check_run(1, "build", "completed", Some("success"));
    fake.put_check_run(1, "test", "completed", Some("failure"));
    fake.put_check_run(1, "lint", "in_progress", None);
    let mut checks: Vec<(String, CheckState)> = run(github.checks(&cx(), &PrRef::new("#1")))
        .expect("read")
        .into_iter()
        .map(|check| (check.name, check.state))
        .collect();
    checks.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        checks,
        [
            ("build".to_owned(), CheckState::Passed),
            ("lint".to_owned(), CheckState::Pending),
            ("test".to_owned(), CheckState::Failed),
        ]
    );
}

#[test]
fn every_check_run_is_read_when_there_are_more_than_one_page() {
    let (fake, github) = setup();
    fixtures(&fake);
    for n in 0..130 {
        fake.put_check_run(1, &format!("job-{n:03}"), "completed", Some("success"));
    }
    let checks = run(github.checks(&cx(), &PrRef::new("#1"))).expect("read");
    assert_eq!(checks.len(), 130);
}

#[test]
fn a_call_that_the_table_does_not_allow_never_reaches_github() {
    let (fake, github) = setup();
    assert!(github.require(Capability::PrReview).is_ok());
    assert!(github.require(Capability::Provision).is_err());
    assert_eq!(github.id(), "github");
    assert_eq!(fake.requests().len(), 0);
}

#[test]
fn a_pull_request_that_someone_opens_first_is_the_one_returned() {
    let (fake, github) = setup();
    fake.put_branch("fact/7-fix");
    fake.before_request(Method::Post, "/pulls", 0, |github| {
        let _ = github.open_pull("fact/7-fix", "main", "Opened by a person", "alice");
    });
    let found = run(github.open_pr(&cx(), &request("fact/7-fix"))).expect("found");
    assert_eq!(found, PrRef::new("#1"));
    assert_eq!(fake.pulls().len(), 1);
    assert_eq!(fake.pull_labels(1), ["fact:pr"]);
}
