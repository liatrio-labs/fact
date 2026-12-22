//! Command dispatch. Every v0.1 command is a stub until its slice lands (`docs/roadmap.md`).

use crate::apply;
use crate::auth;
use crate::cli::{Command, GlobalArgs, RunCommand};
use crate::control::{self, Verb};
use crate::doctor;
use crate::explain;
use crate::export;
use crate::forward;
use crate::graph;
use crate::init;
use crate::output::Output;
use crate::plan;
use crate::reconcile;
use crate::schema;
use crate::secrets;
use crate::signal;
use crate::stage;
use crate::status;
use crate::token;
use crate::validate;
use std::io::Write;

use fact_diag::{Diagnostic, codes};

/// Exit code of a command that has no implementation yet (spec 0003, exit code 1).
const NOT_IMPLEMENTED: u8 = 1;

/// Run one command and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    command: &Command,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    match command {
        Command::Init(args) => init::run(args, global, output),
        Command::Validate(args) => validate::run(args, global, output),
        Command::Auth(args) => auth::run(args, global, output),
        Command::Login(args) => auth::run_login_cursor(args.no_browser, global, output),
        Command::Logout => auth::run_logout_cursor(global, output),
        Command::Doctor => doctor::run(global, output),
        Command::Explain(args) => explain::run(args, global.json, output),
        Command::Export(args) => export::run(args, global, output),
        Command::Graph(args) => graph::run(args, global, output),
        Command::Schema(args) => schema::run(args, output),
        Command::Plan(args) => plan::run(args, global, output),
        Command::Apply(args) => apply::run(args, global, output),
        Command::Secrets(command) => secrets::run(command, global, output),
        Command::Status(args) => status::run(args, global, output),
        Command::Retry(args) => control::run(Verb::Retry, args, global, output),
        Command::Cancel(args) => control::run(Verb::Cancel, args, global, output),
        Command::Run(RunCommand::Stage(args)) => stage::run(args, global, output),
        Command::Reconcile(args) => reconcile::run(args, global, output),
        Command::Run(RunCommand::Signal(args)) => signal::run(args, global, output),
        Command::Run(RunCommand::Forward(args)) => forward::run(args, global, output),
        Command::Run(RunCommand::Token(args)) => token::run(args, global, output),
        _ => not_implemented(&format!("fact {}", command.path()), output),
    }
}

/// Report a command or flag that has no implementation yet, and return its exit code.
pub(crate) fn not_implemented<O: Write, E: Write>(what: &str, output: &mut Output<O, E>) -> u8 {
    output.diagnostic(
        &Diagnostic::new(&codes::MW0002, format!("`{what}` is not yet implemented"))
            .help("fact v0.1 is built one slice at a time; see docs/roadmap.md"),
    );
    NOT_IMPLEMENTED
}

#[cfg(test)]
mod tests {
    use anstream::AutoStream;
    use anstream::ColorChoice;
    use clap::Parser;

    use super::*;
    use crate::cli::Cli;

    fn stub_message(args: &[&str]) -> String {
        let cli = Cli::try_parse_from(args).map_err(|error| error.to_string());
        let Ok(cli) = cli else {
            return format!("parse failed: {cli:?}");
        };
        let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
        let mut output = Output::new(plain(), plain());
        let code = run(&cli.command, &cli.global, &mut output);
        assert_eq!(code, NOT_IMPLEMENTED);
        String::from_utf8(output.into_parts().1.into_inner()).unwrap_or_default()
    }

    #[test]
    fn every_command_names_itself_in_its_stub_message() {
        let cases = [
            ("destroy", "destroy"),
            ("completions bash", "completions"),
            ("self update", "self update"),
        ];
        for (line, expected) in cases {
            let args: Vec<&str> = std::iter::once("fact").chain(line.split(' ')).collect();
            let message = stub_message(&args);
            assert!(
                message.starts_with(&format!(
                    "error[MW0002]: `fact {expected}` is not yet implemented\n"
                )),
                "{line}: {message}"
            );
        }
    }
}
