//! The secret references of an agent after inheritance (`docs/specs/0002-agent-files.md`,
//! "Secret references"). `fact doctor` uses them to check that each named secret and variable
//! exists. A reference names a place. It never holds a value.

use std::collections::BTreeSet;

use crate::inherit::{EffectiveAgent, Plain, Setting, Value};

/// The form of a reference that a stage job can resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefKind {
    /// `{ secret: NAME }`.
    Secret,
    /// `{ variable: NAME }`.
    Variable,
}

/// The `scope` that a reference wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefScope {
    /// No `scope` was written.
    Unspecified,
    /// `scope: repo`.
    Repo,
    /// `scope: org`.
    Org,
    /// `scope: org-all`.
    OrgAll,
}

/// One reference to a secret or a variable in the store of the event adapter.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SecretRef {
    /// Secret or variable.
    pub kind: RefKind,
    /// The name.
    pub name: String,
    /// The scope.
    pub scope: RefScope,
}

/// The `secret` and `variable` references in the effective settings of `agent`, sorted, without
/// repeats. The `env` form is for local runs and is not listed.
#[must_use]
pub fn references(agent: &EffectiveAgent) -> Vec<SecretRef> {
    let mut found = BTreeSet::new();
    settings(&agent.settings, &mut found);
    found.into_iter().collect()
}

fn settings(items: &[Setting], found: &mut BTreeSet<SecretRef>) {
    let text_of = |key: &str| {
        items.iter().find_map(|setting| match &setting.value {
            Value::Plain(Plain::Text(text)) if setting.key == key => Some(text.as_str()),
            _ => None,
        })
    };
    if let Some(reference) = build(text_of) {
        found.insert(reference);
        return;
    }
    for setting in items {
        match &setting.value {
            Value::Map(inner) => settings(inner, found),
            Value::Plain(plain) => plain_value(plain, found),
        }
    }
}

fn plain_value(value: &Plain, found: &mut BTreeSet<SecretRef>) {
    match value {
        Plain::List(items) => {
            for item in items {
                plain_value(item, found);
            }
        }
        Plain::Map(pairs) => {
            let text_of = |key: &str| {
                pairs.iter().find_map(|(name, value)| match value {
                    Plain::Text(text) if name == key => Some(text.as_str()),
                    _ => None,
                })
            };
            if let Some(reference) = build(text_of) {
                found.insert(reference);
                return;
            }
            for (_, inner) in pairs {
                plain_value(inner, found);
            }
        }
        Plain::Null | Plain::Bool(_) | Plain::Number(_) | Plain::Text(_) => {}
    }
}

fn build<'a>(text_of: impl Fn(&str) -> Option<&'a str>) -> Option<SecretRef> {
    let (kind, name) = match (text_of("secret"), text_of("variable")) {
        (Some(name), None) => (RefKind::Secret, name),
        (None, Some(name)) => (RefKind::Variable, name),
        _ => return None,
    };
    let scope = match text_of("scope") {
        Some("repo") => RefScope::Repo,
        Some("org") => RefScope::Org,
        Some("org-all") => RefScope::OrgAll,
        _ => RefScope::Unspecified,
    };
    Some(SecretRef {
        kind,
        name: name.to_owned(),
        scope,
    })
}

/// The prefix that GitHub Actions keeps for its own secrets and variables.
pub const RESERVED_PREFIX: &str = "GITHUB_";

/// Whether `text` is a name that a secret or a variable can have: capital letters, digits, and
/// underscores, not starting with a digit.
#[must_use]
pub fn is_name(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_uppercase() || first == '_')
        && characters.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}
