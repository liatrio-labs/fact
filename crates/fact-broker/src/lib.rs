//! OIDC token broker for the `fact` GitHub App (`docs/specs/0010-github-identity-broker.md`).

pub mod audit;
pub mod github;
pub mod oidc;
pub mod policy;
pub mod server;
pub mod signer;

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::audit::{
    AuditEvent, AuditOutcome, AuditSink, DEFAULT_BLOB_API_URL, VercelBlobAuditSink,
};
use crate::github::{DEFAULT_GITHUB_API_URL, GitHubApi, GitHubApiError, HttpGitHubApi};
use crate::oidc::{
    DEFAULT_OIDC_ISSUER, DEFAULT_OIDC_JWKS_URL, HttpJwksProvider, JwksProvider, OidcConfig,
    OidcError, VerifiedClaims, verify_jwt,
};
use crate::policy::{
    DEFAULT_ALLOWED_ENVIRONMENT, PolicyError, authorize_workflow, precheck_claims,
};
use crate::signer::{AppSigner, PemSigner, SignerError};

/// Live broker type wired for Vercel Functions.
pub type LiveBroker = Broker<HttpJwksProvider, PemSigner, HttpGitHubApi, VercelBlobAuditSink>;

/// Configuration for [`Broker`].
#[derive(Debug, Clone)]
pub struct BrokerConfig {
    /// Numeric GitHub App ID.
    pub app_id: u64,
    /// OIDC validation parameters (`iss`, `aud`, skew, max age).
    pub oidc: OidcConfig,
    /// Required GitHub deployment environment (`fact-agents`).
    pub allowed_environment: String,
}

impl BrokerConfig {
    /// Builds a configuration with pinned GitHub Actions issuer and default environment.
    #[must_use]
    pub fn new(app_id: u64, audience: String) -> Self {
        Self {
            app_id,
            oidc: OidcConfig {
                issuer: DEFAULT_OIDC_ISSUER.to_owned(),
                audience,
                clock_skew_secs: 60,
                max_token_age_secs: 3600,
            },
            allowed_environment: DEFAULT_ALLOWED_ENVIRONMENT.to_owned(),
        }
    }
}

/// Builds a [`LiveBroker`] from the Vercel runtime environment variables.
///
/// Required environment variables:
/// - `FACT_GITHUB_APP_ID`: numeric GitHub App ID
/// - `FACT_GITHUB_APP_PRIVATE_KEY`: RSA private key PEM (Vercel sensitive env var, never logged)
/// - `FACT_BROKER_AUDIENCE`: canonical broker URL (`https://broker.fact.liatr.io`)
/// - `BLOB_READ_WRITE_TOKEN`: private Vercel Blob store read-write token
pub fn live_broker_from_env() -> Result<LiveBroker, String> {
    let app_id: u64 = env::var("FACT_GITHUB_APP_ID")
        .map_err(|_| "FACT_GITHUB_APP_ID is required".to_owned())?
        .trim()
        .parse()
        .map_err(|_| "FACT_GITHUB_APP_ID must be a positive integer".to_owned())?;
    let pem = Zeroizing::new(
        env::var("FACT_GITHUB_APP_PRIVATE_KEY")
            .map_err(|_| "FACT_GITHUB_APP_PRIVATE_KEY is required".to_owned())?,
    );
    let audience = env::var("FACT_BROKER_AUDIENCE")
        .map_err(|_| "FACT_BROKER_AUDIENCE is required (canonical broker URL)".to_owned())?;
    if audience.trim().is_empty() {
        return Err("FACT_BROKER_AUDIENCE cannot be empty".to_owned());
    }
    let blob_token =
        Zeroizing::new(env::var("BLOB_READ_WRITE_TOKEN").map_err(|_| {
            "BLOB_READ_WRITE_TOKEN is required for Vercel Blob audit log".to_owned()
        })?);
    if blob_token.trim().is_empty() {
        return Err("BLOB_READ_WRITE_TOKEN cannot be empty".to_owned());
    }

    let github_api_url =
        env::var("FACT_GITHUB_API_URL").unwrap_or_else(|_| DEFAULT_GITHUB_API_URL.to_owned());
    let oidc_issuer =
        env::var("FACT_OIDC_ISSUER").unwrap_or_else(|_| DEFAULT_OIDC_ISSUER.to_owned());
    let oidc_jwks_url =
        env::var("FACT_OIDC_JWKS_URL").unwrap_or_else(|_| DEFAULT_OIDC_JWKS_URL.to_owned());
    let allowed_environment = env::var("FACT_ALLOWED_ENVIRONMENT")
        .unwrap_or_else(|_| DEFAULT_ALLOWED_ENVIRONMENT.to_owned());
    let blob_api_url =
        env::var("FACT_BLOB_API_URL").unwrap_or_else(|_| DEFAULT_BLOB_API_URL.to_owned());

    let signer = PemSigner::from_pem(&pem)
        .map_err(|err| format!("FACT_GITHUB_APP_PRIVATE_KEY invalid: {err}"))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| format!("failed to build HTTP client: {err}"))?;

    let mut config = BrokerConfig::new(app_id, audience.trim().to_owned());
    config.oidc.issuer = oidc_issuer;
    config.allowed_environment = allowed_environment;

    let jwks = HttpJwksProvider::new(oidc_jwks_url, client.clone());
    let github = HttpGitHubApi::new(&github_api_url, client.clone());
    let audit = VercelBlobAuditSink::new(&blob_api_url, blob_token, client);
    Ok(Broker::new(config, jwks, signer, github, audit))
}

/// Request body for `POST /token`.
///
/// `deny_unknown_fields` enforces Rule 1: any caller-supplied repository/scope field is rejected.
#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenRequest {
    /// When true, narrows the workflow's permissions strictly to read-only.
    #[serde(default)]
    pub read_only: bool,
}

/// Successful response from `POST /token`.
#[derive(Serialize)]
pub struct TokenResponse {
    /// Scoped 1-hour GitHub App installation token.
    #[serde(serialize_with = "serialize_zeroizing")]
    pub token: Zeroizing<String>,
    /// RFC 3339 expiration timestamp.
    pub expires_at: String,
    /// Exact permissions granted by the broker.
    pub permissions: BTreeMap<String, String>,
}

fn serialize_zeroizing<S: serde::Serializer>(
    value: &Zeroizing<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value.as_str())
}

impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("permissions", &self.permissions)
            .finish()
    }
}

/// Errors returned by [`Broker::exchange`].
#[derive(Debug, Error)]
pub enum BrokerError {
    /// Bad request (e.g. caller attempted to specify a repository/scope parameter).
    #[error("{0}")]
    BadRequest(String),
    /// OIDC JWT authentication failed.
    #[error(transparent)]
    Unauthorized(#[from] OidcError),
    /// Verified token violated broker policy or the app is not installed on this repo.
    #[error("{0}")]
    Forbidden(String),
    /// Upstream signing or GitHub API failure.
    #[error("{0}")]
    Upstream(String),
}

impl BrokerError {
    /// HTTP status code corresponding to this error.
    #[must_use]
    pub fn status_code(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::Unauthorized(_) => 401,
            Self::Forbidden(_) => 403,
            Self::Upstream(_) => 502,
        }
    }
}

/// Stateless OIDC-to-GitHub-App token broker.
pub struct Broker<J, S, G, A> {
    config: BrokerConfig,
    jwks: J,
    signer: S,
    github: G,
    audit: A,
}

impl<J, S, G, A> fmt::Debug for Broker<J, S, G, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Broker")
            .field("app_id", &self.config.app_id)
            .field("audience", &self.config.oidc.audience)
            .field("allowed_environment", &self.config.allowed_environment)
            .finish_non_exhaustive()
    }
}

impl<J, S, G, A> Broker<J, S, G, A>
where
    J: JwksProvider,
    S: AppSigner,
    G: GitHubApi,
    A: AuditSink,
{
    /// Creates a new broker instance.
    #[must_use]
    pub fn new(config: BrokerConfig, jwks: J, signer: S, github: G, audit: A) -> Self {
        Self {
            config,
            jwks,
            signer,
            github,
            audit,
        }
    }

    /// Exchanges a GitHub Actions OIDC JWT for a single-repository, least-privilege installation
    /// token at the current wall-clock time.
    pub async fn exchange(
        &self,
        oidc_jwt: &str,
        request: TokenRequest,
    ) -> Result<TokenResponse, BrokerError> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.exchange_at(oidc_jwt, request, now).await
    }

    /// Exchanges a GitHub Actions OIDC JWT at an explicit Unix timestamp (used by tests).
    pub async fn exchange_at(
        &self,
        oidc_jwt: &str,
        request: TokenRequest,
        now_secs: u64,
    ) -> Result<TokenResponse, BrokerError> {
        let claims = match verify_jwt(oidc_jwt, &self.jwks, &self.config.oidc, now_secs).await {
            Ok(claims) => claims,
            Err(err) => {
                self.record_reject(now_secs, None, None, oidc_reason(&err))
                    .await;
                return Err(BrokerError::Unauthorized(err));
            }
        };

        if let Err(err) = precheck_claims(&claims, &self.config.allowed_environment) {
            self.record_reject(now_secs, Some(&claims), None, err.reason_code())
                .await;
            return Err(BrokerError::Forbidden(err.to_string()));
        }

        let app_jwt = match self.signer.sign_app_jwt(self.config.app_id, now_secs).await {
            Ok(jwt) => jwt,
            Err(err) => {
                self.record_reject(now_secs, Some(&claims), None, signer_reason(&err))
                    .await;
                return Err(BrokerError::Upstream(err.to_string()));
            }
        };

        let installation = self
            .map_github_result(
                self.github
                    .find_installation(
                        app_jwt.as_str(),
                        claims.repository_owner_id,
                        claims.repository.as_deref(),
                    )
                    .await,
                now_secs,
                &claims,
                None,
                "app_not_installed",
            )
            .await?;

        let repo = self
            .map_github_result(
                self.github
                    .get_repository_by_id(app_jwt.as_str(), installation.id, claims.repository_id)
                    .await,
                now_secs,
                &claims,
                Some(installation.id),
                "repo_not_installed",
            )
            .await?;

        let permissions =
            match authorize_workflow(&claims, &repo, installation.account_id, request.read_only) {
                Ok(perms) => perms,
                Err(err) => {
                    self.record_reject(
                        now_secs,
                        Some(&claims),
                        Some(installation.id),
                        err.reason_code(),
                    )
                    .await;
                    return Err(BrokerError::Forbidden(err.to_string()));
                }
            };

        let minted = self
            .map_github_result(
                self.github
                    .create_installation_token(
                        app_jwt.as_str(),
                        installation.id,
                        repo.id,
                        &permissions,
                    )
                    .await,
                now_secs,
                &claims,
                Some(installation.id),
                "repo_not_installed",
            )
            .await?;

        self.audit
            .record(&AuditEvent {
                event: AuditEvent::EVENT_NAME,
                timestamp: now_secs,
                outcome: AuditOutcome::Granted,
                reason: None,
                repository_id: Some(repo.id),
                repository_owner_id: Some(repo.owner_id),
                job_workflow_ref: Some(claims.job_workflow_ref),
                run_id: claims.run_id,
                environment: claims.environment,
                installation_id: Some(installation.id),
                permissions: permissions.clone(),
            })
            .await;

        Ok(TokenResponse {
            token: minted.token,
            expires_at: minted.expires_at,
            permissions,
        })
    }

    async fn map_github_result<T>(
        &self,
        result: Result<T, GitHubApiError>,
        now_secs: u64,
        claims: &VerifiedClaims,
        installation_id: Option<u64>,
        not_installed_reason: &str,
    ) -> Result<T, BrokerError> {
        match result {
            Ok(value) => Ok(value),
            Err(GitHubApiError::NotInstalled) => {
                self.record_reject(
                    now_secs,
                    Some(claims),
                    installation_id,
                    not_installed_reason,
                )
                .await;
                Err(BrokerError::Forbidden(
                    GitHubApiError::NotInstalled.to_string(),
                ))
            }
            Err(GitHubApiError::Upstream(msg)) => {
                self.record_reject(
                    now_secs,
                    Some(claims),
                    installation_id,
                    "github_upstream_error",
                )
                .await;
                Err(BrokerError::Upstream(msg))
            }
        }
    }

    /// Records a bad-request rejection before OIDC verification (for HTTP layer auditing).
    pub async fn record_bad_request(&self, reason: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.record_reject(now, None, None, reason).await;
    }

    async fn record_reject(
        &self,
        timestamp: u64,
        claims: Option<&VerifiedClaims>,
        installation_id: Option<u64>,
        reason: &str,
    ) {
        self.audit
            .record(&AuditEvent {
                event: AuditEvent::EVENT_NAME,
                timestamp,
                outcome: AuditOutcome::Rejected,
                reason: Some(reason.to_owned()),
                repository_id: claims.map(|c| c.repository_id),
                repository_owner_id: claims.map(|c| c.repository_owner_id),
                job_workflow_ref: claims.map(|c| c.job_workflow_ref.clone()),
                run_id: claims.and_then(|c| c.run_id.clone()),
                environment: claims.and_then(|c| c.environment.clone()),
                installation_id,
                permissions: BTreeMap::new(),
            })
            .await;
    }
}

fn oidc_reason(err: &OidcError) -> &'static str {
    match err {
        OidcError::Malformed => "oidc_malformed",
        OidcError::UnsupportedAlg => "oidc_unsupported_alg",
        OidcError::UnknownKey => "oidc_unknown_key",
        OidcError::InvalidSignature => "oidc_invalid_signature",
        OidcError::InvalidIssuer => "oidc_invalid_issuer",
        OidcError::InvalidAudience => "oidc_invalid_audience",
        OidcError::Expired => "oidc_expired",
        OidcError::NotYetValid => "oidc_not_yet_valid",
        OidcError::InvalidIssuedAt => "oidc_invalid_iat",
        OidcError::InvalidIdentityClaim => "oidc_invalid_identity_claim",
        OidcError::JwksFetch(_) => "oidc_jwks_fetch_failed",
    }
}

fn signer_reason(err: &SignerError) -> &'static str {
    match err {
        SignerError::InvalidKey => "signer_invalid_key",
        SignerError::Sign(_) => "signer_error",
    }
}

/// Ensures [`PolicyError`] stays referenced cleanly across public exports.
pub type BrokerPolicyError = PolicyError;
