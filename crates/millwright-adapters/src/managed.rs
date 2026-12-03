//! The Claude Managed Agents adapter (`docs/specs/0004-providers.md#claude-managed-agents`).
//!
//! `mw apply` owns the control plane: one Managed Agent per stage and one cloud environment per
//! factory ([`control`]). Each run of a stage is one session ([`session`]): the agent job starts
//! it with the repository attached read-only, follows its events into the job log, and reads the
//! fenced JSON result from the agent's last message. The agent never writes to GitHub; the
//! finish job makes the writes with the factory's token.
//!
//! In GitHub Actions the client authenticates with workload identity federation: the job's OIDC
//! token, with the audience [`AUDIENCE`], is exchanged at `/v1/oauth/token` for a short-lived
//! access token ([`Federation`]). A laptop uses `ANTHROPIC_API_KEY` or the `ant` CLI login.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use thiserror::Error;

use crate::capability::{Capability, CapabilityLevel, CapabilitySet, ProviderKind};
use crate::http::{BoxFuture, Clock, HttpRequest, HttpTransport, Method, TransportError};
use crate::secret::{SecretString, scrub_secrets};

pub mod control;
pub mod session;

/// The adapter id.
pub const ADAPTER: &str = "claude-managed";

/// The address of the Claude API.
pub const DEFAULT_API_URL: &str = "https://api.anthropic.com";

/// The `anthropic-version` header.
pub const API_VERSION: &str = "2026-10-21";

/// The `anthropic-beta` header of the Managed Agents API.
pub const BETA: &str = "managed-agents-2026-04-01";

/// The audience of the GitHub OIDC token that the federation rule accepts.
pub const AUDIENCE: &str = "https://api.anthropic.com";

/// The issuer of GitHub Actions OIDC tokens.
pub const GITHUB_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// The Actions variable, and the environment variable of the step, that holds the federation
/// rule id (`fdrl_...`).
pub const RULE_VARIABLE: &str = "ANTHROPIC_FEDERATION_RULE_ID";

/// The Actions variable, and the environment variable of the step, that holds the organization
/// id.
pub const ORGANIZATION_VARIABLE: &str = "ANTHROPIC_ORGANIZATION_ID";

/// The Actions variable for a rule that spans several workspaces (`wrkspc_...`).
pub const WORKSPACE_VARIABLE: &str = "ANTHROPIC_WORKSPACE_ID";

/// The Actions variable for a rule that targets one of several service accounts (`svac_...`).
pub const SERVICE_ACCOUNT_VARIABLE: &str = "ANTHROPIC_SERVICE_ACCOUNT_ID";

/// The file that holds the identity token, mode `0600`.
pub const IDENTITY_FILE_ENV: &str = "ANTHROPIC_IDENTITY_TOKEN_FILE";

/// An identity token given directly, for a laptop that has one.
pub const IDENTITY_TOKEN_ENV: &str = "ANTHROPIC_IDENTITY_TOKEN";

/// A local API key. It never goes into the repository or CI.
pub const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// The GitHub environment that agent jobs run in, so the OIDC subject names it.
pub const DEFAULT_ENVIRONMENT: &str = "mw-agents";

/// The scope that Managed Agents and sessions need.
pub const OAUTH_SCOPE: &str = "workspace:developer";

/// The prebuilt toolset.
pub const TOOLSET: &str = "agent_toolset_20260401";

const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";

/// How long before expiry an access token is replaced.
const REFRESH_MARGIN: Duration = Duration::from_secs(60);

/// A failed call to the API.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("Claude API {status} {kind}: {message}")]
pub struct ApiError {
    /// The HTTP status, or `0` when no response arrived.
    pub status: u16,
    /// The `error.type` of the response, or `transport`.
    pub kind: String,
    /// The message, with secrets removed.
    pub message: String,
}

pub(crate) fn failed(status: u16, kind: &str, message: &str) -> ApiError {
    ApiError {
        status,
        kind: kind.to_owned(),
        message: millwright_diag::redact(&scrub_secrets(message.trim())),
    }
}

/// Fetches a fresh identity token for each exchange: a GitHub OIDC token's `jti` is single use.
pub trait IdentityToken: Send + Sync + std::fmt::Debug {
    /// A new token.
    fn fetch(&self) -> BoxFuture<'_, Result<SecretString, ApiError>>;
}

/// The OIDC token of a GitHub Actions job with `id-token: write`. Each fetch writes the token to
/// `file`, mode `0600`, so tools that read `ANTHROPIC_IDENTITY_TOKEN_FILE` find it.
pub struct GitHubOidc {
    transport: Arc<dyn HttpTransport>,
    url: String,
    request_token: SecretString,
    file: Option<PathBuf>,
}

impl std::fmt::Debug for GitHubOidc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubOidc")
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl GitHubOidc {
    /// From `ACTIONS_ID_TOKEN_REQUEST_URL` and `ACTIONS_ID_TOKEN_REQUEST_TOKEN`.
    #[must_use]
    pub fn new(
        transport: Arc<dyn HttpTransport>,
        url: &str,
        request_token: SecretString,
        file: Option<PathBuf>,
    ) -> Self {
        Self {
            transport,
            url: url.to_owned(),
            request_token,
            file,
        }
    }

    async fn request(&self) -> Result<SecretString, ApiError> {
        let separator = if self.url.contains('?') { '&' } else { '?' };
        let url = format!("{}{separator}audience={AUDIENCE}", self.url);
        let request = HttpRequest::new(Method::Get, url)
            .header(
                "Authorization",
                format!("Bearer {}", self.request_token.expose()),
            )
            .header("Accept", "application/json");
        let response = self.transport.send(request).await.map_err(|error| {
            failed(
                0,
                "transport",
                &format!("the GitHub OIDC token request failed: {error}"),
            )
        })?;
        if !(200..300).contains(&response.status) {
            return Err(failed(
                response.status,
                "oidc",
                "GitHub refused the OIDC token request; the agent job needs `permissions: id-token: write`",
            ));
        }
        let value = serde_json::from_str::<Value>(&response.body)
            .ok()
            .and_then(|doc| doc.get("value").and_then(Value::as_str).map(str::to_owned))
            .filter(|value| !value.is_empty())
            .ok_or_else(|| failed(response.status, "oidc", "the OIDC answer has no token"))?;
        if let Some(path) = &self.file {
            write_private(path, &value).map_err(|error| {
                failed(
                    0,
                    "oidc",
                    &format!("cannot write {}: {error}", path.display()),
                )
            })?;
        }
        Ok(SecretString::new(value))
    }
}

impl IdentityToken for GitHubOidc {
    fn fetch(&self) -> BoxFuture<'_, Result<SecretString, ApiError>> {
        Box::pin(self.request())
    }
}

/// An identity token in a file, read again for each exchange.
#[derive(Debug)]
pub struct IdentityFile(pub PathBuf);

impl IdentityToken for IdentityFile {
    fn fetch(&self) -> BoxFuture<'_, Result<SecretString, ApiError>> {
        let read = std::fs::read_to_string(&self.0)
            .map(|text| SecretString::new(text.trim().to_owned()))
            .map_err(|error| {
                failed(
                    0,
                    "identity",
                    &format!("cannot read {}: {error}", self.0.display()),
                )
            });
        Box::pin(std::future::ready(read))
    }
}

/// An identity token given once.
#[derive(Debug)]
pub struct IdentityText(pub SecretString);

impl IdentityToken for IdentityText {
    fn fetch(&self) -> BoxFuture<'_, Result<SecretString, ApiError>> {
        Box::pin(std::future::ready(Ok(self.0.clone())))
    }
}

/// Writes `text` to a file that only the owner can read.
///
/// # Errors
///
/// The file cannot be written.
pub fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        options.mode(0o600);
        let mut file = options.open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())
    }
    #[cfg(not(unix))]
    {
        let mut file = options.open(path)?;
        file.write_all(text.as_bytes())
    }
}

/// The ids that a federation exchange names. None of them is a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FederationIds {
    /// `fdrl_...`.
    pub rule: String,
    /// The organization UUID.
    pub organization: String,
    /// `wrkspc_...`, for a rule that spans several workspaces.
    pub workspace: Option<String>,
    /// `svac_...`, for a rule that targets several service accounts.
    pub service_account: Option<String>,
}

/// Workload identity federation: exchanges identity tokens for short-lived access tokens, and
/// exchanges again shortly before one expires.
pub struct Federation {
    ids: FederationIds,
    identity: Box<dyn IdentityToken>,
    clock: Arc<dyn Clock>,
    cached: Mutex<Option<(SecretString, SystemTime)>>,
}

impl std::fmt::Debug for Federation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Federation")
            .field("ids", &self.ids)
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl Federation {
    /// A federation that fetches identity tokens from `identity`.
    #[must_use]
    pub fn new(
        ids: FederationIds,
        identity: Box<dyn IdentityToken>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            ids,
            identity,
            clock,
            cached: Mutex::new(None),
        }
    }

    fn fresh(&self) -> Option<SecretString> {
        let now = self.clock.now();
        let guard = self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().and_then(|(token, expires)| {
            (expires.duration_since(now).unwrap_or_default() > REFRESH_MARGIN)
                .then(|| token.clone())
        })
    }

    async fn access_token(
        &self,
        base: &str,
        transport: &dyn HttpTransport,
    ) -> Result<SecretString, ApiError> {
        if let Some(token) = self.fresh() {
            return Ok(token);
        }
        let assertion = self.identity.fetch().await?;
        let mut body = json!({
            "grant_type": GRANT_TYPE,
            "assertion": assertion.expose(),
            "federation_rule_id": self.ids.rule,
            "organization_id": self.ids.organization,
        });
        if let Some(workspace) = &self.ids.workspace {
            body["workspace_id"] = json!(workspace);
        }
        if let Some(account) = &self.ids.service_account {
            body["service_account_id"] = json!(account);
        }
        let request = HttpRequest::new(Method::Post, format!("{base}/v1/oauth/token"))
            .header("Accept", "application/json")
            .header("User-Agent", user_agent())
            .json_body(&body)
            .map_err(|error| failed(0, "request", &error.to_string()))?;
        let response = transport.send(request).await.map_err(|error| {
            failed(
                0,
                "transport",
                &format!("the token exchange failed: {error}"),
            )
        })?;
        if !(200..300).contains(&response.status) {
            return Err(failed(
                response.status,
                "authentication_error",
                "the token exchange was refused; check the federation rule's subject, audience, and claims, and its authentication history in the Claude Console",
            ));
        }
        let doc: Value = serde_json::from_str(&response.body)
            .map_err(|error| failed(response.status, "decode", &error.to_string()))?;
        let token = doc
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| failed(response.status, "decode", "the exchange returned no token"))?;
        let lifetime = doc.get("expires_in").and_then(Value::as_u64).unwrap_or(300);
        let token = SecretString::new(token.to_owned());
        let expires = self.clock.now() + Duration::from_secs(lifetime);
        *self
            .cached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((token.clone(), expires));
        Ok(token)
    }
}

/// How the client proves who it is.
#[derive(Debug)]
pub enum Credential {
    /// `x-api-key`: a local key.
    ApiKey(SecretString),
    /// `Authorization: Bearer`: the `ant` CLI login, or an access token.
    Bearer(SecretString),
    /// Workload identity federation.
    Federated(Federation),
}

impl Credential {
    /// What the credential is, for messages. Never the value.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::ApiKey(_) => "ANTHROPIC_API_KEY",
            Self::Bearer(_) => "the ant CLI login",
            Self::Federated(_) => "workload identity federation",
        }
    }
}

fn user_agent() -> String {
    format!("millwright/{}", env!("CARGO_PKG_VERSION"))
}

/// A thin client of the Managed Agents API.
pub struct ManagedClient {
    base: String,
    credential: Credential,
    transport: Arc<dyn HttpTransport>,
}

impl std::fmt::Debug for ManagedClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedClient")
            .field("base", &self.base)
            .field("credential", &self.credential.kind())
            .finish_non_exhaustive()
    }
}

impl ManagedClient {
    /// A client that sends over the network.
    ///
    /// # Errors
    ///
    /// The HTTP stack cannot start.
    pub fn new(credential: Credential) -> Result<Self, TransportError> {
        Ok(Self::with_transport(
            credential,
            Arc::new(crate::http::ReqwestTransport::new()?),
        ))
    }

    /// A client over `transport`, for tests and replay.
    #[must_use]
    pub fn with_transport(credential: Credential, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            base: DEFAULT_API_URL.to_owned(),
            credential,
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

    /// What the client authenticates with, for messages.
    #[must_use]
    pub const fn credential_kind(&self) -> &'static str {
        self.credential.kind()
    }

    /// Sends one request and returns the JSON body of a success.
    ///
    /// # Errors
    ///
    /// The credential cannot be obtained, the request failed, or the API answered with a status
    /// outside `200..300`.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ApiError> {
        let mut request = HttpRequest::new(method, format!("{}{path}", self.base))
            .header("anthropic-version", API_VERSION)
            .header("anthropic-beta", BETA)
            .header("Accept", "application/json")
            .header("User-Agent", user_agent());
        request = match &self.credential {
            Credential::ApiKey(key) => request.header("x-api-key", key.expose()),
            Credential::Bearer(token) => {
                request.header("Authorization", format!("Bearer {}", token.expose()))
            }
            Credential::Federated(federation) => {
                let token = federation
                    .access_token(&self.base, self.transport.as_ref())
                    .await?;
                request.header("Authorization", format!("Bearer {}", token.expose()))
            }
        };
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
                .to_owned()
        };
        let kind = Some(text("type"))
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| "error".to_owned());
        let message = Some(text("message"))
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| response.body.clone());
        Err(failed(response.status, &kind, &message))
    }

    /// Every item of a paginated list.
    ///
    /// # Errors
    ///
    /// A page cannot be read.
    pub async fn list(&self, path: &str) -> Result<Vec<Value>, ApiError> {
        let mut items = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let separator = if path.contains('?') { '&' } else { '?' };
            let url = page.as_ref().map_or_else(
                || format!("{path}{separator}limit=100"),
                |page| format!("{path}{separator}limit=100&page={page}"),
            );
            let found = self.request(Method::Get, &url, None).await?;
            items.extend(
                found
                    .get("data")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
            match found.get("next_page").and_then(Value::as_str) {
                Some(next) if !next.is_empty() && page.as_deref() != Some(next) => {
                    page = Some(next.to_owned());
                }
                _ => return Ok(items),
            }
        }
    }
}

/// The capability table of this adapter.
#[must_use]
pub fn capabilities() -> CapabilitySet {
    let declared = Capability::for_kind(ProviderKind::Agents).map(|capability| {
        let level = match capability {
            Capability::LimitsMaxTurns | Capability::DispatchIdempotent => {
                CapabilityLevel::Unsupported
            }
            Capability::OutputsProposed | Capability::LimitsTimeout => CapabilityLevel::Emulated,
            _ => CapabilityLevel::Native,
        };
        (capability, level)
    });
    CapabilitySet::new(ProviderKind::Agents, declared)
        .unwrap_or_else(|_| CapabilitySet::uniform(ProviderKind::Agents, CapabilityLevel::Native))
}

/// The federation issuer to create in the Claude Console, as JSON.
#[must_use]
pub fn issuer_json() -> Value {
    json!({
        "name": "github-actions",
        "issuer_url": GITHUB_ISSUER,
        "jwks": { "type": "discovery" },
    })
}

/// The OIDC subject of an agent job of `owner/repo` that runs in `environment`.
#[must_use]
pub fn subject(owner: &str, repo: &str, environment: &str) -> String {
    format!("repo:{owner}/{repo}:environment:{environment}")
}

/// The federation rule to create in the Claude Console, as JSON. The issuer, service account,
/// and workspace ids are placeholders that the Console fills in.
#[must_use]
pub fn rule_json(owner: &str, repo: &str, environment: &str) -> Value {
    let name: String = format!("mw-{owner}-{repo}")
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    json!({
        "name": name,
        "issuer_id": "fdis_...",
        "match": {
            "subject_prefix": subject(owner, repo, environment),
            "audience": AUDIENCE,
            "claims": { "repository_owner": owner },
        },
        "target": { "type": "service_account", "service_account_id": "svac_..." },
        "workspace_id": "wrkspc_...",
        "oauth_scope": OAUTH_SCOPE,
        "token_lifetime_seconds": 3600,
    })
}

#[cfg(test)]
mod tests;
