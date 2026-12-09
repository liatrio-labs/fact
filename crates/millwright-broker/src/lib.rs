//! OIDC token broker for the `millwright` GitHub App (`docs/specs/0010-github-identity-broker.md`).

pub mod audit;
pub mod github;
pub mod oidc;
pub mod policy;
pub mod server;
pub mod signer;

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::audit::{AuditEvent, AuditOutcome, AuditSink};
use crate::github::{GitHubApi, GitHubApiError};
use crate::oidc::{JwksProvider, OidcConfig, OidcError, VerifiedClaims, verify_jwt};
use crate::policy::{
    DEFAULT_ALLOWED_ENVIRONMENT, PolicyError, authorize_workflow, precheck_claims,
};
use crate::signer::{AppSigner, SignerError};

/// Configuration for [`Broker`].
#[derive(Debug, Clone)]
pub struct BrokerConfig {
    /// Numeric GitHub App ID.
    pub app_id: u64,
    /// OIDC validation parameters (`iss`, `aud`, skew, max age).
    pub oidc: OidcConfig,
    /// Required GitHub deployment environment (`mw-agents`).
    pub allowed_environment: String,
}

impl BrokerConfig {
    /// Builds a configuration with pinned GitHub Actions issuer and default environment.
    #[must_use]
    pub fn new(app_id: u64, audience: String) -> Self {
        Self {
            app_id,
            oidc: OidcConfig {
                issuer: oidc::DEFAULT_OIDC_ISSUER.to_owned(),
                audience,
                clock_skew_secs: 60,
                max_token_age_secs: 3600,
            },
            allowed_environment: DEFAULT_ALLOWED_ENVIRONMENT.to_owned(),
        }
    }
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
                self.record_reject(now_secs, None, None, oidc_reason(&err));
                return Err(BrokerError::Unauthorized(err));
            }
        };

        if let Err(err) = precheck_claims(&claims, &self.config.allowed_environment) {
            self.record_reject(now_secs, Some(&claims), None, err.reason_code());
            return Err(BrokerError::Forbidden(err.to_string()));
        }

        let app_jwt = match self.signer.sign_app_jwt(self.config.app_id, now_secs).await {
            Ok(jwt) => jwt,
            Err(err) => {
                self.record_reject(now_secs, Some(&claims), None, signer_reason(&err));
                return Err(BrokerError::Upstream(err.to_string()));
            }
        };

        let installation = self.map_github_result(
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
        )?;

        let repo = self.map_github_result(
            self.github
                .get_repository_by_id(app_jwt.as_str(), installation.id, claims.repository_id)
                .await,
            now_secs,
            &claims,
            Some(installation.id),
            "repo_not_installed",
        )?;

        let permissions =
            match authorize_workflow(&claims, &repo, installation.account_id, request.read_only) {
                Ok(perms) => perms,
                Err(err) => {
                    self.record_reject(
                        now_secs,
                        Some(&claims),
                        Some(installation.id),
                        err.reason_code(),
                    );
                    return Err(BrokerError::Forbidden(err.to_string()));
                }
            };

        let minted = self.map_github_result(
            self.github
                .create_installation_token(app_jwt.as_str(), installation.id, repo.id, &permissions)
                .await,
            now_secs,
            &claims,
            Some(installation.id),
            "repo_not_installed",
        )?;

        self.audit.record(&AuditEvent {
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
        });

        Ok(TokenResponse {
            token: minted.token,
            expires_at: minted.expires_at,
            permissions,
        })
    }

    fn map_github_result<T>(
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
                );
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
                );
                Err(BrokerError::Upstream(msg))
            }
        }
    }

    /// Records a bad-request rejection before OIDC verification (for HTTP layer auditing).
    pub fn record_bad_request(&self, reason: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.record_reject(now, None, None, reason);
    }

    fn record_reject(
        &self,
        timestamp: u64,
        claims: Option<&VerifiedClaims>,
        installation_id: Option<u64>,
        reason: &str,
    ) {
        self.audit.record(&AuditEvent {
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
        });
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
