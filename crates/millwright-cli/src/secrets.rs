//! `mw secrets list|set|check` (`docs/specs/0003-cli-ux.md`, "`mw secrets`").
//!
//! `list` and `check` read the names of the Actions secrets and compare them with the secrets
//! that the agent files refer to. `set` reads a value from a hidden prompt or from stdin, and
//! writes it encrypted. The value is held in a buffer that is wiped when it is dropped, and it
//! is never written to disk, to a log, or to the output.

use std::io::{IsTerminal, Read, Write};

use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_adapters::secrets::{self, Names, Need, Scope, WriteError};
use millwright_config::plan::FactoryShape;
use millwright_config::policy::RepoName;
use millwright_config::references::{RESERVED_PREFIX, RefScope, is_name};
use millwright_diag::{Diagnostic, codes};
use serde::Serialize;
use zeroize::Zeroizing;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, SecretNameArgs, SecretsCommand};
use crate::output::Output;
use crate::plan::{self, remote_failure};
use crate::policy::home_repo;

const USAGE: u8 = 2;
const AUTH_ERROR: u8 = 4;
const BLOCKED: u8 = 7;
const RUNTIME: u8 = 1;

/// Where the value of a secret comes from.
pub(crate) trait ValueSource {
    /// Reads the value, asking with `prompt` when it asks a person.
    fn read(&mut self, prompt: &str) -> Result<Zeroizing<Vec<u8>>, Unreadable>;
}

/// Why no value was read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unreadable {
    /// There is no terminal to ask on, and nothing was piped in.
    NoInput,
    /// The person cancelled the prompt.
    Cancelled,
    /// Reading failed.
    Failed(String),
}

/// A hidden prompt on the terminal, or stdin when it is not one.
pub(crate) struct LiveSource {
    can_prompt: bool,
}

impl LiveSource {
    pub(crate) fn new(global: &GlobalArgs) -> Self {
        let ci = std::env::var("CI").ok();
        Self {
            can_prompt: !global.prompts_disabled(ci.as_deref()) && std::io::stderr().is_terminal(),
        }
    }
}

impl ValueSource for LiveSource {
    fn read(&mut self, prompt: &str) -> Result<Zeroizing<Vec<u8>>, Unreadable> {
        let stdin = std::io::stdin();
        if stdin.is_terminal() {
            if !self.can_prompt {
                return Err(Unreadable::NoInput);
            }
            return match cliclack::password(prompt).mask('*').interact() {
                Ok(text) => Ok(Zeroizing::new(text.into_bytes())),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                    Err(Unreadable::Cancelled)
                }
                Err(error) => Err(Unreadable::Failed(error.to_string())),
            };
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(4096));
        stdin
            .lock()
            .read_to_end(&mut bytes)
            .map_err(|error| Unreadable::Failed(error.to_string()))?;
        Ok(bytes)
    }
}

/// Run `mw secrets` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    command: &SecretsCommand,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let mut source = LiveSource::new(global);
    run_with_deps(command, global, &AuthDeps::live(), &mut source, output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    command: &SecretsCommand,
    global: &GlobalArgs,
    deps: &AuthDeps,
    source: &mut dyn ValueSource,
    output: &mut Output<O, E>,
) -> u8 {
    plan::with_factory(global, output, |found, _resolved, shape, _graph, output| {
        if global.offline {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0707,
                    format!(
                        "`mw {}` reads GitHub and cannot run offline",
                        command_name(command)
                    ),
                )
                .help("run it without --offline"),
            );
            return BLOCKED;
        }
        let Some(repo) = home_repo(&found.dir, global.repo.as_deref()) else {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "cannot tell which repository to use").help(
                    "pass --repo owner/name, or run mw in a checkout that has an `origin` remote",
                ),
            );
            return RUNTIME;
        };
        let client = match plan::client(global, deps) {
            Ok(client) => client,
            Err((diagnostic, exit)) => {
                output.diagnostic(&diagnostic);
                return exit;
            }
        };
        let code = match command {
            SecretsCommand::List => report(&client.client, &repo, shape, global, false, output),
            SecretsCommand::Check => report(&client.client, &repo, shape, global, true, output),
            SecretsCommand::Set(args) => set(
                &client.client,
                &repo,
                shape,
                args,
                (source, global.json),
                output,
            ),
        };
        for line in client.traces() {
            output.hint(&line);
        }
        code
    })
}

const fn command_name(command: &SecretsCommand) -> &'static str {
    match command {
        SecretsCommand::List => "secrets list",
        SecretsCommand::Set(_) => "secrets set",
        SecretsCommand::Check => "secrets check",
    }
}

/// The secrets that the agent files refer to, as the adapter compares them.
pub(crate) fn needs(shape: &FactoryShape) -> Vec<Need> {
    shape
        .secrets
        .iter()
        .map(|secret| Need {
            name: secret.name.clone(),
            scope: match secret.scope {
                RefScope::Unspecified => None,
                RefScope::Repo => Some(Scope::Repo),
                RefScope::Org => Some(Scope::Org),
                RefScope::OrgAll => Some(Scope::OrgAll),
            },
            used_by: secret.agents.clone(),
        })
        .collect()
}

#[derive(Serialize)]
struct Document {
    schema: &'static str,
    mw_version: &'static str,
    repository: String,
    ok: bool,
    secrets: Vec<Entry>,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    scope: &'static str,
    exists: bool,
    used_by: Vec<String>,
}

const fn scope_name(scope: Option<Scope>) -> &'static str {
    match scope {
        None => "unspecified",
        Some(Scope::Repo) => "repo",
        Some(Scope::Org) => "org",
        Some(Scope::OrgAll) => "org-all",
    }
}

fn read_names<O: Write, E: Write>(
    client: &GitHubClient,
    repo: &RepoName,
    output: &mut Output<O, E>,
) -> Result<Names, u8> {
    match block_on(secrets::names(client, repo.owner(), repo.name())) {
        Ok(Ok(Some(names))) => Ok(names),
        Ok(Ok(None)) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0608, format!("cannot read the secrets of {repo}"))
                    .note("GitHub answered 403 or 404 for the Actions secrets")
                    .help("use a token for a person with write access: `mw auth login github`"),
            );
            Err(AUTH_ERROR)
        }
        Ok(Err(error)) => {
            let (diagnostic, exit) = remote_failure(&error);
            output.diagnostic(&diagnostic);
            Err(exit)
        }
        Err(error) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                    .note(error.to_string()),
            );
            Err(RUNTIME)
        }
    }
}

/// `list`, and `check`, which differs by what it prints and by its exit code.
fn report<O: Write, E: Write>(
    client: &GitHubClient,
    repo: &RepoName,
    shape: &FactoryShape,
    global: &GlobalArgs,
    check: bool,
    output: &mut Output<O, E>,
) -> u8 {
    let names = match read_names(client, repo, output) {
        Ok(names) => names,
        Err(code) => return code,
    };
    let entries: Vec<Entry> = needs(shape)
        .into_iter()
        .map(|need| Entry {
            exists: names.has(&need.name, need.scope),
            scope: scope_name(need.scope),
            name: need.name,
            used_by: need.used_by,
        })
        .collect();
    let missing = entries.iter().filter(|entry| !entry.exists).count();
    if global.json {
        let document = Document {
            schema: if check {
                "mw.secrets.check/v1"
            } else {
                "mw.secrets.list/v1"
            },
            mw_version: env!("CARGO_PKG_VERSION"),
            repository: repo.to_string(),
            ok: missing == 0,
            secrets: entries,
        };
        match serde_json::to_string_pretty(&document) {
            Ok(text) => output.result(&text),
            Err(error) => {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "could not write the secrets as JSON")
                        .note(error.to_string()),
                );
                return RUNTIME;
            }
        }
    } else {
        lines(repo, &entries, check, output);
    }
    if check && missing > 0 { BLOCKED } else { 0 }
}

fn lines<O: Write, E: Write>(
    repo: &RepoName,
    entries: &[Entry],
    check: bool,
    output: &mut Output<O, E>,
) {
    if entries.is_empty() {
        output.result(&format!("No agent file in {repo} refers to a secret."));
        return;
    }
    let width = entries
        .iter()
        .map(|entry| entry.name.len())
        .max()
        .unwrap_or(0);
    let missing = entries.iter().filter(|entry| !entry.exists).count();
    for entry in entries.iter().filter(|entry| !check || !entry.exists) {
        let (mark, state) = if entry.exists {
            ("✓", "exists")
        } else {
            ("!", "missing")
        };
        output.result_fitted(&format!(
            "  {mark} {state:<7} {:<width$}   {}",
            entry.name,
            entry.used_by.join(", ")
        ));
    }
    if missing == 0 {
        if check {
            output.result(&format!(
                "All {} {} that agent files refer to exist in {repo}.",
                entries.len(),
                if entries.len() == 1 {
                    "secret"
                } else {
                    "secrets"
                },
            ));
        }
        return;
    }
    output.hint(&format!(
        "  {missing} of {} {} missing. Set each with `mw secrets set NAME`.",
        entries.len(),
        if entries.len() == 1 {
            "secret is"
        } else {
            "secrets are"
        },
    ));
}

#[derive(Serialize)]
struct SetDocument {
    schema: &'static str,
    mw_version: &'static str,
    repository: String,
    name: String,
    scope: &'static str,
}

fn set<O: Write, E: Write>(
    client: &GitHubClient,
    repo: &RepoName,
    shape: &FactoryShape,
    args: &SecretNameArgs,
    (source, json): (&mut dyn ValueSource, bool),
    output: &mut Output<O, E>,
) -> u8 {
    let name = args.name.as_str();
    if !is_name(name) || name.starts_with(RESERVED_PREFIX) {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0609,
                format!("`{name}` is not a valid secret name"),
            )
            .note(
                "a name has capital letters, digits, and `_`, does not start with a digit, \
                     and does not start with `GITHUB_`",
            )
            .help("for example MW_ANTHROPIC_API_KEY"),
        );
        return USAGE;
    }
    let Some(scope) = scope_of(shape, name, output) else {
        return USAGE;
    };
    let prompt = format!("Value for {name} (input hidden)");
    let value = match source.read(&prompt) {
        Ok(value) => strip_newline(value),
        Err(Unreadable::Cancelled) => {
            output.hint("  Cancelled. Nothing was written.");
            return RUNTIME;
        }
        Err(Unreadable::NoInput) => return no_value("there is no terminal to ask on", output),
        Err(Unreadable::Failed(error)) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not read the value").note(error),
            );
            return RUNTIME;
        }
    };
    if value.is_empty() {
        return no_value("the value is empty", output);
    }
    let repo_id = if scope == Scope::Repo {
        0
    } else {
        match block_on(client.repository(repo.owner(), repo.name())) {
            Ok(Ok(info)) => info.id,
            Ok(Err(error)) => {
                let (diagnostic, exit) = remote_failure(&error);
                output.diagnostic(&diagnostic);
                return exit;
            }
            Err(error) => return runtime(&error.to_string(), output),
        }
    };
    let target = (repo.owner(), repo.name(), repo_id);
    match block_on(secrets::write(client, target, name, &value, scope)) {
        Ok(Ok(())) => {}
        Ok(Err(WriteError::GitHub(error))) => {
            let (diagnostic, exit) = remote_failure(&error);
            let diagnostic = if scope == Scope::Repo {
                *diagnostic
            } else {
                (*diagnostic).help("writing an organization secret needs an organization admin")
            };
            output.diagnostic(&diagnostic);
            return exit;
        }
        Ok(Err(WriteError::Seal(error))) => return runtime(&error.to_string(), output),
        Err(error) => return runtime(&error.to_string(), output),
    }
    if json {
        let document = SetDocument {
            schema: "mw.secrets.set/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            repository: repo.to_string(),
            name: name.to_owned(),
            scope: scope_name(Some(scope)),
        };
        if let Ok(text) = serde_json::to_string_pretty(&document) {
            output.result(&text);
        }
    } else {
        output.result_fitted(&format!("  ✓ set secret {name} on {repo} ({})", how(scope)));
    }
    0
}

fn how(scope: Scope) -> &'static str {
    match scope {
        Scope::Repo => "Actions secret, encrypted with the repository public key",
        Scope::Org => "organization secret, shared with this repository only",
        Scope::OrgAll => "organization secret, shared with all repositories",
    }
}

/// The scope that the files give `name`, and a note when no file refers to it. It is `None`
/// after an error when the files give the name different scopes.
fn scope_of<O: Write, E: Write>(
    shape: &FactoryShape,
    name: &str,
    output: &mut Output<O, E>,
) -> Option<Scope> {
    let mut scopes: Vec<Scope> = Vec::new();
    for secret in shape.secrets.iter().filter(|secret| secret.name == name) {
        let scope = match secret.scope {
            RefScope::Unspecified | RefScope::Repo => Scope::Repo,
            RefScope::Org => Scope::Org,
            RefScope::OrgAll => Scope::OrgAll,
        };
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    match scopes.as_slice() {
        [] => {
            let names: Vec<&str> = shape.secrets.iter().map(|s| s.name.as_str()).collect();
            let near = millwright_config::keys::closest(name, &names)
                .map(|near| format!(" Did you mean `{near}`?"))
                .unwrap_or_default();
            output.hint(&format!(
                "  Note: no agent file refers to {name}; setting it as a repository secret.{near}"
            ));
            Some(Scope::Repo)
        }
        [only] => Some(*only),
        several => {
            let used: Vec<&str> = several
                .iter()
                .map(|scope| scope_name(Some(*scope)))
                .collect();
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0610,
                    format!("`{name}` is referenced with different scopes"),
                )
                .note(format!("the files use: {}", used.join(", ")))
                .help("give every reference the same `scope`, then run `mw secrets set` again"),
            );
            None
        }
    }
}

fn strip_newline(mut value: Zeroizing<Vec<u8>>) -> Zeroizing<Vec<u8>> {
    if value.last() == Some(&b'\n') {
        value.pop();
        if value.last() == Some(&b'\r') {
            value.pop();
        }
    }
    value
}

fn no_value<O: Write, E: Write>(why: &str, output: &mut Output<O, E>) -> u8 {
    output.diagnostic(
        &Diagnostic::new(&codes::MW0607, "there is no value to write")
            .note(why)
            .help("pipe it in: `op read op://vault/item/key | mw secrets set NAME`"),
    );
    USAGE
}

fn runtime<O: Write, E: Write>(message: &str, output: &mut Output<O, E>) -> u8 {
    output.diagnostic(&Diagnostic::new(&codes::MW0003, "could not write the secret").note(message));
    RUNTIME
}

#[cfg(test)]
mod tests;
