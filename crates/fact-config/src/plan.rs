//! What the factory declares, in the form `fact plan` needs: the flow in one line, what each agent
//! may write and spend, and the project tool labels that the files imply
//! (`docs/specs/0003-cli-ux.md`, "`fact plan`").
//!
//! This is the pure half of planning. It reads settings that the earlier layers already
//! checked and never touches a network. Reading the real labels and comparing them with these
//! is the adapters' half.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::factory::FactoryFile;
use crate::grammar::{Amount, parse_amount, parse_duration};
use crate::graph::{Edge, Graph, State};
use crate::identity::{AnthropicShape, IdentityShape, Needs, anthropic, identity};
use crate::inherit::{EffectiveAgent, Origin, Plain, Setting, Value};
use crate::node::{Entry, Node};
use crate::references::{RefKind, RefScope, references};
use crate::targets;

/// The branch template of an `open-pr` write that does not set `branch`.
pub const DEFAULT_BRANCH: &str = "fact/{item.key}-{item.slug}";

/// The keys whose values decide what a stage can change, spend, and use, and who must agree
/// (`docs/specs/0002-agent-files.md`, "Authority keys").
pub const AUTHORITY_KEYS: &[&str] = &["outputs", "limits", "approval", "auth", "hooks"];

pub(crate) const DEFAULT_INTAKE_LABEL: &str = "factory";
pub(crate) const DEFAULT_LABEL_PREFIX: &str = "fact:";

/// Why the status labels exist. `fact plan` folds the creation of all of them into one line.
pub const WHY_STATUS: &str = "task status";

/// The status labels, in the order the spec lists them.
pub const STATUSES: &[&str] = &["running", "waiting", "failed", "done", "paused"];

/// Where a value was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// The file.
    pub path: String,
    /// The line, from 1.
    pub line: u64,
    /// The column, from 1.
    pub column: u64,
}

impl Location {
    fn of(origin: &Origin) -> Option<Self> {
        (origin.line > 0).then(|| Self {
            path: origin.path.clone(),
            line: origin.line,
            column: origin.column,
        })
    }
}

/// Where the stage of a task is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageMarker {
    /// A `fact:stage:<id>` label.
    Label,
    /// A value of a Projects field.
    ProjectField,
}

/// Which system receives repository events and runs stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventsProvider {
    /// Generated GitHub Actions workflows (`.github/workflows/fact-*.yml`).
    #[default]
    GithubActions,
    /// Direct Cursor / Grok Build Automations managed via `AutomationsService` (zero workflows).
    CursorAutomations,
}

/// Why a label exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelRole {
    /// The label that starts the pipeline.
    Intake,
    /// The task is at this agent.
    Stage(String),
    /// The task waits for a free slot.
    Queued,
    /// The status of a task: `running`, `waiting`, `failed`, `done`, or `paused`.
    Status(&'static str),
    /// A label that an agent file names: an output allowlist, a hook, or an approval signal.
    Referenced,
    /// The task targets this repository (`owner/name`). Only a factory repository with more than
    /// one target has these.
    Target(String),
}

/// A label that the files imply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelWant {
    /// The name.
    pub name: String,
    /// Why it exists.
    pub role: LabelRole,
    /// Where the files ask for it, for example `coder: open-pr labels`.
    pub why: Vec<String>,
}

/// One leaf of an authority key, with where it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityRow {
    /// The dotted key, such as `limits.budget`.
    pub key: String,
    /// The value as text.
    pub value: String,
    /// Where it was written. `None` for a built-in default.
    pub at: Option<Location>,
}

/// A write that an agent may propose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    /// The output kind.
    pub kind: String,
    /// The most writes of this kind in one run.
    pub max: String,
    /// The labels the write is limited to or carries.
    pub labels: Vec<String>,
    /// Whether the pull request is a draft. A pull request is a draft unless the file says
    /// `draft: false`.
    pub draft: bool,
    /// For `open-pr`, the template of the branch name, `fact/{item.key}-{item.slug}` unless the file
    /// sets `branch`. Empty for other kinds.
    pub branch: String,
    /// Whether the write is recorded and not applied.
    pub staged: bool,
}

impl Write {
    /// The permissions that the finish job needs to apply this kind of write.
    #[must_use]
    pub fn permissions(&self) -> &'static [&'static str] {
        match self.kind.as_str() {
            "comment" | "add-labels" => &["issues:write"],
            "open-pr" => &["contents:write", "pull_requests:write"],
            "review" => &["pull_requests:write"],
            _ => &[],
        }
    }
}

/// An approval gate, as the signal job needs to decide it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateShape {
    /// `command`, `signal`, `pr-approval`, or `pr-merged`.
    pub wait_for: String,
    /// The people or teams (`@org/team`) who may approve. Empty means anyone with `min_role`.
    pub approvers: Vec<String>,
    /// The least permission of whoever approves: `write`, `maintain`, or `admin`.
    pub min_role: String,
    /// The label that means approve, for `wait-for: signal`.
    pub approve_label: String,
    /// The label that means reject, for `wait-for: signal`.
    pub reject_label: String,
}

/// What one agent file may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentShape {
    /// The agent id.
    pub id: String,
    /// What the stage does, from `description`, or empty when the file does not say.
    pub description: String,
    /// Why the stage exists, from `intent`, or empty when the file does not say.
    pub intent: String,
    /// The leaves of the authority keys.
    pub authority: Vec<AuthorityRow>,
    /// The writes it may propose.
    pub writes: Vec<Write>,
    /// The limits in one line, for example `30m · 50 turns · 5usd · cooldown 1m`.
    pub limits: String,
    /// The approval gates, one line each.
    pub gates: Vec<String>,
    /// The path of the agent file from the repository root.
    pub source: String,
    /// The provider, as written, or empty when the file does not say.
    pub provider: String,
    /// `limits.timeout` in whole minutes, rounded up. It is 30 when the file does not say.
    pub timeout_minutes: u32,
    /// The model the file names, or empty when the provider picks.
    pub model: String,
    /// The tools the file allows, or empty when it does not restrict them.
    pub tools: Vec<String>,
    /// `limits.max-turns`, or `None` when the file sets none or says `none`.
    pub max_turns: Option<u32>,
    /// `limits.budget` in cents, or `None` when the file sets none or says `none`.
    pub budget_cents: Option<u64>,
    /// `limits.cooldown` in seconds, `0` for `none`. It is 60 when the file does not say.
    pub cooldown_seconds: u64,
    /// The names of the secrets that the agent job reads: its credentials and, for example, the
    /// headers of its MCP servers.
    pub secrets: Vec<String>,
    /// The credentials under `auth`: the key, such as `anthropic-api-key`, and the secret's name.
    pub credentials: Vec<(String, String)>,
    /// The names of the secrets that the approval gate and the hooks before the agent read.
    pub prepare_secrets: Vec<String>,
    /// The names of the Actions variables that the hooks before the agent read.
    pub prepare_variables: Vec<String>,
    /// The names of the secrets that the hooks after the agent and its approval gate read.
    pub finish_secrets: Vec<String>,
    /// The names of the Actions variables that the hooks after the agent read.
    pub finish_variables: Vec<String>,
    /// What the prepare job needs to write: approval before and hooks before.
    pub prepare: BTreeSet<&'static str>,
    /// What the finish job needs to write: outputs, hooks after, and approval after.
    pub finish: BTreeSet<&'static str>,
    /// The gate before the agent, when there is one.
    pub gate_before: Option<GateShape>,
    /// The gate after the agent, when there is one.
    pub gate_after: Option<GateShape>,
    /// Whether another agent file is triggered by `<id>.rejected`.
    pub on_rejected: bool,
    /// Whether another agent file is triggered by `<id>.changes-requested`.
    pub on_changes_requested: bool,
    /// Whether the stage runs in Cursor automation mode: `provider: cursor` with
    /// `adapter.mode: automation`.
    pub automation: bool,
    /// The words of its `{ command: \"/fact <word>\" }` triggers, without the `/fact`.
    pub commands: Vec<String>,
    /// What the agent's read-only token reads besides contents, issues, and pull requests, as
    /// `scope:read`: `actions:read` and `checks:read` when the agent reads CI logs (`context`
    /// lists `ci-logs`, or a hook runs `check: ci-green`).
    pub agent: BTreeSet<&'static str>,
}

impl AgentShape {
    /// The permissions that the finish job of this agent needs.
    #[must_use]
    pub fn permissions(&self) -> BTreeSet<&'static str> {
        self.writes
            .iter()
            .flat_map(|write| write.permissions().iter().copied())
            .collect()
    }
}

/// What the factory directory declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryShape {
    /// The factory name from `_factory.md`.
    pub name: Option<String>,
    /// The label that starts the pipeline.
    pub intake_label: String,
    /// The prefix of the labels fact creates.
    pub label_prefix: String,
    /// Where the stage of a task is shown.
    pub stage_marker: StageMarker,
    /// The flow in one line.
    pub flow: String,
    /// The labels the files imply.
    pub labels: Vec<LabelWant>,
    /// The agents, in flow order.
    pub agents: Vec<AgentShape>,
    /// `limits.max-items-in-flight`: tasks in the factory at once, or `None` for no limit.
    pub max_items_in_flight: Option<u64>,
    /// `limits.max-runs-per-item`: agent runs for one task, or `None` for no limit.
    pub max_runs_per_item: Option<u64>,
    /// `limits.max-runs-per-day`: agent runs across the factory in 24 hours, or `None` for no
    /// limit.
    pub max_runs_per_day: Option<u64>,
    /// `limits.budget-per-day`: reported spend across the factory in 24 hours, or `None` for no
    /// limit.
    pub budget_per_day: Option<Amount>,
    /// `events.runner`: the `runs-on` labels of generated jobs.
    pub runner: Vec<String>,
    /// `events.reconcile-every` in minutes, or `None` when it is `off`.
    pub reconcile_every_minutes: Option<u32>,
    /// The secrets that agent files refer to, by name and scope, sorted by name.
    pub secrets: Vec<SecretNeed>,
    /// The identity that `identities.github` asks for.
    pub identity: IdentityShape,
    /// What the factory needs from its GitHub App, by permission scope.
    pub app_permissions: BTreeMap<String, String>,
    /// `repository.repos`: the target repositories of a factory repository, as `owner/name`.
    /// Empty for a factory that works on its home repository alone.
    pub repos: Vec<String>,
    /// Whether each target gets a forwarding workflow: a factory repository with
    /// `events.forward` not set to `false`.
    pub forwards: bool,
    /// `identities.anthropic`, with its defaults: how `claude-managed` stages authenticate.
    pub anthropic: AnthropicShape,
    /// `events.provider`: whether stages run via GitHub Actions workflows or directly via
    /// Cursor / Grok Build Automations.
    pub events_provider: EventsProvider,
}

/// A secret that agent files refer to as `{ secret: NAME }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretNeed {
    /// The secret name.
    pub name: String,
    /// The scope that the reference wrote.
    pub scope: RefScope,
    /// The agents whose files refer to it, in flow order.
    pub agents: Vec<String>,
}

impl FactoryShape {
    /// The agent with this id.
    #[must_use]
    pub fn agent(&self, id: &str) -> Option<&AgentShape> {
        self.agents.iter().find(|agent| agent.id == id)
    }

    /// Whether any stage runs on Claude Managed Agents.
    #[must_use]
    pub fn uses_managed_agents(&self) -> bool {
        self.agents
            .iter()
            .any(|agent| agent.provider == MANAGED_PROVIDER)
    }

    /// Whether stages are deployed directly as Cursor / Grok Build Automations (zero workflows).
    #[must_use]
    pub fn uses_cursor_automations(&self) -> bool {
        self.events_provider == EventsProvider::CursorAutomations
    }

    /// Whether `fact apply` generates GitHub Actions workflow files.
    #[must_use]
    pub fn uses_workflows(&self) -> bool {
        self.events_provider == EventsProvider::GithubActions
    }
}

/// The provider name of Claude Managed Agents.
pub const MANAGED_PROVIDER: &str = "claude-managed";

/// The words of the command triggers of the stage `id`: `triage` for `command /fact triage`.
fn command_words(graph: &Graph, id: &str) -> Vec<String> {
    graph.vertex(id).map_or_else(Vec::new, |vertex| {
        vertex
            .starts
            .iter()
            .filter_map(|start| start.strip_prefix("command /fact "))
            .map(str::to_owned)
            .collect()
    })
}

/// A change to one authority key of one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityChange {
    /// The agent id.
    pub agent: String,
    /// The dotted key.
    pub key: String,
    /// The value before, or `None` when the key is new.
    pub before: Option<String>,
    /// The value after, or `None` when the key is gone.
    pub after: Option<String>,
    /// Where the new value is written.
    pub at: Option<Location>,
}

/// Reads what the factory declares. `agents` are the effective settings in file order and
/// `graph` is the inferred flow. Both come from a run with no errors before the graph layer.
#[must_use]
pub fn shape(
    agents: &[EffectiveAgent],
    factory: Option<&FactoryFile>,
    graph: &Graph,
) -> FactoryShape {
    let entries: &[Entry] = factory.map_or(&[], |file| file.entries.as_slice());
    let intake_label = text_in(entries, &["project-tool", "intake", "label"])
        .unwrap_or_else(|| DEFAULT_INTAKE_LABEL.to_owned());
    let label_prefix = text_in(entries, &["project-tool", "labels", "prefix"])
        .unwrap_or_else(|| DEFAULT_LABEL_PREFIX.to_owned());
    let stage_marker = match text_in(entries, &["project-tool", "stage-marker"]).as_deref() {
        Some("project-field") => StageMarker::ProjectField,
        _ => StageMarker::Label,
    };
    let events_provider = match text_in(entries, &["events", "provider"]).as_deref() {
        Some("cursor-automations" | "cursor") => EventsProvider::CursorAutomations,
        _ => EventsProvider::GithubActions,
    };
    let repos = targets::read(entries);
    let forwards = !repos.is_empty() && flag_or(entries, &["events", "forward"], true);
    let order = flow_order(agents, graph);
    let ordered: Vec<&EffectiveAgent> = order
        .iter()
        .filter_map(|id| agents.iter().find(|agent| agent.id == *id))
        .collect();

    let mut labels = Labels::default();
    labels.add(&intake_label, LabelRole::Intake, "intake label");
    if stage_marker == StageMarker::Label {
        for agent in &ordered {
            let name = format!("{label_prefix}stage:{}", agent.id);
            labels.add(&name, LabelRole::Stage(agent.id.clone()), "stage marker");
        }
        labels.add(
            &format!("{label_prefix}stage:queued"),
            LabelRole::Queued,
            "queued tasks",
        );
    }
    if repos.len() > 1 {
        for repo in &repos {
            labels.add(
                &format!("{label_prefix}repo:{}", repo_name(repo)),
                LabelRole::Target(repo.clone()),
                "target repository",
            );
        }
    }
    for status in STATUSES {
        labels.add(
            &format!("{label_prefix}{status}"),
            LabelRole::Status(status),
            WHY_STATUS,
        );
    }
    for agent in &ordered {
        for (name, why) in referenced_labels(agent) {
            labels.add(&name, LabelRole::Referenced, &why);
        }
    }

    FactoryShape {
        name: text_in(entries, &["name"]),
        intake_label,
        label_prefix,
        stage_marker,
        flow: flow_line(agents, graph, &order),
        labels: labels.finish(),
        agents: ordered
            .iter()
            .map(|agent| {
                let mut shape = agent_shape(agent);
                shape.commands = command_words(graph, &agent.id);
                shape.on_rejected = routes(graph, &agent.id, "rejected");
                shape.on_changes_requested = routes(graph, &agent.id, "changes-requested");
                shape
            })
            .collect(),
        max_items_in_flight: max_items_in_flight(entries),
        max_runs_per_item: max_runs_per_item(entries),
        max_runs_per_day: Some(max_runs_per_day(entries)),
        budget_per_day: budget_per_day(entries),
        runner: runner(entries),
        reconcile_every_minutes: reconcile_every(entries),
        secrets: secret_needs(&ordered),
        identity: identity(entries, text_in(entries, &["name"]).as_deref()),
        app_permissions: app_permissions(&ordered, stage_marker, forwards),
        repos,
        forwards,
        anthropic: anthropic(entries),
        events_provider,
    }
}

/// The permissions of the factory app: what the stages record, and what only the whole factory
/// shows (the Projects field, the forwarding of signals, the logs of CI that a prompt reads).
fn app_permissions(
    agents: &[&EffectiveAgent],
    stage_marker: StageMarker,
    forwards: bool,
) -> BTreeMap<String, String> {
    let mut needs = Needs::default();
    needs.require("metadata", "read");
    needs.require("issues", "write");
    needs.require("contents", "read");
    if stage_marker == StageMarker::ProjectField {
        needs.require("organization_projects", "write");
    }
    if forwards {
        needs.require("actions", "write");
    }
    for agent in agents {
        let shape = agent_shape(agent);
        for pair in shape.prepare.iter().chain(&shape.finish) {
            needs.require_pair(pair);
        }
        if reads_ci_logs(agent) {
            needs.require("actions", "read");
        }
        if text_at(agent, &["provider"]) == Some("claude-code-action") {
            needs.require("actions", "write");
        }
    }
    needs.levels()
}

fn reads_ci_logs(agent: &EffectiveAgent) -> bool {
    matches!(
        setting_at(agent, &["context"]),
        Some(Setting { value: Value::Plain(Plain::List(items)), .. })
            if items.iter().any(|item| matches!(item, Plain::Text(text) if text == "ci-logs"))
    )
}

fn flag_or(entries: &[Entry], path: &[&str], default: bool) -> bool {
    let Some((first, rest)) = path.split_first() else {
        return default;
    };
    let Some(entry) = entries.iter().find(|entry| entry.key.value == *first) else {
        return default;
    };
    match (&entry.value.value, rest.is_empty()) {
        (Node::Other(serde_json::Value::Bool(flag)), true) => *flag,
        (Node::Map(inner), false) => flag_or(inner, rest, default),
        _ => default,
    }
}

/// The part of `owner/name` after the slash, which names the target in a label.
#[must_use]
pub fn repo_name(repo: &str) -> &str {
    repo.split_once('/').map_or(repo, |(_, name)| name)
}

fn secret_needs(agents: &[&EffectiveAgent]) -> Vec<SecretNeed> {
    let mut needs: Vec<SecretNeed> = Vec::new();
    for agent in agents {
        for reference in references(agent) {
            if reference.kind != RefKind::Secret {
                continue;
            }
            match needs
                .iter_mut()
                .find(|need| need.name == reference.name && need.scope == reference.scope)
            {
                Some(need) => need.agents.push(agent.id.clone()),
                None => needs.push(SecretNeed {
                    name: reference.name,
                    scope: reference.scope,
                    agents: vec![agent.id.clone()],
                }),
            }
        }
    }
    needs.sort_by(|a, b| a.name.cmp(&b.name).then(a.scope.cmp(&b.scope)));
    needs
}

/// The authority keys that differ between two shapes, agent by agent in the order of `after`
/// and then the agents only `before` has.
#[must_use]
pub fn authority_changes(before: &FactoryShape, after: &FactoryShape) -> Vec<AuthorityChange> {
    let mut changes = Vec::new();
    for agent in &after.agents {
        let old: &[AuthorityRow] = before
            .agent(&agent.id)
            .map_or(&[], |found| found.authority.as_slice());
        changes.extend(compare(&agent.id, old, &agent.authority));
    }
    for agent in &before.agents {
        if after.agent(&agent.id).is_none() {
            changes.extend(compare(&agent.id, &agent.authority, &[]));
        }
    }
    changes
}

fn compare(agent: &str, before: &[AuthorityRow], after: &[AuthorityRow]) -> Vec<AuthorityChange> {
    let old: BTreeMap<&str, &AuthorityRow> =
        before.iter().map(|row| (row.key.as_str(), row)).collect();
    let new: BTreeMap<&str, &AuthorityRow> =
        after.iter().map(|row| (row.key.as_str(), row)).collect();
    let mut changes = Vec::new();
    for row in after {
        match old.get(row.key.as_str()) {
            Some(previous) if previous.value == row.value => {}
            Some(previous) => changes.push(AuthorityChange {
                agent: agent.to_owned(),
                key: row.key.clone(),
                before: Some(previous.value.clone()),
                after: Some(row.value.clone()),
                at: row.at.clone(),
            }),
            None => changes.push(AuthorityChange {
                agent: agent.to_owned(),
                key: row.key.clone(),
                before: None,
                after: Some(row.value.clone()),
                at: row.at.clone(),
            }),
        }
    }
    for row in before {
        if !new.contains_key(row.key.as_str()) {
            changes.push(AuthorityChange {
                agent: agent.to_owned(),
                key: row.key.clone(),
                before: Some(row.value.clone()),
                after: None,
                at: None,
            });
        }
    }
    changes
}

#[derive(Default)]
struct Labels {
    wanted: Vec<LabelWant>,
}

impl Labels {
    fn add(&mut self, name: &str, role: LabelRole, why: &str) {
        let found = self
            .wanted
            .iter_mut()
            .find(|want| want.name.eq_ignore_ascii_case(name));
        match found {
            Some(want) => {
                if !want.why.iter().any(|existing| existing == why) {
                    want.why.push(why.to_owned());
                }
            }
            None => self.wanted.push(LabelWant {
                name: name.to_owned(),
                role,
                why: vec![why.to_owned()],
            }),
        }
    }

    fn finish(self) -> Vec<LabelWant> {
        self.wanted
    }
}

/// The ids of the agents in flow order: the chain of `done` edges from the intake agent, then
/// the others in file order.
fn flow_order(agents: &[EffectiveAgent], graph: &Graph) -> Vec<String> {
    let mut order = main_path(graph);
    for agent in agents {
        if !order.contains(&agent.id) {
            order.push(agent.id.clone());
        }
    }
    order
}

fn main_path(graph: &Graph) -> Vec<String> {
    let mut path = Vec::new();
    let mut current = graph
        .vertices
        .iter()
        .find(|vertex| vertex.intake)
        .map(|vertex| vertex.id.clone());
    while let Some(id) = current {
        if path.contains(&id) {
            break;
        }
        current = done_edge(graph, &id).map(|edge| edge.to.clone());
        path.push(id);
    }
    path
}

fn done_edge<'g>(graph: &'g Graph, from: &str) -> Option<&'g Edge> {
    graph
        .edges
        .iter()
        .find(|edge| edge.from == from && edge.outcome == "done" && edge.state == State::Valid)
}

fn flow_line(agents: &[EffectiveAgent], graph: &Graph, order: &[String]) -> String {
    let path = main_path(graph);
    let mut segments: Vec<String> = Vec::new();
    segments.push("intake".to_owned());
    for (index, id) in path.iter().enumerate() {
        let before = agents
            .iter()
            .find(|agent| agent.id == *id)
            .and_then(|agent| gate(agent, "before"));
        let looped = index
            .checked_sub(1)
            .and_then(|previous| path.get(previous))
            .and_then(|previous| loop_back(graph, id, previous));
        let name = if before.is_some() {
            format!("⏸ {id}")
        } else {
            id.clone()
        };
        match (looped, segments.last_mut()) {
            (Some(edge), Some(last)) if index > 0 => {
                let bound = edge
                    .max_loops
                    .map_or_else(String::new, |loops| format!(" (max {loops})"));
                let _ = write!(last, " ⇄ {id}{bound}");
            }
            _ => segments.push(name),
        }
        if let Some(kind) = agents
            .iter()
            .find(|agent| agent.id == *id)
            .and_then(|agent| gate(agent, "after"))
        {
            segments.push(format!("⏸ {kind}"));
        }
    }
    segments.push("done".to_owned());
    let mut line = segments.join(" → ");
    let others: Vec<&str> = order
        .iter()
        .filter(|id| !path.contains(id))
        .map(String::as_str)
        .collect();
    if !others.is_empty() {
        let _ = write!(line, "   also: {}", others.join(", "));
    }
    line
}

/// The edge from `from` back to `to` on a failure outcome, when there is one.
fn loop_back<'a>(graph: &'a Graph, from: &str, to: &str) -> Option<&'a Edge> {
    graph.edges.iter().find(|edge| {
        edge.from == from && edge.to == to && edge.outcome != "done" && edge.state == State::Valid
    })
}

/// What the approval gate before or after the stage waits for, in one or two words.
fn gate(agent: &EffectiveAgent, phase: &str) -> Option<&'static str> {
    let gate = setting_at(agent, &["approval", phase])?;
    if !matches!(gate.value, Value::Map(_)) {
        return None;
    }
    Some(match text_at(agent, &["approval", phase, "wait-for"]) {
        Some("pr-merged") => "merge",
        Some("pr-approval") => "approval",
        Some("signal") => "signal",
        _ => "approve",
    })
}

/// The shape of one agent, as the plan and the run-time checks read it.
#[must_use]
pub fn agent_shape(agent: &EffectiveAgent) -> AgentShape {
    let mut authority = Vec::new();
    for key in AUTHORITY_KEYS {
        if let Some(setting) = agent.get(key) {
            leaves(setting, "", &mut authority);
        }
    }
    AgentShape {
        id: agent.id.clone(),
        description: text_at(agent, &["description"])
            .unwrap_or_default()
            .to_owned(),
        intent: text_at(agent, &["intent"]).unwrap_or_default().to_owned(),
        authority,
        writes: writes(agent),
        limits: limits_line(agent),
        gates: gates(agent),
        source: agent.path.clone(),
        provider: text_at(agent, &["provider"]).unwrap_or_default().to_owned(),
        timeout_minutes: timeout_minutes(agent),
        model: text_at(agent, &["model"]).unwrap_or_default().to_owned(),
        tools: setting_at(agent, &["tools"]).map(texts).unwrap_or_default(),
        max_turns: limit_text(agent, "max-turns").and_then(|text| text.parse().ok()),
        budget_cents: limit_text(agent, "budget")
            .and_then(|text| crate::grammar::parse_amount(&text).ok())
            .map(crate::grammar::Amount::cents),
        cooldown_seconds: cooldown_seconds(agent),
        secrets: secrets_outside(agent, &["hooks", "approval"]),
        credentials: credentials(agent),
        prepare_secrets: phase_refs(agent, "before", "secret"),
        finish_secrets: phase_refs(agent, "after", "secret"),
        prepare_variables: phase_refs(agent, "before", "variable"),
        finish_variables: phase_refs(agent, "after", "variable"),
        prepare: prepare_permissions(agent),
        finish: finish_permissions(agent),
        gate_before: gate_shape(agent, "before"),
        gate_after: gate_shape(agent, "after"),
        on_rejected: false,
        commands: Vec::new(),
        on_changes_requested: false,
        automation: text_at(agent, &["provider"]) == Some("cursor")
            && text_at(agent, &["adapter", "mode"]) == Some("automation"),
        agent: agent_reads(agent),
    }
}

fn agent_reads(agent: &EffectiveAgent) -> BTreeSet<&'static str> {
    let is_text = |plain: &Plain, want: &str| matches!(plain, Plain::Text(text) if text == want);
    let from_context = setting_at(agent, &["context"]).is_some_and(|context| {
        matches!(&context.value, Value::Plain(Plain::List(items))
            if items.iter().any(|item| is_text(item, "ci-logs")))
    });
    let from_hooks = ["before", "after"].into_iter().any(|phase| {
        setting_at(agent, &["hooks", phase]).is_some_and(|steps| {
            matches!(&steps.value, Value::Plain(Plain::List(items)) if items.iter().any(|item| {
                matches!(item, Plain::Map(pairs)
                    if pairs.iter().any(|(key, value)| key == "check" && is_text(value, "ci-green")))
            }))
        })
    });
    if from_context || from_hooks {
        BTreeSet::from(["actions:read", "checks:read"])
    } else {
        BTreeSet::new()
    }
}

fn gate_shape(agent: &EffectiveAgent, phase: &str) -> Option<GateShape> {
    let gate = setting_at(agent, &["approval", phase])?;
    if !matches!(gate.value, Value::Map(_)) {
        return None;
    }
    let text = |key: &str, default: &str| {
        text_at(agent, &["approval", phase, key])
            .unwrap_or(default)
            .to_owned()
    };
    let signal = |key: &str, default: &str| {
        text_at(agent, &["approval", phase, "signal", key])
            .unwrap_or(default)
            .to_owned()
    };
    Some(GateShape {
        wait_for: text("wait-for", "command"),
        approvers: setting_at(agent, &["approval", phase, "approvers"])
            .map(texts)
            .unwrap_or_default(),
        min_role: text("min-role", "write"),
        approve_label: signal("approve-label", "approved"),
        reject_label: signal("reject-label", "rejected"),
    })
}

fn routes(graph: &Graph, from: &str, outcome: &str) -> bool {
    graph
        .edges
        .iter()
        .any(|edge| edge.from == from && edge.outcome == outcome && edge.state == State::Valid)
}

const DEFAULT_MAX_ITEMS_IN_FLIGHT: u64 = 5;

/// `limits.max-items-in-flight`: the built-in 5 when unset, and `None` for `none`.
fn max_items_in_flight(entries: &[Entry]) -> Option<u64> {
    let text = text_in(entries, &["limits", "max-items-in-flight"]);
    if text.as_deref() == Some("none") {
        return None;
    }
    let number = number_in(entries, &["limits", "max-items-in-flight"]);
    Some(number.unwrap_or(DEFAULT_MAX_ITEMS_IN_FLIGHT))
}

const DEFAULT_MAX_RUNS_PER_ITEM: u64 = 10;

/// `limits.max-runs-per-item`: the built-in 10 when unset, and `None` for `none`.
fn max_runs_per_item(entries: &[Entry]) -> Option<u64> {
    let text = text_in(entries, &["limits", "max-runs-per-item"]);
    if text.as_deref() == Some("none") {
        return None;
    }
    let number = number_in(entries, &["limits", "max-runs-per-item"]);
    Some(number.unwrap_or(DEFAULT_MAX_RUNS_PER_ITEM))
}

const DEFAULT_MAX_RUNS_PER_DAY: u64 = 50;

/// `limits.max-runs-per-day`: the built-in 50 when unset.
fn max_runs_per_day(entries: &[Entry]) -> u64 {
    number_in(entries, &["limits", "max-runs-per-day"]).unwrap_or(DEFAULT_MAX_RUNS_PER_DAY)
}

/// `limits.budget-per-day`: no limit when unset or `none`. A text that is not an amount is a
/// finding of `fact validate`, so it reads as no limit here.
fn budget_per_day(entries: &[Entry]) -> Option<Amount> {
    let text = text_in(entries, &["limits", "budget-per-day"])?;
    parse_amount(&text).ok()
}

fn number_in(entries: &[Entry], path: &[&str]) -> Option<u64> {
    let (first, rest) = path.split_first()?;
    let entry = entries.iter().find(|entry| entry.key.value == *first)?;
    match (&entry.value.value, rest.is_empty()) {
        (Node::Other(value), true) => value.as_u64(),
        (Node::Map(inner), false) => number_in(inner, rest),
        _ => None,
    }
}

const DEFAULT_TIMEOUT_MINUTES: u32 = 30;
const DEFAULT_COOLDOWN_SECONDS: u64 = 60;
const DEFAULT_RECONCILE_MINUTES: u32 = 30;
const MIN_RECONCILE_MINUTES: u32 = 5;

fn timeout_minutes(agent: &EffectiveAgent) -> u32 {
    text_at(agent, &["limits", "timeout"])
        .and_then(|text| parse_duration(text).ok())
        .map_or(DEFAULT_TIMEOUT_MINUTES, |duration| {
            u32::try_from(duration.as_secs().div_ceil(60)).unwrap_or(u32::MAX)
        })
}

fn cooldown_seconds(agent: &EffectiveAgent) -> u64 {
    match text_at(agent, &["limits", "cooldown"]) {
        Some("none") => 0,
        Some(text) => parse_duration(text).map_or(DEFAULT_COOLDOWN_SECONDS, |d| d.as_secs()),
        None => DEFAULT_COOLDOWN_SECONDS,
    }
}

fn credentials(agent: &EffectiveAgent) -> Vec<(String, String)> {
    let Some(Setting {
        value: Value::Map(credentials),
        ..
    }) = agent.get("auth")
    else {
        return Vec::new();
    };
    let mut found: Vec<(String, String)> = credentials
        .iter()
        .filter_map(|credential| match &credential.value {
            Value::Map(inner) => inner
                .iter()
                .find(|setting| setting.key == "secret")
                .and_then(scalar)
                .map(|name| (credential.key.clone(), name)),
            Value::Plain(_) => None,
        })
        .collect();
    found.sort();
    found
}

/// The names of the secrets that the settings of an agent refer to as `{ secret: NAME }`, from
/// every key except `skipped`.
fn secrets_outside(agent: &EffectiveAgent, skipped: &[&str]) -> Vec<String> {
    let mut names = BTreeSet::new();
    for setting in &agent.settings {
        if !skipped.contains(&setting.key.as_str()) {
            collect_refs(setting, "secret", &mut names);
        }
    }
    names.into_iter().collect()
}

fn phase_refs(agent: &EffectiveAgent, phase: &str, kind: &str) -> Vec<String> {
    let mut names = BTreeSet::new();
    for key in ["hooks", "approval"] {
        if let Some(Setting {
            value: Value::Map(inner),
            ..
        }) = agent.get(key)
            && let Some(setting) = inner.iter().find(|setting| setting.key == phase)
        {
            collect_refs(setting, kind, &mut names);
        }
    }
    names.into_iter().collect()
}

fn collect_refs(setting: &Setting, kind: &str, names: &mut BTreeSet<String>) {
    match &setting.value {
        Value::Map(inner) => {
            for child in inner {
                if child.key == kind
                    && let Some(name) = scalar(child)
                {
                    names.insert(name);
                } else {
                    collect_refs(child, kind, names);
                }
            }
        }
        Value::Plain(plain) => collect_plain_refs(plain, kind, names),
    }
}

fn collect_plain_refs(plain: &Plain, kind: &str, names: &mut BTreeSet<String>) {
    match plain {
        Plain::Map(pairs) => {
            for (key, inner) in pairs {
                match inner {
                    Plain::Text(name) if key == kind => {
                        names.insert(name.clone());
                    }
                    other => collect_plain_refs(other, kind, names),
                }
            }
        }
        Plain::List(items) => {
            for item in items {
                collect_plain_refs(item, kind, names);
            }
        }
        _ => {}
    }
}

/// What the prepare job needs to write: the gate and the hooks before the agent, and the branch of
/// a Cursor agent in API mode.
fn prepare_permissions(agent: &EffectiveAgent) -> BTreeSet<&'static str> {
    let mut needs = phase_permissions(agent, "before");
    if text_at(agent, &["provider"]) == Some("cursor")
        && text_at(agent, &["adapter", "mode"]) != Some("automation")
    {
        needs.insert("contents:write");
    }
    needs
}

/// What the approval gate and the hooks of one phase need to write.
fn phase_permissions(agent: &EffectiveAgent, phase: &str) -> BTreeSet<&'static str> {
    let mut needs = BTreeSet::new();
    if setting_at(agent, &["approval", phase])
        .is_some_and(|gate| matches!(gate.value, Value::Map(_)))
    {
        needs.insert("issues:write");
    }
    let Some(Setting {
        value: Value::Plain(Plain::List(items)),
        ..
    }) = setting_at(agent, &["hooks", phase])
    else {
        return needs;
    };
    for item in items {
        let Plain::Map(pairs) = item else { continue };
        for (key, value) in pairs {
            match key.as_str() {
                "comment" | "add-label" | "remove-label" | "assign" => {
                    needs.insert("issues:write");
                }
                "set-status" => {
                    needs.insert("projects:write");
                }
                "check" => match plain_texts(value).first().map(String::as_str) {
                    Some("linked-task") => {
                        needs.insert("pull_requests:read");
                    }
                    Some("ci-green") => {
                        needs.insert("pull_requests:read");
                        needs.insert("checks:read");
                        needs.insert("statuses:read");
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
    needs
}

fn finish_permissions(agent: &EffectiveAgent) -> BTreeSet<&'static str> {
    let mut needs = phase_permissions(agent, "after");
    for write in writes(agent) {
        needs.extend(write.permissions().iter().copied());
    }
    needs
}

fn runner(entries: &[Entry]) -> Vec<String> {
    let found = entries
        .iter()
        .find(|entry| entry.key.value == "events")
        .and_then(|events| match &events.value.value {
            Node::Map(inner) => inner.iter().find(|entry| entry.key.value == "runner"),
            _ => None,
        });
    let labels: Vec<String> = match found.map(|entry| &entry.value.value) {
        Some(Node::Text(text)) => vec![text.clone()],
        Some(Node::List(items)) => items
            .iter()
            .filter_map(|item| match &item.value {
                Node::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if labels.is_empty() {
        vec!["ubuntu-latest".to_owned()]
    } else {
        labels
    }
}

fn reconcile_every(entries: &[Entry]) -> Option<u32> {
    match text_in(entries, &["events", "reconcile-every"]).as_deref() {
        None => Some(DEFAULT_RECONCILE_MINUTES),
        Some("off") => None,
        Some(text) => Some(
            parse_duration(text)
                .ok()
                .and_then(|duration| u32::try_from(duration.as_secs() / 60).ok())
                .map_or(DEFAULT_RECONCILE_MINUTES, |minutes| {
                    minutes.max(MIN_RECONCILE_MINUTES)
                }),
        ),
    }
}

fn leaves(setting: &Setting, prefix: &str, rows: &mut Vec<AuthorityRow>) {
    let key = format!("{prefix}{}", setting.key);
    match &setting.value {
        Value::Map(inner) if !inner.is_empty() => {
            for child in inner {
                leaves(child, &format!("{key}."), rows);
            }
        }
        Value::Map(_) => rows.push(AuthorityRow {
            key,
            value: "{}".to_owned(),
            at: Location::of(&setting.origin),
        }),
        Value::Plain(plain) => rows.push(AuthorityRow {
            key,
            value: plain.to_string(),
            at: Location::of(&setting.origin),
        }),
    }
}

fn writes(agent: &EffectiveAgent) -> Vec<Write> {
    let Some(Setting {
        value: Value::Map(kinds),
        ..
    }) = agent.get("outputs")
    else {
        return Vec::new();
    };
    kinds
        .iter()
        .map(|kind| {
            let options: &[Setting] = match &kind.value {
                Value::Map(options) => options,
                Value::Plain(_) => &[],
            };
            let option = |name: &str| options.iter().find(|setting| setting.key == name);
            Write {
                kind: kind.key.clone(),
                max: option("max")
                    .and_then(scalar)
                    .unwrap_or_else(|| "1".to_owned()),
                labels: option("labels").map(texts).unwrap_or_default(),
                draft: kind.key == "open-pr"
                    && option("draft").and_then(scalar).as_deref() != Some("false"),
                branch: if kind.key == "open-pr" {
                    option("branch")
                        .and_then(scalar)
                        .unwrap_or_else(|| DEFAULT_BRANCH.to_owned())
                } else {
                    String::new()
                },
                staged: option("staged").and_then(scalar).as_deref() == Some("true"),
            }
        })
        .collect()
}

fn limit_text(agent: &EffectiveAgent, name: &str) -> Option<String> {
    text_at(agent, &["limits", name])
        .map(str::to_owned)
        .or_else(|| setting_at(agent, &["limits", name]).and_then(scalar))
}

fn limits_line(agent: &EffectiveAgent) -> String {
    let get = |name: &str| {
        text_at(agent, &["limits", name])
            .map(str::to_owned)
            .or_else(|| setting_at(agent, &["limits", name]).and_then(scalar))
    };
    let mut parts = Vec::new();
    if let Some(timeout) = get("timeout") {
        parts.push(timeout);
    }
    if let Some(turns) = get("max-turns") {
        parts.push(if turns == "none" {
            "turns none".to_owned()
        } else {
            format!("{turns} turns")
        });
    }
    if let Some(budget) = get("budget") {
        parts.push(budget);
    }
    if let Some(cooldown) = get("cooldown") {
        parts.push(format!("cooldown {cooldown}"));
    }
    parts.join(" · ")
}

fn gates(agent: &EffectiveAgent) -> Vec<String> {
    let mut lines = Vec::new();
    for phase in ["before", "after"] {
        let Some(gate) = setting_at(agent, &["approval", phase]) else {
            continue;
        };
        let Value::Map(_) = &gate.value else {
            continue;
        };
        let wait = text_at(agent, &["approval", phase, "wait-for"]).unwrap_or("command");
        let approvers = setting_at(agent, &["approval", phase, "approvers"])
            .map(texts)
            .unwrap_or_default();
        let line = if phase == "before" {
            if approvers.is_empty() {
                "approval before".to_owned()
            } else {
                format!("approval before by {}", approvers.join(", "))
            }
        } else {
            format!("approval after: {}", wait_text(wait))
        };
        lines.push(line);
    }
    lines
}

fn wait_text(wait: &str) -> &str {
    match wait {
        "pr-merged" => "pull request merged",
        "pr-approval" => "pull request approved",
        "signal" => "a project tool signal",
        _ => "a `/fact approve` comment",
    }
}

/// The labels that an agent file names, each with the reason.
fn referenced_labels(agent: &EffectiveAgent) -> Vec<(String, String)> {
    let id = &agent.id;
    let mut found = Vec::new();
    for kind in ["open-pr", "add-labels"] {
        if let Some(setting) = setting_at(agent, &["outputs", kind, "labels"]) {
            let why = if kind == "open-pr" {
                format!("{id}: open-pr labels")
            } else {
                format!("{id}: add-labels allowlist")
            };
            for label in texts(setting) {
                found.push((label, why.clone()));
            }
        }
    }
    for phase in ["before", "after"] {
        let Some(setting) = setting_at(agent, &["hooks", phase]) else {
            continue;
        };
        let Value::Plain(Plain::List(items)) = &setting.value else {
            continue;
        };
        for item in items {
            let Plain::Map(pairs) = item else { continue };
            for (key, value) in pairs {
                if key == "add-label" || key == "remove-label" {
                    for label in plain_texts(value) {
                        found.push((label, format!("{id}: {key} hook")));
                    }
                }
            }
        }
    }
    for phase in ["before", "after"] {
        for (key, what) in [("approve-label", "approve"), ("reject-label", "reject")] {
            if let Some(setting) = setting_at(agent, &["approval", phase, "signal", key]) {
                for label in texts(setting) {
                    found.push((label, format!("{id}: approval signal ({what})")));
                }
            }
        }
    }
    found
}

fn setting_at<'a>(agent: &'a EffectiveAgent, path: &[&str]) -> Option<&'a Setting> {
    let (first, rest) = path.split_first()?;
    let mut current = agent.get(first)?;
    for key in rest {
        let Value::Map(inner) = &current.value else {
            return None;
        };
        current = inner.iter().find(|setting| setting.key == *key)?;
    }
    Some(current)
}

fn text_at<'a>(agent: &'a EffectiveAgent, path: &[&str]) -> Option<&'a str> {
    match &setting_at(agent, path)?.value {
        Value::Plain(Plain::Text(text)) => Some(text),
        _ => None,
    }
}

fn scalar(setting: &Setting) -> Option<String> {
    match &setting.value {
        Value::Plain(Plain::Text(text) | Plain::Number(text)) => Some(text.clone()),
        Value::Plain(Plain::Bool(flag)) => Some(flag.to_string()),
        _ => None,
    }
}

fn texts(setting: &Setting) -> Vec<String> {
    match &setting.value {
        Value::Plain(plain) => plain_texts(plain),
        Value::Map(_) => Vec::new(),
    }
}

fn plain_texts(plain: &Plain) -> Vec<String> {
    match plain {
        Plain::Text(text) => vec![text.clone()],
        Plain::List(items) => items
            .iter()
            .filter_map(|item| match item {
                Plain::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The text at a path of keys in `_factory.md`.
pub(crate) fn text_in(entries: &[Entry], path: &[&str]) -> Option<String> {
    let (first, rest) = path.split_first()?;
    let entry = entries.iter().find(|entry| entry.key.value == *first)?;
    match (&entry.value.value, rest.is_empty()) {
        (Node::Text(text), true) => Some(text.clone()),
        (Node::Map(inner), false) => text_in(inner, rest),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::layers::{SourceFile, resolve};

    use super::*;

    fn files(parts: &[(&str, &str)]) -> Vec<SourceFile> {
        parts
            .iter()
            .map(|(name, text)| SourceFile {
                path: format!(".fact/agents/{name}"),
                text: (*text).to_owned(),
            })
            .collect()
    }

    fn shape_of(parts: &[(&str, &str)]) -> FactoryShape {
        let resolved = resolve(&files(parts));
        resolved.shape.unwrap_or_else(|| {
            panic!(
                "no shape: {:?}",
                resolved
                    .report
                    .findings
                    .iter()
                    .map(|finding| finding.summary().to_owned())
                    .collect::<Vec<_>>()
            )
        })
    }

    const PLANNER: &str = "---\ndescription: Plan.\nprovider: claude-code-action\ntrigger: intake\ntools: [Read]\n---\nGo.\n";
    const CODER: &str = "---\ndescription: Code.\nprovider: claude-code-action\ntrigger: [planner.done, { on: reviewer.changes-requested, max-loops: 2 }]\noutputs:\n  open-pr: { max: 1, labels: [fact], draft: true }\napproval:\n  before: { wait-for: command, approvers: [\"@acme/maintainers\"] }\n---\nGo.\n";
    const REVIEWER: &str = "---\ndescription: Review.\nprovider: claude-code-action\ntrigger: coder.done\ntools: [Read]\noutputs:\n  review: { max: 1 }\n  add-labels: { max: 1, labels: [needs-tests] }\napproval:\n  after: { wait-for: pr-merged }\nhooks:\n  after:\n    - if: failed\n      add-label: needs-human\n---\nGo.\n";

    #[test]
    fn the_flow_is_one_line_with_gates_and_loops() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        assert_eq!(
            shape.flow,
            "intake → planner → ⏸ coder ⇄ reviewer (max 2) → ⏸ merge → done"
        );
    }

    #[test]
    fn agents_come_in_flow_order() {
        let shape = shape_of(&[
            ("reviewer.md", REVIEWER),
            ("coder.md", CODER),
            ("planner.md", PLANNER),
        ]);
        let ids: Vec<&str> = shape.agents.iter().map(|agent| agent.id.as_str()).collect();
        assert_eq!(ids, ["planner", "coder", "reviewer"]);
    }

    #[test]
    fn labels_follow_the_files() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        let names: Vec<&str> = shape
            .labels
            .iter()
            .map(|label| label.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "factory",
                "fact:stage:planner",
                "fact:stage:coder",
                "fact:stage:reviewer",
                "fact:stage:queued",
                "fact:running",
                "fact:waiting",
                "fact:failed",
                "fact:done",
                "fact:paused",
                "fact",
                "needs-tests",
                "needs-human",
            ]
        );
        let needs_tests = shape
            .labels
            .iter()
            .find(|label| label.name == "needs-tests")
            .map(|label| label.why.clone());
        assert_eq!(
            needs_tests,
            Some(vec!["reviewer: add-labels allowlist".to_owned()])
        );
    }

    #[test]
    fn the_factory_file_sets_the_intake_label_and_the_prefix() {
        let factory = "---\nversion: 1\nname: acme\nproject-tool:\n  intake: { label: ship-it }\n  labels: { prefix: 'f:' }\n---\nShared.\n";
        let shape = shape_of(&[
            ("_factory.md", factory),
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        assert_eq!(shape.intake_label, "ship-it");
        assert_eq!(shape.name.as_deref(), Some("acme"));
        assert!(
            shape
                .labels
                .iter()
                .any(|label| label.name == "f:stage:coder")
        );
        assert!(shape.labels.iter().any(|label| label.name == "f:done"));
    }

    #[test]
    fn the_project_field_marker_has_no_stage_labels() {
        let factory = "---\nversion: 1\nname: acme\nproject-tool:\n  stage-marker: project-field\n  project: { owner: acme, number: 7 }\n---\nShared.\n";
        let shape = shape_of(&[("_factory.md", factory), ("planner.md", PLANNER)]);
        assert!(
            shape
                .labels
                .iter()
                .all(|label| !matches!(label.role, LabelRole::Stage(_) | LabelRole::Queued))
        );
    }

    #[test]
    fn a_label_two_places_name_is_one_label_with_both_reasons() {
        let reviewer = REVIEWER.replace("needs-human", "fact");
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", &reviewer),
        ]);
        let fact: Vec<&LabelWant> = shape
            .labels
            .iter()
            .filter(|label| label.name == "fact")
            .collect();
        assert_eq!(fact.len(), 1);
        assert_eq!(fact.first().map(|label| label.why.len()), Some(2));
    }

    #[test]
    fn the_cooldown_is_in_seconds_with_a_default_and_a_none() {
        let with = |cooldown: &str| {
            let coder = CODER.replacen(
                "provider:",
                &format!("limits: {{ cooldown: {cooldown} }}\nprovider:"),
                1,
            );
            shape_of(&[
                ("planner.md", PLANNER),
                ("coder.md", &coder),
                ("reviewer.md", REVIEWER),
            ])
            .agent("coder")
            .map(|agent| agent.cooldown_seconds)
        };
        assert_eq!(with("5m"), Some(300));
        assert_eq!(with("none"), Some(0));
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        assert_eq!(shape.agent("coder").map(|a| a.cooldown_seconds), Some(60));
    }

    #[test]
    fn writes_limits_and_gates_summarize_the_authority() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        let coder = shape.agent("coder").expect("coder");
        assert_eq!(coder.limits, "30m · 50 turns · 5usd · cooldown 1m");
        assert_eq!(
            coder.gates,
            ["approval before by @acme/maintainers".to_owned()]
        );
        let write = coder.writes.first().expect("a write");
        assert_eq!(write.kind, "open-pr");
        assert!(write.draft);
        assert_eq!(write.labels, ["fact"]);
        assert_eq!(
            coder.permissions().into_iter().collect::<Vec<_>>(),
            ["contents:write", "pull_requests:write"]
        );
        let reviewer = shape.agent("reviewer").expect("reviewer");
        assert_eq!(
            reviewer.gates,
            ["approval after: pull request merged".to_owned()]
        );
    }

    #[test]
    fn gates_carry_what_the_signal_job_decides_with() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        let before = shape
            .agent("coder")
            .and_then(|a| a.gate_before.clone())
            .expect("gate");
        assert_eq!(
            (
                before.wait_for.as_str(),
                before.min_role.as_str(),
                before.approvers.as_slice()
            ),
            (
                "command",
                "write",
                ["@acme/maintainers".to_owned()].as_slice()
            )
        );
        assert_eq!(
            (before.approve_label.as_str(), before.reject_label.as_str()),
            ("approved", "rejected")
        );
        let after = shape
            .agent("reviewer")
            .and_then(|a| a.gate_after.clone())
            .expect("gate");
        assert_eq!(after.wait_for, "pr-merged");
        assert!(
            shape
                .agent("planner")
                .is_some_and(|a| a.gate_before.is_none() && a.gate_after.is_none())
        );
    }

    #[test]
    fn a_trigger_on_changes_requested_is_a_route() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        assert!(
            shape
                .agent("reviewer")
                .is_some_and(|a| a.on_changes_requested && !a.on_rejected)
        );
        assert!(
            shape
                .agent("coder")
                .is_some_and(|a| !a.on_changes_requested)
        );
    }

    #[test]
    fn factory_limits_default_to_five_tasks_in_flight() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        assert_eq!(shape.max_items_in_flight, Some(5));
    }

    #[test]
    fn factory_limits_default_to_ten_runs_per_item() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        assert_eq!(shape.max_runs_per_item, Some(10));
    }

    #[test]
    fn factory_day_limits_default_to_fifty_runs_and_no_budget() {
        let shape = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        assert_eq!(shape.max_runs_per_day, Some(50));
        assert_eq!(shape.budget_per_day, None);
    }

    #[test]
    fn the_factory_file_sets_the_day_limits() {
        let factory = "---\nversion: 1\nname: acme\nlimits:\n  max-runs-per-day: 8\n  budget-per-day: 12usd\n---\nShared.\n";
        let shape = shape_of(&[("_factory.md", factory), ("planner.md", PLANNER)]);
        assert_eq!(shape.max_runs_per_day, Some(8));
        assert_eq!(shape.budget_per_day, Some(Amount::from_cents(1200)));
    }

    #[test]
    fn authority_changes_name_the_key_and_both_values() {
        let before = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        let coder = CODER.replace("approval:", "limits: { budget: 12usd }\napproval:");
        let reviewer = REVIEWER.replace("[needs-tests]", "[needs-tests, flaky]");
        let after = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", &coder),
            ("reviewer.md", &reviewer),
        ]);
        let changes = authority_changes(&before, &after);
        let summary: Vec<String> = changes
            .iter()
            .map(|change| {
                format!(
                    "{} {} {:?} -> {:?}",
                    change.agent, change.key, change.before, change.after
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                "coder limits.budget Some(\"5usd\") -> Some(\"12usd\")",
                "reviewer outputs.add-labels.labels Some(\"[needs-tests]\") -> Some(\"[needs-tests, flaky]\")",
            ]
        );
        assert!(changes.first().is_some_and(|change| change.at.is_some()));
    }

    #[test]
    fn no_change_means_no_authority_changes() {
        let parts = [
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ];
        let first = shape_of(&parts);
        let second = shape_of(&parts);
        assert_eq!(authority_changes(&first, &second).len(), 0);
    }

    #[test]
    fn a_new_agent_adds_all_of_its_keys() {
        let before = shape_of(&[("planner.md", PLANNER)]);
        let after = shape_of(&[
            ("planner.md", PLANNER),
            ("coder.md", CODER),
            ("reviewer.md", REVIEWER),
        ]);
        let changes = authority_changes(&before, &after);
        assert!(changes.iter().all(|change| change.before.is_none()));
        assert!(changes.iter().any(|change| change.agent == "coder"));
    }

    fn permissions_of(parts: &[(&str, &str)]) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        for (scope, level) in &shape_of(parts).app_permissions {
            let _ = writeln!(text, "{scope}: {level}");
        }
        text
    }

    const SOLO: &str = "---\ndescription: Answer.\nprovider: claude-code-action\ntrigger: intake\ntools: [Read]\noutputs:\n  comment: { max: 1 }\n---\nGo.\n";

    #[test]
    fn a_factory_that_only_comments_gets_no_pull_request_and_no_project_permission() {
        insta::assert_snapshot!(
            "app_permissions_comment_only",
            permissions_of(&[("solo.md", SOLO)])
        );
    }

    #[test]
    fn a_factory_that_opens_and_reviews_pull_requests_gets_the_pull_request_permissions() {
        insta::assert_snapshot!(
            "app_permissions_pull_requests",
            permissions_of(&[
                ("planner.md", PLANNER),
                ("coder.md", CODER),
                ("reviewer.md", REVIEWER),
            ])
        );
    }

    fn hooked(hooks: &str) -> AgentShape {
        let text = format!(
            "---\ndescription: Gate.\nprovider: claude-code-action\ntrigger: intake\ntools: [Read]\n{hooks}---\nGo.\n"
        );
        shape_of(&[("gate.md", &text)])
            .agents
            .into_iter()
            .next()
            .expect("one agent")
    }

    #[test]
    fn the_hooks_that_read_pull_requests_and_statuses_ask_for_those_permissions() {
        let linked = hooked("hooks:\n  before:\n    - check: linked-task\n");
        assert!(
            linked.prepare.contains("pull_requests:read"),
            "{:?}",
            linked.prepare
        );
        assert!(!linked.prepare.contains("statuses:read"));

        let green = hooked("hooks:\n  before:\n    - check: ci-green\n");
        for scope in ["pull_requests:read", "checks:read", "statuses:read"] {
            assert!(
                green.prepare.contains(scope),
                "{scope}: {:?}",
                green.prepare
            );
        }

        let after = hooked("hooks:\n  after:\n    - check: ci-green\n");
        assert!(after.finish.contains("statuses:read"), "{:?}", after.finish);
        assert!(!after.prepare.contains("statuses:read"));

        let criteria = hooked("hooks:\n  before:\n    - check: acceptance-criteria\n");
        assert!(!criteria.prepare.contains("pull_requests:read"));
    }

    #[test]
    fn hook_variables_are_collected_by_phase_apart_from_secrets() {
        let agent = hooked(
            "hooks:\n  before:\n    - run: ./pre.sh\n      env:\n        URL: { variable: PRE_URL }\n        KEY: { secret: PRE_KEY }\n  after:\n    - run: ./post.sh\n      env:\n        URL: { variable: POST_URL }\n",
        );
        assert_eq!(agent.prepare_variables, vec!["PRE_URL".to_owned()]);
        assert_eq!(agent.prepare_secrets, vec!["PRE_KEY".to_owned()]);
        assert_eq!(agent.finish_variables, vec!["POST_URL".to_owned()]);
        assert_eq!(agent.finish_secrets.len(), 0);
    }

    #[test]
    fn the_claude_provider_needs_actions_write_to_read_and_cancel_runs() {
        let text = permissions_of(&[("solo.md", SOLO)]);
        assert!(text.contains("actions: write"), "{text}");
    }

    #[test]
    fn a_set_status_hook_or_a_projects_field_needs_the_project_permission() {
        let hooked = SOLO.replace(
            "---\nGo.",
            "hooks:\n  after:\n    - set-status: Done\n---\nGo.",
        );
        insta::assert_snapshot!(
            "app_permissions_set_status",
            permissions_of(&[("solo.md", &hooked)])
        );
        let factory = "---\nversion: 1\nname: acme\nproject-tool:\n  stage-marker: project-field\n---\nShared.\n";
        insta::assert_snapshot!(
            "app_permissions_project_field",
            permissions_of(&[("_factory.md", factory), ("solo.md", SOLO)])
        );
    }

    #[test]
    fn ci_logs_and_the_ci_green_check_need_read_access_to_actions_and_checks() {
        let reads = SOLO.replace(
            "outputs:",
            "context: [ci-logs]\nhooks:\n  after:\n    - check: ci-green\noutputs:",
        );
        insta::assert_snapshot!("app_permissions_ci", permissions_of(&[("solo.md", &reads)]));
    }

    #[test]
    fn forwarding_signals_needs_write_access_to_actions() {
        let factory = "---\nversion: 1\nname: acme\nrepository:\n  repos: [acme/web, acme/api]\nevents:\n  forward: true\n---\nShared.\n";
        insta::assert_snapshot!(
            "app_permissions_forwarding",
            permissions_of(&[("_factory.md", factory), ("solo.md", SOLO)])
        );
    }

    #[test]
    fn forwarding_is_on_by_default_in_a_factory_repository_and_never_in_the_default_layout() {
        let layout = |repository: &str, events: &str| {
            let factory =
                format!("---\nversion: 1\nname: acme\n{repository}{events}---\nShared.\n");
            shape_of(&[("_factory.md", &factory), ("solo.md", SOLO)])
        };
        let repos = "repository:\n  repos: [acme/web, acme/api]\n";
        assert!(layout(repos, "").forwards);
        assert!(layout(repos, "events:\n  forward: true\n").forwards);
        assert!(!layout(repos, "events:\n  forward: false\n").forwards);
        assert!(!layout("", "").forwards);
        assert!(!layout("", "events:\n  forward: true\n").forwards);
        assert_eq!(
            layout(repos, "events:\n  forward: false\n").app_permissions,
            layout("", "").app_permissions
        );
    }

    #[test]
    fn a_task_target_label_exists_only_with_more_than_one_target() {
        let labels = |repos: &str| {
            let factory = format!(
                "---\nversion: 1\nname: acme\nrepository:\n  repos: {repos}\n---\nShared.\n"
            );
            shape_of(&[("_factory.md", &factory), ("solo.md", SOLO)])
                .labels
                .into_iter()
                .filter(|label| matches!(label.role, LabelRole::Target(_)))
                .map(|label| label.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels("[acme/web, acme/api]"),
            ["fact:repo:web", "fact:repo:api"]
        );
        assert_eq!(labels("[acme/web]"), [] as [String; 0]);
    }

    #[test]
    fn the_identity_defaults_to_liatrio_broker_mode() {
        let factory = "---\nversion: 1\nname: acme-web\n---\nShared.\n";
        let identity = shape_of(&[("_factory.md", factory), ("solo.md", SOLO)]).identity;
        assert_eq!(identity.kind, crate::identity::IdentityKind::Liatrio);
        assert_eq!(identity.app, "fact");
        assert_eq!(identity.broker_url, "https://broker.fact.liatr.io");
        assert_eq!(identity.audience, "https://broker.fact.liatr.io");
        assert_eq!(identity.environment, "fact-agents");
        assert!(identity.uses_broker());
    }

    #[test]
    fn broker_identity_accepts_custom_url_audience_app_and_environment() {
        let factory = "---\nversion: 1\nname: acme\nidentities:\n  github:\n    mode: liatrio\n    app: acme-fact\n    broker-url: https://broker.acme.internal\n    audience: https://aud.acme.internal\n    environment: acme-agents\n---\nShared.\n";
        let identity = shape_of(&[("_factory.md", factory), ("solo.md", SOLO)]).identity;
        assert_eq!(identity.kind, crate::identity::IdentityKind::Liatrio);
        assert_eq!(identity.app, "acme-fact");
        assert_eq!(identity.broker_url, "https://broker.acme.internal");
        assert_eq!(identity.audience, "https://aud.acme.internal");
        assert_eq!(identity.environment, "acme-agents");
    }
}
