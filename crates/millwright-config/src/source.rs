//! One file's text, and the mapping from positions inside its frontmatter to byte ranges of
//! the file. Diagnostics take their snippets and spans from here.

use std::ops::Range;

use millwright_diag::{CodeInfo, Diagnostic, Location, SourceSpan};

use crate::frontmatter::byte_offset;
use crate::parse::Position;

/// A file under check.
#[derive(Debug, Clone)]
pub struct Source {
    /// The path that diagnostics show.
    pub path: String,
    /// The whole file.
    pub text: String,
    /// The byte range of the frontmatter in `text`.
    pub frontmatter: Range<usize>,
    /// The opening fence, as a byte range in `text`.
    pub opening: Range<usize>,
    /// The prompt after the closing fence, as a byte range in `text`.
    pub body: Range<usize>,
}

impl Source {
    /// The frontmatter text.
    #[must_use]
    pub fn frontmatter_text(&self) -> &str {
        self.text.get(self.frontmatter.clone()).unwrap_or_default()
    }

    /// Whether the prompt has no text besides white space.
    #[must_use]
    pub fn body_is_empty(&self) -> bool {
        self.text
            .get(self.body.clone())
            .is_none_or(|body| body.trim().is_empty())
    }

    /// A position inside the frontmatter, as a 1-based line and column in the whole file.
    #[must_use]
    pub fn file_position(&self, position: Position) -> Position {
        let offset = self.offset(position);
        let before = self.text.get(..offset).unwrap_or_default();
        let line = before.matches('\n').count() as u64 + 1;
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        let column = before.get(line_start..).unwrap_or_default().chars().count() as u64 + 1;
        Position { line, column }
    }

    /// The byte offset in `text` of a position inside the frontmatter.
    #[must_use]
    pub fn offset(&self, position: Position) -> usize {
        self.frontmatter.start
            + byte_offset(self.frontmatter_text(), position.line, position.column)
    }

    /// The range of a key that starts at `position`. A key ends before its colon.
    #[must_use]
    pub fn key_range(&self, position: Position) -> Range<usize> {
        self.token_range(self.offset(position), true)
    }

    /// The range of a value that starts at `position`. A value runs to the end of its line.
    #[must_use]
    pub fn value_range(&self, position: Position) -> Range<usize> {
        self.token_range(self.offset(position), false)
    }

    /// A diagnostic for this file. `range` is a byte range in `text`.
    #[must_use]
    pub fn finding(
        &self,
        code: &'static CodeInfo,
        summary: impl Into<String>,
        range: Range<usize>,
    ) -> Diagnostic {
        Diagnostic::new(code, summary).at(Location::Source(SourceSpan::new(
            self.path.clone(),
            self.text.clone(),
            range,
        )))
    }

    fn token_range(&self, start: usize, stop_at_colon: bool) -> Range<usize> {
        let rest = self.text.get(start..).unwrap_or_default();
        let line_length = rest.find('\n').unwrap_or(rest.len());
        let mut line = rest.get(..line_length).unwrap_or_default();
        if stop_at_colon && let Some(colon) = line.find(':') {
            line = line.get(..colon).unwrap_or_default();
        }
        if !stop_at_colon
            && self.in_flow(start)
            && let Some(end) = line.find(['}', ']', ','])
        {
            line = line.get(..end).unwrap_or_default();
        }
        let trimmed = line.trim_end();
        start..start + trimmed.len()
    }

    /// Whether `offset` is on a line after an opening `{` or `[`, so that it is inside an inline
    /// map or list, where a value ends at the next `,`, `}`, or `]`.
    fn in_flow(&self, offset: usize) -> bool {
        let line_start = self
            .text
            .get(..offset)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |newline| newline + 1);
        self.text
            .get(line_start..offset)
            .is_some_and(|before| before.contains(['{', '[']))
    }
}
