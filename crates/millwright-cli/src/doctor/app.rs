//! Checks for the default `liatrio` GitHub identity (`docs/specs/0010-github-identity-broker.md`):
//! 1. The `millwright` GitHub App is installed on the repository.
//! 2. The deployment environment (`mw-agents`) exists and deploys from the default branch only.
//!
//! Every request is a read.

use millwright_adapters::broker::{AppInstallStatus, check_app_installed};
use millwright_adapters::doctor::Check;
use millwright_adapters::github::{self, GitHubClient};
use millwright_adapters::http::block_on;
use millwright_config::plan::FactoryShape;
use millwright_config::policy::RepoName;

use crate::auth::AuthDeps;

const APP_ID: &str = "app";
const ENV_ID: &str = "environment";

/// The broker identity checks, or nothing when the factory does not use the broker (e.g.
/// `actions-token`).
pub(super) fn checks(
    client: &GitHubClient,
    repo: &RepoName,
    shape: &FactoryShape,
    _deps: &AuthDeps,
) -> Vec<Check> {
    if !shape.identity.uses_broker() {
        return Vec::new();
    }
    vec![
        app_check(client, repo, shape),
        env_check(client, repo, shape),
    ]
}

fn app_check(client: &GitHubClient, repo: &RepoName, shape: &FactoryShape) -> Check {
    let slug = &shape.identity.app;
    let install_url = shape.identity.install_url();
    match block_on(check_app_installed(client, repo.owner(), repo.name(), slug)) {
        Ok(AppInstallStatus::Installed) => Check::ok(
            APP_ID,
            format!("GitHub App `{slug}` is installed on {repo}"),
        ),
        Ok(AppInstallStatus::NotInstalled) => Check::fail(
            APP_ID,
            format!("GitHub App `{slug}` is not installed on {repo}"),
        )
        .fix(format!("install it at {install_url}")),
        Ok(AppInstallStatus::Unknown(reason)) => Check::warn(
            APP_ID,
            format!("cannot verify whether GitHub App `{slug}` is installed on {repo}"),
        )
        .note(reason)
        .fix(format!(
            "install it at {install_url} if not already installed"
        )),
        Err(error) => Check::warn(
            APP_ID,
            format!("could not check GitHub App `{slug}`: {error}"),
        ),
    }
}

fn env_check(client: &GitHubClient, repo: &RepoName, shape: &FactoryShape) -> Check {
    use millwright_adapters::github::EnvironmentState;

    let env_name = &shape.identity.environment;
    let outcome = block_on(async {
        let info = client.repository(repo.owner(), repo.name()).await?;
        let state = github::read_environment(
            client,
            repo.owner(),
            repo.name(),
            env_name,
            &info.default_branch,
        )
        .await;
        Ok::<_, millwright_adapters::github::GitHubError>((info.default_branch, state))
    });
    match outcome {
        Ok(Ok((default_branch, EnvironmentState::DefaultBranchOnly))) => Check::ok(
            ENV_ID,
            format!("GitHub environment `{env_name}` deploys from `{default_branch}` only"),
        ),
        Ok(Ok((default_branch, EnvironmentState::Unrestricted { current }))) => Check::fail(
            ENV_ID,
            format!(
                "GitHub environment `{env_name}` is not restricted to default branch `{default_branch}` (currently: {current})"
            ),
        )
        .note("the broker only accepts OIDC tokens from a default-branch environment")
        .fix("run `mw apply` to restrict the deployment branch policy to the default branch"),
        Ok(Ok((_, EnvironmentState::Missing))) => Check::fail(
            ENV_ID,
            format!("GitHub environment `{env_name}` does not exist"),
        )
        .note(
            "generated workflow jobs run in this environment so the broker can verify the OIDC subject",
        )
        .fix("run `mw apply`"),
        Ok(Ok((_, EnvironmentState::Unreadable))) => Check::warn(
            ENV_ID,
            format!("cannot read GitHub environment `{env_name}`"),
        )
        .fix("use a credential that can read repository environments"),
        Ok(Err(error)) => Check::warn(
            ENV_ID,
            format!("cannot read GitHub environment `{env_name}`: {error}"),
        )
        .fix("use a credential that can read repository environments"),
        Err(error) => Check::warn(
            ENV_ID,
            format!("could not check GitHub environment `{env_name}`: {error}"),
        ),
    }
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

    fn run(fake: &FakeGitHub) -> Vec<Check> {
        let mut deps = testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>));
        let env = BTreeMap::from([("GH_TOKEN".to_owned(), testing::fake_token())]);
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

    fn statuses(checks: &[Check]) -> Vec<Status> {
        checks.iter().map(|check| check.status).collect()
    }

    #[test]
    fn installed_app_and_default_branch_environment_are_ok() {
        let fake = FakeGitHub::new("acme", "web");
        fake.set_up_app();
        fake.put_default_branch_environment("mw-agents");
        let checks = run(&fake);
        assert_eq!(statuses(&checks), [Status::Ok, Status::Ok], "{checks:?}");
        assert!(checks[0].summary.contains("millwright"));
        assert!(checks[1].summary.contains("mw-agents"));
    }

    #[test]
    fn missing_app_and_missing_environment_both_fail_with_remediation() {
        let fake = FakeGitHub::new("acme", "web");
        let checks = run(&fake);
        assert_eq!(
            statuses(&checks),
            [Status::Fail, Status::Fail],
            "{checks:?}"
        );
        assert!(checks[0].summary.contains("not installed"));
        assert!(
            checks[0]
                .fix
                .iter()
                .any(|fix| fix.contains("https://github.com/apps/millwright/installations/new"))
        );
        assert!(checks[1].summary.contains("does not exist"));
    }

    #[test]
    fn unrestricted_environment_fails() {
        let fake = FakeGitHub::new("acme", "web");
        fake.install_github_app("millwright");
        fake.put_environment("mw-agents");
        let checks = run(&fake);
        assert_eq!(statuses(&checks), [Status::Ok, Status::Fail], "{checks:?}");
        assert!(
            checks[1]
                .summary
                .contains("not restricted to default branch")
        );
    }

    #[test]
    fn forbidden_installations_endpoint_warns_instead_of_failing() {
        let fake = FakeGitHub::new("acme", "web");
        fake.fail_installations(Some(403));
        fake.put_default_branch_environment("mw-agents");
        let checks = run(&fake);
        assert_eq!(statuses(&checks), [Status::Warn, Status::Ok], "{checks:?}");
        assert!(checks[0].summary.contains("cannot verify"));
    }
}
