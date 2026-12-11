//! The JSON Schemas of agent-file and `_factory.md` frontmatter (`docs/specs/0002-agent-files.md`,
//! "Schema generation").
//!
//! The types below describe the frontmatter. `schemars` generates the schemas from them, and
//! `fact schema` prints them. Every object type denies unknown keys, so the schemas carry
//! `additionalProperties: false`, with a `patternProperties` entry for the `x-` keys that fact
//! ignores. A `null` is accepted where fact lets `null` remove an inherited value.
//!
//! The schemas check what `fact validate` checks in its shape layer. A key whose shape a later
//! slice validates (`approval`, `hooks`, `mcp-servers`, `adapter`, and the `_factory.md` sections
//! `project-tool`, `repository`, `events`, `identities`, and `security`) is an open object
//! until then. Rules that need more than one value, such as the graph rules, are not in a
//! schema.

use std::collections::BTreeMap;

use schemars::generate::SchemaSettings;
use schemars::transform::{Transform, transform_subschemas};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde_json::{Map, Value};

use crate::capability::PROVIDERS;
use crate::trigger::EVENTS;

/// Which schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The frontmatter of an agent file.
    Agent,
    /// The frontmatter of `_factory.md`.
    Factory,
}

impl Kind {
    /// Both kinds, in the order that `fact schema --out` writes them.
    pub const ALL: [Self; 2] = [Self::Agent, Self::Factory];

    /// The file name of the schema, for example `agent.json`.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Agent => "agent.json",
            Self::Factory => "factory.json",
        }
    }
}

/// The schema of `kind`, as a JSON value.
#[must_use]
pub fn schema(kind: Kind) -> Value {
    match kind {
        Kind::Agent => generate::<AgentFrontmatter>(),
        Kind::Factory => generate::<FactoryFrontmatter>(),
    }
}

/// The schema of `kind`, as the text that `fact schema` prints and `schema/v1/` stores: pretty
/// JSON with a final newline.
#[must_use]
pub fn render(kind: Kind) -> String {
    let mut text = serde_json::to_string_pretty(&schema(kind)).unwrap_or_default();
    text.push('\n');
    text
}

fn generate<T: JsonSchema>() -> Value {
    SchemaSettings::draft2020_12()
        .with_transform(ExtensionKeys)
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value()
}

/// Adds the `x-` keys that fact ignores to every object type that denies unknown keys.
#[derive(Debug, Clone, Copy)]
struct ExtensionKeys;

impl Transform for ExtensionKeys {
    fn transform(&mut self, schema: &mut Schema) {
        transform_subschemas(self, schema);
        let Some(object) = schema.as_object_mut() else {
            return;
        };
        if object.get("additionalProperties") == Some(&Value::Bool(false)) {
            let mut extension = Map::new();
            extension.insert("^x-".to_owned(), Value::Bool(true));
            object.insert("patternProperties".to_owned(), Value::Object(extension));
        }
    }
}

const ID_PATTERN: &str = "^[a-z][a-z0-9-]{0,23}$";
/// `owner/name`: letters, digits, `_`, `.`, and `-` on both sides.
const REPO_PATTERN: &str = r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$";
const MAX_REPOS: usize = crate::targets::MAX_REPOS;

const NAME_PATTERN: &str = "^[a-z][a-z0-9-]{0,31}$";
const DURATION_PATTERN: &str = r"^(\d+(s|m|h|d)|none)$";
const AMOUNT_PATTERN: &str = r"^(\d+(\.\d{1,2})?usd|none)$";
const OUTCOME_PATTERN: &str = "(done|failed|needs-info|changes-requested|rejected)";
const BUILT_IN_COMMANDS: [&str; 6] = [
    "/fact approve",
    "/fact reject",
    "/fact retry",
    "/fact pause",
    "/fact resume",
    "/fact cancel",
];

fn agent_id(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"], "pattern": ID_PATTERN })
}

fn factory_name(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "pattern": NAME_PATTERN })
}

fn one_line_description(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "minLength": 1, "maxLength": 120, "pattern": r"^[^\n]*\n?$" })
}

fn intent_text(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"], "maxLength": 500 })
}

fn provider(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"], "enum": providers() })
}

fn providers() -> Vec<Value> {
    let mut values: Vec<Value> = PROVIDERS.iter().map(|p| Value::from(*p)).collect();
    values.push(Value::Null);
    values
}

fn tools(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "anyOf": [
            { "type": "string" },
            { "type": "array", "items": { "type": "string" } },
            { "type": "null" }
        ]
    })
}

fn duration(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"], "pattern": DURATION_PATTERN })
}

fn amount(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"], "pattern": AMOUNT_PATTERN })
}

fn count(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["integer", "null"], "minimum": 0 })
}

fn writes_per_run(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["integer", "null"], "minimum": 1, "maximum": 10 })
}

fn one_pull_request(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["integer", "null"], "minimum": 1, "maximum": 1 })
}

fn branch_template(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"], "pattern": "^fact/" })
}

fn labels_allowlist(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "array", "items": { "type": "string" }, "minItems": 1 })
}

fn open_object(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["object", "null"] })
}

fn repository_object(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["object", "null"],
        "properties": {
            "repo": { "type": "string", "pattern": REPO_PATTERN },
            "repos": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_REPOS,
                "uniqueItems": true,
                "items": { "type": "string", "pattern": REPO_PATTERN }
            }
        },
        "not": { "required": ["repo", "repos"] }
    })
}

fn open_list(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["array", "null"] })
}

fn factory_limits(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<FactoryLimits>()
}

fn factory_defaults(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<Defaults>()
}

fn profiles(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = json_schema!({ "type": "object" });
    if let Some(object) = schema.as_object_mut() {
        object.insert(
            "additionalProperties".to_owned(),
            generator.subschema_for::<Profile>().to_value(),
        );
    }
    schema
}

fn trigger(_: &mut SchemaGenerator) -> Schema {
    let edge = format!(r"^[a-z][a-z0-9-]{{0,23}}\.{OUTCOME_PATTERN}$");
    let one = json_schema!({
        "anyOf": [
            { "const": "intake" },
            { "type": "string", "pattern": edge },
            {
                "type": "object",
                "properties": {
                    "on": { "type": "string", "pattern": edge },
                    "max-loops": { "type": "integer", "minimum": 1 }
                },
                "required": ["on"],
                "additionalProperties": false,
                "patternProperties": { "^x-": true }
            },
            {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "pattern": "^/fact [a-z][a-z0-9-]*$",
                        "not": { "enum": BUILT_IN_COMMANDS }
                    }
                },
                "required": ["command"],
                "additionalProperties": false,
                "patternProperties": { "^x-": true }
            },
            {
                "type": "object",
                "properties": { "event": { "enum": EVENTS } },
                "required": ["event"],
                "additionalProperties": false,
                "patternProperties": { "^x-": true }
            },
            {
                "type": "object",
                "properties": {
                    "schedule": { "type": "string", "pattern": r"^\S+( \S+){4}$" }
                },
                "required": ["schedule"],
                "additionalProperties": false,
                "patternProperties": { "^x-": true }
            }
        ]
    });
    json_schema!({
        "description": "What starts this stage: `intake`, `<id>.<outcome>`, or a map with `on`, `command`, `event`, or `schedule`. A list means any of these.",
        "anyOf": [
            one,
            { "type": "array", "minItems": 1, "items": one }
        ]
    })
}

/// Frontmatter of an agent file under `.fact/agents/`.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[schemars(title = "fact agent file frontmatter")]
pub struct AgentFrontmatter {
    /// Optional. If present, it must equal the file name without `.md`.
    #[schemars(schema_with = "agent_id")]
    #[serde(default)]
    pub name: Option<String>,
    /// What the agent does, in one line of at most 120 characters.
    #[schemars(schema_with = "one_line_description")]
    pub description: String,
    /// Why the agent exists and what a good result looks like, in at most 500 characters.
    #[schemars(schema_with = "intent_text")]
    #[serde(default)]
    pub intent: Option<String>,
    /// Vendor model id, passed through. `inherit` means "use the profile or default".
    pub model: Option<String>,
    /// Tool allowlist, as a list or a comma-separated string, for adapters that can restrict tools.
    #[schemars(schema_with = "tools")]
    #[serde(default)]
    pub tools: Option<Value>,
    /// A profile from `_factory.md`. Its keys apply before this file's keys.
    pub profile: Option<String>,
    /// The agent adapter.
    #[schemars(schema_with = "provider")]
    #[serde(default)]
    pub provider: Option<String>,
    /// Credential references for the adapter. Never values.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub auth: Option<BTreeMap<String, Value>>,
    /// What starts this stage.
    #[schemars(schema_with = "trigger")]
    pub trigger: Value,
    /// What the prompt may read beyond the task facts: `handoffs`, `task`, `pr-diff`,
    /// `ci-logs`, or `files: [glob]`.
    #[schemars(schema_with = "open_list")]
    #[serde(default)]
    pub context: Option<Vec<Value>>,
    /// The writes this agent may cause. Missing means none. Not inheritable.
    pub outputs: Option<Outputs>,
    /// Per-run limits: `timeout`, `max-turns`, `budget`, `cooldown`.
    pub limits: Option<AgentLimits>,
    /// Human gates around the stage.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub approval: Option<BTreeMap<String, Value>>,
    /// Deterministic actions before and after the agent.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub hooks: Option<BTreeMap<String, Value>>,
    /// MCP servers, with secret references in headers or env.
    #[schemars(schema_with = "open_list")]
    #[serde(default)]
    pub mcp_servers: Option<Vec<Value>>,
    /// Settings that only the agent's adapter understands.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub adapter: Option<BTreeMap<String, Value>>,
}

/// The writes an agent may cause, by kind.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Outputs {
    /// Comments on the task.
    pub comment: Option<CommentOptions>,
    /// A pull request from an `fact/` branch.
    pub open_pr: Option<OpenPrOptions>,
    /// A review on the task's pull request.
    pub review: Option<ReviewOptions>,
    /// Labels on the task, from an allowlist.
    pub add_labels: Option<AddLabelsOptions>,
}

/// Options of the `comment` output.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CommentOptions {
    /// Most writes of this kind per run, from 1 to 10.
    #[schemars(schema_with = "writes_per_run")]
    #[serde(default)]
    pub max: Option<u64>,
    /// Preview only: record the proposed write, but do not apply it.
    pub staged: Option<bool>,
}

/// Options of the `review` output.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ReviewOptions {
    /// Most writes of this kind per run, from 1 to 10.
    #[schemars(schema_with = "writes_per_run")]
    #[serde(default)]
    pub max: Option<u64>,
    /// Preview only: record the proposed write, but do not apply it.
    pub staged: Option<bool>,
}

/// Options of the `open-pr` output.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct OpenPrOptions {
    /// Pull requests per run. fact opens one in v1.
    #[schemars(schema_with = "one_pull_request")]
    #[serde(default)]
    pub max: Option<u64>,
    /// Labels that fact adds to the pull request.
    pub labels: Option<Vec<String>>,
    /// Open the pull request as a draft. Defaults to `true`.
    pub draft: Option<bool>,
    /// Branch name template. It must start with `fact/`.
    #[schemars(schema_with = "branch_template")]
    #[serde(default)]
    pub branch: Option<String>,
    /// Preview only: record the proposed write, but do not apply it.
    pub staged: Option<bool>,
}

/// Options of the `add-labels` output.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AddLabelsOptions {
    /// Most writes of this kind per run, from 1 to 10.
    #[schemars(schema_with = "writes_per_run")]
    #[serde(default)]
    pub max: Option<u64>,
    /// The only labels the agent may choose.
    #[schemars(schema_with = "labels_allowlist")]
    pub labels: Vec<String>,
    /// Preview only: record the proposed write, but do not apply it.
    pub staged: Option<bool>,
}

/// Per-run limits of one agent. A duration or an amount can be `none`, which lint flags.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AgentLimits {
    /// Wall-clock time for the agent phase, for example `30m`.
    #[schemars(schema_with = "duration")]
    #[serde(default)]
    pub timeout: Option<String>,
    /// Most agent turns in one run.
    #[schemars(schema_with = "count")]
    #[serde(default)]
    pub max_turns: Option<u64>,
    /// Most spend for one run, for example `5usd`.
    #[schemars(schema_with = "amount")]
    #[serde(default)]
    pub budget: Option<String>,
    /// Least time between two runs of this agent on the same task, for example `1m`.
    #[schemars(schema_with = "duration")]
    #[serde(default)]
    pub cooldown: Option<String>,
}

/// Frontmatter of `_factory.md`.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
#[schemars(title = "fact factory frontmatter")]
pub struct FactoryFrontmatter {
    /// The format version. This fact reads `1`.
    #[schemars(range(min = 1, max = 1))]
    pub version: u64,
    /// The factory name: lowercase letters, digits, and `-`, at most 32 characters.
    #[schemars(schema_with = "factory_name")]
    #[serde(default)]
    pub name: Option<String>,
    /// The project tool adapter and its settings.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub project_tool: Option<BTreeMap<String, Value>>,
    /// The code host adapter and its settings.
    #[schemars(schema_with = "repository_object")]
    #[serde(default)]
    pub repository: Option<BTreeMap<String, Value>>,
    /// The event source adapter and its settings.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub events: Option<BTreeMap<String, Value>>,
    /// The identities fact acts as.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub identities: Option<BTreeMap<String, Value>>,
    /// Factory-wide limits.
    #[schemars(schema_with = "factory_limits")]
    #[serde(default)]
    pub limits: Option<FactoryLimits>,
    /// Agent settings that every agent file inherits.
    #[schemars(schema_with = "factory_defaults")]
    #[serde(default)]
    pub defaults: Option<Defaults>,
    /// Named sets of agent settings that an agent file selects with `profile`.
    #[schemars(schema_with = "profiles")]
    #[serde(default)]
    pub profiles: Option<BTreeMap<String, Profile>>,
    /// Security lint settings and risk acceptances.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub security: Option<BTreeMap<String, Value>>,
}

/// Limits across all stages and tasks.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct FactoryLimits {
    /// Most tasks in the factory at once.
    #[schemars(schema_with = "count")]
    #[serde(default)]
    pub max_items_in_flight: Option<u64>,
    /// Most runs for one task.
    #[schemars(schema_with = "count")]
    #[serde(default)]
    pub max_runs_per_item: Option<u64>,
    /// Most runs in one day.
    #[schemars(schema_with = "count")]
    #[serde(default)]
    pub max_runs_per_day: Option<u64>,
    /// Most spend in one day, for example `50usd`.
    #[schemars(schema_with = "amount")]
    #[serde(default)]
    pub budget_per_day: Option<String>,
}

/// Agent settings that every agent file inherits. `outputs` and the keys that belong to one
/// agent (`name`, `description`, `intent`, `trigger`) are not allowed here.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Defaults {
    /// The profile that agent files use when they name none.
    pub profile: Option<String>,
    /// Vendor model id, passed through.
    pub model: Option<String>,
    /// Tool allowlist.
    #[schemars(schema_with = "tools")]
    #[serde(default)]
    pub tools: Option<Value>,
    /// The agent adapter.
    #[schemars(schema_with = "provider")]
    #[serde(default)]
    pub provider: Option<String>,
    /// Credential references for the adapter. Never values.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub auth: Option<BTreeMap<String, Value>>,
    /// What the prompt may read beyond the task facts.
    #[schemars(schema_with = "open_list")]
    #[serde(default)]
    pub context: Option<Vec<Value>>,
    /// Per-run limits.
    pub limits: Option<AgentLimits>,
    /// Human gates around the stage.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub approval: Option<BTreeMap<String, Value>>,
    /// Deterministic actions before and after the agent.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub hooks: Option<BTreeMap<String, Value>>,
    /// MCP servers.
    #[schemars(schema_with = "open_list")]
    #[serde(default)]
    pub mcp_servers: Option<Vec<Value>>,
    /// Settings that only the agent's adapter understands.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub adapter: Option<BTreeMap<String, Value>>,
}

/// A named set of agent settings. A profile cannot select another profile.
#[derive(Debug, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Profile {
    /// Vendor model id, passed through.
    pub model: Option<String>,
    /// Tool allowlist.
    #[schemars(schema_with = "tools")]
    #[serde(default)]
    pub tools: Option<Value>,
    /// The agent adapter.
    #[schemars(schema_with = "provider")]
    #[serde(default)]
    pub provider: Option<String>,
    /// Credential references for the adapter. Never values.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub auth: Option<BTreeMap<String, Value>>,
    /// What the prompt may read beyond the task facts.
    #[schemars(schema_with = "open_list")]
    #[serde(default)]
    pub context: Option<Vec<Value>>,
    /// Per-run limits.
    pub limits: Option<AgentLimits>,
    /// Human gates around the stage.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub approval: Option<BTreeMap<String, Value>>,
    /// Deterministic actions before and after the agent.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub hooks: Option<BTreeMap<String, Value>>,
    /// MCP servers.
    #[schemars(schema_with = "open_list")]
    #[serde(default)]
    pub mcp_servers: Option<Vec<Value>>,
    /// Settings that only the agent's adapter understands.
    #[schemars(schema_with = "open_object")]
    #[serde(default)]
    pub adapter: Option<BTreeMap<String, Value>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_is_draft_2020_12_and_denies_unknown_keys() {
        for kind in Kind::ALL {
            let value = schema(kind);
            assert_eq!(
                value["$schema"],
                "https://json-schema.org/draft/2020-12/schema"
            );
            assert_eq!(value["additionalProperties"], false, "{kind:?}");
            assert_eq!(value["patternProperties"]["^x-"], true, "{kind:?}");
        }
    }

    #[test]
    fn rendering_ends_with_one_newline() {
        for kind in Kind::ALL {
            let text = render(kind);
            assert!(text.ends_with("}\n"), "{kind:?}");
            assert!(!text.ends_with("\n\n"), "{kind:?}");
        }
    }

    #[test]
    fn the_providers_and_events_come_from_the_validator() {
        let agent = schema(Kind::Agent).to_string();
        for provider in PROVIDERS {
            assert!(agent.contains(provider), "{provider}");
        }
        for event in EVENTS {
            assert!(agent.contains(event), "{event}");
        }
    }
}
