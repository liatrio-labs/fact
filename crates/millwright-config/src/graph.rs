//! Layer 5: the flow graph. Each agent file is a stage, and each `<id>.<outcome>` trigger is an
//! edge from the stage that finishes to the stage that starts. This module infers the graph
//! from the effective settings of every agent and applies the graph rules
//! (`docs/specs/0002-agent-files.md`, "Graph rules").
//!
//! Inference is a pure function of the stages, and it sorts them by id first, so the order of
//! the files never changes the graph or the findings.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::ops::Range;

use millwright_diag::{Diagnostic, codes};

use crate::agent::AgentFile;
use crate::capability::source_of;
use crate::factory::FactoryFile;
use crate::inherit::{EffectiveAgent, Layer, Origin, Plain, Setting, Value};
use crate::keys;
use crate::node::{Entry, Node};
use crate::shape::key_range;
use crate::trigger::{self, Kind, Trigger};

/// Every outcome a stage can end with.
pub const OUTCOMES: &[&str] = &[
    "done",
    "failed",
    "needs-info",
    "changes-requested",
    "rejected",
];

/// One agent file as the graph sees it.
#[derive(Debug)]
pub struct Stage<'a> {
    /// The parsed file.
    pub agent: &'a AgentFile,
    /// Its settings after inheritance.
    pub effective: &'a EffectiveAgent,
    /// The triggers that were well formed.
    pub triggers: Vec<Trigger>,
    trigger_key: Option<Range<usize>>,
}

impl<'a> Stage<'a> {
    /// Reads the triggers of an agent file.
    #[must_use]
    pub fn new(agent: &'a AgentFile, effective: &'a EffectiveAgent) -> Self {
        let entry = agent
            .entries
            .iter()
            .find(|entry| entry.key.value == "trigger");
        Self {
            agent,
            effective,
            triggers: entry.map_or_else(Vec::new, |entry| {
                trigger::parse(&agent.source, entry).triggers
            }),
            trigger_key: entry.map(|entry| key_range(&agent.source, entry)),
        }
    }

    fn id(&self) -> &str {
        &self.agent.id
    }

    fn file(&self) -> &str {
        file_name(&self.agent.source.path)
    }

    /// Where a finding about the file as a whole points: its `trigger` key, or the opening
    /// fence when it has none.
    fn trigger_at(&self) -> Range<usize> {
        self.trigger_key
            .clone()
            .unwrap_or_else(|| self.agent.source.opening.clone())
    }
}

/// A stage in the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vertex {
    /// The agent id.
    pub id: String,
    /// The path of the agent file.
    pub path: String,
    /// Whether `trigger: intake` is one of its triggers.
    pub intake: bool,
    /// Its `command`, `event`, and `schedule` triggers, for example `command /mw triage`.
    pub starts: Vec<String>,
    /// The outcomes the stage can end with, given its outputs and gates.
    pub outcomes: Vec<&'static str>,
}

/// Whether an edge names a stage and an outcome that exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// The source stage exists and can end with the outcome.
    Valid,
    /// No agent file has the source id.
    UnknownStage,
    /// The source stage cannot end with the outcome.
    UnknownOutcome,
}

/// One `<from>.<outcome>` trigger on the stage `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    /// The stage that finishes.
    pub from: String,
    /// The outcome that fires the edge.
    pub outcome: String,
    /// The stage that starts.
    pub to: String,
    /// How many times the edge may fire for one task, when bounded.
    pub max_loops: Option<u64>,
    /// Whether the edge names a real stage and outcome.
    pub state: State,
    /// Where the trigger is written, as a byte range in the file of `to`.
    pub at: Range<usize>,
}

/// The inferred graph. Vertices are sorted by id, and edges by `to`, `from`, and outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Graph {
    /// The stages.
    pub vertices: Vec<Vertex>,
    /// The edges, including the invalid ones.
    pub edges: Vec<Edge>,
}

impl Graph {
    /// The graph as plain text, for a digest: the stages and the edges without the places where
    /// they are written, so that a change of spacing or of a prompt does not change it and a
    /// change of trigger does.
    #[must_use]
    pub fn canonical(&self) -> String {
        let mut text = String::new();
        for vertex in &self.vertices {
            let _ = writeln!(
                text,
                "stage {} intake={} starts=[{}] outcomes=[{}]",
                vertex.id,
                vertex.intake,
                vertex.starts.join("|"),
                vertex.outcomes.join("|")
            );
        }
        for edge in &self.edges {
            let _ = writeln!(
                text,
                "edge {}.{} -> {} loops={} {:?}",
                edge.from,
                edge.outcome,
                edge.to,
                edge.max_loops
                    .map_or_else(|| "-".to_owned(), |max| max.to_string()),
                edge.state
            );
        }
        text
    }

    /// The stage with `id`.
    #[must_use]
    pub fn vertex(&self, id: &str) -> Option<&Vertex> {
        self.vertices.iter().find(|vertex| vertex.id == id)
    }

    /// The edges that name a real stage and outcome.
    pub fn valid_edges(&self) -> impl Iterator<Item = &Edge> {
        self.edges.iter().filter(|edge| edge.state == State::Valid)
    }
}

/// Infers the graph from the triggers of every stage.
#[must_use]
pub fn infer(stages: &[Stage<'_>]) -> Graph {
    let sorted = sorted(stages);
    let vertices: Vec<Vertex> = sorted
        .iter()
        .map(|stage| Vertex {
            id: stage.id().to_owned(),
            path: stage.agent.source.path.clone(),
            intake: stage.triggers.iter().any(|t| t.kind == Kind::Intake),
            starts: stage
                .triggers
                .iter()
                .filter_map(|trigger| match &trigger.kind {
                    Kind::Command(text) => Some(format!("command {text}")),
                    Kind::Event(text) => Some(format!("event {text}")),
                    Kind::Schedule(text) => Some(format!("schedule {text}")),
                    Kind::Intake | Kind::After { .. } => None,
                })
                .collect(),
            outcomes: outcomes_of(stage),
        })
        .collect();

    let mut edges: Vec<Edge> = Vec::new();
    for stage in &sorted {
        for trigger in &stage.triggers {
            let Kind::After {
                stage: from,
                outcome,
                max_loops,
            } = &trigger.kind
            else {
                continue;
            };
            let state = match vertices.iter().find(|vertex| &vertex.id == from) {
                None => State::UnknownStage,
                Some(vertex) if vertex.outcomes.contains(&outcome.as_str()) => State::Valid,
                Some(_) => State::UnknownOutcome,
            };
            let seen = edges.iter().any(|edge| {
                edge.to == stage.id() && &edge.from == from && &edge.outcome == outcome
            });
            if !seen {
                edges.push(Edge {
                    from: from.clone(),
                    outcome: outcome.clone(),
                    to: stage.id().to_owned(),
                    max_loops: *max_loops,
                    state,
                    at: trigger.at.clone(),
                });
            }
        }
    }
    edges.sort_by(|a, b| (&a.to, &a.from, &a.outcome).cmp(&(&b.to, &b.from, &b.outcome)));
    Graph { vertices, edges }
}

fn sorted<'s, 'a>(stages: &'s [Stage<'a>]) -> Vec<&'s Stage<'a>> {
    let mut sorted: Vec<&Stage<'a>> = stages.iter().collect();
    sorted.sort_by(|a, b| a.id().cmp(b.id()));
    sorted
}

/// Infers the graph and applies the graph rules.
#[must_use]
pub fn analyze(stages: &[Stage<'_>], factory: Option<&FactoryFile>) -> (Graph, Vec<Diagnostic>) {
    let graph = infer(stages);
    let mut findings = Vec::new();
    let sorted = sorted(stages);
    let by_id: BTreeMap<&str, &Stage<'_>> =
        sorted.iter().map(|stage| (stage.id(), *stage)).collect();

    intake(&sorted, &mut findings);
    invalid_edges(&graph, &by_id, &mut findings);
    races(&graph, &by_id, &mut findings);
    orphans(&graph, &by_id, &mut findings);
    unbounded_cycles(&graph, &by_id, &mut findings);
    unhelpful_endings(&graph, &sorted, factory, &mut findings);
    cycles_without_limits(&graph, &by_id, factory, &mut findings);
    (graph, findings)
}

/// `MW0401`: exactly one stage has `trigger: intake`. A second one is reported here, not as a
/// race (`MW0404`), so that it is reported once.
fn intake(stages: &[&Stage<'_>], findings: &mut Vec<Diagnostic>) {
    let intakes: Vec<(&Stage<'_>, &Trigger)> = stages
        .iter()
        .filter_map(|stage| {
            stage
                .triggers
                .iter()
                .find(|trigger| trigger.kind == Kind::Intake)
                .map(|trigger| (*stage, trigger))
        })
        .collect();
    match intakes.split_first() {
        None => findings.push(
            Diagnostic::new(&codes::MW0401, "no agent file has `trigger: intake`")
                .help("set `trigger: intake` on the first stage; a task enters the factory there"),
        ),
        Some((first, rest)) => {
            for (stage, trigger) in rest {
                findings.push(
                    stage
                        .agent
                        .source
                        .finding(
                            &codes::MW0401,
                            format!("`{}` is a second agent with `trigger: intake`", stage.id()),
                            trigger.at.clone(),
                        )
                        .note(format!("`{}` has `trigger: intake` too", first.0.file()))
                        .help("keep `trigger: intake` on one agent, and start the others from `<agent>.<outcome>`"),
                );
            }
        }
    }
}

/// `MW0402` and `MW0403`: every trigger names a stage that exists and an outcome it can end
/// with.
fn invalid_edges(
    graph: &Graph,
    by_id: &BTreeMap<&str, &Stage<'_>>,
    findings: &mut Vec<Diagnostic>,
) {
    for edge in &graph.edges {
        let Some(stage) = by_id.get(edge.to.as_str()) else {
            continue;
        };
        let source = &stage.agent.source;
        match edge.state {
            State::Valid => {}
            State::UnknownStage => {
                let ids: Vec<&str> = graph.vertices.iter().map(|v| v.id.as_str()).collect();
                let help = match keys::closest(&edge.from, &ids) {
                    Some(id) => format!(
                        "did you mean `{id}.{}`? ({})",
                        edge.outcome,
                        graph.vertex(id).map_or("", |vertex| vertex.path.as_str())
                    ),
                    None => format!("the agents are: {}", ids.join(", ")),
                };
                findings.push(
                    source
                        .finding(
                            &codes::MW0402,
                            format!("unknown agent `{}` in trigger", edge.from),
                            edge.at.clone(),
                        )
                        .help(help),
                );
            }
            State::UnknownOutcome => {
                let Some(from) = graph.vertex(&edge.from) else {
                    continue;
                };
                let help = if !OUTCOMES.contains(&edge.outcome.as_str()) {
                    match keys::closest(&edge.outcome, OUTCOMES) {
                        Some(outcome) => format!("did you mean `{}.{outcome}`?", from.id),
                        None => format!("the outcomes are: {}", OUTCOMES.join(", ")),
                    }
                } else if edge.outcome == "changes-requested" {
                    format!(
                        "give `{}` a `review` output, or an `approval.after` with `wait-for: pr-approval`, so that it can end with `changes-requested`",
                        from.id
                    )
                } else {
                    format!(
                        "add an `approval` gate to `{}`; only an approver can reject",
                        from.id
                    )
                };
                findings.push(
                    source
                        .finding(
                            &codes::MW0403,
                            format!("`{}` cannot end with `{}`", from.id, edge.outcome),
                            edge.at.clone(),
                        )
                        .note(format!(
                            "`{}` can end with: {}",
                            from.id,
                            from.outcomes.join(", ")
                        ))
                        .help(help),
                );
            }
        }
    }
}

/// `MW0404`: no two stages are triggered by the same outcome. The stage that sorts first keeps
/// the trigger, and each later one is reported.
fn races(graph: &Graph, by_id: &BTreeMap<&str, &Stage<'_>>, findings: &mut Vec<Diagnostic>) {
    let mut owners: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    for edge in graph.valid_edges() {
        let key = (edge.from.as_str(), edge.outcome.as_str());
        match owners.get(&key) {
            None => {
                owners.insert(key, edge.to.as_str());
            }
            Some(first) => {
                let (Some(stage), Some(owner)) = (by_id.get(edge.to.as_str()), by_id.get(first))
                else {
                    continue;
                };
                findings.push(
                    stage
                        .agent
                        .source
                        .finding(
                            &codes::MW0404,
                            format!(
                                "`{}` and `{first}` are both triggered by `{}.{}`",
                                edge.to, edge.from, edge.outcome
                            ),
                            edge.at.clone(),
                        )
                        .note(format!("`{}` has the same trigger", owner.file()))
                        .help("v1 has no parallel stages, so both would start on one task; give one of them a different trigger"),
                );
            }
        }
    }
}

/// `MW0405`: every stage is reachable from a stage that starts on its own, or starts on its
/// own. Edges that were already reported as invalid are not reported again as orphans.
fn orphans(graph: &Graph, by_id: &BTreeMap<&str, &Stage<'_>>, findings: &mut Vec<Diagnostic>) {
    if !graph.vertices.iter().any(|vertex| vertex.intake) {
        return;
    }
    let adjacency = adjacency(graph.valid_edges());
    let mut reached: BTreeSet<&str> = BTreeSet::new();
    for vertex in &graph.vertices {
        if vertex.intake || !vertex.starts.is_empty() {
            reached.insert(vertex.id.as_str());
            reached.extend(reachable(&vertex.id, &adjacency));
        }
    }
    for vertex in &graph.vertices {
        let broken = graph
            .edges
            .iter()
            .any(|edge| edge.to == vertex.id && edge.state != State::Valid);
        if reached.contains(vertex.id.as_str()) || broken {
            continue;
        }
        let Some(stage) = by_id.get(vertex.id.as_str()) else {
            continue;
        };
        findings.push(
            stage
                .agent
                .source
                .finding(
                    &codes::MW0405,
                    format!("`{}` is never started", vertex.id),
                    stage.trigger_at(),
                )
                .note("no path of triggers leads to it from `intake`, and it has no `command`, `event`, or `schedule` trigger")
                .help(format!(
                    "trigger it from a stage that runs, add a `command`, `event`, or `schedule` trigger, or remove `{}`",
                    stage.file()
                )),
        );
    }
}

/// `MW0406`: every cycle has an edge with `max-loops`. A cycle with none is a cycle in the
/// edges that have no bound, so one finding is made for each group of stages that loop
/// together.
fn unbounded_cycles(
    graph: &Graph,
    by_id: &BTreeMap<&str, &Stage<'_>>,
    findings: &mut Vec<Diagnostic>,
) {
    let adjacency = adjacency(graph.valid_edges().filter(|edge| edge.max_loops.is_none()));
    let reach = reach_all(graph, &adjacency);
    let mut done: BTreeSet<&str> = BTreeSet::new();
    for vertex in &graph.vertices {
        let id = vertex.id.as_str();
        if done.contains(id) || !reach.get(id).is_some_and(|set| set.contains(id)) {
            continue;
        }
        for member in graph.vertices.iter().map(|v| v.id.as_str()) {
            let together = reach.get(id).is_some_and(|set| set.contains(member))
                && reach.get(member).is_some_and(|set| set.contains(id));
            if together {
                done.insert(member);
            }
        }
        let Some(path) = cycle_through(id, &adjacency) else {
            continue;
        };
        let (Some(closing), Some(stage)) = (path.last(), by_id.get(id)) else {
            continue;
        };
        findings.push(
            stage
                .agent
                .source
                .finding(
                    &codes::MW0406,
                    format!(
                        "trigger cycle {} has no `max-loops`",
                        cycle_names(id, &path)
                    ),
                    closing.at.clone(),
                )
                .note(format!("the cycle runs through {}", edge_list(&path)))
                .help(format!(
                    "bound one edge: in `{}`, write that trigger as `{{ on: {}.{}, max-loops: 3 }}`",
                    stage.file(),
                    closing.from,
                    closing.outcome
                )),
        );
    }
}

/// `MW0408`: an outcome that ends badly. A stage that can request changes needs a stage that
/// handles it, and a wait for a merged pull request needs an `open-pr` output before it.
fn unhelpful_endings(
    graph: &Graph,
    stages: &[&Stage<'_>],
    factory: Option<&FactoryFile>,
    findings: &mut Vec<Diagnostic>,
) {
    for stage in stages {
        let Some(vertex) = graph.vertex(stage.id()) else {
            continue;
        };
        let gates = gates(stage.effective);

        let handled = graph
            .valid_edges()
            .any(|edge| edge.from == vertex.id && edge.outcome == "changes-requested");
        if vertex.outcomes.contains(&"changes-requested") && !handled {
            let at = output_entry(stage.agent, "review")
                .map(|entry| (&stage.agent.source, key_range(&stage.agent.source, entry)))
                .or_else(|| {
                    gates
                        .iter()
                        .find(|gate| gate.name == "after" && gate.wait_for == "pr-approval")
                        .and_then(|gate| {
                            source_of(&gate.origin.layer, stage.agent, factory)
                                .map(|source| (source, gate.origin.range.clone()))
                        })
                });
            if let Some((source, range)) = at {
                findings.push(
                    source
                        .finding(
                            &codes::MW0408,
                            format!(
                                "`{}` can request changes, but no agent is triggered by `{}.changes-requested`",
                                vertex.id, vertex.id
                            ),
                            range,
                        )
                        .note("an unhandled `changes-requested` fails the task with reason `unhandled-changes`")
                        .help(format!(
                            "add an agent with `trigger: {}.changes-requested`, for example one that fixes what the review found",
                            vertex.id
                        )),
                );
            }
        }

        for gate in gates.iter().filter(|gate| gate.wait_for == "pr-merged") {
            let mut before = ancestors(stage.id(), graph);
            if gate.name == "after" {
                before.insert(stage.id());
            }
            let has_pr = before.iter().any(|id| {
                stages.iter().any(|other| {
                    other.id() == *id && output_entry(other.agent, "open-pr").is_some()
                })
            });
            if has_pr {
                continue;
            }
            let Some(source) = source_of(&gate.origin.layer, stage.agent, factory) else {
                continue;
            };
            findings.push(
                source
                    .finding(
                        &codes::MW0408,
                        format!(
                            "`{}` waits for a merged pull request, but no stage up to it has an `open-pr` output",
                            vertex.id
                        ),
                        gate.origin.range.clone(),
                    )
                    .help("add an `open-pr` output to the stage that writes the change, or choose another `wait-for`"),
            );
        }
    }
}

/// `MW0412`: a stage in a trigger cycle has no limits that the team set, or has one set to
/// `none`. Built-in defaults do not count as team-set.
fn cycles_without_limits(
    graph: &Graph,
    by_id: &BTreeMap<&str, &Stage<'_>>,
    factory: Option<&FactoryFile>,
    findings: &mut Vec<Diagnostic>,
) {
    let adjacency = adjacency(graph.valid_edges());
    let reach = reach_all(graph, &adjacency);
    for vertex in &graph.vertices {
        let id = vertex.id.as_str();
        if !reach.get(id).is_some_and(|set| set.contains(id)) {
            continue;
        }
        let (Some(stage), Some(path)) = (by_id.get(id), cycle_through(id, &adjacency)) else {
            continue;
        };
        let names = cycle_names(id, &path);
        let limits = limits_of(stage.effective);
        if let Some(none) = limits.iter().find(|limit| is_none(limit)) {
            if let Some(source) = source_of(&none.origin.layer, stage.agent, factory) {
                findings.push(
                    source
                        .finding(
                            &codes::MW0412,
                            format!(
                                "trigger cycle {names} has `limits.{}: none` in `{}`",
                                none.key,
                                stage.id()
                            ),
                            none.origin.range.clone(),
                        )
                        .help("set a real value; a cycle of agents that run unbounded can spend without end"),
                );
            }
        } else if limits
            .iter()
            .all(|limit| limit.origin.layer == Layer::Builtin)
        {
            let source = &stage.agent.source;
            let defaults: Vec<String> = limits
                .iter()
                .map(|limit| match &limit.value {
                    Value::Plain(plain) => format!("{} {plain}", limit.key),
                    Value::Map(_) => limit.key.clone(),
                })
                .collect();
            let (who, verb, help) = if factory.is_some() {
                (
                    format!("`{}` and `_factory.md`", stage.file()),
                    "set",
                    format!(
                        "set `limits` in `{}`, or `defaults.limits` in `_factory.md`",
                        stage.file()
                    ),
                )
            } else {
                (
                    format!("`{}`", stage.file()),
                    "sets",
                    format!("set `limits` in `{}`", stage.file()),
                )
            };
            findings.push(
                source
                    .finding(
                        &codes::MW0412,
                        format!("trigger cycle {names} has an agent without team-set limits"),
                        source.opening.clone(),
                    )
                    .note(format!(
                        "{who} {verb} no `limits`; built-in defaults apply ({})",
                        defaults.join(", ")
                    ))
                    .help(help),
            );
        }
    }
}

type Adjacency<'g> = BTreeMap<&'g str, Vec<&'g Edge>>;

fn adjacency<'g>(edges: impl Iterator<Item = &'g Edge>) -> Adjacency<'g> {
    let mut map: Adjacency<'g> = BTreeMap::new();
    for edge in edges {
        map.entry(edge.from.as_str()).or_default().push(edge);
    }
    map
}

/// The stages that `start` leads to through one or more edges. It contains `start` only when
/// `start` is on a cycle.
fn reachable<'g>(start: &str, adjacency: &Adjacency<'g>) -> BTreeSet<&'g str> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        for edge in adjacency.get(node).into_iter().flatten() {
            if seen.insert(edge.to.as_str()) {
                queue.push_back(edge.to.as_str());
            }
        }
    }
    seen
}

/// The stages with a path of edges to `start`. It contains `start` only when `start` is on a
/// cycle.
fn ancestors<'g>(start: &str, graph: &'g Graph) -> BTreeSet<&'g str> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        for edge in graph.valid_edges().filter(|edge| edge.to == node) {
            if seen.insert(edge.from.as_str()) {
                queue.push_back(edge.from.as_str());
            }
        }
    }
    seen
}

fn reach_all<'g>(
    graph: &'g Graph,
    adjacency: &Adjacency<'g>,
) -> BTreeMap<&'g str, BTreeSet<&'g str>> {
    graph
        .vertices
        .iter()
        .map(|vertex| (vertex.id.as_str(), reachable(&vertex.id, adjacency)))
        .collect()
}

/// The shortest cycle that starts and ends at `start`, as its edges in order.
fn cycle_through<'g>(start: &str, adjacency: &Adjacency<'g>) -> Option<Vec<&'g Edge>> {
    let mut queue: VecDeque<Vec<&'g Edge>> = adjacency
        .get(start)
        .into_iter()
        .flatten()
        .map(|edge| vec![*edge])
        .collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    while let Some(path) = queue.pop_front() {
        let last = path.last()?;
        if last.to == start {
            return Some(path);
        }
        if !seen.insert(last.to.as_str()) {
            continue;
        }
        for edge in adjacency.get(last.to.as_str()).into_iter().flatten() {
            let mut next = path.clone();
            next.push(edge);
            queue.push_back(next);
        }
    }
    None
}

fn cycle_names(start: &str, path: &[&Edge]) -> String {
    let mut names = vec![start.to_owned()];
    names.extend(path.iter().map(|edge| edge.to.clone()));
    names.join(" → ")
}

fn edge_list(path: &[&Edge]) -> String {
    path.iter()
        .map(|edge| format!("`{}.{}` starting `{}`", edge.from, edge.outcome, edge.to))
        .collect::<Vec<_>>()
        .join(", then ")
}

/// A human gate: `approval.before` or `approval.after`.
pub(crate) struct Gate<'a> {
    pub(crate) name: &'static str,
    pub(crate) wait_for: &'a str,
    origin: &'a Origin,
}

pub(crate) fn gates(effective: &EffectiveAgent) -> Vec<Gate<'_>> {
    let Some(approval) = effective.get("approval") else {
        return Vec::new();
    };
    let Value::Map(inner) = &approval.value else {
        return Vec::new();
    };
    ["before", "after"]
        .into_iter()
        .filter_map(|name| {
            let gate = inner.iter().find(|setting| setting.key == name)?;
            let wait = match &gate.value {
                Value::Map(items) => items.iter().find(|setting| setting.key == "wait-for"),
                Value::Plain(_) => None,
            };
            Some(match wait {
                Some(Setting {
                    value: Value::Plain(Plain::Text(text)),
                    origin,
                    ..
                }) => Gate {
                    name,
                    wait_for: text.as_str(),
                    origin,
                },
                _ => Gate {
                    name,
                    wait_for: "command",
                    origin: &gate.origin,
                },
            })
        })
        .collect()
}

/// The outcomes a stage can end with. `done`, `failed`, and `needs-info` always; a review or
/// a pull request approval can request changes; a gate lets an approver reject.
fn outcomes_of(stage: &Stage<'_>) -> Vec<&'static str> {
    let gates = gates(stage.effective);
    let mut outcomes = vec!["done", "failed", "needs-info"];
    let approves_pull_requests = gates
        .iter()
        .any(|gate| gate.name == "after" && gate.wait_for == "pr-approval");
    if output_entry(stage.agent, "review").is_some() || approves_pull_requests {
        outcomes.push("changes-requested");
    }
    if !gates.is_empty() {
        outcomes.push("rejected");
    }
    outcomes
}

/// The entry of an output kind in the agent's own `outputs`, which is never inherited.
pub(crate) fn output_entry<'a>(agent: &'a AgentFile, kind: &str) -> Option<&'a Entry> {
    let outputs = agent
        .entries
        .iter()
        .find(|entry| entry.key.value == "outputs")?;
    let Node::Map(kinds) = &outputs.value.value else {
        return None;
    };
    kinds.iter().find(|entry| {
        entry.key.value == kind
            && !matches!(&entry.value.value, Node::Other(serde_json::Value::Null))
    })
}

fn limits_of(effective: &EffectiveAgent) -> &[Setting] {
    match effective.get("limits").map(|setting| &setting.value) {
        Some(Value::Map(items)) => items,
        _ => &[],
    }
}

fn is_none(setting: &Setting) -> bool {
    matches!(&setting.value, Value::Plain(Plain::Text(text)) if text == "none")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
