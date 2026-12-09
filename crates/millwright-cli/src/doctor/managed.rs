//! The checks of a factory with `provider: claude-managed` stages
//! (`docs/specs/0004-providers.md#claude-managed-agents`): the workload identity variables, the
//! GitHub environment the agent jobs run in, and the Managed Agents that `mw apply` makes.
//!
//! The comparison is the one `mw plan` makes, so doctor and plan never disagree.

use millwright_adapters::doctor::Check;
use millwright_adapters::github::{self, GitHubClient};
use millwright_adapters::http::block_on;
use millwright_adapters::managed;
use millwright_adapters::plan::{Action, Change, Plan, inventory};
use millwright_config::plan::FactoryShape;
use millwright_config::policy::RepoName;

use crate::auth::AuthDeps;
use crate::plan::managed::{self as resources, GITHUB, VARIABLE_KIND};

const IDENTITY: &str = "managed.identity";
const ENVIRONMENT: &str = "managed.environment";
const AGENTS: &str = "managed.agents";

pub(super) fn checks(
    client: &GitHubClient,
    repo: &RepoName,
    shape: &FactoryShape,
    deps: &AuthDeps,
) -> Vec<Check> {
    let Some(read) = resources::read(shape, repo, client, deps) else {
        return Vec::new();
    };
    let entries = block_on(inventory::read(client, repo.owner(), repo.name()))
        .ok()
        .and_then(Result::ok)
        .flatten()
        .map(|found| found.entries)
        .unwrap_or_default();
    let plan = resources::compare(shape, &read, &entries);
    let mut out = vec![identity(shape, repo, &plan)];
    // When using the broker, `doctor/app.rs` already checks the deployment environment.
    if !shape.identity.uses_broker() {
        out.push(environment(client, repo, shape));
    }
    out.push(agents(read.anthropic_error(), &plan));
    out
}

fn of<'a>(plan: &'a Plan, adapter: &str, kind: Option<&str>) -> Vec<&'a Change> {
    plan.changes
        .iter()
        .filter(|change| {
            change.address.adapter() == adapter
                && kind.is_none_or(|kind| change.address.kind() == kind)
        })
        .collect()
}

fn identity(shape: &FactoryShape, repo: &RepoName, plan: &Plan) -> Check {
    let changes = of(plan, GITHUB, Some(VARIABLE_KIND));
    if changes.is_empty() {
        return Check::ok(
            IDENTITY,
            format!(
                "workload identity: the Actions variables {} and {} are set",
                managed::RULE_VARIABLE,
                managed::ORGANIZATION_VARIABLE
            ),
        );
    }
    let names: Vec<&str> = changes.iter().map(|change| change.address.name()).collect();
    let check = Check::fail(
        IDENTITY,
        format!(
            "workload identity: the Actions variables {} are not as _factory.md wants",
            names.join(", ")
        ),
    );
    if changes.iter().any(|change| change.action == Action::Manual) {
        let environment = &shape.anthropic.environment;
        return check
            .note(format!("issuer: {}", managed::issuer_json()))
            .note(format!(
                "rule: {}",
                managed::rule_json(repo.owner(), repo.name(), environment)
            ))
            .fix("in the Claude Console, Settings > Workload identity, add the issuer and the rule")
            .fix("set `identities.anthropic.federation-rule` and `organization` in _factory.md")
            .fix("run `mw apply`");
    }
    check.fix("run `mw apply` to set them from _factory.md")
}

fn environment(client: &GitHubClient, repo: &RepoName, shape: &FactoryShape) -> Check {
    use millwright_adapters::github::EnvironmentState;

    let name = &shape.anthropic.environment;
    let outcome = block_on(async {
        let info = client.repository(repo.owner(), repo.name()).await?;
        let state = github::read_environment(
            client,
            repo.owner(),
            repo.name(),
            name,
            &info.default_branch,
        )
        .await;
        Ok::<_, millwright_adapters::github::GitHubError>((info.default_branch, state))
    });
    match outcome {
        Ok(Ok((default_branch, EnvironmentState::DefaultBranchOnly))) => Check::ok(
            ENVIRONMENT,
            format!("the GitHub environment {name} deploys from `{default_branch}` only"),
        ),
        Ok(Ok((default_branch, EnvironmentState::Unrestricted { current }))) => Check::fail(
            ENVIRONMENT,
            format!(
                "the GitHub environment {name} is not restricted to `{default_branch}` (currently: {current})"
            ),
        )
        .fix("run `mw apply`"),
        Ok(Ok((_, EnvironmentState::Missing))) => Check::fail(
            ENVIRONMENT,
            format!("the GitHub environment {name} does not exist"),
        )
        .note("the claude-managed agent jobs run in it, and the OIDC subject names it")
        .fix("run `mw apply`"),
        Ok(Ok((_, EnvironmentState::Unreadable)) | Err(_)) | Err(_) => Check::warn(
            ENVIRONMENT,
            format!("cannot read the GitHub environment {name}"),
        )
        .note("the credential cannot read the repository's environments"),
    }
}

fn agents(unreadable: Option<&str>, plan: &Plan) -> Check {
    if let Some(why) = unreadable {
        return Check::skip(AGENTS, "Claude Managed Agents: not read here")
            .note(why)
            .fix("set ANTHROPIC_API_KEY or run `ant auth login`, then run `mw doctor` again");
    }
    let changes = of(plan, managed::ADAPTER, None);
    if changes.is_empty() {
        return Check::ok(
            AGENTS,
            "Claude Managed Agents: the agents and the environment match the files",
        );
    }
    let mut check = Check::fail(
        AGENTS,
        format!(
            "Claude Managed Agents: {} of the resources differ from the files",
            changes.len()
        ),
    );
    for change in changes {
        check = check.note(format!("{}: {}", change.address, word(change.action)));
    }
    check.fix("run `mw plan` to see the changes and `mw apply` to make them")
}

fn word(action: Action) -> &'static str {
    match action {
        Action::Create => "missing",
        Action::Update => "changed outside mw",
        Action::Delete => "no longer wanted",
        Action::Adopt => "not made by mw",
        Action::Release => "no longer managed",
        Action::Reclaim => "not in the inventory",
        Action::Blocked => "blocked",
        Action::Manual => "needs a person",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use clap::Parser;
    use millwright_adapters::doctor::Status;
    use millwright_adapters::http::HttpTransport;
    use millwright_testkit::github::FakeGitHub;
    use millwright_testkit::managed::FakeManagedAgents;

    use super::*;
    use crate::cli::Cli;
    use crate::testing::{self, Env, WithManaged, factory_path};
    use crate::validate;

    const KEY: &str = "anthropic-test-key";

    fn shape() -> FactoryShape {
        let directory = factory_path("managed");
        let cli = Cli::try_parse_from(["mw", "--directory", &directory, "validate"])
            .expect("the command line parses");
        let found = validate::find(&cli.global).expect("a factory");
        millwright_config::resolve(&found.files)
            .shape
            .expect("a shape")
    }

    fn run(github: &FakeGitHub, key: bool, shape: &FactoryShape) -> Vec<Check> {
        let transport = Arc::new(WithManaged {
            github: github.clone(),
            managed: FakeManagedAgents::new(KEY),
        }) as Arc<dyn HttpTransport>;
        let mut deps = testing::deps(true, Some(Arc::clone(&transport)));
        let mut env = BTreeMap::from([("GH_TOKEN".to_owned(), testing::fake_token())]);
        if key {
            env.insert("ANTHROPIC_API_KEY".to_owned(), KEY.to_owned());
        }
        deps.env = Arc::new(Env(env));
        let client = GitHubClient::with_transport(
            millwright_adapters::secret::SecretString::new(testing::fake_token()),
            transport,
        );
        let repo = RepoName::parse("acme/web").expect("a repository");
        checks(&client, &repo, shape, &deps)
    }

    fn line<'a>(checks: &'a [Check], id: &str) -> &'a Check {
        checks
            .iter()
            .find(|check| check.id == id)
            .unwrap_or_else(|| panic!("no {id} in {checks:?}"))
    }

    #[test]
    fn a_new_repository_is_told_to_apply_the_variables_the_environment_and_the_agents() {
        let mut shape = shape();
        shape.identity.kind = millwright_config::identity::IdentityKind::ActionsToken;
        let found = run(&FakeGitHub::new("acme", "web"), true, &shape);
        let identity = line(&found, IDENTITY);
        assert_eq!(identity.status, Status::Fail, "{identity:?}");
        assert!(identity.summary.contains(managed::RULE_VARIABLE));
        assert_eq!(
            identity.fix,
            ["run `mw apply` to set them from _factory.md"]
        );
        assert_eq!(line(&found, ENVIRONMENT).status, Status::Fail);
        let agents = line(&found, AGENTS);
        assert_eq!(agents.status, Status::Fail, "{agents:?}");
        assert!(
            agents
                .notes
                .contains(&"claude-managed.agent.planner: missing".to_owned()),
            "{agents:?}"
        );
    }

    #[test]
    fn missing_federation_ids_print_the_issuer_and_the_rule_to_create() {
        let mut shape = shape();
        shape.anthropic.federation_rule = None;
        shape.anthropic.organization = None;
        let found = run(&FakeGitHub::new("acme", "web"), true, &shape);
        let identity = line(&found, IDENTITY);
        assert_eq!(identity.status, Status::Fail);
        let notes = identity.notes.join("\n");
        assert!(
            notes.contains(r#""issuer_url":"https://token.actions.githubusercontent.com""#),
            "{notes}"
        );
        assert!(
            notes.contains(r#""subject_prefix":"repo:acme/web:environment:mw-agents""#),
            "{notes}"
        );
        assert!(
            notes.contains(r#""oauth_scope":"workspace:developer""#),
            "{notes}"
        );
    }

    #[test]
    fn a_set_up_repository_passes_and_without_a_key_the_agents_are_skipped() {
        let github = FakeGitHub::new("acme", "web");
        let mut shape = shape();
        shape.identity.kind = millwright_config::identity::IdentityKind::ActionsToken;
        github.put_default_branch_environment("mw-agents");
        github.put_variable(
            managed::RULE_VARIABLE,
            shape.anthropic.federation_rule.as_deref().expect("a rule"),
        );
        github.put_variable(
            managed::ORGANIZATION_VARIABLE,
            shape.anthropic.organization.as_deref().expect("an org"),
        );
        let found = run(&github, false, &shape);
        assert_eq!(line(&found, IDENTITY).status, Status::Ok, "{found:?}");
        assert_eq!(line(&found, ENVIRONMENT).status, Status::Ok, "{found:?}");
        let agents = line(&found, AGENTS);
        assert_eq!(agents.status, Status::Skip, "{agents:?}");
        assert!(agents.fix[0].contains("ant auth login"), "{agents:?}");
    }
}
