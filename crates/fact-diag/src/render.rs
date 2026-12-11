//! Renderers for one `Diagnostic`: human text, a stable JSON document, and GitHub workflow
//! commands. Each renderer is a pure function of the diagnostic, and each one redacts every
//! string it prints with [`crate::redact::redact`].

use annotate_snippets::{AnnotationKind, Group, Level, Renderer, Snippet};
use serde::Serialize;

use crate::code::Severity;
use crate::diagnostic::{Diagnostic, Location};
use crate::redact::redact;
use crate::wrap::wrap;

/// Whether the human renderer adds terminal styling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Plain text, for files, pipes, and `NO_COLOR`.
    Plain,
    /// Bold and colored, for a terminal.
    Styled,
}

/// Render for people, in the style of `rustc`: a title, a snippet with an underline, and
/// `note:` and `help:` lines. Lines are never wrapped.
#[must_use]
pub fn human(diagnostic: &Diagnostic, style: Style) -> String {
    human_wrapped(diagnostic, style, None)
}

/// The fewest columns that a wrapped `note:` or `help:` text gets, however narrow the terminal.
const MIN_TEXT_WIDTH: usize = 20;

/// Like [`human`], but wraps each `note:` and `help:` text on word boundaries so that no line
/// is wider than `width` columns. A continuation line is indented under the text. `None` keeps
/// every line whole, which is right for a pipe or a file.
#[must_use]
pub fn human_wrapped(diagnostic: &Diagnostic, style: Style, width: Option<usize>) -> String {
    let mut notes = Vec::new();
    if let Some(Location::Remote { resource, request }) = diagnostic.location() {
        notes.push(redact(&format!("at {resource}: {request}")));
    }
    notes.extend(diagnostic.notes().iter().map(|text| redact(text)));
    let mut help: Vec<String> = diagnostic
        .help_lines()
        .iter()
        .map(|text| redact(text))
        .collect();
    help.push(format!(
        "for the long form, run `fact explain {}`",
        diagnostic.code().id
    ));

    let Some(width) = width else {
        return render_human(diagnostic, style, &notes, &help);
    };
    let plain = render_human(diagnostic, Style::Plain, &notes, &help);
    let limit = text_start(&plain).map_or(MIN_TEXT_WIDTH, |start| {
        width.saturating_sub(start).max(MIN_TEXT_WIDTH)
    });
    let title_limit = width
        .saturating_sub(title_prefix(diagnostic).chars().count())
        .max(MIN_TEXT_WIDTH);
    let fits =
        |text: &String, limit: usize| text.split('\n').all(|line| line.chars().count() <= limit);
    if fits(&redact(diagnostic.summary()), title_limit)
        && notes.iter().all(|text| fits(text, limit))
        && help.iter().all(|text| fits(text, limit))
    {
        return render_human(diagnostic, style, &notes, &help);
    }
    let wrapped =
        |texts: &[String]| -> Vec<String> { texts.iter().map(|text| wrap(text, limit)).collect() };
    let title = wrap(&redact(diagnostic.summary()), title_limit);
    render_with_title(diagnostic, style, &title, &wrapped(&notes), &wrapped(&help))
}

/// The column where the text of a `help:` line starts in a plain rendering. It depends on the
/// width of the line numbers in the snippet.
fn text_start(plain: &str) -> Option<usize> {
    plain.lines().find_map(|line| {
        line.find("= help: ")
            .map(|at| line[..at].chars().count() + "= help: ".len())
    })
}

/// What comes before the title text on its first line, such as `warning[MW0502]: `.
fn title_prefix(diagnostic: &Diagnostic) -> String {
    let level = match diagnostic.severity() {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    format!("{level}[{}]: ", diagnostic.code().id)
}

fn render_human(
    diagnostic: &Diagnostic,
    style: Style,
    notes: &[String],
    help: &[String],
) -> String {
    render_with_title(
        diagnostic,
        style,
        &redact(diagnostic.summary()),
        notes,
        help,
    )
}

fn render_with_title(
    diagnostic: &Diagnostic,
    style: Style,
    summary: &str,
    notes: &[String],
    help: &[String],
) -> String {
    let level = match diagnostic.severity() {
        Severity::Error => Level::ERROR,
        Severity::Warning => Level::WARNING,
    };
    let snippet = diagnostic.location().and_then(|location| match location {
        Location::Source(span) => Some((
            redact(span.source()),
            redact(span.path()),
            span.label().map(redact),
            span.span(),
        )),
        Location::Remote { .. } => None,
    });

    let mut group = Group::with_title(level.primary_title(summary).id(diagnostic.code().id));
    if let Some((source, path, label, range)) = &snippet {
        let mut annotation = AnnotationKind::Primary.span(range.clone());
        if let Some(label) = label {
            annotation = annotation.label(label.as_str());
        }
        group = group.element(
            Snippet::source(source.as_str())
                .path(path.as_str())
                .annotation(annotation),
        );
    }
    for note in notes {
        group = group.element(Level::NOTE.message(note.as_str()));
    }
    for line in help {
        group = group.element(Level::HELP.message(line.as_str()));
    }

    let renderer = match style {
        Style::Plain => Renderer::plain(),
        Style::Styled => Renderer::styled(),
    };
    renderer.render(&[group])
}

/// The JSON document for one diagnostic. Its shape is fixed by `fact.<command>/v1`:
/// fields may be added within a version, never removed or retyped (spec 0003).
#[derive(Debug, Serialize)]
pub struct JsonDiagnostic {
    /// The code id, for example `MW0402`.
    pub code: &'static str,
    /// `error` or `warning`.
    pub severity: Severity,
    /// The one-line summary.
    pub summary: String,
    /// Where the finding is, or `null` when it has no place.
    pub location: Option<JsonLocation>,
    /// The `note:` lines.
    pub notes: Vec<String>,
    /// The `help:` lines.
    pub help: Vec<String>,
}

/// The location of a finding in JSON. Positions are 1-based; the end is exclusive.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum JsonLocation {
    /// A span in a file.
    Source {
        /// The file path.
        path: String,
        /// 1-based line of the start.
        line: usize,
        /// 1-based column of the start.
        column: usize,
        /// 1-based line of the exclusive end.
        end_line: usize,
        /// 1-based column of the exclusive end.
        end_column: usize,
    },
    /// A remote resource.
    Remote {
        /// The resource.
        resource: String,
        /// The request that failed.
        request: String,
    },
}

/// The JSON form of a diagnostic. Serialize it with `serde_json`.
#[must_use]
pub fn json(diagnostic: &Diagnostic) -> JsonDiagnostic {
    let location = match diagnostic.location() {
        Some(Location::Source(span)) => {
            let position = span.position();
            Some(JsonLocation::Source {
                path: redact(span.path()),
                line: position.line,
                column: position.column,
                end_line: position.end_line,
                end_column: position.end_column,
            })
        }
        Some(Location::Remote { resource, request }) => Some(JsonLocation::Remote {
            resource: redact(resource),
            request: redact(request),
        }),
        None => None,
    };
    JsonDiagnostic {
        code: diagnostic.code().id,
        severity: diagnostic.severity(),
        summary: redact(diagnostic.summary()),
        location,
        notes: diagnostic.notes().iter().map(|text| redact(text)).collect(),
        help: diagnostic
            .help_lines()
            .iter()
            .map(|text| redact(text))
            .collect(),
    }
}

/// One GitHub Actions workflow command, such as
/// `::error file=a.md,line=8,col=5,title=MW0402::unknown agent`.
///
/// The message carries the notes and help lines on new lines. Values are redacted and
/// escaped as GitHub requires, so a summary cannot inject a second command.
#[must_use]
pub fn github(diagnostic: &Diagnostic) -> String {
    let command = match diagnostic.severity() {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    let mut properties = Vec::new();
    if let Some(Location::Source(span)) = diagnostic.location() {
        let position = span.position();
        properties.push(format!("file={}", escape_property(&redact(span.path()))));
        properties.push(format!("line={}", position.line));
        properties.push(format!("col={}", position.column));
        properties.push(format!("endLine={}", position.end_line));
        properties.push(format!("endColumn={}", position.end_column));
    }
    properties.push(format!("title={}", escape_property(diagnostic.code().id)));

    let mut message = diagnostic.summary().to_owned();
    for note in diagnostic.notes() {
        message.push_str("\nnote: ");
        message.push_str(note);
    }
    for help in diagnostic.help_lines() {
        message.push_str("\nhelp: ");
        message.push_str(help);
    }

    format!(
        "::{command} {}::{}",
        properties.join(","),
        escape_data(&redact(&message))
    )
}

fn escape_data(value: &str) -> String {
    value
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn escape_property(value: &str) -> String {
    escape_data(value).replace(':', "%3A").replace(',', "%2C")
}
