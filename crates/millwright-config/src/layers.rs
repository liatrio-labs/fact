//! `mw validate`, layers 1 to 3, over the agent files of one directory
//! (`docs/specs/0002-agent-files.md`, "Validation layers").
//!
//! Each layer checks every file before it stops. A layer that reports an error stops the run
//! before the next layer, so later findings never rest on a file that did not parse.

use std::ops::Range;

use millwright_diag::{Diagnostic, Severity, codes};

use crate::agent::AgentFile;
use crate::discover::is_markdown;
use crate::frontmatter::{self, SplitError};
use crate::parse::{self, ParseError, Position};
use crate::shape;
use crate::source::Source;

const README: &str = "README.md";
/// `_factory.md` is read by layer 4 (inheritance), which lands in a later slice.
const FACTORY_FILE: &str = "_factory.md";
const MAX_ID_LENGTH: usize = 24;

/// One file of a factory directory: its display path and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    /// The path that diagnostics show, for example `.millwright/agents/coder.md`.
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

/// Validates the agent files of one factory directory.
#[must_use]
pub fn validate(files: &[SourceFile]) -> Report {
    let mut findings = Vec::new();
    let candidates = files_and_fences(files, &mut findings);
    if has_errors(&findings) {
        return report(files, findings);
    }

    let mut agents = Vec::new();
    for candidate in candidates {
        match parse_agent(candidate) {
            Ok(agent) => agents.push(agent),
            Err(found) => findings.extend(found),
        }
    }
    if has_errors(&findings) {
        return report(files, findings);
    }

    for agent in &agents {
        findings.extend(shape::check(agent));
    }
    report(files, findings)
}

fn report(files: &[SourceFile], findings: Vec<Diagnostic>) -> Report {
    Report {
        files: files.len(),
        findings,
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

/// Layer 1: file names and fences.
fn files_and_fences(files: &[SourceFile], findings: &mut Vec<Diagnostic>) -> Vec<Candidate> {
    let agent_files: Vec<&SourceFile> = files
        .iter()
        .filter(|file| is_agent_file(&file.path))
        .collect();
    let mut candidates = Vec::new();
    for (index, file) in agent_files.iter().enumerate() {
        let name = file_name(&file.path);
        let stem = strip_markdown(name);
        let plain = Source {
            path: file.path.clone(),
            text: file.text.clone(),
            frontmatter: 0..0,
            opening: 0..0,
        };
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
            Ok(split) => candidates.push(Candidate {
                id: stem.to_owned(),
                source: Source {
                    path: file.path.clone(),
                    text: file.text.clone(),
                    frontmatter: split.frontmatter_offset
                        ..split.frontmatter_offset + split.frontmatter.len(),
                    opening: split.opening,
                },
            }),
            Err(error) => findings.push(fence_finding(&plain, name, &error)),
        }
    }
    candidates
}

/// Layer 2: the YAML of each frontmatter.
fn parse_agent(candidate: Candidate) -> Result<AgentFile, Vec<Diagnostic>> {
    match parse::parse_entries(candidate.source.frontmatter_text()) {
        Ok(entries) => Ok(AgentFile {
            id: candidate.id,
            source: candidate.source,
            entries,
        }),
        Err(error) => Err(vec![parse_finding(&candidate.source, &error)]),
    }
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
            .note(message.clone())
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
