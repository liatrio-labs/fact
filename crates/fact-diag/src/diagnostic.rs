//! The `Diagnostic` type: one finding with a code, a summary, where it is, and what to do.

use std::ops::Range;

use crate::code::{CodeInfo, Severity};

/// One finding, built with a code and then given a location, notes, and help lines.
#[derive(Debug)]
pub struct Diagnostic {
    code: &'static CodeInfo,
    severity: Severity,
    summary: String,
    location: Option<Location>,
    notes: Vec<String>,
    help: Vec<String>,
}

impl Diagnostic {
    /// A finding with the code's default severity and no location.
    #[must_use]
    pub fn new(code: &'static CodeInfo, summary: impl Into<String>) -> Self {
        Self {
            code,
            severity: code.default_severity,
            summary: summary.into(),
            location: None,
            notes: Vec::new(),
            help: Vec::new(),
        }
    }

    /// Use a severity other than the code's default. A rule can change its own severity.
    #[must_use]
    pub fn with_severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    /// Point at a place in a file, or at a remote resource.
    #[must_use]
    pub fn at(mut self, location: Location) -> Self {
        self.location = Some(location);
        self
    }

    /// Add a `note:` line that explains why.
    #[must_use]
    pub fn note(mut self, text: impl Into<String>) -> Self {
        self.notes.push(text.into());
        self
    }

    /// Add a `help:` line that says what to do.
    #[must_use]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help.push(text.into());
        self
    }

    /// The registered code.
    #[must_use]
    pub fn code(&self) -> &'static CodeInfo {
        self.code
    }

    /// Error or warning.
    #[must_use]
    pub fn severity(&self) -> Severity {
        self.severity
    }

    /// The one-line summary.
    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Where the finding is, if known.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.location.as_ref()
    }

    /// The `note:` lines, in the order they were added.
    #[must_use]
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The `help:` lines, in the order they were added.
    #[must_use]
    pub fn help_lines(&self) -> &[String] {
        &self.help
    }
}

/// Where a finding is: a span in a file, or a call to a remote system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// A span of bytes in a file the user can open.
    Source(SourceSpan),
    /// A resource in a remote system, and the request that failed.
    Remote {
        /// For example `stage review, item #36`.
        resource: String,
        /// For example `POST /repos/acme/web/issues/36/labels`.
        request: String,
    },
}

/// A span of text in one file, with the text of the whole file for the snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSpan {
    path: String,
    source: String,
    span: Range<usize>,
    label: Option<String>,
}

impl SourceSpan {
    /// A span of `source` between two byte offsets. Offsets past the end, or inside a
    /// character, are moved to the nearest valid position.
    #[must_use]
    pub fn new(path: impl Into<String>, source: impl Into<String>, span: Range<usize>) -> Self {
        let source = source.into();
        let span = clamp_to_source(&source, span);
        Self {
            path: path.into(),
            source,
            span,
            label: None,
        }
    }

    /// Text shown next to the underline, for example `no agent file planer.md`.
    #[must_use]
    pub fn labelled(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The file path, as the user should see it.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The whole file text.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The byte range of the span.
    #[must_use]
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }

    /// The text under the underline, if any.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Where the span starts and ends, as 1-based lines and columns in characters.
    /// The end is exclusive: it is the position just after the last character.
    #[must_use]
    pub fn position(&self) -> Position {
        Position {
            line: line_of(&self.source, self.span.start),
            column: column_of(&self.source, self.span.start),
            end_line: line_of(&self.source, self.span.end),
            end_column: column_of(&self.source, self.span.end),
        }
    }
}

/// A span's start and end in lines and columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// 1-based line of the start.
    pub line: usize,
    /// 1-based column of the start, counted in characters.
    pub column: usize,
    /// 1-based line of the exclusive end.
    pub end_line: usize,
    /// 1-based column of the exclusive end, counted in characters.
    pub end_column: usize,
}

fn clamp_to_source(source: &str, span: Range<usize>) -> Range<usize> {
    let start = char_boundary_at_or_before(source, span.start);
    let end = char_boundary_at_or_before(source, span.end).max(start);
    start..end
}

fn char_boundary_at_or_before(source: &str, offset: usize) -> usize {
    let mut offset = offset.min(source.len());
    while !source.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn line_of(source: &str, offset: usize) -> usize {
    source
        .get(..offset)
        .map_or(0, |before| before.matches('\n').count())
        + 1
}

fn column_of(source: &str, offset: usize) -> usize {
    let line_start = source
        .get(..offset)
        .and_then(|before| before.rfind('\n'))
        .map_or(0, |newline| newline + 1);
    source
        .get(line_start..offset)
        .map_or(0, |line| line.chars().count())
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_is_one_based_and_counts_characters() {
        let text = "héllo\n  - planer.done\n";
        let start = text.find("planer").unwrap_or_default();
        let span = SourceSpan::new("a.md", text, start..start + "planer.done".len());
        assert_eq!(
            span.position(),
            Position {
                line: 2,
                column: 5,
                end_line: 2,
                end_column: 16,
            }
        );
    }

    #[test]
    fn offsets_past_the_end_and_inside_characters_are_clamped() {
        let span = SourceSpan::new("a.md", "é", 1..99);
        assert_eq!(span.span(), 0..2);
        let (start, end) = (2, 1);
        let span = SourceSpan::new("a.md", "abc", start..end);
        assert_eq!(span.span(), 2..2);
    }

    #[test]
    fn a_diagnostic_takes_the_code_default_severity() {
        static CODE: CodeInfo = CodeInfo {
            id: "MW0000",
            default_severity: Severity::Warning,
            title: "test",
            explain: "test",
        };
        let diagnostic = Diagnostic::new(&CODE, "summary");
        assert_eq!(diagnostic.severity(), Severity::Warning);
        assert_eq!(
            diagnostic.with_severity(Severity::Error).severity(),
            Severity::Error
        );
    }
}
