//! GitHub App JWT signing using an RSA private key loaded from a runtime environment variable.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeyPair;
use aws_lc_rs::signature::RSA_PKCS1_SHA256;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use thiserror::Error;
use zeroize::Zeroizing;

/// Errors returned while signing a GitHub App JWT.
#[derive(Debug, Error)]
pub enum SignerError {
    /// Private key PEM is missing, malformed, or unsupported.
    #[error("invalid RSA private key PEM")]
    InvalidKey,
    /// Signing failed.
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

/// RSA PEM signer backed by `FACT_GITHUB_APP_PRIVATE_KEY` at runtime.
pub struct PemSigner {
    key: Arc<KeyPair>,
}

impl fmt::Debug for PemSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PemSigner")
            .field("key", &"[redacted]")
            .finish()
    }
}

impl PemSigner {
    /// Parses a PKCS#1 (`RSA PRIVATE KEY`) or PKCS#8 (`PRIVATE KEY`) PEM string.
    ///
    /// Also accepts single-line environment values where newlines were escaped as `\n`.
    pub fn from_pem(pem: &str) -> Result<Self, SignerError> {
        let normalized = if !pem.contains('\n') && pem.contains("\\n") {
            Zeroizing::new(pem.replace("\\n", "\n"))
        } else {
            Zeroizing::new(pem.to_owned())
        };
        let start = normalized
            .find("-----BEGIN ")
            .ok_or(SignerError::InvalidKey)?;
        let rest = &normalized[start + "-----BEGIN ".len()..];
        let (label, rest) = rest.split_once("-----").ok_or(SignerError::InvalidKey)?;
        let end = rest.find("-----END ").ok_or(SignerError::InvalidKey)?;
        let body: Zeroizing<String> = Zeroizing::new(rest[..end].split_whitespace().collect());
        let der = Zeroizing::new(
            STANDARD
                .decode(body.as_str())
                .map_err(|_| SignerError::InvalidKey)?,
        );
        let key = match label {
            "RSA PRIVATE KEY" => KeyPair::from_der(&der),
            "PRIVATE KEY" => KeyPair::from_pkcs8(&der),
            _ => return Err(SignerError::InvalidKey),
        }
        .map_err(|_| SignerError::InvalidKey)?;
        Ok(Self { key: Arc::new(key) })
    }
}

impl AppSigner for PemSigner {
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
