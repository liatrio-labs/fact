//! The factory as the lint rules read it: the parsed files, the settings after inheritance,
//! the graph, and a few helpers for finding a setting and pointing a finding at it.

use std::collections::BTreeMap;
use std::ops::Range;

use millwright_diag::{CodeInfo, Diagnostic, Location, SourceSpan};

use super::context::{Context, Visibility};
use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::graph::Graph;
use crate::inherit::{EffectiveAgent, Layer, Plain, Setting, Value};
use crate::node::{Entry, Node};
use crate::policy::Facts;
use crate::policy::facts::{Place, through_value};
use crate::shape::{key_range, value_range};

/// A finding that a rule raised, with what a risk acceptance matches on.
#[derive(Debug)]
pub(super) struct Raised {
    pub rule: &'static CodeInfo,
    /// The agent that the finding is about, or `None` for a setting of the whole factory.
    pub agent: Option<String>,
    pub diagnostic: Diagnostic,
}

/// A value read from a file, and where it is written.
#[derive(Debug, Clone)]
pub(super) struct Found<T> {
    pub value: T,
    pub at: Place,
}

/// Which adapters of the first release the factory uses. A rule that belongs to one adapter
/// is skipped when the factory uses another. Today each kind has one adapter, so a factory
/// uses it unless `_factory.md` names a provider that mw does not have.
#[derive(Debug, Clone, Copy)]
pub(super) struct Adapters {
    pub github: bool,
    pub github_issues: bool,
    pub github_actions: bool,
}

/// One agent file with its settings after inheritance.
#[derive(Clone, Copy)]
pub(super) struct Member<'a> {
    pub agent: &'a AgentFile,
    pub effective: &'a EffectiveAgent,
}

pub(super) struct World<'a> {
    pub agents: &'a [AgentFile],
    pub effective: &'a [EffectiveAgent],
    pub factory: Option<&'a FactoryFile>,
    pub graph: &'a Graph,
    pub facts: &'a Facts,
    pub context: Context,
    pub adapters: Adapters,
    texts: BTreeMap<&'a str, &'a str>,
}

impl<'a> World<'a> {
    pub(super) fn new(
        agents: &'a [AgentFile],
        effective: &'a [EffectiveAgent],
        factory: Option<&'a FactoryFile>,
        graph: &'a Graph,
        facts: &'a Facts,
        context: Context,
    ) -> Self {
        let mut texts: BTreeMap<&str, &str> = agents
            .iter()
            .map(|agent| (agent.source.path.as_str(), agent.source.text.as_str()))
            .collect();
        if let Some(factory) = factory {
            texts.insert(factory.source.path.as_str(), factory.source.text.as_str());
        }
        let mut world = Self {
            agents,
            effective,
            factory,
            graph,
            facts,
            context,
            adapters: Adapters {
                github: true,
                github_issues: true,
                github_actions: true,
            },
            texts,
        };
        world.adapters = Adapters {
            github: world.provider_is(&["repository", "provider"], "github"),
            github_issues: world.provider_is(&["project-tool", "provider"], "github-issues"),
            github_actions: world.provider_is(&["events", "provider"], "github-actions"),
        };
        world
    }

    fn provider_is(&self, path: &[&str], name: &str) -> bool {
        self.factory_text(path)
            .is_none_or(|found| found.value == name)
    }

    pub(super) fn visibility(&self) -> Visibility {
        self.context.visibility
    }

    /// The agent files in file name order, each with its settings.
    pub(super) fn members(&self) -> impl Iterator<Item = Member<'a>> + use<'a> {
        self.agents
            .iter()
            .zip(self.effective)
            .map(|(agent, effective)| Member { agent, effective })
    }

    /// A finding that points at `place`.
    pub(super) fn finding(
        &self,
        code: &'static CodeInfo,
        summary: impl Into<String>,
        place: &Place,
    ) -> Diagnostic {
        Diagnostic::new(code, summary).at(self.location(place))
    }

    pub(super) fn location(&self, place: &Place) -> Location {
        let text = self.texts.get(place.path.as_str()).copied().unwrap_or("");
        Location::Source(SourceSpan::new(
            place.path.clone(),
            text,
            place.range.clone(),
        ))
    }

    /// `path:line:column` of `place`, for a note that names a second place.
    pub(super) fn describe(&self, place: &Place) -> String {
        let text = self.texts.get(place.path.as_str()).copied().unwrap_or("");
        let position = SourceSpan::new(place.path.clone(), text, place.range.clone()).position();
        format!("{}:{}:{}", place.path, position.line, position.column)
    }

    /// The text at `place`, as written.
    pub(super) fn excerpt(&self, place: &Place) -> &'a str {
        self.texts
            .get(place.path.as_str())
            .and_then(|text| text.get(place.range.clone()))
            .unwrap_or("")
    }

    /// The entry at a path of keys in `_factory.md`.
    pub(super) fn factory_entry(&self, path: &[&str]) -> Option<&'a Entry> {
        let factory = self.factory?;
        entry_at(&factory.entries, path)
    }

    /// The place of the value of an entry of `_factory.md`.
    pub(super) fn factory_value(&self, entry: &Entry) -> Option<Place> {
        let factory = self.factory?;
        Some(Place {
            path: factory.source.path.clone(),
            range: value_range(&factory.source, entry),
        })
    }

    /// The place of the key of an entry of `_factory.md`.
    pub(super) fn factory_key(&self, entry: &Entry) -> Option<Place> {
        let factory = self.factory?;
        Some(Place {
            path: factory.source.path.clone(),
            range: key_range(&factory.source, entry),
        })
    }

    /// A text setting of `_factory.md` and where its value is written.
    pub(super) fn factory_text(&self, path: &[&str]) -> Option<Found<String>> {
        let entry = self.factory_entry(path)?;
        let Node::Text(text) = &entry.value.value else {
            return None;
        };
        Some(Found {
            value: text.clone(),
            at: self.factory_value(entry)?,
        })
    }

    /// Where an effective setting is written, or `None` for a built-in value.
    pub(super) fn setting_place(&self, setting: &Setting) -> Option<Place> {
        if setting.origin.layer == Layer::Builtin {
            return None;
        }
        let text = self.texts.get(setting.origin.path.as_str())?;
        let key = &setting.origin.range;
        let range = flow_value(text, key).unwrap_or_else(|| through_value(text, key));
        Some(Place {
            path: setting.origin.path.clone(),
            range,
        })
    }

    /// The key of an entry of an agent file.
    pub(super) fn agent_key(agent: &AgentFile, entry: &Entry) -> Place {
        Place {
            path: agent.source.path.clone(),
            range: key_range(&agent.source, entry),
        }
    }
}

/// The range from a key to the end of a value written as a flow list or map on one line, such
/// as `tools: [Read, Grep]`. `None` for any other value.
fn flow_value(text: &str, key: &Range<usize>) -> Option<Range<usize>> {
    let rest = text.get(key.end..)?.strip_prefix(':')?;
    let value = rest.trim_start_matches([' ', '\t']);
    let open = value
        .chars()
        .next()
        .filter(|open| matches!(open, '[' | '{'))?;
    let close = if open == '[' { ']' } else { '}' };
    let mut depth = 0_usize;
    for (offset, character) in value.char_indices() {
        match character {
            '\n' => return None,
            character if character == open => depth += 1,
            character if character == close => {
                depth -= 1;
                if depth == 0 {
                    let skipped = rest.len() - value.len();
                    return Some(key.start..key.end + 1 + skipped + offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// The entry at a path of keys, through maps.
pub(super) fn entry_at<'e>(entries: &'e [Entry], path: &[&str]) -> Option<&'e Entry> {
    let (first, rest) = path.split_first()?;
    let entry = entries.iter().find(|entry| entry.key.value == *first)?;
    if rest.is_empty() {
        return Some(entry);
    }
    match &entry.value.value {
        Node::Map(inner) => entry_at(inner, rest),
        _ => None,
    }
}

/// The effective setting at a path of keys.
pub(super) fn setting<'e>(effective: &'e EffectiveAgent, path: &[&str]) -> Option<&'e Setting> {
    let (first, rest) = path.split_first()?;
    let mut current = effective.get(first)?;
    for key in rest {
        let Value::Map(inner) = &current.value else {
            return None;
        };
        current = inner.iter().find(|setting| setting.key == *key)?;
    }
    Some(current)
}

/// The text of a setting that holds one scalar.
pub(super) fn text_of(setting: &Setting) -> Option<&str> {
    match &setting.value {
        Value::Plain(Plain::Text(text)) => Some(text),
        _ => None,
    }
}

/// The effective text at a path of keys.
pub(super) fn text_at<'e>(effective: &'e EffectiveAgent, path: &[&str]) -> Option<&'e str> {
    setting(effective, path).and_then(text_of)
}

/// The items of a setting that holds a list.
pub(super) fn items_of(setting: &Setting) -> &[Plain] {
    match &setting.value {
        Value::Plain(Plain::List(items)) => items,
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_entries_have_no_path() {
        assert!(entry_at(&[], &["project-tool"]).is_none());
    }

    #[test]
    fn a_flow_list_is_underlined_whole() {
        let text = "tools: [Read, Grep]\ntrigger: intake";
        assert_eq!(flow_value(text, &(0..5)), Some(0..19));
        let nested = "x: { a: [1, 2], b: 3 } # note";
        assert_eq!(flow_value(nested, &(0..1)), Some(0..22));
    }

    #[test]
    fn a_scalar_or_a_broken_list_is_not_a_flow_value() {
        assert_eq!(flow_value("provider: cursor", &(0..8)), None);
        assert_eq!(flow_value("tools: [Read,\n Grep]", &(0..5)), None);
    }
}
