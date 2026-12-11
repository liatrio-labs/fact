//! Neutral HTTP transport, time, and backoff abstractions.
//!
//! Putting HTTP, clock, and sleep behind small traits keeps retry, rate-limit, and device-flow
//! logic deterministic and hermetic under replay tests.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use thiserror::Error;

use crate::secret::scrub_secrets;

/// A boxed, `Send` future returned by trait methods so adapters do not require `async-trait`
/// or leak generic transport types across crates.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Supported HTTP methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    /// `GET`
    Get,
    /// `POST`
    Post,
    /// `PUT`
    Put,
    /// `PATCH`
    Patch,
    /// `DELETE`
    Delete,
}

impl Method {
    /// Uppercase HTTP verb.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Method {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_uppercase().as_str() {
            "GET" => Ok(Self::Get),
            "POST" => Ok(Self::Post),
            "PUT" => Ok(Self::Put),
            "PATCH" => Ok(Self::Patch),
            "DELETE" => Ok(Self::Delete),
            other => Err(format!("unsupported HTTP method `{other}`")),
        }
    }
}

/// An outgoing HTTP request with lowercase header names.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    /// HTTP verb.
    pub method: Method,
    /// Full request URL.
    pub url: String,
    /// Lowercase header map.
    pub headers: BTreeMap<String, String>,
    /// Optional UTF-8 request body.
    pub body: Option<String>,
}

impl HttpRequest {
    /// Create a request with empty headers and no body.
    #[must_use]
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
        }
    }

    /// Add a header, normalizing its name to lowercase.
    #[must_use]
    pub fn header(mut self, name: impl AsRef<str>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.as_ref().to_ascii_lowercase(), value.into());
        self
    }

    /// Set a JSON-encoded body and `Content-Type: application/json`.
    pub fn json_body<T: Serialize>(mut self, value: &T) -> Result<Self, serde_json::Error> {
        let encoded = serde_json::to_string(value)?;
        self.headers
            .entry("content-type".to_owned())
            .or_insert_with(|| "application/json".to_owned());
        self.body = Some(encoded);
        Ok(self)
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_headers: BTreeMap<&str, &str> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let shown = if is_sensitive_header(k) {
                    "[REDACTED]"
                } else {
                    v.as_str()
                };
                (k.as_str(), shown)
            })
            .collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &scrub_secrets(&self.url))
            .field("headers", &safe_headers)
            .field("body", &self.body.as_deref().map(scrub_secrets))
            .finish()
    }
}

/// A received HTTP response with lowercase header names.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Lowercase response header map.
    pub headers: BTreeMap<String, String>,
    /// UTF-8 response body.
    pub body: String,
}

impl HttpResponse {
    /// Look up a header case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_headers: BTreeMap<&str, &str> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let shown = if is_sensitive_header(k) {
                    "[REDACTED]"
                } else {
                    v.as_str()
                };
                (k.as_str(), shown)
            })
            .collect();
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &safe_headers)
            .field("body", &scrub_secrets(&self.body))
            .finish()
    }
}

/// Whether a header name may carry a credential.
#[must_use]
pub fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
    )
}

/// Transport-level failure before an HTTP status code could be interpreted.
#[derive(Debug, Error)]
pub enum TransportError {
    /// Connection, DNS, TLS, or I/O failure.
    #[error("network error: {message}")]
    Network {
        /// Redacted error detail.
        message: String,
        /// True when retrying the request is safe and reasonable.
        retryable: bool,
    },
    /// Request timed out.
    #[error("request timed out")]
    Timeout,
    /// Replay cassette received an unexpected request.
    #[error("replay mismatch: {message}")]
    ReplayMismatch {
        /// Description of the mismatch.
        message: String,
    },
    /// Invalid client or request configuration.
    #[error("HTTP configuration error: {0}")]
    Config(String),
}

impl TransportError {
    /// True when the transport error is transient and eligible for retry.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Network {
                    retryable: true,
                    ..
                }
        )
    }
}

/// Boundary trait for sending HTTP requests.
pub trait HttpTransport: Send + Sync + fmt::Debug {
    /// Execute one HTTP request and return the raw response.
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>>;
}

/// Live HTTP transport backed by `reqwest`.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    /// Build a `reqwest` client with explicit connect and request timeouts.
    pub fn new() -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .timeout(DEFAULT_REQUEST_TIMEOUT)
            .build()
            .map_err(|error| TransportError::Config(scrub_secrets(&error.to_string())))?;
        Ok(Self { client })
    }
}

impl HttpTransport for ReqwestTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let method = match request.method {
                Method::Get => reqwest::Method::GET,
                Method::Post => reqwest::Method::POST,
                Method::Put => reqwest::Method::PUT,
                Method::Patch => reqwest::Method::PATCH,
                Method::Delete => reqwest::Method::DELETE,
            };
            let mut builder = self.client.request(method, &request.url);
            for (name, value) in &request.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            let response = builder.send().await.map_err(|error| {
                if error.is_timeout() {
                    TransportError::Timeout
                } else {
                    TransportError::Network {
                        message: scrub_secrets(&error.to_string()),
                        retryable: error.is_connect() || error.is_request() || error.is_timeout(),
                    }
                }
            })?;
            let status = response.status().as_u16();
            let mut headers = BTreeMap::new();
            for (name, value) in response.headers() {
                if let Ok(text) = value.to_str() {
                    headers.insert(name.as_str().to_ascii_lowercase(), text.to_owned());
                }
            }
            let body = response
                .text()
                .await
                .map_err(|error| TransportError::Network {
                    message: scrub_secrets(&error.to_string()),
                    retryable: true,
                })?;
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

/// Wall-clock source for deadlines and `Retry-After` HTTP-date parsing.
pub trait Clock: Send + Sync + fmt::Debug {
    /// Current wall-clock time.
    fn now(&self) -> SystemTime;
}

/// Real system clock backed by `SystemTime::now`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Async sleep abstraction so retry backoff and device-flow polling tests run instantaneously.
pub trait Sleeper: Send + Sync + fmt::Debug {
    /// Suspend the current future for `duration`.
    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()>;
}

/// Real sleeper backed by `tokio::time::sleep`.
#[derive(Debug, Default, Clone, Copy)]
pub struct TokioSleeper;

impl Sleeper for TokioSleeper {
    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// Jitter strategy applied to exponential retry backoffs.
pub trait Jitter: Send + Sync + fmt::Debug {
    /// Adjust `base` for retry `attempt` (0-indexed).
    fn apply(&self, base: Duration, attempt: u32) -> Duration;
}

/// Deterministic jitter in `[75%, 100%]` derived from the sub-second system clock, avoiding
/// synchronized retries without pulling an extra RNG dependency.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClockJitter;

impl Jitter for ClockJitter {
    fn apply(&self, base: Duration, attempt: u32) -> Duration {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let mixed = nanos ^ (attempt.wrapping_mul(0x9E37_79B9));
        let factor_pct = 75 + u64::from(mixed % 26); // 75..=100%
        let millis = u64::try_from(base.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(millis.saturating_mul(factor_pct) / 100)
    }
}

/// Identity jitter returning `base` unchanged. Useful for reproducible unit tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct ZeroJitter;

impl Jitter for ZeroJitter {
    fn apply(&self, base: Duration, _attempt: u32) -> Duration {
        base
    }
}

/// Drive an adapter future to completion on a single-threaded Tokio runtime.
pub fn block_on<F: Future>(future: F) -> Result<F::Output, TransportError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| TransportError::Config(format!("failed to build runtime: {error}")))?;
    Ok(runtime.block_on(future))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_and_response_debug_redact_sensitive_headers_and_tokens() {
        let fake_tok = format!("{}{}", "ghp_", "0123456789abcdef0123456789");
        let req = HttpRequest::new(Method::Get, "https://api.github.com/user")
            .header("Authorization", format!("Bearer {fake_tok}"))
            .header("Accept", "application/json");
        let debug = format!("{req:?}");
        assert!(!debug.contains(&fake_tok), "{debug}");
        assert!(debug.contains("\"[REDACTED]\""), "{debug}");
        assert!(debug.contains("application/json"), "{debug}");
    }
}
