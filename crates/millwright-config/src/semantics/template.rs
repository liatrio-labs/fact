//! Prompt bodies and hook templates are `MiniJinja` templates rendered in strict mode
//! (`docs/specs/0002-agent-files.md`, "The prompt body"). This compiles each one against the
//! variables that the stage can use, so a mistake fails when you validate and not when a task
//! reaches the stage.
//!
//! Three checks run on each template. It must parse. Every variable that it reads must be in the
//! stage's context, which is the static analysis behind "an undefined variable is an error at
//! `validate` time". And every filter and test that it names must exist, checked by name and not
//! by a render, so a branch that the sample data does not take is still checked (see `uses`).
//! Functions are variables to the static analysis, so an unknown one fails the variable check.
//!
//! The variables:
//!
//! - `factory`, `repo`, `item`, and `stage` are always defined. `stage.outcome` is defined only in
//!   `hooks.after` templates.
//! - `handoffs.<id>` is defined for the agents upstream of the stage in the flow graph.
//! - `pr` is defined for stages on or after a pull request: a stage with an `open-pr` output, a
//!   stage started by a pull request event, or a stage downstream of either.
//! - `review` is defined for a stage that a `changes-requested` outcome triggers, the loop back
//!   from review.
//! - A hook template in `_factory.md` applies to many stages, so it may read any `handoffs.<id>`,
//!   `pr`, and `review`.

use std::collections::BTreeSet;
use std::ops::Range;

use millwright_diag::{Diagnostic, codes};
use minijinja::{Environment, ErrorKind, UndefinedBehavior, Value};

use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::graph::{Graph, State};
use crate::inherit::EffectiveAgent;
use crate::keys;
use crate::node::{Entry, Node};
use crate::parse::position;
use crate::source::Source;

use super::uses::{Kind, Use, uses};

const FUEL: u64 = 100_000;

/// What a name in the context holds.
enum Shape {
    /// A value with nothing below it that mw checks.
    Leaf,
    /// A value that may have any names below it.
    Any,
    /// A map of known names.
    Object(Vec<(&'static str, Shape)>),
    /// A map whose names are agent ids.
    Handoffs(Vec<String>),
}

/// The context of one template.
struct Context {
    root: Vec<(&'static str, Shape)>,
    /// The first name of a conditional variable that this context does not define, with the
    /// reason that goes in the message.
    missing: Vec<(&'static str, &'static str)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Prompt,
    HookBefore,
    HookAfter,
}

struct Facts {
    upstream: Vec<String>,
    pr: bool,
    review: bool,
    any_stage: bool,
}

impl Context {
    fn new(facts: &Facts, phase: Phase) -> Self {
        let mut stage = vec![
            ("id", Shape::Leaf),
            ("description", Shape::Leaf),
            ("intent", Shape::Leaf),
            ("attempt", Shape::Leaf),
            ("branch", Shape::Leaf),
        ];
        let mut missing = Vec::new();
        if phase == Phase::HookAfter {
            stage.push(("outcome", Shape::Leaf));
        }
        let handoffs = if facts.any_stage {
            Shape::Any
        } else {
            Shape::Handoffs(facts.upstream.clone())
        };
        let mut root = vec![
            ("factory", Shape::Object(vec![("name", Shape::Leaf)])),
            (
                "repo",
                Shape::Object(vec![
                    ("full_name", Shape::Leaf),
                    ("default_branch", Shape::Leaf),
                    ("url", Shape::Leaf),
                ]),
            ),
            ("stage", Shape::Object(stage)),
            (
                "item",
                Shape::Object(vec![
                    ("key", Shape::Leaf),
                    ("slug", Shape::Leaf),
                    ("title", Shape::Leaf),
                    ("url", Shape::Leaf),
                    ("author", Shape::Leaf),
                    ("tracker", Shape::Leaf),
                    ("body", Shape::Leaf),
                    ("comments", Shape::Leaf),
                ]),
            ),
            ("handoffs", handoffs),
        ];
        if facts.pr {
            root.push((
                "pr",
                Shape::Object(vec![
                    ("number", Shape::Leaf),
                    ("url", Shape::Leaf),
                    ("head", Shape::Leaf),
                    ("base", Shape::Leaf),
                ]),
            ));
        } else {
            missing.push((
                "pr",
                "`pr` is defined only for stages on or after a pull request",
            ));
        }
        if facts.review {
            root.push(("review", Shape::Object(vec![("comments", Shape::Leaf)])));
        } else {
            missing.push((
                "review",
                "`review` is defined only for a stage that a `changes-requested` outcome triggers",
            ));
        }
        Self { root, missing }
    }

    /// Why a path is not defined, or `None` when it is. The path is the dotted name that the
    /// template reads.
    fn problem(&self, path: &str) -> Option<Problem> {
        let segments: Vec<&str> = path.split('.').collect();
        let mut shapes: &[(&'static str, Shape)] = &self.root;
        let mut handoffs: Option<&[String]> = None;
        for (index, segment) in segments.iter().enumerate() {
            if let Some(ids) = handoffs {
                return (!ids.iter().any(|id| id == segment)).then(|| Problem {
                    path: segments[..=index].join("."),
                    known: ids.to_vec(),
                    reason: Some(Reason::Handoff),
                });
            }
            let Some((_, shape)) = shapes.iter().find(|(name, _)| name == segment) else {
                let reason = if index == 0 {
                    self.missing
                        .iter()
                        .find(|(name, _)| name == segment)
                        .map(|(_, why)| Reason::Conditional(why))
                } else if segments.first() == Some(&"stage") && *segment == "outcome" {
                    Some(Reason::Outcome)
                } else {
                    None
                };
                return Some(Problem {
                    path: segments[..=index].join("."),
                    known: shapes.iter().map(|(name, _)| (*name).to_owned()).collect(),
                    reason,
                });
            };
            match shape {
                Shape::Object(children) => shapes = children,
                Shape::Handoffs(ids) => handoffs = Some(ids),
                Shape::Leaf | Shape::Any => return None,
            }
        }
        None
    }
}

enum Reason {
    Handoff,
    Outcome,
    Conditional(&'static str),
}

struct Problem {
    path: String,
    known: Vec<String>,
    reason: Option<Reason>,
}

/// Whether the environment has no such filter or test. The probe renders a literal through the
/// name, so it does not depend on a list of the built-ins.
fn is_unknown(env: &Environment<'_>, usage: &Use) -> bool {
    let probe = match usage.kind {
        Kind::Filter => format!("{{{{ 0 | {} }}}}", usage.name),
        Kind::Test => format!("{{{{ 0 is {} }}}}", usage.name),
    };
    let Ok(compiled) = env.template_from_str(&probe) else {
        return false;
    };
    matches!(
        compiled.render(()).map_err(|error| error.kind()),
        Err(ErrorKind::UnknownFilter | ErrorKind::UnknownTest)
    )
}

fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_fuel(Some(FUEL));
    env.add_filter("untrusted", |value: Value| value);
    env
}

/// The prompt and the hook templates of one agent file.
#[must_use]
pub(super) fn check_agent(
    agent: &AgentFile,
    effective: &EffectiveAgent,
    graph: &Graph,
    everyone: &[EffectiveAgent],
) -> Vec<Diagnostic> {
    let source = &agent.source;
    let facts = facts_of(&agent.id, graph, everyone, effective);
    let mut findings = Vec::new();
    let env = environment();
    if !source.body_is_empty() {
        let context = Context::new(&facts, Phase::Prompt);
        let template = Template {
            source,
            what: format!("the prompt of `{}`", agent.id),
            outer: source.body.clone(),
            value: None,
            by_line: true,
        };
        template.check(&env, &context, &facts, &mut findings);
    }
    check_hooks(source, &agent.entries, "", &facts, &env, &mut findings);
    check_approval(source, &agent.entries, "", &facts, &env, &mut findings);
    findings
}

/// The hook templates in `defaults` and in each profile of `_factory.md`.
#[must_use]
pub(super) fn check_factory(factory: &FactoryFile) -> Vec<Diagnostic> {
    let facts = Facts {
        upstream: Vec::new(),
        pr: true,
        review: true,
        any_stage: true,
    };
    let env = environment();
    let mut findings = Vec::new();
    check_hooks(
        &factory.source,
        factory.section("defaults"),
        "defaults.",
        &facts,
        &env,
        &mut findings,
    );
    check_approval(
        &factory.source,
        factory.section("defaults"),
        "defaults.",
        &facts,
        &env,
        &mut findings,
    );
    for profile in factory.section("profiles") {
        if let Node::Map(settings) = &profile.value.value {
            let prefix = format!("profiles.{}.", profile.key.value);
            check_hooks(
                &factory.source,
                settings,
                &prefix,
                &facts,
                &env,
                &mut findings,
            );
            check_approval(
                &factory.source,
                settings,
                &prefix,
                &facts,
                &env,
                &mut findings,
            );
        }
    }
    findings
}

fn facts_of(id: &str, graph: &Graph, everyone: &[EffectiveAgent], own: &EffectiveAgent) -> Facts {
    let mut upstream: BTreeSet<String> = BTreeSet::new();
    let mut queue = vec![id.to_owned()];
    while let Some(current) = queue.pop() {
        for edge in graph
            .edges
            .iter()
            .filter(|edge| edge.state == State::Valid && edge.to == current)
        {
            if upstream.insert(edge.from.clone()) {
                queue.push(edge.from.clone());
            }
        }
    }
    let source_of_pr = |stage: &str, effective: &EffectiveAgent| {
        let opens = effective
            .rows()
            .iter()
            .any(|row| row.key == "outputs.open-pr" || row.key.starts_with("outputs.open-pr."));
        let started = graph.vertices.iter().any(|vertex| {
            vertex.id == stage
                && vertex.starts.iter().any(|start| {
                    start.starts_with("event pull_request")
                        || start.starts_with("event check_suite")
                })
        });
        opens || started
    };
    let pr = source_of_pr(id, own)
        || everyone
            .iter()
            .any(|other| upstream.contains(&other.id) && source_of_pr(&other.id, other));
    let review = graph.edges.iter().any(|edge| {
        edge.state == State::Valid && edge.to == id && edge.outcome == "changes-requested"
    });
    Facts {
        upstream: upstream.into_iter().collect(),
        pr,
        review,
        any_stage: false,
    }
}

/// Walks `hooks.before` and `hooks.after` and checks each `comment`.
fn check_hooks(
    source: &Source,
    entries: &[Entry],
    prefix: &str,
    facts: &Facts,
    env: &Environment<'_>,
    findings: &mut Vec<Diagnostic>,
) {
    let Some(Node::Map(hooks)) = entries
        .iter()
        .find(|entry| entry.key.value == "hooks")
        .map(|entry| &entry.value.value)
    else {
        return;
    };
    for phase in hooks {
        let kind = match phase.key.value.as_str() {
            "before" => Phase::HookBefore,
            "after" => Phase::HookAfter,
            _ => continue,
        };
        let Node::List(actions) = &phase.value.value else {
            continue;
        };
        let context = Context::new(facts, kind);
        for (index, action) in actions.iter().enumerate() {
            let Node::Map(settings) = &action.value else {
                continue;
            };
            let Some(comment) = settings
                .iter()
                .find(|setting| setting.key.value == "comment")
            else {
                continue;
            };
            let Node::Text(text) = &comment.value.value else {
                continue;
            };
            let template = Template {
                source,
                what: format!("`{prefix}hooks.{}[{index}].comment`", phase.key.value),
                outer: source.value_range(position(&comment.value.referenced)),
                value: Some(text.clone()),
                by_line: false,
            };
            template.check(env, &context, facts, findings);
        }
    }
}

/// The `message` of `approval.before` and `approval.after`.
fn check_approval(
    source: &Source,
    entries: &[Entry],
    prefix: &str,
    facts: &Facts,
    env: &Environment<'_>,
    findings: &mut Vec<Diagnostic>,
) {
    let Some(Node::Map(approval)) = entries
        .iter()
        .find(|entry| entry.key.value == "approval")
        .map(|entry| &entry.value.value)
    else {
        return;
    };
    for phase in approval {
        let kind = match phase.key.value.as_str() {
            "before" => Phase::HookBefore,
            "after" => Phase::HookAfter,
            _ => continue,
        };
        let Node::Map(gate) = &phase.value.value else {
            continue;
        };
        let Some(message) = gate.iter().find(|setting| setting.key.value == "message") else {
            continue;
        };
        let Node::Text(text) = &message.value.value else {
            continue;
        };
        let template = Template {
            source,
            what: format!("`{prefix}approval.{}.message`", phase.key.value),
            outer: source.value_range(position(&message.value.referenced)),
            value: Some(text.clone()),
            by_line: false,
        };
        template.check(env, &Context::new(facts, kind), facts, findings);
    }
}

/// One template and where it is in its file.
struct Template<'a> {
    source: &'a Source,
    what: String,
    /// The template's range in the file: the body, or the value of a hook `comment`.
    outer: Range<usize>,
    /// The parsed value of a YAML string, when the template is not the body.
    value: Option<String>,
    /// Whether the template text is the file text of `outer` (a body), so that a line number
    /// from the parser maps to a line of the file.
    by_line: bool,
}

impl Template<'_> {
    fn text(&self) -> String {
        match &self.value {
            Some(value) => value.clone(),
            None => self
                .source
                .text
                .get(self.outer.clone())
                .unwrap_or_default()
                .to_owned(),
        }
    }

    fn check(
        &self,
        env: &Environment<'_>,
        context: &Context,
        facts: &Facts,
        findings: &mut Vec<Diagnostic>,
    ) {
        let text = self.text();
        let compiled = match env.template_from_str(&text) {
            Ok(compiled) => compiled,
            Err(error) => {
                let range = error
                    .line()
                    .map_or_else(|| self.outer.clone(), |line| self.line_range(line));
                let mut finding = self.source.finding(
                    &codes::MW0205,
                    format!("{} does not compile", self.what),
                    range,
                );
                finding = finding.note(describe(&error));
                findings.push(finding.help("fix the template syntax; it is MiniJinja"));
                return;
            }
        };
        let globals: BTreeSet<String> = env.globals().map(|(name, _)| name.to_owned()).collect();
        let mut problems: Vec<Problem> = Vec::new();
        let mut seen = BTreeSet::new();
        let mut paths: Vec<String> = compiled.undeclared_variables(true).into_iter().collect();
        paths.sort();
        for path in paths {
            let first = path.split('.').next().unwrap_or_default();
            if globals.contains(first) {
                continue;
            }
            if let Some(problem) = context.problem(&path)
                && seen.insert(problem.path.clone())
            {
                problems.push(problem);
            }
        }
        for problem in &problems {
            if text.contains(&format!("{}(", problem.path)) {
                findings.push(self.unknown_function(&problem.path, &globals));
            } else {
                findings.push(self.undefined(problem, facts));
            }
        }
        if !problems.is_empty() {
            return;
        }
        let mut seen_uses = BTreeSet::new();
        for usage in uses(&text) {
            if !seen_uses.insert(usage.clone()) || !is_unknown(env, &usage) {
                continue;
            }
            let (what, name) = match usage.kind {
                Kind::Filter => ("filter", usage.name.as_str()),
                Kind::Test => ("test", usage.name.as_str()),
            };
            findings.push(
                self.source
                    .finding(
                        &codes::MW0205,
                        format!("{what} `{name}` does not exist in {}", self.what),
                        self.locate(name).unwrap_or_else(|| self.first_line()),
                    )
                    .help("mw adds the `untrusted` filter; the other filters and tests are the MiniJinja built-ins"),
            );
        }
    }

    fn unknown_function(&self, name: &str, globals: &BTreeSet<String>) -> Diagnostic {
        let range = self.locate(name).unwrap_or_else(|| self.first_line());
        let known: Vec<&str> = globals.iter().map(String::as_str).collect();
        let finding = self.source.finding(
            &codes::MW0205,
            format!("`{name}` is not a function in {}", self.what),
            range,
        );
        match keys::closest(name, &known) {
            Some(suggestion) => finding.help(format!("did you mean `{suggestion}`?")),
            None => finding.help(format!(
                "mw adds no functions; the MiniJinja built-ins are: {}",
                known.join(", ")
            )),
        }
    }

    fn undefined(&self, problem: &Problem, facts: &Facts) -> Diagnostic {
        let range = self
            .locate(&problem.path)
            .unwrap_or_else(|| self.first_line());
        let mut finding = self.source.finding(
            &codes::MW0205,
            format!("`{}` is not defined in {}", problem.path, self.what),
            range,
        );
        match &problem.reason {
            Some(Reason::Handoff) => {
                finding = finding.note(if facts.upstream.is_empty() {
                    "no agent is upstream of this stage in the flow graph".to_owned()
                } else {
                    format!("upstream of this stage: {}", facts.upstream.join(", "))
                });
                let name = problem.path.rsplit('.').next().unwrap_or_default();
                let upstream: Vec<&str> = facts.upstream.iter().map(String::as_str).collect();
                finding = match keys::closest(name, &upstream) {
                    Some(suggestion) => {
                        finding.help(format!("did you mean `handoffs.{suggestion}`?"))
                    }
                    None => finding.help(
                        "a handoff is defined only for an agent that is upstream of this stage",
                    ),
                };
            }
            Some(Reason::Outcome) => {
                finding =
                    finding.help("`stage.outcome` is defined only in `hooks.after` templates");
            }
            Some(Reason::Conditional(why)) => finding = finding.help((*why).to_owned()),
            None => {
                let name = problem.path.rsplit('.').next().unwrap_or_default();
                let known: Vec<&str> = problem.known.iter().map(String::as_str).collect();
                finding = match keys::closest(name, &known) {
                    Some(suggestion) => {
                        let parent = problem
                            .path
                            .rsplit_once('.')
                            .map_or(String::new(), |(parent, _)| format!("{parent}."));
                        finding.help(format!("did you mean `{parent}{suggestion}`?"))
                    }
                    None => finding.help(format!("defined here: {}", problem.known.join(", "))),
                };
            }
        }
        finding
    }

    /// The first use of the name `needle` in the template, as a range of the file. It prefers a
    /// use inside `{{ }}` or `{% %}` and a whole name, so that `pr` is not found in `Approve`.
    fn locate(&self, needle: &str) -> Option<Range<usize>> {
        let text = self.source.text.get(self.outer.clone())?;
        let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
        let whole = |index: usize| {
            let before = text[..index].chars().next_back();
            let after = text[index + needle.len()..].chars().next();
            !before.is_some_and(is_name) && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        };
        let inside = |index: usize| {
            let before = &text[..index];
            let open = before.rfind("{{").max(before.rfind("{%"));
            let close = before.rfind("}}").max(before.rfind("%}"));
            open.is_some() && (close.is_none() || open > close)
        };
        let matches: Vec<usize> = text.match_indices(needle).map(|(index, _)| index).collect();
        let found = matches
            .iter()
            .copied()
            .find(|index| whole(*index) && inside(*index))
            .or_else(|| matches.iter().copied().find(|index| whole(*index)))
            .or_else(|| matches.first().copied())?;
        let start = self.outer.start + found;
        Some(start..start + needle.len())
    }

    fn first_line(&self) -> Range<usize> {
        self.line_range(1)
    }

    /// The range of line `line` of the template, as a range of the file.
    fn line_range(&self, line: usize) -> Range<usize> {
        if !self.by_line {
            return self.outer.clone();
        }
        let raw = self.source.text.get(self.outer.clone()).unwrap_or_default();
        let mut start = 0;
        for (number, text) in raw.split('\n').enumerate() {
            let end = start + text.len();
            if number + 1 == line {
                let trimmed = text.trim_end_matches('\r');
                return self.outer.start + start..self.outer.start + start + trimmed.len();
            }
            start = end + 1;
        }
        self.outer.clone()
    }
}

/// The error without the `(in <string>:N)` suffix, which means nothing in a file.
fn describe(error: &minijinja::Error) -> String {
    let unknown = matches!(
        error.kind(),
        ErrorKind::UnknownFilter
            | ErrorKind::UnknownFunction
            | ErrorKind::UnknownTest
            | ErrorKind::UnknownMethod
    );
    match error.detail() {
        Some(detail) if unknown => detail.to_owned(),
        Some(detail) => format!("{}: {detail}", error.kind()),
        None => error.kind().to_string(),
    }
}
