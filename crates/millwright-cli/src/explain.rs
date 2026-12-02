//! `mw explain`: the long form of one error or lint code.

use std::io::Write;

use millwright_diag::{CodeInfo, Diagnostic, Severity, code, codes};
use serde::Serialize;

use crate::cli::ExplainArgs;
use crate::output::Output;

/// Exit code for a bad argument (spec 0003, exit code 2).
const USAGE: u8 = 2;
/// Exit code for a failure that is not a usage error.
const RUNTIME: u8 = 1;

#[derive(Debug, Serialize)]
struct ExplainDocument {
    schema: &'static str,
    mw_version: &'static str,
    code: &'static str,
    severity: Severity,
    title: &'static str,
    explain: &'static str,
}

/// Print the explanation of the code named in `args`, as text or as JSON.
pub(crate) fn run<O: Write, E: Write>(
    args: &ExplainArgs,
    json: bool,
    output: &mut Output<O, E>,
) -> u8 {
    let Some(info) = code::lookup(&args.code) else {
        return unknown(&args.code, output);
    };
    if json {
        return print_json(info, output);
    }
    let body = match output.width() {
        Some(width) => wrap(info.explain, width),
        None => info.explain.to_owned(),
    };
    output.result(&format!(
        "{} ({}): {}\n\n{}",
        info.id,
        info.default_severity.word(),
        info.title,
        body
    ));
    0
}

/// Wraps each paragraph of `text` to `width` columns, at word boundaries. A word longer than
/// `width` stays on a line of its own.
fn wrap(text: &str, width: usize) -> String {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn print_json<O: Write, E: Write>(info: &CodeInfo, output: &mut Output<O, E>) -> u8 {
    let document = ExplainDocument {
        schema: "mw.explain/v1",
        mw_version: env!("CARGO_PKG_VERSION"),
        code: info.id,
        severity: info.default_severity,
        title: info.title,
        explain: info.explain,
    };
    match serde_json::to_string_pretty(&document) {
        Ok(text) => {
            output.result(&text);
            0
        }
        Err(error) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not write the explanation as JSON")
                    .note(error.to_string()),
            );
            RUNTIME
        }
    }
}

fn unknown<O: Write, E: Write>(id: &str, output: &mut Output<O, E>) -> u8 {
    let help = match code::suggest(id) {
        Some(near) => format!("did you mean `{}`?", near.id),
        None => "codes look like `MW0402` or `MW-S001`".to_owned(),
    };
    output.diagnostic(&Diagnostic::new(&codes::MW0001, format!("unknown code `{id}`")).help(help));
    USAGE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Command};
    use anstream::{AutoStream, ColorChoice};
    use clap::Parser;

    fn plain() -> AutoStream<Vec<u8>> {
        AutoStream::new(Vec::new(), ColorChoice::Never)
    }

    fn text(stream: AutoStream<Vec<u8>>) -> String {
        String::from_utf8_lossy(&stream.into_inner()).into_owned()
    }

    fn run_on(args: &[&str], json: bool) -> (u8, String, String) {
        let cli = Cli::try_parse_from(args).unwrap_or_else(|error| panic!("{error}"));
        let Command::Explain(explain) = &cli.command else {
            panic!("not an explain command");
        };
        let mut output = Output::new(plain(), plain());
        let code = run(explain, json, &mut output);
        let (out, err) = output.into_parts();
        (code, text(out), text(err))
    }

    #[test]
    fn prints_the_title_and_the_long_form() {
        let (code, out, err) = run_on(&["mw", "explain", "MW0402"], false);
        assert_eq!(code, 0);
        assert!(out.starts_with("MW0402 (error): unknown agent in trigger\n\n"));
        assert!(out.contains("A misspelled id leaves a stage that never starts"));
        assert_eq!(err, "");
    }

    #[test]
    fn prints_a_json_document_with_the_schema_and_version() {
        let (code, out, _) = run_on(&["mw", "explain", "mw-s009"], true);
        assert_eq!(code, 0);
        let value: serde_json::Value =
            serde_json::from_str(&out).unwrap_or(serde_json::Value::Null);
        assert_eq!(value["schema"], "mw.explain/v1");
        assert_eq!(value["mw_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(value["code"], "MW-S009");
        assert_eq!(value["severity"], "warning");
    }

    #[test]
    fn wrap_breaks_only_between_words() {
        let text = "one two three four five six seven eight nine ten";
        let wrapped = wrap(text, 16);
        assert_eq!(
            wrapped,
            "one two three\nfour five six\nseven eight nine\nten"
        );
        assert!(wrapped.lines().all(|line| line.chars().count() <= 16));
    }

    #[test]
    fn wrap_keeps_a_long_word_whole_and_paragraphs_apart() {
        assert_eq!(
            wrap("a verylongwordhere b\n\nc", 8),
            "a\nverylongwordhere\nb\n\nc"
        );
    }

    #[test]
    fn an_unknown_code_is_a_usage_error_with_a_suggestion() {
        let (code, out, err) = run_on(&["mw", "explain", "MW0402x"], false);
        assert_eq!(code, USAGE);
        assert_eq!(out, "");
        assert!(
            err.starts_with("error[MW0001]: unknown code `MW0402x`\n"),
            "{err}"
        );
        assert!(err.contains("= help: did you mean `MW0402`?\n"), "{err}");
    }
}
