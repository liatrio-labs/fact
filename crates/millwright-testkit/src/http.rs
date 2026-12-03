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

/// One JSON or status shape divergence between a baseline cassette and a newly recorded cassette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeDivergence {
    /// HTTP method of the compared exchange.
    pub method: String,
    /// Canonical endpoint path (with owner/repo normalized).
    pub path: String,
    /// Description of the structural difference.
    pub detail: String,
}

impl std::fmt::Display for ShapeDivergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: {}", self.method, self.path, self.detail)
    }
}

/// Replace `/repos/{owner}/{repo}` in `path` with `/repos/{owner}/{repo}` so baseline and sandbox
/// cassettes can be compared across repository names.
#[must_use]
pub fn normalize_repo_path(path: &str, owner: &str, repo: &str) -> String {
    let prefix = format!("/repos/{owner}/{repo}");
    if let Some(rest) = path.strip_prefix(&prefix)
        && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?'))
    {
        return format!("/repos/{{owner}}/{{repo}}{rest}");
    }
    path.to_owned()
}

/// Compare response shapes of `recorded` against `baseline` for every matching endpoint.
///
/// Missing keys, type changes, unexpected 5xx statuses, and malformed JSON when baseline expected
/// JSON are reported as [`ShapeDivergence`] entries. Extra fields added by an API remain valid.
#[must_use]
pub fn compare_cassette_shapes(
    baseline: &Cassette,
    baseline_repo: (&str, &str),
    recorded: &Cassette,
    recorded_repo: (&str, &str),
) -> Vec<ShapeDivergence> {
    let mut diffs = Vec::new();
    for live in &recorded.exchanges {
        let live_path = normalize_repo_path(&live.request.path, recorded_repo.0, recorded_repo.1);
        let Some(base) = baseline.exchanges.iter().find(|entry| {
            entry
                .request
                .method
                .eq_ignore_ascii_case(&live.request.method)
                && normalize_repo_path(&entry.request.path, baseline_repo.0, baseline_repo.1)
                    == live_path
        }) else {
            continue;
        };

        if live.response.status >= 500 {
            diffs.push(ShapeDivergence {
                method: live.request.method.clone(),
                path: live_path,
                detail: format!(
                    "live endpoint returned server error {}",
                    live.response.status
                ),
            });
            continue;
        }

        let base_ok = (200..300).contains(&base.response.status);
        let live_ok = (200..300).contains(&live.response.status);
        if !(base_ok && live_ok) {
            continue;
        }

        let Ok(base_json) = serde_json::from_str::<serde_json::Value>(&base.response.body) else {
            continue;
        };
        let Ok(live_json) = serde_json::from_str::<serde_json::Value>(&live.response.body) else {
            diffs.push(ShapeDivergence {
                method: live.request.method.clone(),
                path: live_path,
                detail: "live response body is not valid JSON".to_owned(),
            });
            continue;
        };

        let mut reasons = Vec::new();
        check_json_shape(&base_json, &live_json, "$", &mut reasons);
        for detail in reasons {
            diffs.push(ShapeDivergence {
                method: live.request.method.clone(),
                path: live_path.clone(),
                detail,
            });
        }
    }
    diffs
}

fn check_json_shape(
    base: &serde_json::Value,
    live: &serde_json::Value,
    path: &str,
    diffs: &mut Vec<String>,
) {
    use serde_json::Value;

    match (base, live) {
        (Value::Object(base_map), Value::Object(live_map)) => {
            for (key, base_val) in base_map {
                let child_path = format!("{path}.{key}");
                let Some(live_val) = live_map.get(key) else {
                    diffs.push(format!("missing key `{child_path}`"));
                    continue;
                };
                check_json_shape(base_val, live_val, &child_path, diffs);
            }
        }
        (Value::Array(base_items), Value::Array(live_items)) => {
            if let (Some(first_base), Some(first_live)) = (base_items.first(), live_items.first()) {
                check_json_shape(first_base, first_live, &format!("{path}[0]"), diffs);
            }
        }
        // Nullable scalars (e.g. GitHub `label.description` or `user.name`) may legitimately be
        // `null` in one response and a scalar in another, without indicating a schema break.
        (Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null, Value::Null)
        | (Value::Null, Value::String(_) | Value::Number(_) | Value::Bool(_))
        | (Value::String(_), Value::String(_))
        | (Value::Number(_), Value::Number(_))
        | (Value::Bool(_), Value::Bool(_)) => {}
        (expected, actual) => {
            diffs.push(format!(
                "type mismatch at `{path}`: expected {}, got {}",
                json_kind(expected),
                json_kind(actual)
            ));
        }
    }
}

const fn json_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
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

    fn get_exchange(path: &str, status: u16, body: &str) -> Exchange {
        Exchange {
            request: RecordedRequest {
                method: "GET".to_owned(),
                path: path.to_owned(),
                headers: BTreeMap::new(),
                body: None,
            },
            response: RecordedResponse {
                status,
                headers: BTreeMap::new(),
                body: body.to_owned(),
            },
        }
    }

    #[test]
    fn shape_comparison_allows_extra_fields_and_catches_missing_keys_or_type_changes() {
        let baseline = Cassette::new(vec![
            get_exchange(
                "/repos/acme/web",
                200,
                r#"{"id":1,"full_name":"acme/web","permissions":{"admin":true,"push":true}}"#,
            ),
            get_exchange(
                "/repos/acme/web/labels?per_page=100&page=1",
                200,
                r#"[{"name":"bug","color":"d73a4a","description":"Broken"}]"#,
            ),
        ]);

        let compatible = Cassette::new(vec![
            get_exchange(
                "/repos/liatrio-labs/mw-sandbox-42",
                200,
                r#"{"id":999,"full_name":"liatrio-labs/mw-sandbox-42","permissions":{"admin":true,"push":true,"pull":true},"extra_field":123}"#,
            ),
            get_exchange(
                "/repos/liatrio-labs/mw-sandbox-42/labels?per_page=100&page=1",
                200,
                r#"[{"name":"enhancement","color":"a2eeef","description":null}]"#,
            ),
        ]);

        let ok = compare_cassette_shapes(
            &baseline,
            ("acme", "web"),
            &compatible,
            ("liatrio-labs", "mw-sandbox-42"),
        );
        assert!(ok.is_empty(), "{ok:?}");

        let incompatible = Cassette::new(vec![
            get_exchange(
                "/repos/liatrio-labs/mw-sandbox-42",
                200,
                r#"{"id":"wrong-type","permissions":{"admin":true}}"#,
            ),
            get_exchange(
                "/repos/liatrio-labs/mw-sandbox-42/labels?per_page=100&page=1",
                200,
                r#"[{"name":"bug","description":"Broken"}]"#,
            ),
        ]);

        let diffs = compare_cassette_shapes(
            &baseline,
            ("acme", "web"),
            &incompatible,
            ("liatrio-labs", "mw-sandbox-42"),
        );
        assert!(
            diffs
                .iter()
                .any(|d| d.detail.contains("type mismatch at `$.id`")),
            "{diffs:?}"
        );
        assert!(
            diffs
                .iter()
                .any(|d| d.detail.contains("missing key `$.full_name`")),
            "{diffs:?}"
        );
        assert!(
            diffs
                .iter()
                .any(|d| d.detail.contains("missing key `$.permissions.push`")),
            "{diffs:?}"
        );
        assert!(
            diffs
                .iter()
                .any(|d| d.detail.contains("missing key `$[0].color`")),
            "{diffs:?}"
        );
    }
}
