//! Structured JSON audit logging for token mint attempts.
//!
//! By design, [`AuditEvent`] has no field for the minted token or OIDC JWT so secrets cannot
//! leak into audit logs.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::Mutex;

use serde::Serialize;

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
    /// Constant log classifier for Cloud Logging sinks.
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

/// Destination for structured audit events.
pub trait AuditSink: Send + Sync {
    /// Records one audit event.
    fn record(&self, event: &AuditEvent);
}

/// Writes one JSON line per audit event to stdout (picked up by Cloud Logging on Cloud Run).
#[derive(Debug, Default)]
pub struct StdoutAuditSink {
    lock: Mutex<()>,
}

impl AuditSink for StdoutAuditSink {
    fn record(&self, event: &AuditEvent) {
        let Ok(line) = serde_json::to_string(event) else {
            return;
        };
        let Ok(_guard) = self.lock.lock() else {
            return;
        };
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
    }
}
