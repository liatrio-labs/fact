//! Layer 4: inheritance. Merges the built-in defaults, `defaults` in `_factory.md`, the agent's
//! profile, and the agent file, in that order, later winning (`docs/specs/0002-agent-files.md`,
//! "Inheritance"). Every effective setting keeps the file and line it came from.
//!
//! Maps merge key by key. Lists and scalars replace. An explicit `null` removes an inherited
//! value. `outputs`, `name`, `description`, `intent`, and `trigger` are never inherited.

use std::fmt::{self, Write as _};
use std::ops::Range;

use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::keys::{self, AGENT_KEYS};
use crate::node::{Entry, Node};
use crate::parse::position;
use crate::source::Source;

/// The layer that a setting came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layer {
    /// A value built into fact.
    Builtin,
    /// `defaults` in `_factory.md`.
    Defaults,
    /// A profile in `_factory.md`.
    Profile(String),
    /// The agent file.
    Agent,
}

impl fmt::Display for Layer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin => formatter.write_str("built-in"),
            Self::Defaults => formatter.write_str("defaults"),
            Self::Profile(name) => write!(formatter, "profile `{name}`"),
            Self::Agent => formatter.write_str("agent file"),
        }
    }
}

/// Where a setting was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// The layer.
    pub layer: Layer,
    /// The file path, or empty for a built-in value.
    pub path: String,
    /// The 1-based line of the key in the file, or 0 for a built-in value.
    pub line: u64,
    /// The 1-based column of the key, or 0 for a built-in value.
    pub column: u64,
    /// The byte range of the key in the file text, or `0..0` for a built-in value.
    pub range: Range<usize>,
}

impl fmt::Display for Origin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.layer == Layer::Builtin {
            return formatter.write_str("built-in");
        }
        write!(
            formatter,
            "{}:{}:{}, {}",
            self.path, self.line, self.column, self.layer
        )
    }
}

/// A YAML value without positions, for lists and scalars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plain {
    /// `null`, or an empty value. In a layer it removes an inherited value.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number, as written.
    Number(String),
    /// Text.
    Text(String),
    /// A list.
    List(Vec<Plain>),
    /// A map inside a list.
    Map(Vec<(String, Plain)>),
}

impl fmt::Display for Plain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => formatter.write_str("null"),
            Self::Bool(value) => write!(formatter, "{value}"),
            Self::Number(value) => formatter.write_str(value),
            Self::Text(value) => {
                let plain = !value.is_empty()
                    && value == value.trim()
                    && !value.contains(['\n', '"', ',', '{', '}', '[', ']']);
                if plain {
                    formatter.write_str(value)
                } else {
                    write!(formatter, "{value:?}")
                }
            }
            Self::List(items) => {
                formatter.write_str("[")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str(", ")?;
                    }
                    write!(formatter, "{item}")?;
                }
                formatter.write_str("]")
            }
            Self::Map(pairs) => {
                formatter.write_str("{")?;
                for (index, (key, value)) in pairs.iter().enumerate() {
                    if index > 0 {
                        formatter.write_str(", ")?;
                    }
                    write!(formatter, "{key}: {value}")?;
                }
                formatter.write_str("}")
            }
        }
    }
}

/// The value of a setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A map, whose keys merge one by one.
    Map(Vec<Setting>),
    /// A scalar or a list, which a later layer replaces whole.
    Plain(Plain),
}

/// One key with its value and its origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// The key.
    pub key: String,
    /// The value.
    pub value: Value,
    /// Where the key was written.
    pub origin: Origin,
}

/// Merges `over` onto `base`. A key in `over` wins. A map merges with a map. `null` removes
/// the key. A key that only `base` has stays.
#[must_use]
pub fn merge(base: Vec<Setting>, over: Vec<Setting>) -> Vec<Setting> {
    let mut result = base;
    for setting in over {
        let index = result.iter().position(|have| have.key == setting.key);
        match (index, setting.value) {
            (Some(index), Value::Plain(Plain::Null)) => {
                result.remove(index);
            }
            (None, Value::Plain(Plain::Null)) => {}
            (Some(index), Value::Map(inner)) => {
                let current =
                    std::mem::replace(&mut result[index].value, Value::Plain(Plain::Null));
                let merged = match current {
                    Value::Map(inherited) => merge(inherited, inner),
                    Value::Plain(_) => merge(Vec::new(), inner),
                };
                result[index] = Setting {
                    key: setting.key,
                    value: Value::Map(merged),
                    origin: setting.origin,
                };
            }
            (None, Value::Map(inner)) => result.push(Setting {
                key: setting.key,
                value: Value::Map(merge(Vec::new(), inner)),
                origin: setting.origin,
            }),
            (Some(index), value @ Value::Plain(_)) => {
                result[index] = Setting {
                    key: setting.key,
                    value,
                    origin: setting.origin,
                };
            }
            (None, value @ Value::Plain(_)) => result.push(Setting {
                key: setting.key,
                value,
                origin: setting.origin,
            }),
        }
    }
    result
}

/// Whether the profile that an agent selected exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileUse {
    /// No profile is selected.
    None,
    /// The profile is defined in `_factory.md`, and its settings apply.
    Applied(String),
    /// The agent names a profile that `_factory.md` does not define.
    Missing(String),
}

/// An agent's settings after inheritance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAgent {
    /// The agent id.
    pub id: String,
    /// The path of the agent file.
    pub path: String,
    /// The settings, with the known keys first in the order of the spec.
    pub settings: Vec<Setting>,
    /// The profile that the agent selected.
    pub profile: ProfileUse,
    /// The layers that were checked, in order, for messages.
    pub chain: Vec<String>,
}

impl EffectiveAgent {
    /// The setting at a top-level key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Setting> {
        self.settings.iter().find(|setting| setting.key == key)
    }

    /// Walks a nested setting path and returns a scalar value as text.
    #[must_use]
    pub fn setting_scalar(&self, path: &[&str]) -> Option<String> {
        let mut settings = self.settings.as_slice();
        let (&last, prefix) = path.split_last()?;
        for key in prefix {
            let Setting {
                value: Value::Map(inner),
                ..
            } = settings.iter().find(|setting| setting.key == *key)?
            else {
                return None;
            };
            settings = inner;
        }
        match &settings.iter().find(|setting| setting.key == last)?.value {
            Value::Plain(Plain::Text(text) | Plain::Number(text)) => Some(text.clone()),
            Value::Plain(Plain::Bool(flag)) => Some(flag.to_string()),
            _ => None,
        }
    }

    /// The leaf settings, flattened in order, each with its value and origin as text.
    #[must_use]
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        flatten(&self.settings, "", &mut rows);
        rows
    }

    /// The effective settings as text, one line per leaf, with the origin of each.
    #[must_use]
    pub fn render(&self) -> String {
        let rows = self.rows();
        let width = rows.iter().map(|row| row.key.len()).max().unwrap_or(0);
        let mut text = format!("{} ({})\n", self.id, self.path);
        for row in rows {
            let _ = writeln!(
                text,
                "  {:<width$} = {}  ({})",
                row.key, row.value, row.origin
            );
        }
        text
    }
}

/// One leaf of the effective settings, as shown to a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The dotted key, such as `limits.timeout`.
    pub key: String,
    /// The value, as text.
    pub value: String,
    /// Where the value came from.
    pub origin: String,
}

fn flatten(settings: &[Setting], prefix: &str, rows: &mut Vec<Row>) {
    for setting in settings {
        let key = format!("{prefix}{}", setting.key);
        match &setting.value {
            Value::Map(inner) if inner.is_empty() => rows.push(Row {
                key,
                value: "{}".to_owned(),
                origin: setting.origin.to_string(),
            }),
            Value::Map(inner) => flatten(inner, &format!("{key}."), rows),
            Value::Plain(plain) => rows.push(Row {
                key,
                value: plain.to_string(),
                origin: setting.origin.to_string(),
            }),
        }
    }
}

/// Resolves the effective settings of one agent file.
#[must_use]
pub fn effective(agent: &AgentFile, factory: Option<&FactoryFile>) -> EffectiveAgent {
    let mut chain = vec!["built-in defaults".to_owned()];
    let mut inherited = builtin();
    if let Some(factory) = factory {
        chain.push("`defaults` in `_factory.md`".to_owned());
        let defaults = layer(
            factory.section("defaults"),
            &Layer::Defaults,
            &factory.source,
            true,
        );
        inherited = merge(inherited, defaults);
    } else {
        chain.push("no `_factory.md`".to_owned());
    }
    let own = layer(&agent.entries, &Layer::Agent, &agent.source, false);
    let chosen = selected_profile(&merge(inherited.clone(), own.clone()));

    let mut profile = ProfileUse::None;
    if let Some(name) = chosen {
        let found =
            factory.and_then(|factory| factory.profile(&name).map(|entries| (factory, entries)));
        if let Some((factory, entries)) = found {
            chain.push(format!("profile `{name}`"));
            let settings = layer(
                entries,
                &Layer::Profile(name.clone()),
                &factory.source,
                true,
            );
            inherited = merge(inherited, settings);
            profile = ProfileUse::Applied(name);
        } else {
            chain.push(format!("profile `{name}` (not defined in `_factory.md`)"));
            profile = ProfileUse::Missing(name);
        }
    }
    chain.push(format!("`{}`", file_name(&agent.source.path)));

    let mut settings = merge(inherited, own);
    settings.sort_by_key(|setting| {
        AGENT_KEYS
            .iter()
            .position(|key| *key == setting.key)
            .unwrap_or(AGENT_KEYS.len())
    });
    EffectiveAgent {
        id: agent.id.clone(),
        path: agent.source.path.clone(),
        settings,
        profile,
        chain,
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn selected_profile(settings: &[Setting]) -> Option<String> {
    settings
        .iter()
        .find(|setting| setting.key == "profile")
        .and_then(|setting| match &setting.value {
            Value::Plain(Plain::Text(name)) => Some(name.clone()),
            _ => None,
        })
}

fn builtin() -> Vec<Setting> {
    let origin = Origin {
        layer: Layer::Builtin,
        path: String::new(),
        line: 0,
        column: 0,
        range: 0..0,
    };
    let limit = |key: &str, value: Plain| Setting {
        key: key.to_owned(),
        value: Value::Plain(value),
        origin: origin.clone(),
    };
    vec![Setting {
        key: "limits".to_owned(),
        value: Value::Map(vec![
            limit("timeout", Plain::Text("30m".to_owned())),
            limit("max-turns", Plain::Number("50".to_owned())),
            limit("budget", Plain::Text("5usd".to_owned())),
            limit("cooldown", Plain::Text("1m".to_owned())),
        ]),
        origin: origin.clone(),
    }]
}

/// The settings of one layer. An inherited layer drops the keys that never pass down; every
/// layer drops `x-` keys, which fact ignores.
fn layer(entries: &[Entry], layer: &Layer, source: &Source, inherited: bool) -> Vec<Setting> {
    let kept: Vec<&Entry> = entries
        .iter()
        .filter(|entry| {
            let key = entry.key.value.as_str();
            !keys::is_ignored(key)
                && (!inherited || (keys::is_inheritable(key) && !is_profile_key(layer, key)))
        })
        .collect();
    settings_from(kept, layer, source)
}

/// A profile cannot select a profile, so its `profile` key does not apply.
fn is_profile_key(layer: &Layer, key: &str) -> bool {
    matches!(layer, Layer::Profile(_)) && key == "profile"
}

fn settings_from(entries: Vec<&Entry>, layer: &Layer, source: &Source) -> Vec<Setting> {
    entries
        .into_iter()
        .map(|entry| {
            let at = source.file_position(position(&entry.key.referenced));
            Setting {
                key: entry.key.value.clone(),
                value: value_of(&entry.value.value, layer, source),
                origin: Origin {
                    layer: layer.clone(),
                    path: source.path.clone(),
                    line: at.line,
                    column: at.column,
                    range: source.key_range(position(&entry.key.referenced)),
                },
            }
        })
        .collect()
}

fn value_of(node: &Node, layer: &Layer, source: &Source) -> Value {
    match node {
        Node::Map(entries) => Value::Map(settings_from(entries.iter().collect(), layer, source)),
        other => Value::Plain(plain_of(other)),
    }
}

pub(crate) fn plain_of(node: &Node) -> Plain {
    match node {
        Node::Text(text) => Plain::Text(text.clone()),
        Node::Map(entries) => Plain::Map(
            entries
                .iter()
                .map(|entry| (entry.key.value.clone(), plain_of(&entry.value.value)))
                .collect(),
        ),
        Node::List(items) => Plain::List(items.iter().map(|item| plain_of(&item.value)).collect()),
        Node::Other(json) => plain_of_json(json),
    }
}

fn plain_of_json(value: &serde_json::Value) -> Plain {
    match value {
        serde_json::Value::Null => Plain::Null,
        serde_json::Value::Bool(value) => Plain::Bool(*value),
        serde_json::Value::Number(number) => Plain::Number(number.to_string()),
        serde_json::Value::String(text) => Plain::Text(text.clone()),
        serde_json::Value::Array(items) => Plain::List(items.iter().map(plain_of_json).collect()),
        serde_json::Value::Object(map) => Plain::Map(
            map.iter()
                .map(|(key, value)| (key.clone(), plain_of_json(value)))
                .collect(),
        ),
    }
}
