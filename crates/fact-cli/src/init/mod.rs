//! `fact init`: writes the starter factory directory (`docs/specs/0003-cli-ux.md`). It writes
//! files only and touches no remote system, so a developer can try it on a branch and throw it
//! away.

mod choices;
mod render;
mod wizard;
mod write;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use fact_config::discover::FACTORY_DIR;
use fact_diag::{Diagnostic, codes};
use serde::Serialize;

use crate::cli::{GlobalArgs, InitArgs};
use crate::output::Output;
use crate::policy;

use choices::Choices;
use write::{Action, Blocked, Planned};

/// Exit code for a usage error (spec 0003).
const USAGE: u8 = 2;
/// Exit code for a failure that is not a usage error.
const RUNTIME: u8 = 1;
/// Exit code for Ctrl-C.
const INTERRUPTED: u8 = 130;

const NEXT: &str = "Next: run `fact validate`, then `fact plan`. `fact graph` shows the flow.";

#[derive(Debug, Serialize)]
struct InitDocument<'a> {
    schema: &'static str,
    fact_version: &'static str,
    directory: &'a str,
    files: Vec<FileResult<'a>>,
    next: [&'static str; 2],
}

#[derive(Debug, Serialize)]
struct FileResult<'a> {
    path: &'a str,
    action: &'static str,
}

/// Run `fact init` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    args: &InitArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let base = global
        .directory
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let base = std::fs::canonicalize(&base).unwrap_or(base);
    let root = repository_root(&base);
    let dir = global
        .dir
        .as_ref()
        .map_or_else(|| root.join(FACTORY_DIR), |dir| base.join(dir));
    let repo = policy::home_repo(&root, global.repo.as_deref());
    let ci = std::env::var("CI").ok();
    let interactive = !global.prompts_disabled(ci.as_deref())
        && std::io::stdin().is_terminal()
        && std::io::stderr().is_terminal();

    let (template, agents, label) = if interactive {
        let heading = repo.as_ref().map_or_else(
            || "fact · set up a software factory".to_owned(),
            |repo| format!("fact · set up a software factory for {repo}"),
        );
        let detected = repo.as_ref().map_or_else(
            || "No GitHub remote found; fact will read the repository from `git remote` when you plan. Project tool: GitHub Issues · Jobs: GitHub Actions".to_owned(),
            |repo| format!("Repository: {repo} (from git remote \"origin\") · Project tool: GitHub Issues · Jobs: GitHub Actions"),
        );
        let known = wizard::Known {
            template: args.template,
            agents: args.agent.clone(),
            label: args.intake_label.clone(),
        };
        match wizard::ask(&heading, &detected, known) {
            Ok(answers) => (answers.template, answers.agents, answers.label),
            Err(error) if wizard::cancelled(&error) => {
                wizard::stop("Cancelled. Nothing was written.");
                return INTERRUPTED;
            }
            Err(error) => return runtime(output, "could not read your answers", &error),
        }
    } else {
        let Some(template) = args.template else {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0801,
                    "`fact init` needs a template when it cannot ask",
                )
                .note("there is no terminal to ask on, or `--no-input`, `--json`, or `CI` is set")
                .help(
                    "pass `--template standard`, `--template code-review`, or `--template minimal`",
                ),
            );
            return USAGE;
        };
        (template, args.agent.clone(), args.intake_label.clone())
    };

    let choices = match build_choices(args, template, &agents, label.as_deref(), repo) {
        Ok(choices) => choices,
        Err(problem) => {
            if interactive {
                wizard::stop("Nothing written");
            }
            output.diagnostic(
                &Diagnostic::new(&codes::MW0803, problem.to_string()).help(problem.help()),
            );
            return USAGE;
        }
    };

    let label = display_path(&dir, &base);
    let files = render::render(&choices);
    let force = args.force || global.yes;
    let planned = match write::plan(&dir, files.clone(), force) {
        Ok(planned) => planned,
        Err(Blocked::Exists(names)) if interactive => match wizard::confirm_overwrite(&names) {
            Ok(true) => match write::plan(&dir, files, true) {
                Ok(planned) => planned,
                Err(blocked) => return blocked_exit(&blocked, &label, output),
            },
            Ok(false) => {
                wizard::stop("Nothing written");
                return blocked_exit(&Blocked::Exists(names), &label, output);
            }
            Err(error) if wizard::cancelled(&error) => {
                wizard::stop("Cancelled. Nothing was written.");
                return INTERRUPTED;
            }
            Err(error) => return runtime(output, "could not read your answer", &error),
        },
        Err(blocked) => return blocked_exit(&blocked, &label, output),
    };
    if let Err(blocked) = write::apply(&dir, &planned) {
        return blocked_exit(&blocked, &label, output);
    }

    report(&planned, &label, interactive, global.json, output);
    post_init_notes(
        &dir,
        &planned,
        &label,
        choices.repo.as_ref(),
        global,
        output,
    );
    0
}

fn post_init_notes<O: Write, E: Write>(
    dir: &Path,
    planned: &[Planned],
    label: &str,
    repo: Option<&fact_config::policy::RepoName>,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) {
    if !global.json
        && let Some(repo) = repo
    {
        check_app_installation(repo, global, output);
    }
    let others = write::others(dir, planned);
    if !others.is_empty() {
        output.hint(&format!(
            "note: {} also in {label}; `fact validate` reads them as agent files too",
            others.join(", ")
        ));
    }
}

fn check_app_installation<O: Write, E: Write>(
    repo: &fact_config::policy::RepoName,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) {
    use fact_adapters::broker::{AppInstallStatus, check_app_installed};
    use fact_adapters::http::block_on;
    use fact_config::identity::DEFAULT_APP_SLUG;

    let install_url = format!("https://github.com/apps/{DEFAULT_APP_SLUG}/installations/new");
    if global.offline {
        output.hint(&format!(
            "Install the `{DEFAULT_APP_SLUG}` GitHub App on {repo}: {install_url}"
        ));
        return;
    }
    let deps = crate::auth::AuthDeps::live();
    let Ok(client) = crate::plan::client(global, &deps) else {
        output.hint(&format!(
            "Install the `{DEFAULT_APP_SLUG}` GitHub App on {repo}: {install_url}"
        ));
        return;
    };
    match block_on(check_app_installed(
        &client.client,
        repo.owner(),
        repo.name(),
        DEFAULT_APP_SLUG,
    )) {
        Ok(AppInstallStatus::Installed) => {
            output.hint(&format!(
                "GitHub App `{DEFAULT_APP_SLUG}` is installed on {repo}."
            ));
        }
        Ok(AppInstallStatus::NotInstalled) => {
            output.hint(&format!(
                "GitHub App `{DEFAULT_APP_SLUG}` is not installed on {repo}. Install it at: {install_url}"
            ));
        }
        Ok(AppInstallStatus::Unknown(_)) | Err(_) => {
            output.hint(&format!(
                "Install the `{DEFAULT_APP_SLUG}` GitHub App on {repo}: {install_url}"
            ));
        }
    }
}

fn report<O: Write, E: Write>(
    planned: &[Planned],
    label: &str,
    interactive: bool,
    json: bool,
    output: &mut Output<O, E>,
) {
    if interactive {
        let lines: Vec<String> = planned
            .iter()
            .map(|item| {
                format!(
                    "{} {:<14} {}",
                    marker(item.action),
                    item.file.name,
                    item.file.about
                )
            })
            .collect();
        if wizard::finish(label, &lines, NEXT).is_err() {
            output.hint(NEXT);
        }
    } else if json {
        let document = InitDocument {
            schema: "fact.init/v1",
            fact_version: env!("CARGO_PKG_VERSION"),
            directory: label,
            files: planned
                .iter()
                .map(|item| FileResult {
                    path: &item.file.name,
                    action: item.action.word(),
                })
                .collect(),
            next: ["fact validate", "fact plan"],
        };
        match serde_json::to_string_pretty(&document) {
            Ok(text) => output.result(&text),
            Err(error) => {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "could not write the report as JSON")
                        .note(error.to_string()),
                );
            }
        }
    } else {
        for item in planned {
            output.result(&format!(
                "{} {}/{}",
                item.action.word(),
                label.trim_end_matches('/'),
                item.file.name
            ));
        }
        output.hint(NEXT);
    }
}

fn marker(action: Action) -> char {
    match action {
        Action::Create => '+',
        Action::Overwrite => '~',
        Action::Unchanged => '=',
    }
}

fn build_choices(
    args: &InitArgs,
    template: crate::cli::Template,
    agents: &[crate::cli::AgentProvider],
    label: Option<&str>,
    repo: Option<fact_config::policy::RepoName>,
) -> Result<Choices, choices::Problem> {
    let events = args.events.unwrap_or(crate::cli::Events::GithubActions);
    Choices::with_events(template, agents, label, args.stage_marker, repo, events)
}

fn blocked_exit<O: Write, E: Write>(
    blocked: &Blocked,
    label: &str,
    output: &mut Output<O, E>,
) -> u8 {
    match blocked {
        Blocked::Exists(names) => {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0802,
                    format!(
                        "{} already exist{} in {label} with other content",
                        names.join(", "),
                        if names.len() == 1 { "s" } else { "" }
                    ),
                )
                .note("nothing was written")
                .help(
                    "pass `--force` to overwrite them, or `--dir <path>` to write somewhere else",
                ),
            );
            RUNTIME
        }
        Blocked::Io { path, source } => runtime(
            output,
            &format!("cannot write `{}`", path.display()),
            source,
        ),
    }
}

fn runtime<O: Write, E: Write>(
    output: &mut Output<O, E>,
    summary: &str,
    error: &std::io::Error,
) -> u8 {
    output.diagnostic(
        &Diagnostic::new(&codes::MW0804, summary)
            .note(error.to_string())
            .help("check that the directory exists and that you can write to it"),
    );
    RUNTIME
}

/// The nearest directory at or above `base` that holds `.git`, else `base`.
fn repository_root(base: &Path) -> PathBuf {
    base.ancestors()
        .find(|dir| dir.join(".git").exists())
        .unwrap_or(base)
        .to_path_buf()
}

fn display_path(dir: &Path, base: &Path) -> String {
    dir.strip_prefix(base).map_or_else(
        |_| dir.display().to_string(),
        |relative| {
            relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        },
    )
}
