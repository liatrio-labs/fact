//! A stateful fake of the Claude Managed Agents API, its workload identity token exchange, and
//! the GitHub Actions OIDC endpoint, for the `claude-managed` adapter.
//!
//! It accepts one API key (`x-api-key`) and the access token that its own exchange mints
//! (`Authorization: Bearer`). Each session replays the events that the test scripted for it, one
//! poll at a time, and keeps the body that created it so a test can check what mw sent.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use millwright_adapters::http::{
    BoxFuture, HttpRequest, HttpResponse, HttpTransport, Method, TransportError,
};
use serde_json::{Value, json};

/// The base URL of the API.
pub const API: &str = "https://api.anthropic.com";
/// The URL that the fake serves as `ACTIONS_ID_TOKEN_REQUEST_URL`.
pub const OIDC_URL: &str = "https://oidc.actions.test/token?api-version=2.0";
/// The value the fake expects as `ACTIONS_ID_TOKEN_REQUEST_TOKEN`.
pub const OIDC_REQUEST_TOKEN: &str = "oidc-request-placeholder";
/// The identity token the fake OIDC endpoint returns.
pub const IDENTITY_TOKEN: &str = "identity-placeholder";
/// The access token the fake exchange mints.
pub const ACCESS_TOKEN: &str = "access-placeholder";

#[derive(Debug, Default)]
struct Session {
    body: Value,
    events: Vec<Value>,
    served: usize,
    interrupted: bool,
    archived: bool,
}

#[derive(Debug, Default)]
struct State {
    agents: BTreeMap<String, Value>,
    environments: BTreeMap<String, Value>,
    sessions: BTreeMap<String, Session>,
    script: Vec<Vec<Value>>,
    exchanges: Vec<Value>,
    audiences: Vec<String>,
    requests: Vec<String>,
    rule: Option<String>,
    next: u32,
}

/// A fake Managed Agents API.
#[derive(Debug, Clone)]
pub struct FakeManagedAgents {
    key: String,
    state: Arc<Mutex<State>>,
}

impl FakeManagedAgents {
    /// A fake that accepts the API key `key`.
    #[must_use]
    pub fn new(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    /// Accepts token exchanges that name `rule`.
    #[must_use]
    pub fn with_rule(self, rule: &str) -> Self {
        self.lock().rule = Some(rule.to_owned());
        self
    }

    /// Whether `url` belongs to this fake.
    #[must_use]
    pub fn serves(url: &str) -> bool {
        url.starts_with(API) || url.starts_with("https://oidc.actions.test")
    }

    /// The events of the next session that starts. Each poll serves one more of them.
    pub fn script(&self, events: Vec<Value>) {
        self.lock().script.push(events);
    }

    /// An agent that exists already. Returns its id.
    #[must_use]
    pub fn put_agent(&self, body: Value) -> String {
        let mut state = self.lock();
        let id = next_id(&mut state, "agent");
        let mut body = body;
        body["id"] = json!(id);
        body["version"] = json!(1);
        state.agents.insert(id.clone(), body);
        id
    }

    /// Changes a field of the agent `id` outside mw, as a person in the Console would.
    pub fn edit_agent(&self, id: &str, field: &str, value: Value) {
        if let Some(agent) = self.lock().agents.get_mut(id) {
            agent[field] = value;
            let version = agent.get("version").and_then(Value::as_u64).unwrap_or(1);
            agent["version"] = json!(version + 1);
        }
    }

    /// An environment that exists already. Returns its id.
    #[must_use]
    pub fn put_environment(&self, body: Value) -> String {
        let mut state = self.lock();
        let id = next_id(&mut state, "env");
        let mut body = body;
        body["id"] = json!(id);
        state.environments.insert(id.clone(), body);
        id
    }

    /// The agents, by id.
    #[must_use]
    pub fn agents(&self) -> BTreeMap<String, Value> {
        self.lock().agents.clone()
    }

    /// The environments, by id.
    #[must_use]
    pub fn environments(&self) -> BTreeMap<String, Value> {
        self.lock().environments.clone()
    }

    /// The bodies that created sessions, in order.
    #[must_use]
    pub fn sessions(&self) -> Vec<Value> {
        let state = self.lock();
        let mut found: Vec<(&String, &Session)> = state.sessions.iter().collect();
        found.sort_by_key(|(id, _)| (*id).clone());
        found
            .into_iter()
            .map(|(_, session)| session.body.clone())
            .collect()
    }

    /// Whether the session `id` was interrupted.
    #[must_use]
    pub fn interrupted(&self, id: &str) -> bool {
        self.lock().sessions.get(id).is_some_and(|s| s.interrupted)
    }

    /// Whether the session `id` was archived.
    #[must_use]
    pub fn archived(&self, id: &str) -> bool {
        self.lock().sessions.get(id).is_some_and(|s| s.archived)
    }

    /// The token exchange bodies, in order.
    #[must_use]
    pub fn exchanges(&self) -> Vec<Value> {
        self.lock().exchanges.clone()
    }

    /// The audiences that OIDC tokens were asked for.
    #[must_use]
    pub fn audiences(&self) -> Vec<String> {
        self.lock().audiences.clone()
    }

    /// Every request so far, as `METHOD path`.
    #[must_use]
    pub fn requests(&self) -> Vec<String> {
        self.lock().requests.clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn answer(&self, request: &HttpRequest) -> HttpResponse {
        let mut state = self.lock();
        if let Some(query) = request.url.strip_prefix("https://oidc.actions.test/token") {
            state.requests.push("GET oidc".to_owned());
            return oidc(&mut state, request, query);
        }
        let path = request.url.strip_prefix(API).unwrap_or(&request.url);
        state.requests.push(format!("{} {path}", request.method));
        let body: Value = request
            .body
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null);
        if request.method == Method::Post && path == "/v1/oauth/token" {
            return exchange(&mut state, body);
        }
        let key = request.headers.get("x-api-key").map(String::as_str);
        let bearer = request
            .headers
            .get("authorization")
            .and_then(|value| value.strip_prefix("Bearer "));
        if key != Some(self.key.as_str()) && bearer != Some(ACCESS_TOKEN) {
            return error(401, "authentication_error", "invalid credential");
        }
        if request.headers.get("anthropic-beta").map(String::as_str)
            != Some(millwright_adapters::managed::BETA)
        {
            return error(400, "invalid_request_error", "the beta header is missing");
        }
        route(&mut state, request.method, path, body)
    }
}

impl HttpTransport for FakeManagedAgents {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let response = self.answer(&request);
        Box::pin(async move { Ok(response) })
    }
}

fn reply(status: u16, body: &Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: BTreeMap::new(),
        body: body.to_string(),
    }
}

fn error(status: u16, kind: &str, message: &str) -> HttpResponse {
    reply(
        status,
        &json!({ "type": "error", "error": { "type": kind, "message": message } }),
    )
}

fn next_id(state: &mut State, prefix: &str) -> String {
    state.next += 1;
    format!("{prefix}_{:08}", state.next)
}

fn oidc(state: &mut State, request: &HttpRequest, query: &str) -> HttpResponse {
    let expected = format!("Bearer {OIDC_REQUEST_TOKEN}");
    if request.headers.get("authorization") != Some(&expected) {
        return error(403, "forbidden", "no id-token permission");
    }
    let audience = query
        .split(['?', '&'])
        .find_map(|pair| pair.strip_prefix("audience="))
        .unwrap_or_default();
    state.audiences.push(audience.to_owned());
    reply(200, &json!({ "count": 1, "value": IDENTITY_TOKEN }))
}

fn exchange(state: &mut State, body: Value) -> HttpResponse {
    let rule_ok = state
        .rule
        .as_deref()
        .is_some_and(|rule| body.get("federation_rule_id").and_then(Value::as_str) == Some(rule));
    let assertion_ok = body.get("assertion").and_then(Value::as_str) == Some(IDENTITY_TOKEN);
    state.exchanges.push(body);
    if !(rule_ok && assertion_ok) {
        return error(401, "authentication_error", "no rule matched");
    }
    reply(
        200,
        &json!({
            "access_token": ACCESS_TOKEN,
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": "workspace:developer",
        }),
    )
}

fn list(items: &[Value]) -> HttpResponse {
    reply(200, &json!({ "data": items, "next_page": null }))
}

fn route(state: &mut State, method: Method, path: &str, body: Value) -> HttpResponse {
    let (path, _query) = path.split_once('?').unwrap_or((path, ""));
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match (method, parts.as_slice()) {
        (Method::Get, ["v1", "agents"]) => {
            list(&state.agents.values().cloned().collect::<Vec<_>>())
        }
        (Method::Post, ["v1", "agents"]) => {
            let id = next_id(state, "agent");
            let mut created = body;
            created["id"] = json!(id);
            created["version"] = json!(1);
            state.agents.insert(id, created.clone());
            reply(200, &created)
        }
        (Method::Get, ["v1", "agents", id]) => state.agents.get(*id).map_or_else(
            || error(404, "not_found_error", "no such agent"),
            |a| reply(200, a),
        ),
        (Method::Post, ["v1", "agents", id]) => update_agent(state, id, body),
        (Method::Get, ["v1", "environments"]) => {
            list(&state.environments.values().cloned().collect::<Vec<_>>())
        }
        (Method::Post, ["v1", "environments"]) => {
            let id = next_id(state, "env");
            let mut created = body;
            created["id"] = json!(id);
            state.environments.insert(id, created.clone());
            reply(200, &created)
        }
        (Method::Get, ["v1", "environments", id]) => state.environments.get(*id).map_or_else(
            || error(404, "not_found_error", "no such environment"),
            |e| reply(200, e),
        ),
        (Method::Post, ["v1", "environments", id]) => {
            let Some(found) = state.environments.get_mut(*id) else {
                return error(404, "not_found_error", "no such environment");
            };
            let mut updated = body;
            updated["id"] = json!(id);
            *found = updated.clone();
            reply(200, &updated)
        }
        (Method::Post, ["v1", "sessions"]) => start(state, body),
        (Method::Get, ["v1", "sessions", id, "events"]) => events(state, id),
        (Method::Post, ["v1", "sessions", id, "events"]) => {
            let Some(session) = state.sessions.get_mut(*id) else {
                return error(404, "not_found_error", "no such session");
            };
            let interrupt = body
                .get("events")
                .and_then(Value::as_array)
                .is_some_and(|events| events.iter().any(|event| event["type"] == "user.interrupt"));
            if interrupt {
                session.interrupted = true;
            }
            reply(200, &json!({ "data": [] }))
        }
        (Method::Post, ["v1", "sessions", id, "archive"]) => {
            let Some(session) = state.sessions.get_mut(*id) else {
                return error(404, "not_found_error", "no such session");
            };
            session.archived = true;
            reply(
                200,
                &json!({ "id": id, "archived_at": "2026-12-03T00:00:00Z" }),
            )
        }
        _ => error(404, "not_found_error", "no such route"),
    }
}

fn update_agent(state: &mut State, id: &str, body: Value) -> HttpResponse {
    let Some(found) = state.agents.get_mut(id) else {
        return error(404, "not_found_error", "no such agent");
    };
    let version = found.get("version").and_then(Value::as_u64).unwrap_or(1);
    if body
        .get("version")
        .and_then(Value::as_u64)
        .is_some_and(|given| given != version)
    {
        return error(409, "conflict_error", "the agent changed");
    }
    let mut updated = body;
    updated["id"] = json!(id);
    updated["version"] = json!(version + 1);
    *found = updated.clone();
    reply(200, &updated)
}

fn start(state: &mut State, body: Value) -> HttpResponse {
    let agent = body
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let environment = body
        .get("environment_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !state.agents.contains_key(agent) || !state.environments.contains_key(environment) {
        return error(404, "not_found_error", "no such agent or environment");
    }
    let id = next_id(state, "sesn");
    let events = if state.script.is_empty() {
        Vec::new()
    } else {
        state.script.remove(0)
    };
    let events = events
        .into_iter()
        .enumerate()
        .map(|(n, mut event)| {
            if event.get("id").is_none() {
                event["id"] = json!(format!("sevt_{n:04}"));
            }
            event
        })
        .collect();
    state.sessions.insert(
        id.clone(),
        Session {
            body,
            events,
            ..Session::default()
        },
    );
    reply(200, &json!({ "id": id, "status": "running" }))
}

fn events(state: &mut State, id: &str) -> HttpResponse {
    let Some(session) = state.sessions.get_mut(id) else {
        return error(404, "not_found_error", "no such session");
    };
    session.served = (session.served + 1).min(session.events.len());
    list(&session.events[..session.served])
}
