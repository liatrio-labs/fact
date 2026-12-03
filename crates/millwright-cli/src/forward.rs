//! `mw run forward`: the job in a target repository that tells the home repository about a pull
//! request event (`docs/specs/0004-providers.md`, "Factory repository").
//!
//! The job sends identifiers and nothing else: the repository, the number, and the name of the
//! event. The signal job in the home repository reads the pull request from the target itself.
//! A forged forward can therefore only make the signal job look at a pull request again.
//!
//! The workflow filters on the `mw/` branch prefix, and this command checks it again from the
//! event, because a filter in YAML is not a rule.

use std::collections::BTreeMap;
use std::io::Write;

use millwright_adapters::actions;
use millwright_adapters::http::block_on;
use millwright_config::policy::RepoName;
use millwright_diag::{Diagnostic, codes};
use serde::Serialize;
use serde_json::Value;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, RunForwardArgs};
use crate::output::Output;
use crate::plan::{self, remote_failure};

const USAGE: u8 = 2;
const RUNTIME: u8 = 1;
const OFFLINE: u8 = 7;

/// The signal workflow in the home repository.
const SIGNAL: &str = "mw-signal.yml";

/// The branch prefix of every branch that a factory opens.
const BRANCH_PREFIX: &str = "mw/";

/// The most pull requests that one event may forward. A check suite names at most a few.
const MOST: usize = 5;

/// One event to forward.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Forward {
    pub(crate) repository: String,
    pub(crate) number: u64,
    pub(crate) event: String,
}

pub(crate) fn run<O: Write, E: Write>(
    args: &RunForwardArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(args, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &RunForwardArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    let Some(home) = RepoName::parse(&args.home) else {
        output.diagnostic(&Diagnostic::new(
            &codes::MW0003,
            format!("`--home {}` is not owner/name", args.home),
        ));
        return USAGE;
    };
    let (name, payload) = match load_event(deps, "mw run forward") {
        Ok(event) => event,
        Err(diagnostic) => {
            output.diagnostic(&diagnostic);
            return USAGE;
        }
    };
    let here = deps.env.var("GITHUB_REPOSITORY");
    let forwards = read(&name, &payload, here.as_deref());
    if forwards.is_empty() {
        output.hint("  This event is not about a pull request of the factory, so nothing is sent.");
        return report(&forwards, &home, args.run.dry_run, global.json, output);
    }
    if args.run.dry_run {
        return report(&forwards, &home, true, global.json, output);
    }
    if global.offline {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0707,
                "`mw run forward` sends to GitHub and cannot run offline",
            )
            .help("run it without --offline"),
        );
        return OFFLINE;
    }
    let client = match plan::client(global, deps) {
        Ok(client) => client,
        Err((diagnostic, exit)) => {
            output.diagnostic(&diagnostic);
            return exit;
        }
    };
    let sent = block_on(send(&client.client, &home, &forwards));
    for line in client.traces() {
        output.hint(&line);
    }
    match sent {
        Ok(Ok(())) => report(&forwards, &home, false, global.json, output),
        Ok(Err(error)) => {
            let (diagnostic, exit) = remote_failure(&error);
            output.diagnostic(&diagnostic);
            exit
        }
        Err(error) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                    .note(error.to_string()),
            );
            RUNTIME
        }
    }
}

async fn send(
    client: &millwright_adapters::github::GitHubClient,
    home: &RepoName,
    forwards: &[Forward],
) -> Result<(), millwright_adapters::github::GitHubError> {
    let info = client.repository(home.owner(), home.name()).await?;
    for forward in forwards {
        let inputs = BTreeMap::from([
            ("repository", forward.repository.clone()),
            ("number", forward.number.to_string()),
            ("event", forward.event.clone()),
        ]);
        actions::dispatch(
            client,
            (home.owner(), home.name()),
            SIGNAL,
            &info.default_branch,
            &inputs,
        )
        .await?;
    }
    Ok(())
}

fn report<O: Write, E: Write>(
    forwards: &[Forward],
    home: &RepoName,
    dry_run: bool,
    json: bool,
    output: &mut Output<O, E>,
) -> u8 {
    if json {
        #[derive(Serialize)]
        struct Document<'a> {
            schema: &'static str,
            home: String,
            dry_run: bool,
            forwarded: &'a [Forward],
        }
        let document = Document {
            schema: "mw.run.forward/v1",
            home: home.to_string(),
            dry_run,
            forwarded: forwards,
        };
        output.result(&serde_json::to_string(&document).unwrap_or_default());
        return 0;
    }
    let verb = if dry_run {
        "Would forward"
    } else {
        "Forwarded"
    };
    for forward in forwards {
        output.result(&format!(
            "  {verb} {} {}#{} to {home}",
            forward.event, forward.repository, forward.number
        ));
    }
    0
}

/// The name and the payload of the event that started the job.
///
/// # Errors
///
/// `MW0901` when the environment or the file is missing or is not JSON.
pub(crate) fn load_event(
    deps: &AuthDeps,
    command: &str,
) -> Result<(String, Value), Box<Diagnostic>> {
    let unreadable = |why: String| {
        Box::new(
            Diagnostic::new(
                &codes::MW0901,
                "the event that started this job cannot be read",
            )
            .note(why)
            .help(format!(
                "run `{command}` in a job that GitHub Actions started"
            )),
        )
    };
    let name = deps
        .env
        .var("GITHUB_EVENT_NAME")
        .ok_or_else(|| unreadable("GITHUB_EVENT_NAME is not set".to_owned()))?;
    let path = deps
        .env
        .var("GITHUB_EVENT_PATH")
        .ok_or_else(|| unreadable("GITHUB_EVENT_PATH is not set".to_owned()))?;
    let text =
        std::fs::read_to_string(&path).map_err(|error| unreadable(format!("{path}: {error}")))?;
    let payload =
        serde_json::from_str(&text).map_err(|error| unreadable(format!("{path}: {error}")))?;
    Ok((name, payload))
}

/// The pull requests that an event is about, when they are pull requests of the factory: the
/// head branch starts with `mw/`. A comment on a pull request names no branch, so every such
/// comment is forwarded and the signal job decides from the pull request itself.
pub(crate) fn read(name: &str, payload: &Value, fallback: Option<&str>) -> Vec<Forward> {
    let repository = payload
        .pointer("/repository/full_name")
        .and_then(Value::as_str)
        .or(fallback)
        .unwrap_or_default();
    let number = |pointer: &str| payload.pointer(pointer).and_then(Value::as_u64);
    let text = |pointer: &str| payload.pointer(pointer).and_then(Value::as_str);
    let numbers: Vec<u64> = match name {
        "pull_request" | "pull_request_review"
            if text("/pull_request/head/ref").is_some_and(|b| b.starts_with(BRANCH_PREFIX)) =>
        {
            number("/pull_request/number").into_iter().collect()
        }
        "check_suite"
            if text("/check_suite/head_branch").is_some_and(|b| b.starts_with(BRANCH_PREFIX)) =>
        {
            payload
                .pointer("/check_suite/pull_requests")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|pull| pull.get("number").and_then(Value::as_u64))
                .take(MOST)
                .collect()
        }
        "issue_comment" if payload.pointer("/issue/pull_request").is_some() => {
            number("/issue/number").into_iter().collect()
        }
        _ => Vec::new(),
    };
    if repository.is_empty() {
        return Vec::new();
    }
    numbers
        .into_iter()
        .map(|number| Forward {
            repository: repository.to_owned(),
            number,
            event: name.to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests;
