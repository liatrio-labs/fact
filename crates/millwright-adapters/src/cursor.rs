//! The Cursor cloud agent adapter (`docs/specs/0004-providers.md#cursor-cloud-agents`).
//!
//! A stage creates one durable Cloud Agent with a client-chosen id, so dispatching the same
//! stage twice reaches the same agent. The agent pushes to the `mw/` branch that the repository
//! adapter created, with Cursor's own GitHub identity, and ends its last message with a fenced
//! JSON result. This module holds the API client ([`CursorClient`]), the agent traits over it
//! ([`CursorAgents`]), and the two pure halves of the result contract: the instructions that
//! go into the prompt ([`result_instructions`]) and the reader of the final message
//! ([`extract_result`]).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde_json::{Value, json};
use thiserror::Error;

use crate::capability::{Capability, CapabilityLevel, CapabilitySet, ProviderKind};
use crate::http::{HttpRequest, HttpTransport, Method, TransportError};
use crate::model::{
    AgentStage, Dispatch, ProviderError, RunCx, RunRef, RunStatus, TaskContext, WriteAccess,
};
use crate::provider::{AgentProvider, Provider};
use crate::secret::{SecretString, scrub_secrets};

pub mod automation;

/// The adapter id.
pub const ADAPTER: &str = "cursor";

/// The secret that holds the API key.
pub const KEY_SECRET: &str = "MW_CURSOR_API_KEY";

/// The address of the Cloud Agents API.
pub const DEFAULT_API_URL: &str = "https://api.cursor.com";

const NAMESPACE: [u8; 16] = [
    0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
];

/// A failed call to the API.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Cursor API {status} {code}: {message}")]
pub struct ApiError {
    /// The HTTP status, or `0` when no response arrived.
    pub status: u16,
    /// The `error.code` of the response, or `transport`.
    pub code: String,
    /// The message, with secrets removed.
    pub message: String,
}

/// A thin client of the Cloud Agents API.
pub struct CursorClient {
    base: String,
    key: SecretString,
    transport: Arc<dyn HttpTransport>,
}

impl std::fmt::Debug for CursorClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorClient")
            .field("base", &self.base)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl CursorClient {
    /// A client that sends over the network.
    ///
    /// # Errors
    ///
    /// The HTTP stack cannot start.
    pub fn new(key: SecretString) -> Result<Self, TransportError> {
        Ok(Self::with_transport(
            key,
            Arc::new(crate::http::ReqwestTransport::new()?),
        ))
    }

    /// A client over `transport`, for tests and replay.
    #[must_use]
    pub fn with_transport(key: SecretString, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            base: DEFAULT_API_URL.to_owned(),
            key,
            transport,
        }
    }

    /// Talk to another address.
    #[must_use]
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        let base = base.into();
        base.trim_end_matches('/').clone_into(&mut self.base);
        self
    }

    /// Sends one request and returns the JSON body of a success.
    ///
    /// # Errors
    ///
    /// The request failed, or the API answered with a status outside `200..300`.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ApiError> {
        let credential =
            base64::engine::general_purpose::STANDARD.encode(format!("{}:", self.key.expose()));
        let mut request = HttpRequest::new(method, format!("{}{path}", self.base))
            .header("Authorization", format!("Basic {credential}"))
            .header("Accept", "application/json")
            .header(
                "User-Agent",
                format!("millwright/{}", env!("CARGO_PKG_VERSION")),
            );
        if let Some(body) = body {
            request = request
                .json_body(body)
                .map_err(|error| failed(0, "request", &error.to_string()))?;
        }
        let response = self
            .transport
            .send(request)
            .await
            .map_err(|error| failed(0, "transport", &format!("{method} {path}: {error}")))?;
        if (200..300).contains(&response.status) {
            if response.body.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&response.body)
                .map_err(|error| failed(response.status, "decode", &error.to_string()));
        }
        let parsed: Value = serde_json::from_str(&response.body).unwrap_or(Value::Null);
        let text = |key: &str| {
            parsed
                .pointer(&format!("/error/{key}"))
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        let code = if text("code").is_empty() {
            "error"
        } else {
            text("code")
        };
        let message = if text("message").is_empty() {
            &response.body
        } else {
            text("message")
        };
        Err(failed(response.status, code, message))
    }

    /// The model ids the key may use, with their aliases.
    ///
    /// # Errors
    ///
    /// The key is refused or the call fails.
    pub async fn models(&self) -> Result<Vec<String>, ApiError> {
        let found = self.request(Method::Get, "/v1/models", None).await?;
        let mut ids = Vec::new();
        for item in found
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            ids.extend(item.get("id").and_then(Value::as_str).map(str::to_owned));
            ids.extend(
                item.get("aliases")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
        }
        Ok(ids)
    }
}

fn failed(status: u16, code: &str, message: &str) -> ApiError {
    ApiError {
        status,
        code: code.to_owned(),
        message: millwright_diag::redact(&scrub_secrets(message.trim())),
    }
}

/// The id of the agent for one dispatch key in one repository: a version 5 UUID, so the same
/// stage of the same task always maps to the same agent.
#[must_use]
pub fn agent_id(repo_url: &str, key: &str) -> String {
    let name = format!("millwright:cursor:{repo_url}:{key}");
    let mut input = NAMESPACE.to_vec();
    input.extend_from_slice(name.as_bytes());
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY, &input);
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    });
    format!(
        "bc-{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The lines that tell the agent how to end its last message.
#[must_use]
pub fn result_instructions(schema: &Value) -> String {
    let schema = serde_json::to_string_pretty(schema).unwrap_or_default();
    format!(
        "When you are done, end your last message with one fenced `json` block and nothing \
         after it. It is the only way your work reaches the factory: it holds your outcome, a \
         summary, and every write you want made (comments, labels, reviews). You cannot make \
         those writes yourself. The block must satisfy this JSON Schema:\n\n```json\n{schema}\n```\n"
    )
}

/// Why the last message holds no result.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ResultError {
    /// The message does not end with a fenced block.
    #[error("the last message does not end with a fenced JSON result")]
    Missing,
    /// The block is not valid JSON.
    #[error("the fenced result is not valid JSON: {0}")]
    Invalid(String),
}

/// Reads the result document from the end of the agent's last message. A fence is a line that
/// starts with three backticks, so backticks inside a JSON string do not end the block.
///
/// # Errors
///
/// The message does not end with a fenced block, or the block is not JSON.
pub fn extract_result(message: &str) -> Result<Value, ResultError> {
    let lines: Vec<&str> = message.trim_end().lines().collect();
    let Some((last, before)) = lines.split_last() else {
        return Err(ResultError::Missing);
    };
    if last.trim() != "```" {
        return Err(ResultError::Missing);
    }
    let open = before
        .iter()
        .rposition(|line| line.trim_start().starts_with("```"))
        .ok_or(ResultError::Missing)?;
    let info = before[open].trim_start().trim_start_matches('`').trim();
    if !info.is_empty() && !info.eq_ignore_ascii_case("json") {
        return Err(ResultError::Missing);
    }
    let block = before[open + 1..].join("\n");
    serde_json::from_str(block.trim()).map_err(|error| ResultError::Invalid(error.to_string()))
}

/// What a run reports once it has pushed or ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// Where the run stands.
    pub status: RunStatus,
    /// The agent's last message, for a run that ended.
    pub message: Option<String>,
    /// The branches the agent pushed.
    pub branches: Vec<Branch>,
    /// The agent's page in Cursor.
    pub url: Option<String>,
}

/// A branch the agent pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    /// The repository, without a scheme.
    pub repo: String,
    /// The branch.
    pub branch: String,
    /// A pull request the vendor opened for it, if any.
    pub pull_request: Option<String>,
}

/// The capability table of this adapter.
#[must_use]
pub fn capabilities() -> CapabilitySet {
    let declared = Capability::for_kind(ProviderKind::Agents).map(|capability| {
        let level = match capability {
            Capability::Provision
            | Capability::DriftRead
            | Capability::LimitsMaxTurns
            | Capability::LimitsBudget => CapabilityLevel::Unsupported,
            Capability::OutputsProposed | Capability::LimitsTimeout => CapabilityLevel::Emulated,
            _ => CapabilityLevel::Native,
        };
        (capability, level)
    });
    CapabilitySet::new(ProviderKind::Agents, declared)
        .unwrap_or_else(|_| CapabilitySet::uniform(ProviderKind::Agents, CapabilityLevel::Native))
}

#[derive(Debug, Default)]
struct Ledger {
    started: BTreeMap<String, usize>,
}

/// The agent traits over Cursor cloud agents, for one repository.
pub struct CursorAgents {
    client: CursorClient,
    repo_url: String,
    model: Option<String>,
    mcp_servers: Vec<Value>,
    result_schema: Option<Value>,
    capabilities: CapabilitySet,
    ledger: Mutex<Ledger>,
}

impl std::fmt::Debug for CursorAgents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorAgents")
            .field("client", &self.client)
            .field("repo_url", &self.repo_url)
            .field("model", &self.model)
            .field("mcp_servers", &self.mcp_servers.len())
            .finish_non_exhaustive()
    }
}

impl CursorAgents {
    /// Agents that work on `repo_url`, for example `https://github.com/acme/web`.
    #[must_use]
    pub fn new(client: CursorClient, repo_url: &str) -> Self {
        Self {
            client,
            repo_url: repo_url.trim_end_matches('/').to_owned(),
            model: None,
            mcp_servers: Vec::new(),
            result_schema: None,
            capabilities: capabilities(),
            ledger: Mutex::new(Ledger::default()),
        }
    }

    /// The model the agent file names. Empty and `inherit` leave the choice to Cursor.
    #[must_use]
    pub fn with_model(mut self, model: &str) -> Self {
        let model = model.trim();
        self.model =
            (!model.is_empty() && !model.eq_ignore_ascii_case("inherit")).then(|| model.to_owned());
        self
    }

    /// MCP servers the agent may use, with their credentials already filled in.
    #[must_use]
    pub fn with_mcp_servers(mut self, servers: Vec<Value>) -> Self {
        self.mcp_servers = servers;
        self
    }

    /// The result schema of the stage. `prepare` then adds [`result_instructions`] to the prompt.
    #[must_use]
    pub fn with_result_schema(mut self, schema: Value) -> Self {
        self.result_schema = Some(schema);
        self
    }

    /// How many agents `dispatch` created for `key`.
    #[must_use]
    pub fn runs_started(&self, key: &str) -> usize {
        self.ledger().started.get(key).copied().unwrap_or(0)
    }

    /// The status, last message, and pushed branches of the latest run of `run`.
    ///
    /// # Errors
    ///
    /// The agent does not exist or the call fails.
    pub async fn report(&self, run: &RunRef) -> Result<Report, ProviderError> {
        let (agent, latest) = self.latest(run).await?;
        let branches = latest
            .pointer("/git/branches")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
                Some(Branch {
                    repo: text("repoUrl")?,
                    branch: text("branch")?,
                    pull_request: text("prUrl"),
                })
            })
            .collect();
        Ok(Report {
            status: status_of(&latest),
            message: latest
                .get("result")
                .and_then(Value::as_str)
                .map(str::to_owned),
            branches,
            url: agent.get("url").and_then(Value::as_str).map(str::to_owned),
        })
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn latest(&self, run: &RunRef) -> Result<(Value, Value), ProviderError> {
        let what = format!("agent {}", run.as_str());
        let path = format!("/v1/agents/{}", run.as_str());
        let agent = self
            .client
            .request(Method::Get, &path, None)
            .await
            .map_err(|error| provider_error(&error, &what))?;
        let Some(id) = agent.get("latestRunId").and_then(Value::as_str) else {
            return Err(ProviderError::Failed {
                reason: format!("{what} has no run yet"),
            });
        };
        let latest = self
            .client
            .request(Method::Get, &format!("{path}/runs/{id}"), None)
            .await
            .map_err(|error| provider_error(&error, &what))?;
        Ok((agent, latest))
    }
}

impl Provider for CursorAgents {
    fn id(&self) -> &str {
        ADAPTER
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Agents
    }

    fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
}

impl AgentProvider for CursorAgents {
    fn prepare(&self, stage: &AgentStage, task: &TaskContext) -> Result<Dispatch, ProviderError> {
        self.require(Capability::OutputsProposed)?;
        if stage.limits.timeout.is_some() {
            self.require(Capability::LimitsTimeout)?;
        }
        if stage.limits.max_turns.is_some() {
            self.require(Capability::LimitsMaxTurns)?;
        }
        if stage.limits.budget_cents.is_some() {
            self.require(Capability::LimitsBudget)?;
        }
        let prompt = match &self.result_schema {
            Some(schema) => format!("{}\n\n{}", stage.prompt, result_instructions(schema)),
            None => stage.prompt.clone(),
        };
        Ok(Dispatch {
            key: format!(
                "{}:{}:{}",
                task.task.as_str(),
                stage.stage.as_str(),
                task.attempt
            ),
            prompt,
            branch: format!("mw/{}-{}", task.task.as_str(), stage.stage.as_str()).to_lowercase(),
            limits: stage.limits,
            write_access: WriteAccess::ProposeOnly,
        })
    }

    async fn dispatch(&self, _cx: &RunCx, dispatch: &Dispatch) -> Result<RunRef, ProviderError> {
        self.require(Capability::Dispatch)?;
        let id = agent_id(&self.repo_url, &dispatch.key);
        let mut body = json!({
            "agentId": id,
            "prompt": { "text": dispatch.prompt },
            "repos": [{ "url": self.repo_url, "startingRef": dispatch.branch }],
            "workOnCurrentBranch": true,
            "autoCreatePR": false,
        });
        if let Some(model) = &self.model {
            body["model"] = json!({ "id": model });
        }
        if !self.mcp_servers.is_empty() {
            body["mcpServers"] = Value::Array(self.mcp_servers.clone());
        }
        match self
            .client
            .request(Method::Post, "/v1/agents", Some(&body))
            .await
        {
            Ok(_) => {
                *self
                    .ledger()
                    .started
                    .entry(dispatch.key.clone())
                    .or_default() += 1;
                Ok(RunRef::new(id))
            }
            Err(error) if error.code == "agent_id_conflict" => {
                self.require(Capability::DispatchIdempotent)?;
                Ok(RunRef::new(id))
            }
            Err(error) => Err(provider_error(&error, "the repository")),
        }
    }

    async fn status(&self, _cx: &RunCx, run: &RunRef) -> Result<RunStatus, ProviderError> {
        self.require(Capability::Status)?;
        Ok(self.report(run).await?.status)
    }

    async fn cancel(&self, _cx: &RunCx, run: &RunRef) -> Result<(), ProviderError> {
        self.require(Capability::Cancel)?;
        let (_, latest) = self.latest(run).await?;
        if !matches!(status_of(&latest), RunStatus::Active) {
            return Ok(());
        }
        let run_id = latest.get("id").and_then(Value::as_str).unwrap_or_default();
        let path = format!("/v1/agents/{}/runs/{run_id}/cancel", run.as_str());
        match self.client.request(Method::Post, &path, None).await {
            Ok(_) => Ok(()),
            Err(error) if error.code == "run_not_cancellable" => Ok(()),
            Err(error) => Err(provider_error(&error, &format!("agent {}", run.as_str()))),
        }
    }

    async fn followup(
        &self,
        _cx: &RunCx,
        run: &RunRef,
        message: &str,
    ) -> Result<RunRef, ProviderError> {
        self.require(Capability::Followup)?;
        let (_, latest) = self.latest(run).await?;
        let mut body = json!({ "prompt": { "text": message } });
        if matches!(status_of(&latest), RunStatus::Active) {
            body["delivery"] = json!("steer");
        }
        let path = format!("/v1/agents/{}/runs", run.as_str());
        match self.client.request(Method::Post, &path, Some(&body)).await {
            Ok(_) => Ok(run.clone()),
            Err(error) if error.code == "agent_busy" => Err(ProviderError::Failed {
                reason: "the agent started another run before the follow-up arrived".to_owned(),
            }),
            Err(error) if error.code == "feature_unavailable" => Err(ProviderError::Failed {
                reason:
                    "the agent is still working and Cursor does not let this account steer it; \
                         wait for the run to end or cancel it"
                        .to_owned(),
            }),
            Err(error) => Err(provider_error(&error, &format!("agent {}", run.as_str()))),
        }
    }
}

fn status_of(run: &Value) -> RunStatus {
    let text = |key: &str| run.get(key).and_then(Value::as_str).unwrap_or_default();
    match text("status") {
        "FINISHED" => RunStatus::Finished,
        "CANCELLED" => RunStatus::Cancelled,
        "ERROR" => RunStatus::Failed(reason(run, "the run ended with an error")),
        "EXPIRED" => RunStatus::Failed("the run expired".to_owned()),
        _ => RunStatus::Active,
    }
}

fn reason(run: &Value, default: &str) -> String {
    run.get("result")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map_or_else(
            || default.to_owned(),
            |text| millwright_diag::redact(&scrub_secrets(text.trim())),
        )
}

fn provider_error(error: &ApiError, what: &str) -> ProviderError {
    match error.status {
        404 => ProviderError::NotFound {
            what: what.to_owned(),
        },
        401 | 403 => ProviderError::Failed {
            reason: format!(
                "Cursor refused the credential ({}); check `{KEY_SECRET}` and that Cursor's GitHub \
                 integration can reach the repository",
                error.message
            ),
        },
        _ => ProviderError::Failed {
            reason: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests;
