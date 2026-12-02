//! A `profile` must name a profile that `_factory.md` defines under `profiles`.

use millwright_diag::{Diagnostic, codes};

use crate::agent::AgentFile;
use crate::factory::{FACTORY_FILE, FactoryFile};
use crate::inherit::{EffectiveAgent, ProfileUse};
use crate::keys;
use crate::node::{Entry, Node};
use crate::parse::position;
use crate::source::Source;

/// `MW0204`, when the agent selects a profile that is not defined. The profile is selected in
/// the agent file or, when the file selects none, by `defaults.profile`.
#[must_use]
pub(crate) fn unresolved_profile(
    agent: &AgentFile,
    factory: Option<&FactoryFile>,
    effective: &EffectiveAgent,
) -> Option<Diagnostic> {
    let ProfileUse::Missing(name) = &effective.profile else {
        return None;
    };
    let (source, entry) = selecting_entry(agent, factory, name)?;
    let defined: Vec<&str> = factory
        .map(|factory| {
            factory
                .section("profiles")
                .iter()
                .map(|profile| profile.key.value.as_str())
                .collect()
        })
        .unwrap_or_default();
    let range = source.value_range(position(&entry.value.referenced));
    let finding = source.finding(
        &codes::MW0204,
        format!("profile `{name}` is not defined"),
        range,
    );
    Some(if factory.is_none() {
        finding.help(format!(
            "there is no `{FACTORY_FILE}`; define `profiles.{name}` there, or remove `profile`"
        ))
    } else if let Some(suggestion) = keys::closest(name, &defined) {
        finding.help(format!("did you mean `{suggestion}`?"))
    } else if defined.is_empty() {
        finding.help(format!(
            "`{FACTORY_FILE}` defines no profiles; add `profiles.{name}`, or remove `profile`"
        ))
    } else {
        finding.help(format!(
            "`{FACTORY_FILE}` defines these profiles: {}",
            defined.join(", ")
        ))
    })
}

fn selecting_entry<'a>(
    agent: &'a AgentFile,
    factory: Option<&'a FactoryFile>,
    name: &str,
) -> Option<(&'a Source, &'a Entry)> {
    let names = |entry: &&Entry| {
        entry.key.value == "profile"
            && matches!(&entry.value.value, Node::Text(text) if text == name)
    };
    agent
        .entries
        .iter()
        .find(names)
        .map(|entry| (&agent.source, entry))
        .or_else(|| {
            let factory = factory?;
            factory
                .section("defaults")
                .iter()
                .find(names)
                .map(|entry| (&factory.source, entry))
        })
}
