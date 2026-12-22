//! Direct Cursor / Grok Build Automations (`events.provider: cursor-automations`): one
//! team-scoped automation per stage managed via `aiserver.v1.AutomationsService` Connect unary
//! RPCs, with zero GitHub Actions workflows and zero `fact-broker` dependency.
//!
//! Automation IDs are stored in `refs/fact/inventory` so re-running `fact plan` and `fact apply`
//! is idempotent (create if new, update if drifted or edited, delete if a stage is removed).

use std::collections::BTreeMap;

use fact_adapters::cursor::auth::{CursorAuthError, resolve_cursor_token};
use fact_adapters::cursor::service::{
    AUTOMATION_KIND, Automation, AutomationSpec, AutomationsClient, ConnectError, GitTrigger,
    automation_address, remote_fields,
};
use fact_adapters::http::{BoxFuture, block_on};
use fact_adapters::plan::apply::{self as apply_engine, ApplyError, Executed, Step};
use fact_adapters::plan::{Action, Change, Desired, Found, InventoryEntry, Plan, Reason, compute};
use fact_adapters::secret::scrub_secrets;
use fact_config::graph::Graph;
use fact_config::plan::{AgentShape, FactoryShape};
use fact_config::policy::RepoName;

use crate::auth::AuthDeps;
use crate::automation::{body_of, render_static};
use crate::validate::Discovered;

const ADAPTER: &str = fact_adapters::cursor::ADAPTER;
const SYSTEM: &str = "Cursor Automations";

/// Remote state read from `AutomationsService` for planning and applying.
pub(crate) struct Read {
    /// Existing automations keyed by stage id, or why Cursor could not be read.
    remotes: Result<BTreeMap<String, Automation>, String>,
    /// Whether authentication failed because no Cursor credential is available.
    pub(crate) auth_missing: bool,
    /// Authenticated client reused during `fact apply`.
    client: Option<AutomationsClient>,
}

/// Returns `true` when `agent` owns PR review or PR feedback loops and should wake on GitHub PR
/// comments and submitted reviews in addition to its stage label.
///
/// Intake stages stay label-only so they do not wake on unrelated PR activity.
fn handles_pr_review(agent: &AgentShape, is_intake: bool) -> bool {
    if is_intake {
        return false;
    }
    let has_pr_gate = agent
        .gate_after
        .as_ref()
        .is_some_and(|gate| matches!(gate.wait_for.as_str(), "pr-merged" | "pr-approval"));
    let has_review_output = agent.writes.iter().any(|write| write.kind == "review");
    has_pr_gate || has_review_output || agent.on_changes_requested
}

fn describe_triggers_why(spec: &AutomationSpec) -> String {
    let mut parts = Vec::new();
    for trigger in &spec.triggers {
        if let Some(label) = &trigger.label {
            parts.push(format!("label `{}`", label.label_name));
        } else if trigger.pull_request.is_some() {
            parts.push("PR comments".to_owned());
        } else if trigger.pull_request_review_comment.is_some() {
            parts.push("inline review comments".to_owned());
        } else if trigger.pull_request_review.is_some() {
            parts.push("PR reviews".to_owned());
        }
    }
    let joined = if parts.is_empty() {
        "manual trigger".to_owned()
    } else {
        parts.join(", ")
    };
    format!("{}: triggered by {joined} on {}", spec.stage, spec.repo)
}

/// Builds the desired `AutomationSpec` for every stage in `shape`.
pub(crate) fn specs(
    found: &Discovered,
    shape: &FactoryShape,
    graph: &Graph,
    repo: &RepoName,
) -> Vec<AutomationSpec> {
    if !shape.uses_cursor_automations() {
        return Vec::new();
    }
    let factory = shape.name.as_deref().unwrap_or_else(|| repo.name());
    let target_repo = shape
        .repos
        .first()
        .cloned()
        .unwrap_or_else(|| repo.to_string());

    shape
        .agents
        .iter()
        .map(|agent| {
            let is_intake = graph.vertex(&agent.id).is_some_and(|vertex| vertex.intake);
            let is_pr_review = handles_pr_review(agent, is_intake);
            let trigger_label = if is_intake {
                shape.intake_label.clone()
            } else {
                format!("{}stage:{}", shape.label_prefix, agent.id)
            };
            let mut triggers = vec![GitTrigger::issue_label_added(
                target_repo.clone(),
                trigger_label,
            )];
            if is_pr_review {
                triggers.push(GitTrigger::pr_commented(target_repo.clone(), true));
                triggers.push(GitTrigger::pr_review_comment(target_repo.clone()));
                triggers.push(GitTrigger::pr_review_submitted(
                    target_repo.clone(),
                    true,
                    true,
                    true,
                ));
            }
            let prompt = body_of(found, &agent.id)
                .map(|body| render_static(&body, factory, agent).unwrap_or(body))
                .unwrap_or_default();
            let allow_git_pr = agent.writes.iter().any(|write| write.kind == "open-pr");
            let has_review_write = agent.writes.iter().any(|write| write.kind == "review");
            let allow_pr_comment = is_pr_review
                || has_review_write
                || agent.writes.iter().any(|write| write.kind == "comment");
            let allow_inline_comments = is_pr_review || has_review_write;
            let description = if agent.description.is_empty() {
                format!("fact stage {} for {factory}", agent.id)
            } else {
                agent.description.clone()
            };
            AutomationSpec {
                stage: agent.id.clone(),
                name: format!("fact / {factory} / {}", agent.id),
                description,
                repo: target_repo.clone(),
                triggers,
                prompt,
                model: (!agent.model.is_empty()).then(|| agent.model.clone()),
                allow_git_pr,
                allow_pr_comment,
                allow_inline_comments,
                allow_approve: false,
                resolve_review_threads: is_pr_review,
            }
        })
        .collect()
}

/// Desired resources for the plan engine.
pub(crate) fn desired(
    found: &Discovered,
    shape: &FactoryShape,
    graph: &Graph,
    repo: &RepoName,
) -> Vec<Desired> {
    specs(found, shape, graph, repo)
        .into_iter()
        .map(|spec| {
            let why = describe_triggers_why(&spec);
            Desired {
                address: automation_address(&spec.stage),
                fields: spec.fields(),
                why: vec![why],
                blocked: None,
            }
        })
        .collect()
}

fn api_message(error: &ConnectError) -> String {
    scrub_secrets(&error.to_string())
}

async fn read_remotes(
    client: &AutomationsClient,
    entries: &[InventoryEntry],
) -> Result<BTreeMap<String, Automation>, String> {
    let mut found = BTreeMap::new();
    for entry in entries {
        if entry.address.adapter() != ADAPTER || entry.address.kind() != AUTOMATION_KIND {
            continue;
        }
        let Some(id) = entry.id.as_deref() else {
            continue;
        };
        if let Some(automation) = client
            .get_automation(id)
            .await
            .map_err(|error| api_message(&error))?
        {
            found.insert(entry.address.name().to_owned(), automation);
        }
    }
    Ok(found)
}

/// Reads existing Cursor automations tracked in `entries`, or returns `None` when the factory
/// does not use `events.provider: cursor-automations`.
pub(crate) fn read(
    shape: &FactoryShape,
    entries: &[InventoryEntry],
    deps: &AuthDeps,
) -> Option<Read> {
    if !shape.uses_cursor_automations() {
        return None;
    }
    let transport = match deps.http_transport() {
        Ok(t) => t,
        Err(diag) => {
            return Some(Read {
                remotes: Err(diag.summary().to_owned()),
                auth_missing: false,
                client: None,
            });
        }
    };

    let outcome = block_on(async {
        let token = match resolve_cursor_token(
            deps.env.as_ref(),
            deps.cursor_store.as_ref(),
            transport.as_ref(),
            deps.clock.as_ref(),
            &deps.cursor_api_base_url,
        )
        .await
        {
            Ok(resolved) => resolved.access_token,
            Err(CursorAuthError::Missing) => {
                return (Err(CursorAuthError::Missing.to_string()), true, None);
            }
            Err(err) => return (Err(scrub_secrets(&err.to_string())), false, None),
        };

        let client = AutomationsClient::with_transport(token, transport)
            .with_base_url(deps.cursor_api_base_url.clone());
        let remotes = read_remotes(&client, entries).await;
        (remotes, false, Some(client))
    });

    match outcome {
        Ok((remotes, auth_missing, client)) => Some(Read {
            remotes,
            auth_missing,
            client,
        }),
        Err(err) => Some(Read {
            remotes: Err(err.to_string()),
            auth_missing: false,
            client: None,
        }),
    }
}

/// Compares desired Cursor automations against remote state and inventory.
pub(crate) fn compare(
    found: &Discovered,
    shape: &FactoryShape,
    graph: &Graph,
    repo: &RepoName,
    read: &Read,
    entries: &[InventoryEntry],
) -> Plan {
    let wanted = desired(found, shape, graph, repo);
    match &read.remotes {
        Ok(remotes) => {
            let found_resources: Vec<Found> = remotes
                .iter()
                .map(|(stage, remote)| Found {
                    address: automation_address(stage),
                    fields: remote_fields(remote),
                    marked: true,
                })
                .collect();
            let own: Vec<InventoryEntry> = entries
                .iter()
                .filter(|entry| {
                    entry.address.adapter() == ADAPTER && entry.address.kind() == AUTOMATION_KIND
                })
                .cloned()
                .collect();
            compute(&wanted, &found_resources, &own)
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
                        "Cursor / Grok Build automations cannot be read".to_owned(),
                        why.clone(),
                        "run `fact login` or set `CURSOR_API_KEY`, then plan again".to_owned(),
                    ],
                })
                .collect(),
            ..Plan::default()
        },
    }
}

/// Executes `cursor.automation.<stage>` steps during `fact apply`.
pub(crate) struct Executor<'a> {
    pub(crate) found: &'a Discovered,
    pub(crate) shape: &'a FactoryShape,
    pub(crate) graph: &'a Graph,
    pub(crate) repo: &'a RepoName,
    pub(crate) read: Option<&'a Read>,
}

fn remote_error(error: &ConnectError) -> ApplyError {
    ApplyError::Remote {
        system: SYSTEM,
        message: api_message(error),
    }
}

impl Executor<'_> {
    fn client(&self) -> Result<&AutomationsClient, ApplyError> {
        self.read
            .and_then(|read| read.client.as_ref())
            .ok_or_else(|| ApplyError::Remote {
                system: SYSTEM,
                message:
                    "no Cursor / Grok Build credential: run `fact login` or set `CURSOR_API_KEY`"
                        .to_owned(),
            })
    }

    async fn automation(
        &self,
        step: &Step,
        known: Option<&InventoryEntry>,
    ) -> Result<Executed, ApplyError> {
        let client = self.client()?;
        let stage = step.change.address.name();
        let existing_id = self
            .read
            .and_then(|read| read.remotes.as_ref().ok())
            .and_then(|remotes| remotes.get(stage))
            .map(|remote| remote.automation_id.clone())
            .or_else(|| known.and_then(|entry| entry.id.clone()));

        if step.change.action == Action::Delete {
            let Some(id) = existing_id else {
                return Ok(Executed {
                    note: "already gone".to_owned(),
                    id: None,
                });
            };
            client
                .delete_automation(&id)
                .await
                .map_err(|error| remote_error(&error))?;
            return Ok(Executed {
                note: format!("deleted {id}"),
                id: None,
            });
        }

        let Some(spec) = specs(self.found, self.shape, self.graph, self.repo)
            .into_iter()
            .find(|spec| spec.stage == stage)
        else {
            return Err(ApplyError::Incomplete {
                address: step.change.address.to_string(),
                field: "automation",
            });
        };

        let result = match (step.change.action, existing_id) {
            (Action::Create, _) | (_, None) => {
                client.create_automation(&spec.to_create_request()).await
            }
            (_, Some(id)) => client.update_automation(&spec.to_update_request(&id)).await,
        }
        .map_err(|error| remote_error(&error))?;

        Ok(Executed {
            note: format!("{} ({})", spec.name, result.automation_id),
            id: Some(result.automation_id),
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
            (ADAPTER, AUTOMATION_KIND) => Some(Box::pin(self.automation(step, known))),
            _ => None,
        }
    }
}
