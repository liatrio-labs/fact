//! Strict HTTP record-and-replay transport for hermetic adapter tests
//! (`docs/specs/0009-testing-and-evals.md`).
//!
//! Replay matches every request sequentially on HTTP method, path (or full URL), and normalized
//! body. An unexpected request or exhausted cassette fails the test with
//! [`TransportError::ReplayMismatch`]. Recording scrubs sensitive headers and token values and
//! fails before saving if any known token shape remains.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use millwright_adapters::http::{
    BoxFuture, HttpRequest, HttpResponse, HttpTransport, TransportError, is_sensitive_header,
};
use millwright_adapters::secret::scrub_secrets;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Version of the on-disk cassette JSON schema.
pub const CASSETTE_VERSION: u32 = 1;

/// One recorded HTTP conversation (ordered sequence of request/response pairs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cassette {
    /// Format version (currently `1`).
    pub version: u32,
    /// Ordered HTTP exchanges.
    pub exchanges: Vec<Exchange>,
}

/// One HTTP request and its recorded response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exchange {
    /// Expected outgoing request.
    pub request: RecordedRequest,
    /// Returned response.
    pub response: RecordedResponse,
}

/// Serialized HTTP request inside a cassette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedRequest {
    /// HTTP verb (`GET`, `POST`, ...).
    pub method: String,
    /// Request path + query (for example `/repos/acme/web`), or a full URL.
    pub path: String,
    /// Optional non-secret request headers to record for documentation.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Optional request body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Serialized HTTP response inside a cassette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedResponse {
    /// HTTP status code.
    pub status: u16,
    /// Lowercase response headers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// UTF-8 response body.
    #[serde(default)]
    pub body: String,
}

/// Failure loading, validating, or saving a [`Cassette`].
#[derive(Debug, Error)]
pub enum CassetteError {
    /// Could not read or write the cassette file.
    #[error("cannot access cassette `{}`: {source}", path.display())]
    Io {
        /// Cassette path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// Invalid JSON syntax or wrong cassette schema version.
    #[error("invalid cassette `{location}`: {message}")]
    Invalid {
        /// File path or label.
        location: String,
        /// Decode failure.
        message: String,
    },
    /// A credential or token-shaped value remained in a cassette.
    #[error("cassette still contains unredacted credential data at {where_found}")]
    LeakedSecret {
        /// Field or path where secret text was detected.
        where_found: String,
    },
}

impl Cassette {
    /// Create a version-1 cassette from recorded exchanges.
    #[must_use]
    pub const fn new(exchanges: Vec<Exchange>) -> Self {
        Self {
            version: CASSETTE_VERSION,
            exchanges,
        }
    }

    /// Parse a cassette from JSON text.
    pub fn from_json(text: &str) -> Result<Self, CassetteError> {
        let cassette: Self = serde_json::from_str(text).map_err(|err| CassetteError::Invalid {
            location: "<memory>".to_owned(),
            message: err.to_string(),
        })?;
        if cassette.version != CASSETTE_VERSION {
            return Err(CassetteError::Invalid {
                location: "<memory>".to_owned(),
                message: format!("unsupported cassette version {}", cassette.version),
            });
        }
        Ok(cassette)
    }

    /// Load a cassette from disk.
    pub fn load(path: &Path) -> Result<Self, CassetteError> {
        let text = fs::read_to_string(path).map_err(|source| CassetteError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let cassette: Self = serde_json::from_str(&text).map_err(|err| CassetteError::Invalid {
            location: path.display().to_string(),
            message: err.to_string(),
        })?;
        if cassette.version != CASSETTE_VERSION {
            return Err(CassetteError::Invalid {
                location: path.display().to_string(),
                message: format!("unsupported cassette version {}", cassette.version),
            });
        }
        Ok(cassette)
    }

    /// Verify that no sensitive headers or token-shaped strings appear anywhere in this cassette.
    pub fn verify_no_secrets(&self) -> Result<(), CassetteError> {
        for (idx, exchange) in self.exchanges.iter().enumerate() {
            verify_clean_headers(&exchange.request.headers, idx, "request")?;
            verify_clean_headers(&exchange.response.headers, idx, "response")?;
            verify_clean_text(
                &exchange.request.path,
                &format!("exchange[{idx}].request.path"),
            )?;
            if let Some(body) = &exchange.request.body {
                verify_clean_text(body, &format!("exchange[{idx}].request.body"))?;
            }
            verify_clean_text(
                &exchange.response.body,
                &format!("exchange[{idx}].response.body"),
            )?;
        }
        Ok(())
    }

    /// Verify no secrets remain, then save pretty-printed JSON to `path`.
    pub fn save(&self, path: &Path) -> Result<(), CassetteError> {
        self.verify_no_secrets()?;
        let json = serde_json::to_string_pretty(self).map_err(|err| CassetteError::Invalid {
            location: path.display().to_string(),
            message: err.to_string(),
        })?;
        verify_clean_text(&json, "serialized cassette")?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| CassetteError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        }
        fs::write(path, format!("{json}\n")).map_err(|source| CassetteError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

fn verify_clean_headers(
    headers: &BTreeMap<String, String>,
    idx: usize,
    side: &str,
) -> Result<(), CassetteError> {
    for (name, value) in headers {
        if is_sensitive_header(name) && value != "[REDACTED]" {
            return Err(CassetteError::LeakedSecret {
                where_found: format!("exchange[{idx}].{side}.headers.{name}"),
            });
        }
        verify_clean_text(value, &format!("exchange[{idx}].{side}.headers.{name}"))?;
    }
    Ok(())
}

fn verify_clean_text(text: &str, where_found: &str) -> Result<(), CassetteError> {
    if millwright_diag::redact(text) != text || scrub_secrets(text) != text {
        return Err(CassetteError::LeakedSecret {
            where_found: where_found.to_owned(),
        });
    }
    Ok(())
}

/// Strict HTTP replay transport backed by a [`Cassette`].
#[derive(Debug)]
pub struct ReplayTransport {
    exchanges: Vec<Exchange>,
    cursor: Mutex<usize>,
}

impl ReplayTransport {
    /// Create a replay transport from an in-memory cassette.
    #[must_use]
    pub fn new(cassette: Cassette) -> Self {
        Self {
            exchanges: cassette.exchanges,
            cursor: Mutex::new(0),
        }
    }

    /// Create a replay transport by parsing cassette JSON.
    pub fn from_json(text: &str) -> Result<Self, CassetteError> {
        Ok(Self::new(Cassette::from_json(text)?))
    }

    /// Create a replay transport by loading a cassette file.
    pub fn from_file(path: &Path) -> Result<Self, CassetteError> {
        Ok(Self::new(Cassette::load(path)?))
    }

    /// Number of unconsumed exchanges left in the cassette.
    #[must_use]
    pub fn remaining(&self) -> usize {
        let cursor = self.cursor.lock().map_or(0, |guard| *guard);
        self.exchanges.len().saturating_sub(cursor)
    }

    /// Fail if any recorded exchanges were never requested.
    pub fn assert_exhausted(&self) -> Result<(), TransportError> {
        let cursor = self.cursor.lock().map_or(0, |guard| *guard);
        if cursor < self.exchanges.len() {
            return Err(TransportError::ReplayMismatch {
                message: format!(
                    "cassette still has {} unconsumed exchange(s), starting at {} {}",
                    self.exchanges.len() - cursor,
                    self.exchanges[cursor].request.method,
                    self.exchanges[cursor].request.path
                ),
            });
        }
        Ok(())
    }
}

impl HttpTransport for ReplayTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let mut guard = self
                .cursor
                .lock()
                .map_err(|_| TransportError::Config("replay cursor lock poisoned".to_owned()))?;
            let idx = *guard;
            let Some(expected) = self.exchanges.get(idx) else {
                return Err(TransportError::ReplayMismatch {
                    message: format!(
                        "cassette exhausted after {} exchange(s); unexpected request {} {}",
                        self.exchanges.len(),
                        request.method,
                        scrub_secrets(&request.url)
                    ),
                });
            };
            *guard = idx + 1;
            drop(guard);

            match_request(&request, &expected.request, idx)?;

            let headers = expected
                .response
                .headers
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
                .collect();
            Ok(HttpResponse {
                status: expected.response.status,
                headers,
                body: expected.response.body.clone(),
            })
        })
    }
}

fn match_request(
    actual: &HttpRequest,
    expected: &RecordedRequest,
    idx: usize,
) -> Result<(), TransportError> {
    if !actual
        .method
        .as_str()
        .eq_ignore_ascii_case(&expected.method)
    {
        return Err(TransportError::ReplayMismatch {
            message: format!(
                "exchange {idx}: expected method {}, got {}",
                expected.method, actual.method
            ),
        });
    }

    let actual_target =
        if expected.path.starts_with("http://") || expected.path.starts_with("https://") {
            actual.url.as_str()
        } else {
            url_path_and_query(&actual.url)
        };
    if actual_target != expected.path {
        return Err(TransportError::ReplayMismatch {
            message: format!(
                "exchange {idx}: expected path `{}`, got `{}`",
                scrub_secrets(&expected.path),
                scrub_secrets(actual_target)
            ),
        });
    }

    if !bodies_match(actual.body.as_deref(), expected.body.as_deref()) {
        return Err(TransportError::ReplayMismatch {
            message: format!(
                "exchange {idx} ({} {}): request body mismatch\nexpected: {}\ngot:      {}",
                expected.method,
                scrub_secrets(&expected.path),
                scrub_secrets(expected.body.as_deref().unwrap_or("<none>")),
                scrub_secrets(actual.body.as_deref().unwrap_or("<none>")),
            ),
        });
    }

    Ok(())
}

fn url_path_and_query(url: &str) -> &str {
    if let Some(after_scheme) = url.split_once("://").map(|(_, rest)| rest) {
        if let Some(slash) = after_scheme.find('/') {
            return &after_scheme[slash..];
        }
        return "/";
    }
    url
}

fn bodies_match(actual: Option<&str>, expected: Option<&str>) -> bool {
    fn norm(b: Option<&str>) -> Option<&str> {
        b.map(str::trim).filter(|s| !s.is_empty())
    }
    match (norm(actual), norm(expected)) {
        (None, None) => true,
        (Some(a), Some(e)) => {
            if let (Ok(ja), Ok(je)) = (
                serde_json::from_str::<serde_json::Value>(a),
                serde_json::from_str::<serde_json::Value>(e),
            ) {
                ja == je
            } else {
                a == e
            }
        }
        _ => false,
    }
}

/// Recording HTTP wrapper that forwards requests to an inner transport, scrubs credentials,
/// and writes a verified [`Cassette`].
#[derive(Debug)]
pub struct RecordTransport {
    inner: Arc<dyn HttpTransport>,
    exchanges: Mutex<Vec<Exchange>>,
}

impl RecordTransport {
    /// Wrap `inner` and record every forwarded exchange.
    #[must_use]
    pub fn new(inner: Arc<dyn HttpTransport>) -> Self {
        Self {
            inner,
            exchanges: Mutex::new(Vec::new()),
        }
    }

    /// Snapshot the recorded exchanges as a [`Cassette`].
    pub fn cassette(&self) -> Result<Cassette, CassetteError> {
        let guard = self.exchanges.lock().map_err(|_| CassetteError::Invalid {
            location: "<recorder>".to_owned(),
            message: "recorder mutex poisoned".to_owned(),
        })?;
        let cassette = Cassette::new(guard.clone());
        cassette.verify_no_secrets()?;
        Ok(cassette)
    }

    /// Verify no secrets remain and write the recorded [`Cassette`] to `path`.
    pub fn save(&self, path: &Path) -> Result<(), CassetteError> {
        self.cassette()?.save(path)
    }
}

impl HttpTransport for RecordTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let recorded_request = RecordedRequest {
                method: request.method.as_str().to_owned(),
                path: scrub_secrets(url_path_and_query(&request.url)),
                headers: scrub_headers(&request.headers),
                body: request.body.as_deref().map(scrub_secrets),
            };
            let response = self.inner.send(request).await?;
            let recorded_response = RecordedResponse {
                status: response.status,
                headers: scrub_headers(&response.headers),
                body: scrub_secrets(&response.body),
            };
            if let Ok(mut guard) = self.exchanges.lock() {
                guard.push(Exchange {
                    request: recorded_request,
                    response: recorded_response,
                });
            }
            Ok(response)
        })
    }
}

fn scrub_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            let clean = if is_sensitive_header(&lower) {
                "[REDACTED]".to_owned()
            } else {
                scrub_secrets(v)
            };
            (lower, clean)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use millwright_adapters::{Method, block_on};

    #[derive(Debug)]
    struct EchoTransport {
        response: HttpResponse,
    }

    impl HttpTransport for EchoTransport {
        fn send(
            &self,
            _request: HttpRequest,
        ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            let resp = self.response.clone();
            Box::pin(async move { Ok(resp) })
        }
    }

    #[test]
    fn replay_matches_method_path_and_json_body_regardless_of_key_order() {
        let cassette = Cassette::new(vec![Exchange {
            request: RecordedRequest {
                method: "POST".to_owned(),
                path: "/login/device/code".to_owned(),
                headers: BTreeMap::new(),
                body: Some(r#"{"scope":"repo","client_id":"abc"}"#.to_owned()),
            },
            response: RecordedResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: r#"{"ok":true}"#.to_owned(),
            },
        }]);
        let replay = ReplayTransport::new(cassette);
        let req = HttpRequest {
            method: Method::Post,
            url: "https://github.com/login/device/code".to_owned(),
            headers: BTreeMap::new(),
            body: Some(r#"{"client_id": "abc", "scope": "repo"}"#.to_owned()),
        };

        let resp = block_on(replay.send(req)).unwrap().unwrap();
        assert_eq!(resp.status, 200);
        assert!(replay.assert_exhausted().is_ok());
    }

    #[test]
    fn replay_fails_strictly_on_unexpected_path_body_or_extra_call() {
        let cassette = Cassette::new(vec![Exchange {
            request: RecordedRequest {
                method: "GET".to_owned(),
                path: "/user".to_owned(),
                headers: BTreeMap::new(),
                body: None,
            },
            response: RecordedResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: "{}".to_owned(),
            },
        }]);
        let replay = ReplayTransport::new(cassette);

        let wrong = HttpRequest::new(Method::Get, "https://api.github.com/rate_limit");
        let err = block_on(replay.send(wrong)).unwrap().unwrap_err();
        assert!(
            matches!(err, TransportError::ReplayMismatch { .. }),
            "{err}"
        );

        let extra = HttpRequest::new(Method::Get, "https://api.github.com/user");
        let err2 = block_on(replay.send(extra)).unwrap().unwrap_err();
        assert!(
            matches!(err2, TransportError::ReplayMismatch { .. }),
            "{err2}"
        );
    }

    #[test]
    fn record_transport_scrubs_credentials_and_rejects_unscrubbed_cassettes() {
        let secret_pat = format!("{}{}", "ghp_", "0123456789abcdef0123456789");
        let secret_oauth = format!("{}{}", "gho_", "fedcba9876543210fedcba9876");
        let inner = Arc::new(EchoTransport {
            response: HttpResponse {
                status: 200,
                headers: BTreeMap::from([("set-cookie".to_owned(), "sess=secret".to_owned())]),
                body: format!(r#"{{"access_token":"{secret_oauth}"}}"#),
            },
        });
        let recorder = RecordTransport::new(inner);

        let req = HttpRequest::new(Method::Get, "https://api.github.com/user")
            .header("Authorization", format!("Bearer {secret_pat}"));
        let live_resp = block_on(recorder.send(req)).unwrap().unwrap();
        assert!(live_resp.body.contains(&secret_oauth));

        let cassette = recorder.cassette().unwrap();
        let saved_request = &cassette.exchanges[0].request;
        assert_eq!(saved_request.headers["authorization"], "[REDACTED]");
        let saved_response = &cassette.exchanges[0].response;
        assert_eq!(saved_response.headers["set-cookie"], "[REDACTED]");
        assert!(
            !saved_response.body.contains(&secret_oauth),
            "{}",
            saved_response.body
        );
        assert!(cassette.verify_no_secrets().is_ok());

        // Attempting to validate a dirty cassette with an unredacted token shape fails.
        let dirty = Cassette::new(vec![Exchange {
            request: RecordedRequest {
                method: "GET".to_owned(),
                path: "/user".to_owned(),
                headers: BTreeMap::new(),
                body: None,
            },
            response: RecordedResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: format!("leaked {secret_pat}"),
            },
        }]);
        let leak_err = dirty.verify_no_secrets().unwrap_err();
        assert!(
            matches!(leak_err, CassetteError::LeakedSecret { .. }),
            "{leak_err}"
        );
    }
}
