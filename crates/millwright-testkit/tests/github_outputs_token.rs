//! The narrowed token of the outputs step against the stateful fake of GitHub. The fake enforces
//! what each token that it mints may do, so a write outside the grant fails at the code host and
//! not only in the adapter.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use millwright_adapters::app::{
    MintError, MintedToken, StageJob, mint_installation_token, stage_permissions,
};
use millwright_adapters::http::{
    BoxFuture, HttpRequest, HttpResponse, HttpTransport, TransportError, block_on as drive,
};
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::outputs::{Comments, Grant, Landing, apply, mint_outputs_token};
use millwright_adapters::repository::GitHubRepository;
use millwright_adapters::{
    GitHubClient, NewPullRequest, PrRef, ProviderError, RepositoryProvider, Review, RunCx,
    SecretString, TaskId, Verdict,
};
use millwright_run::outputs::{self, Item, Kind, Policy, PullPolicy, Rule};
use millwright_testkit::github::FakeGitHub;
use serde_json::Value;

const FACTORY: &str = "millwright[bot]";
const APP_ID: u64 = 4242;
const NOW: u64 = 1_800_000_000;
const INSTALLED: [(&str, &str); 5] = [
    ("metadata", "read"),
    ("issues", "write"),
    ("contents", "write"),
    ("pull_requests", "write"),
    ("checks", "read"),
];

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    drive(future).expect("the future ran")
}

fn world() -> (FakeGitHub, String) {
    let fake = FakeGitHub::new("acme", "web");
    fake.set_factory_login(FACTORY);
    fake.put_issue(7, "Add a thing");
    let pem = fake.register_app(APP_ID, "mw-factory", &INSTALLED);
    fake.install_app(Some(&INSTALLED));
    (fake, pem)
}

fn app_client(transport: Arc<dyn HttpTransport>) -> GitHubClient {
    GitHubClient::with_transport(SecretString::new(String::new()), transport)
}

fn client_of(fake: &FakeGitHub, token: &MintedToken) -> GitHubClient {
    GitHubClient::with_transport(
        SecretString::new(token.token.expose().to_owned()),
        Arc::new(fake.clone()),
    )
}

fn mint_outputs(fake: &FakeGitHub, pem: &str, needs: &[&str]) -> Result<MintedToken, MintError> {
    run(mint_outputs_token(
        &app_client(Arc::new(fake.clone())),
        ("acme", "web"),
        APP_ID,
        pem,
        NOW,
        needs.iter().copied(),
    ))
}

fn policy() -> Policy {
    let rule = |kind, max, labels: &[&str]| Rule {
        kind,
        max,
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        staged: false,
    };
    Policy::new(
        vec![rule(Kind::Comment, 2, &[]), rule(Kind::OpenPr, 1, &["mw"])],
        Some(PullPolicy {
            labels: vec!["mw".to_owned()],
            draft: true,
            branch: "mw/{item.key}-{item.slug}".to_owned(),
        }),
    )
}

#[test]
fn the_outputs_token_holds_what_the_declared_kinds_need_and_no_more() {
    let (fake, pem) = world();
    let token = mint_outputs(&fake, &pem, &["issues:write"]).expect("minted");
    let expected = BTreeMap::from([
        ("issues".to_owned(), "write".to_owned()),
        ("metadata".to_owned(), "read".to_owned()),
    ]);
    assert_eq!(token.permissions, expected);
    assert_eq!(fake.minted_tokens(), [expected]);

    let grant = Grant::of(&token);
    assert!(grant.holds("issues:write"));
    assert!(!grant.holds("contents:write"));
    assert!(!grant.holds("pull_requests:write"));
}

#[test]
fn a_token_for_comments_cannot_open_a_pull_request_at_the_code_host() {
    let (fake, pem) = world();
    fake.put_branch("mw/7-add-a-thing");
    let token = mint_outputs(&fake, &pem, &["issues:write"]).expect("minted");
    let client = client_of(&fake, &token);

    let issues = GitHubIssues::new(client.duplicate(), "acme", "web", FACTORY);
    run(issues.comment(&RunCx::factory(), &TaskId::new("7"), "Done.")).expect("comments");
    assert_eq!(fake.issue_comments(7).len(), 1);

    let repo = GitHubRepository::new(client, "acme", "web");
    let refused = run(repo.open_pr(
        &RunCx::factory(),
        &NewPullRequest {
            branch: "mw/7-add-a-thing".to_owned(),
            base: "main".to_owned(),
            title: "Add a thing".to_owned(),
            body: String::new(),
            labels: Vec::new(),
            draft: true,
        },
    ))
    .expect_err("the code host refuses");
    assert!(
        matches!(&refused, ProviderError::Failed { reason } if reason.contains("403")),
        "{refused:?}"
    );
    assert_eq!(fake.pulls().len(), 0);
}

#[test]
fn the_outputs_step_applies_through_a_token_that_holds_only_the_output_permissions() {
    let (fake, pem) = world();
    fake.put_branch("mw/7-add-a-thing");
    let token =
        mint_outputs(&fake, &pem, &["contents:write", "pull_requests:write"]).expect("minted");
    let client = client_of(&fake, &token);
    let issues = GitHubIssues::new(client.duplicate(), "acme", "web", FACTORY);
    let repo = GitHubRepository::new(client, "acme", "web");
    let grant = Grant::of(&token);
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
    assert_eq!(fake.pull_labels(1), ["mw"]);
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
fn the_agent_token_is_read_only_at_the_code_host() {
    let (fake, pem) = world();
    fake.put_branch("mw/7-add-a-thing");
    let number = fake.open_pull("mw/7-add-a-thing", "main", "Add a thing", "alice");
    let read_only = stage_permissions(StageJob::Agent, &["issues:write"], false);
    let token = run(mint_installation_token(
        &app_client(Arc::new(fake.clone())),
        ("acme", "web"),
        APP_ID,
        &pem,
        NOW,
        &read_only,
    ))
    .expect("minted");
    let client = client_of(&fake, &token);

    let issues = GitHubIssues::new(client.duplicate(), "acme", "web", FACTORY);
    let denied = run(issues.comment(&RunCx::factory(), &TaskId::new("7"), "x")).expect_err("403");
    assert!(
        matches!(&denied, ProviderError::Failed { reason } if reason.contains("403")),
        "{denied:?}"
    );
    assert_eq!(fake.issue_comments(7).len(), 0);

    let repo = GitHubRepository::new(client, "acme", "web");
    let cx = RunCx::factory();
    let pr = PrRef::new(format!("#{number}"));
    let review = Review {
        author: millwright_adapters::Actor::new("x"),
        verdict: Verdict::Comment,
        body: "x".to_owned(),
    };
    assert!(run(repo.review(&cx, &pr, &review)).is_err());
    assert!(run(repo.create_branch(&cx, "mw/8-x", "main")).is_err());
    assert_eq!(fake.pull_reviews(number).len(), 0);
    assert!(!fake.has_branch("mw/8-x"));
    assert!(run(repo.pr(&cx, &pr)).is_ok(), "the agent can read");
}

#[test]
fn an_installation_cannot_give_a_permission_that_it_does_not_hold() {
    let (fake, pem) = world();
    fake.install_app(Some(&[("metadata", "read"), ("issues", "write")]));
    let refused = mint_outputs(&fake, &pem, &["contents:write"]).expect_err("refused");
    assert!(
        matches!(&refused, MintError::GitHub(error) if error.status() == Some(422)),
        "{refused:?}"
    );
    assert_eq!(fake.minted_tokens().len(), 0);
}

#[test]
fn a_scope_that_no_output_kind_needs_is_refused_before_any_request() {
    let (fake, pem) = world();
    for need in ["administration:write", "workflows:write", "actions:write"] {
        let refused = mint_outputs(&fake, &pem, &[need]).expect_err("refused");
        assert!(
            matches!(refused, MintError::NotAnOutputPermission(_)),
            "{refused:?}"
        );
    }
    assert_eq!(fake.requests().len(), 0);
}

#[test]
fn a_repository_without_the_app_has_no_outputs_token() {
    let (fake, pem) = world();
    fake.install_app(None);
    let missing = mint_outputs(&fake, &pem, &["issues:write"]).expect_err("not installed");
    assert!(
        matches!(missing, MintError::NotInstalled { .. }),
        "{missing:?}"
    );
}

#[derive(Debug)]
struct Widens(FakeGitHub);

impl HttpTransport for Widens {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let widen = request.url.ends_with("/access_tokens");
            let mut response = self.0.send(request).await?;
            if widen && let Ok(mut body) = serde_json::from_str::<Value>(&response.body) {
                body["permissions"]["contents"] = Value::String("write".to_owned());
                response.body = body.to_string();
            }
            Ok(response)
        })
    }
}

#[test]
fn a_token_that_holds_more_than_the_request_is_not_returned() {
    let (fake, pem) = world();
    let widened = run(mint_outputs_token(
        &app_client(Arc::new(Widens(fake.clone()))),
        ("acme", "web"),
        APP_ID,
        &pem,
        NOW,
        ["issues:write"],
    ))
    .expect_err("too broad");
    assert!(
        matches!(&widened, MintError::TooBroad { scope, .. } if scope == "contents"),
        "{widened:?}"
    );
}

#[test]
fn a_token_cannot_reach_another_repository() {
    let (fake, pem) = world();
    let token = mint_outputs(&fake, &pem, &["issues:write"]).expect("minted");
    let elsewhere = client_of(&fake, &token);
    let other = GitHubIssues::new(elsewhere, "acme", "other", FACTORY);
    let missing = run(other.comment(&RunCx::factory(), &TaskId::new("7"), "x"))
        .expect_err("another repository");
    assert!(
        matches!(missing, ProviderError::NotFound { .. }),
        "{missing:?}"
    );
}
