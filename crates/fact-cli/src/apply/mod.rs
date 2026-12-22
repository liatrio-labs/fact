//! `fact apply`: make GitHub match the plan (`docs/specs/0003-cli-ux.md`, "`fact apply`").
//!
//! It computes a fresh plan, prints it, and asks once. It then runs the steps in order, one line
//! each, and updates the inventory after every step so that an interrupted apply resumes by
//! running again. This slice applies labels. Files, secrets, and the app come in later slices.

mod clock;
mod document;
mod prompt;

use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::time::{Duration, Instant, SystemTime};

use fact_adapters::actions;
use fact_adapters::cursor::automation::render_settings;
use fact_adapters::github::{GitHubClient, RepoRole};
use fact_adapters::http::{BoxFuture, block_on};
use fact_adapters::issue_template;
use fact_adapters::plan::apply::{
    self, ApplyError, Context, Executed, Executor as ApplyExecutor, Outcome, Step, StepReport,
};
use fact_adapters::plan::{Action, Address, Desired, InventoryEntry, labels};
use fact_adapters::pull::{self, FileChange};
use fact_config::Resolved;
use fact_config::plan::FactoryShape;
use fact_config::policy::RepoName;
use fact_diag::{Diagnostic, codes};

use self::document::ApplyDocument;
pub(crate) use self::prompt::{LivePrompter, Prompter};
use crate::auth::AuthDeps;
use crate::cli::{ApplyArgs, GlobalArgs};
use crate::lockfile;
use crate::output::Output;
use crate::plan::document::{PlanDocument, PlanPolicy, rfc3339};
use crate::plan::{self, Computed, Remote, remote_failure};
use crate::policy::{self, home_repo};
use crate::validate::Discovered;
use crate::workflows::{self, Local};

const USAGE: u8 = 2;
const INVALID_DIRECTORY: u8 = 3;
const AUTH_ERROR: u8 = 4;
/// A prerequisite is missing: no network, or a step that cannot run yet.
const BLOCKED: u8 = 7;
const STALE_PLAN: u8 = 9;
const RUNTIME: u8 = 1;
const INCOMPLETE: u8 = 6;
/// A journal this young may belong to an apply that is still running.
const FRESH_JOURNAL_SECONDS: u64 = 15 * 60;

/// Run `fact apply` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    args: &ApplyArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let mut prompter = LivePrompter::new(global);
    run_with_deps(args, global, &AuthDeps::live(), &mut prompter, output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &ApplyArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    prompter: &mut dyn Prompter,
    output: &mut Output<O, E>,
) -> u8 {
    plan::with_factory(global, output, |found, resolved, shape, graph, output| {
        let Some(repo) = home_repo(&found.dir, global.repo.as_deref()) else {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "cannot tell which repository to apply to").help(
                    "pass --repo owner/name, or run fact in a checkout that has an `origin` remote",
                ),
            );
            return RUNTIME;
        };
        let local = if args.skip_local {
            Local::none()
        } else {
            match workflows::prepare(found, shape, &repo) {
                Ok(local) => local,
                Err(diagnostics) => {
                    for diagnostic in &diagnostics {
                        output.diagnostic(diagnostic);
                    }
                    return RUNTIME;
                }
            }
        };
        let needs_github = args.pr || !args.skip_remote;
        if global.offline && needs_github {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0707,
                    "`fact apply` changes GitHub and cannot run offline",
                )
                .help("run it without --offline, or use `--skip-remote` to write the workflow files only"),
            );
            return BLOCKED;
        }
        let session = Session {
            args,
            global,
            deps,
            found,
            resolved,
            repo: &repo,
            shape,
            graph,
            local,
        };
        let code = session.run(prompter, output);
        if code == 0 && !global.json && !shape.uses_cursor_automations() {
            print_automation_settings(found, shape, &repo, output);
        }
        code
    })
}

fn print_automation_settings<O: Write, E: Write>(
    found: &Discovered,
    shape: &FactoryShape,
    repo: &RepoName,
    output: &mut Output<O, E>,
) {
    match crate::automation::settings_of(found, shape, repo) {
        Ok(all) if all.is_empty() => {}
        Ok(all) => {
            output.result("");
            output.result(
                "Cursor cannot be configured by fact. Enter these settings in Cursor, once for each automation:",
            );
            for settings in &all {
                output.result("");
                for line in render_settings(settings).lines() {
                    output.result(line);
                }
            }
        }
        Err(reason) => output.diagnostic(
            &Diagnostic::new(
                &codes::MW0411,
                "cannot print the settings of a Cursor automation",
            )
            .help(reason),
        ),
    }
}

struct Session<'a> {
    args: &'a ApplyArgs,
    global: &'a GlobalArgs,
    deps: &'a AuthDeps,
    found: &'a Discovered,
    resolved: &'a Resolved,
    repo: &'a RepoName,
    shape: &'a FactoryShape,
    graph: &'a fact_config::graph::Graph,
    local: Local,
}

impl Session<'_> {
    fn run<O: Write, E: Write>(
        mut self,
        prompter: &mut dyn Prompter,
        output: &mut Output<O, E>,
    ) -> u8 {
        let repository = self.repo.to_string();
        let client = if self.args.skip_remote && !self.args.pr {
            None
        } else {
            match plan::client(self.global, self.deps) {
                Ok(client) => Some(client),
                Err((diagnostic, exit)) => {
                    output.diagnostic(&diagnostic);
                    return exit;
                }
            }
        };
        let policy_client = if self.args.skip_remote {
            None
        } else {
            client.as_ref().map(|client| &client.client)
        };
        let (policy_outcome, plan_policy) = match self.prepare_policy(policy_client, output) {
            Ok(outcome) => outcome,
            Err(code) => return code,
        };

        let mut remote = match (&client, self.args.skip_remote) {
            (Some(client), false) => match self.read_remote(client, output) {
                Ok(remote) => Some(remote),
                Err(code) => return code,
            },
            _ => None,
        };
        if let Some(remote) = &mut remote
            && let Err(code) = self.maybe_login_cursor(remote, prompter, output)
        {
            return code;
        }
        if let Some(client) = &client
            && !self.args.skip_local
        {
            Self::warn_of_moved_tags(&client.client, &self.local.workflows, output);
        }

        let computed = match &remote {
            Some(remote) => Computed::new(
                self.shape,
                remote,
                &self.local,
                &self.args.target,
                false,
                self.cursor_plan_of(remote),
            ),
            None => Computed::local_only(&self.local, &self.args.target),
        };
        let model = computed.model(
            &repository,
            self.shape,
            plan_policy,
            false,
            self.global.verbose,
        );
        if !self.global.json {
            plan::print_lines(&plan::render::human_before_apply(&model), true, output);
        }
        if !computed.plan.has_changes() {
            if let (Some(client), Some(remote)) = (&client, &remote) {
                self.tidy_journal(&client.client, remote);
            }
            return if self.global.json {
                print_json(&ApplyDocument::new(&repository, "", Vec::new()), output)
            } else {
                0
            };
        }
        if let Some(path) = &self.args.plan
            && let Some(code) = self.check_saved_plan(path, &model, &policy_outcome, output)
        {
            return code;
        }
        if let Some(code) = Self::check_write_role(&repository, remote.as_ref(), output) {
            return code;
        }

        let now = self.deps.clock.now();
        if let Some(remote) = &remote
            && let Some(code) = self.check_journal(remote, now, prompter, output)
        {
            return code;
        }
        let steps = self.steps(&computed, remote.as_ref());
        if let Some(code) = self.confirm_changes(&repository, &steps, prompter, output) {
            return code;
        }
        let steps = Self::agree_to_adoptions(steps, prompter);
        self.write(
            client.as_ref().map(|client| &client.client),
            remote.as_ref(),
            &steps,
            now,
            output,
        )
    }

    fn check_write_role<O: Write, E: Write>(
        repository: &str,
        remote: Option<&Remote>,
        output: &mut Output<O, E>,
    ) -> Option<u8> {
        let role = remote.and_then(|remote| remote.role);
        if role.is_some_and(|role| role < RepoRole::Write) {
            output.diagnostic(
                &Diagnostic::new(
                    &codes::MW0604,
                    "the credential cannot write to the repository",
                )
                .note(format!(
                    "{repository} gives it {} access",
                    role.map_or("no", RepoRole::as_str)
                ))
                .help("use a token with write access, or ask an owner of the repository to apply"),
            );
            return Some(AUTH_ERROR);
        }
        None
    }

    fn maybe_login_cursor<O: Write, E: Write>(
        &self,
        remote: &mut Remote,
        prompter: &mut dyn Prompter,
        output: &mut Output<O, E>,
    ) -> Result<(), u8> {
        if !remote
            .cursor_automations
            .as_ref()
            .is_some_and(|read| read.auth_missing)
            || !prompter.interactive()
            || !prompter.confirm("Not signed in to Cursor / Grok Build. Sign in now via browser?")
        {
            return Ok(());
        }
        match crate::auth::authenticate_cursor(false, self.global, self.deps, output) {
            Ok(_) => {
                let entries = remote
                    .inventory
                    .as_ref()
                    .map_or(&[][..], |inv| inv.entries.as_slice());
                remote.cursor_automations =
                    plan::cursor_automations::read(self.shape, entries, self.deps);
                Ok(())
            }
            Err((diag, code)) => {
                output.diagnostic(&diag);
                Err(code)
            }
        }
    }

    fn cursor_plan_of(&self, remote: &Remote) -> Option<fact_adapters::plan::Plan> {
        remote.cursor_automations.as_ref().map(|read| {
            let entries = remote
                .inventory
                .as_ref()
                .map_or(&[][..], |inv| inv.entries.as_slice());
            plan::cursor_automations::compare(
                self.found, self.shape, self.graph, self.repo, read, entries,
            )
        })
    }

    fn confirm_changes<O: Write, E: Write>(
        &self,
        repository: &str,
        steps: &[Step],
        prompter: &mut dyn Prompter,
        output: &mut Output<O, E>,
    ) -> Option<u8> {
        let count = steps
            .iter()
            .filter(|step| step.change.action != Action::Blocked)
            .count();
        if self.global.yes || count == 0 {
            return None;
        }
        if !prompter.interactive() {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0605, "apply needs a person to confirm")
                    .note("there is no terminal to ask on, or prompts are turned off")
                    .help("review the plan with `fact plan`, then run `fact apply --yes`"),
            );
            return Some(USAGE);
        }
        let question = format!(
            "Apply {count} {} to {repository}?",
            if count == 1 { "change" } else { "changes" }
        );
        if !prompter.confirm(&question) {
            output.hint("  Cancelled. Nothing was written.");
            return Some(RUNTIME);
        }
        None
    }

    fn prepare_policy<O: Write, E: Write>(
        &mut self,
        policy_client: Option<&GitHubClient>,
        output: &mut Output<O, E>,
    ) -> Result<(policy::Outcome, Option<PlanPolicy>), u8> {
        let (policy_outcome, previous_policy) = match self.resolved.facts.as_ref() {
            Some(facts) => policy::evaluate_factory(
                &self.found.dir,
                facts,
                self.args.policy.as_deref(),
                self.args.ignore_policy,
                self.global,
                self.deps,
                policy_client,
            ),
            None => (policy::nothing(policy::Status::Skipped), None),
        };
        if !self.args.ignore_policy {
            for diagnostic in &policy_outcome.findings {
                output.diagnostic(diagnostic);
            }
            if policy_outcome.has_errors() {
                output.hint(
                    "  Apply refused: fix the org policy errors, or pass --ignore-policy (recorded in fact.lock; the required check still applies).",
                );
                return Err(INVALID_DIRECTORY);
            }
        }
        if !self.args.skip_local {
            let effective_policy_lock =
                policy_outcome.effective_policy_lock(previous_policy.as_ref());
            if let Err(diagnostics) =
                self.local
                    .attach_lock(self.found, self.graph, effective_policy_lock)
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

    fn read_remote<O: Write, E: Write>(
        &self,
        client: &plan::Client,
        output: &mut Output<O, E>,
    ) -> Result<Remote, u8> {
        let started = Instant::now();
        let remote = plan::read_remote(
            &client.client,
            self.repo,
            false,
            plan::environment_name(self.shape),
            plan::needs_pull_request_setting(self.shape),
            &self.shape.repos,
        );
        for line in client.traces() {
            output.hint(&line);
        }
        match remote {
            Ok(mut remote) => {
                remote.managed =
                    plan::managed::read(self.shape, self.repo, &client.client, self.deps);
                let inv_entries = remote
                    .inventory
                    .as_ref()
                    .map_or(&[][..], |inv| inv.entries.as_slice());
                remote.cursor_automations =
                    plan::cursor_automations::read(self.shape, inv_entries, self.deps);
                output.hint(&plan::read_line(self.repo, started, &client.client));
                if remote.secrets.is_none() && !self.shape.secrets.is_empty() {
                    output.hint(plan::UNCHECKED_SECRETS);
                }
                Ok(remote)
            }
            Err((diagnostic, exit)) => {
                output.diagnostic(&diagnostic);
                Err(exit)
            }
        }
    }

    /// With nothing to do, a journal from a stopped apply no longer says anything true. This
    /// removes it, quietly, when it is old enough that no other apply can still be using it.
    fn tidy_journal(&self, client: &fact_adapters::github::GitHubClient, remote: &Remote) {
        let Some(journal) = remote
            .inventory
            .as_ref()
            .and_then(|found| found.journal.as_ref())
        else {
            return;
        };
        let now = self.deps.clock.now();
        let fresh = clock::age(&journal.started_at, now)
            .is_none_or(|seconds| seconds < FRESH_JOURNAL_SECONDS);
        if fresh || remote.role.is_some_and(|role| role < RepoRole::Write) {
            return;
        }
        let Ok(Ok(user)) = block_on(client.authenticated_user()) else {
            return;
        };
        let apply_id = clock::apply_id(now, &self.repo.to_string());
        let factory = self.shape.name.clone().unwrap_or_default();
        let context = Context {
            owner: self.repo.owner(),
            repo: self.repo.name(),
            factory: &factory,
            by: &user.login,
            apply_id: &apply_id,
            fact_version: env!("CARGO_PKG_VERSION"),
        };
        let clock = self.deps.clock.clone();
        let stamp = move || rfc3339(clock.now());
        block_on(apply::clear_journal(client, &context, &stamp)).ok();
    }

    fn steps(&self, computed: &Computed, remote: Option<&Remote>) -> Vec<Step> {
        let wanted: Vec<_> = self.shape.labels.iter().map(plan::wanted).collect();
        let mut desired: Vec<Desired> = labels::desired(&wanted);
        desired.extend(plan::managed::desired(self.shape));
        desired.extend(plan::cursor_automations::desired(
            self.found, self.shape, self.graph, self.repo,
        ));
        computed
            .plan
            .changes
            .iter()
            .map(|change| Step {
                want: desired
                    .iter()
                    .find(|want| want.address.key() == change.address.key())
                    .cloned(),
                adopt: change.action == Action::Adopt
                    && self
                        .args
                        .adopt
                        .iter()
                        .any(|pattern| change.address.matches(pattern)),
                id: remote.and_then(|remote| {
                    remote
                        .labels
                        .iter()
                        .find(|label| label.name == change.address.name())
                        .and_then(|label| label.node_id.clone())
                }),
                change: change.clone(),
            })
            .collect()
    }

    /// `--yes` does not adopt. A person adopts each resource with `--adopt`, or says yes to it.
    fn agree_to_adoptions(mut steps: Vec<Step>, prompter: &mut dyn Prompter) -> Vec<Step> {
        if !prompter.interactive() {
            return steps;
        }
        for step in &mut steps {
            if step.change.action == Action::Adopt && !step.adopt {
                let question = format!(
                    "Adopt {}? fact adds its marker to it and manages it from now on.",
                    step.change.address.short()
                );
                step.adopt = prompter.confirm(&question);
            }
        }
        steps
    }

    fn check_saved_plan<O: Write, E: Write>(
        &self,
        path: &std::path::Path,
        model: &crate::plan::document::Model<'_>,
        policy_outcome: &policy::Outcome,
        output: &mut Output<O, E>,
    ) -> Option<u8> {
        let saved: serde_json::Value = match fs::read_to_string(path)
            .map_err(|error| error.to_string())
            .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
        {
            Ok(saved) => saved,
            Err(error) => {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "cannot read the saved plan")
                        .note(format!("{}: {error}", path.display()))
                        .help("save one with `fact plan --out <file>`"),
                );
                return Some(USAGE);
            }
        };
        let extra = if self.args.ignore_policy {
            &[][..]
        } else {
            &policy_outcome.findings[..]
        };
        let fresh = serde_json::to_value(PlanDocument::new(
            model,
            self.graph,
            self.deps.clock.now(),
            self.resolved.report.findings.iter().chain(extra),
        ))
        .unwrap_or(serde_json::Value::Null);
        let same = [
            "schema",
            "repository",
            "graph_digest",
            "policy",
            "changes",
            "observed",
        ]
        .iter()
        .all(|key| saved.get(key) == fresh.get(key));
        if same {
            return None;
        }
        output.diagnostic(
            &Diagnostic::new(&codes::MW0603, "the saved plan is out of date")
                .note(format!(
                    "{} no longer says what apply would do to {}",
                    path.display(),
                    model.repository
                ))
                .help("run `fact plan --out <file>` again, review it, and apply the new file"),
        );
        Some(STALE_PLAN)
    }

    fn check_journal<O: Write, E: Write>(
        &self,
        remote: &Remote,
        now: SystemTime,
        prompter: &mut dyn Prompter,
        output: &mut Output<O, E>,
    ) -> Option<u8> {
        let journal = remote.inventory.as_ref()?.journal.as_ref()?;
        let age = clock::age(&journal.started_at, now);
        let progress = format!("{} of {} steps", journal.done.len(), journal.planned.len());
        let fresh = age.is_some_and(|seconds| seconds < FRESH_JOURNAL_SECONDS);
        let when = age.map_or_else(|| "an unknown time ago".to_owned(), clock::ago);
        if !fresh {
            output.hint(&format!(
                "  The previous apply by {} stopped after {progress}, {when}. Finished steps are not repeated.",
                journal.by
            ));
            return None;
        }
        output.hint(&format!(
            "  Another apply may be running: {} by {} started {when} and has done {progress}.",
            journal.apply_id, journal.by
        ));
        if self.global.yes {
            return None;
        }
        if prompter.interactive() && prompter.confirm("Continue anyway?") {
            return None;
        }
        output.hint("  Stopped. Run fact apply again when the other apply is done.");
        Some(RUNTIME)
    }

    fn write<O: Write, E: Write>(
        &self,
        client: Option<&GitHubClient>,
        remote: Option<&Remote>,
        steps: &[Step],
        now: SystemTime,
        output: &mut Output<O, E>,
    ) -> u8 {
        let started = self.deps.clock.now();
        let apply_id = clock::apply_id(now, &self.repo.to_string());
        let (targets, steps): (Vec<Step>, Vec<Step>) = steps
            .iter()
            .cloned()
            .partition(|step| step.change.address.repository().is_some());
        let (files, labels): (Vec<Step>, Vec<Step>) = steps
            .iter()
            .cloned()
            .partition(|step| is_file(&step.change.address));
        let width = steps
            .iter()
            .chain(&targets)
            .map(|step| step.change.address.short().len())
            .max()
            .unwrap_or(0);
        output.hint("");
        let mut reports = Vec::new();
        if !labels.is_empty()
            && let (Some(client), Some(remote)) = (client, remote)
        {
            match self.write_labels(client, remote, &labels, &apply_id, width, output) {
                Ok(done) => reports.extend(done),
                Err(code) => return code,
            }
        }
        if !files.is_empty() {
            match self.write_files(client, &files, width, output) {
                Ok(done) => reports.extend(done),
                Err(code) => return code,
            }
        }
        if !targets.is_empty() {
            match self.write_targets(client, &targets, width, output) {
                Ok(done) => reports.extend(done),
                Err(code) => return code,
            }
        }
        let took = self
            .deps
            .clock
            .now()
            .duration_since(started)
            .unwrap_or(Duration::ZERO);
        finish(
            &self.repo.to_string(),
            &apply_id,
            &reports,
            took,
            self.global,
            output,
        )
    }

    fn show<O: Write, E: Write>(
        &self,
        report: &StepReport,
        width: usize,
        output: &mut Output<O, E>,
    ) {
        let text = line(report, width);
        if self.global.json {
            output.hint(&text);
        } else {
            output.result(&text);
        }
    }

    fn write_labels<O: Write, E: Write>(
        &self,
        client: &GitHubClient,
        remote: &Remote,
        steps: &[Step],
        apply_id: &str,
        width: usize,
        output: &mut Output<O, E>,
    ) -> Result<Vec<StepReport>, u8> {
        let by = match block_on(client.authenticated_user()) {
            Ok(Ok(user)) => user.login,
            Ok(Err(error)) => return Err(fail(&remote_failure(&error), output)),
            Err(error) => {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                        .note(error.to_string()),
                );
                return Err(RUNTIME);
            }
        };
        let factory = self.shape.name.clone().unwrap_or_default();
        let context = Context {
            owner: self.repo.owner(),
            repo: self.repo.name(),
            factory: &factory,
            by: &by,
            apply_id,
            fact_version: env!("CARGO_PKG_VERSION"),
        };
        let entries = remote
            .inventory
            .as_ref()
            .map(|inventory| inventory.entries.clone())
            .unwrap_or_default();
        let clock = self.deps.clock.clone();
        let stamp = move || rfc3339(clock.now());
        let executor = CombinedExecutor {
            managed: plan::managed::Executor {
                shape: self.shape,
                repo: self.repo,
                default_branch: &remote.default_branch,
                github: client,
                read: remote.managed.as_ref(),
            },
            cursor: plan::cursor_automations::Executor {
                found: self.found,
                shape: self.shape,
                graph: self.graph,
                repo: self.repo,
                read: remote.cursor_automations.as_ref(),
            },
        };
        let mut shown = |report: &StepReport| self.show(report, width, output);
        let outcome = block_on(apply::run_with(
            client, &context, steps, &entries, &stamp, &mut shown, &executor,
        ));
        match outcome {
            Ok(Ok(reports)) => Ok(reports),
            Ok(Err((error, reports))) => {
                Self::stopped(&error, &reports, steps, output);
                Err(INCOMPLETE)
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

    /// Writes the workflow files to the working tree, or with `--pr` to a branch of a pull
    /// request. A file that was not adopted is left alone.
    fn write_files<O: Write, E: Write>(
        &self,
        client: Option<&GitHubClient>,
        steps: &[Step],

        width: usize,
        output: &mut Output<O, E>,
    ) -> Result<Vec<StepReport>, u8> {
        let mut reports = Vec::new();
        let mut jobs: Vec<(&Step, Option<&str>)> = Vec::new();
        for step in steps {
            let skipped = match step.change.action {
                Action::Adopt if !step.adopt => Some(Outcome::Skipped(
                    "not written by fact; use --adopt to replace it".to_owned(),
                )),
                Action::Blocked | Action::Manual => Some(Outcome::Skipped(String::new())),
                _ => None,
            };
            if let Some(outcome) = skipped {
                let report = StepReport {
                    address: step.change.address.clone(),
                    action: step.change.action,
                    outcome,
                };
                self.show(&report, width, output);
                reports.push(report);
                continue;
            }
            let text = match step.change.action {
                Action::Delete => None,
                _ => self.text_of(&step.change.address),
            };
            jobs.push((step, text));
        }
        if jobs.is_empty() {
            return Ok(reports);
        }
        let place = if self.args.pr {
            let Some(client) = client else {
                return Err(RUNTIME);
            };
            let files: Vec<FileChange> = jobs
                .iter()
                .map(|(step, text)| FileChange {
                    path: Self::path_of(&step.change.address),
                    text: text.map(str::to_owned),
                })
                .collect();
            self.open_pull_request(client, &files, output)?
        } else {
            for (step, text) in &jobs {
                let path = Self::path_of(&step.change.address);
                if let Err(error) = workflows::write(&self.local.root, &path, *text) {
                    output.diagnostic(
                        &Diagnostic::new(&codes::MW0003, format!("cannot write {path}"))
                            .note(error.to_string()),
                    );
                    return Err(INCOMPLETE);
                }
            }
            String::new()
        };
        for (step, _) in jobs {
            let note = if place.is_empty() {
                Self::path_of(&step.change.address)
            } else {
                place.clone()
            };
            let report = StepReport {
                address: step.change.address.clone(),
                action: step.change.action,
                outcome: Outcome::Done(note),
            };
            self.show(&report, width, output);
            reports.push(report);
        }
        Ok(reports)
    }

    /// Opens one pull request in each target repository that needs its forwarding workflow
    /// written or removed. A target has no working tree, and the credential of the factory never
    /// pushes to a default branch, so a human merges each pull request.
    fn write_targets<O: Write, E: Write>(
        &self,
        client: Option<&GitHubClient>,
        steps: &[Step],
        width: usize,
        output: &mut Output<O, E>,
    ) -> Result<Vec<StepReport>, u8> {
        let mut reports = Vec::new();
        let mut repositories: Vec<&str> = Vec::new();
        for step in steps {
            if let Some(repository) = step.change.address.repository()
                && !repositories.contains(&repository)
            {
                repositories.push(repository);
            }
        }
        for repository in repositories {
            let own: Vec<&Step> = steps
                .iter()
                .filter(|step| step.change.address.repository() == Some(repository))
                .collect();
            let mut jobs: Vec<&Step> = Vec::new();
            for step in own {
                let skipped = match step.change.action {
                    Action::Adopt if !step.adopt => Some(Outcome::Skipped(
                        "not written by fact; use --adopt to replace it".to_owned(),
                    )),
                    Action::Blocked | Action::Manual => Some(Outcome::Blocked(
                        "cannot be read; `fact plan` says why".to_owned(),
                    )),
                    _ => None,
                };
                let Some(outcome) = skipped else {
                    jobs.push(step);
                    continue;
                };
                let report = StepReport {
                    address: step.change.address.clone(),
                    action: step.change.action,
                    outcome,
                };
                self.show(&report, width, output);
                reports.push(report);
            }
            if jobs.is_empty() {
                continue;
            }
            let Some(client) = client else {
                return Err(RUNTIME);
            };
            let files: Vec<FileChange> = jobs
                .iter()
                .map(|step| FileChange {
                    path: Self::path_of(&step.change.address),
                    text: match step.change.action {
                        Action::Delete => None,
                        _ => self.local.forward.as_ref().map(|flow| flow.text.clone()),
                    },
                })
                .collect();
            let Some(name) = RepoName::parse(repository) else {
                continue;
            };
            let place = Self::open_pull_request_in(client, &name, &files, output)?;
            for step in jobs {
                let report = StepReport {
                    address: step.change.address.clone(),
                    action: step.change.action,
                    outcome: Outcome::Done(place.clone()),
                };
                self.show(&report, width, output);
                reports.push(report);
            }
        }
        Ok(reports)
    }

    fn warn_of_moved_tags<O: Write, E: Write>(
        client: &GitHubClient,
        workflows: &[actions::Workflow],
        output: &mut Output<O, E>,
    ) {
        for finding in lockfile::moved_tags(client, &actions::used_pins(workflows)) {
            output.diagnostic(&finding);
        }
    }

    /// The path from the repository root of a file that apply writes.
    fn path_of(address: &Address) -> String {
        if address.adapter() == lockfile::ADAPTER {
            address.name().to_owned()
        } else if address.adapter() == issue_template::ADAPTER {
            issue_template::template_path(address.name())
        } else {
            workflows::workflow_path(address.name())
        }
    }

    /// The text of a file that apply writes, from what the files imply.
    fn text_of(&self, address: &Address) -> Option<&str> {
        if address.adapter() == lockfile::ADAPTER {
            return self
                .local
                .lock
                .as_ref()
                .filter(|lock| lock.shown == address.name())
                .map(|lock| lock.text.as_str());
        }
        if address.adapter() == issue_template::ADAPTER {
            return self
                .local
                .issue_template
                .as_ref()
                .map(|template| template.text.as_str());
        }
        self.local
            .workflows
            .iter()
            .find(|workflow| workflow.name == address.name())
            .map(|workflow| workflow.text.as_str())
    }

    fn open_pull_request<O: Write, E: Write>(
        &self,
        client: &GitHubClient,
        files: &[FileChange],
        output: &mut Output<O, E>,
    ) -> Result<String, u8> {
        Self::open_pull_request_in(client, self.repo, files, output)
    }

    fn open_pull_request_in<O: Write, E: Write>(
        client: &GitHubClient,
        repo: &RepoName,
        files: &[FileChange],
        output: &mut Output<O, E>,
    ) -> Result<String, u8> {
        let branch = deploy_branch(files);
        let title = "chore: update fact workflows";
        let mut body = String::from(
            "These files are generated by `fact apply` from the factory files. Do not edit them; change the factory files and run `fact apply` again.\n\n",
        );
        for file in files {
            let verb = if file.text.is_some() {
                "write"
            } else {
                "delete"
            };
            let _ = writeln!(body, "- {verb} `{}`", file.path);
        }
        let opened = block_on(pull::open(
            client,
            repo.owner(),
            repo.name(),
            &branch,
            files,
            pull::Proposal {
                title,
                body: &body,
                draft: false,
            },
        ));
        match opened {
            Ok(Ok(opened)) if opened.already_open => {
                output.hint(&format!(
                    "  A pull request for these files is already open: {}",
                    opened.url
                ));
                Ok(format!("pull request #{} (already open)", opened.number))
            }
            Ok(Ok(opened)) => {
                output.hint(&format!("  Opened pull request {}", opened.url));
                Ok(format!("pull request #{}", opened.number))
            }
            Ok(Err(error)) => {
                output.diagnostic(&remote_failure(&error).0);
                Err(INCOMPLETE)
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

    fn stopped<O: Write, E: Write>(
        error: &ApplyError,
        reports: &[StepReport],
        steps: &[Step],
        output: &mut Output<O, E>,
    ) {
        let diagnostic = match error {
            ApplyError::GitHub(error) => *remote_failure(error).0,
            ApplyError::NotOwned(name) => Diagnostic::new(
                &codes::MW0602,
                format!("label `{name}` exists and fact did not create it"),
            )
            .help("run `fact apply --adopt` with its address to let fact manage it, or rename it in the agent files"),
            other => Diagnostic::new(&codes::MW0003, "apply stopped").note(other.to_string()),
        };
        output.diagnostic(&diagnostic);
        let done = reports
            .iter()
            .filter(|report| matches!(report.outcome, Outcome::Done(_)))
            .count();
        let total = steps
            .iter()
            .filter(|step| !matches!(step.change.action, Action::Blocked | Action::Manual))
            .count();
        output.hint(&format!(
            "  Apply stopped after {done} of {total} steps. Run `fact apply` again to continue; finished steps are not repeated."
        ));
    }
}

struct CombinedExecutor<'a> {
    managed: plan::managed::Executor<'a>,
    cursor: plan::cursor_automations::Executor<'a>,
}

impl ApplyExecutor for CombinedExecutor<'_> {
    fn carry_out<'a>(
        &'a self,
        step: &'a Step,
        known: Option<&'a InventoryEntry>,
    ) -> Option<BoxFuture<'a, Result<Executed, ApplyError>>> {
        self.managed
            .carry_out(step, known)
            .or_else(|| self.cursor.carry_out(step, known))
    }
}

/// A file in the working tree that apply writes: a workflow, an issue template, or the lock.
fn is_file(address: &Address) -> bool {
    (address.adapter() == actions::ADAPTER && address.kind() == actions::KIND)
        || (address.adapter() == issue_template::ADAPTER && address.kind() == issue_template::KIND)
        || (address.adapter() == lockfile::ADAPTER && address.kind() == lockfile::KIND)
}

/// The branch for a set of files. The same files give the same name, so running `--pr` again
/// before the first pull request is merged finds that pull request and opens no second one.
fn deploy_branch(files: &[FileChange]) -> String {
    let mut text = String::new();
    for file in files {
        let _ = write!(text, "{}\0", file.path);
        match &file.text {
            Some(body) => {
                let _ = write!(text, "w{body}\0");
            }
            None => text.push_str("d\0"),
        }
    }
    let digest = actions::text_digest(&text);
    let short: String = digest
        .trim_start_matches("sha256:")
        .chars()
        .take(10)
        .collect();
    format!("fact/deploy-{short}")
}

fn fail<O: Write, E: Write>(failure: &(Box<Diagnostic>, u8), output: &mut Output<O, E>) -> u8 {
    output.diagnostic(&failure.0);
    failure.1
}

fn line(report: &StepReport, width: usize) -> String {
    let (mark, verb, detail) = match (&report.outcome, report.action) {
        (Outcome::Done(note), action) => ("✓", verb(action), note.as_str()),
        (Outcome::Skipped(why), action) => ("–", skipped_verb(action), why.as_str()),
        (Outcome::Blocked(why), _) => ("!", "blocked", why.as_str()),
    };
    let name = match report.address.repository() {
        Some(repository) => format!(
            "{} {} in {repository}",
            report.address.kind(),
            report.address.name()
        ),
        None => format!("{} {}", report.address.kind(), report.address.name()),
    };
    if detail.is_empty() {
        format!("  {mark} {verb:<8} {name}")
    } else {
        format!("  {mark} {verb:<8} {name:<width$}   {detail}")
    }
}

fn verb(action: Action) -> &'static str {
    match action {
        Action::Create => "create",
        Action::Update => "update",
        Action::Delete => "delete",
        Action::Adopt => "adopt",
        Action::Release => "release",
        Action::Reclaim => "reclaim",
        Action::Blocked => "blocked",
        Action::Manual => "manual",
    }
}

fn skipped_verb(action: Action) -> &'static str {
    match action {
        Action::Adopt => "adopt",
        Action::Manual => "manual",
        _ => "skip",
    }
}

fn finish<O: Write, E: Write>(
    repository: &str,
    apply_id: &str,
    reports: &[StepReport],
    took: Duration,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let count = |wanted: fn(&Outcome) -> bool| {
        reports
            .iter()
            .filter(|report| wanted(&report.outcome))
            .count()
    };
    let done = count(|outcome| matches!(outcome, Outcome::Done(_)));
    let skipped = count(|outcome| matches!(outcome, Outcome::Skipped(_)));
    let blocked = count(|outcome| matches!(outcome, Outcome::Blocked(_)));
    if global.json {
        let printed = print_json(
            &ApplyDocument::new(repository, apply_id, reports.to_vec()),
            output,
        );
        return if printed == 0 && blocked > 0 {
            BLOCKED
        } else {
            printed
        };
    }
    let mut text = format!(
        "\nApplied {done} {} in {:.1} s.",
        if done == 1 { "change" } else { "changes" },
        took.as_secs_f64()
    );
    if skipped > 0 {
        let _ = write!(text, " {skipped} skipped.");
    }
    if blocked > 0 {
        let _ = write!(text, " {blocked} blocked.");
    }
    output.result(&text);
    if blocked > 0 {
        output.hint("  Fix what blocks them, then run `fact apply` again.");
        return BLOCKED;
    }
    let mut written: Vec<String> = Vec::new();
    for report in reports {
        if is_file(&report.address)
            && let Outcome::Done(note) = &report.outcome
            && !note.starts_with("pull request")
            && let Some(directory) = std::path::Path::new(note).parent()
        {
            let directory = directory.to_string_lossy().into_owned();
            if !written.contains(&directory) {
                written.push(directory);
            }
        }
    }
    if written.is_empty() {
        output.hint("  Next: `fact plan` should now show no changes.");
    } else {
        output.hint(
            "  Next: commit and merge the files; the workflows take effect on the default branch:",
        );
        output.hint(&format!(
            "    git add {} && git commit -m \"chore: deploy factory\"",
            written.join(" ")
        ));
        output.hint("  (or run `fact apply --pr` to open the pull request for you)");
    }
    0
}

fn print_json<O: Write, E: Write>(document: &ApplyDocument, output: &mut Output<O, E>) -> u8 {
    match serde_json::to_string_pretty(document) {
        Ok(text) => {
            output.result(&text);
            0
        }
        Err(error) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not write the result as JSON")
                    .note(error.to_string()),
            );
            RUNTIME
        }
    }
}

#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod tests;
