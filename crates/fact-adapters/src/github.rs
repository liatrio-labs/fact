//! Thin typed GitHub REST client built directly on [`HttpTransport`].
//!
//! Controls retries with exponential backoff and jitter, `Retry-After` honoring,
//! rate-limit header tracking, `-vv` request trace hooks, and credential redaction
//! before any error leaves the adapter boundary.

use std::fmt;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fact_diag::{Diagnostic, Location, codes};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

use crate::http::{
    Clock, ClockJitter, HttpRequest, HttpResponse, HttpTransport, Jitter, Method, ReqwestTransport,
    Sleeper, SystemClock, TokioSleeper, TransportError,
};
use crate::secret::{SecretString, scrub_secrets};

/// Default GitHub REST API base URL.
pub const DEFAULT_GITHUB_API_URL: &str = "https://api.github.com";

const GITHUB_API_VERSION: &str = "2022-11-28";
const DEFAULT_MAX_RETRIES: u32 = 3;
const DEFAULT_BASE_BACKOFF: Duration = Duration::from_millis(500);
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(30);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);

/// Callback invoked for `-vv` HTTP request/response trace lines (never receives headers or bodies
/// with credentials).
pub type TraceFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Retry and backoff policy for transient HTTP and rate-limit failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Maximum number of retries after the initial attempt (`3` means up to 4 total attempts).
    pub max_retries: u32,
    /// Initial backoff before jitter on attempt 0.
    pub base_backoff: Duration,
    /// Upper bound on computed exponential backoff.
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            base_backoff: DEFAULT_BASE_BACKOFF,
            max_backoff: DEFAULT_MAX_BACKOFF,
        }
    }
}

impl RetryPolicy {
    /// Compute the wait duration for `attempt` (0-indexed), honoring `retry_after` when present.
    #[must_use]
    pub fn delay_for(
        &self,
        attempt: u32,
        retry_after: Option<Duration>,
        jitter: &dyn Jitter,
    ) -> Duration {
        if let Some(delay) = retry_after {
            return delay;
        }
        let shift = attempt.min(16);
        let factor = 1_u32 << shift;
        let exp = self
            .base_backoff
            .saturating_mul(factor)
            .min(self.max_backoff);
        jitter.apply(exp, attempt).min(self.max_backoff)
    }
}

/// Snapshot of GitHub primary API rate-limit headers from the most recent response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    /// Total requests allowed in the current window (`x-ratelimit-limit`).
    pub limit: u32,
    /// Requests remaining in the current window (`x-ratelimit-remaining`).
    pub remaining: u32,
    /// UTC Unix timestamp when the window resets (`x-ratelimit-reset`).
    pub reset_epoch_secs: u64,
    /// Requests consumed in the current window (`x-ratelimit-used`), if returned.
    pub used: Option<u32>,
}

impl RateLimit {
    fn from_response(response: &HttpResponse) -> Option<Self> {
        let limit = response.header("x-ratelimit-limit")?.trim().parse().ok()?;
        let remaining = response
            .header("x-ratelimit-remaining")?
            .trim()
            .parse()
            .ok()?;
        let reset_epoch_secs = response.header("x-ratelimit-reset")?.trim().parse().ok()?;
        let used = response
            .header("x-ratelimit-used")
            .and_then(|val| val.trim().parse().ok());
        Some(Self {
            limit,
            remaining,
            reset_epoch_secs,
            used,
        })
    }
}

/// Cumulative client call and rate-limit statistics for one `fact` command run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClientStats {
    /// Total HTTP attempts issued (initial calls + retries).
    pub calls: u64,
    /// Number of retry sleeps performed.
    pub retries: u64,
    /// Most recent parsed `x-ratelimit-*` header values, if observed.
    pub last_rate_limit: Option<RateLimit>,
}

/// Failures returned by [`GitHubClient`]. Every message is already redacted.
#[derive(Debug, Error)]
pub enum GitHubError {
    /// Token was rejected (`401 Unauthorized`).
    #[error("GitHub rejected credentials on {method} {path}: {message}")]
    Unauthorized {
        /// HTTP method.
        method: Method,
        /// Request path.
        path: String,
        /// Redacted error detail.
        message: String,
    },
    /// Primary or secondary rate limit exhausted retries (`429` or rate-limit `403`).
    #[error("GitHub rate limit exceeded on {method} {path}: {message}")]
    RateLimited {
        /// HTTP method.
        method: Method,
        /// Request path.
        path: String,
        /// Last observed rate-limit headers, if available.
        rate_limit: Option<RateLimit>,
        /// Retries attempted before failing.
        retries: u32,
        /// Redacted error detail.
        message: String,
    },
    /// Non-2xx response that is not `401` and not an unrecovered rate limit.
    #[error("GitHub API returned {status} on {method} {path}: {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// HTTP method.
        method: Method,
        /// Request path.
        path: String,
        /// Redacted API message.
        message: String,
    },
    /// Network or timeout failure after retries.
    #[error("GitHub request failed on {method} {path}: {source}")]
    Transport {
        /// HTTP method.
        method: Method,
        /// Request path.
        path: String,
        /// Underlying transport failure.
        source: TransportError,
    },
    /// Expected JSON response could not be decoded.
    #[error("invalid GitHub JSON response on {method} {path}: {message}")]
    InvalidResponse {
        /// HTTP method.
        method: Method,
        /// Request path.
        path: String,
        /// Redacted decode error.
        message: String,
    },
}

impl GitHubError {
    /// True when the failure represents missing or rejected authorization/permissions
    /// (maps to exit code `4` per spec 0003).
    #[must_use]
    pub const fn is_auth_or_permission(&self) -> bool {
        matches!(
            self,
            Self::Unauthorized { .. } | Self::Api { status: 403, .. }
        )
    }

    /// HTTP status code if a response was received.
    #[must_use]
    pub const fn status(&self) -> Option<u16> {
        match self {
            Self::Unauthorized { .. } => Some(401),
            Self::RateLimited { .. } => Some(429),
            Self::Api { status, .. } => Some(*status),
            Self::Transport { .. } | Self::InvalidResponse { .. } => None,
        }
    }

    /// Convert to a redacted [`Diagnostic`] pointing at the failing GitHub request.
    #[must_use]
    pub fn to_diagnostic(&self) -> Diagnostic {
        match self {
            Self::Unauthorized {
                method,
                path,
                message,
            } => Diagnostic::new(
                &codes::MW0702,
                "GitHub rejected the active credential (401)",
            )
            .at(Location::Remote {
                resource: "github".to_owned(),
                request: format!("{method} {path}"),
            })
            .note(scrub_secrets(message))
            .help("run `fact auth login github`, or check `GH_TOKEN`"),

            Self::RateLimited {
                method,
                path,
                rate_limit,
                retries,
                message,
            } => {
                let mut diag = Diagnostic::new(
                    &codes::MW0705,
                    format!("GitHub API rate limit exceeded after {retries} retries"),
                )
                .at(Location::Remote {
                    resource: "github".to_owned(),
                    request: format!("{method} {path}"),
                })
                .note(scrub_secrets(message));
                if let Some(rl) = rate_limit {
                    diag = diag.note(format!(
                        "rate limit: {}/{} remaining (resets at Unix {})",
                        rl.remaining, rl.limit, rl.reset_epoch_secs
                    ));
                }
                diag.help("wait for the rate-limit reset window or authenticate with another token")
            }

            Self::Api {
                status,
                method,
                path,
                message,
            } => {
                let help = if *status == 403 {
                    "grant the required permission or scope to the active GitHub credential"
                } else {
                    "check the repository owner/name and GitHub availability"
                };
                Diagnostic::new(
                    &codes::MW0706,
                    format!("GitHub API returned HTTP {status} on {method} {path}"),
                )
                .at(Location::Remote {
                    resource: "github".to_owned(),
                    request: format!("{method} {path}"),
                })
                .note(scrub_secrets(message))
                .help(help)
            }

            Self::Transport {
                method,
                path,
                source,
            } => Diagnostic::new(
                &codes::MW0706,
                format!("GitHub request failed on {method} {path}"),
            )
            .at(Location::Remote {
                resource: "github".to_owned(),
                request: format!("{method} {path}"),
            })
            .note(scrub_secrets(&source.to_string()))
            .help("check network connectivity or pass `--offline` for offline commands"),

            Self::InvalidResponse {
                method,
                path,
                message,
            } => Diagnostic::new(
                &codes::MW0706,
                format!("GitHub returned an unexpected response on {method} {path}"),
            )
            .at(Location::Remote {
                resource: "github".to_owned(),
                request: format!("{method} {path}"),
            })
            .note(scrub_secrets(message))
            .help("retry with `-vv` to inspect request status lines"),
        }
    }
}

/// Authenticated GitHub user profile + token scopes from `GET /user`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthIdentity {
    /// Numeric GitHub user ID.
    pub id: u64,
    /// GitHub handle (`login`).
    pub login: String,
    /// Optional display name.
    pub name: Option<String>,
    /// OAuth scopes from the `x-oauth-scopes` response header (empty for fine-grained/app tokens).
    pub scopes: Vec<String>,
    /// Rate limit headers observed on the response.
    pub rate_limit: Option<RateLimit>,
}

#[derive(Deserialize)]
struct RawUser {
    id: u64,
    login: String,
    name: Option<String>,
}

/// Repository access role resolved from GitHub's `permissions` map (`GET /repos/{o}/{r}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RepoRole {
    /// No access reported (for example an app installation token where GitHub omits user flags).
    None,
    /// Read (`pull`) access.
    Read,
    /// Triage access.
    Triage,
    /// Write (`push`) access.
    Write,
    /// Maintain access.
    Maintain,
    /// Admin access.
    Admin,
}

impl RepoRole {
    /// Human-readable role name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Triage => "triage",
            Self::Write => "write",
            Self::Maintain => "maintain",
            Self::Admin => "admin",
        }
    }
}

/// Core repository metadata from `GET /repos/{owner}/{repo}`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RepositoryInfo {
    /// The numeric id, which organization secrets use to name the repositories they share with.
    #[serde(default)]
    pub id: u64,
    /// Repository full name (`owner/name`).
    pub full_name: String,
    /// Default branch name.
    pub default_branch: String,
    /// True when the repository is private.
    pub private: bool,
    /// Optional visibility string (`public`, `private`, `internal`).
    pub visibility: Option<String>,
    /// True when archived.
    #[serde(default)]
    pub archived: bool,
    /// Highest repository role granted to the active credential, when GitHub returns flags.
    #[serde(default, deserialize_with = "deserialize_role")]
    pub permissions: Option<RepoRole>,
    /// The account that owns the repository, when GitHub returns it.
    #[serde(default)]
    pub owner: Option<RepositoryOwner>,
}

/// The owner of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RepositoryOwner {
    /// `User` or `Organization`.
    #[serde(rename = "type")]
    pub kind: String,
}

fn deserialize_role<'de, D>(deserializer: D) -> Result<Option<RepoRole>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<std::collections::BTreeMap<String, bool>>::deserialize(deserializer)?;
    let has = |map: &std::collections::BTreeMap<String, bool>, key: &str| {
        map.get(key).copied().unwrap_or(false)
    };
    Ok(raw.map(|map| {
        if has(&map, "admin") {
            RepoRole::Admin
        } else if has(&map, "maintain") {
            RepoRole::Maintain
        } else if has(&map, "push") {
            RepoRole::Write
        } else if has(&map, "triage") {
            RepoRole::Triage
        } else if has(&map, "pull") {
            RepoRole::Read
        } else {
            RepoRole::None
        }
    }))
}

/// Core bucket from `GET /rate_limit`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RateLimitOverview {
    /// Bucket counters.
    pub resources: RateLimitResources,
}

/// Rate limit resource buckets.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RateLimitResources {
    /// Core REST API bucket.
    pub core: RateLimitBucket,
}

/// Individual rate-limit bucket from `/rate_limit`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RateLimitBucket {
    /// Limit per window.
    pub limit: u32,
    /// Remaining requests.
    pub remaining: u32,
    /// Reset Unix timestamp.
    pub reset: u64,
    /// Used requests.
    #[serde(default)]
    pub used: u32,
}

/// A UTF-8 file read from GitHub together with the latest commit SHA on that path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    /// Decoded UTF-8 contents.
    pub text: String,
    /// Commit SHA on the requested ref (or blob SHA if GitHub returned no commits).
    pub commit: String,
}

#[derive(Deserialize)]
struct RawFileContent {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    encoding: String,
}

#[derive(Deserialize)]
struct CommitSummary {
    sha: String,
}

/// Thin typed GitHub REST client with retries, rate-limit tracking, and strict redaction.
pub struct GitHubClient {
    api_base_url: String,
    token: SecretString,
    transport: Arc<dyn HttpTransport>,
    clock: Arc<dyn Clock>,
    sleeper: Arc<dyn Sleeper>,
    jitter: Arc<dyn Jitter>,
    retry: RetryPolicy,
    replay_writes: bool,
    stats: Mutex<ClientStats>,
    trace: Option<TraceFn>,
}

impl fmt::Debug for GitHubClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubClient")
            .field("api_base_url", &self.api_base_url)
            .field("token", &self.token)
            .field("retry", &self.retry)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl GitHubClient {
    /// Construct a client using the live `reqwest` transport, system clock, and tokio sleeper.
    pub fn new(token: SecretString) -> Result<Self, TransportError> {
        let transport = Arc::new(ReqwestTransport::new()?);
        Ok(Self::with_transport(token, transport))
    }

    /// Construct a client backed by a caller-provided [`HttpTransport`] (for tests and replay).
    #[must_use]
    pub fn with_transport(token: SecretString, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
            token,
            transport,
            clock: Arc::new(SystemClock),
            sleeper: Arc::new(TokioSleeper),
            jitter: Arc::new(ClockJitter),
            retry: RetryPolicy::default(),
            replay_writes: true,
            stats: Mutex::new(ClientStats::default()),
            trace: None,
        }
    }

    /// Override the GitHub REST API base URL (for GitHub Enterprise or mock servers).
    #[must_use]
    pub fn with_api_base_url(mut self, url: impl Into<String>) -> Self {
        url.into()
            .trim_end_matches('/')
            .clone_into(&mut self.api_base_url);
        self
    }

    /// A client for the same API that acts with `token` instead, for example the JWT of a GitHub
    /// App. It shares the transport, the clock, and the retry settings, and starts with fresh
    /// statistics.
    #[must_use]
    pub fn with_token(&self, token: SecretString) -> Self {
        Self {
            api_base_url: self.api_base_url.clone(),
            token,
            transport: Arc::clone(&self.transport),
            clock: Arc::clone(&self.clock),
            sleeper: Arc::clone(&self.sleeper),
            jitter: Arc::clone(&self.jitter),
            retry: self.retry,
            replay_writes: self.replay_writes,
            stats: Mutex::new(ClientStats::default()),
            trace: self.trace.clone(),
        }
    }

    /// A finish may post a comment or create a pull request. A timeout or server error
    /// does not establish that the write failed. A rate-limit refusal still permits retry.
    #[must_use]
    pub const fn without_write_replay(mut self) -> Self {
        self.replay_writes = false;
        self
    }

    /// Another client with the same token and settings and its own statistics.
    #[must_use]
    pub fn duplicate(&self) -> Self {
        self.with_token(self.token.clone())
    }

    /// Inject a clock for deterministic `Retry-After` HTTP-date calculations.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Inject a sleeper so retry tests run without waiting in real wall time.
    #[must_use]
    pub fn with_sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sleeper = sleeper;
        self
    }

    /// Inject a jitter strategy (for example [`crate::http::ZeroJitter`] in tests).
    #[must_use]
    pub fn with_jitter(mut self, jitter: Arc<dyn Jitter>) -> Self {
        self.jitter = jitter;
        self
    }

    /// Override the default [`RetryPolicy`].
    #[must_use]
    pub const fn with_retry_policy(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Attach a trace callback for `-vv` HTTP request status lines.
    #[must_use]
    pub fn with_trace(mut self, trace: TraceFn) -> Self {
        self.trace = Some(trace);
        self
    }

    /// Snapshot of call count, retry count, and latest rate-limit headers.
    #[must_use]
    pub fn stats(&self) -> ClientStats {
        self.stats.lock().map(|guard| *guard).unwrap_or_default()
    }

    /// Send an authenticated GitHub REST request with automatic retry on `429`, rate-limit `403`,
    /// `5xx`, and transient transport errors.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> Result<HttpResponse, GitHubError> {
        let normalized_path = normalize_path(path);
        let url = format!("{}{normalized_path}", self.api_base_url);

        for attempt in 0..=self.retry.max_retries {
            let req = self.build_request(method, &url, body.as_deref());
            self.record_call();

            match self.transport.send(req).await {
                Err(err) => {
                    self.emit_trace(&format!("HTTP {method} {normalized_path} -> error: {err}"));
                    if (self.replay_writes || method == Method::Get)
                        && let Some(delay) = self.transport_retry_delay(&err, attempt)
                    {
                        self.sleep_for_retry(method, &normalized_path, delay).await;
                        continue;
                    }
                    return Err(GitHubError::Transport {
                        method,
                        path: normalized_path,
                        source: err,
                    });
                }
                Ok(response) => {
                    let rate_limit = self.observe_response(method, &normalized_path, &response);
                    if (200..300).contains(&response.status) {
                        return Ok(response);
                    }
                    match self.classify_error(
                        method,
                        &normalized_path,
                        &response,
                        rate_limit,
                        attempt,
                    ) {
                        ErrorOutcome::Retry(delay) => {
                            self.sleep_for_retry(method, &normalized_path, delay).await;
                        }
                        ErrorOutcome::Fail(err) => return Err(err),
                    }
                }
            }
        }

        Err(GitHubError::Api {
            status: 500,
            method,
            path: normalized_path,
            message: "retry budget exhausted".to_owned(),
        })
    }

    fn build_request(&self, method: Method, url: &str, body: Option<&str>) -> HttpRequest {
        let mut req = HttpRequest::new(method, url)
            .header("Authorization", format!("Bearer {}", self.token.expose()))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("User-Agent", format!("fact/{}", env!("CARGO_PKG_VERSION")));
        if let Some(payload) = body {
            req = req.header("Content-Type", "application/json");
            req.body = Some(payload.to_owned());
        }
        req
    }

    fn transport_retry_delay(&self, err: &TransportError, attempt: u32) -> Option<Duration> {
        (err.is_retryable() && attempt < self.retry.max_retries)
            .then(|| self.retry.delay_for(attempt, None, self.jitter.as_ref()))
    }

    /// The wait before the next attempt, or `None` when retries are spent or the server asks for
    /// a wait longer than we are willing to block (retrying earlier would break its guidance).
    fn retry_delay(&self, attempt: u32, retry_after: Option<Duration>) -> Option<Duration> {
        if attempt >= self.retry.max_retries || retry_after.is_some_and(|d| d > MAX_RETRY_AFTER) {
            return None;
        }
        Some(
            self.retry
                .delay_for(attempt, retry_after, self.jitter.as_ref()),
        )
    }

    fn observe_response(
        &self,
        method: Method,
        path: &str,
        response: &HttpResponse,
    ) -> Option<RateLimit> {
        let rate_limit = RateLimit::from_response(response);
        if let Some(rl) = rate_limit {
            self.record_rate_limit(rl);
        }
        self.emit_trace(&format_trace_line(
            method,
            path,
            response.status,
            rate_limit,
        ));
        rate_limit
    }

    fn classify_error(
        &self,
        method: Method,
        path: &str,
        response: &HttpResponse,
        rate_limit: Option<RateLimit>,
        attempt: u32,
    ) -> ErrorOutcome {
        if response.status == 401 {
            return ErrorOutcome::Fail(GitHubError::Unauthorized {
                method,
                path: path.to_owned(),
                message: extract_github_message(&response.body),
            });
        }
        let message = extract_github_message(&response.body);
        match classify_retry(response.status, response, self.clock.now()) {
            RetryDecision::RateLimit(retry_after) => {
                if let Some(delay) = self.retry_delay(attempt, retry_after) {
                    ErrorOutcome::Retry(delay)
                } else {
                    ErrorOutcome::Fail(GitHubError::RateLimited {
                        method,
                        path: path.to_owned(),
                        rate_limit,
                        retries: attempt,
                        message,
                    })
                }
            }
            RetryDecision::ServerError(retry_after) => {
                if (self.replay_writes || method == Method::Get)
                    && let Some(delay) = self.retry_delay(attempt, retry_after)
                {
                    ErrorOutcome::Retry(delay)
                } else {
                    ErrorOutcome::Fail(GitHubError::Api {
                        status: response.status,
                        method,
                        path: path.to_owned(),
                        message,
                    })
                }
            }
            RetryDecision::Fail => ErrorOutcome::Fail(GitHubError::Api {
                status: response.status,
                method,
                path: path.to_owned(),
                message,
            }),
        }
    }

    async fn sleep_for_retry(&self, method: Method, path: &str, delay: Duration) {
        self.record_retry();
        self.emit_trace(&format!(
            "HTTP {method} {path} -> retrying in {}ms",
            delay.as_millis()
        ));
        self.sleeper.sleep(delay).await;
    }

    /// Perform a `GET` request and decode the JSON body into `T`.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, GitHubError> {
        let response = self.request(Method::Get, path, None).await?;
        decode_json(Method::Get, path, &response.body)
    }

    /// Fetch the authenticated user and token scopes (`GET /user`).
    pub async fn authenticated_user(&self) -> Result<AuthIdentity, GitHubError> {
        let response = self.request(Method::Get, "/user", None).await?;
        let raw: RawUser = decode_json(Method::Get, "/user", &response.body)?;
        let scopes = response
            .header("x-oauth-scopes")
            .map(parse_scopes_header)
            .unwrap_or_default();
        let rate_limit = RateLimit::from_response(&response);
        Ok(AuthIdentity {
            id: raw.id,
            login: raw.login,
            name: raw.name,
            scopes,
            rate_limit,
        })
    }

    /// Fetch current rate limit buckets (`GET /rate_limit`).
    pub async fn rate_limit(&self) -> Result<RateLimitOverview, GitHubError> {
        self.get_json("/rate_limit").await
    }

    /// Fetch metadata for `owner/repo` (`GET /repos/{owner}/{repo}`).
    pub async fn repository(&self, owner: &str, repo: &str) -> Result<RepositoryInfo, GitHubError> {
        self.get_json(&format!("/repos/{owner}/{repo}")).await
    }

    /// Read one UTF-8 file from `owner/repo` at `path` (and optional `reference`), together with
    /// the latest commit SHA touching that path. Returns `Ok(None)` when missing (`404`).
    pub async fn read_file_with_commit(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        reference: Option<&str>,
    ) -> Result<Option<RemoteFile>, GitHubError> {
        let mut contents_path = format!("/repos/{owner}/{repo}/contents/{}", encode_path(path));
        if let Some(ref_name) = reference {
            let _ = write!(contents_path, "?ref={}", encode_query(ref_name));
        }
        let response = match self.request(Method::Get, &contents_path, None).await {
            Ok(response) => response,
            Err(error) if error.status() == Some(404) => return Ok(None),
            Err(error) => return Err(error),
        };
        let raw: RawFileContent = decode_json(Method::Get, &contents_path, &response.body)?;
        if !raw.kind.is_empty() && raw.kind != "file" {
            return Err(GitHubError::InvalidResponse {
                method: Method::Get,
                path: contents_path,
                message: format!("expected file, found `{}`", raw.kind),
            });
        }
        if raw.encoding != "base64" {
            return Err(GitHubError::InvalidResponse {
                method: Method::Get,
                path: contents_path,
                message: format!("unsupported encoding `{}`", raw.encoding),
            });
        }
        let squeezed: String = raw.content.chars().filter(|c| !c.is_whitespace()).collect();
        let bytes = STANDARD
            .decode(squeezed)
            .map_err(|err| GitHubError::InvalidResponse {
                method: Method::Get,
                path: contents_path.clone(),
                message: scrub_secrets(&err.to_string()),
            })?;
        let text = String::from_utf8(bytes).map_err(|err| GitHubError::InvalidResponse {
            method: Method::Get,
            path: contents_path,
            message: scrub_secrets(&err.to_string()),
        })?;
        let mut commits_path = format!(
            "/repos/{owner}/{repo}/commits?path={}&per_page=1",
            encode_query(path)
        );
        if let Some(ref_name) = reference {
            let _ = write!(commits_path, "&sha={}", encode_query(ref_name));
        }
        let commits: Vec<CommitSummary> = self.get_json(&commits_path).await?;
        let commit = commits
            .into_iter()
            .next()
            .map(|entry| entry.sha)
            .filter(|sha| !sha.is_empty())
            .unwrap_or(raw.sha);
        Ok(Some(RemoteFile { text, commit }))
    }

    fn record_call(&self) {
        if let Ok(mut guard) = self.stats.lock() {
            guard.calls += 1;
        }
    }

    fn record_retry(&self) {
        if let Ok(mut guard) = self.stats.lock() {
            guard.retries += 1;
        }
    }

    fn record_rate_limit(&self, rate_limit: RateLimit) {
        if let Ok(mut guard) = self.stats.lock() {
            guard.last_rate_limit = Some(rate_limit);
        }
    }

    fn emit_trace(&self, line: &str) {
        if let Some(trace) = &self.trace {
            trace(&scrub_secrets(line));
        }
    }
}

enum ErrorOutcome {
    Retry(Duration),
    Fail(GitHubError),
}

fn normalize_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    }
}

enum RetryDecision {
    RateLimit(Option<Duration>),
    ServerError(Option<Duration>),
    Fail,
}

fn classify_retry(status: u16, response: &HttpResponse, now: SystemTime) -> RetryDecision {
    let retry_after = response
        .header("retry-after")
        .and_then(|val| parse_retry_after(val, now));

    if status == 429 {
        let delay = retry_after.or_else(|| reset_delay(response, now));
        return RetryDecision::RateLimit(delay);
    }

    if status == 403 {
        let exhausted_remaining = response
            .header("x-ratelimit-remaining")
            .is_some_and(|val| val.trim() == "0");
        let mentions_rate_limit = response.body.to_ascii_lowercase().contains("rate limit");
        if exhausted_remaining || retry_after.is_some() || mentions_rate_limit {
            let delay = retry_after.or_else(|| reset_delay(response, now));
            return RetryDecision::RateLimit(delay);
        }
        return RetryDecision::Fail;
    }

    if matches!(status, 500 | 502 | 503 | 504) {
        return RetryDecision::ServerError(retry_after);
    }

    RetryDecision::Fail
}

fn reset_delay(response: &HttpResponse, now: SystemTime) -> Option<Duration> {
    let remaining = response.header("x-ratelimit-remaining")?.trim();
    if remaining != "0" {
        return None;
    }
    let reset_secs: u64 = response.header("x-ratelimit-reset")?.trim().parse().ok()?;
    let now_secs = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(Duration::from_secs(reset_secs.saturating_sub(now_secs)))
}

/// Parse an HTTP `Retry-After` header value (integer seconds or IMF-fixdate HTTP-date).
#[must_use]
pub fn parse_retry_after(header: &str, now: SystemTime) -> Option<Duration> {
    let trimmed = header.trim();
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let target = parse_http_date(trimmed)?;
    Some(target.duration_since(now).unwrap_or(Duration::ZERO))
}

fn parse_http_date(value: &str) -> Option<SystemTime> {
    // Expect IMF-fixdate: `Wed, 02 Dec 2026 15:30:05 GMT`
    let (_, rest) = value.split_once(',')?;
    let mut parts = rest.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month_str = parts.next()?;
    let year: i64 = parts.next()?.parse().ok()?;
    let time_str = parts.next()?;
    let tz = parts.next()?;
    if parts.next().is_some() || !tz.eq_ignore_ascii_case("GMT") {
        return None;
    }

    let month = match month_str {
        "Jan" => 1_u32,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };

    let mut hms = time_str.split(':');
    let hour: u64 = hms.next()?.parse().ok()?;
    let minute: u64 = hms.next()?.parse().ok()?;
    let second: u64 = hms.next()?.parse().ok()?;
    if hms.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    if !(1..=31).contains(&day) || year < 1970 {
        return None;
    }

    let days = days_from_civil(year, month, day)?;
    let secs = u64::try_from(days)
        .ok()?
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    Some(UNIX_EPOCH + Duration::from_secs(secs))
}

/// Days since `1970-01-01` using Howard Hinnant's civil-calendar algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let month_i = i64::from(month);
    let day_i = i64::from(day);
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let yoe = adjusted_year.rem_euclid(400);
    let adj_month = month_i + if month_i > 2 { -3 } else { 9 };
    let doy = (153 * adj_month + 2) / 5 + day_i - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    (days >= 0).then_some(days)
}

fn parse_scopes_header(header: &str) -> Vec<String> {
    header
        .split(',')
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn encode_path(value: &str) -> String {
    encode_percent(value, true)
}

fn encode_query(value: &str) -> String {
    encode_percent(value, false)
}

fn encode_percent(value: &str, keep_slash: bool) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        let keep = matches!(
            byte,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~'
        ) || (keep_slash && byte == b'/');
        if keep {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub(crate) fn decode_json<T: DeserializeOwned>(
    method: Method,
    path: &str,
    body: &str,
) -> Result<T, GitHubError> {
    serde_json::from_str::<T>(body).map_err(|err| GitHubError::InvalidResponse {
        method,
        path: path.to_owned(),
        message: scrub_secrets(&err.to_string()),
    })
}

fn extract_github_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(message) = value.get("message").and_then(|v| v.as_str())
    {
        return scrub_secrets(message);
    }
    let scrubbed = scrub_secrets(body);
    let truncated: String = scrubbed.trim().chars().take(240).collect();
    if truncated.is_empty() {
        "empty error body".to_owned()
    } else {
        truncated
    }
}

fn format_trace_line(
    method: Method,
    path: &str,
    status: u16,
    rate_limit: Option<RateLimit>,
) -> String {
    match rate_limit {
        Some(rl) => format!(
            "HTTP {method} {path} -> {status} (remaining: {}/{})",
            rl.remaining, rl.limit
        ),
        None => format!("HTTP {method} {path} -> {status}"),
    }
}

/// Creates or updates a repository Actions variable.
pub async fn set_variable(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    name: &str,
    value: &str,
) -> Result<(), GitHubError> {
    let base = format!("/repos/{owner}/{repo}/actions/variables");
    let body = serde_json::json!({ "name": name, "value": value }).to_string();
    let existing = client
        .request(Method::Get, &format!("{base}/{name}"), None)
        .await;
    match existing {
        Ok(_) => {
            client
                .request(Method::Patch, &format!("{base}/{name}"), Some(body))
                .await?;
            Ok(())
        }
        Err(err) if err.status() == Some(404) => {
            client.request(Method::Post, &base, Some(body)).await?;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Observed state of a GitHub deployment environment (for example `fact-agents`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvironmentState {
    /// The environment does not exist yet.
    Missing,
    /// The environment exists and deploys strictly from `default_branch` only.
    DefaultBranchOnly,
    /// The environment exists, but its deployment branch policy does not restrict it strictly to
    /// `default_branch`.
    Unrestricted {
        /// Human-readable description of the current policy.
        current: String,
    },
    /// The credential cannot read environments or deployment branch policies.
    Unreadable,
}

#[derive(Deserialize)]
struct RawEnvironment {
    #[serde(default)]
    deployment_branch_policy: Option<RawBranchPolicyFlags>,
}

#[derive(Deserialize)]
struct RawBranchPolicyFlags {
    #[serde(default)]
    protected_branches: bool,
    #[serde(default)]
    custom_branch_policies: bool,
}

#[derive(Deserialize)]
struct RawBranchPoliciesPage {
    #[serde(default)]
    branch_policies: Vec<RawBranchPolicy>,
}

#[derive(Deserialize)]
struct RawBranchPolicy {
    id: u64,
    name: String,
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

/// Reads whether `environment` exists on `owner/repo` and restricts deployments strictly to
/// `default_branch`.
pub async fn read_environment(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    environment: &str,
    default_branch: &str,
) -> EnvironmentState {
    let env_path = format!("/repos/{owner}/{repo}/environments/{environment}");
    let env: RawEnvironment = match client.get_json(&env_path).await {
        Ok(env) => env,
        Err(err) if err.status() == Some(404) => return EnvironmentState::Missing,
        Err(_) => return EnvironmentState::Unreadable,
    };
    let Some(flags) = env.deployment_branch_policy else {
        return EnvironmentState::Unrestricted {
            current: "all branches".to_owned(),
        };
    };
    if flags.protected_branches || !flags.custom_branch_policies {
        let current = if flags.protected_branches {
            "protected branches".to_owned()
        } else {
            "all branches".to_owned()
        };
        return EnvironmentState::Unrestricted { current };
    }
    let policies_path = format!("{env_path}/deployment-branch-policies");
    let page: RawBranchPoliciesPage = match client.get_json(&policies_path).await {
        Ok(page) => page,
        Err(_) => return EnvironmentState::Unreadable,
    };
    let matches_default_only = page.branch_policies.len() == 1
        && page.branch_policies[0].name == default_branch
        && page.branch_policies[0]
            .kind
            .as_deref()
            .is_none_or(|kind| kind == "branch");
    if matches_default_only {
        EnvironmentState::DefaultBranchOnly
    } else if page.branch_policies.is_empty() {
        EnvironmentState::Unrestricted {
            current: "custom policy with no branches".to_owned(),
        }
    } else {
        let names: Vec<String> = page
            .branch_policies
            .into_iter()
            .map(|policy| policy.name)
            .collect();
        EnvironmentState::Unrestricted {
            current: format!("branches/tags: {}", names.join(", ")),
        }
    }
}

/// Creates or updates `environment` on `owner/repo` and sets its deployment branch policy so it
/// deploys strictly from `default_branch` only.
pub async fn ensure_default_branch_environment(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    environment: &str,
    default_branch: &str,
) -> Result<(), GitHubError> {
    let env_path = format!("/repos/{owner}/{repo}/environments/{environment}");
    let body = serde_json::json!({
        "deployment_branch_policy": {
            "protected_branches": false,
            "custom_branch_policies": true
        }
    })
    .to_string();
    client.request(Method::Put, &env_path, Some(body)).await?;

    let policies_path = format!("{env_path}/deployment-branch-policies");
    let existing = match client
        .get_json::<RawBranchPoliciesPage>(&policies_path)
        .await
    {
        Ok(page) => page.branch_policies,
        Err(err) if err.status() == Some(404) => Vec::new(),
        Err(err) => return Err(err),
    };

    let mut has_default = false;
    for policy in existing {
        let is_default_branch = policy.name == default_branch
            && policy.kind.as_deref().is_none_or(|kind| kind == "branch");
        if is_default_branch && !has_default {
            has_default = true;
        } else {
            client
                .request(
                    Method::Delete,
                    &format!("{policies_path}/{}", policy.id),
                    None,
                )
                .await?;
        }
    }

    if !has_default {
        let create_body = serde_json::json!({
            "name": default_branch,
            "type": "branch"
        })
        .to_string();
        client
            .request(Method::Post, &policies_path, Some(create_body))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::http::{BoxFuture, ZeroJitter, block_on};

    #[derive(Debug)]
    struct QueueTransport {
        responses: Mutex<Vec<Result<HttpResponse, TransportError>>>,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl QueueTransport {
        fn new(responses: Vec<Result<HttpResponse, TransportError>>) -> Self {
            Self {
                responses: Mutex::new(responses),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl HttpTransport for QueueTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            self.seen.lock().unwrap().push(request);
            Box::pin(async move {
                let mut guard = self.responses.lock().unwrap();
                if guard.is_empty() {
                    Err(TransportError::ReplayMismatch {
                        message: "exhausted".to_owned(),
                    })
                } else {
                    guard.remove(0)
                }
            })
        }
    }

    #[derive(Debug, Default)]
    struct SleepRecorder(Mutex<Vec<Duration>>);

    impl Sleeper for SleepRecorder {
        fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
            self.0.lock().unwrap().push(duration);
            Box::pin(async {})
        }
    }

    #[derive(Debug)]
    struct FixedClock(SystemTime);

    impl Clock for FixedClock {
        fn now(&self) -> SystemTime {
            self.0
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_ascii_lowercase(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn retries_5xx_with_exponential_backoff_and_tracks_rate_limits() {
        let transport = Arc::new(QueueTransport::new(vec![
            Ok(HttpResponse {
                status: 502,
                headers: BTreeMap::new(),
                body: r#"{"message":"bad gateway"}"#.to_owned(),
            }),
            Ok(HttpResponse {
                status: 503,
                headers: BTreeMap::new(),
                body: r#"{"message":"unavailable"}"#.to_owned(),
            }),
            Ok(HttpResponse {
                status: 200,
                headers: headers(&[
                    ("x-ratelimit-limit", "5000"),
                    ("x-ratelimit-remaining", "4998"),
                    ("x-ratelimit-reset", "1800003600"),
                    ("x-ratelimit-used", "2"),
                    ("x-oauth-scopes", "repo, read:org"),
                ]),
                body: r#"{"id":1,"login":"octocat","name":"The Octocat"}"#.to_owned(),
            }),
        ]));
        let sleeper = Arc::new(SleepRecorder::default());
        let client = GitHubClient::with_transport(SecretString::new("tok_test"), transport)
            .with_sleeper(sleeper.clone())
            .with_jitter(Arc::new(ZeroJitter));

        let user = block_on(client.authenticated_user()).unwrap().unwrap();
        assert_eq!(user.login, "octocat");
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
            *sleeper.0.lock().unwrap(),
            vec![Duration::from_millis(500), Duration::from_millis(1000)]
        );
    }

    #[test]
    fn honors_retry_after_on_429_and_does_not_retry_permission_403() {
        let transport = Arc::new(QueueTransport::new(vec![
            Ok(HttpResponse {
                status: 429,
                headers: headers(&[("retry-after", "3")]),
                body: r#"{"message":"rate limit exceeded"}"#.to_owned(),
            }),
            Ok(HttpResponse {
                status: 403,
                headers: headers(&[("x-ratelimit-remaining", "4990")]),
                body: r#"{"message":"Resource not accessible by integration"}"#.to_owned(),
            }),
        ]));
        let sleeper = Arc::new(SleepRecorder::default());
        let client = GitHubClient::with_transport(SecretString::new("tok_test"), transport)
            .with_sleeper(sleeper.clone())
            .with_jitter(Arc::new(ZeroJitter));

        let err = block_on(client.repository("liatrio-labs", "fact"))
            .unwrap()
            .unwrap_err();
        assert!(err.is_auth_or_permission());
        assert_eq!(err.status(), Some(403));
        assert_eq!(client.stats().calls, 2);
        assert_eq!(client.stats().retries, 1);
        assert_eq!(*sleeper.0.lock().unwrap(), vec![Duration::from_secs(3)]);
    }

    #[test]
    fn fails_without_retrying_when_retry_after_exceeds_the_wait_cap() {
        let transport = Arc::new(QueueTransport::new(vec![Ok(HttpResponse {
            status: 429,
            headers: headers(&[("retry-after", "3600")]),
            body: r#"{"message":"secondary rate limit"}"#.to_owned(),
        })]));
        let sleeper = Arc::new(SleepRecorder::default());
        let client = GitHubClient::with_transport(SecretString::new("tok_test"), transport)
            .with_sleeper(sleeper.clone())
            .with_jitter(Arc::new(ZeroJitter));

        let err = block_on(client.authenticated_user()).unwrap().unwrap_err();
        assert!(matches!(err, GitHubError::RateLimited { retries: 0, .. }));
        assert_eq!(client.stats().calls, 1);
        assert!(sleeper.0.lock().unwrap().is_empty());
    }

    #[test]
    fn redacts_tokens_in_error_bodies_and_trace_output() {
        let leaked_token = format!("{}{}", "ghp_", "0123456789abcdef0123456789");
        let transport = Arc::new(QueueTransport::new(vec![Ok(HttpResponse {
            status: 401,
            headers: BTreeMap::new(),
            body: format!(r#"{{"message":"bad token {leaked_token}"}}"#),
        })]));
        let traces = Arc::new(Mutex::new(Vec::<String>::new()));
        let traces_clone = traces.clone();
        let client = GitHubClient::with_transport(SecretString::new(&leaked_token), transport)
            .with_trace(Arc::new(move |line| {
                traces_clone.lock().unwrap().push(line.to_owned());
            }));

        let err = block_on(client.authenticated_user()).unwrap().unwrap_err();
        let rendered = format!("{err} {}", err.to_diagnostic().summary());
        assert!(!rendered.contains("0123456789abcdef"), "{rendered}");
        for note in err.to_diagnostic().notes() {
            assert!(!note.contains("0123456789abcdef"), "{note}");
        }
        let logged = traces.lock().unwrap().join("\n");
        assert!(!logged.contains("0123456789abcdef"), "{logged}");
        assert!(logged.contains("HTTP GET /user -> 401"), "{logged}");
    }

    #[test]
    fn parses_retry_after_http_dates() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_225_400); // 2026-12-02T15:30:00Z? check exact:
        // Verify exact conversion via known epoch 1970-01-01T00:00:10Z -> 10s!
        let epoch_now = SystemTime::UNIX_EPOCH;
        let parsed = parse_retry_after("Thu, 01 Jan 1970 00:00:10 GMT", epoch_now).unwrap();
        assert_eq!(parsed, Duration::from_secs(10));

        // 2026-12-02 15:30:00 GMT -> days = 20789 * 86400 + 15*3600 + 30*60
        let dec2 = parse_retry_after("Wed, 02 Dec 2026 15:30:15 GMT", now);
        assert!(dec2.is_some());
        assert_eq!(
            parse_retry_after(
                "Wed, 02 Dec 2026 15:30:05 GMT",
                UNIX_EPOCH + Duration::from_secs(1_796_225_400)
            ),
            Some(Duration::from_secs(5))
        );
    }

    #[test]
    fn exhausted_rate_limit_429_returns_mw0705_with_rate_limit_details() {
        let transport = Arc::new(QueueTransport::new(vec![
            Ok(HttpResponse {
                status: 429,
                headers: headers(&[
                    ("x-ratelimit-limit", "60"),
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", "1800000100"),
                ]),
                body: r#"{"message":"API rate limit exceeded"}"#.to_owned(),
            }),
            Ok(HttpResponse {
                status: 429,
                headers: headers(&[
                    ("x-ratelimit-limit", "60"),
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", "1800000100"),
                ]),
                body: r#"{"message":"API rate limit exceeded"}"#.to_owned(),
            }),
        ]));
        let clock = Arc::new(FixedClock(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        ));
        let sleeper = Arc::new(SleepRecorder::default());
        let client = GitHubClient::with_transport(SecretString::new("tok_test"), transport)
            .with_clock(clock)
            .with_sleeper(sleeper)
            .with_jitter(Arc::new(ZeroJitter))
            .with_retry_policy(RetryPolicy {
                max_retries: 1,
                ..RetryPolicy::default()
            });

        let err = block_on(client.authenticated_user()).unwrap().unwrap_err();
        let diag = err.to_diagnostic();
        assert_eq!(diag.code().id, "MW0705");
        assert!(
            diag.notes().iter().any(|n| n.contains("0/60 remaining")),
            "{:?}",
            diag.notes()
        );
    }

    #[test]
    fn read_file_with_commit_decodes_base64_and_returns_commit_sha() {
        let encoded = STANDARD.encode("---\nversion: 1\nname: acme-baseline\n---\n");
        let transport = Arc::new(QueueTransport::new(vec![
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::json!({
                    "type": "file",
                    "sha": "blob123",
                    "encoding": "base64",
                    "content": encoded
                })
                .to_string(),
            }),
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::json!([{ "sha": "3f2a91c0d4e5b6a7980123456789abcdef012345" }])
                    .to_string(),
            }),
        ]));
        let seen = Arc::clone(&transport);
        let client = GitHubClient::with_transport(SecretString::new("tok_test"), transport);
        let file = block_on(client.read_file_with_commit(
            "acme",
            ".github",
            "fact/policy.md",
            Some("v1.0"),
        ))
        .unwrap()
        .unwrap()
        .expect("file exists");
        assert_eq!(file.text, "---\nversion: 1\nname: acme-baseline\n---\n");
        assert_eq!(file.commit, "3f2a91c0d4e5b6a7980123456789abcdef012345");
        let requests = seen.seen.lock().unwrap();
        assert_eq!(
            requests[0].url,
            "https://api.github.com/repos/acme/.github/contents/fact/policy.md?ref=v1.0"
        );
        assert_eq!(
            requests[1].url,
            "https://api.github.com/repos/acme/.github/commits?path=fact%2Fpolicy.md&per_page=1&sha=v1.0"
        );
    }

    #[test]
    fn read_file_with_commit_returns_none_on_404() {
        let transport = Arc::new(QueueTransport::new(vec![Ok(HttpResponse {
            status: 404,
            headers: BTreeMap::new(),
            body: r#"{"message":"Not Found"}"#.to_owned(),
        })]));
        let client = GitHubClient::with_transport(SecretString::new("tok_test"), transport);
        let found =
            block_on(client.read_file_with_commit("acme", ".github", "fact/policy.md", None))
                .unwrap()
                .unwrap();
        assert_eq!(found, None);
    }
}
