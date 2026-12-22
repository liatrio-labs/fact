//! `fact`: the fact command-line interface.
//!
//! Pre-alpha. The design lives in `docs/specs/`; see `docs/roadmap.md` for the build order.

mod anthropic;
mod apply;
mod auth;
mod automation;
mod cli;
mod color;
mod commands;
mod control;
mod doctor;
mod explain;
mod export;
mod forward;
mod graph;
mod init;
mod lockfile;
mod output;
mod plan;
mod policy;
mod reconcile;
mod schema;
mod secrets;
mod signal;
mod stage;
mod status;
mod task;
#[cfg(test)]
mod testing;
mod token;
mod validate;
mod workflow;
mod workflows;

use std::process::ExitCode;

use clap::{CommandFactory, FromArgMatches};

use crate::cli::{Cli, ColorWhen};
use crate::output::Output;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().collect();
    let color = color::from_args(&args).unwrap_or(ColorWhen::Auto);

    // clap exits itself for --help, --version, and usage errors (exit 2).
    let mut matches = Cli::command()
        .color(color.for_clap())
        .get_matches_from(args);
    let cli = match Cli::from_arg_matches_mut(&mut matches) {
        Ok(cli) => cli,
        Err(error) => error.exit(),
    };

    let mut output = Output::std(cli.global.color);
    ExitCode::from(commands::run(&cli.command, &cli.global, &mut output))
}
