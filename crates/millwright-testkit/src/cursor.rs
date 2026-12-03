//! A stateful fake of the Cursor Cloud Agents API, for the `cursor` adapter and the agents suite.
//!
//! It keeps the rules the adapter relies on: a client-chosen agent id that repeats as `409
//! agent_id_conflict`, one active run per agent (`409 agent_busy`, or a steer), a cancel that a
//! finished run refuses with `409 run_not_cancellable`, and `404` for an unknown agent.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine as _;
use millwright_adapters::http::{
    BoxFuture, HttpRequest, HttpResponse, HttpTransport, Method, TransportError,
};
use serde_json::{Value, json};

const API: &str = "https://api.cursor.com";

#[derive(Debug, Clone)]
struct Run {
    id: String,
    status: String,
    result: Option<String>,
}

#[derive(Debug, Clone)]
struct Agent {
    create: Value,
    runs: Vec<Run>,
    branches: Vec<(String, String, Option<String>)>,
}

#[derive(Debug, Default)]
struct State {
    agents: BTreeMap<String, Agent>,
    requests: Vec<String>,
    models: Vec<String>,
    next: u32,
}

/// A fake Cursor API with a single valid key.
#[derive(Debug, Clone)]
pub struct FakeCursor {
    key: String,
    state: Arc<Mutex<State>>,
}

impl FakeCursor {
    /// A fake that accepts `key`.
    #[must_use]
    pub fn new(key: &str) -> Self {
        let state = State {
            models: vec!["composer-2".to_owned()],
            ..State::default()
        };
        Self {
            key: key.to_owned(),
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// An agent whose first run is `RUNNING`, as if a stage dispatched it earlier.
    pub fn put_agent(&self, id: &str) {
        let mut state = self.lock();
        let run = new_run(&mut state, "RUNNING");
        state.agents.insert(
            id.to_owned(),
            Agent {
                create: json!({}),
                runs: vec![run],
                branches: Vec::new(),
            },
        );
    }

    /// Ends the latest run of `id` with `status` and its last message, as Cursor does.
    pub fn end(&self, id: &str, status: &str, result: &str) {
        let mut state = self.lock();
        if let Some(run) = state
            .agents
            .get_mut(id)
            .and_then(|agent| agent.runs.last_mut())
        {
            status.clone_into(&mut run.status);
            run.result = Some(result.to_owned());
        }
    }

    /// Records a branch the agent pushed.
    pub fn push_branch(&self, id: &str, branch: &str, pull_request: Option<&str>) {
        if let Some(agent) = self.lock().agents.get_mut(id) {
            agent.branches.push((
                "github.com/acme/web".to_owned(),
                branch.to_owned(),
                pull_request.map(str::to_owned),
            ));
        }
    }

    /// The body that created `id`.
    #[must_use]
    pub fn created_with(&self, id: &str) -> Option<Value> {
        self.lock().agents.get(id).map(|agent| agent.create.clone())
    }

    /// How many runs `id` has had.
    #[must_use]
    pub fn runs_of(&self, id: &str) -> usize {
        self.lock()
            .agents
            .get(id)
            .map_or(0, |agent| agent.runs.len())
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
        let path = request.url.strip_prefix(API).unwrap_or(&request.url);
        let body: Value = request
            .body
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or(Value::Null);
        let mut state = self.lock();
        state.requests.push(format!("{} {path}", request.method));
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{}:", self.key))
        );
        let given = request
            .headers
            .get("authorization")
            .map_or("", String::as_str);
        if given != expected {
            return error(401, "unauthorized", "the API key is not valid");
        }
        route(&mut state, request.method, path, &body)
    }
}

impl HttpTransport for FakeCursor {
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

fn error(status: u16, code: &str, message: &str) -> HttpResponse {
    reply(
        status,
        &json!({ "error": { "code": code, "message": message } }),
    )
}

fn new_run(state: &mut State, status: &str) -> Run {
    state.next += 1;
    Run {
        id: format!("run-{:08}", state.next),
        status: status.to_owned(),
        result: None,
    }
}

fn active(run: &Run) -> bool {
    matches!(
        run.status.as_str(),
        "CREATING" | "RUNNING" | "WAITING_FOR_BACKGROUND_WORK"
    )
}

fn run_json(agent_id: &str, run: &Run, agent: &Agent) -> Value {
    let mut found = json!({
        "id": run.id,
        "agentId": agent_id,
        "status": run.status,
        "createdAt": "2026-12-03T00:00:00.000Z",
        "updatedAt": "2026-12-03T00:00:00.000Z",
    });
    if let Some(result) = &run.result {
        found["result"] = json!(result);
    }
    if !agent.branches.is_empty() {
        let branches: Vec<Value> = agent
            .branches
            .iter()
            .map(|(repo, branch, pr)| {
                let mut entry = json!({ "repoUrl": repo, "branch": branch });
                if let Some(pr) = pr {
                    entry["prUrl"] = json!(pr);
                }
                entry
            })
            .collect();
        found["git"] = json!({ "branches": branches });
    }
    found
}

fn agent_json(id: &str, agent: &Agent) -> Value {
    json!({
        "id": id,
        "status": if agent.runs.last().is_some_and(active) { "ACTIVE" } else { "IDLE" },
        "url": format!("https://cursor.com/agents/{id}"),
        "latestRunId": agent.runs.last().map(|run| run.id.clone()),
    })
}

fn route(state: &mut State, method: Method, path: &str, body: &Value) -> HttpResponse {
    if method == Method::Get && path == "/v1/models" {
        let items: Vec<Value> = state.models.iter().map(|id| json!({ "id": id })).collect();
        return reply(200, &json!({ "items": items }));
    }
    if method == Method::Post && path == "/v1/agents" {
        return create(state, body);
    }
    let Some(rest) = path.strip_prefix("/v1/agents/") else {
        return error(404, "not_found", "no such route");
    };
    let mut parts = rest.split('/');
    let (Some(id), tail) = (parts.next(), parts.collect::<Vec<_>>()) else {
        return error(404, "not_found", "no such route");
    };
    if !state.agents.contains_key(id) {
        return error(404, "agent_not_found", "no such agent");
    }
    match (method, tail.as_slice()) {
        (Method::Get, []) => {
            let agent = &state.agents[id];
            reply(200, &agent_json(id, agent))
        }
        (Method::Get, ["runs", run_id]) => {
            let agent = &state.agents[id];
            agent.runs.iter().find(|run| run.id == *run_id).map_or_else(
                || error(404, "run_not_found", "no such run"),
                |run| reply(200, &run_json(id, run, agent)),
            )
        }
        (Method::Post, ["runs"]) => follow_up(state, id, body),
        (Method::Post, ["runs", run_id, "cancel"]) => cancel(state, id, run_id),
        _ => error(404, "not_found", "no such route"),
    }
}

fn create(state: &mut State, body: &Value) -> HttpResponse {
    let Some(id) = body.get("agentId").and_then(Value::as_str) else {
        return error(
            400,
            "validation_error",
            "this fake needs a client-chosen agentId",
        );
    };
    if !id.starts_with("bc-") {
        return error(400, "validation_error", "agentId must look like bc-<uuid>");
    }
    if body.get("envVars").is_some() {
        return error(
            400,
            "validation_error",
            "envVars cannot be combined with agentId",
        );
    }
    if state.agents.contains_key(id) {
        return error(409, "agent_id_conflict", "an agent with this id exists");
    }
    let run = new_run(state, "CREATING");
    let agent = Agent {
        create: body.clone(),
        runs: vec![run.clone()],
        branches: Vec::new(),
    };
    let found = json!({ "agent": agent_json(id, &agent), "run": run_json(id, &run, &agent) });
    state.agents.insert(id.to_owned(), agent);
    reply(200, &found)
}

fn follow_up(state: &mut State, id: &str, body: &Value) -> HttpResponse {
    let steer = body.get("delivery").and_then(Value::as_str) == Some("steer");
    let busy = state.agents[id].runs.last().is_some_and(active);
    if steer {
        if let Some(run) = state.agents[id].runs.last().filter(|run| active(run)) {
            return reply(202, &json!({ "delivery": "steered", "runId": run.id }));
        }
        return reply(202, &json!({ "delivery": "queued" }));
    }
    if busy {
        return error(409, "agent_busy", "another run is active");
    }
    let run = new_run(state, "RUNNING");
    let agent = state.agents.get_mut(id).map(|agent| {
        agent.runs.push(run.clone());
        agent.clone()
    });
    reply(
        200,
        &json!({ "run": agent.map(|agent| run_json(id, &run, &agent)) }),
    )
}

fn cancel(state: &mut State, id: &str, run_id: &str) -> HttpResponse {
    let Some(run) = state
        .agents
        .get_mut(id)
        .and_then(|agent| agent.runs.iter_mut().find(|run| run.id == run_id))
    else {
        return error(404, "run_not_found", "no such run");
    };
    if !active(run) {
        return error(409, "run_not_cancellable", "the run is not active");
    }
    "CANCELLED".clone_into(&mut run.status);
    reply(200, &json!({ "id": run_id }))
}
