//! Native Cursor / Grok Build PKCE browser-poll authentication, token exchange/refresh,
//! and secure local credential storage.
//!
//! Resolution order:
//! 1. `CURSOR_API_KEY` environment variable (raw `key_`/`crsr_` API keys are exchanged via
//!    `POST /auth/exchange_user_api_key`; session bearer tokens are used directly).
//! 2. Cached credentials in the user's local config directory (`cursor-auth.json`, mode `0600` on
//!    Unix, never inside a git repository). Expired JWT access tokens are refreshed automatically
//!    using `refreshToken` via `POST /auth/exchange_user_api_key`.

use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fact_diag::{Diagnostic, Location, codes};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::auth::EnvLookup;
use crate::http::{Clock, HttpRequest, HttpTransport, Method, Sleeper};
use crate::secret::{SecretString, scrub_secrets};

/// Default Cursor web base URL for interactive PKCE login.
pub const DEFAULT_CURSOR_WEB_URL: &str = "https://cursor.com";

/// Default Cursor API base URL for PKCE polling, token exchange, and `AutomationsService`.
pub const DEFAULT_CURSOR_API_URL: &str = "https://api2.cursor.sh";

/// Environment variable providing a non-interactive Cursor API key or bearer token.
pub const CURSOR_API_KEY_ENV: &str = "CURSOR_API_KEY";

/// Environment variable suppressing automatic browser launch during login.
pub const NO_OPEN_BROWSER_ENV: &str = "NO_OPEN_BROWSER";

/// Environment variable overriding the local config directory where credentials are cached.
pub const FACT_CONFIG_DIR_ENV: &str = "FACT_CONFIG_DIR";

/// Environment variable overriding [`DEFAULT_CURSOR_API_URL`].
pub const CURSOR_API_URL_ENV: &str = "FACT_CURSOR_API_URL";

/// Default interval between `/auth/poll` requests.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Default timeout for interactive PKCE browser-poll login.
pub const DEFAULT_POLL_TIMEOUT: Duration = Duration::from_secs(300);

/// Leeway subtracted from JWT `exp` when deciding whether to refresh a cached access token.
pub const TOKEN_REFRESH_LEEWAY: Duration = Duration::from_secs(60);

const CREDENTIALS_FILE_NAME: &str = "cursor-auth.json";
const LOGIN_DEEP_CONTROL_PATH: &str = "/loginDeepControl";
const AUTH_POLL_PATH: &str = "/auth/poll";
const EXCHANGE_API_KEY_PATH: &str = "/auth/exchange_user_api_key";

/// Where a resolved Cursor credential came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorTokenSource {
    /// `CURSOR_API_KEY` environment variable.
    EnvApiKey,
    /// Local config directory credential file written by `fact login`.
    ConfigFile,
    /// Interactive PKCE browser-poll login just completed.
    InteractiveLogin,
}

impl CursorTokenSource {
    /// Human-readable label for display.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EnvApiKey => "CURSOR_API_KEY",
            Self::ConfigFile => "local config (fact login)",
            Self::InteractiveLogin => "interactive login",
        }
    }

    /// Machine-readable identifier for JSON output.
    #[must_use]
    pub const fn json_name(self) -> &'static str {
        match self {
            Self::EnvApiKey => "cursor_api_key",
            Self::ConfigFile => "config_file",
            Self::InteractiveLogin => "interactive_login",
        }
    }
}

/// A PKCE challenge/verifier pair and UUID v4 for one browser-poll login session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkceChallenge {
    /// Random base64url verifier kept local and sent only on `/auth/poll`.
    pub verifier: SecretString,
    /// Base64url-encoded SHA-256 of `verifier`, sent in the browser login URL.
    pub challenge: String,
    /// Random UUID v4 identifying this login session.
    pub uuid: String,
}

impl PkceChallenge {
    /// Generate a fresh PKCE challenge using OS cryptographic randomness.
    ///
    /// # Errors
    ///
    /// Returns [`CursorAuthError::Failed`] if the OS random source fails.
    pub fn generate() -> Result<Self, CursorAuthError> {
        let mut verifier_bytes = [0_u8; 32];
        getrandom::fill(&mut verifier_bytes)
            .map_err(|err| CursorAuthError::Failed(format!("random bytes unavailable: {err}")))?;
        let mut uuid_bytes = [0_u8; 16];
        getrandom::fill(&mut uuid_bytes)
            .map_err(|err| CursorAuthError::Failed(format!("random bytes unavailable: {err}")))?;
        Ok(Self::from_entropy(&verifier_bytes, uuid_bytes))
    }

    /// Construct a deterministic [`PkceChallenge`] from raw entropy (for unit tests).
    #[must_use]
    pub fn from_entropy(verifier_bytes: &[u8], mut uuid_bytes: [u8; 16]) -> Self {
        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let challenge = pkce_challenge_for(&verifier);
        // Set UUID version 4 and RFC 4122 variant bits.
        uuid_bytes[6] = (uuid_bytes[6] & 0x0f) | 0x40;
        uuid_bytes[8] = (uuid_bytes[8] & 0x3f) | 0x80;
        let uuid = format_uuid(uuid_bytes);
        Self {
            verifier: SecretString::new(verifier),
            challenge,
            uuid,
        }
    }

    /// Build the browser login URL for this challenge.
    #[must_use]
    pub fn login_url(&self, web_base_url: &str) -> String {
        let base = web_base_url.trim_end_matches('/');
        format!(
            "{base}{LOGIN_DEEP_CONTROL_PATH}?challenge={}&uuid={}&mode=login&redirectTarget=cli",
            self.challenge, self.uuid
        )
    }
}

/// Compute the S256 PKCE challenge (base64url-encoded SHA-256 without padding) for `verifier`.
#[must_use]
pub fn pkce_challenge_for(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn format_uuid(bytes: [u8; 16]) -> String {
    let mut hex = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            hex.push('-');
        }
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Stored Cursor session credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorCredentials {
    /// Bearer access token used for `AutomationsService` RPCs.
    pub access_token: SecretString,
    /// Optional refresh token used to mint a fresh access token via `/auth/exchange_user_api_key`.
    pub refresh_token: Option<SecretString>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCredentialsJson {
    access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenResponseJson {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

/// A resolved Cursor bearer token paired with its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCursorToken {
    /// Bearer token ready for `Authorization: Bearer <token>`.
    pub access_token: SecretString,
    /// Where the token came from.
    pub source: CursorTokenSource,
}

/// Failures from Cursor PKCE authentication, token refresh, or local credential storage.
#[derive(Debug, Error)]
pub enum CursorAuthError {
    /// No Cursor credentials found in environment or local config.
    #[error("no Cursor credentials found")]
    Missing,
    /// The user or server rejected the browser login request (`HTTP 403`).
    #[error("Cursor sign-in was rejected")]
    Rejected,
    /// The PKCE login poll timed out before browser approval completed.
    #[error("Cursor sign-in timed out")]
    TimedOut,
    /// Token exchange or refresh via `/auth/exchange_user_api_key` failed.
    #[error("Cursor token exchange failed: {0}")]
    ExchangeFailed(String),
    /// Reading or writing the local credential file failed.
    #[error("Cursor credential storage failed: {0}")]
    Storage(String),
    /// Transport, protocol, or unexpected server failure during login.
    #[error("Cursor sign-in failed: {0}")]
    Failed(String),
}

impl CursorAuthError {
    /// Convert this error into a redacted [`Diagnostic`].
    #[must_use]
    pub fn to_diagnostic(&self) -> Diagnostic {
        match self {
            Self::Missing => Diagnostic::new(&codes::MW0701, "no Cursor credentials found")
                .note("checked CURSOR_API_KEY and local config (`fact login`)")
                .help("run `fact login`, or set `CURSOR_API_KEY` in your environment"),
            Self::Rejected => Diagnostic::new(&codes::MW0703, "Cursor sign-in was rejected")
                .at(Location::Remote {
                    resource: "cursor".to_owned(),
                    request: format!("GET {AUTH_POLL_PATH}"),
                })
                .help("run `fact login` again and approve the sign-in request in your browser"),
            Self::TimedOut => Diagnostic::new(
                &codes::MW0703,
                "Cursor sign-in timed out before browser approval completed",
            )
            .at(Location::Remote {
                resource: "cursor".to_owned(),
                request: format!("GET {AUTH_POLL_PATH}"),
            })
            .help("run `fact login` again and complete sign-in within 5 minutes"),
            Self::ExchangeFailed(detail) => {
                Diagnostic::new(&codes::MW0702, "Cursor token exchange failed")
                    .at(Location::Remote {
                        resource: "cursor".to_owned(),
                        request: format!("POST {EXCHANGE_API_KEY_PATH}"),
                    })
                    .note(fact_diag::redact(&scrub_secrets(detail)))
                    .help("run `fact login` to sign in again, or check `CURSOR_API_KEY`")
            }
            Self::Storage(detail) => {
                Diagnostic::new(&codes::MW0704, "cannot read or write Cursor credentials")
                    .note(fact_diag::redact(&scrub_secrets(detail)))
                    .help("check permissions on your config directory, or set `CURSOR_API_KEY`")
            }
            Self::Failed(detail) => Diagnostic::new(&codes::MW0703, "Cursor sign-in failed")
                .note(fact_diag::redact(&scrub_secrets(detail)))
                .help("check network access and run `fact login` again, or set `CURSOR_API_KEY`"),
        }
    }
}

/// Credential storage boundary for Cursor credentials (local config file in production, in-memory in tests).
pub trait CursorCredentialStore: Send + Sync + fmt::Debug {
    /// Load cached credentials, or `Ok(None)` if none are stored.
    fn load(&self) -> Result<Option<CursorCredentials>, CursorAuthError>;
    /// Persist credentials securely.
    fn save(&self, credentials: &CursorCredentials) -> Result<(), CursorAuthError>;
    /// Delete stored credentials. Returns `Ok(true)` if credentials existed, `Ok(false)` otherwise.
    fn delete(&self) -> Result<bool, CursorAuthError>;
    /// Human-readable path or location description for status output.
    fn location(&self) -> String;
}

/// Local config file credential store (`0600` on Unix, never inside the git repository).
#[derive(Debug, Clone)]
pub struct FileCredentialStore {
    path: PathBuf,
}

impl FileCredentialStore {
    /// Create a store backed by an explicit file path.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Resolve the default platform/XDG credential file path from `env`.
    ///
    /// Order:
    /// 1. `$FACT_CONFIG_DIR/cursor-auth.json`
    /// 2. `$XDG_CONFIG_HOME/fact/cursor-auth.json`
    /// 3. Platform default (`$HOME/Library/Application Support/fact/cursor-auth.json` on macOS,
    ///    `%APPDATA%\fact\cursor-auth.json` on Windows, `$HOME/.config/fact/cursor-auth.json` on Unix).
    #[must_use]
    pub fn default_path(env: &dyn EnvLookup) -> Option<PathBuf> {
        if let Some(dir) = non_empty_str(env, FACT_CONFIG_DIR_ENV) {
            return Some(PathBuf::from(dir).join(CREDENTIALS_FILE_NAME));
        }
        if let Some(xdg) = non_empty_str(env, "XDG_CONFIG_HOME") {
            return Some(PathBuf::from(xdg).join("fact").join(CREDENTIALS_FILE_NAME));
        }
        #[cfg(target_os = "macos")]
        {
            non_empty_str(env, "HOME").map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("fact")
                    .join(CREDENTIALS_FILE_NAME)
            })
        }
        #[cfg(target_os = "windows")]
        {
            non_empty_str(env, "APPDATA").map(|appdata| {
                PathBuf::from(appdata)
                    .join("fact")
                    .join(CREDENTIALS_FILE_NAME)
            })
        }
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            non_empty_str(env, "HOME").map(|home| {
                PathBuf::from(home)
                    .join(".config")
                    .join("fact")
                    .join(CREDENTIALS_FILE_NAME)
            })
        }
    }

    /// Create a store at the default platform/XDG path resolved from `env`.
    ///
    /// # Errors
    ///
    /// Returns [`CursorAuthError::Storage`] when no home or config directory is set in `env`.
    pub fn from_env(env: &dyn EnvLookup) -> Result<Self, CursorAuthError> {
        Self::default_path(env).map(Self::new).ok_or_else(|| {
            CursorAuthError::Storage(
                "cannot determine config directory (HOME / XDG_CONFIG_HOME not set)".to_owned(),
            )
        })
    }

    /// Path to the credential file on disk.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl CursorCredentialStore for FileCredentialStore {
    fn load(&self) -> Result<Option<CursorCredentials>, CursorAuthError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(CursorAuthError::Storage(format!(
                    "failed to read {}: {err}",
                    self.path.display()
                )));
            }
        };
        let parsed: StoredCredentialsJson = serde_json::from_str(&text).map_err(|err| {
            CursorAuthError::Storage(format!(
                "invalid credentials JSON in {}: {err}",
                self.path.display()
            ))
        })?;
        let access = parsed.access_token.trim().to_owned();
        if access.is_empty() {
            return Ok(None);
        }
        let refresh = parsed
            .refresh_token
            .map(|token| token.trim().to_owned())
            .filter(|token| !token.is_empty())
            .map(SecretString::new);
        Ok(Some(CursorCredentials {
            access_token: SecretString::new(access),
            refresh_token: refresh,
        }))
    }

    fn save(&self, credentials: &CursorCredentials) -> Result<(), CursorAuthError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                CursorAuthError::Storage(format!(
                    "failed to create config directory {}: {err}",
                    parent.display()
                ))
            })?;
            set_dir_permissions(parent)?;
        }
        let payload = StoredCredentialsJson {
            access_token: credentials.access_token.expose().to_owned(),
            refresh_token: credentials
                .refresh_token
                .as_ref()
                .map(|token| token.expose().to_owned()),
        };
        let encoded = serde_json::to_string_pretty(&payload).map_err(|err| {
            CursorAuthError::Storage(format!("failed to encode credentials: {err}"))
        })?;
        write_secret_file(&self.path, &format!("{encoded}\n"))
    }

    fn delete(&self) -> Result<bool, CursorAuthError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(CursorAuthError::Storage(format!(
                "failed to remove {}: {err}",
                self.path.display()
            ))),
        }
    }

    fn location(&self) -> String {
        self.path.display().to_string()
    }
}

#[cfg(unix)]
fn set_dir_permissions(dir: &Path) -> Result<(), CursorAuthError> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
        CursorAuthError::Storage(format!(
            "failed to set permissions on {}: {err}",
            dir.display()
        ))
    })
}

#[cfg(not(unix))]
fn set_dir_permissions(_dir: &Path) -> Result<(), CursorAuthError> {
    Ok(())
}

#[cfg(unix)]
fn write_secret_file(path: &Path, content: &str) -> Result<(), CursorAuthError> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let tmp_path = path.with_extension("json.tmp");
    let mut file = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|err| {
            CursorAuthError::Storage(format!("failed to create {}: {err}", tmp_path.display()))
        })?;
    // Ensure mode 0600 even if the temp file already existed with wider permissions.
    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)).map_err(|err| {
        CursorAuthError::Storage(format!(
            "failed to set 0600 permissions on {}: {err}",
            tmp_path.display()
        ))
    })?;
    file.write_all(content.as_bytes()).map_err(|err| {
        CursorAuthError::Storage(format!("failed to write {}: {err}", tmp_path.display()))
    })?;
    drop(file);
    fs::rename(&tmp_path, path).map_err(|err| {
        CursorAuthError::Storage(format!("failed to save {}: {err}", path.display()))
    })
}

#[cfg(not(unix))]
fn write_secret_file(path: &Path, content: &str) -> Result<(), CursorAuthError> {
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, content).map_err(|err| {
        CursorAuthError::Storage(format!("failed to write {}: {err}", tmp_path.display()))
    })?;
    fs::rename(&tmp_path, path).map_err(|err| {
        CursorAuthError::Storage(format!("failed to save {}: {err}", path.display()))
    })
}

/// In-memory credential store for deterministic unit and integration tests.
#[derive(Debug, Default)]
pub struct MemoryCredentialStore {
    stored: Mutex<Option<CursorCredentials>>,
}

impl MemoryCredentialStore {
    /// Create a store pre-populated with `credentials`.
    #[must_use]
    pub fn with_credentials(credentials: CursorCredentials) -> Self {
        Self {
            stored: Mutex::new(Some(credentials)),
        }
    }
}

impl CursorCredentialStore for MemoryCredentialStore {
    fn load(&self) -> Result<Option<CursorCredentials>, CursorAuthError> {
        let guard = self
            .stored
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.clone())
    }

    fn save(&self, credentials: &CursorCredentials) -> Result<(), CursorAuthError> {
        let mut guard = self
            .stored
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(credentials.clone());
        Ok(())
    }

    fn delete(&self) -> Result<bool, CursorAuthError> {
        let mut guard = self
            .stored
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.take().is_some())
    }

    fn location(&self) -> String {
        "in-memory store".to_owned()
    }
}

/// Returns `true` when `token` looks like a raw Cursor user API key (`key_` or `crsr_` prefix)
/// that must be exchanged via `/auth/exchange_user_api_key` before calling `AutomationsService`.
#[must_use]
pub fn is_api_key(token: &str) -> bool {
    let trimmed = token.trim();
    trimmed.starts_with("key_") || trimmed.starts_with("crsr_")
}

/// Returns `true` when `token` is a JWT whose `exp` claim is within `leeway` of `now` (or in the past).
///
/// Non-JWT tokens or JWTs without a numeric `exp` claim return `false`.
#[must_use]
pub fn jwt_is_expired(token: &str, now: SystemTime, leeway: Duration) -> bool {
    let mut parts = token.trim().split('.');
    let (Some(_header), Some(payload), Some(_sig), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let Ok(decoded) = URL_SAFE_NO_PAD.decode(payload) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&decoded) else {
        return false;
    };
    let Some(exp) = value.get("exp").and_then(serde_json::Value::as_u64) else {
        return false;
    };
    let expires_at = UNIX_EPOCH + Duration::from_secs(exp);
    now.checked_add(leeway)
        .is_none_or(|check| check >= expires_at)
}

/// Whether `fact login` should attempt to open a browser window automatically.
#[must_use]
pub fn should_open_browser(no_browser_flag: bool, env: &dyn EnvLookup) -> bool {
    if no_browser_flag {
        return false;
    }
    !env.var(NO_OPEN_BROWSER_ENV).is_some_and(|val| {
        matches!(
            val.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    })
}

/// Resolve the Cursor API base URL (`FACT_CURSOR_API_URL` override or [`DEFAULT_CURSOR_API_URL`]).
#[must_use]
pub fn cursor_api_base_url(env: &dyn EnvLookup) -> String {
    non_empty_str(env, CURSOR_API_URL_ENV).unwrap_or_else(|| DEFAULT_CURSOR_API_URL.to_owned())
}

/// Poll `GET /auth/poll?uuid=<uuid>&verifier=<verifier>` until approved (`200`), rejected (`403`),
/// or `timeout` elapses. `404` means pending and retries every `poll_interval`.
pub async fn poll_login(
    transport: &dyn HttpTransport,
    clock: &dyn Clock,
    sleeper: &dyn Sleeper,
    api_base_url: &str,
    pkce: &PkceChallenge,
    poll_interval: Duration,
    timeout: Duration,
) -> Result<CursorCredentials, CursorAuthError> {
    let url = format!(
        "{}{AUTH_POLL_PATH}?uuid={}&verifier={}",
        api_base_url.trim_end_matches('/'),
        pkce.uuid,
        pkce.verifier.expose()
    );
    let started_at = clock.now();
    let mut accumulated_sleep = Duration::ZERO;

    loop {
        let request = HttpRequest::new(Method::Get, url.clone())
            .header("Accept", "application/json")
            .header("User-Agent", format!("fact/{}", env!("CARGO_PKG_VERSION")));
        let response = transport
            .send(request)
            .await
            .map_err(|err| CursorAuthError::Failed(scrub_secrets(&err.to_string())))?;

        match response.status {
            200 => {
                let parsed: TokenResponseJson =
                    serde_json::from_str(&response.body).map_err(|err| {
                        CursorAuthError::Failed(format!("invalid auth poll JSON: {err}"))
                    })?;
                let access = parsed
                    .access_token
                    .map(|token| token.trim().to_owned())
                    .filter(|token| !token.is_empty())
                    .ok_or_else(|| {
                        CursorAuthError::Failed(
                            "auth poll response did not contain an accessToken".to_owned(),
                        )
                    })?;
                let refresh = parsed
                    .refresh_token
                    .map(|token| token.trim().to_owned())
                    .filter(|token| !token.is_empty())
                    .map(SecretString::new);
                return Ok(CursorCredentials {
                    access_token: SecretString::new(access),
                    refresh_token: refresh,
                });
            }
            404 => {
                let elapsed_wall = clock
                    .now()
                    .duration_since(started_at)
                    .unwrap_or(Duration::ZERO);
                if elapsed_wall >= timeout || accumulated_sleep >= timeout {
                    return Err(CursorAuthError::TimedOut);
                }
                sleeper.sleep(poll_interval).await;
                accumulated_sleep = accumulated_sleep.saturating_add(poll_interval);
            }
            403 => return Err(CursorAuthError::Rejected),
            status => {
                return Err(CursorAuthError::Failed(format!(
                    "HTTP {status}: {}",
                    summarize_error(&response.body)
                )));
            }
        }
    }
}

/// Exchange a Cursor user API key or refresh token for a fresh session token via
/// `POST /auth/exchange_user_api_key`.
pub async fn exchange_token(
    transport: &dyn HttpTransport,
    api_base_url: &str,
    token: &SecretString,
) -> Result<CursorCredentials, CursorAuthError> {
    let url = format!(
        "{}{EXCHANGE_API_KEY_PATH}",
        api_base_url.trim_end_matches('/')
    );
    let mut request = HttpRequest::new(Method::Post, url)
        .header("Authorization", format!("Bearer {}", token.expose().trim()))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", format!("fact/{}", env!("CARGO_PKG_VERSION")));
    request.body = Some("{}".to_owned());

    let response = transport
        .send(request)
        .await
        .map_err(|err| CursorAuthError::ExchangeFailed(scrub_secrets(&err.to_string())))?;

    if !(200..300).contains(&response.status) {
        return Err(CursorAuthError::ExchangeFailed(format!(
            "HTTP {}: {}",
            response.status,
            summarize_error(&response.body)
        )));
    }

    let parsed: TokenResponseJson = serde_json::from_str(&response.body).map_err(|err| {
        CursorAuthError::ExchangeFailed(format!("invalid exchange response JSON: {err}"))
    })?;
    let access = parsed
        .access_token
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .ok_or_else(|| {
            CursorAuthError::ExchangeFailed(
                "exchange response did not contain an accessToken".to_owned(),
            )
        })?;
    let refresh = parsed
        .refresh_token
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .map(SecretString::new);

    Ok(CursorCredentials {
        access_token: SecretString::new(access),
        refresh_token: refresh,
    })
}

/// Resolve a usable Cursor bearer token from `CURSOR_API_KEY` or the local credential store,
/// exchanging raw API keys and refreshing expired cached access tokens automatically.
pub async fn resolve_cursor_token(
    env: &dyn EnvLookup,
    store: &dyn CursorCredentialStore,
    transport: &dyn HttpTransport,
    clock: &dyn Clock,
    api_base_url: &str,
) -> Result<ResolvedCursorToken, CursorAuthError> {
    if let Some(raw) = non_empty_str(env, CURSOR_API_KEY_ENV) {
        let secret = SecretString::new(raw);
        let access_token = if is_api_key(secret.expose()) {
            exchange_token(transport, api_base_url, &secret)
                .await?
                .access_token
        } else {
            secret
        };
        return Ok(ResolvedCursorToken {
            access_token,
            source: CursorTokenSource::EnvApiKey,
        });
    }

    if let Some(creds) = store.load()? {
        if !jwt_is_expired(
            creds.access_token.expose(),
            clock.now(),
            TOKEN_REFRESH_LEEWAY,
        ) {
            return Ok(ResolvedCursorToken {
                access_token: creds.access_token,
                source: CursorTokenSource::ConfigFile,
            });
        }
        if let Some(refresh) = &creds.refresh_token {
            let refreshed = exchange_token(transport, api_base_url, refresh).await?;
            let updated = CursorCredentials {
                access_token: refreshed.access_token.clone(),
                refresh_token: refreshed.refresh_token.or(creds.refresh_token),
            };
            // Best-effort save of the refreshed token; fail only if saving fails unexpectedly.
            store.save(&updated)?;
            return Ok(ResolvedCursorToken {
                access_token: updated.access_token,
                source: CursorTokenSource::ConfigFile,
            });
        }
        return Err(CursorAuthError::ExchangeFailed(
            "cached access token is expired and no refresh token is stored".to_owned(),
        ));
    }

    Err(CursorAuthError::Missing)
}

fn non_empty_str(env: &dyn EnvLookup, key: &str) -> Option<String> {
    env.var(key)
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
}

fn summarize_error(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        let message = value
            .get("message")
            .or_else(|| value.get("error"))
            .and_then(serde_json::Value::as_str);
        if let Some(msg) = message {
            return fact_diag::redact(&scrub_secrets(msg));
        }
    }
    let scrubbed = fact_diag::redact(&scrub_secrets(body.trim()));
    let truncated: String = scrubbed.chars().take(200).collect();
    if truncated.is_empty() {
        "empty error response".to_owned()
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::http::{BoxFuture, HttpResponse, TransportError};

    #[derive(Debug, Default)]
    struct MapEnv(BTreeMap<String, String>);

    impl EnvLookup for MapEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    #[derive(Debug)]
    struct RecordingTransport {
        requests: Mutex<Vec<HttpRequest>>,
        responses: Mutex<Vec<HttpResponse>>,
    }

    impl RecordingTransport {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                requests: Mutex::new(Vec::new()),
                responses: Mutex::new(responses),
            }
        }

        fn requests(&self) -> Vec<HttpRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl HttpTransport for RecordingTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            self.requests.lock().unwrap().push(request);
            Box::pin(async move {
                let mut guard = self.responses.lock().unwrap();
                if guard.is_empty() {
                    Err(TransportError::ReplayMismatch {
                        message: "no more scripted responses".to_owned(),
                    })
                } else {
                    Ok(guard.remove(0))
                }
            })
        }
    }

    #[derive(Debug, Default)]
    struct RecordingSleeper(Mutex<Vec<Duration>>);

    impl Sleeper for RecordingSleeper {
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

    fn fake_jwt(exp: u64) -> String {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","typ":"JWT"}"#);
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"sub":"user_1","exp":{exp}}}"#));
        format!("{header}.{payload}.signature")
    }

    #[test]
    fn pkce_generation_produces_valid_s256_challenge_uuid_v4_and_login_url() {
        let pkce = PkceChallenge::generate().unwrap();
        assert_ne!(pkce.verifier.expose(), "");
        assert_eq!(pkce.challenge, pkce_challenge_for(pkce.verifier.expose()));
        assert!(!pkce.verifier.expose().contains('='));
        assert!(!pkce.challenge.contains('='));

        // UUID v4 format: 8-4-4-4-12, version nibble '4', variant nibble in [8, 9, a, b].
        let parts: Vec<&str> = pkce.uuid.split('-').collect();
        assert_eq!(parts.len(), 5, "uuid: {}", pkce.uuid);
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[1].len(), 4);
        assert_eq!(parts[2].len(), 4);
        assert!(parts[2].starts_with('4'), "uuid v4: {}", pkce.uuid);
        assert_eq!(parts[3].len(), 4);
        assert!(
            matches!(parts[3].chars().next(), Some('8' | '9' | 'a' | 'b')),
            "uuid variant: {}",
            pkce.uuid
        );
        assert_eq!(parts[4].len(), 12);

        let url = pkce.login_url(DEFAULT_CURSOR_WEB_URL);
        assert_eq!(
            url,
            format!(
                "https://cursor.com/loginDeepControl?challenge={}&uuid={}&mode=login&redirectTarget=cli",
                pkce.challenge, pkce.uuid
            )
        );
    }

    #[test]
    fn poll_login_handles_404_pending_then_200_success() {
        let pkce = PkceChallenge::from_entropy(&[7_u8; 32], [1_u8; 16]);
        let transport = RecordingTransport::new(vec![
            HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: String::new(),
            },
            HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: String::new(),
            },
            HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"{"accessToken":"tok_access_1","refreshToken":"tok_refresh_1"}"#.to_owned(),
            },
        ]);
        let clock = FixedClock(UNIX_EPOCH + Duration::from_secs(1_800_000_000));
        let sleeper = RecordingSleeper::default();

        let creds = crate::http::block_on(poll_login(
            &transport,
            &clock,
            &sleeper,
            DEFAULT_CURSOR_API_URL,
            &pkce,
            Duration::from_secs(2),
            Duration::from_secs(300),
        ))
        .unwrap()
        .unwrap();

        assert_eq!(creds.access_token.expose(), "tok_access_1");
        assert_eq!(
            creds.refresh_token.as_ref().map(SecretString::expose),
            Some("tok_refresh_1")
        );
        assert_eq!(
            *sleeper.0.lock().unwrap(),
            vec![Duration::from_secs(2), Duration::from_secs(2)]
        );
        let reqs = transport.requests();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0].method, Method::Get);
        assert_eq!(
            reqs[0].url,
            format!(
                "https://api2.cursor.sh/auth/poll?uuid={}&verifier={}",
                pkce.uuid,
                pkce.verifier.expose()
            )
        );
    }

    #[test]
    fn poll_login_returns_rejected_on_403() {
        let pkce = PkceChallenge::from_entropy(&[3_u8; 32], [2_u8; 16]);
        let transport = RecordingTransport::new(vec![HttpResponse {
            status: 403,
            headers: BTreeMap::new(),
            body: r#"{"error":"denied"}"#.to_owned(),
        }]);
        let clock = FixedClock(UNIX_EPOCH);
        let sleeper = RecordingSleeper::default();

        let err = crate::http::block_on(poll_login(
            &transport,
            &clock,
            &sleeper,
            DEFAULT_CURSOR_API_URL,
            &pkce,
            Duration::from_secs(2),
            Duration::from_secs(10),
        ))
        .unwrap()
        .unwrap_err();

        assert!(matches!(err, CursorAuthError::Rejected));
        assert_eq!(err.to_diagnostic().code().id, "MW0703");
    }

    #[test]
    fn poll_login_times_out_after_deadline() {
        let pkce = PkceChallenge::from_entropy(&[5_u8; 32], [4_u8; 16]);
        let transport = RecordingTransport::new(vec![
            HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: String::new(),
            },
            HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: String::new(),
            },
            HttpResponse {
                status: 404,
                headers: BTreeMap::new(),
                body: String::new(),
            },
        ]);
        let clock = FixedClock(UNIX_EPOCH);
        let sleeper = RecordingSleeper::default();

        let err = crate::http::block_on(poll_login(
            &transport,
            &clock,
            &sleeper,
            DEFAULT_CURSOR_API_URL,
            &pkce,
            Duration::from_secs(2),
            Duration::from_secs(4),
        ))
        .unwrap()
        .unwrap_err();

        assert!(matches!(err, CursorAuthError::TimedOut));
        assert_eq!(sleeper.0.lock().unwrap().len(), 2);
    }

    #[test]
    fn exchange_token_sends_bearer_header_and_empty_json_object() {
        let transport = RecordingTransport::new(vec![HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: r#"{"accessToken":"sess_123","refreshToken":"ref_456"}"#.to_owned(),
        }]);
        let creds = crate::http::block_on(exchange_token(
            &transport,
            DEFAULT_CURSOR_API_URL,
            &SecretString::new("key_user_secret"),
        ))
        .unwrap()
        .unwrap();

        assert_eq!(creds.access_token.expose(), "sess_123");
        assert_eq!(
            creds.refresh_token.as_ref().map(SecretString::expose),
            Some("ref_456")
        );
        let reqs = transport.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, Method::Post);
        assert_eq!(
            reqs[0].url,
            "https://api2.cursor.sh/auth/exchange_user_api_key"
        );
        assert_eq!(
            reqs[0].headers.get("authorization").map(String::as_str),
            Some("Bearer key_user_secret")
        );
        assert_eq!(
            reqs[0].headers.get("content-type").map(String::as_str),
            Some("application/json")
        );
        assert_eq!(reqs[0].body.as_deref(), Some("{}"));
    }

    #[test]
    fn resolve_prefers_cursor_api_key_and_exchanges_raw_keys() {
        let mut env = MapEnv::default();
        env.0
            .insert(CURSOR_API_KEY_ENV.to_owned(), "key_test_api_key".to_owned());
        let store = MemoryCredentialStore::with_credentials(CursorCredentials {
            access_token: SecretString::new("cached_token"),
            refresh_token: None,
        });
        let transport = RecordingTransport::new(vec![HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: r#"{"accessToken":"exchanged_session_tok"}"#.to_owned(),
        }]);
        let clock = FixedClock(UNIX_EPOCH + Duration::from_secs(1_800_000_000));

        let resolved = crate::http::block_on(resolve_cursor_token(
            &env,
            &store,
            &transport,
            &clock,
            DEFAULT_CURSOR_API_URL,
        ))
        .unwrap()
        .unwrap();

        assert_eq!(resolved.source, CursorTokenSource::EnvApiKey);
        assert_eq!(resolved.access_token.expose(), "exchanged_session_tok");
    }

    #[test]
    fn resolve_refreshes_expired_cached_jwt_and_persists_new_token() {
        let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let expired_jwt = fake_jwt(1_799_999_000);
        let fresh_jwt = fake_jwt(1_800_010_000);

        let env = MapEnv::default();
        let store = MemoryCredentialStore::with_credentials(CursorCredentials {
            access_token: SecretString::new(expired_jwt),
            refresh_token: Some(SecretString::new("ref_old")),
        });
        let transport = RecordingTransport::new(vec![HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: format!(r#"{{"accessToken":"{fresh_jwt}"}}"#),
        }]);
        let clock = FixedClock(now);

        let resolved = crate::http::block_on(resolve_cursor_token(
            &env,
            &store,
            &transport,
            &clock,
            DEFAULT_CURSOR_API_URL,
        ))
        .unwrap()
        .unwrap();

        assert_eq!(resolved.source, CursorTokenSource::ConfigFile);
        assert_eq!(resolved.access_token.expose(), fresh_jwt);
        let saved = store.load().unwrap().unwrap();
        assert_eq!(saved.access_token.expose(), fresh_jwt);
        assert_eq!(
            saved.refresh_token.as_ref().map(SecretString::expose),
            Some("ref_old")
        );
    }

    #[test]
    fn file_store_saves_with_0600_permissions_and_deletes_idempotently() {
        let dir = std::env::temp_dir().join("fact-cursor-auth-store-test");
        fs::remove_dir_all(&dir).ok();
        let path = dir.join("cursor-auth.json");
        let store = FileCredentialStore::new(path.clone());

        assert!(store.load().unwrap().is_none());
        store
            .save(&CursorCredentials {
                access_token: SecretString::new("tok_saved"),
                refresh_token: Some(SecretString::new("ref_saved")),
            })
            .unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.access_token.expose(), "tok_saved");
        assert_eq!(
            loaded.refresh_token.as_ref().map(SecretString::expose),
            Some("ref_saved")
        );

        assert!(store.delete().unwrap());
        assert!(!store.delete().unwrap());
        assert!(store.load().unwrap().is_none());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn browser_launch_respects_flag_and_no_open_browser_env() {
        let mut env = MapEnv::default();
        assert!(should_open_browser(false, &env));
        assert!(!should_open_browser(true, &env));

        env.0.insert(NO_OPEN_BROWSER_ENV.to_owned(), "1".to_owned());
        assert!(!should_open_browser(false, &env));

        env.0.insert(NO_OPEN_BROWSER_ENV.to_owned(), "0".to_owned());
        assert!(should_open_browser(false, &env));
    }
}
