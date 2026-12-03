//! `mw doctor` state collection against committed, synthetic cassettes.
//!
//! The cassettes hold invented repository data for `acme/web`. They never came from a real
//! repository. The replay is strict: a request that the code does not make, or makes in
//! another order, fails the test, so each test also pins the read-only request sequence.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::sync::Arc;

use millwright_adapters::doctor::state::{
    ActionsSettings, Probe, RepoState, RuleSource, TokenPermissions, collect,
};
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::{Method, block_on};
use millwright_adapters::secret::SecretString;
use millwright_testkit::http::{Cassette, ReplayTransport};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn load(name: &str) -> TestResult<Cassette> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/cassettes")
        .join(name);
    Ok(Cassette::load(&path)?)
}

fn collect_from(name: &str) -> TestResult<RepoState> {
    collect_cassette(load(name)?)
}

fn collect_cassette(mut cassette: Cassette) -> TestResult<RepoState> {
    if let Some(app) = cassette.exchanges.iter().position(|exchange| {
        exchange
            .request
            .path
            .contains("/actions/variables/MW_APP_ID")
    }) {
        cassette.exchanges.truncate(app);
    }
    let replay = Arc::new(ReplayTransport::new(cassette));
    let client = GitHubClient::with_transport(SecretString::new("tok_replay"), replay.clone());
    block_on(client.authenticated_user())??;
    let repository = block_on(client.repository("acme", "web"))??;
    let state = block_on(collect(&client, repository, true))?;
    replay.assert_exhausted()?;
    Ok(state)
}

/// The healthy cassette, with the answer of the CODEOWNERS errors call replaced.
fn healthy_with_owner_errors(status: u16, body: &str) -> TestResult<Cassette> {
    let mut cassette = load("doctor-github-healthy.json")?;
    let exchange = cassette
        .exchanges
        .iter_mut()
        .find(|exchange| exchange.request.path.contains("/codeowners/errors"))
        .ok_or("the healthy cassette has no CODEOWNERS errors call")?;
    exchange.response.status = status;
    body.clone_into(&mut exchange.response.body);
    Ok(cassette)
}

#[test]
fn every_doctor_cassette_only_reads() -> TestResult {
    for name in [
        "doctor-github-healthy.json",
        "doctor-github-findings.json",
        "doctor-github-unreadable.json",
    ] {
        for exchange in &load(name)?.exchanges {
            assert_eq!(exchange.request.method, Method::Get.as_str(), "{name}");
        }
    }
    Ok(())
}

#[test]
fn healthy_repository_is_read_in_full() -> TestResult {
    let state = collect_from("doctor-github-healthy.json")?;
    assert_eq!(state.repository.default_branch, "main");
    assert_eq!(
        state.actions,
        Probe::Found(ActionsSettings {
            enabled: true,
            default_token: TokenPermissions::Read,
            can_create_pull_requests: true,
        })
    );
    let Probe::Found(rules) = &state.branch_rules else {
        panic!("branch rules are readable: {:?}", state.branch_rules);
    };
    assert_eq!(rules.requires_pull_request, Some(RuleSource::Ruleset));
    let Probe::Found(rulesets) = &state.push_rulesets else {
        panic!("push rulesets are readable: {:?}", state.push_rulesets);
    };
    assert_eq!(rulesets.len(), 1);
    assert_eq!(rulesets[0].enforcement, "active");
    assert_eq!(rulesets[0].app_can_bypass, Some(false));
    assert_eq!(rulesets[0].ignored_paths, Vec::<String>::new());
    assert!(
        rulesets[0]
            .restricted_paths
            .iter()
            .any(|p| p == ".github/workflows/**")
    );
    let Probe::Found(codeowners) = &state.codeowners else {
        panic!("CODEOWNERS is readable: {:?}", state.codeowners);
    };
    assert_eq!(codeowners.path, ".github/CODEOWNERS");
    assert_eq!(codeowners.rejected, Probe::Found(BTreeMap::new()));
    let Some(Probe::Found(stores)) = &state.stores else {
        panic!("stores are readable: {:?}", state.stores);
    };
    assert!(stores.repo_secrets.contains("MW_ANTHROPIC_API_KEY"));
    Ok(())
}

#[test]
fn findings_repository_has_no_pull_request_rule_and_no_push_ruleset() -> TestResult {
    let state = collect_from("doctor-github-findings.json")?;
    assert_eq!(
        state.actions,
        Probe::Found(ActionsSettings {
            enabled: true,
            default_token: TokenPermissions::Write,
            can_create_pull_requests: false,
        })
    );
    let Probe::Found(rules) = &state.branch_rules else {
        panic!("branch rules are readable: {:?}", state.branch_rules);
    };
    assert_eq!(rules.requires_pull_request, None);
    assert_eq!(state.push_rulesets, Probe::Found(Vec::new()));
    let Probe::Found(codeowners) = &state.codeowners else {
        panic!("CODEOWNERS is readable: {:?}", state.codeowners);
    };
    assert!(!codeowners.text.contains(".github/workflows"));
    Ok(())
}

#[test]
fn forbidden_settings_are_unavailable_and_never_absent() -> TestResult {
    let state = collect_from("doctor-github-unreadable.json")?;
    assert!(matches!(state.actions, Probe::Unavailable(_)));
    assert!(matches!(state.push_rulesets, Probe::Unavailable(_)));
    assert!(matches!(state.codeowners, Probe::Unavailable(_)));
    assert!(matches!(state.stores, Some(Probe::Unavailable(_))));
    assert!(matches!(state.branch_rules, Probe::Unavailable(_)));
    Ok(())
}

#[test]
fn rejected_owners_are_counted_for_each_line() -> TestResult {
    let errors = r#"{"errors":[
        {"line":3,"column":23,"kind":"Unknown owner","path":".github/CODEOWNERS"},
        {"line":3,"column":40,"kind":"Invalid owner","path":".github/CODEOWNERS"},
        {"line":2,"column":1,"kind":"Invalid pattern","path":".github/CODEOWNERS"}
    ]}"#;
    let state = collect_cassette(healthy_with_owner_errors(200, errors)?)?;
    let Probe::Found(file) = &state.codeowners else {
        panic!("CODEOWNERS is readable: {:?}", state.codeowners);
    };
    assert_eq!(
        file.rejected,
        Probe::Found(BTreeMap::from([(3, 2), (2, usize::MAX)]))
    );
    Ok(())
}

#[test]
fn an_unreadable_errors_call_does_not_hide_the_file() -> TestResult {
    let body = r#"{"message":"Resource not accessible by integration"}"#;
    let state = collect_cassette(healthy_with_owner_errors(403, body)?)?;
    let Probe::Found(file) = &state.codeowners else {
        panic!("CODEOWNERS is readable: {:?}", state.codeowners);
    };
    assert!(matches!(file.rejected, Probe::Unavailable(_)));
    assert!(file.text.contains("@acme/security"));
    Ok(())
}

#[test]
fn omitted_bypass_actors_and_ignored_paths_are_kept_apart_from_empty() -> TestResult {
    let mut cassette = load("doctor-github-healthy.json")?;
    let detail = cassette
        .exchanges
        .iter_mut()
        .find(|exchange| {
            exchange
                .request
                .path
                .starts_with("/repos/acme/web/rulesets/7")
        })
        .ok_or("the healthy cassette has no ruleset detail")?;
    detail.response.body = r#"{"id":7,"name":"workflows","target":"push","enforcement":"active","rules":[{"type":"file_path_restriction","parameters":{"restricted_file_paths":[".github/workflows/**"],"ignored_file_paths":[".github/workflows/release.yml"]}}]}"#.to_owned();
    let state = collect_cassette(cassette)?;
    let Probe::Found(rulesets) = &state.push_rulesets else {
        panic!("push rulesets are readable: {:?}", state.push_rulesets);
    };
    assert_eq!(rulesets[0].app_can_bypass, None);
    assert_eq!(rulesets[0].ignored_paths, [".github/workflows/release.yml"]);
    Ok(())
}
