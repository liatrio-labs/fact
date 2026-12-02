//! `_factory.md`: its parsed form, and the layer 3 checks on its settings
//! (`docs/specs/0002-agent-files.md`, "Frontmatter reference: `_factory.md`").

use std::fmt;

use millwright_diag::{Diagnostic, codes};

use crate::keys::{
    self, AGENT_KEYS, AGENT_LIMIT_KEYS, FACTORY_KEYS, FACTORY_LIMIT_KEYS, RENAMED_KEYS, SHARED_KEYS,
};
use crate::node::{Entry, Node};
use crate::shape::{self, Form};
use crate::source::Source;

/// The file name of the factory settings.
pub const FACTORY_FILE: &str = "_factory.md";
/// The format major version that this mw reads.
pub const SUPPORTED_VERSION: u64 = 1;
const MAX_NAME_LENGTH: usize = 32;

/// A parsed `_factory.md`.
#[derive(Debug)]
pub struct FactoryFile {
    /// The file.
    pub source: Source,
    /// The top-level settings, in file order.
    pub entries: Vec<Entry>,
}

impl FactoryFile {
    /// The settings of a top-level key that holds a map, or an empty list.
    #[must_use]
    pub fn section(&self, key: &str) -> &[Entry] {
        map_of(&self.entries, key).unwrap_or_default()
    }

    /// The settings of one profile, when `_factory.md` defines it.
    #[must_use]
    pub fn profile(&self, name: &str) -> Option<&[Entry]> {
        map_of(self.section("profiles"), name)
    }
}

fn map_of<'a>(entries: &'a [Entry], key: &str) -> Option<&'a [Entry]> {
    entries
        .iter()
        .find(|entry| entry.key.value == key)
        .and_then(|entry| match &entry.value.value {
            Node::Map(inner) => Some(inner.as_slice()),
            _ => None,
        })
}

/// Checks every setting of `_factory.md`.
#[must_use]
pub fn check(factory: &FactoryFile) -> Vec<Diagnostic> {
    let source = &factory.source;
    let mut findings = Vec::new();
    for entry in &factory.entries {
        match entry.key.value.as_str() {
            "version" => check_version(source, entry, &mut findings),
            "name" => check_name(source, entry, &mut findings),
            "coordination" | "repository" | "events" | "identities" | "security" => {
                check_map(source, entry, "a map of settings", &mut findings);
            }
            "defaults" => check_defaults(source, entry, &mut findings),
            "profiles" => check_profiles(source, entry, &mut findings),
            "limits" => check_factory_limits(source, entry, &mut findings),
            key if keys::is_ignored(key) => {}
            _ => check_unknown(source, entry, &mut findings),
        }
    }
    findings
}

fn check_version(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    match &entry.value.value {
        Node::Other(serde_json::Value::Number(number)) => {
            if number.as_u64() != Some(SUPPORTED_VERSION) {
                findings.push(
                    source
                        .finding(
                            &codes::MW0424,
                            format!(
                                "`version` is `{number}`; this mw reads `version: {SUPPORTED_VERSION}` only"
                            ),
                            shape::value_range(source, entry),
                        )
                        .help(
                            "a factory with a newer `version` needs a newer mw; run `mw self update`",
                        ),
                );
            }
        }
        other => findings.push(shape::wrong_type(
            source,
            "version",
            shape::value_range(source, entry),
            "an integer",
            other.kind(),
        )),
    }
}

fn check_name(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let range = shape::value_range(source, entry);
    match shape::text(&entry.value.value) {
        Some(name) if is_valid_name(name) => {}
        Some(name) => findings.push(
            source
                .finding(
                    &codes::MW0424,
                    format!("`name` is `{name}`, which is not a valid factory name"),
                    range,
                )
                .help(format!(
                    "use lowercase letters, digits, and `-`, start with a letter, and keep it to {MAX_NAME_LENGTH} characters"
                )),
        ),
        None => findings.push(shape::wrong_type(
            source,
            "name",
            range,
            "text",
            entry.value.value.kind(),
        )),
    }
}

fn is_valid_name(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= MAX_NAME_LENGTH
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn check_map(source: &Source, entry: &Entry, expected: &str, findings: &mut Vec<Diagnostic>) {
    if !matches!(entry.value.value, Node::Map(_)) {
        findings.push(shape::wrong_type(
            source,
            entry.key.value.as_str(),
            shape::value_range(source, entry),
            expected,
            entry.value.value.kind(),
        ));
    }
}

/// Where a set of inheritable settings is written.
enum Section<'a> {
    Defaults,
    Profile(&'a str),
}

impl fmt::Display for Section<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Defaults => formatter.write_str("`defaults`"),
            Self::Profile(name) => write!(formatter, "profile `{name}`"),
        }
    }
}

fn check_defaults(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    match &entry.value.value {
        Node::Map(settings) => check_inheritable(source, settings, &Section::Defaults, findings),
        other => findings.push(shape::wrong_type(
            source,
            "defaults",
            shape::value_range(source, entry),
            "a map of agent settings",
            other.kind(),
        )),
    }
}

fn check_profiles(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let Node::Map(profiles) = &entry.value.value else {
        findings.push(shape::wrong_type(
            source,
            "profiles",
            shape::value_range(source, entry),
            "a map of profiles",
            entry.value.value.kind(),
        ));
        return;
    };
    for profile in profiles {
        let name = profile.key.value.as_str();
        match &profile.value.value {
            Node::Map(settings) => {
                check_inheritable(source, settings, &Section::Profile(name), findings);
            }
            other => findings.push(shape::wrong_type(
                source,
                name,
                shape::value_range(source, profile),
                "a map of agent settings",
                other.kind(),
            )),
        }
    }
}

fn check_inheritable(
    source: &Source,
    settings: &[Entry],
    section: &Section<'_>,
    findings: &mut Vec<Diagnostic>,
) {
    for entry in settings {
        let key = entry.key.value.as_str();
        let range = shape::key_range(source, entry);
        match key {
            "outputs" => findings.push(
                source
                    .finding(
                        &codes::MW0414,
                        format!("`outputs` cannot be set in {section}"),
                        range,
                    )
                    .help("`outputs` is never inherited, so every agent's writes are visible in its own file; set it in the agent file"),
            ),
            "name" | "description" | "intent" | "trigger" => findings.push(
                source
                    .finding(
                        &codes::MW0410,
                        format!("`{key}` cannot be set in {section}"),
                        range,
                    )
                    .help(format!("`{key}` belongs to one agent; set it in the agent file")),
            ),
            "profile" => match section {
                Section::Defaults => shape::check_text(source, entry, findings),
                Section::Profile(_) => findings.push(
                    source
                        .finding(
                            &codes::MW0410,
                            format!("`profile` cannot be set in {section}"),
                            range,
                        )
                        .help("a profile cannot select another profile; set `profile` in an agent file, or `defaults.profile`"),
                ),
            },
            "limits" => shape::check_limits(source, entry, findings),
            key if keys::is_agent_key(key) || keys::is_ignored(key) => {}
            _ => findings.push(unknown_agent_setting(source, entry, section)),
        }
    }
}

fn unknown_agent_setting(source: &Source, entry: &Entry, section: &Section<'_>) -> Diagnostic {
    let key = entry.key.value.as_str();
    let range = shape::key_range(source, entry);
    if keys::is_factory_key(key) {
        return source
            .finding(
                &codes::MW0410,
                format!("`{key}` is a factory key, not an agent setting"),
                range,
            )
            .help(format!(
                "move `{key}` to the top level of `_factory.md`, outside {section}"
            ));
    }
    if let Some((_, replacement)) = RENAMED_KEYS.iter().find(|(old, _)| *old == key) {
        return source
            .finding(&codes::MW0410, format!("`{key}` is not an mw key"), range)
            .help(format!("use `{replacement}` instead"));
    }
    let help = match keys::closest(key, AGENT_KEYS) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!(
            "remove `{key}`, or rename it to an agent key; a key that starts with `x-` is ignored"
        ),
    };
    source
        .finding(
            &codes::MW0410,
            format!("unknown setting `{key}` in {section}"),
            range,
        )
        .help(help)
}

fn check_factory_limits(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let Node::Map(limits) = &entry.value.value else {
        findings.push(shape::wrong_type(
            source,
            "limits",
            shape::value_range(source, entry),
            "a map of factory limits",
            entry.value.value.kind(),
        ));
        return;
    };
    for limit in limits {
        let key = limit.key.value.as_str();
        match key {
            "max-items-in-flight" | "max-runs-per-item" | "max-runs-per-day" => {
                check_count(source, limit, findings);
            }
            "budget-per-day" => shape::check_form(source, limit, Form::Amount, findings),
            _ if AGENT_LIMIT_KEYS.contains(&key) => findings.push(
                source
                    .finding(
                        &codes::MW0410,
                        format!("`{key}` is a per-agent limit, not a factory limit"),
                        shape::key_range(source, limit),
                    )
                    .help("set it in an agent file, or under `defaults.limits`"),
            ),
            _ => {
                let help = match keys::closest(key, FACTORY_LIMIT_KEYS) {
                    Some(suggestion) => format!("did you mean `{suggestion}`?"),
                    None => format!("factory limits are {}", list(FACTORY_LIMIT_KEYS)),
                };
                findings.push(
                    source
                        .finding(
                            &codes::MW0410,
                            format!("unknown factory limit `{key}`"),
                            shape::key_range(source, limit),
                        )
                        .help(help),
                );
            }
        }
    }
}

fn check_count(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let is_count = matches!(
        &entry.value.value,
        Node::Other(serde_json::Value::Number(number)) if number.is_u64()
    );
    if !is_count {
        findings.push(shape::wrong_type(
            source,
            entry.key.value.as_str(),
            shape::value_range(source, entry),
            "a whole number",
            entry.value.value.kind(),
        ));
    }
}

fn check_unknown(source: &Source, entry: &Entry, findings: &mut Vec<Diagnostic>) {
    let key = entry.key.value.as_str();
    let range = shape::key_range(source, entry);
    if keys::is_agent_key(key) && !SHARED_KEYS.contains(&key) {
        let help = if keys::is_inheritable(key) {
            format!("set `{key}` in an agent file, or under `defaults` to apply it to every agent")
        } else {
            format!("`{key}` belongs to one agent; set it in the agent file")
        };
        findings.push(
            source
                .finding(
                    &codes::MW0410,
                    format!("`{key}` is an agent key, not a factory key"),
                    range,
                )
                .help(help),
        );
        return;
    }
    if let Some((_, replacement)) = RENAMED_KEYS.iter().find(|(old, _)| *old == key) {
        findings.push(
            source
                .finding(&codes::MW0410, format!("`{key}` is not an mw key"), range)
                .help(format!(
                    "use `{replacement}` instead, in an agent file or under `defaults`"
                )),
        );
        return;
    }
    let candidates: Vec<&str> = FACTORY_KEYS.iter().chain(SHARED_KEYS).copied().collect();
    let help = match keys::closest(key, &candidates) {
        Some(suggestion) => format!("did you mean `{suggestion}`?"),
        None => format!(
            "remove `{key}`, or rename it to a factory key; a key that starts with `x-` is ignored"
        ),
    };
    findings.push(
        source
            .finding(
                &codes::MW0410,
                format!("unknown factory key `{key}`"),
                range,
            )
            .help(help),
    );
}

fn list(keys: &[&str]) -> String {
    keys.iter()
        .map(|key| format!("`{key}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_names_follow_the_id_rule_with_a_longer_limit() {
        assert!(is_valid_name("acme-web"));
        assert!(is_valid_name(&format!("a{}", "b".repeat(31))));
        assert!(!is_valid_name(&format!("a{}", "b".repeat(32))));
        assert!(!is_valid_name("Acme"));
        assert!(!is_valid_name("1acme"));
        assert!(!is_valid_name("acme_web"));
        assert!(!is_valid_name(""));
    }

    #[test]
    fn the_factory_key_list_has_the_shared_keys() {
        assert!(keys::is_factory_key("name"));
        assert!(keys::is_factory_key("limits"));
        assert!(keys::is_factory_key("defaults"));
        assert!(!keys::is_factory_key("trigger"));
    }
}
