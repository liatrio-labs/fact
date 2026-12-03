//! The factory GitHub App: the manifest, the two ways to create it, the conversion of the
//! code that GitHub returns, where the id and the key are stored, and the checks of an app that
//! exists (`docs/specs/0006-identity-and-secrets.md`, "GitHub adapter: the factory GitHub App").
//!
//! Nothing here opens a browser or prompts. The command layer does that and calls these pieces.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::KeyPair;
use aws_lc_rs::signature::RSA_PKCS1_SHA256;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::github::{GitHubClient, GitHubError};
use crate::http::Method;
use crate::plan::{Action, Address, Change, Reason};
use crate::secret::SecretString;
use crate::secrets::{self, Scope, WriteError};

/// The adapter that owns the app, and the kind of an address in a plan.
pub const ADAPTER: &str = crate::actions::ADAPTER;
/// The kind of an app address.
pub const KIND: &str = "app";

/// The static page of the millwright site. It builds the form that GitHub needs and, as the
/// redirect target, shows the code that GitHub returns. The same file is what `--html` writes.
pub const PAGE: &str = include_str!("../assets/app/index.html");
/// Where the site publishes [`PAGE`].
pub const PAGE_URL: &str = "https://liatrio-labs.github.io/millwright/app/";

/// The name of the variable that holds the app id.
pub const APP_ID_VARIABLE: &str = "MW_APP_ID";
/// The name of the secret that holds the private key of the app.
pub const APP_KEY_SECRET: &str = "MW_APP_PRIVATE_KEY";
/// GitHub allows at most 34 characters in the name of an app.
pub const MAX_APP_NAME: usize = 34;

/// The permissions that GitHub never lets the factory app hold (`docs/specs/0006`).
pub const NEVER: &[&str] = &["workflows", "secrets", "administration"];

/// Who owns the app that is being created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// The signed-in person.
    User,
    /// An organization.
    Org(String),
}

impl Owner {
    /// The URL that the manifest form is sent to, with the `state` value.
    #[must_use]
    pub fn form_url(&self, state: &str) -> String {
        match self {
            Self::User => format!("https://github.com/settings/apps/new?state={state}"),
            Self::Org(org) => {
                format!("https://github.com/organizations/{org}/settings/apps/new?state={state}")
            }
        }
    }
}

/// Why a manifest cannot be built.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    /// GitHub allows 34 characters in the name of an app.
    #[error("the app name `{0}` is longer than {MAX_APP_NAME} characters")]
    NameTooLong(String),
    /// A permission that the factory app must never hold.
    #[error("the factory app must never hold the permission `{0}`")]
    ForbiddenPermission(String),
}

/// What the manifest says about the app.
#[derive(Debug, Clone)]
pub struct ManifestInput<'a> {
    /// The name of the app.
    pub name: &'a str,
    /// The page that the app links to: the repository.
    pub url: &'a str,
    /// Where GitHub sends the person after the app is created.
    pub redirect_url: &'a str,
    /// The permissions: scope to level.
    pub permissions: &'a BTreeMap<String, String>,
}

/// The manifest: no webhook, no events, private, and exactly the computed permissions.
///
/// # Errors
///
/// When the name is too long or a permission is one that the factory app never holds.
pub fn manifest(input: &ManifestInput<'_>) -> Result<Value, ManifestError> {
    if input.name.chars().count() > MAX_APP_NAME {
        return Err(ManifestError::NameTooLong(input.name.to_owned()));
    }
    if let Some(scope) = input
        .permissions
        .keys()
        .find(|scope| NEVER.contains(&scope.as_str()))
    {
        return Err(ManifestError::ForbiddenPermission(scope.clone()));
    }
    Ok(json!({
        "name": input.name,
        "url": input.url,
        "hook_attributes": { "active": false },
        "redirect_url": input.redirect_url,
        "public": false,
        "default_events": [],
        "default_permissions": input.permissions,
    }))
}

/// A new random `state` value: 128 bits as hex.
///
/// # Errors
///
/// When the system has no source of randomness.
pub fn new_state() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut state = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(state, "{byte:02x}");
    }
    Ok(state)
}

/// The link to [`PAGE`] that carries the manifest, the owner, and the `state` in the fragment.
/// A browser never sends a fragment to a server, so the host of the page never sees the manifest.
#[must_use]
pub fn page_link(page_url: &str, manifest: &Value, owner: &Owner, state: &str) -> String {
    let encoded = URL_SAFE_NO_PAD.encode(manifest.to_string());
    let owner = match owner {
        Owner::User => "-",
        Owner::Org(org) => org.as_str(),
    };
    format!("{page_url}#m={encoded}&o={owner}&s={state}")
}

/// What the person pasted back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pasted {
    /// The code that GitHub issued.
    pub code: String,
    /// Whether the paste carried a `state` and it matched. A bare code carries none.
    pub state_checked: bool,
}

/// Why a paste is refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum PasteError {
    /// There is nothing that looks like a code.
    #[error("that is not a code or a link with a code")]
    NotACode,
    /// The link has a code and no `state`, so it did not come from this run.
    #[error("the link has no `state` value")]
    NoState,
    /// The `state` is not the one of this run.
    #[error("the `state` value is not the one of this run")]
    WrongState,
}

/// Reads the code from what the person pasted: the code alone, or the whole link of the page
/// (or of the local server), whose `state` must be `expected`.
///
/// # Errors
///
/// When the paste is not a code, or its `state` is missing or wrong.
pub fn parse_paste(pasted: &str, expected: &str) -> Result<Pasted, PasteError> {
    let text = pasted.trim();
    if is_code(text) {
        return Ok(Pasted {
            code: text.to_owned(),
            state_checked: false,
        });
    }
    let pairs = text
        .split_once('?')
        .or_else(|| text.split_once('#'))
        .map(|(_, rest)| rest.split('#').next().unwrap_or(rest))
        .ok_or(PasteError::NotACode)?;
    let value = |key: &str| {
        pairs
            .split('&')
            .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
    };
    let code = value("code")
        .filter(|code| is_code(code))
        .ok_or(PasteError::NotACode)?;
    match value("state") {
        None => Err(PasteError::NoState),
        Some(state) if state == expected => Ok(Pasted {
            code: code.to_owned(),
            state_checked: true,
        }),
        Some(_) => Err(PasteError::WrongState),
    }
}

fn is_code(text: &str) -> bool {
    (16..=64).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The page that the local server sends to the browser: a form with the manifest that submits
/// itself to GitHub.
#[must_use]
pub fn local_page(manifest: &Value, action: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>millwright</title></head>\
         <body><p>Sending the app manifest to GitHub...</p>\
         <form id=\"f\" method=\"post\" action=\"{}\">\
         <input type=\"hidden\" name=\"manifest\" value=\"{}\">\
         <noscript><button type=\"submit\">Continue to GitHub</button></noscript></form>\
         <script>document.getElementById(\"f\").submit();</script></body></html>",
        escape(action),
        escape(&manifest.to_string())
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Why the local server gave no code.
#[derive(Debug, Error)]
pub enum CallbackError {
    /// The server could not listen.
    #[error("the local server failed: {0}")]
    Io(#[from] std::io::Error),
    /// Nobody came back in time.
    #[error("GitHub did not send the person back within the time limit")]
    TimedOut,
    /// GitHub (or something else) came back with the wrong `state`.
    #[error("the `state` value that came back is not the one of this run")]
    WrongState,
}

/// A server on `127.0.0.1` that answers the browser twice: with the form, and with the page
/// that GitHub redirects to. It lives for one flow.
#[derive(Debug)]
pub struct Callback {
    listener: TcpListener,
}

impl Callback {
    /// Listens on a random port of the loopback interface.
    ///
    /// # Errors
    ///
    /// When no port can be bound.
    pub fn bind() -> std::io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener })
    }

    /// The port.
    ///
    /// # Errors
    ///
    /// When the socket has no address.
    pub fn port(&self) -> std::io::Result<u16> {
        Ok(self.listener.local_addr()?.port())
    }

    /// Serves `form` at `/` and waits for `/callback?code=...&state=...`. It returns the code
    /// when `state` is `expected`.
    ///
    /// # Errors
    ///
    /// When the server fails, the wait runs out, or the `state` is wrong.
    pub fn serve(
        &self,
        form: &str,
        expected: &str,
        wait: Duration,
    ) -> Result<String, CallbackError> {
        let deadline = Instant::now() + wait;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if let Some(code) = answer(stream, form, expected)? {
                        return Ok(code);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        return Err(CallbackError::TimedOut);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn answer(
    mut stream: TcpStream,
    form: &str,
    expected: &str,
) -> Result<Option<String>, CallbackError> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut buffer = [0_u8; 4096];
    let read = stream.read(&mut buffer)?;
    let request = String::from_utf8_lossy(&buffer[..read]);
    let target = request
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("GET "))
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path == "/callback" {
        let value = |key: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        };
        let outcome = match (value("code"), value("state")) {
            (Some(code), Some(state)) if state == expected && is_code(code) => {
                Ok(Some(code.to_owned()))
            }
            _ => Err(CallbackError::WrongState),
        };
        let message = if outcome.is_ok() {
            "The app was created. You can close this tab and go back to the terminal."
        } else {
            "That did not come from this run of mw. Nothing was done."
        };
        respond(&mut stream, &format!("<!doctype html><p>{message}</p>"))?;
        return outcome;
    }
    if path == "/" {
        respond(&mut stream, form)?;
    } else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
    }
    Ok(None)
}

fn respond(stream: &mut TcpStream, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// What GitHub returns for a code. The client secret and the webhook secret are not read: mw
/// does not use them, and a value that is not read cannot be kept.
pub struct Converted {
    /// The id of the app.
    pub id: u64,
    /// The slug, as in `https://github.com/apps/<slug>`.
    pub slug: String,
    /// The private key, PEM.
    pub pem: Zeroizing<String>,
}

impl fmt::Debug for Converted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Converted")
            .field("id", &self.id)
            .field("slug", &self.slug)
            .field("pem", &"[redacted]")
            .finish()
    }
}

#[derive(Deserialize)]
struct RawConversion {
    id: u64,
    slug: String,
    pem: String,
}

/// Exchanges the code for the app: `POST /app-manifests/{code}/conversions`. GitHub accepts a
/// code once, within an hour.
///
/// # Errors
///
/// When GitHub refuses the code or the answer is not what the API documents.
pub async fn convert(client: &GitHubClient, code: &str) -> Result<Converted, GitHubError> {
    let response = client
        .request(
            Method::Post,
            &format!("/app-manifests/{code}/conversions"),
            None,
        )
        .await?;
    let raw: RawConversion = crate::github::decode_json(
        Method::Post,
        "/app-manifests/{code}/conversions",
        &response.body,
    )?;
    Ok(Converted {
        id: raw.id,
        slug: raw.slug,
        pem: Zeroizing::new(raw.pem),
    })
}

/// Why the id and the key could not be stored.
#[derive(Debug, Error)]
pub enum StoreError {
    /// GitHub refused a request.
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    /// The key could not be written.
    #[error(transparent)]
    Secret(#[from] WriteError),
}

/// Stores the id as an Actions variable (it is not sensitive and must be readable in `vars`)
/// and the key as an Actions secret. `target` is the owner, the repository, and its id.
///
/// # Errors
///
/// When GitHub refuses either write.
pub async fn store(
    client: &GitHubClient,
    target: (&str, &str, u64),
    converted: &Converted,
    scope: Scope,
) -> Result<(), StoreError> {
    let (owner, repo, _) = target;
    set_variable(
        client,
        owner,
        repo,
        APP_ID_VARIABLE,
        &converted.id.to_string(),
    )
    .await?;
    secrets::write(
        client,
        target,
        APP_KEY_SECRET,
        converted.pem.as_bytes(),
        scope,
    )
    .await?;
    Ok(())
}

/// Creates the variable, or changes it when it exists.
///
/// # Errors
///
/// When GitHub refuses the write.
pub async fn set_variable(
    client: &GitHubClient,
    owner: &str,
    repo: &str,
    name: &str,
    value: &str,
) -> Result<(), GitHubError> {
    let base = format!("/repos/{owner}/{repo}/actions/variables");
    let exists = match client
        .request(Method::Get, &format!("{base}/{name}"), None)
        .await
    {
        Ok(_) => true,
        Err(error) if error.status() == Some(404) => false,
        Err(error) => return Err(error),
    };
    let body = json!({ "name": name, "value": value }).to_string();
    if exists {
        client
            .request(Method::Patch, &format!("{base}/{name}"), Some(body))
            .await?;
    } else {
        client.request(Method::Post, &base, Some(body)).await?;
    }
    Ok(())
}

/// Why a private key cannot sign.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum KeyError {
    /// The text has no PEM block of an RSA private key.
    #[error("the key is not a PEM private key")]
    NotPem,
    /// The block is there but is not an RSA key that can sign.
    #[error("the key is not an RSA private key that can sign")]
    Rejected,
    /// Signing failed.
    #[error("the key could not sign")]
    Sign,
}

/// Reads an RSA private key from PEM, as GitHub gives it (`RSA PRIVATE KEY`, PKCS#1) or as
/// OpenSSL writes it (`PRIVATE KEY`, PKCS#8).
///
/// # Errors
///
/// When the text is not such a key.
pub fn parse_key(pem: &str) -> Result<KeyPair, KeyError> {
    let (label, body) = pem_block(pem).ok_or(KeyError::NotPem)?;
    let der = Zeroizing::new(STANDARD.decode(body).map_err(|_| KeyError::NotPem)?);
    match label {
        "RSA PRIVATE KEY" => KeyPair::from_der(&der),
        "PRIVATE KEY" => KeyPair::from_pkcs8(&der),
        _ => return Err(KeyError::NotPem),
    }
    .map_err(|_| KeyError::Rejected)
}

fn pem_block(text: &str) -> Option<(&str, String)> {
    let start = text.find("-----BEGIN ")?;
    let rest = &text[start + "-----BEGIN ".len()..];
    let (label, rest) = rest.split_once("-----")?;
    let end = rest.find("-----END ")?;
    let body: String = rest[..end].split_whitespace().collect();
    Some((label, body))
}

/// A JWT that proves the key to GitHub: `iss` is the app id, and it lives for ten minutes with
/// the clock allowed to be a minute fast.
///
/// # Errors
///
/// When the key is not a usable RSA key.
pub fn app_jwt(app_id: u64, pem: &str, now: u64) -> Result<SecretString, KeyError> {
    let key = parse_key(pem)?;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({ "iat": now.saturating_sub(60), "exp": now + 540, "iss": app_id }).to_string(),
    );
    let signing_input = format!("{header}.{claims}");
    let mut signature = vec![0_u8; key.public_modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signing_input.as_bytes(),
        &mut signature,
    )
    .map_err(|_| KeyError::Sign)?;
    Ok(SecretString::new(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature)
    )))
}

/// What a read of the app found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppState {
    /// The id in the variable, or `None` when the variable does not exist.
    pub id: Option<u64>,
    /// Whether the key secret exists, or `None` when the names could not be read.
    pub key_exists: Option<bool>,
    /// What GitHub said to the key, or `None` when no key was at hand to ask with.
    pub live: Option<Live>,
}

/// What GitHub says about an app, asked with its own key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    /// GitHub did not accept the key for this app id.
    Rejected,
    /// The key works.
    Checked {
        /// The slug.
        slug: String,
        /// Whether the app is installed on the repository.
        installed: bool,
        /// The permissions of the installation, or of the app when it is not installed.
        permissions: BTreeMap<String, String>,
    },
}

#[derive(Deserialize)]
struct RawVariable {
    value: String,
}

#[derive(Deserialize)]
struct RawApp {
    slug: String,
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawInstallation {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

/// Which job of a stage needs an installation token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageJob {
    /// Checks state, approval gates, and before hooks.
    Prepare,
    /// Runs the agent itself; strictly read-only.
    Agent,
    /// Applies allowed outputs, after hooks, and stage transitions.
    Finish,
}

/// Computes the narrowed installation permissions for one job of a stage.
///
/// The `Agent` job is always read-only regardless of any `scopes` passed in.
#[must_use]
pub fn stage_permissions(
    job: StageJob,
    scopes: &[&str],
    reads_ci_logs: bool,
) -> BTreeMap<String, String> {
    let mut wanted: BTreeMap<String, String> = BTreeMap::new();
    let mut require = |scope: &str, level: &str| {
        let scope = if scope == "projects" {
            "organization_projects"
        } else {
            scope
        };
        let entry = wanted
            .entry(scope.to_owned())
            .or_insert_with(|| level.to_owned());
        if rank(level) > rank(entry) {
            level.clone_into(entry);
        }
    };
    require("metadata", "read");
    require("contents", "read");
    match job {
        StageJob::Agent => {
            require("issues", "read");
            require("pull_requests", "read");
            if reads_ci_logs {
                require("actions", "read");
                require("checks", "read");
            }
        }
        StageJob::Prepare | StageJob::Finish => {
            require("issues", "write");
            for pair in scopes {
                if let Some((scope, level)) = pair.split_once(':') {
                    let level = if level == "write" { "write" } else { "read" };
                    require(scope, level);
                }
            }
        }
    }
    wanted
}

/// Why minting a narrowed installation token failed.
#[derive(Debug, Error)]
pub enum MintError {
    /// The app key cannot sign a JWT.
    #[error(transparent)]
    Key(#[from] KeyError),
    /// The requested permission is one the factory app must never hold.
    #[error("the factory app must never request the permission `{0}`")]
    ForbiddenPermission(String),
    /// The app is not installed on the target repository.
    #[error("the factory app is not installed on `{owner}/{repo}`")]
    NotInstalled {
        /// Repository owner.
        owner: String,
        /// Repository name.
        repo: String,
    },
    /// The outputs step asked for a permission that no output kind needs.
    #[error("the outputs step never needs the permission `{0}`")]
    NotAnOutputPermission(String),
    /// GitHub gave the token more than the request asked for.
    #[error("the token holds `{scope}: {granted}`, but the request asked for `{requested}`")]
    TooBroad {
        /// The permission.
        scope: String,
        /// The level that the request asked for, or `none`.
        requested: String,
        /// The level that the token holds.
        granted: String,
    },
    /// GitHub rejected or failed an API call.
    #[error(transparent)]
    GitHub(#[from] GitHubError),
}

/// A short-lived installation token minted for one job of a stage.
#[derive(Clone, PartialEq, Eq)]
pub struct MintedToken {
    /// The installation access token. Redacted in `Debug`.
    pub token: SecretString,
    /// ISO-8601 expiration timestamp returned by GitHub.
    pub expires_at: String,
    /// Permissions actually granted on the token.
    pub permissions: BTreeMap<String, String>,
    /// Numeric installation id.
    pub installation_id: u64,
}

impl fmt::Debug for MintedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MintedToken")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("permissions", &self.permissions)
            .field("installation_id", &self.installation_id)
            .finish()
    }
}

#[derive(Deserialize)]
struct RawAccessToken {
    token: String,
    #[serde(default)]
    expires_at: String,
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

/// Mints a repository-scoped, permission-narrowed installation token for `owner/repo`.
///
/// # Errors
///
/// Returns [`MintError::ForbiddenPermission`] if any requested scope is in [`NEVER`],
/// [`MintError::NotInstalled`] on HTTP 404 from the installation lookup, [`MintError::Key`] when
/// `pem` cannot sign, or [`MintError::GitHub`] on API failure.
pub async fn mint_installation_token(
    client: &GitHubClient,
    (owner, repo): (&str, &str),
    app_id: u64,
    pem: &str,
    now: u64,
    permissions: &BTreeMap<String, String>,
) -> Result<MintedToken, MintError> {
    if let Some(scope) = permissions
        .keys()
        .find(|scope| NEVER.contains(&scope.as_str()))
    {
        return Err(MintError::ForbiddenPermission(scope.clone()));
    }
    let jwt = app_jwt(app_id, pem, now)?;
    let as_app = client.with_token(jwt);
    let installation: RawInstallation = match as_app
        .get_json(&format!("/repos/{owner}/{repo}/installation"))
        .await
    {
        Ok(found) => found,
        Err(error) if error.status() == Some(404) => {
            return Err(MintError::NotInstalled {
                owner: owner.to_owned(),
                repo: repo.to_owned(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    let payload = json!({
        "repositories": [repo],
        "permissions": permissions,
    })
    .to_string();
    let response = as_app
        .request(
            Method::Post,
            &format!("/app/installations/{}/access_tokens", installation.id),
            Some(payload),
        )
        .await?;
    let raw: RawAccessToken = crate::github::decode_json(
        Method::Post,
        "/app/installations/{installation_id}/access_tokens",
        &response.body,
    )?;
    Ok(MintedToken {
        token: SecretString::new(raw.token),
        expires_at: raw.expires_at,
        permissions: raw.permissions,
        installation_id: installation.id,
    })
}

/// Formats GitHub Actions `::add-mask::` directives for every non-empty line of each secret.
#[must_use]
pub fn mask_lines<'a>(secrets: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for secret in secrets {
        for raw_line in secret.lines() {
            let line = raw_line.trim_end_matches('\r');
            if !line.is_empty() {
                let _ = writeln!(out, "::add-mask::{line}");
            }
        }
    }
    out
}

/// Formats one `$GITHUB_OUTPUT` entry, using a unique heredoc delimiter for multi-line values.
///
/// `None` when the value holds a token-shaped string: step outputs are not masked, can show in
/// logs, and outlive the job, so a credential never goes into one.
#[must_use]
pub fn github_output_entry(key: &str, value: &str) -> Option<String> {
    if !millwright_diag::find_tokens(value).is_empty() {
        return None;
    }
    if !value.contains('\n') && !value.contains('\r') {
        return Some(format!("{key}={value}\n"));
    }
    let mut n = 0_u64;
    let delimiter = loop {
        let candidate = format!("MW_EOF_{n}");
        if !value.contains(&candidate) {
            break candidate;
        }
        n += 1;
    };
    Some(format!("{key}<<{delimiter}\n{value}\n{delimiter}\n"))
}

/// Reads the id variable, and, when `key` is given, asks GitHub with it.
///
/// # Errors
///
/// When GitHub fails in a way that is not "not found" or "not accepted".
pub async fn read(
    client: &GitHubClient,
    (owner, repo): (&str, &str),
    key_exists: Option<bool>,
    key: Option<&str>,
    now: u64,
) -> Result<AppState, GitHubError> {
    let path = format!("/repos/{owner}/{repo}/actions/variables/{APP_ID_VARIABLE}");
    let id = match client.get_json::<RawVariable>(&path).await {
        Ok(variable) => variable.value.trim().parse::<u64>().ok(),
        Err(error) if matches!(error.status(), Some(403 | 404)) => None,
        Err(error) => return Err(error),
    };
    let live = match (id, key) {
        (Some(id), Some(pem)) => Some(ask(client, (owner, repo), id, pem, now).await?),
        _ => None,
    };
    Ok(AppState {
        id,
        key_exists,
        live,
    })
}

async fn ask(
    client: &GitHubClient,
    (owner, repo): (&str, &str),
    id: u64,
    pem: &str,
    now: u64,
) -> Result<Live, GitHubError> {
    let Ok(jwt) = app_jwt(id, pem, now) else {
        return Ok(Live::Rejected);
    };
    let as_app = client.with_token(jwt);
    let app: RawApp = match as_app.get_json("/app").await {
        Ok(app) => app,
        Err(error) if matches!(error.status(), Some(401 | 403)) => return Ok(Live::Rejected),
        Err(error) => return Err(error),
    };
    match as_app
        .get_json::<RawInstallation>(&format!("/repos/{owner}/{repo}/installation"))
        .await
    {
        Ok(installation) => Ok(Live::Checked {
            slug: app.slug,
            installed: true,
            permissions: installation.permissions,
        }),
        Err(error) if error.status() == Some(404) => Ok(Live::Checked {
            slug: app.slug,
            installed: false,
            permissions: app.permissions,
        }),
        Err(error) => Err(error),
    }
}

/// The address of the app `name`.
#[must_use]
pub fn address(name: &str) -> Address {
    Address::new(ADAPTER, KIND, name)
}

/// The identity that the files ask for, as far as the comparison needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The name of the app.
    pub name: String,
    /// Whether the factory uses a GitHub App at all (and not the job's own token).
    pub uses_app: bool,
    /// Whether mw creates the app, as opposed to using one that exists.
    pub mw_manages_app: bool,
    /// Whether the app is shared by many repositories and owned by someone else.
    pub shared: bool,
}

fn rank(level: &str) -> u8 {
    match level {
        "write" => 2,
        "read" => 1,
        _ => 0,
    }
}

/// Whether `held` covers `wanted`: the same scope at the same level or higher.
#[must_use]
pub fn covers(held: &str, wanted: &str) -> bool {
    rank(held) >= rank(wanted)
}

/// Compares the identity that the files ask for with what exists.
///
/// An app that mw creates and that is not set up is blocked, with the command that sets it up.
/// An app that someone else owns (`existing`, `shared`) is never changed: a missing id, key,
/// installation, or permission is a `manual` step for the person who owns it.
#[must_use]
pub fn compare(
    identity: &Identity,
    wanted: &BTreeMap<String, String>,
    state: &AppState,
    repository: &str,
) -> (Vec<Change>, Vec<Address>) {
    if !identity.uses_app {
        return (Vec::new(), Vec::new());
    }
    let here = address(&identity.name);
    let manual = |action: Action, why: &str, help: Vec<String>| {
        (
            vec![Change {
                address: here.clone(),
                action,
                reason: Reason::Blocked,
                fields: Vec::new(),
                why: vec![why.to_owned()],
                help,
            }],
            Vec::new(),
        )
    };
    if state.id.is_none() || state.key_exists == Some(false) {
        return if identity.mw_manages_app {
            manual(
                Action::Blocked,
                "the factory app is not set up",
                vec!["create it: mw app create".to_owned()],
            )
        } else {
            let help = if identity.shared {
                vec![format!(
                    "ask the owner of the shared app to share the variable {APP_ID_VARIABLE} and the secret {APP_KEY_SECRET} with this repository"
                )]
            } else {
                vec![
                    format!("set the variable {APP_ID_VARIABLE} to the id of the app"),
                    format!("then store its private key: mw secrets set {APP_KEY_SECRET}"),
                ]
            };
            manual(
                Action::Manual,
                "the app that the factory uses is not connected to this repository",
                help,
            )
        };
    }
    match &state.live {
        None => (Vec::new(), vec![here]),
        Some(Live::Rejected) => manual(
            Action::Manual,
            "GitHub did not accept the key for the app",
            vec![format!(
                "check that {APP_ID_VARIABLE} is the id of the app and that the key belongs to it"
            )],
        ),
        Some(Live::Checked {
            slug,
            installed,
            permissions,
        }) => {
            if !installed {
                let help = if identity.shared {
                    format!("ask the owner of the app to install it on {repository}")
                } else {
                    format!("install it: https://github.com/apps/{slug}/installations/new")
                };
                return manual(
                    Action::Manual,
                    &format!("the app `{slug}` is not installed on {repository}"),
                    vec![help],
                );
            }
            let missing: Vec<String> = wanted
                .iter()
                .filter(|(scope, level)| {
                    !permissions
                        .get(*scope)
                        .is_some_and(|held| covers(held, level))
                })
                .map(|(scope, level)| format!("{scope}: {level}"))
                .collect();
            if missing.is_empty() {
                return (Vec::new(), vec![here]);
            }
            let (why, help) = if identity.shared {
                (
                    format!("the shared app `{slug}` lacks permissions this factory needs"),
                    "ask the owner of the app to add these permissions, then to approve them for the installation",
                )
            } else {
                (
                    format!("the app `{slug}` lacks permissions this factory needs"),
                    "add these permissions in the settings of the app, then approve them for the installation",
                )
            };
            let mut lines = vec![help.to_owned()];
            lines.extend(missing.iter().map(|line| format!("  {line}")));
            manual(Action::Manual, &why, lines)
        }
    }
}

#[cfg(test)]
mod tests;
