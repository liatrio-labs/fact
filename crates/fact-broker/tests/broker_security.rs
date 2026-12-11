//! End-to-end security tests for `fact-broker` covering every hard rule and reject case.

#![expect(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "test helpers panic cleanly on unexpected setup errors"
)]

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use aws_lc_rs::encoding::{AsDer as _, Pkcs8V1Der};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize, PublicKeyComponents};
use aws_lc_rs::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_SHA256};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use fact_broker::audit::{AuditEvent, AuditOutcome, AuditSink, VercelBlobAuditSink};
use fact_broker::github::{
    GitHubApi, GitHubApiError, InstallationMeta, MintedToken, RepositoryMeta,
};
use fact_broker::oidc::{DEFAULT_OIDC_ISSUER, Jwk, JwkSet, JwksProvider, OidcError};
use fact_broker::server::serve;
use fact_broker::signer::{AppSigner, PemSigner, SignerError};
use fact_broker::{Broker, BrokerConfig, BrokerError, TokenRequest};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt as _, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use zeroize::Zeroizing;

const AUDIENCE: &str = "https://broker.fact.liatr.io";
const NOW: u64 = 1_800_000_000;
const REPO_ID: u64 = 42_001;
const OWNER_ID: u64 = 9_001;
const INSTALL_ID: u64 = 77_001;
const MINTED_SECRET: &str = "fact-test-minted-installation-token";

struct TestRsaKey {
    pair: KeyPair,
    jwk: Jwk,
}

impl TestRsaKey {
    fn generate(kid: &str) -> Self {
        let pair = KeyPair::generate(KeySize::Rsa2048).expect("generate 2048-bit RSA key");
        let public = pair.public_key();
        let n = URL_SAFE_NO_PAD.encode(public.modulus().big_endian_without_leading_zero());
        let e = URL_SAFE_NO_PAD.encode(public.exponent().big_endian_without_leading_zero());
        let jwk = Jwk {
            kty: "RSA".to_owned(),
            kid: Some(kid.to_owned()),
            alg: Some("RS256".to_owned()),
            n: Some(n),
            e: Some(e),
        };
        Self { pair, jwk }
    }

    fn sign_jwt(&self, header: &Value, claims: &Value) -> String {
        let h = URL_SAFE_NO_PAD.encode(header.to_string());
        let c = URL_SAFE_NO_PAD.encode(claims.to_string());
        let input = format!("{h}.{c}");
        let mut sig = vec![0_u8; self.pair.public_modulus_len()];
        self.pair
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input.as_bytes(),
                &mut sig,
            )
            .expect("sign JWT");
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(sig))
    }
}

struct StaticJwks(JwkSet);

impl JwksProvider for StaticJwks {
    fn get_jwks(
        &self,
        _force_refresh: bool,
    ) -> Pin<Box<dyn Future<Output = Result<JwkSet, OidcError>> + Send + '_>> {
        let set = self.0.clone();
        Box::pin(async move { Ok(set) })
    }
}

struct FakeSigner;

impl AppSigner for FakeSigner {
    fn sign_app_jwt(
        &self,
        _app_id: u64,
        _now_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Zeroizing<String>, SignerError>> + Send + '_>> {
        Box::pin(async { Ok(Zeroizing::new("fake.app.jwt".to_owned())) })
    }
}

type MintedCall = (u64, u64, BTreeMap<String, String>);

#[derive(Clone)]
struct FakeGitHub {
    installation: Option<InstallationMeta>,
    repo: Option<RepositoryMeta>,
    minted_calls: Arc<Mutex<Vec<MintedCall>>>,
}

impl FakeGitHub {
    fn standard() -> Self {
        Self {
            installation: Some(InstallationMeta {
                id: INSTALL_ID,
                account_id: OWNER_ID,
            }),
            repo: Some(RepositoryMeta {
                id: REPO_ID,
                full_name: "acme/web".to_owned(),
                default_branch: "main".to_owned(),
                owner_id: OWNER_ID,
            }),
            minted_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl GitHubApi for FakeGitHub {
    fn find_installation(
        &self,
        _app_jwt: &str,
        _owner_id: u64,
        _repo_hint: Option<&str>,
    ) -> Pin<Box<dyn Future<Output = Result<InstallationMeta, GitHubApiError>> + Send + '_>> {
        let result = self
            .installation
            .clone()
            .ok_or(GitHubApiError::NotInstalled);
        Box::pin(async move { result })
    }

    fn get_repository_by_id(
        &self,
        _app_jwt: &str,
        _installation_id: u64,
        _repository_id: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RepositoryMeta, GitHubApiError>> + Send + '_>> {
        let result = self.repo.clone().ok_or(GitHubApiError::NotInstalled);
        Box::pin(async move { result })
    }

    fn create_installation_token(
        &self,
        _app_jwt: &str,
        installation_id: u64,
        repository_id: u64,
        permissions: &BTreeMap<String, String>,
    ) -> Pin<Box<dyn Future<Output = Result<MintedToken, GitHubApiError>> + Send + '_>> {
        self.minted_calls.lock().unwrap().push((
            installation_id,
            repository_id,
            permissions.clone(),
        ));
        let perms = permissions.clone();
        Box::pin(async move {
            Ok(MintedToken {
                token: Zeroizing::new(MINTED_SECRET.to_owned()),
                expires_at: "2026-12-09T18:00:00Z".to_owned(),
                permissions: perms,
            })
        })
    }
}

#[derive(Clone, Default)]
struct MemoryAudit(Arc<Mutex<Vec<AuditEvent>>>);

impl AuditSink for MemoryAudit {
    fn record(&self, event: &AuditEvent) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.0.lock().unwrap().push(event.clone());
        Box::pin(async {})
    }
}

fn valid_claims(workflow_file: &str) -> Value {
    json!({
        "iss": DEFAULT_OIDC_ISSUER,
        "aud": AUDIENCE,
        "exp": NOW + 300,
        "nbf": NOW - 10,
        "iat": NOW - 5,
        "repository_id": REPO_ID.to_string(),
        "repository_owner_id": OWNER_ID.to_string(),
        "repository": "acme/web",
        "job_workflow_ref": format!("acme/web/.github/workflows/{workflow_file}@refs/heads/main"),
        "ref": "refs/heads/main",
        "event_name": "issues",
        "environment": "fact-agents",
        "head_ref": "",
        "run_id": "123456789"
    })
}

fn valid_header() -> Value {
    json!({ "alg": "RS256", "kid": "key-1", "typ": "JWT" })
}

fn make_broker(
    key: &TestRsaKey,
    github: FakeGitHub,
) -> (
    Broker<StaticJwks, FakeSigner, FakeGitHub, MemoryAudit>,
    MemoryAudit,
) {
    let audit = MemoryAudit::default();
    let broker = Broker::new(
        BrokerConfig::new(12345, AUDIENCE.to_owned()),
        StaticJwks(JwkSet {
            keys: vec![key.jwk.clone()],
        }),
        FakeSigner,
        github,
        audit.clone(),
    );
    (broker, audit)
}

#[tokio::test]
async fn grants_least_privilege_per_workflow_and_audits_without_secrets() {
    let key = TestRsaKey::generate("key-1");
    let cases = [
        ("fact-stage-triage.yml", false, vec![("issues", "write")]),
        (
            "fact-stage-planner.yml",
            false,
            vec![("contents", "read"), ("issues", "write")],
        ),
        (
            "fact-stage-reviewer.yml",
            false,
            vec![
                ("actions", "read"),
                ("checks", "read"),
                ("contents", "read"),
                ("issues", "write"),
                ("pull_requests", "write"),
            ],
        ),
        (
            "fact-stage-coder.yml",
            false,
            vec![
                ("actions", "read"),
                ("checks", "read"),
                ("contents", "write"),
                ("issues", "write"),
                ("pull_requests", "write"),
            ],
        ),
        (
            "fact-stage-coder.yml",
            true,
            vec![
                ("actions", "read"),
                ("checks", "read"),
                ("contents", "read"),
                ("issues", "read"),
                ("pull_requests", "read"),
            ],
        ),
        (
            "fact-signal.yml",
            false,
            vec![
                ("actions", "read"),
                ("checks", "read"),
                ("issues", "write"),
                ("pull_requests", "read"),
            ],
        ),
        (
            "fact-reconcile.yml",
            false,
            vec![
                ("actions", "read"),
                ("checks", "read"),
                ("issues", "write"),
                ("pull_requests", "read"),
            ],
        ),
    ];

    for (workflow, read_only, expected_list) in cases {
        let github = FakeGitHub::standard();
        let minted_calls = Arc::clone(&github.minted_calls);
        let (broker, audit) = make_broker(&key, github);
        let jwt = key.sign_jwt(&valid_header(), &valid_claims(workflow));

        let response = broker
            .exchange_at(&jwt, TokenRequest { read_only }, NOW)
            .await
            .unwrap_or_else(|err| panic!("{workflow} (read_only={read_only}) failed: {err}"));

        let expected: BTreeMap<String, String> = expected_list
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        assert_eq!(response.permissions, expected, "workflow={workflow}");
        assert_eq!(response.token.as_str(), MINTED_SECRET);

        // Rule 1 & 7: always minted strictly for REPO_ID from OIDC claims.
        let calls = minted_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, INSTALL_ID);
        assert_eq!(calls[0].1, REPO_ID);
        assert_eq!(calls[0].2, expected);

        // Rule 6: audit log captures metadata and NEVER contains minted token or OIDC JWT.
        let events = audit.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].outcome, AuditOutcome::Granted);
        assert_eq!(events[0].repository_id, Some(REPO_ID));
        assert_eq!(events[0].repository_owner_id, Some(OWNER_ID));
        assert_eq!(events[0].installation_id, Some(INSTALL_ID));
        assert_eq!(events[0].run_id.as_deref(), Some("123456789"));
        assert_eq!(events[0].permissions, expected);
        let serialized = serde_json::to_string(&events[0]).unwrap();
        assert!(!serialized.contains(MINTED_SECRET));
        assert!(!serialized.contains(&jwt));
    }
}

#[tokio::test]
async fn rejects_invalid_jwt_claims_and_signatures() {
    let key = TestRsaKey::generate("key-1");
    let other_key = TestRsaKey::generate("key-1");

    // Wrong audience
    let mut bad_aud = valid_claims("fact-stage-coder.yml");
    bad_aud["aud"] = json!("https://other.example.com");
    let jwt = key.sign_jwt(&valid_header(), &bad_aud);
    let (broker, _) = make_broker(&key, FakeGitHub::standard());
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::InvalidAudience))
    ));

    // Wrong issuer
    let mut bad_iss = valid_claims("fact-stage-coder.yml");
    bad_iss["iss"] = json!("https://evil.example.com");
    let jwt = key.sign_jwt(&valid_header(), &bad_iss);
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::InvalidIssuer))
    ));

    // Wrong signature (signed by different key with same kid)
    let jwt = other_key.sign_jwt(&valid_header(), &valid_claims("fact-stage-coder.yml"));
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::InvalidSignature))
    ));

    // Unsupported alg=none
    let jwt = key.sign_jwt(
        &json!({ "alg": "none", "kid": "key-1" }),
        &valid_claims("fact-stage-coder.yml"),
    );
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::UnsupportedAlg))
    ));

    // Expired token
    let mut expired = valid_claims("fact-stage-coder.yml");
    expired["exp"] = json!(NOW - 120);
    let jwt = key.sign_jwt(&valid_header(), &expired);
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::Expired))
    ));

    // Future nbf
    let mut future_nbf = valid_claims("fact-stage-coder.yml");
    future_nbf["nbf"] = json!(NOW + 120);
    let jwt = key.sign_jwt(&valid_header(), &future_nbf);
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::NotYetValid))
    ));

    // Future iat
    let mut future_iat = valid_claims("fact-stage-coder.yml");
    future_iat["iat"] = json!(NOW + 120);
    let jwt = key.sign_jwt(&valid_header(), &future_iat);
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::InvalidIssuedAt))
    ));

    // Stale iat (> 1h old)
    let mut stale_iat = valid_claims("fact-stage-coder.yml");
    stale_iat["iat"] = json!(NOW - 7200);
    let jwt = key.sign_jwt(&valid_header(), &stale_iat);
    assert!(matches!(
        broker.exchange_at(&jwt, TokenRequest::default(), NOW).await,
        Err(BrokerError::Unauthorized(OidcError::InvalidIssuedAt))
    ));
}

#[tokio::test]
async fn rejects_policy_violations_forks_events_branches_and_id_mismatches() {
    let key = TestRsaKey::generate("key-1");

    let mut cases: Vec<(&str, Value, FakeGitHub)> = Vec::new();

    // Rule 5: pull_request_target
    let mut prt = valid_claims("fact-stage-coder.yml");
    prt["event_name"] = json!("pull_request_target");
    cases.push(("pull_request_target", prt, FakeGitHub::standard()));

    // Rule 5: pull_request ref
    let mut pr_ref = valid_claims("fact-stage-coder.yml");
    pr_ref["ref"] = json!("refs/pull/42/merge");
    cases.push(("refs/pull", pr_ref, FakeGitHub::standard()));

    // Rule 5: non-empty head_ref
    let mut head_ref = valid_claims("fact-stage-coder.yml");
    head_ref["head_ref"] = json!("fork-branch");
    cases.push(("non-empty head_ref", head_ref, FakeGitHub::standard()));

    // Rule 5: fork head_repository_id
    let mut fork_repo = valid_claims("fact-stage-coder.yml");
    fork_repo["head_repository_id"] = json!("999999");
    cases.push(("fork head_repository_id", fork_repo, FakeGitHub::standard()));

    // Rule 4: missing environment
    let mut no_env = valid_claims("fact-stage-coder.yml");
    no_env.as_object_mut().unwrap().remove("environment");
    cases.push(("missing environment", no_env, FakeGitHub::standard()));

    // Rule 4: wrong environment
    let mut wrong_env = valid_claims("fact-stage-coder.yml");
    wrong_env["environment"] = json!("production");
    cases.push(("wrong environment", wrong_env, FakeGitHub::standard()));

    // Rule 4: non-default branch ref
    let mut feat_ref = valid_claims("fact-stage-coder.yml");
    feat_ref["ref"] = json!("refs/heads/feat/attack");
    cases.push(("feature branch ref", feat_ref, FakeGitHub::standard()));

    // Rule 4: workflow ref on non-default branch
    let mut feat_wf = valid_claims("fact-stage-coder.yml");
    feat_wf["job_workflow_ref"] =
        json!("acme/web/.github/workflows/fact-stage-coder.yml@refs/heads/feat/attack");
    cases.push((
        "feature branch job_workflow_ref",
        feat_wf,
        FakeGitHub::standard(),
    ));

    // Rule 4: workflow from a different repository
    let mut foreign_wf = valid_claims("fact-stage-coder.yml");
    foreign_wf["job_workflow_ref"] =
        json!("evil/repo/.github/workflows/fact-stage-coder.yml@refs/heads/main");
    cases.push((
        "other repo job_workflow_ref",
        foreign_wf,
        FakeGitHub::standard(),
    ));

    // Rule 4: non-fact workflow file
    let non_fact = valid_claims("ci.yml");
    cases.push(("non-fact workflow file", non_fact, FakeGitHub::standard()));

    // Rule 4: path traversal in workflow filename
    let mut traversal = valid_claims("fact-stage-coder.yml");
    traversal["job_workflow_ref"] =
        json!("acme/web/.github/workflows/../fact-stage-coder.yml@refs/heads/main");
    cases.push(("path traversal", traversal, FakeGitHub::standard()));

    // Rule 2: owner ID mismatch (repo transferred/squatted)
    let mut wrong_owner = FakeGitHub::standard();
    wrong_owner.repo.as_mut().unwrap().owner_id = OWNER_ID + 1;
    cases.push((
        "repo owner_id mismatch",
        valid_claims("fact-stage-coder.yml"),
        wrong_owner,
    ));

    // Rule 2: installation account_id mismatch
    let mut wrong_install_owner = FakeGitHub::standard();
    wrong_install_owner
        .installation
        .as_mut()
        .unwrap()
        .account_id = OWNER_ID + 1;
    cases.push((
        "installation account_id mismatch",
        valid_claims("fact-stage-coder.yml"),
        wrong_install_owner,
    ));

    // Rule 2: repo ID mismatch
    let mut wrong_repo_id = FakeGitHub::standard();
    wrong_repo_id.repo.as_mut().unwrap().id = REPO_ID + 1;
    cases.push((
        "repo id mismatch",
        valid_claims("fact-stage-coder.yml"),
        wrong_repo_id,
    ));

    // App not installed
    let mut not_installed = FakeGitHub::standard();
    not_installed.installation = None;
    cases.push((
        "app not installed",
        valid_claims("fact-stage-coder.yml"),
        not_installed,
    ));

    for (name, claims, github) in cases {
        let minted_calls = Arc::clone(&github.minted_calls);
        let (broker, audit) = make_broker(&key, github);
        let jwt = key.sign_jwt(&valid_header(), &claims);

        let result = broker.exchange_at(&jwt, TokenRequest::default(), NOW).await;
        assert!(
            matches!(result, Err(BrokerError::Forbidden(_))),
            "expected Forbidden for {name}, got {result:?}"
        );
        assert!(
            minted_calls.lock().unwrap().is_empty(),
            "no token may be minted on reject case {name}"
        );
        let events = audit.0.lock().unwrap();
        assert_eq!(events.len(), 1, "reject case {name} must emit audit event");
        assert_eq!(events[0].outcome, AuditOutcome::Rejected);
    }
}

#[tokio::test]
async fn http_server_rejects_caller_supplied_repo_params_and_serves_healthz() {
    let key = TestRsaKey::generate("key-1");
    let (broker, _audit) = make_broker(&key, FakeGitHub::standard());
    let broker = Arc::new(broker);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let _ = serve(listener, broker, async move {
            let _ = rx.await;
        })
        .await;
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Health check
    let health = client.get(format!("{base}/healthz")).send().await.unwrap();
    assert_eq!(health.status().as_u16(), 200);

    // Missing bearer token -> 401
    let unauth = client.post(format!("{base}/token")).send().await.unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // Rule 1: query parameter specifying repo -> 400
    let jwt = key.sign_jwt(&valid_header(), &valid_claims("fact-stage-coder.yml"));
    let query_repo = client
        .post(format!("{base}/token?repo=victim/repo"))
        .bearer_auth(&jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(query_repo.status().as_u16(), 400);

    // Rule 1: JSON body specifying repo/scope/permissions -> 400
    for body in [
        json!({ "repo": "victim/repo" }),
        json!({ "repository_id": 999 }),
        json!({ "scope": "victim/repo" }),
        json!({ "permissions": { "contents": "write" } }),
    ] {
        let res = client
            .post(format!("{base}/token"))
            .bearer_auth(&jwt)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), 400, "body={body}");
    }

    let _ = tx.send(());
    let _ = server.await;
}

struct CapturedBlobPut {
    method: String,
    uri: String,
    auth: Option<String>,
    api_version: Option<String>,
    access: Option<String>,
    add_random_suffix: Option<String>,
    allow_overwrite: Option<String>,
    content_type: Option<String>,
    body: String,
}

async fn spawn_mock_blob_server(
    captured: Arc<Mutex<Vec<CapturedBlobPut>>>,
) -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let captured = Arc::clone(&captured);
                    tokio::spawn(async move {
                        let io = TokioIo::new(stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let captured = Arc::clone(&captured);
                            async move {
                                let header = |name: &str| {
                                    req.headers()
                                        .get(name)
                                        .and_then(|v| v.to_str().ok())
                                        .map(ToOwned::to_owned)
                                };
                                let method = req.method().as_str().to_owned();
                                let uri = req.uri().to_string();
                                let auth = header("authorization");
                                let api_version = header("x-api-version");
                                let access = header("x-vercel-blob-access");
                                let add_random_suffix = header("x-add-random-suffix");
                                let allow_overwrite = header("x-allow-overwrite");
                                let content_type = header("x-content-type");
                                let body_bytes =
                                    req.into_body().collect().await.unwrap().to_bytes();
                                let body = String::from_utf8(body_bytes.to_vec()).unwrap();
                                captured.lock().unwrap().push(CapturedBlobPut {
                                    method,
                                    uri,
                                    auth,
                                    api_version,
                                    access,
                                    add_random_suffix,
                                    allow_overwrite,
                                    content_type,
                                    body,
                                });
                                let resp = Response::builder()
                                    .status(StatusCode::OK)
                                    .body(Full::new(Bytes::from_static(b"{\"url\":\"ok\"}")))
                                    .unwrap();
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    (addr, tx, server)
}

#[tokio::test]
async fn vercel_blob_audit_sink_writes_append_only_private_record_without_secrets() {
    let key = TestRsaKey::generate("key-1");
    let captured: Arc<Mutex<Vec<CapturedBlobPut>>> = Arc::new(Mutex::new(Vec::new()));
    let (addr, tx, server) = spawn_mock_blob_server(Arc::clone(&captured)).await;

    let blob_token = "fact-test-blob-rw-token";
    let sink = VercelBlobAuditSink::new(
        &format!("http://{addr}"),
        Zeroizing::new(blob_token.to_owned()),
        reqwest::Client::new(),
    );
    assert!(format!("{sink:?}").contains("[redacted]"));
    assert!(!format!("{sink:?}").contains(blob_token));

    let broker = Broker::new(
        BrokerConfig::new(12345, AUDIENCE.to_owned()),
        StaticJwks(JwkSet {
            keys: vec![key.jwk.clone()],
        }),
        FakeSigner,
        FakeGitHub::standard(),
        sink,
    );

    let jwt = key.sign_jwt(&valid_header(), &valid_claims("fact-stage-coder.yml"));
    broker
        .exchange_at(&jwt, TokenRequest::default(), NOW)
        .await
        .unwrap();
    broker
        .exchange_at(&jwt, TokenRequest { read_only: true }, NOW)
        .await
        .unwrap();

    let _ = tx.send(());
    let _ = server.await;

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_ne!(
        requests[0].uri, requests[1].uri,
        "each mint must write a distinct append-only object"
    );

    for req in requests.iter() {
        assert_eq!(req.method, "PUT");
        assert!(
            req.uri
                .starts_with("/?pathname=audit%2F2027%2F01%2F15%2F1800000000-"),
            "unexpected audit pathname URI: {}",
            req.uri
        );
        assert!(
            std::path::Path::new(&req.uri)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        );
        assert_eq!(req.auth.as_deref(), Some("Bearer fact-test-blob-rw-token"));
        assert_eq!(req.api_version.as_deref(), Some("13"));
        assert_eq!(req.access.as_deref(), Some("private"));
        assert_eq!(req.add_random_suffix.as_deref(), Some("0"));
        assert_eq!(req.allow_overwrite.as_deref(), Some("0"));
        assert_eq!(req.content_type.as_deref(), Some("application/json"));

        assert!(!req.body.contains(MINTED_SECRET));
        assert!(!req.body.contains(&jwt));
        assert!(!req.body.contains(blob_token));

        let parsed: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(parsed["event"], "token_mint");
        assert_eq!(parsed["outcome"], "granted");
        assert_eq!(parsed["repository_id"], REPO_ID);
        assert_eq!(parsed["repository_owner_id"], OWNER_ID);
        assert_eq!(parsed["installation_id"], INSTALL_ID);
        assert_eq!(parsed["run_id"], "123456789");
    }
}

#[tokio::test]
async fn pem_signer_signs_rs256_jwt_from_multiline_and_escaped_env_pem_and_redacts_debug() {
    let pair = KeyPair::generate(KeySize::Rsa2048).unwrap();
    let pkcs8_der: Pkcs8V1Der<'_> = pair.as_der().unwrap();
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        STANDARD.encode(pkcs8_der.as_ref())
    );
    let escaped_pem = pem.replace('\n', "\\n");

    for raw in [&pem, &escaped_pem] {
        let signer = PemSigner::from_pem(raw).unwrap();
        let debug = format!("{signer:?}");
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("BEGIN PRIVATE KEY"));

        let app_jwt = signer.sign_app_jwt(98765, NOW).await.unwrap();
        let parts: Vec<&str> = app_jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig = URL_SAFE_NO_PAD.decode(parts[2]).unwrap();
        let public = pair.public_key();
        let verifier = PublicKeyComponents {
            n: public.modulus().big_endian_without_leading_zero().to_vec(),
            e: public.exponent().big_endian_without_leading_zero().to_vec(),
        };
        verifier
            .verify(&RSA_PKCS1_2048_8192_SHA256, signing_input.as_bytes(), &sig)
            .unwrap();

        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["iss"], "98765");
        assert_eq!(claims["iat"], NOW - 60);
        assert_eq!(claims["exp"], NOW + 540);
    }

    assert!(matches!(
        PemSigner::from_pem("not a pem"),
        Err(SignerError::InvalidKey)
    ));
}
