//! Append-only JSON audit logging for token mint attempts backed by private Vercel Blob.
//!
//! By design, [`AuditEvent`] has no field for the minted token, OIDC JWT, or app private key so
//! secrets cannot leak into audit records.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::future::Future;
use std::io::{self, Write as _};
use std::pin::Pin;

use aws_lc_rs::rand::{SecureRandom as _, SystemRandom};
use serde::Serialize;
use thiserror::Error;
use zeroize::Zeroizing;

/// Default Vercel Blob API base URL.
pub const DEFAULT_BLOB_API_URL: &str = "https://vercel.com/api/blob";

const BLOB_API_VERSION: &str = "13";

/// Outcome of a token mint attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    /// A scoped installation token was minted.
    Granted,
    /// The request failed validation or policy checks.
    Rejected,
}

/// One structured audit record emitted for every `POST /token` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuditEvent {
    /// Constant event classifier.
    pub event: &'static str,
    /// Unix timestamp in seconds when the event was recorded.
    pub timestamp: u64,
    /// Whether the token was minted or rejected.
    pub outcome: AuditOutcome,
    /// Short machine-readable reason when rejected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Numeric GitHub repository ID from the verified OIDC claims.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<u64>,
    /// Numeric GitHub repository owner ID from the verified OIDC claims.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_owner_id: Option<u64>,
    /// `job_workflow_ref` claim from the OIDC token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_workflow_ref: Option<String>,
    /// GitHub Actions run ID from the OIDC token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// GitHub Actions deployment environment from the OIDC token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// GitHub App installation ID that minted the token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<u64>,
    /// Exact permissions granted (empty when rejected).
    pub permissions: BTreeMap<String, String>,
}

impl AuditEvent {
    /// Constant event tag emitted in every audit log record.
    pub const EVENT_NAME: &'static str = "token_mint";
}

/// Errors returned when writing an audit event to Vercel Blob.
#[derive(Debug, Error)]
pub enum AuditError {
    /// Failed to serialize the audit event to JSON.
    #[error("failed to serialize audit event: {0}")]
    Serialize(String),
    /// Failed to generate a unique suffix for the append-only object name.
    #[error("failed to generate audit object ID")]
    Random,
    /// Failed to write the object to Vercel Blob.
    #[error("Vercel Blob write failed: {0}")]
    Write(String),
}

/// Destination for structured audit events.
pub trait AuditSink: Send + Sync {
    /// Records one audit event.
    fn record(&self, event: &AuditEvent) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Writes one append-only JSON object per mint attempt into a private Vercel Blob store.
///
/// Objects are written under `audit/YYYY/MM/DD/<unix_secs>-<16-hex-rand>.json` with
/// `x-vercel-blob-access: private` and `x-allow-overwrite: 0`.
pub struct VercelBlobAuditSink {
    api_url: String,
    token: Zeroizing<String>,
    client: reqwest::Client,
    rng: SystemRandom,
}

impl fmt::Debug for VercelBlobAuditSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VercelBlobAuditSink")
            .field("api_url", &self.api_url)
            .field("token", &"[redacted]")
            .finish_non_exhaustive()
    }
}

impl VercelBlobAuditSink {
    /// Creates a new Vercel Blob audit sink targeting `api_url`.
    #[must_use]
    pub fn new(api_url: &str, token: Zeroizing<String>, client: reqwest::Client) -> Self {
        Self {
            api_url: api_url.trim_end_matches('/').to_owned(),
            token,
            client,
            rng: SystemRandom::new(),
        }
    }

    /// Writes `event` as a new immutable JSON object in Vercel Blob and returns its pathname.
    pub async fn write_event(&self, event: &AuditEvent) -> Result<String, AuditError> {
        let payload =
            serde_json::to_vec(event).map_err(|err| AuditError::Serialize(err.to_string()))?;
        let mut suffix_bytes = [0_u8; 8];
        self.rng
            .fill(&mut suffix_bytes)
            .map_err(|_| AuditError::Random)?;
        let mut suffix = String::with_capacity(16);
        for byte in suffix_bytes {
            let _ = write!(&mut suffix, "{byte:02x}");
        }

        let (year, month, day) = utc_ymd(event.timestamp);
        let pathname = format!(
            "audit/{year:04}/{month:02}/{day:02}/{}-{suffix}.json",
            event.timestamp
        );
        let url = format!("{}/?pathname={}", self.api_url, encode_pathname(&pathname));

        let response = self
            .client
            .put(&url)
            .bearer_auth(self.token.as_str())
            .header("x-api-version", BLOB_API_VERSION)
            .header("x-vercel-blob-access", "private")
            .header("x-add-random-suffix", "0")
            .header("x-allow-overwrite", "0")
            .header("x-content-type", "application/json")
            .body(payload)
            .send()
            .await
            .map_err(|err| AuditError::Write(err.without_url().to_string()))?;

        if !response.status().is_success() {
            return Err(AuditError::Write(format!(
                "HTTP {}",
                response.status().as_u16()
            )));
        }

        Ok(pathname)
    }
}

impl AuditSink for VercelBlobAuditSink {
    fn record(&self, event: &AuditEvent) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let event = event.clone();
        Box::pin(async move {
            if let Err(err) = self.write_event(&event).await {
                let _ = writeln!(io::stderr(), "millwright-broker: audit write failed: {err}");
            }
        })
    }
}

/// Converts a Unix timestamp in seconds to a UTC `(year, month, day)` triple.
///
/// Uses Howard Hinnant's civil-from-days algorithm.
#[must_use]
pub fn utc_ymd(unix_secs: u64) -> (i64, u32, u32) {
    let days = i64::try_from(unix_secs / 86_400).unwrap_or(0);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

fn encode_pathname(pathname: &str) -> String {
    let mut out = String::with_capacity(pathname.len() + 12);
    for byte in pathname.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_ymd_handles_known_dates() {
        assert_eq!(utc_ymd(0), (1970, 1, 1));
        assert_eq!(utc_ymd(1_709_164_800), (2024, 2, 29));
        assert_eq!(utc_ymd(1_796_947_200), (2026, 12, 11));
    }

    #[test]
    fn encode_pathname_escapes_slashes() {
        assert_eq!(
            encode_pathname("audit/2026/12/11/1796947200-abcd.json"),
            "audit%2F2026%2F12%2F11%2F1796947200-abcd.json"
        );
    }
}
