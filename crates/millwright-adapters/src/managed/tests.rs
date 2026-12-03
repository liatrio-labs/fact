use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::control::{self, AgentSpec, EnvironmentSpec, StageInput};
use super::session::{self, Ending, Follow, SessionRequest};
use super::*;
use crate::http::{BoxFuture, Clock, HttpResponse, Sleeper};

#[derive(Debug, Default)]
struct Script {
    answers: Mutex<VecDeque<(String, u16, Value)>>,
    seen: Mutex<Vec<HttpRequest>>,
}

impl Script {
    fn answer(&self, route: &str, status: u16, body: Value) {
        self.answers
            .lock()
            .expect("lock")
            .push_back((route.to_owned(), status, body));
    }

    fn seen(&self) -> Vec<HttpRequest> {
        self.seen.lock().expect("lock").clone()
    }
}

impl HttpTransport for Script {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let (route, status, body) = self
            .answers
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_else(|| ("<none>".to_owned(), 599, Value::Null));
        let line = format!("{} {}", request.method, request.url);
        assert!(
            line.contains(&route),
            "expected a request to `{route}`, got `{line}`"
        );
        self.seen.lock().expect("lock").push(request);
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers: BTreeMap::new(),
                body: if body.is_null() {
                    String::new()
                } else {
                    body.to_string()
                },
            })
        })
    }
}

#[derive(Debug)]
struct StepClock(Mutex<SystemTime>);

impl StepClock {
    fn new() -> Self {
        Self(Mutex::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        ))
    }

    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().expect("lock");
        *now += by;
    }
}

impl Clock for StepClock {
    fn now(&self) -> SystemTime {
        *self.0.lock().expect("lock")
    }
}

#[derive(Debug)]
struct AdvancingSleeper(Arc<StepClock>);

impl Sleeper for AdvancingSleeper {
    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
        self.0.advance(duration);
        Box::pin(async {})
    }
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> &'a str {
    request.headers.get(name).map_or("", String::as_str)
}

fn body_of(request: &HttpRequest) -> Value {
    request
        .body
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null)
}

fn ids() -> FederationIds {
    FederationIds {
        rule: "fdrl_01test".to_owned(),
        organization: "00000000-0000-4000-8000-000000000001".to_owned(),
        workspace: None,
        service_account: None,
    }
}

fn temp_file(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("mw-managed-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    dir.join("identity.jwt")
}

#[test]
fn federation_exchanges_a_fresh_oidc_token_and_refreshes_before_expiry() {
    let script = Arc::new(Script::default());
    let clock = Arc::new(StepClock::new());
    let file = temp_file("refresh");
    let oidc = GitHubOidc::new(
        Arc::clone(&script) as Arc<dyn HttpTransport>,
        "https://token.actions.example/request?api-version=2.0",
        SecretString::new("request-token"),
        Some(file.clone()),
    );
    let federation = Federation::new(ids(), Box::new(oidc), Arc::clone(&clock) as Arc<dyn Clock>);
    let client = ManagedClient::with_transport(
        Credential::Federated(federation),
        Arc::clone(&script) as Arc<dyn HttpTransport>,
    );

    script.answer("token.actions.example", 200, json!({ "value": "jwt-one" }));
    script.answer(
        "POST https://api.anthropic.com/v1/oauth/token",
        200,
        json!({ "access_token": "access-one", "token_type": "Bearer", "expires_in": 600 }),
    );
    script.answer(
        "GET https://api.anthropic.com/v1/agents/agent_1",
        200,
        json!({ "id": "agent_1" }),
    );
    script.answer(
        "GET https://api.anthropic.com/v1/agents/agent_1",
        200,
        json!({ "id": "agent_1" }),
    );
    block_on(client.request(Method::Get, "/v1/agents/agent_1", None)).expect("first call");
    block_on(client.request(Method::Get, "/v1/agents/agent_1", None)).expect("cached token");

    clock.advance(Duration::from_secs(590));
    script.answer("token.actions.example", 200, json!({ "value": "jwt-two" }));
    script.answer(
        "POST https://api.anthropic.com/v1/oauth/token",
        200,
        json!({ "access_token": "access-two", "expires_in": 600 }),
    );
    script.answer(
        "GET https://api.anthropic.com/v1/agents/agent_1",
        200,
        json!({ "id": "agent_1" }),
    );
    block_on(client.request(Method::Get, "/v1/agents/agent_1", None)).expect("refreshed");

    let seen = script.seen();
    assert_eq!(seen.len(), 7);
    assert!(seen[0].url.ends_with("&audience=https://api.anthropic.com"));
    assert_eq!(header(&seen[0], "authorization"), "Bearer request-token");
    let exchange = body_of(&seen[1]);
    assert_eq!(
        exchange["grant_type"],
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    assert_eq!(exchange["assertion"], "jwt-one");
    assert_eq!(exchange["federation_rule_id"], "fdrl_01test");
    assert_eq!(
        exchange["organization_id"],
        "00000000-0000-4000-8000-000000000001"
    );
    assert!(exchange.get("workspace_id").is_none());
    assert_eq!(header(&seen[2], "authorization"), "Bearer access-one");
    assert_eq!(header(&seen[2], "anthropic-beta"), BETA);
    assert_eq!(header(&seen[2], "anthropic-version"), API_VERSION);
    assert_eq!(header(&seen[2], "x-api-key"), "");
    assert_eq!(header(&seen[3], "authorization"), "Bearer access-one");
    assert_eq!(body_of(&seen[5])["assertion"], "jwt-two");
    assert_eq!(header(&seen[6], "authorization"), "Bearer access-two");

    assert_eq!(std::fs::read_to_string(&file).expect("file"), "jwt-two");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn a_refused_exchange_names_the_rule_but_never_the_token() {
    let script = Arc::new(Script::default());
    let federation = Federation::new(
        ids(),
        Box::new(IdentityText(SecretString::new("jwt-secret-value"))),
        Arc::new(StepClock::new()),
    );
    let client = ManagedClient::with_transport(
        Credential::Federated(federation),
        Arc::clone(&script) as Arc<dyn HttpTransport>,
    );
    script.answer(
        "/v1/oauth/token",
        401,
        json!({ "type": "error", "error": { "type": "authentication_error", "message": "Authentication failed" } }),
    );
    let error = block_on(client.request(Method::Get, "/v1/agents", None)).expect_err("refused");
    assert_eq!(error.status, 401);
    assert!(error.message.contains("federation rule"));
    assert!(!error.to_string().contains("jwt-secret-value"));
}

#[test]
fn a_local_key_goes_in_x_api_key_and_errors_keep_the_api_type() {
    let script = Arc::new(Script::default());
    let client = ManagedClient::with_transport(
        Credential::ApiKey(SecretString::new("local-key")),
        Arc::clone(&script) as Arc<dyn HttpTransport>,
    );
    script.answer(
        "POST https://api.anthropic.com/v1/agents",
        400,
        json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "name is too long" }, "request_id": "req_1" }),
    );
    let error = block_on(client.request(Method::Post, "/v1/agents", Some(&json!({}))))
        .expect_err("refused");
    assert_eq!(error.kind, "invalid_request_error");
    assert_eq!(error.message, "name is too long");
    let seen = script.seen();
    assert_eq!(header(&seen[0], "x-api-key"), "local-key");
    assert_eq!(header(&seen[0], "authorization"), "");
    assert!(!format!("{client:?}").contains("local-key"));
}

fn input<'a>(stage: &'a str, tools: &'a [String], changes_code: bool) -> StageInput<'a> {
    StageInput {
        factory: "acme",
        stage,
        description: "Review the pull request.",
        intent: "",
        model: "",
        tools,
        changes_code,
    }
}

#[test]
fn a_stage_without_open_pr_gets_only_read_only_tools() {
    let listed = vec![
        "Read".to_owned(),
        "Bash(git:*)".to_owned(),
        "Write".to_owned(),
        "WebFetch".to_owned(),
        "Grep".to_owned(),
    ];
    let reviewer = AgentSpec::new(&input("reviewer", &listed, false));
    assert_eq!(reviewer.tools, ["grep", "read"]);
    let unrestricted = AgentSpec::new(&input("planner", &[], false));
    assert_eq!(unrestricted.tools, control::READ_ONLY_TOOLS);
    let coder = AgentSpec::new(&input("coder", &[], true));
    assert_eq!(coder.tools, control::CODE_TOOLS);
    let coder_listed = AgentSpec::new(&input("coder", &listed, true));
    assert_eq!(coder_listed.tools, ["bash", "grep", "read", "write"]);
    assert_eq!(coder.model, control::DEFAULT_MODEL);

    let body = reviewer.body();
    assert_eq!(body["name"], "mw-acme-reviewer");
    assert_eq!(body["tools"][0]["type"], TOOLSET);
    assert_eq!(body["tools"][0]["default_config"]["enabled"], false);
    assert_eq!(
        body["tools"][0]["default_config"]["permission_policy"]["type"],
        "always_allow"
    );
    assert_eq!(
        body["tools"][0]["configs"],
        json!([{ "name": "grep", "enabled": true }, { "name": "read", "enabled": true }])
    );
    assert_eq!(body["metadata"]["mw_stage"], "reviewer");
    assert!(
        body["system"]
            .as_str()
            .is_some_and(|text| text.contains("cannot run commands"))
    );
}

#[test]
fn the_fields_of_an_agent_as_returned_match_the_spec_that_made_it() {
    let spec = AgentSpec::new(&input("coder", &[], true));
    let mut returned = spec.body();
    returned["id"] = json!("agent_1");
    returned["version"] = json!(3);
    returned["model"] = json!({ "id": spec.model, "speed": "standard" });
    assert_eq!(control::agent_fields(&returned), spec.fields());

    returned["tools"][0]["configs"] = json!([{ "name": "read", "enabled": true }]);
    let drifted = control::agent_fields(&returned);
    assert_eq!(drifted["tools"], "read");

    let environment = EnvironmentSpec {
        factory: "acme".to_owned(),
    };
    assert_eq!(
        control::environment_fields(&environment.body()),
        environment.fields()
    );
    assert_eq!(
        control::environment_fields(
            &json!({ "name": "mw-acme", "config": { "type": "cloud", "networking": { "type": "unrestricted" } } })
        )["networking"],
        "unrestricted"
    );
}

#[test]
fn a_session_attaches_the_repository_and_carries_the_budget_in_cents() {
    let request = SessionRequest {
        agent: "agent_1".to_owned(),
        environment: "env_1".to_owned(),
        title: "acme coder #7".to_owned(),
        repo_url: "https://github.com/acme/web".to_owned(),
        repo_token: SecretString::new("repo-read-token"),
        branch: None,
        prompt: "Do it.".to_owned(),
        budget_cents: Some(125),
        metadata: vec![("mw_item".to_owned(), "7".to_owned())],
    };
    let body = request.body();
    assert_eq!(body["agent"], "agent_1");
    assert_eq!(body["environment_id"], "env_1");
    assert_eq!(body["resources"][0]["type"], "github_repository");
    assert_eq!(body["resources"][0]["url"], "https://github.com/acme/web");
    assert!(body["resources"][0].get("checkout").is_none());
    assert_eq!(body["initial_events"][0]["type"], "user.message");
    assert_eq!(body["initial_events"][0]["content"][0]["text"], "Do it.");
    assert_eq!(
        body["budget"],
        json!({ "type": "limit", "max_list_cost": { "amount": "125", "currency": "USD" } })
    );
    assert_eq!(body["metadata"]["mw_item"], "7");
    assert!(!format!("{request:?}").contains("repo-read-token"));
}

fn event(id: &str, value: Value) -> Value {
    let mut value = value;
    value["id"] = json!(id);
    value
}

#[test]
fn following_a_session_logs_each_event_once_and_keeps_the_last_message() {
    let script = Arc::new(Script::default());
    let clock = Arc::new(StepClock::new());
    let client = ManagedClient::with_transport(
        Credential::ApiKey(SecretString::new("k")),
        Arc::clone(&script) as Arc<dyn HttpTransport>,
    );
    let running = event("ev1", json!({ "type": "session.status_running" }));
    let tool = event("ev2", json!({ "type": "agent.tool_use", "name": "read" }));
    let first = event(
        "ev3",
        json!({ "type": "agent.message", "content": [{ "type": "text", "text": "Looking." }] }),
    );
    let last = event(
        "ev4",
        json!({ "type": "agent.message", "content": [{ "type": "text", "text": "Done.\n```json\n{\"outcome\":\"success\"}\n```" }] }),
    );
    let idle = event(
        "ev5",
        json!({ "type": "session.status_idle", "stop_reason": { "type": "end_turn" } }),
    );
    script.answer(
        "/v1/sessions/sesn_1/events?limit=100",
        200,
        json!({ "data": [running, tool], "next_page": "p2" }),
    );
    script.answer(
        "/v1/sessions/sesn_1/events?limit=100&page=p2",
        200,
        json!({ "data": [first.clone()], "next_page": null }),
    );
    script.answer(
        "/v1/sessions/sesn_1/events?limit=100&page=p2",
        200,
        json!({ "data": [first, last, idle], "next_page": null }),
    );
    let sleeper = AdvancingSleeper(Arc::clone(&clock));
    let follow = Follow {
        client: &client,
        clock: clock.as_ref(),
        sleeper: &sleeper,
        timeout: Some(Duration::from_secs(600)),
    };
    let mut lines = Vec::new();
    let followed =
        block_on(follow.run("sesn_1", &mut |line| lines.push(line.to_owned()))).expect("followed");
    assert_eq!(followed.ending, Ending::Finished);
    assert!(
        followed
            .message
            .as_deref()
            .is_some_and(|text| text.starts_with("Done."))
    );
    assert_eq!(
        lines,
        [
            "session: running",
            "tool: read",
            "agent: Looking.",
            "agent: Done.",
            "session: idle (end_turn)"
        ]
    );
}

#[test]
fn a_session_past_its_timeout_is_interrupted_and_budget_and_errors_end_it() {
    let script = Arc::new(Script::default());
    let clock = Arc::new(StepClock::new());
    let client = ManagedClient::with_transport(
        Credential::ApiKey(SecretString::new("k")),
        Arc::clone(&script) as Arc<dyn HttpTransport>,
    );
    script.answer("/events?limit=100", 200, json!({ "data": [] }));
    script.answer("/events?limit=100", 200, json!({ "data": [] }));
    script.answer(
        "POST https://api.anthropic.com/v1/sessions/sesn_2/events",
        200,
        json!({}),
    );
    let sleeper = AdvancingSleeper(Arc::clone(&clock));
    let follow = Follow {
        client: &client,
        clock: clock.as_ref(),
        sleeper: &sleeper,
        timeout: Some(Duration::from_secs(5)),
    };
    let followed = block_on(follow.run("sesn_2", &mut |_| {})).expect("followed");
    assert_eq!(followed.ending, Ending::TimedOut);
    let seen = script.seen();
    assert_eq!(body_of(&seen[2])["events"][0]["type"], "user.interrupt");

    let budget =
        json!({ "type": "session.status_idle", "stop_reason": { "type": "budget_reached" } });
    assert_eq!(session::ending_of(&budget), Some(Ending::BudgetReached));
    let waiting = json!({ "type": "session.status_idle", "stop_reason": { "type": "requires_action", "event_ids": ["e"] } });
    assert_eq!(session::ending_of(&waiting), Some(Ending::NeedsAction));
    let error = json!({ "type": "session.error", "error": { "message": "key sk-ant-api03-FAKE0000000000000000000000 failed" } });
    match session::ending_of(&error) {
        Some(Ending::Failed(reason)) => assert!(!reason.contains("FAKE0000")),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn the_rule_json_matches_the_subject_audience_and_owner_claim() {
    let rule = rule_json("liatrio-labs", "millwright-hello", DEFAULT_ENVIRONMENT);
    assert_eq!(
        rule["match"]["subject_prefix"],
        "repo:liatrio-labs/millwright-hello:environment:mw-agents"
    );
    assert_eq!(rule["match"]["audience"], "https://api.anthropic.com");
    assert_eq!(
        rule["match"]["claims"],
        json!({ "repository_owner": "liatrio-labs" })
    );
    assert_eq!(rule["oauth_scope"], "workspace:developer");
    assert_eq!(rule["name"], "mw-liatrio-labs-millwright-hello");
    assert_eq!(issuer_json()["issuer_url"], GITHUB_ISSUER);
}

#[test]
fn the_capability_table_enforces_budget_natively_and_has_no_turn_limit() {
    let table = capabilities();
    assert_eq!(
        table.level(Capability::LimitsBudget),
        CapabilityLevel::Native
    );
    assert_eq!(
        table.level(Capability::LimitsTimeout),
        CapabilityLevel::Emulated
    );
    assert_eq!(
        table.level(Capability::LimitsMaxTurns),
        CapabilityLevel::Unsupported
    );
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    crate::http::block_on(future).expect("runtime")
}
