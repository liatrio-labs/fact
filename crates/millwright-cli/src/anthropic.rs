//! The Anthropic credential that `provider: claude-managed` uses
//! (`docs/specs/0004-providers.md#claude-managed-agents`). Inside GitHub Actions the only
//! credential is workload identity federation: the job's OIDC token, exchanged for a short-lived
//! access token. On a laptop mw follows the SDK's order: `ANTHROPIC_API_KEY`,
//! `ANTHROPIC_AUTH_TOKEN`, the federation variables, then the `ant` CLI login.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use millwright_adapters::http::HttpTransport;
use millwright_adapters::managed::{
    self, Credential, Federation, FederationIds, GitHubOidc, IdentityFile, IdentityText,
    IdentityToken, ManagedClient,
};
use millwright_adapters::secret::SecretString;
use serde_json::Value;

use crate::auth::AuthDeps;

const OIDC_URL: &str = "ACTIONS_ID_TOKEN_REQUEST_URL";
const OIDC_TOKEN: &str = "ACTIONS_ID_TOKEN_REQUEST_TOKEN";
const AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
const BASE_URL: &str = "ANTHROPIC_BASE_URL";
const IDENTITY_FILE_NAME: &str = "mw-anthropic-identity.jwt";

/// The factory name that the Managed Agents resources and their plan addresses use.
pub(crate) fn factory_name(shape: &millwright_config::plan::FactoryShape) -> &str {
    shape.name.as_deref().unwrap_or("factory")
}

pub(crate) fn in_actions(deps: &AuthDeps) -> bool {
    deps.env.var("GITHUB_ACTIONS").as_deref() == Some("true")
}

fn set(deps: &AuthDeps, name: &str) -> Option<String> {
    deps.env
        .var(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn federation_ids(deps: &AuthDeps) -> Option<FederationIds> {
    Some(FederationIds {
        rule: set(deps, managed::RULE_VARIABLE)?,
        organization: set(deps, managed::ORGANIZATION_VARIABLE)?,
        workspace: set(deps, managed::WORKSPACE_VARIABLE),
        service_account: set(deps, managed::SERVICE_ACCOUNT_VARIABLE),
    })
}

/// The credential for this process, or why there is none.
pub(crate) fn credential(
    deps: &AuthDeps,
    transport: &Arc<dyn HttpTransport>,
) -> Result<Credential, String> {
    if in_actions(deps) {
        return actions_credential(deps, transport);
    }
    if let Some(key) = set(deps, managed::API_KEY_ENV) {
        return Ok(Credential::ApiKey(SecretString::new(key)));
    }
    if let Some(token) = set(deps, AUTH_TOKEN) {
        return Ok(Credential::Bearer(SecretString::new(token)));
    }
    if let Some(ids) = federation_ids(deps) {
        let identity: Option<Box<dyn IdentityToken>> = set(deps, managed::IDENTITY_FILE_ENV)
            .map(|path| Box::new(IdentityFile(PathBuf::from(path))) as Box<dyn IdentityToken>)
            .or_else(|| {
                set(deps, managed::IDENTITY_TOKEN_ENV).map(|text| {
                    Box::new(IdentityText(SecretString::new(text))) as Box<dyn IdentityToken>
                })
            });
        if let Some(identity) = identity {
            return Ok(Credential::Federated(Federation::new(
                ids,
                identity,
                Arc::clone(&deps.clock),
            )));
        }
    }
    profile_login(deps)
}

fn actions_credential(
    deps: &AuthDeps,
    transport: &Arc<dyn HttpTransport>,
) -> Result<Credential, String> {
    let Some(ids) = federation_ids(deps) else {
        return Err(format!(
            "workload identity is not configured: set the Actions variables `{}` and `{}` (`mw apply` sets them from `identities.anthropic`)",
            managed::RULE_VARIABLE,
            managed::ORGANIZATION_VARIABLE
        ));
    };
    let file = set(deps, managed::IDENTITY_FILE_ENV)
        .map(PathBuf::from)
        .or_else(|| set(deps, "RUNNER_TEMP").map(|dir| Path::new(&dir).join(IDENTITY_FILE_NAME)));
    let identity: Box<dyn IdentityToken> = match (set(deps, OIDC_URL), set(deps, OIDC_TOKEN)) {
        (Some(url), Some(token)) => Box::new(GitHubOidc::new(
            Arc::clone(transport),
            &url,
            SecretString::new(token),
            file,
        )),
        _ => {
            return Err(
                "the job has no OIDC token: the agent job needs `permissions: id-token: write`"
                    .to_owned(),
            );
        }
    };
    Ok(Credential::Federated(Federation::new(
        ids,
        identity,
        Arc::clone(&deps.clock),
    )))
}

fn config_dir(deps: &AuthDeps) -> Option<PathBuf> {
    if let Some(dir) = set(deps, "ANTHROPIC_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        return set(deps, "APPDATA").map(|dir| Path::new(&dir).join("Anthropic"));
    }
    set(deps, "HOME").map(|dir| Path::new(&dir).join(".config").join("anthropic"))
}

/// The access token that `ant auth login` cached, while it lasts.
fn profile_login(deps: &AuthDeps) -> Result<Credential, String> {
    let missing = || {
        format!(
            "no Anthropic credential: set `{}` or run `ant auth login`",
            managed::API_KEY_ENV
        )
    };
    let dir = config_dir(deps).ok_or_else(missing)?;
    let profile = set(deps, "ANTHROPIC_PROFILE")
        .or_else(|| {
            std::fs::read_to_string(dir.join("active_config"))
                .ok()
                .map(|text| text.trim().to_owned())
                .filter(|name| !name.is_empty())
        })
        .unwrap_or_else(|| "default".to_owned());
    let path = dir.join("credentials").join(format!("{profile}.json"));
    let text = std::fs::read_to_string(&path).map_err(|_| missing())?;
    let doc: Value = serde_json::from_str(&text)
        .map_err(|_| format!("cannot read the ant CLI login for profile `{profile}`"))?;
    let token = doc
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or_else(missing)?;
    let now = deps
        .clock
        .now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let expires = doc.get("expires_at").and_then(|value| {
        value
            .as_u64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
    });
    if expires.is_some_and(|at| at <= now) {
        return Err(format!(
            "the ant CLI login for profile `{profile}` has expired: run `ant auth login`"
        ));
    }
    Ok(Credential::Bearer(SecretString::new(token.to_owned())))
}

/// A Managed Agents client with this process's credential.
pub(crate) fn client(deps: &AuthDeps) -> Result<ManagedClient, String> {
    let transport = deps
        .http_transport()
        .map_err(|diagnostic| diagnostic.summary().to_owned())?;
    let credential = credential(deps, &transport)?;
    let client = ManagedClient::with_transport(credential, transport);
    Ok(match set(deps, BASE_URL) {
        Some(base) => client.with_base_url(base),
        None => client,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::testing::{Env, deps};

    fn with(vars: &[(&str, &str)]) -> AuthDeps {
        let mut deps = deps(false, None);
        deps.env = Arc::new(Env(vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<BTreeMap<_, _>>()));
        deps
    }

    fn kind(deps: &AuthDeps) -> Result<&'static str, String> {
        let transport: Arc<dyn HttpTransport> = Arc::new(millwright_testkit::ReplayTransport::new(
            millwright_testkit::Cassette {
                version: 1,
                exchanges: Vec::new(),
            },
        ));
        credential(deps, &transport).map(|credential| credential.kind())
    }

    #[test]
    fn actions_uses_only_workload_identity() {
        let base = [
            ("GITHUB_ACTIONS", "true"),
            ("ANTHROPIC_API_KEY", "placeholder"),
        ];
        let missing = kind(&with(&base)).expect_err("no rule");
        assert!(
            missing.contains("ANTHROPIC_FEDERATION_RULE_ID"),
            "{missing}"
        );
        assert!(!missing.contains("placeholder"));

        let ids = [
            ("GITHUB_ACTIONS", "true"),
            ("ANTHROPIC_API_KEY", "placeholder"),
            ("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_x"),
            ("ANTHROPIC_ORGANIZATION_ID", "org"),
        ];
        let no_oidc = kind(&with(&ids)).expect_err("no id-token permission");
        assert!(no_oidc.contains("id-token: write"), "{no_oidc}");

        let mut full = ids.to_vec();
        full.extend([
            (OIDC_URL, "https://token.example/oidc?x=1"),
            (OIDC_TOKEN, "placeholder"),
        ]);
        assert_eq!(kind(&with(&full)), Ok("workload identity federation"));
    }

    #[test]
    fn a_laptop_prefers_the_key_then_federation_then_the_ant_login() {
        assert_eq!(
            kind(&with(&[("ANTHROPIC_API_KEY", "placeholder")])),
            Ok("ANTHROPIC_API_KEY")
        );
        assert_eq!(
            kind(&with(&[
                ("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_x"),
                ("ANTHROPIC_ORGANIZATION_ID", "org"),
                ("ANTHROPIC_IDENTITY_TOKEN", "placeholder"),
            ])),
            Ok("workload identity federation")
        );

        let dir = std::env::temp_dir().join(format!("mw-ant-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("credentials")).expect("dir");
        std::fs::write(dir.join("active_config"), "work\n").expect("active");
        let config = dir.display().to_string();
        let none = kind(&with(&[("ANTHROPIC_CONFIG_DIR", &config)])).expect_err("no login");
        assert!(none.contains("ant auth login"), "{none}");

        std::fs::write(
            dir.join("credentials/work.json"),
            r#"{"version":"1.0","access_token":"placeholder","expires_at":1}"#,
        )
        .expect("login");
        let expired = kind(&with(&[("ANTHROPIC_CONFIG_DIR", &config)])).expect_err("expired");
        assert!(expired.contains("profile `work` has expired"), "{expired}");

        std::fs::write(
            dir.join("credentials/work.json"),
            r#"{"version":"1.0","access_token":"placeholder","expires_at":99999999999}"#,
        )
        .expect("login");
        assert_eq!(
            kind(&with(&[("ANTHROPIC_CONFIG_DIR", &config)])),
            Ok("the ant CLI login")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
