//! The JSON Schema of a policy file, `schema/v1/policy.json`. It is generated from these
//! types and checked in as a golden file. The parser in `parse.rs` is the authority, because it
//! points each problem at a line; the schema is for editors and for other tools.

use schemars::JsonSchema;
use serde::Deserialize;

/// The frontmatter of an org policy file.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "fact org policy", extend("$comment" = "Generated from the policy types. Do not edit by hand."))]
pub struct PolicyDocument {
    /// The policy format major version.
    #[schemars(extend("const" = 1))]
    pub version: u8,
    /// The policy name, shown in every finding.
    #[schemars(extend("pattern" = "^[a-z][a-z0-9-]{0,31}$"))]
    pub name: String,
    /// A Cargo-style version requirement for `fact`, for example `>=0.1.0, <0.3.0`.
    #[serde(default, rename = "fact-version")]
    pub fact_version: Option<String>,
    /// Which factories the policy covers. Omitted: every factory under the policy's owner.
    #[serde(default, rename = "applies-to")]
    pub applies_to: Option<AppliesToDocument>,
    /// The rules.
    #[serde(default)]
    pub rules: Vec<RuleDocument>,
    /// Exceptions to rules, approved by the platform team.
    #[serde(default)]
    pub waivers: Vec<WaiverDocument>,
}

/// Which factories a policy covers.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppliesToDocument {
    /// `owner/name` patterns for the repository that holds the factory and its targets.
    #[serde(default)]
    pub repos: Option<Vec<String>>,
    /// `owner/name` patterns that are not covered.
    #[serde(default)]
    pub exclude: Option<Vec<String>>,
    /// A selector on repository custom properties. The code host adapter evaluates it.
    #[serde(default, rename = "custom-properties")]
    pub custom_properties: Option<std::collections::BTreeMap<String, PropertyValues>>,
}

/// One value or a list of values of a custom property.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PropertyValues {
    /// One value.
    One(String),
    /// Any of these values.
    Many(Vec<String>),
}

/// The fields that a rule may test.
#[derive(Debug, Deserialize, JsonSchema)]
pub enum FieldName {
    /// The agent's provider.
    #[serde(rename = "agent.provider")]
    AgentProvider,
    /// The agent's model.
    #[serde(rename = "agent.model")]
    AgentModel,
    /// The budget of one run.
    #[serde(rename = "agent.limits.budget")]
    AgentBudget,
    /// The factory's budget for one day.
    #[serde(rename = "factory.limits.budget-per-day")]
    FactoryBudgetPerDay,
    /// Whether every pull request needs a person's approval before the task is done.
    #[serde(rename = "graph.approval-after-open-pr")]
    GraphApprovalAfterOpenPr,
}

/// Whether a violation is an error.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// A violation is an error.
    Enforce,
    /// A violation is a warning.
    Warn,
}

/// What `equals` compares with.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Scalar {
    /// `true` or `false`.
    Bool(bool),
    /// Text, or an amount such as `10usd`.
    Text(String),
}

/// One rule: a field, and exactly one operator.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("oneOf" = [
    {"required": ["equals"]},
    {"required": ["in"]},
    {"required": ["not-in"]},
    {"required": ["at-most"]},
    {"required": ["at-least"]},
    {"required": ["required"]},
]))]
pub struct RuleDocument {
    /// The unique id that waivers and findings use.
    #[schemars(extend("pattern" = "^[a-z][a-z0-9-]{0,31}$"))]
    pub id: String,
    /// The field to test.
    pub field: FieldName,
    /// The value equals this.
    #[serde(default)]
    pub equals: Option<Scalar>,
    /// The value is one of these.
    #[serde(default, rename = "in")]
    pub in_list: Option<Vec<String>>,
    /// The value is none of these.
    #[serde(default, rename = "not-in")]
    pub not_in: Option<Vec<String>>,
    /// The amount is at most this. `none` fails.
    #[serde(default, rename = "at-most")]
    #[schemars(extend("pattern" = "^\\d+(\\.\\d{1,2})?usd$"))]
    pub at_most: Option<String>,
    /// The amount is at least this.
    #[serde(default, rename = "at-least")]
    #[schemars(extend("pattern" = "^\\d+(\\.\\d{1,2})?usd$"))]
    pub at_least: Option<String>,
    /// The field must be set.
    #[serde(default)]
    #[schemars(extend("const" = true))]
    pub required: Option<bool>,
    /// `warn` reports a violation without failing.
    #[serde(default)]
    pub mode: Option<Mode>,
    /// A warning before this date, an error from it.
    #[serde(default, rename = "enforce-from")]
    #[schemars(extend("format" = "date"))]
    pub enforce_from: Option<String>,
}

/// An exception to one rule for one repository.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WaiverDocument {
    /// The id of the rule to waive.
    pub rule: String,
    /// The repository that holds the factory, as `owner/name`. No patterns.
    pub repo: String,
    /// One agent file. Omitted: every agent file in the repository.
    #[serde(default)]
    pub agent: Option<String>,
    /// Why the exception is needed and who agreed. Not empty.
    #[schemars(extend("minLength" = 1, "pattern" = "\\S"))]
    pub reason: String,
    /// The last day the waiver is honored, as `YYYY-MM-DD`, in UTC.
    #[schemars(extend("format" = "date"))]
    pub expires: String,
}

/// The schema as pretty JSON with a final newline, the form of `schema/v1/policy.json`.
#[must_use]
pub fn json() -> String {
    let schema = schemars::schema_for!(PolicyDocument);
    let mut text = serde_json::to_string_pretty(&schema).unwrap_or_default();
    text.push('\n');
    text
}
