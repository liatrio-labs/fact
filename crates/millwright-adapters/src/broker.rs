//! Client for the millwright OIDC token broker (`docs/specs/0010-github-identity-broker.md`)
//! and user-level checks for whether the `millwright` GitHub App is installed on a repository.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::github::GitHubClient;
use crate::http::{HttpRequest, HttpTransport, Method};
use crate::secret::{SecretString, scrub_secrets};

/// Environment variable naming the file where `mw run token` writes the broker token.
pub const TOKEN_FILE_ENV: &str = "MW_TOKEN_FILE";

/// Environment variable overriding the broker URL.
pub const BROKER_URL_ENV: &str = "MW_BROKER_URL";

/// Environment variable overriding the OIDC audience.
pub const BROKER_AUDIENCE_ENV: &str = "MW_BROKER_AUDIENCE";

/// Environment variable injected by GitHub Actions for requesting an OIDC JWT.
pub const ACTIONS_OIDC_URL_ENV: &str = "ACTIONS_ID_TOKEN_REQUEST_URL";

/// Environment variable injected by GitHub Actions bearing the OIDC request token.
pub const ACTIONS_OIDC_TOKEN_ENV: &str = "ACTIONS_ID_TOKEN_REQUEST_TOKEN";

/// Default Liatrio-hosted OIDC token broker URL.
pub const DEFAULT_BROKER_URL: &str = "https://broker.millwright.liatr.io";

/// Token returned by the broker for a single repository and workflow role.
#[derive(Debug, Clone)]
pub struct BrokerToken {
    /// Scoped 1-hour GitHub App installation token.
    pub token: SecretString,
    /// RFC 3339 expiration timestamp.
    pub expires_at: String,
    /// Exact permissions granted by the broker.
    pub permissions: BTreeMap<String, String>,
}

/// Why exchanging an Actions OIDC token with the broker failed.
#[derive(Debug, Error)]
pub enum BrokerError {
    /// GitHub Actions OIDC environment variables are missing.
    #[error("GitHub Actions OIDC environment is unavailable: {0}")]
    MissingOidc(&'static str),
    /// Network or transport failure.
    #[error("HTTP request failed: {0}")]
    Transport(String),
    /// GitHub Actions OIDC endpoint returned a non-2xx status or invalid JSON.
    #[error("GitHub Actions OIDC token request failed: {0}")]
    OidcFailed(String),
    /// Broker rejected the token exchange.
    #[error("token broker returned HTTP {status}: {message}")]
    BrokerRejected {
        /// HTTP status code from the broker.
        status: u16,
        /// Sanitized error message from the broker.
        message: String,
    },
    /// Broker response could not be parsed.
    #[error("invalid response from token broker: {0}")]
    InvalidResponse(String),
}

#[derive(Deserialize)]
struct ActionsOidcResponse {
    value: String,
}

#[derive(Serialize)]
struct BrokerRequestBody {
    read_only: bool,
}

#[derive(Deserialize)]
struct RawBrokerResponse {
    token: String,
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawBrokerError {
    #[serde(default)]
    error: Option<String>,
}

/// Requests a GitHub Actions OIDC JWT for `audience` and exchanges it with `broker_url/token`.
pub async fn exchange_oidc_token(
    transport: &dyn HttpTransport,
    broker_url: &str,
    audience: &str,
    oidc_request_url: &str,
    oidc_request_token: &str,
    read_only: bool,
) -> Result<BrokerToken, BrokerError> {
    if oidc_request_url.trim().is_empty() {
        return Err(BrokerError::MissingOidc(ACTIONS_OIDC_URL_ENV));
    }
    if oidc_request_token.trim().is_empty() {
        return Err(BrokerError::MissingOidc(ACTIONS_OIDC_TOKEN_ENV));
    }

    let separator = if oidc_request_url.contains('?') {
        '&'
    } else {
        '?'
    };
    let oidc_url = format!(
        "{oidc_request_url}{separator}audience={}",
        percent_encode(audience)
    );
    let mut oidc_headers = BTreeMap::new();
    oidc_headers.insert(
        "Authorization".to_owned(),
        format!("Bearer {}", oidc_request_token.trim()),
    );
    oidc_headers.insert("Accept".to_owned(), "application/json".to_owned());

    let oidc_response = transport
        .send(HttpRequest {
            method: Method::Get,
            url: oidc_url,
            headers: oidc_headers,
            body: None,
        })
        .await
        .map_err(|err| BrokerError::Transport(scrub_secrets(&err.to_string())))?;
    if !(200..300).contains(&oidc_response.status) {
        return Err(BrokerError::OidcFailed(format!(
            "HTTP {}",
            oidc_response.status
        )));
    }
    let oidc_parsed: ActionsOidcResponse = serde_json::from_str(&oidc_response.body)
        .map_err(|err| BrokerError::OidcFailed(format!("invalid JSON: {err}")))?;
    if oidc_parsed.value.trim().is_empty() {
        return Err(BrokerError::OidcFailed("empty OIDC JWT".to_owned()));
    }

    let endpoint = format!("{}/token", broker_url.trim_end_matches('/'));
    let mut broker_headers = BTreeMap::new();
    broker_headers.insert(
        "Authorization".to_owned(),
        format!("Bearer {}", oidc_parsed.value.trim()),
    );
    broker_headers.insert("Content-Type".to_owned(), "application/json".to_owned());
    broker_headers.insert("Accept".to_owned(), "application/json".to_owned());

    let body = serde_json::to_string(&BrokerRequestBody { read_only })
        .map_err(|err| BrokerError::InvalidResponse(err.to_string()))?;

    let broker_response = transport
        .send(HttpRequest {
            method: Method::Post,
            url: endpoint,
            headers: broker_headers,
            body: Some(body),
        })
        .await
        .map_err(|err| BrokerError::Transport(scrub_secrets(&err.to_string())))?;

    if !(200..300).contains(&broker_response.status) {
        let message = serde_json::from_str::<RawBrokerError>(&broker_response.body)
            .ok()
            .and_then(|err| err.error)
            .filter(|msg| !msg.trim().is_empty())
            .unwrap_or_else(|| "request rejected".to_owned());
        return Err(BrokerError::BrokerRejected {
            status: broker_response.status,
            message: scrub_secrets(&message),
        });
    }

    let parsed: RawBrokerResponse = serde_json::from_str(&broker_response.body)
        .map_err(|err| BrokerError::InvalidResponse(err.to_string()))?;
    if parsed.token.trim().is_empty() {
        return Err(BrokerError::InvalidResponse(
            "broker returned an empty token".to_owned(),
        ));
    }

    Ok(BrokerToken {
        token: SecretString::new(parsed.token),
        expires_at: parsed.expires_at,
        permissions: parsed.permissions,
    })
}

/// Whether the configured GitHub App (`millwright`) is installed on a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppInstallStatus {
    /// Confirmed installed on this repository.
    Installed,
    /// Confirmed not installed on this repository.
    NotInstalled,
    /// The current credential could not read app installations (for example 403 or non-admin token).
    Unknown(String),
}

#[derive(Deserialize)]
struct RawInstallationsPage {
    #[serde(default)]
    installations: Vec<RawInstallation>,
}

#[derive(Deserialize)]
struct RawInstallation {
    id: u64,
    #[serde(default)]
    app_slug: String,
    #[serde(default)]
    repository_selection: String,
    #[serde(default)]
    account: Option<RawAccount>,
}

#[derive(Deserialize)]
struct RawAccount {
    #[serde(default)]
    login: String,
}

#[derive(Deserialize)]
struct RawRepositoriesPage {
    #[serde(default)]
    repositories: Vec<RawRepo>,
}

#[derive(Deserialize)]
struct RawRepo {
    #[serde(default)]
    full_name: String,
}

/// Checks whether the GitHub App `app_slug` is installed on `owner/repo` using a user token.
///
/// Checks organization installations first (`GET /orgs/{owner}/installations`), falling back to
/// user-accessible installations (`GET /user/installations`) for personal repositories or non-admin
/// organization members. Never modifies GitHub.
pub async fn check_app_installed(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    app_slug: &str,
) -> AppInstallStatus {
    let target = format!("{owner}/{repo}");

    // 1. Organization installations (works for org admins).
    match client
        .get_json::<RawInstallationsPage>(&format!("/orgs/{owner}/installations?per_page=100"))
        .await
    {
        Ok(page) => {
            let matching = page
                .installations
                .into_iter()
                .find(|inst| inst.app_slug.eq_ignore_ascii_case(app_slug));
            return match matching {
                Some(inst) if inst.repository_selection == "all" => AppInstallStatus::Installed,
                Some(inst) => check_selected_repo(client, inst.id, &target).await,
                None => AppInstallStatus::NotInstalled,
            };
        }
        Err(err) if matches!(err.status(), Some(403 | 404)) => {}
        Err(err) => {
            return AppInstallStatus::Unknown(scrub_secrets(&err.to_string()));
        }
    }

    // 2. User-accessible installations (works for OAuth/PAT tokens on personal or org repos).
    match client
        .get_json::<RawInstallationsPage>("/user/installations?per_page=100")
        .await
    {
        Ok(page) => {
            let matching = page.installations.into_iter().find(|inst| {
                inst.app_slug.eq_ignore_ascii_case(app_slug)
                    && inst
                        .account
                        .as_ref()
                        .is_some_and(|acc| acc.login.eq_ignore_ascii_case(owner))
            });
            match matching {
                Some(inst) if inst.repository_selection == "all" => AppInstallStatus::Installed,
                Some(inst) => check_selected_repo(client, inst.id, &target).await,
                None => AppInstallStatus::NotInstalled,
            }
        }
        Err(err) => AppInstallStatus::Unknown(scrub_secrets(&err.to_string())),
    }
}

async fn check_selected_repo(
    client: &GitHubClient,
    installation_id: u64,
    target_full_name: &str,
) -> AppInstallStatus {
    match client
        .get_json::<RawRepositoriesPage>(&format!(
            "/user/installations/{installation_id}/repositories?per_page=100"
        ))
        .await
    {
        Ok(page) => {
            if page
                .repositories
                .iter()
                .any(|repo| repo.full_name.eq_ignore_ascii_case(target_full_name))
            {
                AppInstallStatus::Installed
            } else {
                AppInstallStatus::NotInstalled
            }
        }
        Err(_) => AppInstallStatus::Unknown(
            "the app is installed on the account with selected repositories; verify this repository is selected"
                .to_owned(),
        ),
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::http::{BoxFuture, HttpResponse, TransportError, block_on};

    #[derive(Debug)]
    struct SeqTransport {
        responses: Mutex<Vec<HttpResponse>>,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl SeqTransport {
        fn new(responses: Vec<HttpResponse>) -> Self {
            Self {
                responses: Mutex::new(responses),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl HttpTransport for SeqTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async move {
                self.seen.lock().expect("lock").push(request);
                let mut guard = self.responses.lock().expect("lock");
                assert!(!guard.is_empty(), "unexpected HTTP request");
                Ok(guard.remove(0))
            })
        }
    }

    #[test]
    fn exchanges_oidc_jwt_for_broker_token() {
        let transport = SeqTransport::new(vec![
            HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"{"value":"oidc.jwt.value"}"#.to_owned(),
            },
            HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"{"token":"broker-tok-123","expires_at":"2026-12-09T18:00:00Z","permissions":{"issues":"write"}}"#.to_owned(),
            },
        ]);

        let token = block_on(exchange_oidc_token(
            &transport,
            "https://broker.millwright.liatr.io",
            "https://broker.millwright.liatr.io",
            "https://oidc.example.com/token?run=1",
            "actions-req-token",
            true,
        ))
        .expect("runtime")
        .expect("token");

        assert_eq!(token.token.expose(), "broker-tok-123");
        assert_eq!(
            token.permissions.get("issues").map(String::as_str),
            Some("write")
        );

        let seen = transport.seen.lock().expect("lock");
        assert_eq!(seen.len(), 2);
        assert!(
            seen[0]
                .url
                .contains("&audience=https%3A%2F%2Fbroker.millwright.liatr.io")
        );
        assert_eq!(seen[1].url, "https://broker.millwright.liatr.io/token");
        assert_eq!(
            seen[1].headers.get("Authorization").map(String::as_str),
            Some("Bearer oidc.jwt.value")
        );
        assert_eq!(seen[1].body.as_deref(), Some(r#"{"read_only":true}"#));
    }

    #[test]
    fn checks_org_installation_all_and_missing() {
        let transport = Arc::new(SeqTransport::new(vec![HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: r#"{"installations":[{"id":7,"app_slug":"millwright","repository_selection":"all"}]}"#.to_owned(),
        }]));
        let client = GitHubClient::with_transport(SecretString::new("tok"), transport);
        let status =
            block_on(check_app_installed(&client, "acme", "web", "millwright")).expect("runtime");
        assert_eq!(status, AppInstallStatus::Installed);
    }
}
