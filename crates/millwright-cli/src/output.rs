//! The only place that writes to stdout and stderr.
//!
//! Results go to stdout. Progress, warnings, errors, and hints go to stderr. Color is
//! stripped by `anstream` when the stream is not a terminal, when `NO_COLOR` is set,
//! when `TERM=dumb`, or with `--color never` (spec 0003, rules 2 and 3). Every colored
//! label is also a word, so meaning never rests on color alone.

use std::io::{self, Stderr, Stdout, Write};

use anstream::AutoStream;
use anstyle::{AnsiColor, Style};

use crate::cli::ColorWhen;

const ERROR: Style = AnsiColor::Red.on_default().bold();
const HINT: Style = Style::new().bold();

/// The output streams of one `mw` run.
#[derive(Debug)]
pub(crate) struct Output<O: Write, E: Write> {
    out: O,
    err: E,
}

/// Output on the real stdout and stderr.
pub(crate) type StdOutput = Output<AutoStream<Stdout>, AutoStream<Stderr>>;

impl StdOutput {
    /// Streams on the process stdout and stderr with the chosen color mode.
    pub(crate) fn std(color: ColorWhen) -> Self {
        let choice = anstream_choice(color);
        Self::new(
            AutoStream::new(io::stdout(), choice),
            AutoStream::new(io::stderr(), choice),
        )
    }
}

impl<O: Write, E: Write> Output<O, E> {
    pub(crate) fn new(out: O, err: E) -> Self {
        Self { out, err }
    }

    #[cfg(test)]
    pub(crate) fn into_parts(self) -> (O, E) {
        (self.out, self.err)
    }

    /// Print a result line on stdout.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "no stub prints a result yet; `validate` is the first"
        )
    )]
    pub(crate) fn result(&mut self, line: &str) {
        // A closed pipe (for example `mw plan | head`) is not an error worth reporting.
        writeln!(self.out, "{line}").ok();
    }

    /// Print an error on stderr: what went wrong, then one `help:` line for each fix.
    pub(crate) fn error(&mut self, summary: &str, help: &[&str]) {
        writeln!(self.err, "{ERROR}error{ERROR:#}: {summary}").ok();
        for line in help {
            writeln!(self.err, "  = {HINT}help{HINT:#}: {line}").ok();
        }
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

    #[test]
    fn error_writes_summary_and_help_to_stderr_only() {
        let mut output = captured(ColorWhen::Never);
        output.error("`mw plan` is not yet implemented", &["see docs/roadmap.md"]);
        assert_eq!(text(output.out), "");
        assert_eq!(
            text(output.err),
            "error: `mw plan` is not yet implemented\n  = help: see docs/roadmap.md\n"
        );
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
        output.error("boom", &[]);
        assert!(!text(output.err).contains('\u{1b}'));
    }

    #[test]
    fn color_always_keeps_styling_and_the_word_error() {
        let mut output = captured(ColorWhen::Always);
        output.error("boom", &[]);
        let rendered = text(output.err);
        assert!(rendered.contains('\u{1b}'));
        assert!(rendered.contains("error"));
    }
}
