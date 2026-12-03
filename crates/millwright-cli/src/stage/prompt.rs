//! Prompt, hook-comment, approval-message, and `claude_args` rendering for `mw run stage`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use millwright_config::inherit::{EffectiveAgent, Plain, Setting, Value};
use millwright_run::limits::RunLimits;
use millwright_run::record::TaskRecord;
use minijinja::{Environment, UndefinedBehavior};
use serde::Serialize;
use serde_json::json;

const FUEL: u64 = 100_000;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct FactoryVar<'a> {
    pub(crate) name: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RepoVar<'a> {
    pub(crate) full_name: &'a str,
    pub(crate) default_branch: &'a str,
    pub(crate) url: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ItemVar {
    pub(crate) key: String,
    pub(crate) slug: String,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) author: String,
    pub(crate) tracker: String,
    pub(crate) body: String,
    pub(crate) comments: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct StageVar<'a> {
    pub(crate) id: &'a str,
    pub(crate) description: &'a str,
    pub(crate) intent: &'a str,
    pub(crate) attempt: u32,
    pub(crate) branch: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) outcome: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HandoffVar {
    pub(crate) outcome: String,
    pub(crate) summary: String,
    pub(crate) writes: usize,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PrVar {
    pub(crate) number: u64,
    pub(crate) url: String,
    pub(crate) head: String,
    pub(crate) base: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ReviewVar {
    pub(crate) comments: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct TemplateVars<'a> {
    pub(crate) factory: FactoryVar<'a>,
    pub(crate) repo: RepoVar<'a>,
    pub(crate) item: ItemVar,
    pub(crate) stage: StageVar<'a>,
    pub(crate) handoffs: BTreeMap<String, HandoffVar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pr: Option<PrVar>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) review: Option<ReviewVar>,
}

/// Builds a slug suitable for `mw/<item>-<slug>` branches.
#[must_use]
pub(crate) fn item_slug(title: &str) -> String {
    let mut slug = String::new();
    for ch in title.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "task".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Converts recorded upstream stages into `handoffs.<id>` context entries.
#[must_use]
pub(crate) fn handoffs_of(record: Option<&TaskRecord>) -> BTreeMap<String, HandoffVar> {
    let Some(record) = record else {
        return BTreeMap::new();
    };
    record
        .stages
        .iter()
        .map(|(id, stage)| {
            (
                id.clone(),
                HandoffVar {
                    outcome: stage.outcome.clone().unwrap_or_default(),
                    summary: stage.summary.clone().unwrap_or_default(),
                    writes: stage.writes.len(),
                },
            )
        })
        .collect()
}

/// Renders one `MiniJinja` template in strict mode with bounded fuel and the `untrusted` filter.
pub(crate) fn render(template_text: &str, vars: &TemplateVars<'_>) -> Result<String, String> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_fuel(Some(FUEL));
    env.add_filter("untrusted", |value: minijinja::Value| value);
    let compiled = env
        .template_from_str(template_text)
        .map_err(|error| error.to_string())?;
    let json_val = serde_json::to_value(vars).map_err(|error| error.to_string())?;
    compiled
        .render(json_to_value(json_val))
        .map_err(|error| error.to_string())
}

fn json_to_value(val: serde_json::Value) -> minijinja::Value {
    match val {
        serde_json::Value::Null => minijinja::Value::from(()),
        serde_json::Value::Bool(b) => minijinja::Value::from(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                minijinja::Value::from(i)
            } else if let Some(u) = n.as_u64() {
                minijinja::Value::from(u)
            } else {
                minijinja::Value::from(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => minijinja::Value::from(s),
        serde_json::Value::Array(items) => items
            .into_iter()
            .map(json_to_value)
            .collect::<minijinja::Value>(),
        serde_json::Value::Object(map) => {
            let entries: BTreeMap<String, minijinja::Value> = map
                .into_iter()
                .map(|(k, v)| (k, json_to_value(v)))
                .collect();
            minijinja::Value::from(entries)
        }
    }
}

/// Builds the `--model`, `--max-turns`, `--max-budget-usd`, `--allowedTools`, and `--json-schema`
/// flags passed to `claude-code-action` (`docs/specs/0004-providers.md`).
#[must_use]
pub(crate) fn claude_args(agent: &EffectiveAgent, limits: &RunLimits) -> String {
    let mut args = Vec::new();
    if let Some(model) = scalar_text(agent.get("model"))
        && model != "inherit"
        && !model.is_empty()
    {
        args.push(format!("--model {}", shell_quote(&model)));
    }
    if let Some(turns) = limits.max_turns {
        args.push(format!("--max-turns {turns}"));
    }
    if let Some(budget) = limits.budget {
        let dollars = budget.cents() / 100;
        let cents = budget.cents() % 100;
        if cents == 0 {
            args.push(format!("--max-budget-usd {dollars}"));
        } else {
            args.push(format!("--max-budget-usd {dollars}.{cents:02}"));
        }
    }
    let tools = tools_list(agent.get("tools"));
    if !tools.is_empty() {
        args.push(format!("--allowedTools {}", shell_quote(&tools.join(","))));
    }
    let schema = output_schema();
    args.push(format!("--json-schema {}", shell_quote(&schema)));
    args.join(" ")
}

fn output_schema() -> String {
    json!({
        "type": "object",
        "required": ["outcome", "summary"],
        "properties": {
            "outcome": { "type": "string" },
            "summary": { "type": "string" },
            "writes": { "type": "array" }
        }
    })
    .to_string()
}

pub(super) fn model_of(agent: &EffectiveAgent) -> Option<String> {
    scalar_text(agent.get("model"))
}

fn scalar_text(setting: Option<&Setting>) -> Option<String> {
    match setting.map(|s| &s.value) {
        Some(Value::Plain(Plain::Text(text))) => Some(text.clone()),
        _ => None,
    }
}

fn tools_list(setting: Option<&Setting>) -> Vec<String> {
    match setting.map(|s| &s.value) {
        Some(Value::Plain(Plain::Text(text))) => text
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        Some(Value::Plain(Plain::List(items))) => items
            .iter()
            .filter_map(|item| match item {
                Plain::Text(text) => Some(text.trim().to_owned()),
                _ => None,
            })
            .filter(|text| !text.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn shell_quote(value: &str) -> String {
    if value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b','))
    {
        return value.to_owned();
    }
    let mut out = String::from("'");
    for ch in value.chars() {
        if ch == '\'' {
            let _ = write!(out, "'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Renders the body of an automation stage with the static values only, which is the prompt that
/// `mw apply` prints for Cursor and whose digest the agent echoes.
pub(crate) fn render_static(
    template_text: &str,
    factory: &str,
    stage: &str,
    description: &str,
    intent: &str,
) -> Result<String, String> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_fuel(Some(FUEL));
    env.add_filter("untrusted", |value: minijinja::Value| value);
    let compiled = env
        .template_from_str(template_text)
        .map_err(|error| error.to_string())?;
    let context = serde_json::json!({
        "factory": { "name": factory },
        "stage": { "id": stage, "description": description, "intent": intent },
    });
    compiled
        .render(json_to_value(context))
        .map_err(|error| error.to_string())
}
