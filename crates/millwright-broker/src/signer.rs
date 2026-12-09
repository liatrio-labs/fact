//! GitHub App JWT signing via Google Cloud KMS (production) or local RSA PEM (dev/test).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeyPair;
use aws_lc_rs::signature::RSA_PKCS1_SHA256;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::RwLock;
use zeroize::Zeroizing;

/// Errors returned while signing a GitHub App JWT.
#[derive(Debug, Error)]
pub enum SignerError {
    /// Local PEM key is invalid.
    #[error("invalid RSA private key PEM")]
    InvalidKey,
    /// Signing failed locally or in Cloud KMS.
    #[error("failed to sign GitHub App JWT: {0}")]
    Sign(String),
}

/// Signs RS256 GitHub App JWTs without exposing the private key to callers.
pub trait AppSigner: Send + Sync {
    /// Produces a short-lived GitHub App JWT for `app_id` valid around `now_secs`.
    fn sign_app_jwt(
        &self,
        app_id: u64,
        now_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Zeroizing<String>, SignerError>> + Send + '_>>;
}

fn app_jwt_signing_input(app_id: u64, now_secs: u64) -> String {
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        serde_json::json!({
            "iat": now_secs.saturating_sub(60),
            "exp": now_secs.saturating_add(540),
            "iss": app_id.to_string(),
        })
        .to_string(),
    );
    format!("{header}.{claims}")
}

/// Signs GitHub App JWTs using Google Cloud KMS (`RSA_SIGN_PKCS1_2048_SHA256`).
pub struct KmsSigner {
    key_version: String,
    client: reqwest::Client,
    kms_base_url: String,
    metadata_token_url: String,
    token_cache: Arc<RwLock<Option<CachedMetadataToken>>>,
}

impl fmt::Debug for KmsSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KmsSigner")
            .field("key_version", &self.key_version)
            .field("kms_base_url", &self.kms_base_url)
            .finish_non_exhaustive()
    }
}

struct CachedMetadataToken {
    access_token: Zeroizing<String>,
    expires_at: Instant,
}

#[derive(Deserialize)]
struct MetadataTokenResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Serialize)]
struct KmsSignRequest<'a> {
    digest: KmsDigest<'a>,
}

#[derive(Serialize)]
struct KmsDigest<'a> {
    sha256: &'a str,
}

#[derive(Deserialize)]
struct KmsSignResponse {
    signature: String,
}

impl KmsSigner {
    /// Creates a Cloud KMS signer for `key_version` (full `projects/.../cryptoKeyVersions/...` name).
    #[must_use]
    pub fn new(key_version: String, client: reqwest::Client) -> Self {
        Self {
            key_version,
            client,
            kms_base_url: "https://cloudkms.googleapis.com".to_owned(),
            metadata_token_url: "http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token".to_owned(),
            token_cache: Arc::new(RwLock::new(None)),
        }
    }

    async fn access_token(&self) -> Result<Zeroizing<String>, SignerError> {
        {
            let guard = self.token_cache.read().await;
            if let Some(entry) = guard.as_ref()
                && Instant::now() + Duration::from_secs(60) < entry.expires_at
            {
                return Ok(entry.access_token.clone());
            }
        }

        let response = self
            .client
            .get(&self.metadata_token_url)
            .header("Metadata-Flavor", "Google")
            .send()
            .await
            .map_err(|err| SignerError::Sign(format!("metadata token request: {err}")))?;
        if !response.status().is_success() {
            return Err(SignerError::Sign(format!(
                "metadata server returned HTTP {}",
                response.status().as_u16()
            )));
        }
        let body: MetadataTokenResponse = response
            .json()
            .await
            .map_err(|err| SignerError::Sign(format!("metadata token decode: {err}")))?;

        let token = Zeroizing::new(body.access_token);
        let expires_at = Instant::now() + Duration::from_secs(body.expires_in);
        {
            let mut guard = self.token_cache.write().await;
            *guard = Some(CachedMetadataToken {
                access_token: token.clone(),
                expires_at,
            });
        }
        Ok(token)
    }
}

impl AppSigner for KmsSigner {
    fn sign_app_jwt(
        &self,
        app_id: u64,
        now_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Zeroizing<String>, SignerError>> + Send + '_>> {
        Box::pin(async move {
            let signing_input = app_jwt_signing_input(app_id, now_secs);
            let digest = Sha256::digest(signing_input.as_bytes());
            let digest_b64 = STANDARD.encode(digest);
            let access_token = self.access_token().await?;

            let url = format!(
                "{}/v1/{}:asymmetricSign",
                self.kms_base_url.trim_end_matches('/'),
                self.key_version.trim_start_matches('/')
            );
            let response = self
                .client
                .post(&url)
                .bearer_auth(access_token.as_str())
                .json(&KmsSignRequest {
                    digest: KmsDigest {
                        sha256: &digest_b64,
                    },
                })
                .send()
                .await
                .map_err(|err| SignerError::Sign(format!("KMS asymmetricSign: {err}")))?;
            if !response.status().is_success() {
                return Err(SignerError::Sign(format!(
                    "KMS asymmetricSign returned HTTP {}",
                    response.status().as_u16()
                )));
            }
            let body: KmsSignResponse = response
                .json()
                .await
                .map_err(|err| SignerError::Sign(format!("KMS response decode: {err}")))?;
            let sig_bytes = STANDARD
                .decode(body.signature.trim())
                .map_err(|_| SignerError::Sign("invalid base64 signature from KMS".to_owned()))?;
            Ok(Zeroizing::new(format!(
                "{signing_input}.{}",
                URL_SAFE_NO_PAD.encode(sig_bytes)
            )))
        })
    }
}

/// Local RSA PEM signer for tests and local development (never used in Cloud Run production).
pub struct LocalPemSigner {
    key: Arc<KeyPair>,
}

impl fmt::Debug for LocalPemSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalPemSigner")
            .field("key", &"[redacted]")
            .finish()
    }
}

impl LocalPemSigner {
    /// Parses a PKCS#1 (`RSA PRIVATE KEY`) or PKCS#8 (`PRIVATE KEY`) PEM string.
    pub fn from_pem(pem: &str) -> Result<Self, SignerError> {
        let start = pem.find("-----BEGIN ").ok_or(SignerError::InvalidKey)?;
        let rest = &pem[start + "-----BEGIN ".len()..];
        let (label, rest) = rest.split_once("-----").ok_or(SignerError::InvalidKey)?;
        let end = rest.find("-----END ").ok_or(SignerError::InvalidKey)?;
        let body: String = rest[..end].split_whitespace().collect();
        let der = Zeroizing::new(STANDARD.decode(body).map_err(|_| SignerError::InvalidKey)?);
        let key = match label {
            "RSA PRIVATE KEY" => KeyPair::from_der(&der),
            "PRIVATE KEY" => KeyPair::from_pkcs8(&der),
            _ => return Err(SignerError::InvalidKey),
        }
        .map_err(|_| SignerError::InvalidKey)?;
        Ok(Self { key: Arc::new(key) })
    }
}

impl AppSigner for LocalPemSigner {
    fn sign_app_jwt(
        &self,
        app_id: u64,
        now_secs: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Zeroizing<String>, SignerError>> + Send + '_>> {
        Box::pin(async move {
            let signing_input = app_jwt_signing_input(app_id, now_secs);
            let mut signature = vec![0_u8; self.key.public_modulus_len()];
            self.key
                .sign(
                    &RSA_PKCS1_SHA256,
                    &SystemRandom::new(),
                    signing_input.as_bytes(),
                    &mut signature,
                )
                .map_err(|_| SignerError::Sign("RSA signing failed".to_owned()))?;
            Ok(Zeroizing::new(format!(
                "{signing_input}.{}",
                URL_SAFE_NO_PAD.encode(signature)
            )))
        })
    }
}
