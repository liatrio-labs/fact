//! Secret references (`docs/specs/0002-agent-files.md`, "Secret references"). A reference names
//! where a value lives and never holds it. Where a setting expects a reference, a plain string
//! is `MW0201`, and a reference with a bad form or name is `MW0203`.
//!
//! The settings that expect references are `auth` values, the `env` of each hook action, the
//! `env` and `headers` of each MCP server, the `routine-id` adapter setting, and the `existing`
//! GitHub app of an identity. A `null` removes an inherited reference and is allowed.

use std::ops::Range;

use millwright_diag::{Diagnostic, codes};
use serde_saphyr::Spanned;

use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::keys;
use crate::node::{Entry, Node};
use crate::parse::position;
use crate::shape;
use crate::source::Source;

const FORMS: &[&str] = &["secret", "variable", "env"];
const SCOPES: &[&str] = &["repo", "org", "org-all"];
const RESERVED_PREFIX: &str = "GITHUB_";
const EXPECTED: &str = "a secret reference such as `{ secret: NAME }`";

/// The references in an agent file.
#[must_use]
pub(super) fn check_agent(agent: &AgentFile) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    check_settings(&agent.source, &agent.entries, "", &mut findings);
    findings
}

/// The references in `defaults`, in each profile, and in the identities of `_factory.md`.
#[must_use]
pub(super) fn check_factory(factory: &FactoryFile) -> Vec<Diagnostic> {
    let source = &factory.source;
    let mut findings = Vec::new();
    check_settings(
        source,
        factory.section("defaults"),
        "defaults.",
        &mut findings,
    );
    for profile in factory.section("profiles") {
        if let Node::Map(settings) = &profile.value.value {
            let prefix = format!("profiles.{}.", profile.key.value);
            check_settings(source, settings, &prefix, &mut findings);
        }
    }
    for identity in factory.section("identities") {
        let Node::Map(settings) = &identity.value.value else {
            continue;
        };
        let Some(Node::Map(existing)) = find(settings, "existing") else {
            continue;
        };
        let prefix = format!("identities.{}.existing.", identity.key.value);
        for entry in existing {
            if matches!(entry.key.value.as_str(), "app-id" | "private-key") {
                reference(
                    source,
                    &format!("{prefix}{}", entry.key.value),
                    &entry.value,
                    &mut findings,
                );
            }
        }
    }
    findings
}

fn check_settings(
    source: &Source,
    entries: &[Entry],
    prefix: &str,
    findings: &mut Vec<Diagnostic>,
) {
    for entry in entries {
        let key = entry.key.value.as_str();
        match (key, &entry.value.value) {
            ("auth", Node::Map(auth)) => {
                each_value(source, auth, &format!("{prefix}auth"), findings);
            }
            ("hooks", Node::Map(hooks)) => check_hooks(source, hooks, prefix, findings),
            ("mcp-servers", Node::List(servers)) => {
                for (index, server) in servers.iter().enumerate() {
                    check_server(
                        source,
                        server,
                        &format!("{prefix}mcp-servers[{index}]"),
                        findings,
                    );
                }
            }
            ("adapter", Node::Map(adapter)) => {
                for setting in adapter {
                    if setting.key.value == "routine-id" {
                        reference(
                            source,
                            &format!("{prefix}adapter.routine-id"),
                            &setting.value,
                            findings,
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

fn check_hooks(source: &Source, hooks: &[Entry], prefix: &str, findings: &mut Vec<Diagnostic>) {
    for phase in hooks {
        let Node::List(actions) = &phase.value.value else {
            continue;
        };
        for (index, action) in actions.iter().enumerate() {
            let Node::Map(settings) = &action.value else {
                continue;
            };
            if let Some(env) = settings.iter().find(|setting| setting.key.value == "env")
                && let Node::Map(variables) = &env.value.value
            {
                let label = format!("{prefix}hooks.{}[{index}].env", phase.key.value);
                each_value(source, variables, &label, findings);
            }
        }
    }
}

fn check_server(
    source: &Source,
    server: &Spanned<Node>,
    label: &str,
    findings: &mut Vec<Diagnostic>,
) {
    let Node::Map(settings) = &server.value else {
        return;
    };
    for setting in settings {
        if matches!(setting.key.value.as_str(), "env" | "headers")
            && let Node::Map(values) = &setting.value.value
        {
            each_value(
                source,
                values,
                &format!("{label}.{}", setting.key.value),
                findings,
            );
        }
    }
}

fn each_value(source: &Source, entries: &[Entry], label: &str, findings: &mut Vec<Diagnostic>) {
    for entry in entries {
        reference(
            source,
            &format!("{label}.{}", entry.key.value),
            &entry.value,
            findings,
        );
    }
}

fn find<'a>(entries: &'a [Entry], key: &str) -> Option<&'a Node> {
    entries
        .iter()
        .find(|entry| entry.key.value == key)
        .map(|entry| &entry.value.value)
}

fn range_of(source: &Source, value: &Spanned<Node>) -> Range<usize> {
    source.value_range(position(&value.referenced))
}

/// Checks one value that must be a reference.
fn reference(source: &Source, label: &str, value: &Spanned<Node>, findings: &mut Vec<Diagnostic>) {
    let range = range_of(source, value);
    match &value.value {
        Node::Other(serde_json::Value::Null) => {}
        Node::Text(_) => findings.push(
            source
                .finding(
                    &codes::MW0201,
                    format!("`{label}` is a plain string, not a secret reference"),
                    range,
                )
                .note("mw cannot tell a secret name from a secret value, so it refuses both")
                .help(
                    "write `{ secret: NAME }`, or `{ variable: NAME }` for a value that is not secret, \
                     and store the value with `mw secrets set NAME`",
                ),
        ),
        Node::Map(entries) => form(source, label, entries, range, findings),
        other => findings.push(shape::wrong_type(source, label, range, EXPECTED, other.kind())),
    }
}

fn form(
    source: &Source,
    label: &str,
    entries: &[Entry],
    range: Range<usize>,
    findings: &mut Vec<Diagnostic>,
) {
    let mut named: Vec<&Entry> = Vec::new();
    let mut scope: Option<&Entry> = None;
    for entry in entries {
        let key = entry.key.value.as_str();
        if FORMS.contains(&key) {
            named.push(entry);
        } else if key == "scope" {
            scope = Some(entry);
        } else if !keys::is_ignored(key) {
            let mut finding = source
                .finding(
                    &codes::MW0203,
                    format!("`{label}` has the unknown key `{key}`"),
                    source.key_range(position(&entry.key.referenced)),
                )
                .help("a reference has one of `secret`, `variable`, or `env`, and `scope` with `secret`");
            if let Some(suggestion) = keys::closest(key, &["secret", "variable", "env", "scope"]) {
                finding = finding.help(format!("did you mean `{suggestion}`?"));
            }
            findings.push(finding);
        }
    }
    let [only] = named.as_slice() else {
        findings.push(
            source
                .finding(
                    &codes::MW0203,
                    format!("`{label}` must have exactly one of `secret`, `variable`, or `env`"),
                    range,
                )
                .note(format!("found {} of them", named.len()))
                .help("write `{ secret: NAME }`"),
        );
        return;
    };
    check_name(source, label, only, findings);
    if let Some(scope) = scope {
        check_scope(source, label, only, scope, findings);
    }
}

fn check_name(source: &Source, label: &str, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let form = entry.key.value.as_str();
    let range = range_of(source, &entry.value);
    let Node::Text(name) = &entry.value.value else {
        findings.push(
            source
                .finding(
                    &codes::MW0203,
                    format!("`{label}` needs a name after `{form}:`"),
                    range,
                )
                .note(format!("found {}", entry.value.value.kind()))
                .help("a name has upper-case letters, digits, and `_`, such as `MW_API_KEY`"),
        );
        return;
    };
    if !is_name(name) {
        findings.push(
            source
                .finding(
                    &codes::MW0203,
                    format!("`{name}` is not a valid name for a `{form}` reference"),
                    range,
                )
                .help("a name has upper-case letters, digits, and `_`, and does not start with a digit"),
        );
    } else if form != "env" && name.starts_with(RESERVED_PREFIX) {
        findings.push(
            source
                .finding(
                    &codes::MW0203,
                    format!("`{name}` starts with `{RESERVED_PREFIX}`"),
                    range,
                )
                .note("GitHub Actions reserves this prefix for its own secrets and variables")
                .help("choose a name that does not start with `GITHUB_`, such as `MW_APP_ID`"),
        );
    }
}

fn check_scope(
    source: &Source,
    label: &str,
    named: &Entry,
    scope: &Entry,
    findings: &mut Vec<Diagnostic>,
) {
    let range = range_of(source, &scope.value);
    if named.key.value != "secret" {
        findings.push(
            source
                .finding(
                    &codes::MW0203,
                    format!("`{label}` has a `scope`, which only goes with `secret`"),
                    range,
                )
                .help("remove `scope`, or use `secret`"),
        );
        return;
    }
    let valid = matches!(&scope.value.value, Node::Text(text) if SCOPES.contains(&text.as_str()));
    if !valid {
        findings.push(
            source
                .finding(
                    &codes::MW0203,
                    format!("`{label}` has a `scope` that is not one of {}", SCOPES.join(", ")),
                    range,
                )
                .help("`scope: org-all` shares an org secret with every repository and fails lint `MW-S014`"),
        );
    }
}

fn is_name(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_uppercase() || first == '_')
        && characters.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_spec() {
        for good in ["MW_API_KEY", "_X", "A1", "A"] {
            assert!(is_name(good), "{good}");
        }
        for bad in ["", "1A", "mw_key", "MW-KEY", "MW KEY", "Mw"] {
            assert!(!is_name(bad), "{bad}");
        }
    }
}
