//! The only place that writes to stdout and stderr.
//!
//! Results go to stdout. Progress, warnings, errors, and hints go to stderr. Color is
//! stripped by `anstream` when the stream is not a terminal, when `NO_COLOR` is set,
//! when `TERM=dumb`, or with `--color never` (spec 0003, rules 2 and 3). Every colored
//! label is also a word, so meaning never rests on color alone.

use std::io::{self, IsTerminal, Stderr, Stdout, Write};

use anstream::AutoStream;
use millwright_diag::{Diagnostic, Style, human};

use crate::cli::ColorWhen;

/// The output streams of one `mw` run.
#[derive(Debug)]
pub(crate) struct Output<O: Write, E: Write> {
    out: O,
    err: E,
    width: Option<usize>,
}

/// Output on the real stdout and stderr.
pub(crate) type StdOutput = Output<AutoStream<Stdout>, AutoStream<Stderr>>;

impl StdOutput {
    /// Streams on the process stdout and stderr with the chosen color mode.
    pub(crate) fn std(color: ColorWhen) -> Self {
        let choice = anstream_choice(color);
        let width = io::stdout()
            .is_terminal()
            .then(terminal_size::terminal_size)
            .flatten()
            .map(|(terminal_size::Width(columns), _)| usize::from(columns));
        Self::new(
            AutoStream::new(io::stdout(), choice),
            AutoStream::new(io::stderr(), choice),
        )
        .with_width(width)
    }
}

impl<O: Write, E: Write> Output<O, E> {
    pub(crate) fn new(out: O, err: E) -> Self {
        Self {
            out,
            err,
            width: None,
        }
    }

    fn with_width(mut self, width: Option<usize>) -> Self {
        self.width = width;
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

    /// Print a result line on stdout.
    pub(crate) fn result(&mut self, line: &str) {
        // A closed pipe (for example `mw plan | head`) is not an error worth reporting.
        writeln!(self.out, "{line}").ok();
    }

    /// Print a diagnostic on stderr. It is always rendered with styling; `anstream` strips
    /// the styling when the stream is not a terminal or color is off.
    pub(crate) fn diagnostic(&mut self, diagnostic: &Diagnostic) {
        writeln!(self.err, "{}", human(diagnostic, Style::Styled)).ok();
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
}
