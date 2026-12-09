//! Cloud Run binary for `millwright-broker`.

use std::env;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use millwright_broker::audit::StdoutAuditSink;
use millwright_broker::github::{DEFAULT_GITHUB_API_URL, HttpGitHubApi};
use millwright_broker::oidc::{DEFAULT_OIDC_ISSUER, DEFAULT_OIDC_JWKS_URL, HttpJwksProvider};
use millwright_broker::policy::DEFAULT_ALLOWED_ENVIRONMENT;
use millwright_broker::server::bind_and_serve;
use millwright_broker::signer::{AppSigner, KmsSigner, LocalPemSigner};
use millwright_broker::{Broker, BrokerConfig};

enum RuntimeSigner {
    Kms(KmsSigner),
    Local(LocalPemSigner),
}

impl AppSigner for RuntimeSigner {
    fn sign_app_jwt(
        &self,
        app_id: u64,
        now_secs: u64,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<
                        zeroize::Zeroizing<String>,
                        millwright_broker::signer::SignerError,
                    >,
                > + Send
                + '_,
        >,
    > {
        match self {
            Self::Kms(signer) => signer.sign_app_jwt(app_id, now_secs),
            Self::Local(signer) => signer.sign_app_jwt(app_id, now_secs),
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    if let Err(err) = run().await {
        let _ = writeln!(io::stderr(), "millwright-broker: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<(), String> {
    let port: u16 = env::var("PORT")
        .unwrap_or_else(|_| "8080".to_owned())
        .parse()
        .map_err(|_| "PORT must be a valid TCP port".to_owned())?;
    let app_id: u64 = env::var("GITHUB_APP_ID")
        .map_err(|_| "GITHUB_APP_ID is required".to_owned())?
        .parse()
        .map_err(|_| "GITHUB_APP_ID must be a positive integer".to_owned())?;
    let audience = env::var("BROKER_AUDIENCE")
        .map_err(|_| "BROKER_AUDIENCE is required (canonical broker URL)".to_owned())?;
    let github_api_url =
        env::var("GITHUB_API_URL").unwrap_or_else(|_| DEFAULT_GITHUB_API_URL.to_owned());
    let oidc_issuer = env::var("OIDC_ISSUER").unwrap_or_else(|_| DEFAULT_OIDC_ISSUER.to_owned());
    let oidc_jwks_url =
        env::var("OIDC_JWKS_URL").unwrap_or_else(|_| DEFAULT_OIDC_JWKS_URL.to_owned());
    let allowed_environment =
        env::var("ALLOWED_ENVIRONMENT").unwrap_or_else(|_| DEFAULT_ALLOWED_ENVIRONMENT.to_owned());

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| format!("failed to build HTTP client: {err}"))?;

    let signer = if let Ok(key_version) = env::var("KMS_KEY_VERSION") {
        if key_version.trim().is_empty() {
            return Err("KMS_KEY_VERSION cannot be empty".to_owned());
        }
        RuntimeSigner::Kms(KmsSigner::new(key_version, client.clone()))
    } else if let Ok(pem) = env::var("LOCAL_PRIVATE_KEY_PEM") {
        let local = LocalPemSigner::from_pem(&pem)
            .map_err(|err| format!("LOCAL_PRIVATE_KEY_PEM invalid: {err}"))?;
        RuntimeSigner::Local(local)
    } else {
        return Err("either KMS_KEY_VERSION or LOCAL_PRIVATE_KEY_PEM must be set".to_owned());
    };

    let mut config = BrokerConfig::new(app_id, audience);
    config.oidc.issuer = oidc_issuer;
    config.allowed_environment = allowed_environment;

    let jwks = HttpJwksProvider::new(oidc_jwks_url, client.clone());
    let github = HttpGitHubApi::new(&github_api_url, client);
    let audit = StdoutAuditSink::default();
    let broker = Arc::new(Broker::new(config, jwks, signer, github, audit));

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
    bind_and_serve(addr, broker, shutdown_signal())
        .await
        .map_err(|err| format!("server exited with error: {err}"))
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
