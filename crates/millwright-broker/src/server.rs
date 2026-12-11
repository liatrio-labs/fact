//! HTTP handlers for `millwright-broker` (`GET /healthz` and `POST /token`).
//!
//! Shared between the Vercel Functions (`api/healthz.rs`, `api/token.rs`) and local integration
//! tests.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderValue, Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use crate::audit::AuditSink;
use crate::github::GitHubApi;
use crate::oidc::JwksProvider;
use crate::signer::AppSigner;
use crate::{Broker, TokenRequest};

const MAX_BODY_BYTES: usize = 4096;

/// Serves the broker HTTP API on `listener` until `shutdown` resolves.
pub async fn serve<J, S, G, A, F>(
    listener: TcpListener,
    broker: Arc<Broker<J, S, G, A>>,
    shutdown: F,
) -> std::io::Result<()>
where
    J: JwksProvider + 'static,
    S: AppSigner + 'static,
    G: GitHubApi + 'static,
    A: AuditSink + 'static,
    F: std::future::Future<Output = ()>,
{
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            accepted = listener.accept() => {
                let (stream, _addr) = accepted?;
                let broker = Arc::clone(&broker);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |req| {
                        let broker = Arc::clone(&broker);
                        async move { Ok::<_, Infallible>(handle_request(req, &broker).await) }
                    });
                    let _ = http1::Builder::new().serve_connection(io, service).await;
                });
            }
        }
    }
    Ok(())
}

/// Binds a TCP listener on `addr` and serves the broker until `shutdown`.
pub async fn bind_and_serve<J, S, G, A, F>(
    addr: SocketAddr,
    broker: Arc<Broker<J, S, G, A>>,
    shutdown: F,
) -> std::io::Result<()>
where
    J: JwksProvider + 'static,
    S: AppSigner + 'static,
    G: GitHubApi + 'static,
    A: AuditSink + 'static,
    F: std::future::Future<Output = ()>,
{
    let listener = TcpListener::bind(addr).await?;
    serve(listener, broker, shutdown).await
}

/// Handles a single HTTP request (routed by method and path).
pub async fn handle_request<J, S, G, A>(
    req: Request<Incoming>,
    broker: &Broker<J, S, G, A>,
) -> Response<Full<Bytes>>
where
    J: JwksProvider,
    S: AppSigner,
    G: GitHubApi,
    A: AuditSink,
{
    match (req.method(), req.uri().path()) {
        (&Method::GET, "/healthz" | "/api/healthz") => handle_healthz(),
        (&Method::POST, "/token" | "/api/token") => handle_token(req, broker).await,
        _ => error_response(StatusCode::NOT_FOUND, "not found"),
    }
}

/// Handles `GET /healthz`.
#[must_use]
pub fn handle_healthz() -> Response<Full<Bytes>> {
    json_response(StatusCode::OK, r#"{"status":"ok"}"#.as_bytes())
}

/// Returns `405 Method Not Allowed` with a JSON error body.
#[must_use]
pub fn method_not_allowed() -> Response<Full<Bytes>> {
    error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
}

/// Handles `POST /token`.
pub async fn handle_token<J, S, G, A>(
    req: Request<Incoming>,
    broker: &Broker<J, S, G, A>,
) -> Response<Full<Bytes>>
where
    J: JwksProvider,
    S: AppSigner,
    G: GitHubApi,
    A: AuditSink,
{
    // Rule 1: reject any query parameters (especially repo/scope selectors).
    if req.uri().query().is_some_and(|q| !q.is_empty()) {
        broker
            .record_bad_request("caller_query_params_rejected")
            .await;
        return error_response(
            StatusCode::BAD_REQUEST,
            "query parameters are not accepted; repository comes from the OIDC token only",
        );
    }

    let Some(jwt) = bearer_token(req.headers()) else {
        broker.record_bad_request("missing_bearer_token").await;
        return error_response(
            StatusCode::UNAUTHORIZED,
            "missing or malformed Authorization: Bearer token",
        );
    };
    let jwt = jwt.to_owned();

    let Ok(collected) = Limited::new(req.into_body(), MAX_BODY_BYTES)
        .collect()
        .await
    else {
        broker.record_bad_request("body_too_large").await;
        return error_response(StatusCode::BAD_REQUEST, "request body exceeds limit");
    };
    let body_bytes = collected.to_bytes();

    let token_request: TokenRequest = if body_bytes.is_empty() {
        TokenRequest::default()
    } else if let Ok(parsed) = serde_json::from_slice(&body_bytes) {
        parsed
    } else {
        broker.record_bad_request("invalid_request_body").await;
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid request body; only optional {\"read_only\": bool} is accepted",
        );
    };

    match broker.exchange(&jwt, token_request).await {
        Ok(response) => match serde_json::to_vec(&response) {
            Ok(payload) => json_response(StatusCode::OK, &payload),
            Err(_) => error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to serialize response",
            ),
        },
        Err(err) => {
            let status = StatusCode::from_u16(err.status_code())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            error_response(status, &err.to_string())
        }
    }
}

fn bearer_token(headers: &http::HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    Some(token)
}

fn error_response(status: StatusCode, message: &str) -> Response<Full<Bytes>> {
    let body = serde_json::json!({ "error": message }).to_string();
    json_response(status, body.as_bytes())
}

fn json_response(status: StatusCode, body: &[u8]) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::copy_from_slice(body)));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
