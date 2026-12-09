//! GitHub App REST API calls used by the token broker.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderValue, USER_AGENT};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

/// Default GitHub REST API base URL.
pub const DEFAULT_GITHUB_API_URL: &str = "https://api.github.com";

const API_VERSION_HEADER: &str = "X-GitHub-Api-Version";
const API_VERSION: &str = "2022-11-28";
const BROKER_USER_AGENT: &str = concat!("millwright-broker/", env!("CARGO_PKG_VERSION"));

/// Authoritative repository metadata resolved by numeric `repository_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryMeta {
    /// Numeric GitHub repository ID.
    pub id: u64,
    /// Canonical `owner/repo` name.
    pub full_name: String,
    /// Repository default branch name (e.g. `main`).
    pub default_branch: String,
    /// Numeric GitHub owner (org or user) ID.
    pub owner_id: u64,
}

/// App installation identity resolved by numeric `owner_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallationMeta {
    /// Installation ID.
    pub id: u64,
    /// Account (owner) numeric ID.
    pub account_id: u64,
}

/// Minted GitHub App installation token.
pub struct MintedToken {
    /// The installation access token (`ghs_...`).
    pub token: Zeroizing<String>,
    /// RFC 3339 expiration timestamp returned by GitHub.
    pub expires_at: String,
    /// Permissions confirmed by GitHub.
    pub permissions: BTreeMap<String, String>,
}

impl fmt::Debug for MintedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MintedToken")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("permissions", &self.permissions)
            .finish()
    }
}

/// Errors from GitHub REST API interactions.
#[derive(Debug, Error)]
pub enum GitHubApiError {
    /// The `millwright` GitHub App is not installed on this owner/repository.
    #[error("millwright GitHub App is not installed on this repository")]
    NotInstalled,
    /// Upstream GitHub API or network error.
    #[error("GitHub API error: {0}")]
    Upstream(String),
}

/// GitHub API operations required by the broker.
pub trait GitHubApi: Send + Sync {
    /// Finds the app installation matching `owner_id` (optionally using `repo_hint` as a fast-path
    /// lookup that is strictly verified against `account.id == owner_id`).
    fn find_installation(
        &self,
        app_jwt: &str,
        owner_id: u64,
        repo_hint: Option<&str>,
    ) -> Pin<Box<dyn Future<Output = Result<InstallationMeta, GitHubApiError>> + Send + '_>>;

    /// Resolves authoritative repository metadata by numeric `repository_id` using the
    /// installation (works for both public and private repositories and verifies installation
    /// access to `repository_id`).
    fn get_repository_by_id(
        &self,
        app_jwt: &str,
        installation_id: u64,
        repository_id: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RepositoryMeta, GitHubApiError>> + Send + '_>>;

    /// Mints an installation access token scoped strictly to `repository_ids: [repository_id]`
    /// and the requested `permissions`.
    fn create_installation_token(
        &self,
        app_jwt: &str,
        installation_id: u64,
        repository_id: u64,
        permissions: &BTreeMap<String, String>,
    ) -> Pin<Box<dyn Future<Output = Result<MintedToken, GitHubApiError>> + Send + '_>>;
}

/// Live HTTP implementation of [`GitHubApi`].
#[derive(Debug, Clone)]
pub struct HttpGitHubApi {
    base_url: String,
    client: reqwest::Client,
}

impl HttpGitHubApi {
    /// Creates a new GitHub API client targeting `base_url`.
    #[must_use]
    pub fn new(base_url: &str, client: reqwest::Client) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            client,
        }
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        bearer: &str,
    ) -> reqwest::RequestBuilder {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else {
            format!("{}{path}", self.base_url)
        };
        self.client
            .request(method, url)
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, BROKER_USER_AGENT)
            .header(API_VERSION_HEADER, HeaderValue::from_static(API_VERSION))
            .header(AUTHORIZATION, format!("Bearer {bearer}"))
    }

    async fn revoke_installation_token(&self, token: &str) {
        let _ = self
            .request(reqwest::Method::DELETE, "/installation/token", token)
            .send()
            .await;
    }
}

#[derive(Deserialize)]
struct RawInstallation {
    id: u64,
    account: RawOwner,
}

#[derive(Deserialize)]
struct RawOwner {
    id: u64,
}

#[derive(Deserialize)]
struct RawRepository {
    id: u64,
    full_name: String,
    default_branch: String,
    owner: RawOwner,
}

#[derive(Serialize)]
struct AccessTokenBody<'a> {
    repository_ids: [u64; 1],
    permissions: &'a BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawAccessToken {
    token: String,
    expires_at: String,
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

fn next_link(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let value = headers.get(reqwest::header::LINK)?.to_str().ok()?;
    for part in value.split(',') {
        let mut sections = part.split(';').map(str::trim);
        let url = sections.next()?;
        if sections.any(|section| section == r#"rel="next""#) {
            return Some(url.trim_start_matches('<').trim_end_matches('>').to_owned());
        }
    }
    None
}

impl GitHubApi for HttpGitHubApi {
    fn find_installation(
        &self,
        app_jwt: &str,
        owner_id: u64,
        repo_hint: Option<&str>,
    ) -> Pin<Box<dyn Future<Output = Result<InstallationMeta, GitHubApiError>> + Send + '_>> {
        let hint = repo_hint.map(ToOwned::to_owned);
        let jwt = app_jwt.to_owned();
        Box::pin(async move {
            // Fast path: look up installation via repo hint, strictly verified by numeric account ID.
            if let Some(full_name) = hint
                && let Some((owner, repo)) = full_name.split_once('/')
                && !owner.is_empty()
                && !repo.is_empty()
                && !repo.contains('/')
            {
                let path = format!("/repos/{owner}/{repo}/installation");
                if let Ok(response) = self.request(reqwest::Method::GET, &path, &jwt).send().await
                    && response.status().is_success()
                    && let Ok(inst) = response.json::<RawInstallation>().await
                    && inst.account.id == owner_id
                {
                    return Ok(InstallationMeta {
                        id: inst.id,
                        account_id: inst.account.id,
                    });
                }
            }

            // Authoritative fallback: scan /app/installations matching strictly on numeric account.id.
            let mut next = Some("/app/installations?per_page=100".to_owned());
            while let Some(url) = next {
                let response = self
                    .request(reqwest::Method::GET, &url, &jwt)
                    .send()
                    .await
                    .map_err(|err| GitHubApiError::Upstream(err.to_string()))?;
                if !response.status().is_success() {
                    return Err(GitHubApiError::Upstream(format!(
                        "GET /app/installations returned HTTP {}",
                        response.status().as_u16()
                    )));
                }
                next = next_link(response.headers());
                let items: Vec<RawInstallation> = response
                    .json()
                    .await
                    .map_err(|err| GitHubApiError::Upstream(err.to_string()))?;
                if let Some(found) = items.into_iter().find(|inst| inst.account.id == owner_id) {
                    return Ok(InstallationMeta {
                        id: found.id,
                        account_id: found.account.id,
                    });
                }
            }

            Err(GitHubApiError::NotInstalled)
        })
    }

    fn get_repository_by_id(
        &self,
        app_jwt: &str,
        installation_id: u64,
        repository_id: u64,
    ) -> Pin<Box<dyn Future<Output = Result<RepositoryMeta, GitHubApiError>> + Send + '_>> {
        let jwt = app_jwt.to_owned();
        Box::pin(async move {
            // Mint a minimal metadata:read token scoped strictly to [repository_id] so this works
            // for both private and public repos and proves installation access to repository_id.
            let mut meta_perms = BTreeMap::new();
            meta_perms.insert("metadata".to_owned(), "read".to_owned());
            let meta_token = self
                .create_installation_token(&jwt, installation_id, repository_id, &meta_perms)
                .await?;

            let result = async {
                let response = self
                    .request(
                        reqwest::Method::GET,
                        &format!("/repositories/{repository_id}"),
                        meta_token.token.as_str(),
                    )
                    .send()
                    .await
                    .map_err(|err| GitHubApiError::Upstream(err.to_string()))?;
                if response.status().as_u16() == 404 || response.status().as_u16() == 403 {
                    return Err(GitHubApiError::NotInstalled);
                }
                if !response.status().is_success() {
                    return Err(GitHubApiError::Upstream(format!(
                        "GET /repositories/{repository_id} returned HTTP {}",
                        response.status().as_u16()
                    )));
                }
                let raw: RawRepository = response
                    .json()
                    .await
                    .map_err(|err| GitHubApiError::Upstream(err.to_string()))?;
                Ok(RepositoryMeta {
                    id: raw.id,
                    full_name: raw.full_name,
                    default_branch: raw.default_branch,
                    owner_id: raw.owner.id,
                })
            }
            .await;

            // Best-effort immediate revocation of the temporary metadata token.
            self.revoke_installation_token(meta_token.token.as_str())
                .await;
            result
        })
    }

    fn create_installation_token(
        &self,
        app_jwt: &str,
        installation_id: u64,
        repository_id: u64,
        permissions: &BTreeMap<String, String>,
    ) -> Pin<Box<dyn Future<Output = Result<MintedToken, GitHubApiError>> + Send + '_>> {
        let jwt = app_jwt.to_owned();
        let permissions = permissions.clone();
        Box::pin(async move {
            let response = self
                .request(
                    reqwest::Method::POST,
                    &format!("/app/installations/{installation_id}/access_tokens"),
                    &jwt,
                )
                .json(&AccessTokenBody {
                    repository_ids: [repository_id],
                    permissions: &permissions,
                })
                .send()
                .await
                .map_err(|err| GitHubApiError::Upstream(err.to_string()))?;

            let status = response.status().as_u16();
            if status == 404 || status == 422 {
                return Err(GitHubApiError::NotInstalled);
            }
            if !response.status().is_success() {
                return Err(GitHubApiError::Upstream(format!(
                    "POST /app/installations/{installation_id}/access_tokens returned HTTP {status}"
                )));
            }
            let raw: RawAccessToken = response
                .json()
                .await
                .map_err(|err| GitHubApiError::Upstream(err.to_string()))?;
            Ok(MintedToken {
                token: Zeroizing::new(raw.token),
                expires_at: raw.expires_at,
                permissions: raw.permissions,
            })
        })
    }
}
