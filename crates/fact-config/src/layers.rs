//! `fact validate`, layers 1 to 3, over the agent files of one directory
//! (`docs/specs/0002-agent-files.md`, "Validation layers").
//!
//! Each layer checks every file before it stops. A layer that reports an error stops the run
//! before the next layer, so later findings never rest on a file that did not parse.

use std::collections::BTreeMap;
use std::ops::Range;

use fact_diag::{Diagnostic, Severity, codes};

use crate::agent::AgentFile;
use crate::capability;
use crate::discover::is_markdown;
use crate::factory::{self, FACTORY_FILE, FactoryFile};
use crate::frontmatter::{self, Split, SplitError};
use crate::graph::{self, Graph, Stage};
use crate::inherit::{self, EffectiveAgent};
use crate::lint::{self, AgentLegs, Context};
use crate::node::Entry;
use crate::parse::{self, ParseError, Position};
use crate::plan;
use crate::policy::{self, Facts};
use crate::semantics;
use crate::shape;
use crate::source::Source;

const README: &str = "README.md";
const MAX_ID_LENGTH: usize = 24;

/// One file of a factory directory: its display path and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    /// The path that diagnostics show, for example `.fact/agents/coder.md`.
    pub path: String,
    /// The whole file.
    pub text: String,
}

/// The outcome of a validation run.
#[derive(Debug)]
pub struct Report {
    /// The number of files that were checked.
    pub files: usize,
    /// Every finding, in layer order and then file order.
    pub findings: Vec<Diagnostic>,
}

impl Report {
    /// The number of error findings.
    #[must_use]
    pub fn errors(&self) -> usize {
        self.count(Severity::Error)
    }

    /// The number of warning findings.
    #[must_use]
    pub fn warnings(&self) -> usize {
        self.count(Severity::Warning)
    }

    fn count(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity() == severity)
            .count()
    }
}

/// A report, and the effective settings of every agent when the run got through layer 4.
#[derive(Debug)]
pub struct Resolved {
    /// The findings.
    pub report: Report,
    /// The agents after inheritance, in file name order. Empty when a layer before inheritance
    /// stopped the run. Kept when only the later layers report errors, so that a broken graph
    /// can still be shown with the settings of each stage.
    pub agents: Vec<EffectiveAgent>,
    /// Factory-wide settings. Defaults and profiles have already been applied to the agents.
    pub factory_settings: BTreeMap<String, inherit::Plain>,
    /// The flow graph, when the run got through layer 4. It is kept when the graph rules find
    /// errors, so that a broken graph can still be drawn.
    pub graph: Option<Graph>,
    /// The values that policy rules test, when the run got through layer 6.
    pub facts: Option<Facts>,
    /// The risks that `security.accept` covers, when the security lint ran.
    pub accepted: Vec<lint::Accepted>,
    /// The legs of the lethal trifecta of each agent, when the security lint ran.
    pub legs: Vec<AgentLegs>,
    /// What the factory declares, for `fact plan`, when the run got through layer 6.
    pub shape: Option<plan::FactoryShape>,
}

/// Validates the agent files and `_factory.md` of one factory directory.
#[must_use]
pub fn validate(files: &[SourceFile]) -> Report {
    resolve(files).report
}

/// Validates the factory directory and resolves the settings of each agent.
#[must_use]
pub fn resolve(files: &[SourceFile]) -> Resolved {
    resolve_with(files, &Context::default())
}

/// Validates the factory directory with what the security lint needs to know about the
/// repository and the date.
#[must_use]
pub fn resolve_with(files: &[SourceFile], context: &Context) -> Resolved {
    let mut resolved = resolve_layers(files, *context);
    let mut findings = semantics::scan(files);
    findings.append(&mut resolved.report.findings);
    resolved.report.findings = findings;
    resolved
}

fn resolve_layers(files: &[SourceFile], context: Context) -> Resolved {
    let mut findings = Vec::new();
    let candidates = files_and_fences(files, &mut findings);
    if has_errors(&findings) {
        return resolved(files, findings, Vec::new(), None);
    }

    let factory = candidates
        .factory
        .and_then(|source| parse_factory(source, &mut findings));
    let mut agents = Vec::new();
    for candidate in candidates.agents {
        match parse_entries(&candidate.source) {
            Ok(entries) => agents.push(AgentFile {
                id: candidate.id,
                source: candidate.source,
                entries,
            }),
            Err(found) => findings.push(*found),
        }
    }
    if has_errors(&findings) {
        return resolved(files, findings, Vec::new(), None);
    }

    if let Some(factory) = &factory {
        findings.extend(factory::check(factory));
    }
    for agent in &agents {
        findings.extend(shape::check(agent));
    }
    if has_errors(&findings) {
        return resolved(files, findings, Vec::new(), None);
    }

    let mut effective = Vec::new();
    for agent in &agents {
        let settings = inherit::effective(agent, factory.as_ref());
        findings.extend(required(agent, &settings));
        findings.extend(capability::check(agent, factory.as_ref(), &settings));
        findings.extend(semantics::unresolved_profile(
            agent,
            factory.as_ref(),
            &settings,
        ));
        effective.push(settings);
    }

    let mut graph = None;
    if !has_errors(&findings) {
        let stages: Vec<Stage<'_>> = agents
            .iter()
            .zip(&effective)
            .map(|(agent, settings)| Stage::new(agent, settings))
            .collect();
        let (inferred, found) = graph::analyze(&stages, factory.as_ref());
        findings.extend(found);
        for (agent, settings) in agents.iter().zip(&effective) {
            findings.extend(capability::needs(agent, factory.as_ref(), settings));
        }
        findings.extend(capability::token_only(
            &agents,
            &effective,
            factory.as_ref(),
        ));
        graph = Some(inferred);
    }
    if let Some(graph) = graph.as_ref().filter(|_| !has_errors(&findings)) {
        findings.extend(semantics::check(
            &agents,
            &effective,
            factory.as_ref(),
            graph,
        ));
    }
    let facts = graph
        .as_ref()
        .filter(|_| !has_errors(&findings))
        .map(|graph| policy::facts::collect(&agents, &effective, factory.as_ref(), graph));
    let mut accepted = Vec::new();
    let mut legs = Vec::new();
    if let (Some(graph), Some(facts)) = (graph.as_ref(), facts.as_ref()) {
        let outcome = lint::run(&agents, &effective, factory.as_ref(), graph, facts, context);
        findings.extend(outcome.findings);
        accepted = outcome.accepted;
        legs = outcome.legs;
    }
    let shape = facts
        .as_ref()
        .zip(graph.as_ref())
        .map(|(_, graph)| plan::shape(&effective, factory.as_ref(), graph));
    Resolved {
        factory_settings: factory.as_ref().map(factory_settings).unwrap_or_default(),
        facts,
        accepted,
        legs,
        shape,
        ..resolved(files, findings, effective, graph)
    }
}

fn factory_settings(file: &FactoryFile) -> BTreeMap<String, inherit::Plain> {
    file.entries
        .iter()
        .filter(|entry| {
            !matches!(entry.key.value.as_str(), "defaults" | "profiles")
                && !crate::keys::is_ignored(&entry.key.value)
        })
        .map(|entry| {
            (
                entry.key.value.clone(),
                inherit::plain_of(&entry.value.value),
            )
        })
        .collect()
}

fn resolved(
    files: &[SourceFile],
    findings: Vec<Diagnostic>,
    agents: Vec<EffectiveAgent>,
    graph: Option<Graph>,
) -> Resolved {
    Resolved {
        report: Report {
            files: files.len(),
            findings,
        },
        agents,
        factory_settings: BTreeMap::new(),
        graph,
        facts: None,
        accepted: Vec::new(),
        legs: Vec::new(),
        shape: None,
    }
}

fn has_errors(findings: &[Diagnostic]) -> bool {
    findings
        .iter()
        .any(|finding| finding.severity() == Severity::Error)
}

/// A file whose name is valid and whose frontmatter is fenced, ready to parse.
struct Candidate {
    id: String,
    source: Source,
}

/// The files that passed layer 1.
struct Candidates {
    agents: Vec<Candidate>,
    factory: Option<Source>,
}

pub(crate) fn source_of(file: &SourceFile, split: &Split<'_>) -> Source {
    Source {
        path: file.path.clone(),
        text: file.text.clone(),
        frontmatter: split.frontmatter_offset..split.frontmatter_offset + split.frontmatter.len(),
        opening: split.opening.clone(),
        body: file.text.len() - split.body.len()..file.text.len(),
    }
}

pub(crate) fn plain_source(file: &SourceFile) -> Source {
    Source {
        path: file.path.clone(),
        text: file.text.clone(),
        frontmatter: 0..0,
        opening: 0..0,
        body: 0..0,
    }
}

/// Layer 1: file names and fences.
fn files_and_fences(files: &[SourceFile], findings: &mut Vec<Diagnostic>) -> Candidates {
    let mut factory = None;
    if let Some(file) = files
        .iter()
        .find(|file| file_name(&file.path) == FACTORY_FILE)
    {
        match frontmatter::split(&file.text) {
            Ok(split) => factory = Some(source_of(file, &split)),
            Err(error) => findings.push(fence_finding(&plain_source(file), FACTORY_FILE, &error)),
        }
    }

    let agent_files: Vec<&SourceFile> = files
        .iter()
        .filter(|file| is_agent_file(&file.path))
        .collect();
    let mut agents = Vec::new();
    for (index, file) in agent_files.iter().enumerate() {
        let name = file_name(&file.path);
        let stem = strip_markdown(name);
        let plain = plain_source(file);
        if let Some((summary, help)) = name_problem(stem, name) {
            findings.push(plain.finding(&codes::MW0409, summary, 0..0).help(help));
        }
        if let Some(earlier) = agent_files[..index]
            .iter()
            .map(|other| file_name(&other.path))
            .find(|other| other != &name && other.eq_ignore_ascii_case(name))
        {
            findings.push(
                plain
                    .finding(
                        &codes::MW0409,
                        format!("`{name}` differs only by case from `{earlier}`"),
                        0..0,
                    )
                    .help("rename one of the two files to lowercase; agent ids are lowercase"),
            );
        }
        match frontmatter::split(&file.text) {
            Ok(split) => agents.push(Candidate {
                id: stem.to_owned(),
                source: source_of(file, &split),
            }),
            Err(error) => findings.push(fence_finding(&plain, name, &error)),
        }
    }
    Candidates { agents, factory }
}

/// Layer 2: the YAML of `_factory.md`.
fn parse_factory(source: Source, findings: &mut Vec<Diagnostic>) -> Option<FactoryFile> {
    match parse_entries(&source) {
        Ok(entries) => Some(FactoryFile { source, entries }),
        Err(found) => {
            findings.push(*found);
            None
        }
    }
}

/// Layer 2: the YAML of one frontmatter.
fn parse_entries(source: &Source) -> Result<Vec<Entry>, Box<Diagnostic>> {
    parse::parse_entries(source.frontmatter_text())
        .map_err(|error| Box::new(parse_finding(source, &error)))
}

/// Layer 4, required settings: `provider`, `trigger`, and a prompt, after inheritance.
/// `description` is not inheritable, so layer 3 already requires it.
fn required(agent: &AgentFile, effective: &EffectiveAgent) -> Vec<Diagnostic> {
    let source = &agent.source;
    let file = file_name(&source.path);
    let checked = format!("checked, in order: {}", effective.chain.join(", "));
    let mut findings = Vec::new();
    for (key, help) in [
        (
            "provider",
            format!("set `provider` in `{file}`, or in a profile that `defaults.profile` selects"),
        ),
        (
            "trigger",
            format!("set `trigger` in `{file}`; it is not inherited"),
        ),
    ] {
        if effective.get(key).is_none() {
            findings.push(
                source
                    .finding(
                        &codes::MW0407,
                        format!("`{}` has no `{key}` after inheritance", agent.id),
                        source.opening.clone(),
                    )
                    .note(checked.clone())
                    .help(help),
            );
        }
    }
    if source.body_is_empty() {
        findings.push(
            source
                .finding(
                    &codes::MW0407,
                    format!("`{file}` has no prompt"),
                    source.opening.clone(),
                )
                .help("write the agent's prompt after the closing `---`"),
        );
    }
    findings
}

/// The parser counts lines from the first line of the frontmatter. This rewrites `line N` in its
/// message to the line in the file.
pub(crate) fn file_lines(source: &Source, message: &str) -> String {
    let skipped = source
        .file_position(Position { line: 1, column: 1 })
        .line
        .saturating_sub(1);
    let mut text = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(found) = rest.find("line ") {
        let (head, tail) = rest.split_at(found + "line ".len());
        text.push_str(head);
        let digits = tail.chars().take_while(char::is_ascii_digit).count();
        match tail
            .get(..digits)
            .and_then(|number| number.parse::<u64>().ok())
        {
            Some(number) => text.push_str(&(number + skipped).to_string()),
            None => text.push_str(tail.get(..digits).unwrap_or_default()),
        }
        rest = tail.get(digits..).unwrap_or_default();
    }
    text.push_str(rest);
    text
}

fn parse_finding(source: &Source, error: &ParseError) -> Diagnostic {
    match error {
        ParseError::Duplicate { key, at } => source
            .finding(
                &codes::MW0419,
                format!("`{key}` is set twice in the frontmatter"),
                at.map_or_else(|| source.opening.clone(), |at| source.key_range(at)),
            )
            .help(format!("remove one of the two `{key}` entries")),
        ParseError::TooLarge { at } => source
            .finding(
                &codes::MW0420,
                "the frontmatter is too large or too deeply nested",
                at.map_or_else(|| source.opening.clone(), |at| value_at(source, at)),
            )
            .help("keep the settings small and the nesting shallow; move long text into the prompt body"),
        ParseError::Syntax { message, at } => source
            .finding(
                &codes::MW0418,
                "the frontmatter is not valid YAML",
                at.map_or_else(|| source.opening.clone(), |at| value_at(source, at)),
            )
            .note(file_lines(source, message))
            .help("fix the syntax where the parser stopped"),
        ParseError::NotAMapping { at } => source
            .finding(
                &codes::MW0421,
                "the frontmatter must be `key: value` settings",
                at.map_or_else(|| source.opening.clone(), |at| value_at(source, at)),
            )
            .help("write each setting as `key: value` on its own line"),
    }
}

fn value_at(source: &Source, at: Position) -> Range<usize> {
    source.value_range(at)
}

fn fence_finding(plain: &Source, name: &str, error: &SplitError) -> Diagnostic {
    match error {
        SplitError::MissingOpening { first_line } => plain
            .finding(
                &codes::MW0417,
                format!("`{name}` does not start with frontmatter"),
                first_line.clone(),
            )
            .help("start the file with a line that is exactly `---`, then the settings, then another line that is exactly `---`"),
        SplitError::Unclosed { opening } => plain
            .finding(
                &codes::MW0417,
                format!("the frontmatter of `{name}` is not closed"),
                opening.clone(),
            )
            .help("add a line that is exactly `---` after the last setting; the prompt goes after it"),
    }
}

fn name_problem(stem: &str, name: &str) -> Option<(String, &'static str)> {
    if stem.starts_with('_') {
        return Some((
            format!("`{name}` uses a reserved name"),
            "names that start with `_` are reserved, and `_factory.md` is the only one in use",
        ));
    }
    if !is_valid_id(stem) {
        return Some((
            format!("`{name}` is not a valid agent file name"),
            "use lowercase letters, digits, and `-`, start with a letter, and keep it to 24 characters",
        ));
    }
    None
}

/// The id rule: `^[a-z][a-z0-9-]{0,23}$`.
#[must_use]
pub fn is_valid_id(stem: &str) -> bool {
    let mut characters = stem.chars();
    let starts_well = characters.next().is_some_and(|c| c.is_ascii_lowercase());
    starts_well
        && stem.len() <= MAX_ID_LENGTH
        && stem
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_agent_file(path: &str) -> bool {
    let name = file_name(path);
    is_markdown(name) && name != README && name != FACTORY_FILE
}

fn strip_markdown(name: &str) -> &str {
    if is_markdown(name) {
        name.get(..name.len() - 3).unwrap_or(name)
    } else {
        name
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
