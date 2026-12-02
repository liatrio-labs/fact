//! Integration replay tests using committed cassette files under `tests/cassettes/`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use millwright_adapters::auth::{
    AuthError, DEFAULT_DEVICE_SCOPES, DEFAULT_GITHUB_CLIENT_ID, DEFAULT_GITHUB_WEB_URL,
    poll_device_flow, start_device_flow,
};
use millwright_adapters::github::{GitHubClient, RateLimit};
use millwright_adapters::http::{ZeroJitter, block_on};
use millwright_adapters::secret::SecretString;
use millwright_testkit::SyncClock;
use millwright_testkit::http::{
    Cassette, Exchange, RecordedRequest, RecordedResponse, ReplayTransport,
};

fn cassette_path(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/cassettes")
        .join(name)
}

#[test]
fn every_committed_cassette_is_free_of_secrets() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cassettes");
    let entries: Vec<_> = fs::read_dir(&dir)
        .expect("cassettes dir exists")
        .collect::<Result<Vec<_>, _>>()
        .expect("read cassettes dir");
    assert!(!entries.is_empty(), "expected at least one cassette");
    for entry in entries {
        let cassette = Cassette::load(&entry.path()).expect("valid cassette");
        cassette
            .verify_no_secrets()
            .expect("no secrets in cassette");
    }
}

#[test]
fn replays_device_flow_pending_slow_down_and_success() {
    let replay = ReplayTransport::from_file(&cassette_path("github-device-flow-success.json"))
        .expect("load cassette");
    let clock = SyncClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000));

    let challenge = block_on(start_device_flow(
        &replay,
        DEFAULT_GITHUB_WEB_URL,
        DEFAULT_GITHUB_CLIENT_ID,
        DEFAULT_DEVICE_SCOPES,
    ))
    .expect("runtime")
    .expect("device code");
    assert_eq!(challenge.user_code, "[REDACTED]");

    let login = block_on(poll_device_flow(
        &replay,
        &clock,
        &clock,
        DEFAULT_GITHUB_WEB_URL,
        DEFAULT_GITHUB_CLIENT_ID,
        &challenge,
    ))
    .expect("runtime")
    .expect("login succeeds");

    assert_eq!(login.token.expose(), "[REDACTED]");
    assert_eq!(login.scope, "repo,read:org");
    assert_eq!(
        clock.sleeps(),
        vec![
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(10),
        ]
    );
    replay.assert_exhausted().expect("all exchanges replayed");
}

#[test]
fn replays_device_flow_expired_response() {
    let replay = ReplayTransport::from_file(&cassette_path("github-device-flow-expired.json"))
        .expect("load cassette");
    let clock = SyncClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000));

    let challenge = block_on(start_device_flow(
        &replay,
        DEFAULT_GITHUB_WEB_URL,
        DEFAULT_GITHUB_CLIENT_ID,
        DEFAULT_DEVICE_SCOPES,
    ))
    .expect("runtime")
    .expect("device code");

    let err = block_on(poll_device_flow(
        &replay,
        &clock,
        &clock,
        DEFAULT_GITHUB_WEB_URL,
        DEFAULT_GITHUB_CLIENT_ID,
        &challenge,
    ))
    .expect("runtime")
    .expect_err("expired");

    assert!(matches!(err, AuthError::DeviceFlowExpired));
    assert_eq!(err.to_diagnostic().code().id, "MW0703");
    replay.assert_exhausted().expect("all exchanges replayed");
}

#[test]
fn replays_github_retries_retry_after_and_rate_limit_stats() {
    let replay = Arc::new(
        ReplayTransport::from_file(&cassette_path("github-user-retries.json"))
            .expect("load cassette"),
    );
    let clock = Arc::new(SyncClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
    ));

    let client = GitHubClient::with_transport(SecretString::new("tok_replay"), replay.clone())
        .with_clock(clock.clone())
        .with_sleeper(clock.clone())
        .with_jitter(Arc::new(ZeroJitter));

    let user = block_on(client.authenticated_user())
        .expect("runtime")
        .expect("user");
    assert_eq!(user.login, "octo-factory");
    assert_eq!(user.scopes, vec!["repo", "read:org"]);

    let stats = client.stats();
    assert_eq!(stats.calls, 3);
    assert_eq!(stats.retries, 2);
    assert_eq!(
        stats.last_rate_limit,
        Some(RateLimit {
            limit: 5000,
            remaining: 4998,
            reset_epoch_secs: 1_800_003_600,
            used: Some(2),
        })
    );
    assert_eq!(
        clock.sleeps(),
        vec![Duration::from_millis(500), Duration::from_secs(2)]
    );
    replay.assert_exhausted().expect("all exchanges replayed");
}

#[test]
fn redacts_token_shaped_strings_returned_inside_error_bodies() {
    let pat = format!("{}{}", "ghp_", "FAKE0000000000000000000000000000");
    let fine = format!("{}{}", "github_pat_", "FAKE0000000000000000000000");
    let cassette = Cassette::new(vec![Exchange {
        request: RecordedRequest {
            method: "GET".to_owned(),
            path: "/repos/acme/web".to_owned(),
            headers: BTreeMap::new(),
            body: None,
        },
        response: RecordedResponse {
            status: 422,
            headers: BTreeMap::new(),
            body: format!(r#"{{"message":"rejected {pat} and {fine}"}}"#),
        },
    }]);
    let replay = Arc::new(ReplayTransport::new(cassette));
    let client = GitHubClient::with_transport(SecretString::new(&pat), replay);

    let err = block_on(client.repository("acme", "web"))
        .expect("runtime")
        .expect_err("api error");
    let text = err.to_string();
    assert!(!text.contains("FAKE0000"), "{text}");
    let diag = err.to_diagnostic();
    for note in diag.notes() {
        assert!(!note.contains("FAKE0000"), "{note}");
    }
}

#[test]
fn cassette_verification_rejects_live_device_flow_codes() {
    let cassette = Cassette::new(vec![Exchange {
        request: RecordedRequest {
            method: "POST".to_owned(),
            path: "/login/oauth/access_token".to_owned(),
            headers: BTreeMap::new(),
            body: Some(r#"{"device_code":"3584d83530557fdd1f46af8289938c8ef79f9dc5"}"#.to_owned()),
        },
        response: RecordedResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: r#"{"error":"authorization_pending"}"#.to_owned(),
        },
    }]);
    let err = cassette.verify_no_secrets().expect_err("live device code");
    assert!(err.to_string().contains("request.body"), "{err}");
}
