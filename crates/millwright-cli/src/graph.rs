//! `mw graph`: the flow graph inferred from the agent files (`docs/specs/0003-cli-ux.md`).
//!
//! The graph is drawn once the checks of layers 1 to 4 pass. Graph-rule errors do not hide it:
//! invalid edges are drawn dashed and red, and the findings go to stderr.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write;

use millwright_config::graph::{Edge, Graph, State, Vertex};
use millwright_config::inherit::{EffectiveAgent, Plain, Row, Value};
use millwright_config::resolve_with;
use millwright_diag::{Diagnostic, codes};
use serde::Serialize;

use crate::cli::{GlobalArgs, GraphArgs, GraphFormat};
use crate::output::Output;
use crate::validate;

/// Exit code for a factory directory that is invalid (spec 0003, exit code 3).
const INVALID_DIRECTORY: u8 = 3;

/// Run `mw graph` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    args: &GraphArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let format = if global.json {
        GraphFormat::Json
    } else {
        args.format
    };
    let (label, files) = match validate::discover(global) {
        Ok(found) => found,
        Err((_, diagnostic)) => {
            output.diagnostic(&diagnostic);
            return INVALID_DIRECTORY;
        }
    };

    let resolved = resolve_with(&files, &validate::lint_context(None));
    for finding in &resolved.report.findings {
        output.diagnostic(finding);
    }
    let code = if resolved.report.errors() > 0 {
        INVALID_DIRECTORY
    } else {
        0
    };
    let Some(graph) = &resolved.graph else {
        return code;
    };

    let view = View::new(graph, &resolved.agents, args.intent, args.settings);
    let body = match format {
        GraphFormat::Text => text(&view, &label),
        GraphFormat::Mermaid => mermaid(&view),
        GraphFormat::Dot => dot(&view),
        GraphFormat::Json => match json(&view, &label) {
            Ok(document) => document,
            Err(error) => {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "could not write the graph as JSON")
                        .note(error.to_string()),
                );
                return 1;
            }
        },
    };

    match &args.out {
        Some(path) => {
            if let Err(error) = fs::write(path, format!("{body}\n")) {
                output.diagnostic(
                    &Diagnostic::new(
                        &codes::MW0003,
                        format!("could not write the graph to `{}`", path.display()),
                    )
                    .note(error.to_string()),
                );
                return 1;
            }
        }
        None => output.result(&body),
    }
    code
}

/// One stage with the settings that the drawings show.
struct Stage<'a> {
    vertex: &'a Vertex,
    description: Option<String>,
    intent: Option<String>,
    provider: Option<String>,
    rows: Vec<Row>,
}

impl Stage<'_> {
    /// Each output kind the stage may write with its `max`; a kind that omits `max` allows one.
    fn outputs(&self) -> Vec<(&str, &str)> {
        let mut kinds: Vec<(&str, &str)> = Vec::new();
        for row in &self.rows {
            let Some(rest) = row.key.strip_prefix("outputs.") else {
                continue;
            };
            let (kind, field) = match rest.split_once('.') {
                Some((kind, field)) => (kind, Some(field)),
                None => (rest, None),
            };
            let position = kinds.iter().position(|(known, _)| *known == kind);
            match (position, field) {
                (Some(at), Some("max")) => kinds[at].1 = row.value.as_str(),
                (None, Some("max")) => kinds.push((kind, row.value.as_str())),
                (None, _) => kinds.push((kind, "1")),
                (Some(_), _) => {}
            }
        }
        kinds
    }

    fn limits(&self) -> Vec<(&str, &str)> {
        self.rows
            .iter()
            .filter_map(|row| {
                let name = row.key.strip_prefix("limits.")?;
                Some((name, row.value.as_str()))
            })
            .collect()
    }

    fn rows_under(&self, prefix: &str) -> Vec<String> {
        self.rows
            .iter()
            .filter(|row| row.key.starts_with(prefix))
            .map(|row| format!("{} = {}", row.key, row.value))
            .collect()
    }
}

/// The graph with the settings of each stage, ready to draw.
struct View<'a> {
    graph: &'a Graph,
    stages: Vec<Stage<'a>>,
    intent: bool,
    settings: bool,
}

impl<'a> View<'a> {
    fn new(graph: &'a Graph, agents: &[EffectiveAgent], intent: bool, settings: bool) -> Self {
        let stages = graph
            .vertices
            .iter()
            .map(|vertex| {
                let agent = agents.iter().find(|agent| agent.id == vertex.id);
                Stage {
                    vertex,
                    description: agent.and_then(|agent| text_of(agent, "description")),
                    intent: agent.and_then(|agent| text_of(agent, "intent")),
                    provider: agent.and_then(|agent| text_of(agent, "provider")),
                    rows: agent.map_or_else(Vec::new, EffectiveAgent::rows),
                }
            })
            .collect();
        Self {
            graph,
            stages,
            intent,
            settings,
        }
    }

    fn targets(&self, from: &str, outcome: &str) -> Vec<&Edge> {
        self.graph
            .valid_edges()
            .filter(|edge| edge.from == from && edge.outcome == outcome)
            .collect()
    }
}

/// The text of a setting as written, without the quotes that `Display` adds to some strings.
fn text_of(agent: &EffectiveAgent, key: &str) -> Option<String> {
    match &agent.get(key)?.value {
        Value::Plain(Plain::Text(text)) => Some(text.clone()),
        Value::Plain(plain) => Some(plain.to_string()),
        Value::Map(_) => None,
    }
}

fn text(view: &View<'_>, label: &str) -> String {
    let mut out = format!("{} agents in {label}\n", view.stages.len());
    for stage in &view.stages {
        out.push('\n');
        let vertex = stage.vertex;
        let _ = writeln!(
            out,
            "{}: {}",
            vertex.id,
            stage.description.as_deref().unwrap_or("(no description)")
        );
        if view.intent
            && let Some(intent) = &stage.intent
        {
            let _ = writeln!(out, "  intent:    {intent}");
        }
        let _ = writeln!(out, "  starts:    {}", starts_text(view, stage));
        if let Some(provider) = &stage.provider {
            let _ = writeln!(out, "  provider:  {provider}");
        }
        let outputs = stage.outputs();
        if !outputs.is_empty() {
            let text: Vec<String> = outputs
                .iter()
                .map(|(kind, max)| format!("{kind} ≤{max}"))
                .collect();
            let _ = writeln!(out, "  outputs:   {}", text.join(", "));
        }
        let limits = stage.limits();
        if !limits.is_empty() {
            let text: Vec<String> = limits
                .iter()
                .map(|(name, value)| format!("{name} {value}"))
                .collect();
            let _ = writeln!(out, "  limits:    {}", text.join(", "));
        }
        for gate in stage.rows_under("approval.") {
            let _ = writeln!(out, "  gate:      {gate}");
        }
        for hook in stage.rows_under("hooks.") {
            let _ = writeln!(out, "  hook:      {hook}");
        }
        for outcome in &vertex.outcomes {
            let targets = view.targets(&vertex.id, outcome);
            let ends = if targets.is_empty() {
                "end".to_owned()
            } else {
                targets
                    .iter()
                    .map(|edge| match edge.max_loops {
                        Some(loops) => format!("{} (max {loops} loops)", edge.to),
                        None => edge.to.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(out, "  {outcome} → {ends}");
        }
        if view.settings {
            let _ = writeln!(out, "  settings:");
            for row in &stage.rows {
                let _ = writeln!(out, "    {} = {}  ({})", row.key, row.value, row.origin);
            }
        }
    }
    out.trim_end().to_owned()
}

/// The triggers that start a stage: `intake`, command, event, and schedule triggers, then the
/// edges into it. An invalid edge says why it is invalid.
fn starts_text(view: &View<'_>, stage: &Stage<'_>) -> String {
    let vertex = stage.vertex;
    let mut starts = Vec::new();
    if vertex.intake {
        starts.push("intake".to_owned());
    }
    starts.extend(vertex.starts.iter().cloned());
    for edge in view.graph.edges.iter().filter(|edge| edge.to == vertex.id) {
        starts.push(edge_trigger(edge));
    }
    if starts.is_empty() {
        "nothing (no trigger)".to_owned()
    } else {
        starts.join(", ")
    }
}

fn edge_trigger(edge: &Edge) -> String {
    let base = format!("{}.{}", edge.from, edge.outcome);
    match (edge.state, edge.max_loops) {
        (State::Valid, None) => base,
        (State::Valid, Some(loops)) => format!("{base} (max {loops} loops)"),
        (State::UnknownStage, _) => format!("{base} (invalid: no such stage)"),
        (State::UnknownOutcome, _) => {
            format!(
                "{base} (invalid: {} cannot end with {})",
                edge.from, edge.outcome
            )
        }
    }
}

/// Mermaid flowchart, left to right. Invalid edges are dashed and red.
fn mermaid(view: &View<'_>) -> String {
    let mut out = String::from("flowchart LR\n");
    let mut declared_unknown: Vec<&str> = Vec::new();
    for stage in &view.stages {
        let vertex = stage.vertex;
        let _ = writeln!(
            out,
            "  {}[\"{}\"]",
            stage_node(&vertex.id),
            mermaid_label(&label_with_description(
                &vertex.id,
                stage.description.as_deref()
            ))
        );
    }
    let mut starts = 0;
    for stage in &view.stages {
        let vertex = stage.vertex;
        if vertex.intake {
            let _ = writeln!(
                out,
                "  t{starts}([\"intake\"]) --> {}",
                stage_node(&vertex.id)
            );
            starts += 1;
        }
        for start in &vertex.starts {
            let _ = writeln!(
                out,
                "  t{starts}([\"{}\"]) --> {}",
                mermaid_label(start),
                stage_node(&vertex.id)
            );
            starts += 1;
        }
    }
    for edge in &view.graph.edges {
        let label = edge_label(edge);
        match edge.state {
            State::Valid => {
                let _ = writeln!(
                    out,
                    "  {} -->|\"{}\"| {}",
                    stage_node(&edge.from),
                    mermaid_label(&label),
                    stage_node(&edge.to)
                );
            }
            State::UnknownStage | State::UnknownOutcome => {
                let source = if edge.state == State::UnknownStage {
                    let node = unknown_node(&edge.from);
                    if !declared_unknown.contains(&edge.from.as_str()) {
                        declared_unknown.push(&edge.from);
                        let _ = writeln!(
                            out,
                            "  {node}[\"{} (no such stage)\"]:::invalid",
                            mermaid_label(&edge.from)
                        );
                    }
                    node
                } else {
                    stage_node(&edge.from)
                };
                let _ = writeln!(
                    out,
                    "  {source} -.->|\"{}\"| {}",
                    mermaid_label(&label),
                    stage_node(&edge.to)
                );
            }
        }
    }
    if !declared_unknown.is_empty() {
        out.push_str("  classDef invalid stroke:#b00020,color:#b00020\n");
    }
    out.trim_end().to_owned()
}

fn stage_node(id: &str) -> String {
    format!("n_{}", sanitize(id))
}

fn unknown_node(id: &str) -> String {
    format!("u_{}", sanitize(id))
}

fn sanitize(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn mermaid_label(text: &str) -> String {
    text.replace('"', "#quot;")
}

fn label_with_description(id: &str, description: Option<&str>) -> String {
    match description {
        Some(description) => format!("{id}<br/>{description}"),
        None => id.to_owned(),
    }
}

fn edge_label(edge: &Edge) -> String {
    match (edge.state, edge.max_loops) {
        (State::Valid, None) => edge.outcome.clone(),
        (State::Valid, Some(loops)) => format!("{} (max {loops})", edge.outcome),
        _ => format!("{} (invalid)", edge.outcome),
    }
}

/// Graphviz DOT. Invalid edges are dashed and red.
fn dot(view: &View<'_>) -> String {
    let mut out = String::from("digraph millwright {\n  rankdir=LR;\n  node [shape=box];\n");
    for stage in &view.stages {
        let vertex = stage.vertex;
        let _ = writeln!(
            out,
            "  \"stage:{}\" [label=\"{}\"];",
            dot_escape(&vertex.id),
            dot_escape(&label_with_description(
                &vertex.id,
                stage.description.as_deref()
            ))
        );
    }
    for stage in &view.stages {
        let vertex = stage.vertex;
        if vertex.intake {
            let _ = writeln!(
                out,
                "  \"start:intake:{}\" [label=\"intake\", shape=oval];",
                dot_escape(&vertex.id)
            );
            let _ = writeln!(
                out,
                "  \"start:intake:{}\" -> \"stage:{}\";",
                dot_escape(&vertex.id),
                dot_escape(&vertex.id)
            );
        }
        for start in &vertex.starts {
            let _ = writeln!(
                out,
                "  \"start:{}\" [label=\"{}\", shape=oval];",
                dot_escape(start),
                dot_escape(start)
            );
            let _ = writeln!(
                out,
                "  \"start:{}\" -> \"stage:{}\";",
                dot_escape(start),
                dot_escape(&vertex.id)
            );
        }
    }
    let mut unknown: Vec<&str> = Vec::new();
    for edge in &view.graph.edges {
        let label = dot_escape(&edge_label(edge));
        match edge.state {
            State::Valid => {
                let _ = writeln!(
                    out,
                    "  \"stage:{}\" -> \"stage:{}\" [label=\"{label}\"];",
                    dot_escape(&edge.from),
                    dot_escape(&edge.to)
                );
            }
            State::UnknownStage => {
                if !unknown.contains(&edge.from.as_str()) {
                    unknown.push(&edge.from);
                    let _ = writeln!(
                        out,
                        "  \"unknown:{}\" [label=\"{} (no such stage)\", color=red, fontcolor=red, style=dashed];",
                        dot_escape(&edge.from),
                        dot_escape(&edge.from)
                    );
                }
                let _ = writeln!(
                    out,
                    "  \"unknown:{}\" -> \"stage:{}\" [label=\"{label}\", style=dashed, color=red, fontcolor=red];",
                    dot_escape(&edge.from),
                    dot_escape(&edge.to)
                );
            }
            State::UnknownOutcome => {
                let _ = writeln!(
                    out,
                    "  \"stage:{}\" -> \"stage:{}\" [label=\"{label}\", style=dashed, color=red, fontcolor=red];",
                    dot_escape(&edge.from),
                    dot_escape(&edge.to)
                );
            }
        }
    }
    out.push('}');
    out
}

fn dot_escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[derive(Debug, Serialize)]
struct GraphDocument<'a> {
    schema: &'static str,
    mw_version: &'static str,
    directory: &'a str,
    stages: Vec<StageJson<'a>>,
    edges: Vec<EdgeJson<'a>>,
}

#[derive(Debug, Serialize)]
struct StageJson<'a> {
    id: &'a str,
    path: &'a str,
    intake: bool,
    starts: &'a [String],
    outcomes: &'a [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    intent: Option<&'a str>,
    outputs: BTreeMap<&'a str, &'a str>,
    limits: BTreeMap<&'a str, &'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<Vec<SettingJson<'a>>>,
}

#[derive(Debug, Serialize)]
struct SettingJson<'a> {
    key: &'a str,
    value: &'a str,
    origin: &'a str,
}

#[derive(Debug, Serialize)]
struct EdgeJson<'a> {
    from: &'a str,
    outcome: &'a str,
    to: &'a str,
    max_loops: Option<u64>,
    state: &'static str,
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Valid => "valid",
        State::UnknownStage => "unknown-stage",
        State::UnknownOutcome => "unknown-outcome",
    }
}

fn json(view: &View<'_>, label: &str) -> Result<String, serde_json::Error> {
    let stages = view
        .stages
        .iter()
        .map(|stage| StageJson {
            id: &stage.vertex.id,
            path: &stage.vertex.path,
            intake: stage.vertex.intake,
            starts: &stage.vertex.starts,
            outcomes: &stage.vertex.outcomes,
            description: stage.description.as_deref(),
            provider: stage.provider.as_deref(),
            intent: if view.intent {
                stage.intent.as_deref()
            } else {
                None
            },
            outputs: stage.outputs().into_iter().collect(),
            limits: stage.limits().into_iter().collect(),
            settings: view.settings.then(|| {
                stage
                    .rows
                    .iter()
                    .map(|row| SettingJson {
                        key: &row.key,
                        value: &row.value,
                        origin: &row.origin,
                    })
                    .collect()
            }),
        })
        .collect();
    let edges = view
        .graph
        .edges
        .iter()
        .map(|edge| EdgeJson {
            from: &edge.from,
            outcome: &edge.outcome,
            to: &edge.to,
            max_loops: edge.max_loops,
            state: state_name(edge.state),
        })
        .collect();
    let document = GraphDocument {
        schema: "mw.graph/v1",
        mw_version: env!("CARGO_PKG_VERSION"),
        directory: label,
        stages,
        edges,
    };
    serde_json::to_string_pretty(&document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_escapes_quotes_and_backslashes() {
        assert_eq!(dot_escape(r#"a"b\c"#), r#"a\"b\\c"#);
    }

    #[test]
    fn mermaid_labels_escape_quotes() {
        assert_eq!(mermaid_label(r#"say "hi""#), "say #quot;hi#quot;");
    }

    #[test]
    fn node_ids_keep_stages_and_unknown_sources_apart() {
        assert_eq!(stage_node("pr-review"), "n_pr_review");
        assert_eq!(unknown_node("pr-review"), "u_pr_review");
    }
}

#[cfg(test)]
mod round_trip {
    use millwright_config::{SourceFile, resolve};
    use proptest::prelude::*;

    use super::*;

    const FACTORY: &str = "---\nversion: 1\nname: demo\ndefaults:\n  limits: { timeout: 20m, max-turns: 40, budget: 5usd }\n---\nShared settings.\n";

    fn file(name: &str, text: String) -> SourceFile {
        SourceFile {
            path: format!(".millwright/agents/{name}.md"),
            text,
        }
    }

    fn trigger(choice: u8, target: usize, agents: usize) -> String {
        let stage = target % agents;
        match choice % 5 {
            0 => "intake".to_owned(),
            1 => format!("a{stage}.done"),
            2 => format!("{{ on: a{stage}.changes-requested, max-loops: 2 }}"),
            3 => format!("a{stage}.bogus"),
            _ => "zz.done".to_owned(),
        }
    }

    type Stage = (String, String, bool, Vec<String>, Vec<String>);
    type Edge = (String, String, String, Option<u64>, String);

    fn stages_of(value: &serde_json::Value) -> Vec<Stage> {
        value["stages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|stage| {
                (
                    stage["id"].as_str().unwrap_or_default().to_owned(),
                    stage["path"].as_str().unwrap_or_default().to_owned(),
                    stage["intake"].as_bool().unwrap_or_default(),
                    strings(&stage["starts"]),
                    strings(&stage["outcomes"]),
                )
            })
            .collect()
    }

    fn edges_of(value: &serde_json::Value) -> Vec<Edge> {
        value["edges"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|edge| {
                (
                    edge["from"].as_str().unwrap_or_default().to_owned(),
                    edge["outcome"].as_str().unwrap_or_default().to_owned(),
                    edge["to"].as_str().unwrap_or_default().to_owned(),
                    edge["max_loops"].as_u64(),
                    edge["state"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    }

    fn strings(value: &serde_json::Value) -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    }

    proptest! {
        #[test]
        fn json_re_infers_to_the_same_graph(
            agents in 1usize..5,
            choices in proptest::collection::vec((0u8..5, 0usize..8), 5),
        ) {
            let mut files = vec![file("_factory", FACTORY.to_owned())];
            for (index, (choice, target)) in choices.iter().take(agents).enumerate() {
                let text = format!(
                    "---\ndescription: Do it.\nprovider: claude-code-action\ntrigger: {}\n---\nGo.\n",
                    trigger(*choice, *target, agents)
                );
                files.push(file(&format!("a{index}"), text));
            }
            let resolved = resolve(&files);
            let Some(graph) = &resolved.graph else {
                return Ok(());
            };
            let view = View::new(graph, &resolved.agents, false, false);
            let document = json(&view, ".millwright/agents").expect("the graph serializes");
            let value: serde_json::Value =
                serde_json::from_str(&document).expect("the graph is JSON");

            let inferred: Vec<Stage> = graph
                .vertices
                .iter()
                .map(|vertex| {
                    (
                        vertex.id.clone(),
                        vertex.path.clone(),
                        vertex.intake,
                        vertex.starts.clone(),
                        vertex.outcomes.iter().map(|o| (*o).to_owned()).collect(),
                    )
                })
                .collect();
            prop_assert_eq!(stages_of(&value), inferred);

            let edges: Vec<Edge> = graph
                .edges
                .iter()
                .map(|edge| {
                    (
                        edge.from.clone(),
                        edge.outcome.clone(),
                        edge.to.clone(),
                        edge.max_loops,
                        state_name(edge.state).to_owned(),
                    )
                })
                .collect();
            prop_assert_eq!(edges_of(&value), edges);
        }
    }
}
