//! `mw doctor` state collection against committed, synthetic cassettes.
//!
//! The cassettes hold invented repository data for `acme/web`. They never came from a real
//! repository. The replay is strict: a request that the code does not make, or makes in
//! another order, fails the test, so each test also pins the read-only request sequence.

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
    let replay = Arc::new(ReplayTransport::new(load(name)?));
    let client = GitHubClient::with_transport(SecretString::new("tok_replay"), replay.clone());
    block_on(client.authenticated_user())??;
    let repository = block_on(client.repository("acme", "web"))??;
    let state = block_on(collect(&client, repository, true))?;
    replay.assert_exhausted()?;
    Ok(state)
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
    assert!(!rulesets[0].app_can_bypass);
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
