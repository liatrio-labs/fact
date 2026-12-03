//! One run of a `claude-managed` stage: a session of the stage's agent in the factory's
//! environment, with the repository attached read-only, followed until it goes idle.
//!
//! The session starts with its task in `initial_events`, so it runs as soon as it exists. mw
//! follows it by listing its events and printing each new one to the job log; the stream
//! endpoint delivers only events after it opens, and the list loses none. A session ends when
//! it goes idle (`end_turn`), reaches its budget (`budget_reached`), asks for a confirmation
//! that no one will give (`requires_action`), or terminates.

use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Value, json};

use super::{ApiError, ManagedClient};
use crate::http::{Clock, Method, Sleeper};
use crate::secret::{SecretString, scrub_secrets};

/// How often the events are read.
pub const POLL: Duration = Duration::from_secs(5);

/// What starts one session.
#[derive(Debug, Clone)]
pub struct SessionRequest {
    /// `agent_...`.
    pub agent: String,
    /// `env_...`.
    pub environment: String,
    /// The title in the Claude Console.
    pub title: String,
    /// `https://github.com/<owner>/<repo>`.
    pub repo_url: String,
    /// A read-only token that can clone the repository.
    pub repo_token: SecretString,
    /// The branch to check out, or `None` for the default branch.
    pub branch: Option<String>,
    /// The task, with the result instructions.
    pub prompt: String,
    /// `limits.budget` in US cents.
    pub budget_cents: Option<u64>,
    /// Labels for the Claude Console, such as the factory, stage, and item.
    pub metadata: Vec<(String, String)>,
}

impl SessionRequest {
    /// The body of `POST /v1/sessions`.
    #[must_use]
    pub fn body(&self) -> Value {
        let mut repository = json!({
            "type": "github_repository",
            "url": self.repo_url,
            "authorization_token": self.repo_token.expose(),
        });
        if let Some(branch) = &self.branch {
            repository["checkout"] = json!({ "type": "branch", "name": branch });
        }
        let metadata: serde_json::Map<String, Value> = self
            .metadata
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect();
        let mut body = json!({
            "agent": self.agent,
            "environment_id": self.environment,
            "title": self.title,
            "resources": [repository],
            "initial_events": [{
                "type": "user.message",
                "content": [{ "type": "text", "text": self.prompt }],
            }],
            "metadata": metadata,
        });
        if let Some(cents) = self.budget_cents {
            body["budget"] = json!({
                "type": "limit",
                "max_list_cost": { "amount": cents.to_string(), "currency": "USD" },
            });
        }
        body
    }
}

/// Starts the session and returns its id.
///
/// # Errors
///
/// The API refuses it.
pub async fn start(client: &ManagedClient, request: &SessionRequest) -> Result<String, ApiError> {
    let body = client
        .request(Method::Post, "/v1/sessions", Some(&request.body()))
        .await?;
    body.get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| super::failed(200, "decode", "the new session has no id"))
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The agent finished its turn.
    Finished,
    /// The session spent its budget.
    BudgetReached,
    /// A tool call waits for a confirmation.
    NeedsAction,
    /// The session terminated or reported an error.
    Failed(String),
    /// mw stopped it at `limits.timeout`.
    TimedOut,
}

/// What following a session found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Followed {
    /// The session id.
    pub session: String,
    /// How it ended.
    pub ending: Ending,
    /// The text of the agent's last message.
    pub message: Option<String>,
}

/// How a session event ends the run, if it does.
#[must_use]
pub fn ending_of(event: &Value) -> Option<Ending> {
    let kind = event.get("type").and_then(Value::as_str)?;
    match kind {
        "session.status_idle" => {
            match event.pointer("/stop_reason/type").and_then(Value::as_str) {
                Some("budget_reached") => Some(Ending::BudgetReached),
                Some("requires_action") => Some(Ending::NeedsAction),
                _ => Some(Ending::Finished),
            }
        }
        "session.status_terminated" => Some(Ending::Failed("the session terminated".to_owned())),
        "session.error" => Some(Ending::Failed(
            event
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map_or_else(|| "the session reported an error".to_owned(), clean),
        )),
        _ => None,
    }
}

fn clean(text: &str) -> String {
    millwright_diag::redact(&scrub_secrets(text.trim()))
}

/// The text blocks of an `agent.message`, joined.
#[must_use]
pub fn message_text(event: &Value) -> Option<String> {
    if event.get("type").and_then(Value::as_str) != Some("agent.message") {
        return None;
    }
    let text: Vec<&str> = event
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect();
    (!text.is_empty()).then(|| text.join(""))
}

/// The job log line for an event, with secrets removed, or `None` for one not worth a line.
#[must_use]
pub fn log_line(event: &Value) -> Option<String> {
    let kind = event.get("type").and_then(Value::as_str)?;
    let line = match kind {
        "agent.message" => {
            let text = message_text(event)?;
            let first = text.lines().find(|line| !line.trim().is_empty())?;
            let short: String = first.chars().take(160).collect();
            format!("agent: {short}")
        }
        "agent.tool_use" | "agent.mcp_tool_use" | "agent.custom_tool_use" => {
            let name = event.get("name").and_then(Value::as_str).unwrap_or("tool");
            format!("tool: {name}")
        }
        "session.status_idle" => {
            let reason = event
                .pointer("/stop_reason/type")
                .and_then(Value::as_str)
                .unwrap_or("end_turn");
            format!("session: idle ({reason})")
        }
        "session.status_running" => "session: running".to_owned(),
        "session.status_rescheduled" | "session.status_rescheduling" => {
            "session: rescheduling after a transient error".to_owned()
        }
        "session.status_terminated" => "session: terminated".to_owned(),
        "session.error" => format!(
            "session: error: {}",
            event
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        ),
        _ => return None,
    };
    Some(clean(&line))
}

/// What the follower needs from its surroundings.
pub struct Follow<'a> {
    /// The API.
    pub client: &'a ManagedClient,
    /// The time.
    pub clock: &'a dyn Clock,
    /// Waits between reads.
    pub sleeper: &'a dyn Sleeper,
    /// `limits.timeout`.
    pub timeout: Option<Duration>,
}

impl std::fmt::Debug for Follow<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Follow")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Follow<'_> {
    /// Reads the session's events until it ends, passing each log line to `log`. At the
    /// timeout it interrupts the session.
    ///
    /// # Errors
    ///
    /// A read fails.
    pub async fn run(
        &self,
        session: &str,
        log: &mut dyn FnMut(&str),
    ) -> Result<Followed, ApiError> {
        let started = self.clock.now();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut page: Option<String> = None;
        let mut message: Option<String> = None;
        loop {
            let path = page.as_ref().map_or_else(
                || format!("/v1/sessions/{session}/events?limit=100"),
                |page| format!("/v1/sessions/{session}/events?limit=100&page={page}"),
            );
            let found = self.client.request(Method::Get, &path, None).await?;
            for event in found
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let id = event
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if !id.is_empty() && !seen.insert(id) {
                    continue;
                }
                if let Some(line) = log_line(event) {
                    log(&line);
                }
                if let Some(text) = message_text(event) {
                    message = Some(text);
                }
                if let Some(ending) = ending_of(event) {
                    return Ok(Followed {
                        session: session.to_owned(),
                        ending,
                        message,
                    });
                }
            }
            if let Some(next) = found
                .get("next_page")
                .and_then(Value::as_str)
                .filter(|next| !next.is_empty() && page.as_deref() != Some(*next))
            {
                page = Some(next.to_owned());
                continue;
            }
            let waited = self
                .clock
                .now()
                .duration_since(started)
                .unwrap_or_default();
            if self.timeout.is_some_and(|limit| waited >= limit) {
                interrupt(self.client, session).await?;
                log("session: interrupted at limits.timeout");
                return Ok(Followed {
                    session: session.to_owned(),
                    ending: Ending::TimedOut,
                    message,
                });
            }
            self.sleeper.sleep(POLL).await;
        }
    }
}

/// Stops the agent's turn.
///
/// # Errors
///
/// The API refuses it.
pub async fn interrupt(client: &ManagedClient, session: &str) -> Result<(), ApiError> {
    let body = json!({ "events": [{ "type": "user.interrupt" }] });
    client
        .request(
            Method::Post,
            &format!("/v1/sessions/{session}/events"),
            Some(&body),
        )
        .await
        .map(|_| ())
}

/// Archives an idle session so nothing more can be sent to it. Its history stays.
///
/// # Errors
///
/// The API refuses it, for example while the session still runs.
pub async fn archive(client: &ManagedClient, session: &str) -> Result<(), ApiError> {
    client
        .request(
            Method::Post,
            &format!("/v1/sessions/{session}/archive"),
            None,
        )
        .await
        .map(|_| ())
}
