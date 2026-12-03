//! The check of the factory's GitHub App: that its id and key are stored, that GitHub accepts the
//! key, that the app is installed on the repository, and that it holds the permissions the stages
//! need (`docs/specs/0003-cli-ux.md`, "`mw doctor`"). Every request is a read.
//!
//! The key is not stored anywhere that `mw` can read, so GitHub is asked only when the key is at
//! hand in `MW_APP_PRIVATE_KEY` (the key itself or the path of a file that holds it). Without it
//! the check says what the variable and the secret show, and that GitHub was not asked.

use std::collections::BTreeMap;

use millwright_adapters::app::{self, Live};
use millwright_adapters::doctor::Check;
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_adapters::secrets;
use millwright_config::identity::IdentityKind;
use millwright_config::plan::FactoryShape;
use millwright_config::policy::RepoName;

use crate::auth::AuthDeps;
use crate::plan;

const ID: &str = "app";

/// The app check, or nothing when the factory does not use an app.
pub(super) fn checks(
    client: &GitHubClient,
    repo: &RepoName,
    shape: &FactoryShape,
    deps: &AuthDeps,
) -> Vec<Check> {
    if shape.identity.kind != IdentityKind::GithubApp {
        return Vec::new();
    }
    let Some(asked) = plan::app_check(shape, deps) else {
        return Vec::new();
    };
    let id = match read_id(client, repo) {
        Ok(id) => id,
        Err(check) => return vec![check],
    };
    let exists = block_on(secrets::names(client, repo.owner(), repo.name()))
        .ok()
        .and_then(Result::ok)
        .flatten()
        .map(|names| names.has(app::APP_KEY_SECRET, None));
    let live = match (id, asked.key.as_deref()) {
        (Some(_), Some(key)) => match read_live(client, repo, exists, key, asked.now) {
            Ok(live) => live,
            Err(check) => return vec![check],
        },
        _ => None,
    };
    let state = app::AppState {
        id,
        key_exists: exists,
        live,
    };
    let name = &shape.identity.name;
    let Some(id) = state.id else {
        return vec![
            Check::fail(
                ID,
                format!(
                    "app {name}: the variable {} is not set",
                    app::APP_ID_VARIABLE
                ),
            )
            .fix("run `mw app create`, or `mw apply` to see the planned steps"),
        ];
    };
    if state.key_exists == Some(false) {
        return vec![
            Check::fail(
                ID,
                format!("app {name}: the secret {} is missing", app::APP_KEY_SECRET),
            )
            .fix("store the app's private key with `mw secrets set MW_APP_PRIVATE_KEY`"),
        ];
    }
    match state.live {
        None => vec![
            Check::ok(
                ID,
                format!("app {name} (id {id}) is set and its key is stored"),
            )
            .note(format!(
                "GitHub was not asked: {} is not in the environment",
                app::APP_KEY_SECRET
            )),
        ],
        Some(Live::Rejected) => vec![
            Check::fail(
                ID,
                format!("app {name}: GitHub does not accept the key for app id {id}"),
            )
            .fix("store the key of this app with `mw secrets set MW_APP_PRIVATE_KEY`"),
        ],
        Some(Live::Checked {
            slug,
            installed,
            permissions,
        }) => {
            if !installed {
                return vec![
                    Check::fail(ID, format!("app {slug} is not installed on {repo}"))
                        .fix("install it on the repository in the app's settings"),
                ];
            }
            permission_checks(&slug, id, shape, &permissions)
        }
    }
}

fn read_id(client: &GitHubClient, repo: &RepoName) -> Result<Option<u64>, Check> {
    let variable = block_on(client.get_json::<serde_json::Value>(&format!(
        "/repos/{}/{}/actions/variables/{}",
        repo.owner(),
        repo.name(),
        app::APP_ID_VARIABLE
    )));
    match variable {
        Ok(Ok(value)) => Ok(value
            .get("value")
            .and_then(serde_json::Value::as_str)
            .and_then(|text| text.trim().parse::<u64>().ok())),
        Ok(Err(error)) if error.status() == Some(404) => Ok(None),
        Ok(Err(error)) => Err(Check::warn(
            ID,
            format!(
                "the variable {} could not be read: {error}",
                app::APP_ID_VARIABLE
            ),
        )
        .fix("use a credential that can read the repository's Actions variables")),
        Err(error) => Err(Check::warn(
            ID,
            format!("the app could not be read: {error}"),
        )),
    }
}

fn read_live(
    client: &GitHubClient,
    repo: &RepoName,
    exists: Option<bool>,
    key: &str,
    now: u64,
) -> Result<Option<Live>, Check> {
    match block_on(app::read(
        client,
        (repo.owner(), repo.name()),
        exists,
        Some(key),
        now,
    )) {
        Ok(Ok(state)) => Ok(state.live),
        Ok(Err(error)) => Err(
            Check::warn(ID, format!("the app could not be read: {error}"))
                .fix("run `mw app show` for the details"),
        ),
        Err(error) => Err(Check::warn(
            ID,
            format!("the app could not be read: {error}"),
        )),
    }
}

fn permission_checks(
    slug: &str,
    id: u64,
    shape: &FactoryShape,
    held: &BTreeMap<String, String>,
) -> Vec<Check> {
    let lacking: Vec<String> = shape
        .app_permissions
        .iter()
        .filter(|(scope, wanted)| {
            !held
                .get(*scope)
                .is_some_and(|level| app::covers(level, wanted))
        })
        .map(|(scope, wanted)| match held.get(scope) {
            Some(level) => format!("{scope}: needs {wanted}, has {level}"),
            None => format!("{scope}: needs {wanted}, has none"),
        })
        .collect();
    if !lacking.is_empty() {
        let mut check = Check::fail(ID, format!("app {slug} lacks permissions the stages need"))
            .fix("add them in the app's settings, then accept the change on the installation");
        for line in lacking {
            check = check.note(line);
        }
        return vec![check];
    }
    let extra: Vec<String> = held
        .iter()
        .filter(|(scope, _)| {
            scope.as_str() != "metadata" && !shape.app_permissions.contains_key(*scope)
        })
        .map(|(scope, level)| format!("{scope}:{level}"))
        .collect();
    let mut checks = vec![Check::ok(
        ID,
        format!("app {slug} installed (id {id}) with the permissions the stages need"),
    )];
    if !extra.is_empty() {
        checks.push(
            Check::warn(
                ID,
                format!(
                    "app permissions: also has {}, which no stage needs",
                    extra.join(", ")
                ),
            )
            .fix("remove them in the app's settings, or run `mw apply` to see the planned change"),
        );
    }
    checks
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use clap::Parser;
    use millwright_adapters::doctor::{Check, Status};
    use millwright_adapters::github::GitHubClient;
    use millwright_adapters::http::HttpTransport;
    use millwright_config::plan::FactoryShape;
    use millwright_config::policy::RepoName;
    use millwright_testkit::github::FakeGitHub;

    use super::checks;
    use crate::cli::Cli;
    use crate::testing::{self, Env, factory_path};
    use crate::validate;

    fn shape() -> FactoryShape {
        let directory = factory_path("factory");
        let cli = Cli::try_parse_from(["mw", "--directory", &directory, "validate"])
            .expect("the command line parses");
        let found = validate::find(&cli.global).expect("a factory");
        millwright_config::resolve(&found.files)
            .shape
            .expect("a shape")
    }

    fn run(fake: &FakeGitHub, key: Option<&str>) -> Vec<Check> {
        let mut deps = testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>));
        let mut env = BTreeMap::from([("GH_TOKEN".to_owned(), testing::fake_token())]);
        if let Some(key) = key {
            env.insert("MW_APP_PRIVATE_KEY".to_owned(), key.to_owned());
        }
        deps.env = Arc::new(Env(env));
        let client = GitHubClient::with_transport(
            millwright_adapters::secret::SecretString::new(testing::fake_token()),
            Arc::new(fake.clone()),
        );
        checks(
            &client,
            &RepoName::parse("acme/web").expect("a repository"),
            &shape(),
            &deps,
        )
    }

    fn wanted() -> Vec<(String, String)> {
        shape().app_permissions.into_iter().collect()
    }

    fn registered(extra: &[(&str, &str)], without: Option<&str>) -> (FakeGitHub, String) {
        let fake = FakeGitHub::new("acme", "web");
        fake.set_up_app();
        let mut held: Vec<(String, String)> = wanted()
            .into_iter()
            .filter(|(scope, _)| Some(scope.as_str()) != without)
            .collect();
        held.extend(
            extra
                .iter()
                .map(|(scope, level)| ((*scope).to_owned(), (*level).to_owned())),
        );
        let held: Vec<(&str, &str)> = held
            .iter()
            .map(|(scope, level)| (scope.as_str(), level.as_str()))
            .collect();
        let pem = fake.register_app(4242, "acme-web-factory", &held);
        fake.install_app(Some(&held));
        (fake, pem)
    }

    fn statuses(checks: &[Check]) -> Vec<Status> {
        checks.iter().map(|check| check.status).collect()
    }

    #[test]
    fn an_app_that_was_never_created_fails_and_says_how_to_make_it() {
        let fake = FakeGitHub::new("acme", "web");
        let checks = run(&fake, None);
        assert_eq!(statuses(&checks), [Status::Fail]);
        assert!(checks[0].summary.contains("MW_APP_ID is not set"));
    }

    #[test]
    fn a_stored_id_and_key_without_the_key_at_hand_is_ok_and_says_github_was_not_asked() {
        let fake = FakeGitHub::new("acme", "web");
        fake.set_up_app();
        let checks = run(&fake, None);
        assert_eq!(statuses(&checks), [Status::Ok]);
        assert!(checks[0].notes[0].contains("GitHub was not asked"));
    }

    #[test]
    fn a_missing_key_secret_fails() {
        let fake = FakeGitHub::new("acme", "web");
        fake.put_variable("MW_APP_ID", "4242");
        let checks = run(&fake, None);
        assert_eq!(statuses(&checks), [Status::Fail]);
        assert!(checks[0].summary.contains("MW_APP_PRIVATE_KEY is missing"));
    }

    #[test]
    fn an_installed_app_with_the_permissions_the_stages_need_is_ok() {
        let (fake, pem) = registered(&[], None);
        let checks = run(&fake, Some(&pem));
        assert_eq!(statuses(&checks), [Status::Ok], "{checks:?}");
        assert!(checks[0].summary.contains("acme-web-factory installed"));
    }

    #[test]
    fn a_permission_that_the_app_lacks_fails_and_is_named() {
        let (fake, pem) = registered(&[], Some("issues"));
        let checks = run(&fake, Some(&pem));
        assert_eq!(statuses(&checks), [Status::Fail]);
        assert!(
            checks[0]
                .notes
                .iter()
                .any(|line| line.starts_with("issues:"))
        );
    }

    #[test]
    fn a_permission_that_no_stage_needs_is_a_warning() {
        let (fake, pem) = registered(&[("workflows", "write")], None);
        let checks = run(&fake, Some(&pem));
        assert_eq!(statuses(&checks), [Status::Ok, Status::Warn]);
        assert!(checks[1].summary.contains("workflows:write"));
    }

    #[test]
    fn an_app_that_is_not_installed_fails() {
        let (fake, pem) = registered(&[], None);
        fake.install_app(None);
        let checks = run(&fake, Some(&pem));
        assert_eq!(statuses(&checks), [Status::Fail]);
        assert!(checks[0].summary.contains("not installed"));
    }

    #[test]
    fn a_key_that_github_does_not_accept_fails() {
        let (fake, _) = registered(&[], None);
        let (_, other) = registered(&[], None);
        let checks = run(&fake, Some(&other));
        assert_eq!(statuses(&checks), [Status::Fail]);
        assert!(checks[0].summary.contains("does not accept the key"));
    }
}
