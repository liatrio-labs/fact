//! The only place that writes to stdout and stderr.
//!
//! Results go to stdout. Progress, warnings, errors, and hints go to stderr. Color is
//! stripped by `anstream` when the stream is not a terminal, when `NO_COLOR` is set,
//! when `TERM=dumb`, or with `--color never` (spec 0003, rules 2 and 3). Every colored
//! label is also a word, so meaning never rests on color alone.

use std::io::{self, IsTerminal, Stderr, Stdout, Write};

use anstream::AutoStream;
use millwright_diag::{Diagnostic, Style, human_wrapped, wrap};

use crate::cli::ColorWhen;

/// The output streams of one `mw` run.
#[derive(Debug)]
pub(crate) struct Output<O: Write, E: Write> {
    out: O,
    err: E,
    width: Option<usize>,
    err_width: Option<usize>,
}

/// Output on the real stdout and stderr.
pub(crate) type StdOutput = Output<AutoStream<Stdout>, AutoStream<Stderr>>;

impl StdOutput {
    /// Streams on the process stdout and stderr with the chosen color mode.
    pub(crate) fn std(color: ColorWhen) -> Self {
        let choice = anstream_choice(color);
        let columns = |is_terminal: bool, size: Option<(terminal_size::Width, _)>| {
            let terminal = size
                .filter(|_| is_terminal)
                .map(|(terminal_size::Width(columns), _)| usize::from(columns));
            Some(effective_columns(
                terminal,
                std::env::var("COLUMNS").ok().as_deref(),
            ))
        };
        let width = columns(
            io::stdout().is_terminal(),
            terminal_size::terminal_size_of(io::stdout()),
        );
        let err_width = columns(
            io::stderr().is_terminal(),
            terminal_size::terminal_size_of(io::stderr()),
        );
        Self::new(
            AutoStream::new(io::stdout(), choice),
            AutoStream::new(io::stderr(), choice),
        )
        .with_widths(width, err_width)
    }
}

/// The widest line of human text. A wider terminal still gets lines of this width, and a
/// stream that is not a terminal gets it too, so a log or a recording reads the same.
const MAX_COLUMNS: usize = 100;

/// The columns to wrap human text to: the terminal width, else `COLUMNS`, else the maximum;
/// never more than the maximum.
fn effective_columns(terminal: Option<usize>, columns_env: Option<&str>) -> usize {
    let from_env = columns_env.and_then(|text| text.trim().parse::<usize>().ok());
    terminal
        .or(from_env)
        .filter(|columns| *columns > 0)
        .map_or(MAX_COLUMNS, |columns| columns.min(MAX_COLUMNS))
}

/// `text` after `prefix`, wrapped so that no line is wider than `width`. A continuation line
/// starts with `indent` spaces. With no `width` the text stays whole.
fn hang(prefix: &str, indent: usize, text: &str, width: Option<usize>) -> String {
    let first = prefix.chars().count();
    let Some(width) = width else {
        return format!("{prefix}{text}");
    };
    if first + text.chars().count() <= width {
        return format!("{prefix}{text}");
    }
    let room = width.saturating_sub(first.max(indent)).max(20);
    let wrapped = wrap(text, room);
    let pad = " ".repeat(indent);
    let mut lines = wrapped.split('\n');
    let head = lines.next().unwrap_or_default();
    let mut out = format!("{prefix}{head}");
    for line in lines {
        out.push('\n');
        if !line.is_empty() {
            out.push_str(&pad);
            out.push_str(line);
        }
    }
    out
}

impl<O: Write, E: Write> Output<O, E> {
    pub(crate) fn new(out: O, err: E) -> Self {
        Self {
            out,
            err,
            width: None,
            err_width: None,
        }
    }

    pub(crate) fn with_widths(mut self, width: Option<usize>, err_width: Option<usize>) -> Self {
        self.width = width;
        self.err_width = err_width;
        self
    }

    /// The columns to wrap text to, when stdout is a terminal. `None` when the output is piped
    /// or captured, so that its lines stay whole.
    pub(crate) fn width(&self) -> Option<usize> {
        self.width
    }

    #[cfg(test)]
    pub(crate) fn into_parts(self) -> (O, E) {
        (self.out, self.err)
    }

    /// Print a result line on stdout. The line is data and stays whole.
    pub(crate) fn result(&mut self, line: &str) {
        // A closed pipe (for example `mw plan | head`) is not an error worth reporting.
        writeln!(self.out, "{line}").ok();
    }

    /// Clear the terminal and put the cursor at the top, for a view that redraws. `anstream`
    /// removes the sequence when stdout is not a terminal, so a pipe sees plain lines.
    pub(crate) fn redraw(&mut self) {
        write!(self.out, "\x1b[H\x1b[2J").ok();
    }

    /// Print a result line of prose on stdout: `prefix` and then `text`, wrapped to the width
    /// of stdout, with continuation lines indented by `indent`.
    pub(crate) fn result_hanging(&mut self, prefix: &str, indent: usize, text: &str) {
        let line = hang(prefix, indent, text, self.width);
        self.result(&line);
    }

    /// Print a result line that may be too wide. It wraps to the width of stdout, and its
    /// continuation lines are indented two spaces more than its first.
    pub(crate) fn result_fitted(&mut self, line: &str) {
        let body = line.trim_start();
        let lead = line.len() - body.len();
        let text = hang(&line[..lead], lead + 2, body, self.width);
        self.result(&text);
    }

    /// Print a hint or progress line on stderr. A line that is too wide wraps, and its
    /// continuation lines are indented two spaces more than its first.
    pub(crate) fn hint(&mut self, line: &str) {
        let body = line.trim_start();
        let lead = line.len() - body.len();
        let text = hang(&line[..lead], lead + 2, body, self.err_width);
        writeln!(self.err, "{text}").ok();
    }

    /// Print a diagnostic on stderr. It is always rendered with styling; `anstream` strips
    /// the styling when the stream is not a terminal or color is off. Notes and help wrap to
    /// the width of stderr.
    pub(crate) fn diagnostic(&mut self, diagnostic: &Diagnostic) {
        writeln!(
            self.err,
            "{}",
            human_wrapped(diagnostic, Style::Styled, self.err_width)
        )
        .ok();
    }
}

fn anstream_choice(color: ColorWhen) -> anstream::ColorChoice {
    match color {
        ColorWhen::Auto => anstream::ColorChoice::Auto,
        ColorWhen::Always => anstream::ColorChoice::Always,
        ColorWhen::Never => anstream::ColorChoice::Never,
    }
}

#[cfg(test)]
mod tests {
    use millwright_diag::codes;

    use super::*;

    fn captured(color: ColorWhen) -> Output<AutoStream<Vec<u8>>, AutoStream<Vec<u8>>> {
        let choice = anstream_choice(color);
        Output::new(
            AutoStream::new(Vec::new(), choice),
            AutoStream::new(Vec::new(), choice),
        )
    }

    fn text(stream: AutoStream<Vec<u8>>) -> String {
        String::from_utf8(stream.into_inner()).unwrap_or_default()
    }

    fn sample() -> Diagnostic {
        Diagnostic::new(&codes::MW0002, "`mw plan` is not yet implemented")
            .help("see docs/roadmap.md")
    }

    #[test]
    fn diagnostic_writes_to_stderr_only() {
        let mut output = captured(ColorWhen::Never);
        output.diagnostic(&sample());
        assert_eq!(text(output.out), "");
        let rendered = text(output.err);
        assert!(rendered.starts_with("error[MW0002]: `mw plan` is not yet implemented\n"));
        assert!(rendered.contains("= help: see docs/roadmap.md\n"));
        assert!(rendered.contains("mw explain MW0002"));
    }

    #[test]
    fn result_writes_to_stdout_only() {
        let mut output = captured(ColorWhen::Never);
        output.result("ok");
        assert_eq!(text(output.out), "ok\n");
        assert_eq!(text(output.err), "");
    }

    #[test]
    fn redraw_clears_a_terminal_and_leaves_a_pipe_alone() {
        let mut piped = captured(ColorWhen::Never);
        piped.redraw();
        piped.result("row");
        assert_eq!(text(piped.out), "row\n");

        let mut terminal = captured(ColorWhen::Always);
        terminal.redraw();
        assert_eq!(text(terminal.out), "\u{1b}[H\u{1b}[2J");
    }

    #[test]
    fn color_never_strips_styling() {
        let mut output = captured(ColorWhen::Never);
        output.diagnostic(&sample());
        assert!(!text(output.err).contains('\u{1b}'));
    }

    #[test]
    fn color_always_keeps_styling_and_the_word_error() {
        let mut output = captured(ColorWhen::Always);
        output.diagnostic(&sample());
        let rendered = text(output.err);
        assert!(rendered.contains('\u{1b}'));
        assert!(rendered.contains("error"));
    }

    #[test]
    fn a_diagnostic_wraps_to_the_width_of_stderr_and_stays_whole_otherwise() {
        let long = Diagnostic::new(&codes::MW0002, "`mw plan` is not yet implemented").help(
            "see docs/roadmap.md for the slice that builds this command and the order of the slices",
        );
        let mut narrow = captured(ColorWhen::Never).with_widths(None, Some(60));
        narrow.diagnostic(&long);
        let wrapped = text(narrow.err);
        assert!(
            wrapped.lines().all(|line| line.chars().count() <= 60),
            "{wrapped}"
        );
        assert!(
            wrapped.contains("\n         command and the order of the slices\n"),
            "{wrapped}"
        );

        let mut piped = captured(ColorWhen::Never);
        piped.diagnostic(&long);
        assert!(
            text(piped.err)
                .contains("slice that builds this command and the order of the slices\n")
        );
    }
}
