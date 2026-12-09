//! Local GitHub authentication resolution, OS keychain storage, and OAuth device flow.
//!
//! Resolution order (`docs/specs/0006-identity-and-secrets.md`):
//! 1. `GH_TOKEN`
//! 2. `GITHUB_TOKEN`
//! 3. OS keychain (`mw auth login github`)
//! 4. `gh auth token` (optional `gh` CLI)

use std::fmt;
use std::io::ErrorKind;
use std::process::Command;
use std::time::Duration;

use millwright_diag::{Diagnostic, Location, codes};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::http::{Clock, HttpRequest, HttpTransport, Method, Sleeper};
use crate::secret::{SecretString, scrub_secrets};

/// Built-in public OAuth client ID for `mw auth login github` (device flow; no client secret).
/// Can be overridden via [`GITHUB_CLIENT_ID_ENV`].
pub const DEFAULT_GITHUB_CLIENT_ID: &str = "Ov23liMillwright0000";

/// Environment variable overriding [`DEFAULT_GITHUB_CLIENT_ID`].
pub const GITHUB_CLIENT_ID_ENV: &str = "MW_GITHUB_CLIENT_ID";

/// Base URL for GitHub web / OAuth endpoints.
pub const DEFAULT_GITHUB_WEB_URL: &str = "https://github.com";

/// GitHub settings page where a user can revoke an OAuth authorization.
pub const GITHUB_AUTHORIZE_APPS_URL: &str = "https://github.com/settings/applications";

/// Default OAuth scopes requested by `mw auth login github`.
pub const DEFAULT_DEVICE_SCOPES: &[&str] = &["repo", "read:org"];

/// Keychain service name used by `millwright`.
pub const KEYRING_SERVICE: &str = "millwright";

/// Keychain account name for GitHub user credentials.
pub const KEYRING_GITHUB_ACCOUNT: &str = "github";

const DEVICE_CODE_PATH: &str = "/login/device/code";
const ACCESS_TOKEN_PATH: &str = "/login/oauth/access_token";
const DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
const MIN_POLL_INTERVAL_SECS: u64 = 5;
const SLOW_DOWN_STEP_SECS: u64 = 5;

/// Where a resolved GitHub credential came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenSource {
    /// File written by `mw run token` (`MW_TOKEN_FILE`).
    BrokerTokenFile,
    /// `GH_TOKEN` environment variable.
    GhToken,
    /// `GITHUB_TOKEN` environment variable.
    GithubToken,
    /// OS keychain entry written by `mw auth login github`.
    Keychain,
    /// `gh auth token` from an installed GitHub CLI.
    GhCli,
}

impl TokenSource {
    /// Human-readable source label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BrokerTokenFile => "MW_TOKEN_FILE",
            Self::GhToken => "GH_TOKEN",
            Self::GithubToken => "GITHUB_TOKEN",
            Self::Keychain => "OS keychain (mw auth login github)",
            Self::GhCli => "gh auth token",
        }
    }

    /// Machine-readable identifier for JSON output.
    #[must_use]
    pub const fn json_name(self) -> &'static str {
        match self {
            Self::BrokerTokenFile => "broker_token_file",
            Self::GhToken => "gh_token",
            Self::GithubToken => "github_token",
            Self::Keychain => "keychain",
            Self::GhCli => "gh_cli",
        }
    }
}

/// A resolved credential paired with its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedToken {
    /// Credential value (redacted in `Debug` and `Display`).
    pub token: SecretString,
    /// Where the credential was found.
    pub source: TokenSource,
}

/// Environment variable reader boundary.
pub trait EnvLookup: Send + Sync + fmt::Debug {
    /// Read a variable if set.
    fn var(&self, name: &str) -> Option<String>;
}

/// Process environment reader using `std::env::var`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemEnv;

impl EnvLookup for SystemEnv {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// Failure from reading or modifying the OS keychain.
#[derive(Debug, Error)]
pub enum TokenStoreError {
    /// The OS keychain could not be accessed (for example on headless Linux without D-Bus).
    #[error("OS keychain unavailable: {0}")]
    Unavailable(String),
    /// Writing or deleting a keychain entry failed.
    #[error("OS keychain write failed: {0}")]
    WriteFailed(String),
}

/// Credential storage boundary (OS keychain in production, in-memory in tests).
pub trait TokenStore: Send + Sync + fmt::Debug {
    /// Retrieve a stored credential if present.
    fn get(&self, service: &str, account: &str) -> Result<Option<SecretString>, TokenStoreError>;
    /// Store or overwrite a credential.
    fn set(
        &self,
        service: &str,
        account: &str,
        token: &SecretString,
    ) -> Result<(), TokenStoreError>;
    /// Delete a stored credential. Returns `Ok(true)` if an entry existed, `Ok(false)` otherwise.
    fn delete(&self, service: &str, account: &str) -> Result<bool, TokenStoreError>;
}

fn unavailable(err: keyring::Error) -> TokenStoreError {
    let detail = match err {
        keyring::Error::NoDefaultStore => "no OS keychain is available on this system".to_owned(),
        other => scrub_secrets(&other.to_string()),
    };
    TokenStoreError::Unavailable(detail)
}

/// OS keychain store backed by the `keyring` crate.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringTokenStore;

impl TokenStore for KeyringTokenStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<SecretString>, TokenStoreError> {
        let entry = keyring::Entry::new(service, account).map_err(unavailable)?;
        match entry.get_password() {
            Ok(secret) => {
                let trimmed = secret.trim();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(SecretString::new(trimmed)))
                }
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(unavailable(err)),
        }
    }

    fn set(
        &self,
        service: &str,
        account: &str,
        token: &SecretString,
    ) -> Result<(), TokenStoreError> {
        let entry = keyring::Entry::new(service, account).map_err(unavailable)?;
        entry
            .set_password(token.expose())
            .map_err(|err| TokenStoreError::WriteFailed(scrub_secrets(&err.to_string())))
    }

    fn delete(&self, service: &str, account: &str) -> Result<bool, TokenStoreError> {
        delete_entry(keyring::Entry::new(service, account))
    }
}

fn delete_entry(entry: keyring::Result<keyring::Entry>) -> Result<bool, TokenStoreError> {
    let entry = match entry {
        Ok(entry) => entry,
        // Without a keychain, `mw auth login` could not have stored anything.
        Err(keyring::Error::NoDefaultStore) => return Ok(false),
        Err(err) => return Err(unavailable(err)),
    };
    match entry.delete_credential() {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(err) => Err(TokenStoreError::WriteFailed(scrub_secrets(
            &err.to_string(),
        ))),
    }
}

/// Optional GitHub CLI boundary (`gh auth token`).
pub trait GhCli: Send + Sync + fmt::Debug {
    /// Return a token from `gh auth token`, or `Ok(None)` if `gh` is absent or unauthenticated.
    fn auth_token(&self) -> Result<Option<SecretString>, String>;
}

/// Real `gh auth token` invocation. Treats missing `gh` or unauthenticated exit as `Ok(None)`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemGhCli;

impl GhCli for SystemGhCli {
    fn auth_token(&self) -> Result<Option<SecretString>, String> {
        let output = match Command::new("gh").args(["auth", "token"]).output() {
            Ok(output) => output,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(scrub_secrets(&format!("could not run `gh`: {err}"))),
        };
        if !output.status.success() {
            return Ok(None);
        }
        let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if token.is_empty() {
            Ok(None)
        } else {
            Ok(Some(SecretString::new(token)))
        }
    }
}

/// Browser launcher boundary for interactive login.
pub trait BrowserOpener: Send + Sync + fmt::Debug {
    /// Best-effort attempt to open `url` in the system browser.
    fn open(&self, url: &str) -> Result<(), String>;
}

/// Real OS browser launcher without extra crate dependencies.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemBrowser;

impl BrowserOpener for SystemBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        let mut command = {
            let mut cmd = Command::new("open");
            cmd.arg(url);
            cmd
        };
        #[cfg(target_os = "windows")]
        let mut command = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "start", "", url]);
            cmd
        };
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        let mut command = {
            let mut cmd = Command::new("xdg-open");
            cmd.arg(url);
            cmd
        };

        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("could not launch browser: {err}"))
    }
}

/// Failures from resolving, storing, or negotiating GitHub credentials.
#[derive(Debug, Error)]
pub enum AuthError {
    /// No credential found in env, keychain, or `gh`.
    #[error("no GitHub credentials found")]
    Missing {
        /// Diagnostic detail if checking the OS keychain failed.
        keychain_note: Option<String>,
        /// Diagnostic detail if running `gh auth token` failed.
        gh_note: Option<String>,
    },
    /// Keychain could not be accessed or written.
    #[error("{0}")]
    Keychain(#[from] TokenStoreError),
    /// Device flow code expired before user completed browser approval.
    #[error("GitHub device authorization code expired")]
    DeviceFlowExpired,
    /// User denied the authorization prompt.
    #[error("GitHub sign-in was denied")]
    DeviceFlowDenied,
    /// Device flow failed due to transport, protocol, or server error.
    #[error("GitHub sign-in failed: {0}")]
    DeviceFlowFailed(String),
}

impl AuthError {
    /// Convert this authentication error into a redacted [`Diagnostic`].
    #[must_use]
    pub fn to_diagnostic(&self) -> Diagnostic {
        match self {
            Self::Missing {
                keychain_note,
                gh_note,
            } => {
                let mut diag = Diagnostic::new(&codes::MW0701, "no GitHub credentials found")
                    .note("checked GH_TOKEN, GITHUB_TOKEN, OS keychain, and `gh auth token`");
                if let Some(note) = keychain_note {
                    diag = diag.note(scrub_secrets(note));
                }
                if let Some(note) = gh_note {
                    diag = diag.note(scrub_secrets(note));
                }
                diag.help("run `mw auth login github`, or set `GH_TOKEN` in your environment")
            }
            Self::Keychain(err) => Diagnostic::new(&codes::MW0704, "cannot access the OS keychain")
                .note(scrub_secrets(&err.to_string()))
                .help(
                    "set `GH_TOKEN` instead; millwright never writes credentials to a plain file",
                ),
            Self::DeviceFlowExpired => Diagnostic::new(
                &codes::MW0703,
                "GitHub sign-in code expired before approval",
            )
            .at(Location::Remote {
                resource: "github".to_owned(),
                request: format!("POST {ACCESS_TOKEN_PATH}"),
            })
            .help("run `mw auth login github` again and approve before the timer expires"),
            Self::DeviceFlowDenied => {
                Diagnostic::new(&codes::MW0703, "GitHub sign-in was cancelled")
                    .at(Location::Remote {
                        resource: "github".to_owned(),
                        request: format!("POST {ACCESS_TOKEN_PATH}"),
                    })
                    .help("run `mw auth login github` again to retry")
            }
            Self::DeviceFlowFailed(detail) => {
                Diagnostic::new(&codes::MW0703, "GitHub sign-in did not complete")
                    .at(Location::Remote {
                        resource: "github".to_owned(),
                        request: format!("POST {ACCESS_TOKEN_PATH}"),
                    })
                    .note(scrub_secrets(detail))
                    .help("check network access, or set `GH_TOKEN` directly")
            }
        }
    }
}

/// Resolve the GitHub OAuth client ID (`MW_GITHUB_CLIENT_ID` or the built-in client ID).
#[must_use]
pub fn github_client_id(env: &dyn EnvLookup) -> String {
    env.var(GITHUB_CLIENT_ID_ENV)
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_CLIENT_ID.to_owned())
}

/// Resolve a GitHub credential according to spec 0006.
pub fn resolve_github_token(
    env: &dyn EnvLookup,
    store: &dyn TokenStore,
    gh: &dyn GhCli,
) -> Result<ResolvedToken, AuthError> {
    if let Some(path) = env
        .var(crate::broker::TOKEN_FILE_ENV)
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        && let Ok(contents) = std::fs::read_to_string(&path)
    {
        let trimmed = contents.trim();
        if !trimmed.is_empty() {
            return Ok(ResolvedToken {
                token: SecretString::new(trimmed.to_owned()),
                source: TokenSource::BrokerTokenFile,
            });
        }
    }
    if let Some(token) = non_empty_env(env, "GH_TOKEN") {
        return Ok(ResolvedToken {
            token,
            source: TokenSource::GhToken,
        });
    }
    if let Some(token) = non_empty_env(env, "GITHUB_TOKEN") {
        return Ok(ResolvedToken {
            token,
            source: TokenSource::GithubToken,
        });
    }

    let keychain_note = match store.get(KEYRING_SERVICE, KEYRING_GITHUB_ACCOUNT) {
        Ok(Some(token)) => {
            return Ok(ResolvedToken {
                token,
                source: TokenSource::Keychain,
            });
        }
        Ok(None) => None,
        Err(err) => Some(err.to_string()),
    };

    let gh_note = match gh.auth_token() {
        Ok(Some(token)) => {
            return Ok(ResolvedToken {
                token,
                source: TokenSource::GhCli,
            });
        }
        Ok(None) => None,
        Err(err) => Some(err),
    };

    Err(AuthError::Missing {
        keychain_note,
        gh_note,
    })
}

fn non_empty_env(env: &dyn EnvLookup, key: &str) -> Option<SecretString> {
    env.var(key)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(SecretString::new)
}

/// Outcome of `mw auth logout github`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogoutOutcome {
    /// Whether a keychain credential existed and was deleted.
    pub removed_from_keychain: bool,
    /// Non-keychain credential source still active in the environment or `gh` CLI, if any.
    pub remaining_source: Option<TokenSource>,
}

/// Remove any GitHub token stored by `mw auth login github` from the OS keychain.
pub fn logout_github(
    store: &dyn TokenStore,
    env: &dyn EnvLookup,
    gh: &dyn GhCli,
) -> Result<LogoutOutcome, AuthError> {
    let removed_from_keychain = store.delete(KEYRING_SERVICE, KEYRING_GITHUB_ACCOUNT)?;
    let remaining_source = if non_empty_env(env, "GH_TOKEN").is_some() {
        Some(TokenSource::GhToken)
    } else if non_empty_env(env, "GITHUB_TOKEN").is_some() {
        Some(TokenSource::GithubToken)
    } else if matches!(gh.auth_token(), Ok(Some(_))) {
        Some(TokenSource::GhCli)
    } else {
        None
    };
    Ok(LogoutOutcome {
        removed_from_keychain,
        remaining_source,
    })
}

/// Challenge returned by GitHub's device authorization initiation endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DeviceCodeChallenge {
    /// Short-lived code polled against `/login/oauth/access_token`.
    pub device_code: String,
    /// One-time code displayed to the user.
    pub user_code: String,
    /// URL the user visits in any browser to enter `user_code`.
    pub verification_uri: String,
    /// Seconds until `device_code` expires.
    pub expires_in: u64,
    /// Minimum polling interval in seconds.
    #[serde(default = "default_interval")]
    pub interval: u64,
}

const fn default_interval() -> u64 {
    MIN_POLL_INTERVAL_SECS
}

/// Successful device-flow token response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceFlowLogin {
    /// Granted OAuth access token.
    pub token: SecretString,
    /// Space/comma-separated scopes granted by the user.
    pub scope: String,
    /// Token type (typically `"bearer"`).
    pub token_type: String,
}

#[derive(Serialize)]
struct DeviceCodeRequest<'a> {
    client_id: &'a str,
    scope: &'a str,
}

#[derive(Serialize)]
struct AccessTokenPollRequest<'a> {
    client_id: &'a str,
    device_code: &'a str,
    grant_type: &'a str,
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    access_token: Option<String>,
    #[serde(default)]
    token_type: String,
    #[serde(default)]
    scope: String,
    error: Option<String>,
    error_description: Option<String>,
    interval: Option<u64>,
}

/// Request a device-flow verification code from GitHub (`POST /login/device/code`).
pub async fn start_device_flow(
    transport: &dyn HttpTransport,
    github_web_url: &str,
    client_id: &str,
    scopes: &[&str],
) -> Result<DeviceCodeChallenge, AuthError> {
    let url = format!("{}{DEVICE_CODE_PATH}", github_web_url.trim_end_matches('/'));
    let scope_str = scopes.join(" ");
    let request = HttpRequest::new(Method::Post, url)
        .header("Accept", "application/json")
        .header(
            "User-Agent",
            format!("millwright/{}", env!("CARGO_PKG_VERSION")),
        )
        .json_body(&DeviceCodeRequest {
            client_id,
            scope: &scope_str,
        })
        .map_err(|err| AuthError::DeviceFlowFailed(err.to_string()))?;

    let response = transport
        .send(request)
        .await
        .map_err(|err| AuthError::DeviceFlowFailed(scrub_secrets(&err.to_string())))?;

    if !(200..300).contains(&response.status) {
        return Err(AuthError::DeviceFlowFailed(format!(
            "HTTP {}: {}",
            response.status,
            summarize_oauth_error(&response.body)
        )));
    }

    serde_json::from_str::<DeviceCodeChallenge>(&response.body)
        .map_err(|err| AuthError::DeviceFlowFailed(format!("invalid device code JSON: {err}")))
}

/// Poll GitHub (`POST /login/oauth/access_token`) until the user approves, denies, or times out.
pub async fn poll_device_flow(
    transport: &dyn HttpTransport,
    clock: &dyn Clock,
    sleeper: &dyn Sleeper,
    github_web_url: &str,
    client_id: &str,
    challenge: &DeviceCodeChallenge,
) -> Result<DeviceFlowLogin, AuthError> {
    let url = format!(
        "{}{ACCESS_TOKEN_PATH}",
        github_web_url.trim_end_matches('/')
    );
    let started_at = clock.now();
    let deadline = Duration::from_secs(challenge.expires_in);
    let mut interval_secs = challenge.interval.max(MIN_POLL_INTERVAL_SECS);
    let mut accumulated_sleep = Duration::ZERO;

    loop {
        let wait = Duration::from_secs(interval_secs);
        let elapsed_wall = clock
            .now()
            .duration_since(started_at)
            .unwrap_or(Duration::ZERO);
        if elapsed_wall >= deadline || accumulated_sleep >= deadline {
            return Err(AuthError::DeviceFlowExpired);
        }

        sleeper.sleep(wait).await;
        accumulated_sleep = accumulated_sleep.saturating_add(wait);

        let request = HttpRequest::new(Method::Post, url.clone())
            .header("Accept", "application/json")
            .header(
                "User-Agent",
                format!("millwright/{}", env!("CARGO_PKG_VERSION")),
            )
            .json_body(&AccessTokenPollRequest {
                client_id,
                device_code: &challenge.device_code,
                grant_type: DEVICE_GRANT_TYPE,
            })
            .map_err(|err| AuthError::DeviceFlowFailed(err.to_string()))?;

        let response = transport
            .send(request)
            .await
            .map_err(|err| AuthError::DeviceFlowFailed(scrub_secrets(&err.to_string())))?;

        if !(200..300).contains(&response.status) {
            return Err(AuthError::DeviceFlowFailed(format!(
                "HTTP {}: {}",
                response.status,
                summarize_oauth_error(&response.body)
            )));
        }

        let parsed: AccessTokenResponse = serde_json::from_str(&response.body).map_err(|err| {
            AuthError::DeviceFlowFailed(format!("invalid access token JSON: {err}"))
        })?;

        if let Some(token) = parsed.access_token.filter(|t| !t.is_empty()) {
            return Ok(DeviceFlowLogin {
                token: SecretString::new(token),
                scope: parsed.scope,
                token_type: parsed.token_type,
            });
        }

        match parsed.error.as_deref() {
            Some("authorization_pending") => {}
            Some("slow_down") => {
                let bumped = interval_secs.saturating_add(SLOW_DOWN_STEP_SECS);
                interval_secs = parsed.interval.unwrap_or(bumped).max(bumped);
            }
            Some("expired_token") => return Err(AuthError::DeviceFlowExpired),
            Some("access_denied") => return Err(AuthError::DeviceFlowDenied),
            Some(other) => {
                let detail = parsed
                    .error_description
                    .map_or_else(|| other.to_owned(), |desc| format!("{other}: {desc}"));
                return Err(AuthError::DeviceFlowFailed(scrub_secrets(&detail)));
            }
            None => {
                return Err(AuthError::DeviceFlowFailed(
                    "GitHub returned neither access_token nor error".to_owned(),
                ));
            }
        }
    }
}

fn summarize_oauth_error(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        let error = value.get("error").and_then(|v| v.as_str());
        let desc = value
            .get("error_description")
            .or_else(|| value.get("message"))
            .and_then(|v| v.as_str());
        match (error, desc) {
            (Some(err), Some(detail)) => return scrub_secrets(&format!("{err}: {detail}")),
            (Some(err), None) => return scrub_secrets(err),
            (None, Some(detail)) => return scrub_secrets(detail),
            (None, None) => {}
        }
    }
    let scrubbed = scrub_secrets(body);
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
    use std::sync::Mutex;
    use std::time::SystemTime;

    use super::*;
    use crate::http::{BoxFuture, HttpResponse, TransportError};

    #[derive(Debug, Default)]
    struct MapEnv(BTreeMap<String, String>);

    impl EnvLookup for MapEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    #[derive(Debug, Default)]
    struct MemoryStore {
        entries: Mutex<BTreeMap<(String, String), SecretString>>,
        unavailable: Option<String>,
    }

    impl TokenStore for MemoryStore {
        fn get(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<SecretString>, TokenStoreError> {
            if let Some(msg) = &self.unavailable {
                return Err(TokenStoreError::Unavailable(msg.clone()));
            }
            let guard = self.entries.lock().unwrap();
            Ok(guard
                .get(&(service.to_owned(), account.to_owned()))
                .cloned())
        }

        fn set(
            &self,
            service: &str,
            account: &str,
            token: &SecretString,
        ) -> Result<(), TokenStoreError> {
            if let Some(msg) = &self.unavailable {
                return Err(TokenStoreError::Unavailable(msg.clone()));
            }
            self.entries
                .lock()
                .unwrap()
                .insert((service.to_owned(), account.to_owned()), token.clone());
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<bool, TokenStoreError> {
            if let Some(msg) = &self.unavailable {
                return Err(TokenStoreError::Unavailable(msg.clone()));
            }
            Ok(self
                .entries
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()))
                .is_some())
        }
    }

    #[derive(Debug, Default)]
    struct StubGhCli(Option<String>);

    impl GhCli for StubGhCli {
        fn auth_token(&self) -> Result<Option<SecretString>, String> {
            Ok(self.0.as_ref().map(SecretString::new))
        }
    }

    #[test]
    fn resolves_tokens_in_documented_precedence_order() {
        let mut env = MapEnv::default();
        env.0.insert("GH_TOKEN".to_owned(), "tok_gh".to_owned());
        env.0
            .insert("GITHUB_TOKEN".to_owned(), "tok_github".to_owned());

        let store = MemoryStore::default();
        store
            .set(
                KEYRING_SERVICE,
                KEYRING_GITHUB_ACCOUNT,
                &SecretString::new("tok_keychain"),
            )
            .unwrap();
        let gh = StubGhCli(Some("tok_cli".to_owned()));

        let first = resolve_github_token(&env, &store, &gh).unwrap();
        assert_eq!(first.source, TokenSource::GhToken);
        assert_eq!(first.token.expose(), "tok_gh");

        env.0.remove("GH_TOKEN");
        let second = resolve_github_token(&env, &store, &gh).unwrap();
        assert_eq!(second.source, TokenSource::GithubToken);
        assert_eq!(second.token.expose(), "tok_github");

        env.0.remove("GITHUB_TOKEN");
        let third = resolve_github_token(&env, &store, &gh).unwrap();
        assert_eq!(third.source, TokenSource::Keychain);
        assert_eq!(third.token.expose(), "tok_keychain");

        store
            .delete(KEYRING_SERVICE, KEYRING_GITHUB_ACCOUNT)
            .unwrap();
        let fourth = resolve_github_token(&env, &store, &gh).unwrap();
        assert_eq!(fourth.source, TokenSource::GhCli);
        assert_eq!(fourth.token.expose(), "tok_cli");
    }

    #[test]
    fn falls_through_to_gh_cli_when_keychain_is_unavailable() {
        let env = MapEnv::default();
        let store = MemoryStore {
            entries: Mutex::default(),
            unavailable: Some("no secret service".to_owned()),
        };
        let gh = StubGhCli(Some("tok_cli".to_owned()));

        let resolved = resolve_github_token(&env, &store, &gh).unwrap();
        assert_eq!(resolved.source, TokenSource::GhCli);
    }

    #[test]
    fn empty_env_var_is_ignored_and_missing_reports_mw0701() {
        let mut env = MapEnv::default();
        env.0.insert("GH_TOKEN".to_owned(), "   ".to_owned());
        let store = MemoryStore {
            entries: Mutex::default(),
            unavailable: Some("no secret service".to_owned()),
        };
        let gh = StubGhCli(None);

        let err = resolve_github_token(&env, &store, &gh).unwrap_err();
        let diag = err.to_diagnostic();
        assert_eq!(diag.code().id, "MW0701");
        assert!(
            diag.notes().iter().any(|n| n.contains("no secret service")),
            "{:?}",
            diag.notes()
        );
    }

    #[test]
    fn client_id_env_overrides_builtin_default() {
        let mut env = MapEnv::default();
        assert_eq!(github_client_id(&env), DEFAULT_GITHUB_CLIENT_ID);
        env.0
            .insert(GITHUB_CLIENT_ID_ENV.to_owned(), "Ov23liCustom".to_owned());
        assert_eq!(github_client_id(&env), "Ov23liCustom");
    }

    #[test]
    fn logout_is_idempotent_and_reports_remaining_env_token() {
        let mut env = MapEnv::default();
        env.0.insert("GH_TOKEN".to_owned(), "tok_env".to_owned());
        let store = MemoryStore::default();
        store
            .set(
                KEYRING_SERVICE,
                KEYRING_GITHUB_ACCOUNT,
                &SecretString::new("tok_kc"),
            )
            .unwrap();
        let gh = StubGhCli(None);

        let first = logout_github(&store, &env, &gh).unwrap();
        assert!(first.removed_from_keychain);
        assert_eq!(first.remaining_source, Some(TokenSource::GhToken));

        let second = logout_github(&store, &env, &gh).unwrap();
        assert!(!second.removed_from_keychain);
        assert_eq!(second.remaining_source, Some(TokenSource::GhToken));
    }

    #[derive(Debug)]
    struct ScriptedTransport {
        responses: Mutex<Vec<HttpResponse>>,
    }

    impl HttpTransport for ScriptedTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async move {
                let mut guard = self.responses.lock().unwrap();
                if guard.is_empty() {
                    Err(TransportError::ReplayMismatch {
                        message: "no more responses".to_owned(),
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
    struct FixedNow(SystemTime);

    impl Clock for FixedNow {
        fn now(&self) -> SystemTime {
            self.0
        }
    }

    #[test]
    fn device_flow_handles_pending_slow_down_and_success() {
        let transport = ScriptedTransport {
            responses: Mutex::new(vec![
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"error":"authorization_pending"}"#.to_owned(),
                },
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"error":"slow_down","interval":10}"#.to_owned(),
                },
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"access_token":"tok_final","token_type":"bearer","scope":"repo"}"#
                        .to_owned(),
                },
            ]),
        };
        let sleeper = RecordingSleeper::default();
        let clock = FixedNow(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000));
        let challenge = DeviceCodeChallenge {
            device_code: "dev_1".to_owned(),
            user_code: "ABCD-1234".to_owned(),
            verification_uri: "https://github.com/login/device".to_owned(),
            expires_in: 900,
            interval: 5,
        };

        let result = crate::http::block_on(poll_device_flow(
            &transport,
            &clock,
            &sleeper,
            DEFAULT_GITHUB_WEB_URL,
            DEFAULT_GITHUB_CLIENT_ID,
            &challenge,
        ))
        .unwrap()
        .unwrap();

        assert_eq!(result.token.expose(), "tok_final");
        assert_eq!(result.scope, "repo");
        assert_eq!(
            *sleeper.0.lock().unwrap(),
            vec![
                Duration::from_secs(5),
                Duration::from_secs(5),
                Duration::from_secs(10),
            ]
        );
    }

    #[test]
    fn deleting_without_a_keychain_removes_nothing_and_succeeds() {
        assert!(matches!(
            delete_entry(Err(keyring::Error::NoDefaultStore)),
            Ok(false)
        ));
    }

    #[test]
    fn a_missing_keychain_is_described_without_the_keyring_crate_text() {
        let err = unavailable(keyring::Error::NoDefaultStore).to_string();
        assert_eq!(
            err,
            "OS keychain unavailable: no OS keychain is available on this system"
        );
    }

    #[test]
    fn other_keychain_errors_still_fail_a_delete() {
        let invalid = keyring::Error::Invalid("service".to_owned(), "empty".to_owned());
        assert!(matches!(
            delete_entry(Err(invalid)),
            Err(TokenStoreError::Unavailable(_))
        ));
    }

    #[test]
    fn device_flow_stops_on_expired_token() {
        let transport = ScriptedTransport {
            responses: Mutex::new(vec![HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"{"error":"expired_token"}"#.to_owned(),
            }]),
        };
        let sleeper = RecordingSleeper::default();
        let clock = FixedNow(SystemTime::UNIX_EPOCH);
        let challenge = DeviceCodeChallenge {
            device_code: "dev_1".to_owned(),
            user_code: "ABCD-1234".to_owned(),
            verification_uri: "https://github.com/login/device".to_owned(),
            expires_in: 60,
            interval: 5,
        };

        let err = crate::http::block_on(poll_device_flow(
            &transport,
            &clock,
            &sleeper,
            DEFAULT_GITHUB_WEB_URL,
            DEFAULT_GITHUB_CLIENT_ID,
            &challenge,
        ))
        .unwrap()
        .unwrap_err();

        assert!(matches!(err, AuthError::DeviceFlowExpired));
        assert_eq!(err.to_diagnostic().code().id, "MW0703");
    }
}
