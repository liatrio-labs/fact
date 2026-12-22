//! `fact plan`: what the factory files want, compared with what GitHub has
//! (`docs/specs/0003-cli-ux.md`, "`fact plan`").
//!
//! The command reads and never writes. It validates the factory directory, reads the
//! repository, the inventory, the labels, and the factory files on the default branch with
//! `GET` requests, and prints the difference. `--staged` and `--explain` read nothing remote.

pub(crate) mod cursor_automations;
pub(crate) mod document;
pub(crate) mod managed;
pub(crate) mod render;

use std::fs;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use fact_adapters::actions::{self, Comparison};
use fact_adapters::auth::resolve_github_token;
use fact_adapters::doctor::state::{Probe, can_create_pull_requests};
use fact_adapters::github::{self, EnvironmentState, GitHubClient, GitHubError, RepositoryInfo};
use fact_adapters::http::block_on;
use fact_adapters::plan::baseline;
use fact_adapters::plan::inventory::{self, Inventory};
use fact_adapters::plan::labels::{self, Label, Purpose, Wanted};
use fact_adapters::plan::{InventoryError, Plan, compute, read_labels};
use fact_adapters::secrets::{self, Names};
use fact_config::discover::FACTORY_DIR;
use fact_config::graph::Graph;
use fact_config::identity::IdentityKind;
use fact_config::inherit::EffectiveAgent;
use fact_config::plan::{FactoryShape, LabelRole, LabelWant, StageMarker, authority_changes};
use fact_config::policy::RepoName;
use fact_config::{Resolved, SourceFile, resolve};
use fact_diag::{Diagnostic, codes};

use self::document::{Baseline, Model, PlanDocument, PlanPolicy, permission_changes};
use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, PlanArgs, PlanFormat};
use crate::commands;
use crate::lockfile;
use crate::output::Output;
use crate::policy::{self, home_repo};
use crate::validate::{self, Discovered};
use crate::workflows::{self, Local};

/// Exit code for a usage mistake, such as an agent that does not exist.
const USAGE: u8 = 2;
/// Exit code for a factory directory that is invalid (spec 0003, exit code 3).
const INVALID_DIRECTORY: u8 = 3;
/// Exit code for an authentication or permission problem.
const AUTH_ERROR: u8 = 4;
/// Exit code for a remote error after retries.
const REMOTE_ERROR: u8 = 5;
/// Exit code for a command that needs the network when `--offline` is set.
const OFFLINE: u8 = 7;
/// Exit code of `--exit-code` when there are changes.
const CHANGES: u8 = 8;
/// Exit code for a failure that is not covered above.
const RUNTIME: u8 = 1;

/// The GitHub deployment environment this factory needs, if any.
///
/// Both the default `liatrio` identity (broker OIDC subject) and `claude-managed` stages require
/// a repository environment restricted to deploy from the default branch only.
pub(crate) fn environment_name(shape: &FactoryShape) -> Option<&str> {
    if shape.uses_cursor_automations() {
        return None;
    }
    if shape.identity.uses_broker() {
        Some(&shape.identity.environment)
    } else if shape.uses_managed_agents() {
        Some(&shape.anthropic.environment)
    } else {
        None
    }
}

/// What was read about the GitHub deployment environment.
pub(crate) type EnvironmentCheck = EnvironmentState;

/// What the plan says when the credential cannot read the names of the secrets.
pub(crate) const UNCHECKED_SECRETS: &str =
    "  Secrets not checked: the credential cannot read the secrets of the repository.";

/// Run `fact plan` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    args: &PlanArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(args, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &PlanArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    if args.item.is_some() {
        return commands::not_implemented("fact plan --staged --item", output);
    }
    with_factory(global, output, |found, resolved, shape, graph, output| {
        plan_factory(args, global, deps, (found, resolved, shape, graph), output)
    })
}

/// Finds and validates the factory, and runs `then` with what it found when the files have no
/// errors and a flow. Prints the findings and returns the exit code when they do not.
pub(crate) fn with_factory<O: Write, E: Write>(
    global: &GlobalArgs,
    output: &mut Output<O, E>,
    then: impl FnOnce(&Discovered, &Resolved, &FactoryShape, &Graph, &mut Output<O, E>) -> u8,
) -> u8 {
    let started = Instant::now();
    let found = match validate::find(global) {
        Ok(found) => found,
        Err((_, diagnostic)) => {
            output.diagnostic(&diagnostic);
            return INVALID_DIRECTORY;
        }
    };
    let resolved = resolve(&found.files);
    for finding in &resolved.report.findings {
        output.diagnostic(finding);
    }
    if resolved.report.errors() > 0 {
        output.hint(&format!(
            "  {} has {} {}. Run `fact validate` for the full report.",
            found.label,
            resolved.report.errors(),
            plural(resolved.report.errors(), "error", "errors")
        ));
        return INVALID_DIRECTORY;
    }
    let (Some(shape), Some(graph)) = (resolved.shape.as_ref(), resolved.graph.as_ref()) else {
        output.diagnostic(
            &Diagnostic::new(&codes::MW0003, "the factory has no flow to plan")
                .note("validation passed but produced no graph"),
        );
        return RUNTIME;
    };
    output.hint(&format!(
        "  Validated {} ({} {}, {} {}) in {} ms",
        found.label,
        shape.agents.len(),
        plural(shape.agents.len(), "agent", "agents"),
        found.files.len(),
        plural(found.files.len(), "file", "files"),
        started.elapsed().as_millis()
    ));
    then(&found, &resolved, shape, graph, output)
}

fn plan_factory<O: Write, E: Write>(
    args: &PlanArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    (found, resolved, shape, graph): (&Discovered, &Resolved, &FactoryShape, &Graph),
    output: &mut Output<O, E>,
) -> u8 {
    let format = if global.json {
        PlanFormat::Json
    } else {
        args.format
    };

    if args.staged {
        return staged(shape, format, output);
    }
    if let Some(agent) = &args.explain {
        return explain(agent, resolved, format, output);
    }
    if global.offline {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0707,
                "`fact plan` reads GitHub and cannot run offline",
            )
            .help("run it without --offline; `fact plan --staged` and `--explain` work offline"),
        );
        return OFFLINE;
    }
    let Some(repo) = home_repo(&found.dir, global.repo.as_deref()) else {
        output.diagnostic(
            &Diagnostic::new(&codes::MW0003, "cannot tell which repository to plan for").help(
                "pass --repo owner/name, or run fact in a checkout that has an `origin` remote",
            ),
        );
        return RUNTIME;
    };
    let mut local = match workflows::prepare(found, shape, &repo) {
        Ok(local) => local,
        Err(diagnostics) => {
            for diagnostic in &diagnostics {
                output.diagnostic(diagnostic);
            }
            return RUNTIME;
        }
    };
    let session = Session {
        args,
        global,
        deps,
        found,
        resolved,
        repo: &repo,
        shape,
        graph,
        format,
    };
    session.run(&mut local, output)
}

/// The plan and what it was compared with.
pub(crate) struct Computed {
    pub(crate) baseline: Baseline,
    pub(crate) plan: Plan,
    authority: Vec<fact_config::plan::AuthorityChange>,
    permissions: Vec<document::PermissionChange>,
}

impl Computed {
    /// The plan for the workflow files alone, which needs nothing from GitHub.
    pub(crate) fn local_only(local: &Local, targets: &[String]) -> Self {
        let mut plan = Plan::default();
        merge(&mut plan, &local.comparison);
        plan.retain_targets(targets);
        Self {
            baseline: Baseline::Skipped,
            plan,
            authority: Vec::new(),
            permissions: Vec::new(),
        }
    }

    pub(crate) fn new(
        shape: &FactoryShape,
        remote: &Remote,
        local: &Local,
        targets: &[String],
        refresh_only: bool,
        cursor_plan: Option<Plan>,
    ) -> Self {
        let baseline = baseline_of(remote, refresh_only);
        let plan = plan_of(shape, remote, local, targets, refresh_only, cursor_plan);
        let (authority, permissions) = match &baseline {
            Baseline::Known(before) => (
                authority_changes(before, shape),
                permission_changes(Some(before), shape),
            ),
            Baseline::New => (
                authority_changes(&empty(shape), shape),
                permission_changes(None, shape),
            ),
            Baseline::Unknown { .. } | Baseline::Skipped => (Vec::new(), Vec::new()),
        };
        Self {
            baseline,
            plan,
            authority,
            permissions,
        }
    }

    pub(crate) fn model<'a>(
        &'a self,
        repository: &'a str,
        shape: &'a FactoryShape,
        policy: Option<PlanPolicy>,
        refresh_only: bool,
        verbose: u8,
    ) -> Model<'a> {
        Model {
            repository,
            shape,
            baseline: &self.baseline,
            policy,
            authority: self.authority.clone(),
            permissions: self.permissions.clone(),
            plan: &self.plan,
            refresh_only,
            verbose,
        }
    }
}

/// What a plan against GitHub needs, once the files are valid.
struct Session<'a> {
    args: &'a PlanArgs,
    global: &'a GlobalArgs,
    deps: &'a AuthDeps,
    found: &'a Discovered,
    resolved: &'a Resolved,
    repo: &'a RepoName,
    shape: &'a FactoryShape,
    graph: &'a Graph,
    format: PlanFormat,
}

impl Session<'_> {
    fn run<O: Write, E: Write>(&self, local: &mut Local, output: &mut Output<O, E>) -> u8 {
        let client = match client(self.global, self.deps) {
            Ok(client) => client,
            Err((diagnostic, exit)) => {
                output.diagnostic(&diagnostic);
                return exit;
            }
        };
        let read_started = Instant::now();
        let remote = read_remote(
            &client.client,
            self.repo,
            self.args.refresh_only,
            environment_name(self.shape),
            needs_pull_request_setting(self.shape),
            &self.shape.repos,
        );
        for line in client.traces() {
            output.hint(&line);
        }
        let mut remote = match remote {
            Ok(remote) => remote,
            Err((diagnostic, exit)) => {
                output.diagnostic(&diagnostic);
                return exit;
            }
        };
        self.populate_provider_reads(&mut remote, &client.client);
        output.hint(&read_line(self.repo, read_started, &client.client));
        if remote.secrets.is_none() && !self.args.refresh_only && !self.shape.secrets.is_empty() {
            output.hint(UNCHECKED_SECRETS);
        }

        let (policy_outcome, plan_policy) =
            match self.evaluate_policy(&client.client, local, output) {
                Ok(outcome) => outcome,
                Err(code) => return code,
            };

        let pins = actions::used_pins(&local.workflows);
        for finding in lockfile::moved_tags(&client.client, &pins) {
            output.diagnostic(&finding);
        }

        let computed = Computed::new(
            self.shape,
            &remote,
            local,
            &self.args.target,
            self.args.refresh_only,
            self.cursor_plan_of(&remote),
        );
        let repository = self.repo.to_string();
        let model = computed.model(
            &repository,
            self.shape,
            plan_policy,
            self.args.refresh_only,
            self.global.verbose,
        );
        let plan = &computed.plan;
        let extra = if self.args.ignore_policy {
            &[][..]
        } else {
            &policy_outcome.findings[..]
        };
        let document = PlanDocument::new(
            &model,
            self.graph,
            self.deps.clock.now(),
            self.resolved.report.findings.iter().chain(extra),
        );
        if let Some(path) = &self.args.out
            && let Err(code) = save(path, &document, output)
        {
            return code;
        }
        match self.format {
            PlanFormat::Json => match serde_json::to_string_pretty(&document) {
                Ok(text) => output.result(&text),
                Err(error) => return json_failure(&error, output),
            },
            PlanFormat::Human => {
                print_lines(&render::human(&model), true, output);
                if remote.managed.is_some()
                    && (managed::needs_identity(plan) || self.global.verbose > 0)
                {
                    for line in managed::identity_lines(self.shape, self.repo) {
                        output.hint(&line);
                    }
                }
            }
            PlanFormat::Markdown => print_lines(&render::markdown(&model), false, output),
        }
        if !self.args.refresh_only && !self.args.ignore_policy && policy_outcome.has_errors() {
            INVALID_DIRECTORY
        } else if self.args.exit_code && plan.has_changes() {
            CHANGES
        } else {
            0
        }
    }
    fn populate_provider_reads(&self, remote: &mut Remote, github: &GitHubClient) {
        remote.managed = managed::read(self.shape, self.repo, github, self.deps);
        let inv_entries = remote
            .inventory
            .as_ref()
            .map_or(&[][..], |inventory| inventory.entries.as_slice());
        remote.cursor_automations = cursor_automations::read(self.shape, inv_entries, self.deps);
    }

    fn cursor_plan_of(&self, remote: &Remote) -> Option<Plan> {
        remote.cursor_automations.as_ref().map(|read| {
            let entries = remote
                .inventory
                .as_ref()
                .map_or(&[][..], |inv| inv.entries.as_slice());
            cursor_automations::compare(
                self.found, self.shape, self.graph, self.repo, read, entries,
            )
        })
    }

    fn evaluate_policy<O: Write, E: Write>(
        &self,
        client: &GitHubClient,
        local: &mut Local,
        output: &mut Output<O, E>,
    ) -> Result<(policy::Outcome, Option<PlanPolicy>), u8> {
        let (policy_outcome, previous_policy) = if self.args.refresh_only {
            (policy::nothing(policy::Status::Skipped), None)
        } else if let Some(facts) = self.resolved.facts.as_ref() {
            policy::evaluate_factory(
                &self.found.dir,
                facts,
                self.args.policy.as_deref(),
                self.args.ignore_policy,
                self.global,
                self.deps,
                Some(client),
            )
        } else {
            (policy::nothing(policy::Status::Skipped), None)
        };
        if !self.args.ignore_policy {
            for finding in &policy_outcome.findings {
                output.diagnostic(finding);
            }
        }
        if !self.args.refresh_only {
            let effective_policy_lock =
                policy_outcome.effective_policy_lock(previous_policy.as_ref());
            if let Err(diagnostics) =
                local.attach_lock(self.found, self.graph, effective_policy_lock)
            {
                for diagnostic in &diagnostics {
                    output.diagnostic(diagnostic);
                }
                return Err(RUNTIME);
            }
        }
        let plan_policy = PlanPolicy::from_outcome(&policy_outcome, previous_policy.as_ref());
        Ok((policy_outcome, plan_policy))
    }
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

pub(crate) fn print_lines<O: Write, E: Write>(
    lines: &[String],
    fit: bool,
    output: &mut Output<O, E>,
) {
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(0, |index| index + 1);
    for line in lines.iter().take(end) {
        if fit {
            output.result_fitted(line);
        } else {
            output.result(line);
        }
    }
}

fn json_failure<O: Write, E: Write>(error: &serde_json::Error, output: &mut Output<O, E>) -> u8 {
    output.diagnostic(
        &Diagnostic::new(&codes::MW0003, "could not write the plan as JSON")
            .note(error.to_string()),
    );
    RUNTIME
}

fn save<O: Write, E: Write>(
    path: &std::path::Path,
    document: &PlanDocument,
    output: &mut Output<O, E>,
) -> Result<(), u8> {
    let text =
        serde_json::to_string_pretty(document).map_err(|error| json_failure(&error, output))?;
    fs::write(path, format!("{text}\n")).map_err(|error| {
        output.diagnostic(
            &Diagnostic::new(
                &codes::MW0003,
                format!("could not write the plan to {}", path.display()),
            )
            .note(error.to_string()),
        );
        RUNTIME
    })?;
    output.hint(&format!("  Saved the plan to {}", path.display()));
    Ok(())
}

fn staged<O: Write, E: Write>(
    shape: &FactoryShape,
    format: PlanFormat,
    output: &mut Output<O, E>,
) -> u8 {
    match format {
        PlanFormat::Json => match serde_json::to_string_pretty(&render::StagedDocument::new(shape))
        {
            Ok(text) => {
                output.result(&text);
                0
            }
            Err(error) => json_failure(&error, output),
        },
        PlanFormat::Human => {
            print_lines(&render::staged_human(shape), true, output);
            0
        }
        PlanFormat::Markdown => {
            print_lines(&render::staged_markdown(shape), false, output);
            0
        }
    }
}

#[derive(serde::Serialize)]
struct ExplainDocument<'a> {
    schema: &'static str,
    fact_version: &'static str,
    agent: &'a str,
    path: &'a str,
    settings: Vec<ExplainSetting>,
}

#[derive(serde::Serialize)]
struct ExplainSetting {
    key: String,
    value: String,
    origin: String,
}

fn explain<O: Write, E: Write>(
    id: &str,
    resolved: &Resolved,
    format: PlanFormat,
    output: &mut Output<O, E>,
) -> u8 {
    let Some(agent) = resolved.agents.iter().find(|agent| agent.id == id) else {
        let ids: Vec<&str> = resolved.agents.iter().map(|a| a.id.as_str()).collect();
        let help = match fact_config::keys::closest(id, &ids) {
            Some(near) => format!("did you mean `{near}`?"),
            None => format!("the agents are: {}", ids.join(", ")),
        };
        output.diagnostic(
            &Diagnostic::new(&codes::MW0204, format!("unknown agent `{id}`")).help(help),
        );
        return USAGE;
    };
    match format {
        PlanFormat::Json => {
            let document = ExplainDocument {
                schema: "fact.plan.explain/v1",
                fact_version: env!("CARGO_PKG_VERSION"),
                agent: &agent.id,
                path: &agent.path,
                settings: settings_of(agent),
            };
            match serde_json::to_string_pretty(&document) {
                Ok(text) => {
                    output.result(&text);
                    0
                }
                Err(error) => json_failure(&error, output),
            }
        }
        PlanFormat::Human => {
            for line in agent.render().trim_end().lines() {
                output.result_fitted(line);
            }
            0
        }
        PlanFormat::Markdown => {
            output.result(agent.render().trim_end());
            0
        }
    }
}

fn settings_of(agent: &EffectiveAgent) -> Vec<ExplainSetting> {
    agent
        .rows()
        .into_iter()
        .map(|row| ExplainSetting {
            key: row.key,
            value: row.value,
            origin: row.origin,
        })
        .collect()
}

/// A GitHub client and the lines it traced.
pub(crate) struct Client {
    pub(crate) client: GitHubClient,
    traces: Arc<Mutex<Vec<String>>>,
}

impl Client {
    pub(crate) fn traces(&self) -> Vec<String> {
        self.traces
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }
}

pub(crate) fn client(
    global: &GlobalArgs,
    deps: &AuthDeps,
) -> Result<Client, (Box<Diagnostic>, u8)> {
    let resolved = resolve_github_token(deps.env.as_ref(), deps.store.as_ref(), deps.gh.as_ref())
        .map_err(|error| (Box::new(error.to_diagnostic()), AUTH_ERROR))?;
    let transport = deps
        .http_transport()
        .map_err(|diagnostic| (diagnostic, RUNTIME))?;
    let traces = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut client = GitHubClient::with_transport(resolved.token, transport)
        .with_api_base_url(deps.api_base_url.clone())
        .with_clock(Arc::clone(&deps.clock))
        .with_sleeper(Arc::clone(&deps.sleeper))
        .with_jitter(Arc::clone(&deps.jitter));
    if global.verbose >= 2 {
        let sink = Arc::clone(&traces);
        client = client.with_trace(Arc::new(move |line| {
            if let Ok(mut guard) = sink.lock() {
                guard.push(line.to_owned());
            }
        }));
    }
    Ok(Client { client, traces })
}

/// What was read from GitHub.
pub(crate) struct Remote {
    pub(crate) default_branch: String,
    pub(crate) role: Option<fact_adapters::github::RepoRole>,
    pub(crate) inventory: Option<Inventory>,
    pub(crate) labels: Vec<Label>,
    files: Vec<baseline::File>,
    /// The secret names the repository can use, or `None` when the credential cannot read them
    /// or the read was skipped.
    pub(crate) secrets: Option<Names>,
    /// The deployment environment state (e.g. `fact-agents`), when the factory uses one.
    pub(crate) environment: Option<(String, EnvironmentCheck)>,
    /// Whether Actions may create pull requests: read only in token-only mode when an agent
    /// opens one, and `None` when it was not read or the credential cannot read it.
    pub(crate) pull_request_setting: Option<bool>,
    /// `owner/name`, for display messages.
    pub(crate) repository: String,
    /// What was read from each target repository, in the order of `repository.repos`.
    pub(crate) targets: Vec<actions::target::Target>,
    /// The claude-managed resources, when a stage uses that provider.
    pub(crate) managed: Option<managed::Read>,
    /// The Cursor / Grok Build automations, when `events.provider: cursor-automations`.
    pub(crate) cursor_automations: Option<cursor_automations::Read>,
}

pub(crate) fn read_remote(
    client: &GitHubClient,
    repo: &RepoName,
    refresh_only: bool,
    env_name: Option<&str>,
    read_pull_request_setting: bool,
    repos: &[String],
) -> Result<Remote, (Box<Diagnostic>, u8)> {
    let outcome = block_on(async {
        let info: RepositoryInfo = client.repository(repo.owner(), repo.name()).await?;
        let inventory = inventory::read(client, repo.owner(), repo.name()).await?;
        let labels = read_labels(client, repo.owner(), repo.name()).await?;
        let files = if refresh_only {
            Vec::new()
        } else {
            baseline::read(
                client,
                repo.owner(),
                repo.name(),
                &info.default_branch,
                FACTORY_DIR,
            )
            .await?
        };
        let secrets = if refresh_only {
            None
        } else {
            secrets::names(client, repo.owner(), repo.name()).await?
        };
        let environment = if let Some(name) = env_name {
            let state = github::read_environment(
                client,
                repo.owner(),
                repo.name(),
                name,
                &info.default_branch,
            )
            .await;
            Some((name.to_owned(), state))
        } else {
            None
        };
        let pull_request_setting = if read_pull_request_setting && !refresh_only {
            match can_create_pull_requests(client, repo.owner(), repo.name()).await {
                Probe::Found(enabled) => Some(enabled),
                Probe::Unavailable(_) | Probe::Absent => None,
            }
        } else {
            None
        };
        let targets = if refresh_only {
            Vec::new()
        } else {
            read_targets(client, repo, repos).await
        };
        Ok::<_, InventoryError>(Remote {
            default_branch: info.default_branch,
            role: info.permissions,
            inventory,
            labels,
            files,
            secrets,
            environment,
            pull_request_setting,
            repository: repo.to_string(),
            targets,
            managed: None,
            cursor_automations: None,
        })
    });
    match outcome {
        Ok(Ok(remote)) => Ok(remote),
        Ok(Err(InventoryError::GitHub(error))) => Err(remote_failure(&error)),
        Ok(Err(other)) => Err((
            Box::new(
                Diagnostic::new(&codes::MW0601, "the inventory cannot be read")
                    .note(other.to_string()),
            ),
            RUNTIME,
        )),
        Err(error) => Err((
            Box::new(
                Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                    .note(error.to_string()),
            ),
            RUNTIME,
        )),
    }
}

async fn read_targets(
    client: &GitHubClient,
    home: &RepoName,
    repos: &[String],
) -> Vec<actions::target::Target> {
    let mut targets = Vec::new();
    for repo in repos {
        let Some(name) = RepoName::parse(repo) else {
            continue;
        };
        if name == *home {
            continue;
        }
        targets.push(actions::target::read(client, name.owner(), name.name()).await);
    }
    targets
}

pub(crate) fn remote_failure(error: &GitHubError) -> (Box<Diagnostic>, u8) {
    let mut diagnostic = error.to_diagnostic();
    if error.status() == Some(404) {
        diagnostic = diagnostic
            .help("check the name with --repo owner/name, and that the credential can read it");
    }
    let exit = if error.status() == Some(404) || error.is_auth_or_permission() {
        AUTH_ERROR
    } else {
        REMOTE_ERROR
    };
    (Box::new(diagnostic), exit)
}

pub(crate) fn read_line(repo: &RepoName, started: Instant, client: &GitHubClient) -> String {
    let stats = client.stats();
    let seconds = started.elapsed().as_secs_f64();
    let remaining = stats
        .last_rate_limit
        .map(|limit| format!(", {} rate limit remaining", thousands(limit.remaining)))
        .unwrap_or_default();
    format!(
        "  Read {repo} in {seconds:.1} s ({} API calls{remaining})",
        stats.calls
    )
}

fn thousands(value: u32) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn baseline_of(remote: &Remote, refresh_only: bool) -> Baseline {
    if refresh_only {
        return Baseline::Skipped;
    }
    if remote.files.is_empty() {
        return Baseline::New;
    }
    let files: Vec<SourceFile> = remote
        .files
        .iter()
        .map(|file| SourceFile {
            path: file.path.clone(),
            text: file.text.clone(),
        })
        .collect();
    let before = resolve(&files);
    match before.shape {
        Some(shape) if before.report.errors() == 0 => Baseline::Known(Box::new(shape)),
        _ => Baseline::Unknown {
            branch: remote.default_branch.clone(),
            errors: before.report.errors(),
        },
    }
}

fn empty(shape: &FactoryShape) -> FactoryShape {
    FactoryShape {
        name: shape.name.clone(),
        intake_label: shape.intake_label.clone(),
        label_prefix: shape.label_prefix.clone(),
        stage_marker: StageMarker::Label,
        flow: String::new(),
        labels: Vec::new(),
        agents: Vec::new(),
        max_items_in_flight: None,
        max_runs_per_item: None,
        max_runs_per_day: None,
        budget_per_day: None,
        runner: Vec::new(),
        reconcile_every_minutes: None,
        identity: shape.identity.clone(),
        anthropic: shape.anthropic.clone(),
        app_permissions: std::collections::BTreeMap::new(),
        secrets: Vec::new(),
        repos: Vec::new(),
        forwards: false,
        events_provider: shape.events_provider,
    }
}

fn merge(plan: &mut Plan, comparison: &Comparison) {
    plan.changes.extend(comparison.changes.iter().cloned());
    plan.unchanged.extend(comparison.unchanged.iter().cloned());
    plan.not_managed
        .extend(comparison.not_managed.iter().cloned());
    plan.observed.extend(comparison.observed.clone());
}

fn plan_of(
    shape: &FactoryShape,
    remote: &Remote,
    local: &Local,
    targets: &[String],
    refresh_only: bool,
    cursor_plan: Option<Plan>,
) -> Plan {
    let wanted: Vec<Wanted> = shape.labels.iter().map(wanted).collect();
    let entries = remote
        .inventory
        .as_ref()
        .map(|inventory| inventory.entries.clone())
        .unwrap_or_default();
    let mut plan = compute(
        &labels::desired(&wanted),
        &labels::found(&remote.labels),
        &entries,
    );
    merge(&mut plan, &local.comparison);
    // `--skip-local` generates no workflows, and then there is nothing to compare a target with.
    let compare_targets = !shape.forwards || local.forward.is_some();
    for target in remote.targets.iter().filter(|_| compare_targets) {
        merge(
            &mut plan,
            &actions::target::plan(&local.name, target, local.forward.as_ref()),
        );
    }
    if let Some(names) = &remote.secrets {
        let (changes, unchanged) = secrets::compare(&crate::secrets::needs(shape), names);
        plan.changes.extend(changes);
        plan.unchanged.extend(unchanged);
    }
    if let Some((env_name, check)) = &remote.environment {
        compare_github_environment(env_name, check, &remote.default_branch, &mut plan);
    }
    let (changes, unchanged) =
        actions::compare_pull_request_setting(remote.pull_request_setting, &remote.repository);
    plan.changes.extend(changes);
    plan.unchanged.extend(unchanged);
    if let Some(read) = &remote.managed {
        let part = managed::compare(shape, read, &entries);
        plan.changes.extend(part.changes);
        plan.unchanged.extend(part.unchanged);
        plan.not_managed.extend(part.not_managed);
        plan.observed.extend(part.observed);
    }
    if let Some(part) = cursor_plan {
        plan.changes.extend(part.changes);
        plan.unchanged.extend(part.unchanged);
        plan.not_managed.extend(part.not_managed);
        plan.observed.extend(part.observed);
    }
    plan.retain_targets(targets);
    if refresh_only {
        plan.retain_drift();
    }
    plan
}

fn compare_github_environment(
    name: &str,
    check: &EnvironmentCheck,
    default_branch: &str,
    plan: &mut Plan,
) {
    use fact_adapters::plan::{Action, Address, Change, FieldChange, Reason};

    let address = Address::new(managed::GITHUB, managed::ENVIRONMENT_KIND, name);
    let wanted_policy = format!("{default_branch} only");
    let why = vec![
        "generated workflow jobs run in this environment; deployment is restricted to the default branch"
            .to_owned(),
    ];
    match check {
        EnvironmentState::DefaultBranchOnly => {
            plan.unchanged.push(address);
        }
        EnvironmentState::Unrestricted { current } => plan.changes.push(Change {
            address,
            action: Action::Update,
            reason: Reason::Drift,
            fields: vec![FieldChange {
                path: "deployment_branch_policy".to_owned(),
                before: Some(current.clone()),
                after: Some(wanted_policy),
            }],
            why,
            help: Vec::new(),
        }),
        EnvironmentState::Missing => plan.changes.push(Change {
            address,
            action: Action::Create,
            reason: Reason::Config,
            fields: vec![
                FieldChange {
                    path: "name".to_owned(),
                    before: None,
                    after: Some(name.to_owned()),
                },
                FieldChange {
                    path: "deployment_branch_policy".to_owned(),
                    before: None,
                    after: Some(wanted_policy),
                },
            ],
            why,
            help: Vec::new(),
        }),
        EnvironmentState::Unreadable => plan.changes.push(Change {
            address,
            action: Action::Blocked,
            reason: Reason::Blocked,
            fields: Vec::new(),
            why,
            help: vec![
                "the credential cannot read the repository's environments".to_owned(),
                "apply with a credential that administers the repository".to_owned(),
            ],
        }),
    }
}

/// Whether the plan must know the "create pull requests" setting: a factory that acts with the
/// job's own token, and an agent that opens pull requests.
pub(crate) fn needs_pull_request_setting(shape: &FactoryShape) -> bool {
    shape.identity.kind == IdentityKind::ActionsToken
        && shape
            .agents
            .iter()
            .any(|agent| agent.writes.iter().any(|write| write.kind == "open-pr"))
}

pub(crate) fn wanted(label: &LabelWant) -> Wanted {
    Wanted {
        name: label.name.clone(),
        purpose: match &label.role {
            LabelRole::Intake => Purpose::Intake,
            LabelRole::Stage(id) => Purpose::Stage(id.clone()),
            LabelRole::Queued => Purpose::Queued,
            LabelRole::Status(status) => Purpose::Status((*status).to_owned()),
            LabelRole::Referenced => Purpose::Referenced,
            LabelRole::Target(repository) => Purpose::Target(repository.clone()),
        },
        why: label.why.clone(),
    }
}

#[cfg(test)]
mod tests;
