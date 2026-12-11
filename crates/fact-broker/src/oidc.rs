//! GitHub Actions OIDC JWT verification against GitHub's JWKS.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aws_lc_rs::rsa::PublicKeyComponents;
use aws_lc_rs::signature::RSA_PKCS1_2048_8192_SHA256;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::RwLock;

/// Default pinned GitHub Actions OIDC issuer.
pub const DEFAULT_OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";

/// Default GitHub Actions JWKS endpoint.
pub const DEFAULT_OIDC_JWKS_URL: &str =
    "https://token.actions.githubusercontent.com/.well-known/jwks";

/// Validation parameters for OIDC tokens.
#[derive(Debug, Clone)]
pub struct OidcConfig {
    /// Expected `iss` claim (pinned to GitHub Actions).
    pub issuer: String,
    /// Expected `aud` claim (equal to the broker URL).
    pub audience: String,
    /// Allowed clock skew in seconds for `exp`, `nbf`, and `iat`.
    pub clock_skew_secs: u64,
    /// Maximum accepted age (`now - iat`) in seconds.
    pub max_token_age_secs: u64,
}

/// Verified claims extracted from a GitHub Actions OIDC JWT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedClaims {
    /// Numeric repository ID (`repository_id`).
    pub repository_id: u64,
    /// Numeric repository owner ID (`repository_owner_id`).
    pub repository_owner_id: u64,
    /// Informational `owner/repo` string from the JWT (never trusted over `repository_id`).
    pub repository: Option<String>,
    /// `job_workflow_ref` claim (`<owner>/<repo>/.github/workflows/<file>@<ref>`).
    pub job_workflow_ref: String,
    /// `ref` claim (`refs/heads/...`, `refs/pull/...`, etc.).
    pub ref_name: String,
    /// `event_name` claim (`issues`, `pull_request_target`, `workflow_dispatch`, etc.).
    pub event_name: String,
    /// `environment` claim (must be `fact-agents`).
    pub environment: Option<String>,
    /// `head_ref` claim (non-empty for pull-request events).
    pub head_ref: Option<String>,
    /// `head_repository_id` claim when present.
    pub head_repository_id: Option<u64>,
    /// `run_id` claim for audit logging.
    pub run_id: Option<String>,
}

/// A single RSA JSON Web Key from a JWKS document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwk {
    /// Key type (must be `"RSA"`).
    pub kty: String,
    /// Optional key ID matching the JWT header `kid`.
    #[serde(default)]
    pub kid: Option<String>,
    /// Optional algorithm (if present, must be `"RS256"`).
    #[serde(default)]
    pub alg: Option<String>,
    /// Base64url-encoded RSA modulus.
    #[serde(default)]
    pub n: Option<String>,
    /// Base64url-encoded RSA exponent.
    #[serde(default)]
    pub e: Option<String>,
}

/// A JSON Web Key Set.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JwkSet {
    /// The keys in the set.
    pub keys: Vec<Jwk>,
}

/// Why OIDC JWT verification failed.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum OidcError {
    /// Token structure or base64/JSON encoding is invalid.
    #[error("malformed OIDC token")]
    Malformed,
    /// Header uses an unsupported signing algorithm.
    #[error("unsupported JWT algorithm")]
    UnsupportedAlg,
    /// No matching RSA public key was found in the JWKS.
    #[error("unknown signing key")]
    UnknownKey,
    /// Signature verification failed.
    #[error("invalid OIDC token signature")]
    InvalidSignature,
    /// `iss` did not match the pinned issuer.
    #[error("untrusted OIDC issuer")]
    InvalidIssuer,
    /// `aud` did not match the broker URL.
    #[error("invalid OIDC audience")]
    InvalidAudience,
    /// `exp` is in the past.
    #[error("expired OIDC token")]
    Expired,
    /// `nbf` is in the future.
    #[error("OIDC token is not yet valid")]
    NotYetValid,
    /// `iat` is in the future or older than the allowed maximum age.
    #[error("invalid OIDC issued-at timestamp")]
    InvalidIssuedAt,
    /// Required repository ID or owner ID claim is missing or non-numeric.
    #[error("missing or invalid repository identity claim")]
    InvalidIdentityClaim,
    /// Fetching the JWKS upstream failed.
    #[error("failed to load OIDC JWKS: {0}")]
    JwksFetch(String),
}

/// Source of JSON Web Keys for verifying GitHub Actions OIDC tokens.
pub trait JwksProvider: Send + Sync {
    /// Returns the current JWKS. If `force_refresh` is true, bypasses any cache when allowed.
    fn get_jwks(
        &self,
        force_refresh: bool,
    ) -> Pin<Box<dyn Future<Output = Result<JwkSet, OidcError>> + Send + '_>>;
}

/// HTTP-backed JWKS cache for GitHub Actions OIDC keys.
pub struct HttpJwksProvider {
    url: String,
    client: reqwest::Client,
    cache: Arc<RwLock<Option<CachedJwks>>>,
    ttl: Duration,
    min_refresh_interval: Duration,
}

impl fmt::Debug for HttpJwksProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpJwksProvider")
            .field("url", &self.url)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

struct CachedJwks {
    jwks: JwkSet,
    fetched_at: Instant,
}

impl HttpJwksProvider {
    /// Creates a new HTTP JWKS provider with a 15-minute cache TTL.
    #[must_use]
    pub fn new(url: String, client: reqwest::Client) -> Self {
        Self {
            url,
            client,
            cache: Arc::new(RwLock::new(None)),
            ttl: Duration::from_secs(900),
            min_refresh_interval: Duration::from_secs(30),
        }
    }
}

impl JwksProvider for HttpJwksProvider {
    fn get_jwks(
        &self,
        force_refresh: bool,
    ) -> Pin<Box<dyn Future<Output = Result<JwkSet, OidcError>> + Send + '_>> {
        Box::pin(async move {
            {
                let guard = self.cache.read().await;
                if let Some(entry) = guard.as_ref() {
                    let age = entry.fetched_at.elapsed();
                    let fresh = age < self.ttl;
                    let refresh_throttled = force_refresh && age < self.min_refresh_interval;
                    if (!force_refresh && fresh) || refresh_throttled {
                        return Ok(entry.jwks.clone());
                    }
                }
            }

            let response = self
                .client
                .get(&self.url)
                .send()
                .await
                .map_err(|err| OidcError::JwksFetch(err.to_string()))?;
            if !response.status().is_success() {
                return Err(OidcError::JwksFetch(format!(
                    "HTTP {}",
                    response.status().as_u16()
                )));
            }
            let jwks: JwkSet = response
                .json()
                .await
                .map_err(|err| OidcError::JwksFetch(err.to_string()))?;

            {
                let mut guard = self.cache.write().await;
                *guard = Some(CachedJwks {
                    jwks: jwks.clone(),
                    fetched_at: Instant::now(),
                });
            }
            Ok(jwks)
        })
    }
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    kid: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawAudience {
    Single(String),
    Multiple(Vec<String>),
}

impl RawAudience {
    fn contains(&self, expected: &str) -> bool {
        match self {
            Self::Single(aud) => aud == expected,
            Self::Multiple(list) => list.iter().any(|aud| aud == expected),
        }
    }
}

#[derive(Deserialize)]
struct RawClaims {
    iss: String,
    aud: RawAudience,
    exp: u64,
    #[serde(default)]
    nbf: Option<u64>,
    iat: u64,
    repository_id: String,
    repository_owner_id: String,
    #[serde(default)]
    repository: Option<String>,
    job_workflow_ref: String,
    #[serde(rename = "ref")]
    ref_name: String,
    event_name: String,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default)]
    head_ref: Option<String>,
    #[serde(default)]
    head_repository_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
}

/// Verifies a GitHub Actions OIDC JWT against the JWKS and [`OidcConfig`].
pub async fn verify_jwt<J: JwksProvider>(
    token: &str,
    jwks_provider: &J,
    config: &OidcConfig,
    now_secs: u64,
) -> Result<VerifiedClaims, OidcError> {
    let mut parts = token.split('.');
    let header_b64 = parts.next().ok_or(OidcError::Malformed)?;
    let claims_b64 = parts.next().ok_or(OidcError::Malformed)?;
    let sig_b64 = parts.next().ok_or(OidcError::Malformed)?;
    if parts.next().is_some()
        || header_b64.is_empty()
        || claims_b64.is_empty()
        || sig_b64.is_empty()
    {
        return Err(OidcError::Malformed);
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64)
        .map_err(|_| OidcError::Malformed)?;
    let header: JwtHeader =
        serde_json::from_slice(&header_bytes).map_err(|_| OidcError::Malformed)?;
    if header.alg != "RS256" {
        return Err(OidcError::UnsupportedAlg);
    }

    let signature = URL_SAFE_NO_PAD
        .decode(sig_b64)
        .map_err(|_| OidcError::Malformed)?;
    let signing_input = format!("{header_b64}.{claims_b64}");

    let jwks = jwks_provider.get_jwks(false).await?;
    let key = if let Some(key) = select_key(&jwks, header.kid.as_deref()) {
        key
    } else {
        let refreshed = jwks_provider.get_jwks(true).await?;
        select_key(&refreshed, header.kid.as_deref()).ok_or(OidcError::UnknownKey)?
    };
    verify_rsa_signature(&key, signing_input.as_bytes(), &signature)?;

    let claims_bytes = URL_SAFE_NO_PAD
        .decode(claims_b64)
        .map_err(|_| OidcError::Malformed)?;
    let raw: RawClaims = serde_json::from_slice(&claims_bytes).map_err(|_| OidcError::Malformed)?;

    if raw.iss != config.issuer {
        return Err(OidcError::InvalidIssuer);
    }
    if !raw.aud.contains(&config.audience) {
        return Err(OidcError::InvalidAudience);
    }
    if raw.exp <= now_secs.saturating_sub(config.clock_skew_secs) {
        return Err(OidcError::Expired);
    }
    if let Some(nbf) = raw.nbf
        && nbf > now_secs.saturating_add(config.clock_skew_secs)
    {
        return Err(OidcError::NotYetValid);
    }
    if raw.iat > now_secs.saturating_add(config.clock_skew_secs) {
        return Err(OidcError::InvalidIssuedAt);
    }
    if now_secs.saturating_sub(raw.iat)
        > config
            .max_token_age_secs
            .saturating_add(config.clock_skew_secs)
    {
        return Err(OidcError::InvalidIssuedAt);
    }

    let repository_id = parse_positive_id(&raw.repository_id)?;
    let repository_owner_id = parse_positive_id(&raw.repository_owner_id)?;
    let head_repository_id = match raw.head_repository_id.as_deref() {
        None | Some("") => None,
        Some(id) => Some(parse_positive_id(id)?),
    };

    Ok(VerifiedClaims {
        repository_id,
        repository_owner_id,
        repository: raw.repository,
        job_workflow_ref: raw.job_workflow_ref,
        ref_name: raw.ref_name,
        event_name: raw.event_name,
        environment: raw.environment,
        head_ref: raw.head_ref,
        head_repository_id,
        run_id: raw.run_id,
    })
}

fn parse_positive_id(value: &str) -> Result<u64, OidcError> {
    let parsed: u64 = value.parse().map_err(|_| OidcError::InvalidIdentityClaim)?;
    if parsed == 0 {
        return Err(OidcError::InvalidIdentityClaim);
    }
    Ok(parsed)
}

fn select_key(jwks: &JwkSet, kid: Option<&str>) -> Option<Jwk> {
    jwks.keys
        .iter()
        .find(|key| {
            key.kty == "RSA"
                && key.alg.as_deref().is_none_or(|alg| alg == "RS256")
                && match kid {
                    Some(wanted) => key.kid.as_deref() == Some(wanted),
                    None => true,
                }
        })
        .cloned()
}

fn verify_rsa_signature(key: &Jwk, message: &[u8], signature: &[u8]) -> Result<(), OidcError> {
    let n_b64 = key.n.as_deref().ok_or(OidcError::UnknownKey)?;
    let e_b64 = key.e.as_deref().ok_or(OidcError::UnknownKey)?;
    let n = URL_SAFE_NO_PAD
        .decode(n_b64)
        .map_err(|_| OidcError::UnknownKey)?;
    let e = URL_SAFE_NO_PAD
        .decode(e_b64)
        .map_err(|_| OidcError::UnknownKey)?;
    let public_key = PublicKeyComponents { n, e };
    public_key
        .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature)
        .map_err(|_| OidcError::InvalidSignature)
}
