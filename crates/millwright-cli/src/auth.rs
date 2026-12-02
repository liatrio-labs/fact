//! `mw auth`: local GitHub credential login (device flow), status, and logout
//! (`docs/specs/0006-identity-and-secrets.md`).

use std::io::Write;
use std::sync::{Arc, Mutex};

use millwright_adapters::auth::{
    AuthError, BrowserOpener, DEFAULT_DEVICE_SCOPES, DEFAULT_GITHUB_WEB_URL, EnvLookup,
    GITHUB_AUTHORIZE_APPS_URL, GhCli, KEYRING_GITHUB_ACCOUNT, KEYRING_SERVICE, KeyringTokenStore,
    SystemBrowser, SystemEnv, SystemGhCli, TokenSource, TokenStore, github_client_id,
    logout_github, poll_device_flow, resolve_github_token, start_device_flow,
};
use millwright_adapters::github::{AuthIdentity, DEFAULT_GITHUB_API_URL, GitHubClient, RateLimit};
use millwright_adapters::http::{
    Clock, ClockJitter, HttpTransport, Jitter, ReqwestTransport, Sleeper, SystemClock,
    TokioSleeper, block_on,
};
use millwright_diag::render::JsonDiagnostic;
use millwright_diag::{Diagnostic, codes, json};
use serde::Serialize;

use crate::cli::{AuthCommand, AuthSystem, GlobalArgs};
use crate::output::Output;

const RUNTIME: u8 = 1;
const AUTH_ERROR: u8 = 4;
const REMOTE_ERROR: u8 = 5;
const OFFLINE: u8 = 7;

pub(crate) struct AuthDeps {
    pub(crate) env: Arc<dyn EnvLookup>,
    pub(crate) store: Arc<dyn TokenStore>,
    pub(crate) gh: Arc<dyn GhCli>,
    pub(crate) browser: Arc<dyn BrowserOpener>,
    pub(crate) transport: Option<Arc<dyn HttpTransport>>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) sleeper: Arc<dyn Sleeper>,
    pub(crate) jitter: Arc<dyn Jitter>,
    pub(crate) api_base_url: String,
    pub(crate) web_base_url: String,
}

impl AuthDeps {
    pub(crate) fn live() -> Self {
        Self {
            env: Arc::new(SystemEnv),
            store: Arc::new(KeyringTokenStore),
            gh: Arc::new(SystemGhCli),
            browser: Arc::new(SystemBrowser),
            transport: None,
            clock: Arc::new(SystemClock),
            sleeper: Arc::new(TokioSleeper),
            jitter: Arc::new(ClockJitter),
            api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
            web_base_url: DEFAULT_GITHUB_WEB_URL.to_owned(),
        }
    }

    pub(crate) fn http_transport(&self) -> Result<Arc<dyn HttpTransport>, Box<Diagnostic>> {
        if let Some(transport) = &self.transport {
            return Ok(Arc::clone(transport));
        }
        ReqwestTransport::new()
            .map(|t| Arc::new(t) as Arc<dyn HttpTransport>)
            .map_err(|err| {
                Box::new(
                    Diagnostic::new(&codes::MW0706, "failed to initialize HTTP client")
                        .note(err.to_string()),
                )
            })
    }
}

#[derive(Debug, Serialize)]
struct RedactedTokenMarker {
    redacted: bool,
}

#[derive(Debug, Serialize)]
struct JsonRateLimit {
    limit: u32,
    remaining: u32,
    reset_epoch_secs: u64,
}

impl From<RateLimit> for JsonRateLimit {
    fn from(value: RateLimit) -> Self {
        Self {
            limit: value.limit,
            remaining: value.remaining,
            reset_epoch_secs: value.reset_epoch_secs,
        }
    }
}

#[derive(Debug, Serialize)]
struct AuthStatusDocument {
    schema: &'static str,
    mw_version: &'static str,
    system: &'static str,
    authenticated: bool,
    source: Option<&'static str>,
    account: Option<String>,
    name: Option<String>,
    scopes: Vec<String>,
    token: Option<RedactedTokenMarker>,
    rate_limit: Option<JsonRateLimit>,
    diagnostics: Vec<JsonDiagnostic>,
}

#[derive(Debug, Serialize)]
struct AuthLoginDocument {
    schema: &'static str,
    mw_version: &'static str,
    system: &'static str,
    stored_in: Option<&'static str>,
    scopes: Vec<String>,
    token: Option<RedactedTokenMarker>,
    diagnostics: Vec<JsonDiagnostic>,
}

#[derive(Debug, Serialize)]
struct AuthLogoutDocument {
    schema: &'static str,
    mw_version: &'static str,
    system: &'static str,
    removed_from_keychain: bool,
    remaining_source: Option<&'static str>,
    revoke_url: &'static str,
    diagnostics: Vec<JsonDiagnostic>,
}

/// Dispatch `mw auth <subcommand>`.
pub(crate) fn run<O: Write, E: Write>(
    command: &AuthCommand,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(command, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    command: &AuthCommand,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    match command {
        AuthCommand::Login(args) => match args.system {
            AuthSystem::Github => run_login(global, deps, output),
        },
        AuthCommand::Status(args) => match args.system {
            AuthSystem::Github => run_status(global, deps, output),
        },
        AuthCommand::Logout(args) => match args.system {
            AuthSystem::Github => run_logout(global, deps, output),
        },
    }
}

fn run_login<O: Write, E: Write>(
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    if global.offline {
        let diag = Diagnostic::new(
            &codes::MW0707,
            "`mw auth login github` requires network access",
        )
        .help("re-run without `--offline` to sign in via GitHub");
        return emit_login_error(global.json, &diag, OFFLINE, output);
    }

    let transport = match deps.http_transport() {
        Ok(t) => t,
        Err(diag) => return emit_login_error(global.json, &diag, RUNTIME, output),
    };

    let client_id = github_client_id(deps.env.as_ref());
    let challenge = match block_on(start_device_flow(
        transport.as_ref(),
        &deps.web_base_url,
        &client_id,
        DEFAULT_DEVICE_SCOPES,
    )) {
        Ok(Ok(challenge)) => challenge,
        Ok(Err(err)) => {
            return emit_login_error(global.json, &err.to_diagnostic(), AUTH_ERROR, output);
        }
        Err(err) => {
            let diag = Diagnostic::new(&codes::MW0003, "could not start async runtime")
                .note(err.to_string());
            return emit_login_error(global.json, &diag, RUNTIME, output);
        }
    };

    output.hint(&format!(
        "! First copy your one-time code: {}",
        challenge.user_code
    ));
    output.hint(&format!(
        "  Open {} to continue...",
        challenge.verification_uri
    ));
    if let Err(err) = deps.browser.open(&challenge.verification_uri)
        && global.verbose > 0
    {
        output.hint(&format!("  (could not open browser automatically: {err})"));
    }

    let login = match block_on(poll_device_flow(
        transport.as_ref(),
        deps.clock.as_ref(),
        deps.sleeper.as_ref(),
        &deps.web_base_url,
        &client_id,
        &challenge,
    )) {
        Ok(Ok(login)) => login,
        Ok(Err(err)) => {
            return emit_login_error(global.json, &err.to_diagnostic(), AUTH_ERROR, output);
        }
        Err(err) => {
            let diag = Diagnostic::new(&codes::MW0003, "could not run async runtime")
                .note(err.to_string());
            return emit_login_error(global.json, &diag, RUNTIME, output);
        }
    };

    if let Err(err) = deps
        .store
        .set(KEYRING_SERVICE, KEYRING_GITHUB_ACCOUNT, &login.token)
    {
        let diag = AuthError::Keychain(err).to_diagnostic();
        return emit_login_error(global.json, &diag, AUTH_ERROR, output);
    }

    let scopes = split_scopes(&login.scope);
    if global.json {
        let doc = AuthLoginDocument {
            schema: "mw.auth.login/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            system: "github",
            stored_in: Some(TokenSource::Keychain.json_name()),
            scopes,
            token: Some(RedactedTokenMarker { redacted: true }),
            diagnostics: Vec::new(),
        };
        return emit_json(&doc, 0, output);
    }

    let scope_note = if scopes.is_empty() {
        String::new()
    } else {
        format!(" ({})", scopes.join(", "))
    };
    output.result(&format!(
        "GitHub: signed in and stored token in OS keychain{scope_note}"
    ));
    0
}

fn run_status<O: Write, E: Write>(
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    if global.offline {
        let diag = Diagnostic::new(
            &codes::MW0707,
            "`mw auth status github` requires network access",
        )
        .help("re-run without `--offline` to verify your token and scopes with GitHub");
        return emit_status_error(global.json, None, &diag, OFFLINE, output);
    }

    let resolved =
        match resolve_github_token(deps.env.as_ref(), deps.store.as_ref(), deps.gh.as_ref()) {
            Ok(resolved) => resolved,
            Err(err) => {
                return emit_status_error(
                    global.json,
                    None,
                    &err.to_diagnostic(),
                    AUTH_ERROR,
                    output,
                );
            }
        };

    let transport = match deps.http_transport() {
        Ok(t) => t,
        Err(diag) => {
            return emit_status_error(global.json, Some(resolved.source), &diag, RUNTIME, output);
        }
    };

    let traces = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut client = GitHubClient::with_transport(resolved.token, transport)
        .with_api_base_url(deps.api_base_url.clone())
        .with_clock(Arc::clone(&deps.clock))
        .with_sleeper(Arc::clone(&deps.sleeper))
        .with_jitter(Arc::clone(&deps.jitter));
    if global.verbose >= 2 {
        let sink = Arc::clone(&traces);
        client = client.with_trace(Arc::new(move |line| {
            if let Ok(mut guard) = sink.lock() {
                guard.push(line.to_owned());
            }
        }));
    }

    let result = block_on(client.authenticated_user());
    if let Ok(guard) = traces.lock() {
        for line in guard.iter() {
            output.hint(line);
        }
    }

    match result {
        Ok(Ok(identity)) => emit_status_ok(global.json, resolved.source, identity, output),
        Ok(Err(err)) => {
            let code = if err.is_auth_or_permission() {
                AUTH_ERROR
            } else {
                REMOTE_ERROR
            };
            emit_status_error(
                global.json,
                Some(resolved.source),
                &err.to_diagnostic(),
                code,
                output,
            )
        }
        Err(err) => {
            let diag = Diagnostic::new(&codes::MW0003, "could not run async runtime")
                .note(err.to_string());
            emit_status_error(global.json, Some(resolved.source), &diag, RUNTIME, output)
        }
    }
}

fn run_logout<O: Write, E: Write>(
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    let outcome = match logout_github(deps.store.as_ref(), deps.env.as_ref(), deps.gh.as_ref()) {
        Ok(outcome) => outcome,
        Err(err) => {
            let diag = err.to_diagnostic();
            if global.json {
                let doc = AuthLogoutDocument {
                    schema: "mw.auth.logout/v1",
                    mw_version: env!("CARGO_PKG_VERSION"),
                    system: "github",
                    removed_from_keychain: false,
                    remaining_source: None,
                    revoke_url: GITHUB_AUTHORIZE_APPS_URL,
                    diagnostics: vec![json(&diag)],
                };
                return emit_json(&doc, AUTH_ERROR, output);
            }
            output.diagnostic(&diag);
            return AUTH_ERROR;
        }
    };

    if global.json {
        let doc = AuthLogoutDocument {
            schema: "mw.auth.logout/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            system: "github",
            removed_from_keychain: outcome.removed_from_keychain,
            remaining_source: outcome.remaining_source.map(TokenSource::json_name),
            revoke_url: GITHUB_AUTHORIZE_APPS_URL,
            diagnostics: Vec::new(),
        };
        return emit_json(&doc, 0, output);
    }

    if outcome.removed_from_keychain {
        output.result("GitHub: removed stored credential from OS keychain");
    } else {
        output.result("GitHub: no credential stored in OS keychain");
    }
    output.result(&format!(
        "Revoke OAuth authorization in GitHub: {GITHUB_AUTHORIZE_APPS_URL}"
    ));
    if let Some(remaining) = outcome.remaining_source {
        output.hint(&format!(
            "note: `{}` is still set and will be used by mw commands",
            remaining.label()
        ));
    }
    0
}

fn emit_status_ok<O: Write, E: Write>(
    json_mode: bool,
    source: TokenSource,
    identity: AuthIdentity,
    output: &mut Output<O, E>,
) -> u8 {
    if json_mode {
        let doc = AuthStatusDocument {
            schema: "mw.auth.status/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            system: "github",
            authenticated: true,
            source: Some(source.json_name()),
            account: Some(identity.login),
            name: identity.name,
            scopes: identity.scopes,
            token: Some(RedactedTokenMarker { redacted: true }),
            rate_limit: identity.rate_limit.map(JsonRateLimit::from),
            diagnostics: Vec::new(),
        };
        return emit_json(&doc, 0, output);
    }

    let scopes = if identity.scopes.is_empty() {
        "fine-grained or app token".to_owned()
    } else {
        identity.scopes.join(", ")
    };
    let rate_limit = identity.rate_limit.map_or_else(String::new, |rl| {
        format!(" · {}/{} API calls remaining", rl.remaining, rl.limit)
    });
    output.result(&format!(
        "GitHub: signed in as {} via {} ({scopes}){rate_limit}",
        identity.login,
        source.label()
    ));
    0
}

fn emit_status_error<O: Write, E: Write>(
    json_mode: bool,
    source: Option<TokenSource>,
    diag: &Diagnostic,
    exit_code: u8,
    output: &mut Output<O, E>,
) -> u8 {
    if json_mode {
        let doc = AuthStatusDocument {
            schema: "mw.auth.status/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            system: "github",
            authenticated: false,
            source: source.map(TokenSource::json_name),
            account: None,
            name: None,
            scopes: Vec::new(),
            token: None,
            rate_limit: None,
            diagnostics: vec![json(diag)],
        };
        return emit_json(&doc, exit_code, output);
    }
    output.diagnostic(diag);
    exit_code
}

fn emit_login_error<O: Write, E: Write>(
    json_mode: bool,
    diag: &Diagnostic,
    exit_code: u8,
    output: &mut Output<O, E>,
) -> u8 {
    if json_mode {
        let doc = AuthLoginDocument {
            schema: "mw.auth.login/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            system: "github",
            stored_in: None,
            scopes: Vec::new(),
            token: None,
            diagnostics: vec![json(diag)],
        };
        return emit_json(&doc, exit_code, output);
    }
    output.diagnostic(diag);
    exit_code
}

fn emit_json<T: Serialize, O: Write, E: Write>(
    doc: &T,
    exit_code: u8,
    output: &mut Output<O, E>,
) -> u8 {
    match serde_json::to_string_pretty(doc) {
        Ok(text) => {
            output.result(&text);
            exit_code
        }
        Err(error) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not write JSON output")
                    .note(error.to_string()),
            );
            RUNTIME
        }
    }
}

fn split_scopes(raw: &str) -> Vec<String> {
    raw.split([',', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime};

    use anstream::{AutoStream, ColorChoice};
    use clap::Parser;
    use millwright_adapters::auth::{DEFAULT_GITHUB_CLIENT_ID, TokenStoreError};
    use millwright_adapters::http::ZeroJitter;
    use millwright_adapters::secret::SecretString;
    use millwright_testkit::SyncClock;
    use millwright_testkit::http::{
        Cassette, Exchange, RecordedRequest, RecordedResponse, ReplayTransport,
    };

    use super::*;
    use crate::cli::{Cli, Command};

    #[derive(Debug, Default)]
    struct TestEnv(BTreeMap<String, String>);

    impl EnvLookup for TestEnv {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    #[derive(Debug, Default)]
    struct TestStore {
        entries: Mutex<BTreeMap<(String, String), SecretString>>,
        unavailable: Option<String>,
    }

    impl TokenStore for TestStore {
        fn get(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<SecretString>, TokenStoreError> {
            if let Some(msg) = &self.unavailable {
                return Err(TokenStoreError::Unavailable(msg.clone()));
            }
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(&(service.to_owned(), account.to_owned()))
                .cloned())
        }

        fn set(
            &self,
            service: &str,
            account: &str,
            token: &SecretString,
        ) -> Result<(), TokenStoreError> {
            if let Some(msg) = &self.unavailable {
                return Err(TokenStoreError::Unavailable(msg.clone()));
            }
            self.entries
                .lock()
                .unwrap()
                .insert((service.to_owned(), account.to_owned()), token.clone());
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<bool, TokenStoreError> {
            if let Some(msg) = &self.unavailable {
                return Err(TokenStoreError::Unavailable(msg.clone()));
            }
            Ok(self
                .entries
                .lock()
                .unwrap()
                .remove(&(service.to_owned(), account.to_owned()))
                .is_some())
        }
    }

    #[derive(Debug, Default)]
    struct TestGh(Option<String>);

    impl GhCli for TestGh {
        fn auth_token(&self) -> Result<Option<SecretString>, String> {
            Ok(self.0.as_ref().map(SecretString::new))
        }
    }

    #[derive(Debug, Default)]
    struct TestBrowser(Mutex<Vec<String>>);

    impl BrowserOpener for TestBrowser {
        fn open(&self, url: &str) -> Result<(), String> {
            self.0.lock().unwrap().push(url.to_owned());
            Ok(())
        }
    }

    fn run_cli(args: &[&str], deps: &AuthDeps) -> (u8, String, String) {
        let cli = Cli::try_parse_from(args).unwrap();
        let Command::Auth(auth_cmd) = &cli.command else {
            panic!("expected auth subcommand");
        };
        let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
        let mut output = Output::new(plain(), plain());
        let code = run_with_deps(auth_cmd, &cli.global, deps, &mut output);
        let (out, err) = output.into_parts();
        (
            code,
            String::from_utf8(out.into_inner()).unwrap(),
            String::from_utf8(err.into_inner()).unwrap(),
        )
    }

    fn test_deps(
        env: TestEnv,
        store: Arc<TestStore>,
        replay: Option<ReplayTransport>,
    ) -> (AuthDeps, Arc<TestBrowser>, Arc<SyncClock>) {
        let browser = Arc::new(TestBrowser::default());
        let clock = Arc::new(SyncClock::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        ));
        let deps = AuthDeps {
            env: Arc::new(env),
            store,
            gh: Arc::new(TestGh(None)),
            browser: browser.clone(),
            transport: replay.map(|r| Arc::new(r) as Arc<dyn HttpTransport>),
            clock: clock.clone(),
            sleeper: clock.clone(),
            jitter: Arc::new(ZeroJitter),
            api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
            web_base_url: DEFAULT_GITHUB_WEB_URL.to_owned(),
        };
        (deps, browser, clock)
    }

    #[test]
    fn offline_blocks_login_and_status_with_exit_seven_and_allows_logout() {
        let store = Arc::new(TestStore::default());
        let (deps, _, _) = test_deps(TestEnv::default(), store, None);

        let (code, out, err) = run_cli(&["mw", "--offline", "auth", "login", "github"], &deps);
        assert_eq!(code, OFFLINE);
        assert_eq!(out, "");
        assert!(err.contains("MW0707"), "{err}");

        let (code, out, err) = run_cli(&["mw", "--offline", "auth", "status", "github"], &deps);
        assert_eq!(code, OFFLINE);
        assert_eq!(out, "");
        assert!(err.contains("MW0707"), "{err}");

        let (code, out, _) = run_cli(&["mw", "--offline", "auth", "logout", "github"], &deps);
        assert_eq!(code, 0);
        assert!(out.contains("no credential stored"), "{out}");
    }

    #[test]
    fn login_device_flow_polls_pending_and_slow_down_then_stores_in_keychain() {
        let cassette = Cassette::new(vec![
            Exchange {
                request: RecordedRequest {
                    method: "POST".to_owned(),
                    path: "/login/device/code".to_owned(),
                    headers: BTreeMap::new(),
                    body: Some(format!(
                        r#"{{"client_id":"{DEFAULT_GITHUB_CLIENT_ID}","scope":"repo read:org"}}"#
                    )),
                },
                response: RecordedResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"device_code":"dev_123","user_code":"ABCD-5678","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#.to_owned(),
                },
            },
            Exchange {
                request: RecordedRequest {
                    method: "POST".to_owned(),
                    path: "/login/oauth/access_token".to_owned(),
                    headers: BTreeMap::new(),
                    body: Some(format!(
                        r#"{{"client_id":"{DEFAULT_GITHUB_CLIENT_ID}","device_code":"dev_123","grant_type":"urn:ietf:params:oauth:grant-type:device_code"}}"#
                    )),
                },
                response: RecordedResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"error":"authorization_pending"}"#.to_owned(),
                },
            },
            Exchange {
                request: RecordedRequest {
                    method: "POST".to_owned(),
                    path: "/login/oauth/access_token".to_owned(),
                    headers: BTreeMap::new(),
                    body: Some(format!(
                        r#"{{"client_id":"{DEFAULT_GITHUB_CLIENT_ID}","device_code":"dev_123","grant_type":"urn:ietf:params:oauth:grant-type:device_code"}}"#
                    )),
                },
                response: RecordedResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"error":"slow_down"}"#.to_owned(),
                },
            },
            Exchange {
                request: RecordedRequest {
                    method: "POST".to_owned(),
                    path: "/login/oauth/access_token".to_owned(),
                    headers: BTreeMap::new(),
                    body: Some(format!(
                        r#"{{"client_id":"{DEFAULT_GITHUB_CLIENT_ID}","device_code":"dev_123","grant_type":"urn:ietf:params:oauth:grant-type:device_code"}}"#
                    )),
                },
                response: RecordedResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"access_token":"tok_device_secret","token_type":"bearer","scope":"repo,read:org"}"#.to_owned(),
                },
            },
        ]);

        let store = Arc::new(TestStore::default());
        let replay = ReplayTransport::new(cassette);
        let (deps, browser, clock) = test_deps(TestEnv::default(), store.clone(), Some(replay));

        let (code, out, err) = run_cli(&["mw", "auth", "login", "github"], &deps);
        assert_eq!(code, 0, "stderr: {err}");
        assert!(out.contains("stored token in OS keychain"), "{out}");
        assert!(!out.contains("tok_device_secret"), "{out}");
        assert!(err.contains("ABCD-5678"), "{err}");
        assert_eq!(
            *browser.0.lock().unwrap(),
            vec!["https://github.com/login/device"]
        );
        assert_eq!(
            clock.sleeps(),
            vec![
                Duration::from_secs(5),
                Duration::from_secs(5),
                Duration::from_secs(10),
            ]
        );
        let saved = store
            .get(KEYRING_SERVICE, KEYRING_GITHUB_ACCOUNT)
            .unwrap()
            .unwrap();
        assert_eq!(saved.expose(), "tok_device_secret");
    }

    #[test]
    fn login_when_keychain_unavailable_reports_mw0704_and_never_prints_token() {
        let cassette = Cassette::new(vec![
            Exchange {
                request: RecordedRequest {
                    method: "POST".to_owned(),
                    path: "/login/device/code".to_owned(),
                    headers: BTreeMap::new(),
                    body: Some(format!(
                        r#"{{"client_id":"{DEFAULT_GITHUB_CLIENT_ID}","scope":"repo read:org"}}"#
                    )),
                },
                response: RecordedResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"device_code":"dev_1","user_code":"WXYZ-1111","verification_uri":"https://github.com/login/device","expires_in":900,"interval":5}"#.to_owned(),
                },
            },
            Exchange {
                request: RecordedRequest {
                    method: "POST".to_owned(),
                    path: "/login/oauth/access_token".to_owned(),
                    headers: BTreeMap::new(),
                    body: Some(format!(
                        r#"{{"client_id":"{DEFAULT_GITHUB_CLIENT_ID}","device_code":"dev_1","grant_type":"urn:ietf:params:oauth:grant-type:device_code"}}"#
                    )),
                },
                response: RecordedResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: r#"{"access_token":"tok_must_not_leak","token_type":"bearer","scope":"repo"}"#.to_owned(),
                },
            },
        ]);

        let store = Arc::new(TestStore {
            entries: Mutex::default(),
            unavailable: Some("no secret service".to_owned()),
        });
        let (deps, _, _) = test_deps(
            TestEnv::default(),
            store,
            Some(ReplayTransport::new(cassette)),
        );

        let (code, out, err) = run_cli(&["mw", "auth", "login", "github"], &deps);
        assert_eq!(code, AUTH_ERROR);
        assert_eq!(out, "");
        assert!(err.contains("MW0704"), "{err}");
        assert!(err.contains("GH_TOKEN"), "{err}");
        assert!(!err.contains("tok_must_not_leak"), "{err}");
    }

    #[test]
    fn status_reports_account_scopes_json_and_vv_traces_without_leaking_token() {
        let token_val = format!("{}{}", "ghp_", "0123456789abcdef0123456789");
        let mut env = TestEnv::default();
        env.0.insert("GH_TOKEN".to_owned(), token_val.clone());

        let cassette = Cassette::new(vec![Exchange {
            request: RecordedRequest {
                method: "GET".to_owned(),
                path: "/user".to_owned(),
                headers: BTreeMap::new(),
                body: None,
            },
            response: RecordedResponse {
                status: 200,
                headers: BTreeMap::from([
                    ("x-oauth-scopes".to_owned(), "repo, read:org".to_owned()),
                    ("x-ratelimit-limit".to_owned(), "5000".to_owned()),
                    ("x-ratelimit-remaining".to_owned(), "4999".to_owned()),
                    ("x-ratelimit-reset".to_owned(), "1800003600".to_owned()),
                ]),
                body: r#"{"id":42,"login":"octocat","name":"The Octocat"}"#.to_owned(),
            },
        }]);
        let store = Arc::new(TestStore::default());
        let (deps, _, _) = test_deps(env, store, Some(ReplayTransport::new(cassette)));

        let (code, out, err) = run_cli(&["mw", "-vv", "auth", "status", "github"], &deps);
        assert_eq!(code, 0, "{err}");
        assert!(
            out.contains("signed in as octocat via GH_TOKEN (repo, read:org)"),
            "{out}"
        );
        assert!(out.contains("4999/5000 API calls remaining"), "{out}");
        assert!(err.contains("HTTP GET /user -> 200"), "{err}");
        assert!(!out.contains(&token_val));
        assert!(!err.contains(&token_val));

        let cassette2 = Cassette::new(vec![Exchange {
            request: RecordedRequest {
                method: "GET".to_owned(),
                path: "/user".to_owned(),
                headers: BTreeMap::new(),
                body: None,
            },
            response: RecordedResponse {
                status: 200,
                headers: BTreeMap::from([("x-oauth-scopes".to_owned(), "repo".to_owned())]),
                body: r#"{"id":42,"login":"octocat","name":null}"#.to_owned(),
            },
        }]);
        let mut env2 = TestEnv::default();
        env2.0.insert("GH_TOKEN".to_owned(), token_val);
        let (deps2, _, _) = test_deps(
            env2,
            Arc::new(TestStore::default()),
            Some(ReplayTransport::new(cassette2)),
        );
        let (code2, out2, err2) = run_cli(&["mw", "--json", "auth", "status", "github"], &deps2);
        assert_eq!(code2, 0);
        assert_eq!(err2, "");
        let parsed: serde_json::Value = serde_json::from_str(&out2).unwrap();
        assert_eq!(parsed["schema"], "mw.auth.status/v1");
        assert_eq!(parsed["authenticated"], true);
        assert_eq!(parsed["source"], "gh_token");
        assert_eq!(parsed["account"], "octocat");
        assert_eq!(parsed["token"]["redacted"], true);
    }
}
