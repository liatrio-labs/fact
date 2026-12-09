//! `mw run token`: exchange a GitHub Actions OIDC token for a short-lived GitHub App installation
//! token via the millwright broker, mask it in GitHub Actions logs, and write it to a `0600` file.
//!
//! See `docs/specs/0010-github-identity-broker.md`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use millwright_adapters::auth::EnvLookup;
use millwright_adapters::broker::{
    BROKER_AUDIENCE_ENV, BROKER_URL_ENV, TOKEN_FILE_ENV, exchange_oidc_token,
};
use millwright_adapters::http::{HttpTransport, ReqwestTransport, block_on};
use millwright_config::identity::DEFAULT_BROKER_URL;
use millwright_diag::{Diagnostic, codes};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, RunTokenArgs};
use crate::output::Output;

const RUNTIME: u8 = 1;
const REMOTE: u8 = 5;
const OFFLINE: u8 = 7;

#[derive(Serialize)]
struct TokenJson {
    ok: bool,
    read_only: bool,
    out: String,
    expires_at: String,
    permissions: std::collections::BTreeMap<String, String>,
}

pub(crate) fn run<O: Write, E: Write>(
    args: &RunTokenArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let deps = AuthDeps::live();
    let transport: Arc<dyn HttpTransport> = match ReqwestTransport::new() {
        Ok(transport) => Arc::new(transport),
        Err(error) => {
            output.diagnostic(&Diagnostic::new(
                &codes::MW0003,
                format!("cannot initialize HTTP transport: {error}"),
            ));
            return RUNTIME;
        }
    };
    run_with(args, global, &deps, transport.as_ref(), output)
}

pub(crate) fn run_with<O: Write, E: Write>(
    args: &RunTokenArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    transport: &dyn HttpTransport,
    output: &mut Output<O, E>,
) -> u8 {
    if global.offline {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0707,
                "`mw run token` contacts the millwright broker and cannot run offline",
            )
            .help("run it without --offline"),
        );
        return OFFLINE;
    }

    let Some(out_path) = resolve_out_path(args, &*deps.env) else {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0003,
                format!("no token output path: pass --out or set {TOKEN_FILE_ENV}"),
            )
            .help(format!(
                "set {TOKEN_FILE_ENV}=${{{{ runner.temp }}}}/mw-token or pass --out <PATH>"
            )),
        );
        return RUNTIME;
    };

    let (Some(oidc_url), Some(oidc_bearer)) = (
        deps.env.var("ACTIONS_ID_TOKEN_REQUEST_URL"),
        deps.env.var("ACTIONS_ID_TOKEN_REQUEST_TOKEN"),
    ) else {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0003,
                "GitHub Actions OIDC environment variables are not set",
            )
            .note("ACTIONS_ID_TOKEN_REQUEST_URL and ACTIONS_ID_TOKEN_REQUEST_TOKEN are required")
            .help("run `mw run token` inside a GitHub Actions job with `permissions: { id-token: write }`"),
        );
        return RUNTIME;
    };

    let broker_url = args
        .broker_url
        .clone()
        .or_else(|| deps.env.var(BROKER_URL_ENV))
        .unwrap_or_else(|| DEFAULT_BROKER_URL.to_owned());
    let audience = args
        .audience
        .clone()
        .or_else(|| deps.env.var(BROKER_AUDIENCE_ENV))
        .unwrap_or_else(|| broker_url.clone());

    let minted = match block_on(exchange_oidc_token(
        transport,
        &broker_url,
        &audience,
        &oidc_url,
        &oidc_bearer,
        args.read_only,
    )) {
        Ok(Ok(minted)) => minted,
        Ok(Err(error)) => {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0003,
                    format!("broker token exchange failed: {error}"),
                )
                .help("check that the millwright GitHub App is installed on this repository and the job runs in the configured default-branch environment"),
            );
            return REMOTE;
        }
        Err(error) => {
            output.diagnostic(&Diagnostic::new(
                &codes::MW0003,
                format!("broker runtime failed: {error}"),
            ));
            return RUNTIME;
        }
    };

    emit_token_result(args, global, deps, &out_path, minted, output)
}

fn emit_token_result<O: Write, E: Write>(
    args: &RunTokenArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    out_path: &std::path::Path,
    minted: millwright_adapters::broker::BrokerToken,
    output: &mut Output<O, E>,
) -> u8 {
    if deps.env.var("GITHUB_ACTIONS").as_deref() == Some("true") {
        output.result(&format!("::add-mask::{}", minted.token.expose()));
    }

    if let Err(error) = write_secret_file(out_path, minted.token.expose()) {
        output.diagnostic(&Diagnostic::new(
            &codes::MW0003,
            format!("cannot write token file {}: {error}", out_path.display()),
        ));
        return RUNTIME;
    }

    if global.json {
        if let Ok(text) = serde_json::to_string_pretty(&TokenJson {
            ok: true,
            read_only: args.read_only,
            out: out_path.display().to_string(),
            expires_at: minted.expires_at,
            permissions: minted.permissions,
        }) {
            output.result(&text);
        }
    } else if !global.quiet {
        let mode = if args.read_only { "read-only " } else { "" };
        output.hint(&format!(
            "minted {mode}millwright token (expires {}) -> {}",
            minted.expires_at,
            out_path.display()
        ));
    }
    0
}

fn resolve_out_path(args: &RunTokenArgs, env: &dyn EnvLookup) -> Option<PathBuf> {
    args.out
        .clone()
        .or_else(|| env.var(TOKEN_FILE_ENV).map(PathBuf::from))
}

fn write_secret_file(path: &std::path::Path, token: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("mw-tmp");
    let _ = fs::remove_file(&tmp);

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(token.as_bytes())?;
    file.flush()?;
    drop(file);
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use std::collections::BTreeMap;
    use std::sync::Arc;

    use anstream::{AutoStream, ColorChoice};
    use clap::Parser;
    use millwright_adapters::http::{
        BoxFuture, HttpRequest, HttpResponse, HttpTransport, TransportError,
    };

    use super::*;
    use crate::cli::Cli;
    use crate::testing::{self, Env};

    #[derive(Debug)]
    struct StubTransport;

    impl HttpTransport for StubTransport {
        fn send(
            &self,
            request: HttpRequest,
        ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
            Box::pin(async move {
                if request.url.starts_with("https://oidc.example/") {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: r#"{"value":"oidc-jwt-1"}"#.to_owned(),
                    });
                }
                if request.url == "https://broker.example/token" {
                    return Ok(HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: r#"{"token":"tok-minted-value","expires_at":"2026-12-09T17:00:00Z","permissions":{"contents":"read","metadata":"read"}}"#.to_owned(),
                    });
                }
                Ok(HttpResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: String::new(),
                })
            })
        }
    }

    #[test]
    fn writes_0600_token_file_and_masks_in_actions() {
        let dir = std::env::temp_dir().join(format!("mw-token-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let out_file = dir.join("mw-token");
        let mut deps = testing::deps(true, Some(Arc::new(StubTransport)));
        deps.env = Arc::new(Env(BTreeMap::from([
            (
                "ACTIONS_ID_TOKEN_REQUEST_URL".to_owned(),
                "https://oidc.example/req".to_owned(),
            ),
            (
                "ACTIONS_ID_TOKEN_REQUEST_TOKEN".to_owned(),
                "oidc-bearer".to_owned(),
            ),
            (
                "MW_BROKER_URL".to_owned(),
                "https://broker.example".to_owned(),
            ),
            ("GITHUB_ACTIONS".to_owned(), "true".to_owned()),
        ])));
        let args = RunTokenArgs {
            read_only: true,
            out: Some(out_file.clone()),
            broker_url: None,
            audience: None,
        };
        let cli = Cli::try_parse_from(["mw", "run", "token"]).expect("parses");
        let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
        let mut output = Output::new(plain(), plain());
        let code = run_with(&args, &cli.global, &deps, &StubTransport, &mut output);
        assert_eq!(code, 0);
        assert_eq!(
            fs::read_to_string(&out_file).expect("read token"),
            "tok-minted-value"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&out_file).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let (out, err) = output.into_parts();
        let stdout = String::from_utf8(out.into_inner()).expect("utf8");
        let stderr = String::from_utf8(err.into_inner()).expect("utf8");
        assert!(stdout.contains("::add-mask::tok-minted-value"));
        assert!(!stderr.contains("tok-minted-value"));
    }
}
