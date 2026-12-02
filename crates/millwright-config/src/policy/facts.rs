//! The values that policy rules test, read from the effective settings of a factory. A rule
//! sees the value after inheritance, so moving a setting between files cannot pass it.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use millwright_diag::{Location, SourceSpan};

use super::model::Observed;
use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::grammar::parse_amount;
use crate::graph::{Graph, gates, output_entry};
use crate::inherit::{EffectiveAgent, Layer, Plain, Setting, Value};
use crate::shape::{key_range, value_range};

/// A place in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The path that findings show.
    pub path: String,
    /// The byte range in the file.
    pub range: Range<usize>,
}

/// One value, and where it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The value.
    pub value: Observed,
    /// Where it is written, or the file that should have written it.
    pub at: Option<Place>,
    /// Whether no file wrote it, so the value is a built-in default or missing.
    pub unwritten: bool,
}

/// An agent file that opens a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    /// The `open-pr` output.
    pub at: Place,
    /// Whether every path from it to the end of the task passes an approval gate that waits
    /// for the merge or for an approval.
    pub guarded: bool,
}

/// The tested values of one agent file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentFacts {
    /// The agent id.
    pub id: String,
    /// `agent.provider`.
    pub provider: Seen,
    /// `agent.model`.
    pub model: Seen,
    /// `agent.limits.budget`.
    pub budget: Seen,
    /// The pull request that it opens, if any.
    pub pull_request: Option<PullRequest>,
}

/// Everything that the v0.1 policy fields read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The agents, in file name order.
    pub agents: Vec<AgentFacts>,
    /// `factory.limits.budget-per-day`.
    pub budget_per_day: Seen,
    texts: BTreeMap<String, String>,
}

impl Facts {
    /// A finding location for `place`.
    #[must_use]
    pub fn location(&self, place: &Place, label: &str) -> Location {
        let text = self.texts.get(&place.path).cloned().unwrap_or_default();
        Location::Source(
            SourceSpan::new(place.path.clone(), text, place.range.clone()).labelled(label),
        )
    }
}

/// Reads the facts of a factory that passed the earlier layers.
#[must_use]
pub(crate) fn collect(
    agents: &[AgentFile],
    effective: &[EffectiveAgent],
    factory: Option<&FactoryFile>,
    graph: &Graph,
) -> Facts {
    let guards = guard_table(effective);
    let mut texts: BTreeMap<String, String> = agents
        .iter()
        .map(|agent| (agent.source.path.clone(), agent.source.text.clone()))
        .collect();
    if let Some(factory) = factory {
        texts.insert(factory.source.path.clone(), factory.source.text.clone());
    }
    let agents = agents
        .iter()
        .zip(effective)
        .map(|(agent, settings)| AgentFacts {
            id: agent.id.clone(),
            provider: seen(agent, settings.get("provider"), observed_text, &texts),
            model: seen(agent, settings.get("model"), observed_text, &texts),
            budget: seen(agent, limit(settings, "budget"), observed_amount, &texts),
            pull_request: output_entry(agent, "open-pr").map(|entry| PullRequest {
                at: Place {
                    path: agent.source.path.clone(),
                    range: key_range(&agent.source, entry),
                },
                guarded: guarded(&agent.id, graph, &guards),
            }),
        })
        .collect();
    Facts {
        agents,
        budget_per_day: factory_budget(factory),
        texts,
    }
}

fn limit<'a>(effective: &'a EffectiveAgent, key: &str) -> Option<&'a Setting> {
    match effective.get("limits").map(|setting| &setting.value) {
        Some(Value::Map(items)) => items.iter().find(|setting| setting.key == key),
        _ => None,
    }
}

fn seen(
    agent: &AgentFile,
    setting: Option<&Setting>,
    read: fn(&Plain) -> Observed,
    texts: &BTreeMap<String, String>,
) -> Seen {
    match setting {
        Some(Setting {
            value: Value::Plain(plain),
            origin,
            ..
        }) if origin.layer != Layer::Builtin => Seen {
            value: read(plain),
            at: Some(Place {
                path: origin.path.clone(),
                range: through_value(
                    texts.get(&origin.path).map_or("", String::as_str),
                    &origin.range,
                ),
            }),
            unwritten: false,
        },
        Some(Setting {
            value: Value::Plain(plain),
            ..
        }) => Seen {
            value: read(plain),
            at: Some(opening(agent)),
            unwritten: true,
        },
        _ => Seen {
            value: Observed::Unset,
            at: Some(opening(agent)),
            unwritten: true,
        },
    }
}

/// The range from a key to the end of its scalar value, so a finding underlines `budget: 12usd`
/// rather than only `budget`.
pub(crate) fn through_value(text: &str, key: &Range<usize>) -> Range<usize> {
    let rest = text.get(key.end..).unwrap_or_default();
    let Some(after_colon) = rest.strip_prefix(':') else {
        return key.clone();
    };
    let value = after_colon.trim_start_matches([' ', '\t']);
    let skipped = rest.len() - value.len();
    let length = value.find([',', '}', '\n']).unwrap_or(value.len());
    let value = value.get(..length).unwrap_or_default().trim_end();
    key.start..key.end + skipped + value.len()
}

fn opening(agent: &AgentFile) -> Place {
    Place {
        path: agent.source.path.clone(),
        range: agent.source.opening.clone(),
    }
}

fn observed_text(plain: &Plain) -> Observed {
    match plain {
        Plain::Null => Observed::Unset,
        other => Observed::Text(other.to_string()),
    }
}

fn observed_amount(plain: &Plain) -> Observed {
    match plain {
        Plain::Text(text) if text == "none" => Observed::Unbounded,
        Plain::Text(text) => parse_amount(text).map_or(Observed::Unset, Observed::Amount),
        _ => Observed::Unset,
    }
}

fn factory_budget(factory: Option<&FactoryFile>) -> Seen {
    let Some(factory) = factory else {
        return Seen {
            value: Observed::Unset,
            at: None,
            unwritten: true,
        };
    };
    let written = factory
        .section("limits")
        .iter()
        .find(|entry| entry.key.value == "budget-per-day");
    match written {
        Some(entry) => {
            let plain = match &entry.value.value {
                crate::node::Node::Text(text) => Plain::Text(text.clone()),
                _ => Plain::Null,
            };
            Seen {
                value: observed_amount(&plain),
                at: Some(Place {
                    path: factory.source.path.clone(),
                    range: value_range(&factory.source, entry),
                }),
                unwritten: false,
            }
        }
        None => Seen {
            value: Observed::Unset,
            at: Some(Place {
                path: factory.source.path.clone(),
                range: factory.source.opening.clone(),
            }),
            unwritten: true,
        },
    }
}

/// For each agent, whether its `approval.before` and `approval.after` wait for a merge or an
/// approval of the pull request. These are the gates that `MW-S008` accepts.
#[derive(Clone, Copy, Default)]
struct Guard {
    before: bool,
    after: bool,
}

fn guard_table(effective: &[EffectiveAgent]) -> BTreeMap<&str, Guard> {
    effective
        .iter()
        .map(|agent| {
            let mut guard = Guard::default();
            for gate in gates(agent) {
                if matches!(gate.wait_for, "pr-merged" | "pr-approval") {
                    match gate.name {
                        "before" => guard.before = true,
                        _ => guard.after = true,
                    }
                }
            }
            (agent.id.as_str(), guard)
        })
        .collect()
}

/// Whether the task can end with `done` after `start` opened a pull request, without passing
/// a guarding gate. The walk follows every edge, because an agent that handles
/// `changes-requested` may end the task. A stage with no `done` edge ends the task when it
/// finishes with `done`.
fn guarded(start: &str, graph: &Graph, guards: &BTreeMap<&str, Guard>) -> bool {
    let guard = |id: &str| guards.get(id).copied().unwrap_or_default();
    if guard(start).after {
        return true;
    }
    let mut seen: BTreeSet<&str> = BTreeSet::from([start]);
    let mut pending = vec![start];
    while let Some(id) = pending.pop() {
        let leaving: Vec<_> = graph.valid_edges().filter(|edge| edge.from == id).collect();
        if !leaving.iter().any(|edge| edge.outcome == "done") {
            return false;
        }
        for edge in leaving {
            let next = edge.to.as_str();
            if !seen.insert(next) {
                continue;
            }
            let next_guard = guard(next);
            if !(next_guard.before || next_guard.after) {
                pending.push(next);
            }
        }
    }
    true
}
