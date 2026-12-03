//! The resources of a factory with `provider: claude-managed` stages
//! (`docs/specs/0004-providers.md#claude-managed-agents`): one Managed Agent per stage and one
//! environment in Anthropic, plus the GitHub deployment environment and the Actions variables
//! that the agent jobs' workload identity needs. `mw plan` compares them and `mw apply` makes
//! them. The ids that Anthropic gives go in the inventory, never in the lock.

use std::collections::BTreeMap;

use millwright_adapters::app;
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::{BoxFuture, Method, block_on};
use millwright_adapters::managed::control::{
    self, AgentSpec, EnvironmentSpec, Remote, StageInput, agent_address, environment_address,
};
use millwright_adapters::managed::{self, ApiError, ManagedClient};
use millwright_adapters::plan::apply::{self as apply_engine, ApplyError, Executed, Step};
use millwright_adapters::plan::{
    Action, Address, Change, Desired, FieldChange, Found, InventoryEntry, Plan, Reason, compute,
};
use millwright_adapters::secret::scrub_secrets;
use millwright_config::plan::{FactoryShape, MANAGED_PROVIDER};
use millwright_config::policy::RepoName;
use serde_json::{Value, json};

use crate::anthropic::{self, factory_name};
use crate::auth::AuthDeps;

pub(crate) const GITHUB: &str = "github";
pub(crate) const ENVIRONMENT_KIND: &str = "environment";
pub(crate) const VARIABLE_KIND: &str = "variable";
const SYSTEM: &str = "Claude Managed Agents";

/// What was read about the resources.
pub(crate) struct Read {
    /// The Anthropic resources of the factory, or why they cannot be read.
    anthropic: Result<Remotes, String>,
    /// Whether the GitHub environment exists; `None` when it cannot be read.
    environment: Option<bool>,
    /// The Actions variables that were read, with their values; `None` for a missing one.
    variables: BTreeMap<String, Option<String>>,
    /// The client that read them, for apply.
    client: Option<ManagedClient>,
}

impl Read {
    /// Why the Anthropic resources cannot be read, if they cannot.
    pub(crate) fn anthropic_error(&self) -> Option<&str> {
        self.anthropic.as_ref().err().map(String::as_str)
    }
}

#[derive(Default)]
struct Remotes {
    agents: BTreeMap<String, Remote>,
    environment: Option<Remote>,
}

fn agent_specs(shape: &FactoryShape) -> Vec<AgentSpec> {
    let factory = factory_name(shape);
    shape
        .agents
        .iter()
        .filter(|agent| agent.provider == MANAGED_PROVIDER)
        .map(|agent| {
            AgentSpec::new(&StageInput {
                factory,
                stage: &agent.id,
                description: &agent.description,
                intent: &agent.intent,
                model: &agent.model,
                tools: &agent.tools,
                changes_code: agent.writes.iter().any(|write| write.kind == "open-pr"),
            })
        })
        .collect()
}

fn environment_spec(shape: &FactoryShape) -> EnvironmentSpec {
    EnvironmentSpec {
        factory: factory_name(shape).to_owned(),
    }
}

/// What the files want in Anthropic.
pub(crate) fn desired(shape: &FactoryShape) -> Vec<Desired> {
    if !shape.uses_managed_agents() {
        return Vec::new();
    }
    let mut wanted: Vec<Desired> = agent_specs(shape)
        .into_iter()
        .map(|spec| Desired {
            address: agent_address(&spec.stage),
            fields: spec.fields(),
            why: vec![format!("{}: provider claude-managed", spec.stage)],
            blocked: None,
        })
        .collect();
    let environment = environment_spec(shape);
    wanted.push(Desired {
        address: environment_address(&environment.factory),
        fields: environment.fields(),
        why: vec!["the sandboxes of the claude-managed stages".to_owned()],
        blocked: None,
    });
    wanted
}

fn variable_address(name: &str) -> Address {
    Address::new(GITHUB, VARIABLE_KIND, name)
}

fn environment_github_address(name: &str) -> Address {
    Address::new(GITHUB, ENVIRONMENT_KIND, name)
}

/// The Actions variables the agent jobs read, with the value the files give, if any.
fn wanted_variables(shape: &FactoryShape) -> Vec<(&'static str, &'static str, Option<String>)> {
    let ids = &shape.anthropic;
    let mut wanted = vec![
        (
            managed::RULE_VARIABLE,
            "federation-rule",
            ids.federation_rule.clone(),
        ),
        (
            managed::ORGANIZATION_VARIABLE,
            "organization",
            ids.organization.clone(),
        ),
    ];
    if ids.workspace.is_some() {
        wanted.push((
            managed::WORKSPACE_VARIABLE,
            "workspace",
            ids.workspace.clone(),
        ));
    }
    if ids.service_account.is_some() {
        wanted.push((
            managed::SERVICE_ACCOUNT_VARIABLE,
            "service-account",
            ids.service_account.clone(),
        ));
    }
    wanted
}

fn api_message(error: &ApiError) -> String {
    scrub_secrets(&error.to_string())
}

async fn read_anthropic(client: &ManagedClient, factory: &str) -> Result<Remotes, String> {
    let agents = control::agents_of(client, factory)
        .await
        .map_err(|error| api_message(&error))?;
    let environment = control::environment_of(client, factory)
        .await
        .map_err(|error| api_message(&error))?;
    Ok(Remotes {
        agents,
        environment,
    })
}

async fn read_github(
    client: &GitHubClient,
    repo: &RepoName,
    shape: &FactoryShape,
) -> (Option<bool>, BTreeMap<String, Option<String>>) {
    let base = format!("/repos/{}/{}", repo.owner(), repo.name());
    let environment = match client
        .request(
            Method::Get,
            &format!("{base}/environments/{}", shape.anthropic.environment),
            None,
        )
        .await
    {
        Ok(_) => Some(true),
        Err(error) if error.status() == Some(404) => Some(false),
        Err(_) => None,
    };
    let mut variables = BTreeMap::new();
    for (name, _, _) in wanted_variables(shape) {
        match client
            .request(
                Method::Get,
                &format!("{base}/actions/variables/{name}"),
                None,
            )
            .await
        {
            Ok(response) => {
                let value = serde_json::from_str::<Value>(&response.body)
                    .ok()
                    .and_then(|doc| doc.get("value").and_then(Value::as_str).map(str::to_owned));
                variables.insert(name.to_owned(), Some(value.unwrap_or_default()));
            }
            Err(error) if error.status() == Some(404) => {
                variables.insert(name.to_owned(), None);
            }
            Err(_) => {}
        }
    }
    (environment, variables)
}

/// Reads the resources, or `None` when no stage uses `provider: claude-managed`.
pub(crate) fn read(
    shape: &FactoryShape,
    repo: &RepoName,
    github: &GitHubClient,
    deps: &AuthDeps,
) -> Option<Read> {
    if !shape.uses_managed_agents() {
        return None;
    }
    let client = anthropic::client(deps);
    let factory = factory_name(shape);
    let outcome = block_on(async {
        let anthropic = match &client {
            Ok(client) => read_anthropic(client, factory).await,
            Err(why) => Err(why.clone()),
        };
        let (environment, variables) = read_github(github, repo, shape).await;
        (anthropic, environment, variables)
    });
    let (anthropic, environment, variables) = match outcome {
        Ok(read) => read,
        Err(error) => (Err(error.to_string()), None, BTreeMap::new()),
    };
    Some(Read {
        anthropic,
        environment,
        variables,
        client: client.ok(),
    })
}

/// The changes the resources need.
pub(crate) fn compare(shape: &FactoryShape, read: &Read, entries: &[InventoryEntry]) -> Plan {
    let wanted = desired(shape);
    let mut plan = match &read.anthropic {
        Ok(remotes) => {
            let mut found: Vec<Found> = remotes
                .agents
                .iter()
                .map(|(stage, remote)| Found {
                    address: agent_address(stage),
                    fields: control::agent_fields(&remote.body),
                    marked: true,
                })
                .collect();
            if let Some(remote) = &remotes.environment {
                found.push(Found {
                    address: environment_address(factory_name(shape)),
                    fields: control::environment_fields(&remote.body),
                    marked: true,
                });
            }
            let own: Vec<InventoryEntry> = entries
                .iter()
                .filter(|entry| entry.address.adapter() == managed::ADAPTER)
                .cloned()
                .collect();
            compute(&wanted, &found, &own)
        }
        Err(why) => Plan {
            changes: wanted
                .iter()
                .map(|want| Change {
                    address: want.address.clone(),
                    action: Action::Blocked,
                    reason: Reason::Blocked,
                    fields: Vec::new(),
                    why: want.why.clone(),
                    help: vec![
                        "Claude Managed Agents cannot be read".to_owned(),
                        why.clone(),
                        "set ANTHROPIC_API_KEY or run `ant auth login`, then plan again".to_owned(),
                    ],
                })
                .collect(),
            ..Plan::default()
        },
    };
    compare_environment(shape, read, &mut plan);
    compare_variables(shape, read, &mut plan);
    plan
}

fn compare_environment(shape: &FactoryShape, read: &Read, plan: &mut Plan) {
    let name = &shape.anthropic.environment;
    let address = environment_github_address(name);
    let why = vec![
        "the agent jobs of claude-managed stages run in it; the OIDC subject names it".to_owned(),
    ];
    match read.environment {
        Some(true) => plan.unchanged.push(address),
        Some(false) => plan.changes.push(Change {
            address,
            action: Action::Create,
            reason: Reason::Config,
            fields: vec![FieldChange {
                path: "name".to_owned(),
                before: None,
                after: Some(name.clone()),
            }],
            why,
            help: Vec::new(),
        }),
        None => plan.changes.push(Change {
            address,
            action: Action::Blocked,
            reason: Reason::Blocked,
            fields: Vec::new(),
            why,
            help: vec![
                "the credential cannot read the repository's environments".to_owned(),
                "apply with a credential that administers the repository".to_owned(),
            ],
        }),
    }
}

fn compare_variables(shape: &FactoryShape, read: &Read, plan: &mut Plan) {
    for (name, key, want) in wanted_variables(shape) {
        let address = variable_address(name);
        let why =
            vec!["the claude-managed agent jobs exchange their OIDC token with it".to_owned()];
        let found = read.variables.get(name);
        let field = |before: Option<String>, after: &str| {
            vec![FieldChange {
                path: "value".to_owned(),
                before,
                after: Some(after.to_owned()),
            }]
        };
        match (want, found) {
            (Some(want), Some(Some(have))) if *have == want => plan.unchanged.push(address),
            (Some(want), Some(Some(have))) => plan.changes.push(Change {
                address,
                action: Action::Update,
                reason: Reason::Config,
                fields: field(Some(have.clone()), &want),
                why,
                help: Vec::new(),
            }),
            (Some(want), _) => plan.changes.push(Change {
                address,
                action: Action::Create,
                reason: Reason::Config,
                fields: field(None, &want),
                why,
                help: Vec::new(),
            }),
            (None, Some(Some(_))) => plan.unchanged.push(address),
            (None, Some(None)) => plan.changes.push(Change {
                address,
                action: Action::Manual,
                reason: Reason::Config,
                fields: Vec::new(),
                why,
                help: vec![format!(
                    "set `identities.anthropic.{key}` in _factory.md and run `mw apply`, or create the Actions variable `{name}`"
                )],
            }),
            (None, None) => {}
        }
    }
}

/// Whether the plan asks a person to finish workload identity.
pub(crate) fn needs_identity(plan: &Plan) -> bool {
    plan.changes.iter().any(|change| {
        change.address.adapter() == GITHUB
            && change.address.kind() == VARIABLE_KIND
            && matches!(change.action, Action::Manual | Action::Create)
    })
}

/// The Claude Console steps for workload identity, with the exact issuer and rule.
pub(crate) fn identity_lines(shape: &FactoryShape, repo: &RepoName) -> Vec<String> {
    let environment = &shape.anthropic.environment;
    let pretty = |value: &Value| {
        serde_json::to_string_pretty(value)
            .unwrap_or_default()
            .lines()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
    };
    let mut lines = vec![
        String::new(),
        "  Workload identity (claude-managed): the agent jobs sign in with GitHub OIDC, not a key."
            .to_owned(),
        "  In the Claude Console, Settings > Workload identity, add this issuer:".to_owned(),
    ];
    lines.extend(pretty(&managed::issuer_json()));
    lines.push("  and this rule, with your service account and workspace:".to_owned());
    lines.extend(pretty(&managed::rule_json(
        repo.owner(),
        repo.name(),
        environment,
    )));
    lines.push(
        "  Then set `identities.anthropic.federation-rule` (fdrl_...) and `organization` in"
            .to_owned(),
    );
    lines.push(format!(
        "  _factory.md, or the Actions variables {} and {}.",
        managed::RULE_VARIABLE,
        managed::ORGANIZATION_VARIABLE
    ));
    lines
}

/// Carries out the claude-managed steps of an apply.
pub(crate) struct Executor<'a> {
    pub(crate) shape: &'a FactoryShape,
    pub(crate) repo: &'a RepoName,
    pub(crate) github: &'a GitHubClient,
    pub(crate) read: Option<&'a Read>,
}

fn remote_error(error: &ApiError) -> ApplyError {
    ApplyError::Remote {
        system: SYSTEM,
        message: api_message(error),
    }
}

impl Executor<'_> {
    fn client(&self) -> Result<&ManagedClient, ApplyError> {
        self.read
            .and_then(|read| read.client.as_ref())
            .ok_or_else(|| ApplyError::Remote {
                system: SYSTEM,
                message: "no Anthropic credential: set ANTHROPIC_API_KEY or run `ant auth login`"
                    .to_owned(),
            })
    }

    fn remotes(&self) -> Option<&Remotes> {
        self.read.and_then(|read| read.anthropic.as_ref().ok())
    }

    async fn agent(
        &self,
        step: &Step,
        known: Option<&InventoryEntry>,
    ) -> Result<Executed, ApplyError> {
        let client = self.client()?;
        let stage = step.change.address.name();
        let found = self.remotes().and_then(|remotes| remotes.agents.get(stage));
        let id = found
            .map(|remote| remote.id.clone())
            .or_else(|| known.and_then(|entry| entry.id.clone()));
        if step.change.action == Action::Delete {
            let Some(id) = id else {
                return Ok(Executed {
                    note: "already gone".to_owned(),
                    id: None,
                });
            };
            client
                .request(Method::Post, &format!("/v1/agents/{id}/archive"), None)
                .await
                .map_err(|error| remote_error(&error))?;
            return Ok(Executed {
                note: "archived".to_owned(),
                id: None,
            });
        }
        let Some(spec) = agent_specs(self.shape)
            .into_iter()
            .find(|spec| spec.stage == stage)
        else {
            return Err(ApplyError::Incomplete {
                address: step.change.address.to_string(),
                field: "agent",
            });
        };
        let made = match (step.change.action, id) {
            (Action::Create, _) | (_, None) => control::create_agent(client, &spec).await,
            (_, Some(id)) => {
                control::update_agent(client, &id, found.and_then(|r| r.version), &spec).await
            }
        }
        .map_err(|error| remote_error(&error))?;
        Ok(Executed {
            note: format!("{} {}", spec.name(), made.id),
            id: Some(made.id),
        })
    }

    async fn environment(
        &self,
        step: &Step,
        known: Option<&InventoryEntry>,
    ) -> Result<Executed, ApplyError> {
        let client = self.client()?;
        let found = self
            .remotes()
            .and_then(|remotes| remotes.environment.as_ref());
        let id = found
            .map(|remote| remote.id.clone())
            .or_else(|| known.and_then(|entry| entry.id.clone()));
        if step.change.action == Action::Delete {
            let Some(id) = id else {
                return Ok(Executed {
                    note: "already gone".to_owned(),
                    id: None,
                });
            };
            client
                .request(
                    Method::Post,
                    &format!("/v1/environments/{id}/archive"),
                    None,
                )
                .await
                .map_err(|error| remote_error(&error))?;
            return Ok(Executed {
                note: "archived".to_owned(),
                id: None,
            });
        }
        let spec = environment_spec(self.shape);
        let made = match (step.change.action, id) {
            (Action::Create, _) | (_, None) => control::create_environment(client, &spec).await,
            (_, Some(id)) => control::update_environment(client, &id, &spec).await,
        }
        .map_err(|error| remote_error(&error))?;
        Ok(Executed {
            note: format!("{} {}", spec.name(), made.id),
            id: Some(made.id),
        })
    }

    async fn github_environment(&self, step: &Step) -> Result<Executed, ApplyError> {
        let name = step.change.address.name();
        self.github
            .request(
                Method::Put,
                &format!(
                    "/repos/{}/{}/environments/{name}",
                    self.repo.owner(),
                    self.repo.name()
                ),
                Some(json!({}).to_string()),
            )
            .await?;
        Ok(Executed {
            note: format!("environment {name}"),
            id: None,
        })
    }

    async fn variable(&self, step: &Step) -> Result<Executed, ApplyError> {
        let name = step.change.address.name();
        let Some(value) = wanted_variables(self.shape)
            .into_iter()
            .find(|(wanted, _, _)| *wanted == name)
            .and_then(|(_, _, value)| value)
        else {
            return Err(ApplyError::Incomplete {
                address: step.change.address.to_string(),
                field: "value",
            });
        };
        app::set_variable(
            self.github,
            self.repo.owner(),
            self.repo.name(),
            name,
            &value,
        )
        .await?;
        Ok(Executed {
            note: "set".to_owned(),
            id: None,
        })
    }
}

impl apply_engine::Executor for Executor<'_> {
    fn carry_out<'a>(
        &'a self,
        step: &'a Step,
        known: Option<&'a InventoryEntry>,
    ) -> Option<BoxFuture<'a, Result<Executed, ApplyError>>> {
        let address = &step.change.address;
        match (address.adapter(), address.kind()) {
            (managed::ADAPTER, control::AGENT_KIND) => Some(Box::pin(self.agent(step, known))),
            (managed::ADAPTER, control::ENVIRONMENT_KIND) => {
                Some(Box::pin(self.environment(step, known)))
            }
            (GITHUB, ENVIRONMENT_KIND) => Some(Box::pin(self.github_environment(step))),
            (GITHUB, VARIABLE_KIND) => Some(Box::pin(self.variable(step))),
            _ => None,
        }
    }
}
