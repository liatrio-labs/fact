//! `fact doctor`: read-only checks of the environment, the credentials, and the repository
//! (`docs/specs/0003-cli-ux.md`, "`fact doctor`").
//!
//! The command reads the factory directory, then reads GitHub with `GET` requests only. It
//! prints one line for each check. Exit code `0` means no check failed.

use std::io::Write;
use std::sync::{Arc, Mutex};

use fact_adapters::auth::resolve_github_token;
use fact_adapters::doctor::state::collect;
use fact_adapters::doctor::{
    AgentNeeds, Check, FactoryNeeds, LimitSupport, LimitUse, Reference, ReferenceKind,
    ReferenceScope, Report, Status, check_limits, github,
};
use fact_adapters::github::{AuthIdentity, GitHubClient, GitHubError, RepositoryInfo};
use fact_adapters::http::block_on;
use fact_config::capability::{self, Support};
use fact_config::identity::IdentityKind;
use fact_config::inherit::{EffectiveAgent, Plain, Value};
use fact_config::policy::RepoName;
use fact_config::references::{RefKind, RefScope, references};
use fact_config::{Resolved, resolve};
use fact_diag::{Diagnostic, codes};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::GlobalArgs;
use crate::output::Output;
use crate::policy::home_repo;
use crate::validate;

mod app;
mod local;
mod managed;
mod vendor;

/// Exit code for a factory directory that is invalid (spec 0003, exit code 3).
const INVALID_DIRECTORY: u8 = 3;
/// Exit code for an authentication or permission problem.
const AUTH_ERROR: u8 = 4;
/// Exit code for a remote error after retries.
const REMOTE_ERROR: u8 = 5;
/// Exit code for a missing prerequisite, such as a secret that agents name.
const MISSING_PREREQUISITE: u8 = 7;
/// Exit code for a failure that is not covered above.
const RUNTIME: u8 = 1;

#[derive(Debug, Serialize)]
struct DoctorDocument<'a> {
    schema: &'static str,
    fact_version: &'static str,
    repository: Option<&'a str>,
    ok: usize,
    warnings: usize,
    failures: usize,
    skipped: usize,
    checks: &'a [Check],
}

/// Run `fact doctor` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(global: &GlobalArgs, output: &mut Output<O, E>) -> u8 {
    run_with_deps(global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    let found = match validate::find(global) {
        Ok(found) => found,
        Err((_, diagnostic)) => {
            output.diagnostic(&diagnostic);
            return INVALID_DIRECTORY;
        }
    };
    let resolved = resolve(&found.files);
    if resolved.report.errors() > 0 {
        for finding in &resolved.report.findings {
            output.diagnostic(finding);
        }
        return finish(
            vec![
                Check::fail(
                    "factory",
                    format!(
                        "{} has {} {}",
                        found.label,
                        resolved.report.errors(),
                        if resolved.report.errors() == 1 {
                            "error"
                        } else {
                            "errors"
                        }
                    ),
                )
                .fix("run `fact validate` and fix the errors first"),
            ],
            None,
            INVALID_DIRECTORY,
            global,
            output,
        );
    }

    let needs = needs_of(&resolved, &found.label);
    let mut checks = vec![Check::ok(
        "factory",
        format!(
            "{} valid ({} {})",
            found.label,
            needs.agents.len(),
            if needs.agents.len() == 1 {
                "agent"
            } else {
                "agents"
            }
        ),
    )];
    let repo = home_repo(&found.dir, global.repo.as_deref());
    checks.extend(local::checks(&found, &resolved, repo.as_ref()));
    let (remote, exit) = if global.offline {
        (offline_checks(&needs), 0)
    } else {
        github_checks(
            global,
            deps,
            repo.as_ref(),
            (&needs, resolved.shape.as_ref()),
            output,
        )
    };
    checks.extend(remote);
    if !global.offline {
        checks.extend(vendor::checks(&resolved, deps));
    }
    let exit = exit_code(&checks, exit);
    let repository = repo.as_ref().map(ToString::to_string);
    finish(checks, repository.as_deref(), exit, global, output)
}

/// The exit code: a specific problem from the remote part wins over a plain failed check.
fn exit_code(checks: &[Check], remote: u8) -> u8 {
    if remote != 0 {
        remote
    } else if checks.iter().any(|check| check.status == Status::Fail) {
        MISSING_PREREQUISITE
    } else {
        0
    }
}

fn offline_checks(needs: &FactoryNeeds) -> Vec<Check> {
    let mut checks = github::offline();
    checks.push(check_limits(needs));
    checks
}

fn finish<O: Write, E: Write>(
    checks: Vec<Check>,
    repository: Option<&str>,
    exit: u8,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    let report = Report { checks };
    if global.json {
        return print_json(&report, repository, exit, output);
    }
    print_human(&report, output);
    exit
}

fn github_checks<O: Write, E: Write>(
    global: &GlobalArgs,
    deps: &AuthDeps,
    repo: Option<&RepoName>,
    (needs, shape): (&FactoryNeeds, Option<&fact_config::plan::FactoryShape>),
    output: &mut Output<O, E>,
) -> (Vec<Check>, u8) {
    let resolved =
        match resolve_github_token(deps.env.as_ref(), deps.store.as_ref(), deps.gh.as_ref()) {
            Ok(resolved) => resolved,
            Err(error) => {
                let diagnostic = error.to_diagnostic();
                let check = failed_from("github.auth", "GitHub: no credentials found", &diagnostic);
                return (vec![check, check_limits(needs)], AUTH_ERROR);
            }
        };
    let Some(repo) = repo else {
        let check = Check::fail("github.repository", "cannot tell which repository to check")
            .fix("pass --repo owner/name, or run fact in a checkout that has an `origin` remote");
        return (vec![check, check_limits(needs)], RUNTIME);
    };
    let transport = match deps.http_transport() {
        Ok(transport) => transport,
        Err(diagnostic) => {
            let check = failed_from(
                "github.auth",
                "GitHub: cannot start the HTTP client",
                &diagnostic,
            );
            return (vec![check, check_limits(needs)], RUNTIME);
        }
    };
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
    let mut outcome = read_github(&client, repo, resolved.source.label(), needs);
    if outcome.1 == 0
        && let Some(shape) = shape
    {
        outcome.0.extend(app::checks(&client, repo, shape, deps));
        outcome
            .0
            .extend(managed::checks(&client, repo, shape, deps));
    }
    if let Ok(guard) = traces.lock() {
        for line in guard.iter() {
            output.hint(line);
        }
    }
    outcome
}

fn read_github(
    client: &GitHubClient,
    repo: &RepoName,
    source: &str,
    needs: &FactoryNeeds,
) -> (Vec<Check>, u8) {
    let basics = block_on(async {
        let identity = client.authenticated_user().await?;
        let repository = client.repository(repo.owner(), repo.name()).await?;
        Ok::<_, GitHubError>((identity, repository))
    });
    match basics {
        Ok(Ok((identity, repository))) => {
            (evaluate(client, &identity, source, repository, needs), 0)
        }
        Ok(Err(error)) => remote_failure(&error, repo, needs),
        Err(error) => {
            let diagnostic = Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                .note(error.to_string());
            (
                vec![failed_from(
                    "github.auth",
                    "GitHub: checks did not run",
                    &diagnostic,
                )],
                RUNTIME,
            )
        }
    }
}

fn evaluate(
    client: &GitHubClient,
    identity: &AuthIdentity,
    source: &str,
    repository: RepositoryInfo,
    needs: &FactoryNeeds,
) -> Vec<Check> {
    let read_stores = needs
        .agents
        .iter()
        .any(|agent| !agent.references.is_empty());
    match block_on(collect(client, repository, read_stores)) {
        Ok(state) => github::evaluate(identity, source, &state, needs),
        Err(error) => {
            let diagnostic = Diagnostic::new(&codes::MW0003, "could not run the async runtime")
                .note(error.to_string());
            vec![failed_from(
                "github",
                "GitHub: checks did not run",
                &diagnostic,
            )]
        }
    }
}

/// The lines for a failure of the first two reads, which every other check depends on.
fn remote_failure(error: &GitHubError, repo: &RepoName, needs: &FactoryNeeds) -> (Vec<Check>, u8) {
    let (check, exit) = match error {
        GitHubError::Unauthorized { .. } => (
            Check::fail("github.auth", "GitHub: the credential was rejected")
                .fix("run `fact auth login github`, or check `GH_TOKEN`"),
            AUTH_ERROR,
        ),
        GitHubError::Api { status, .. } if *status == 404 => (
            Check::fail(
                "github.access",
                format!("{repo}: GitHub says it does not exist or you cannot see it"),
            )
            .fix("check the name with --repo owner/name, and that the credential can read it"),
            AUTH_ERROR,
        ),
        other => {
            let diagnostic = other.to_diagnostic();
            (
                failed_from("github.access", "GitHub: a request failed", &diagnostic),
                if other.is_auth_or_permission() {
                    AUTH_ERROR
                } else {
                    REMOTE_ERROR
                },
            )
        }
    };
    (vec![check, check_limits(needs)], exit)
}

fn failed_from(id: &'static str, summary: &str, diagnostic: &Diagnostic) -> Check {
    let mut check = Check::fail(id, summary);
    for note in diagnostic.notes() {
        check = check.note(note.clone());
    }
    for help in diagnostic.help_lines() {
        check = check.fix(help.clone());
    }
    check
}

fn needs_of(resolved: &Resolved, label: &str) -> FactoryNeeds {
    let agents = resolved
        .agents
        .iter()
        .map(|agent| agent_needs(agent, resolved))
        .collect();
    FactoryNeeds {
        directory: label.to_owned(),
        agents,
        token_only: resolved
            .shape
            .as_ref()
            .is_some_and(|shape| shape.identity.kind == IdentityKind::ActionsToken),
    }
}

fn agent_needs(agent: &EffectiveAgent, resolved: &Resolved) -> AgentNeeds {
    let provider = match agent.get("provider").map(|setting| &setting.value) {
        Some(Value::Plain(Plain::Text(name))) => name.clone(),
        _ => String::new(),
    };
    let opens_pull_request = resolved.facts.as_ref().is_some_and(|facts| {
        facts
            .agents
            .iter()
            .any(|facts| facts.id == agent.id && facts.pull_request.is_some())
    });
    AgentNeeds {
        id: agent.id.clone(),
        pushes_with_own_identity: capability::pushes_with_own_identity(&provider),
        provider,
        opens_pull_request,
        limits: limits_of(agent),
        references: references(agent).into_iter().map(reference_of).collect(),
    }
}

fn limits_of(agent: &EffectiveAgent) -> Vec<LimitUse> {
    capability::set_limits(agent)
        .into_iter()
        .filter_map(|limit| {
            let support = match limit.support? {
                Support::Native => LimitSupport::Native,
                Support::Emulated => LimitSupport::Emulated,
                Support::Unsupported => LimitSupport::Unsupported,
            };
            Some(LimitUse {
                name: limit.name,
                support,
            })
        })
        .collect()
}

fn reference_of(found: fact_config::references::SecretRef) -> Reference {
    Reference {
        kind: match found.kind {
            RefKind::Secret => ReferenceKind::Secret,
            RefKind::Variable => ReferenceKind::Variable,
        },
        name: found.name,
        scope: match found.scope {
            RefScope::Unspecified => ReferenceScope::Unspecified,
            RefScope::Repo => ReferenceScope::Repo,
            RefScope::Org | RefScope::OrgAll => ReferenceScope::Org,
        },
    }
}

fn print_human<O: Write, E: Write>(report: &Report, output: &mut Output<O, E>) {
    for check in &report.checks {
        output.result_hanging(
            &format!("  {:<6}", check.status.as_str()),
            8,
            &check.summary,
        );
        for note in &check.notes {
            output.result_hanging("        note: ", 14, note);
        }
        for fix in &check.fix {
            output.result_hanging("        fix: ", 13, fix);
        }
        if let Some(rule) = check.rule {
            output.result(&format!("        see: fact explain {rule}"));
        }
    }
    output.result("");
    output.result(&summary_line(report));
}

fn summary_line(report: &Report) -> String {
    let warnings = report.count(Status::Warn);
    let failures = report.count(Status::Fail);
    if warnings == 0 && failures == 0 {
        return "all checks passed.".to_owned();
    }
    format!(
        "{} {}, {} {}.",
        warnings,
        if warnings == 1 { "warning" } else { "warnings" },
        failures,
        if failures == 1 { "failure" } else { "failures" },
    )
}

fn print_json<O: Write, E: Write>(
    report: &Report,
    repository: Option<&str>,
    exit: u8,
    output: &mut Output<O, E>,
) -> u8 {
    let document = DoctorDocument {
        schema: "fact.doctor/v1",
        fact_version: env!("CARGO_PKG_VERSION"),
        repository,
        ok: report.count(Status::Ok),
        warnings: report.count(Status::Warn),
        failures: report.count(Status::Fail),
        skipped: report.count(Status::Skip),
        checks: &report.checks,
    };
    match serde_json::to_string_pretty(&document) {
        Ok(text) => {
            output.result(&text);
            exit
        }
        Err(error) => {
            output.diagnostic(
                &Diagnostic::new(&codes::MW0003, "could not write the report as JSON")
                    .note(error.to_string()),
            );
            RUNTIME
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use anstream::{AutoStream, ColorChoice};
    use clap::Parser;
    use fact_adapters::auth::{
        DEFAULT_GITHUB_WEB_URL, EnvLookup, GhCli, TokenStore, TokenStoreError,
    };
    use fact_adapters::github::DEFAULT_GITHUB_API_URL;
    use fact_adapters::http::{HttpTransport, ZeroJitter};
    use fact_adapters::secret::SecretString;
    use fact_testkit::SyncClock;
    use fact_testkit::http::{
        Cassette, Exchange, RecordedRequest, RecordedResponse, ReplayTransport,
    };

    use super::*;
    use crate::cli::{Cli, Command};

    #[derive(Debug, Default)]
    struct Env(BTreeMap<String, String>);

    impl EnvLookup for Env {
        fn var(&self, name: &str) -> Option<String> {
            self.0.get(name).cloned()
        }
    }

    #[derive(Debug)]
    struct EmptyStore;

    impl TokenStore for EmptyStore {
        fn get(&self, _: &str, _: &str) -> Result<Option<SecretString>, TokenStoreError> {
            Ok(None)
        }

        fn set(&self, _: &str, _: &str, _: &SecretString) -> Result<(), TokenStoreError> {
            Ok(())
        }

        fn delete(&self, _: &str, _: &str) -> Result<bool, TokenStoreError> {
            Ok(false)
        }
    }

    #[derive(Debug)]
    struct NoGh;

    impl GhCli for NoGh {
        fn auth_token(&self) -> Result<Option<SecretString>, String> {
            Ok(None)
        }
    }

    #[derive(Debug)]
    struct NoBrowser;

    impl fact_adapters::auth::BrowserOpener for NoBrowser {
        fn open(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn fake_token() -> String {
        format!("{}{}", "ghp_", "FAKE0000000000000000000000000000000")
    }

    fn cassette_path(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../fact-testkit/tests/cassettes")
            .join(format!("doctor-github-{name}.json"))
    }

    fn factory_path(name: &str) -> String {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/doctor")
            .join(name)
            .display()
            .to_string()
    }

    fn deps(token: bool, replay: Option<ReplayTransport>) -> AuthDeps {
        let clock = Arc::new(SyncClock::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        ));
        let env = if token {
            Env(BTreeMap::from([("GH_TOKEN".to_owned(), fake_token())]))
        } else {
            Env::default()
        };
        AuthDeps {
            env: Arc::new(env),
            store: Arc::new(EmptyStore),
            cursor_store: Arc::new(fact_adapters::cursor::auth::MemoryCredentialStore::default()),
            gh: Arc::new(NoGh),
            browser: Arc::new(NoBrowser),
            transport: replay.map(|replay| Arc::new(replay) as Arc<dyn HttpTransport>),
            clock: clock.clone(),
            sleeper: clock,
            jitter: Arc::new(ZeroJitter),
            api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
            web_base_url: DEFAULT_GITHUB_WEB_URL.to_owned(),
            cursor_api_base_url: fact_adapters::cursor::auth::DEFAULT_CURSOR_API_URL.to_owned(),
            cursor_web_base_url: fact_adapters::cursor::auth::DEFAULT_CURSOR_WEB_URL.to_owned(),
        }
    }

    fn replay(name: &str) -> ReplayTransport {
        ReplayTransport::from_file(&cassette_path(name)).expect("the cassette loads")
    }

    fn doctor(args: &[&str], factory: &str, deps: &AuthDeps) -> (u8, String, String) {
        let directory = factory_path(factory);
        let mut line = vec!["fact", "--directory", &directory, "--repo", "acme/web"];
        line.extend_from_slice(args);
        line.push("doctor");
        let cli = Cli::try_parse_from(&line).expect("the command line parses");
        assert!(matches!(cli.command, Command::Doctor));
        let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
        let mut output = Output::new(plain(), plain());
        let code = run_with_deps(&cli.global, deps, &mut output);
        let (out, err) = output.into_parts();
        (
            code,
            String::from_utf8(out.into_inner()).expect("stdout is text"),
            String::from_utf8(err.into_inner()).expect("stderr is text"),
        )
    }

    fn assert_no_token(out: &str, err: &str) {
        assert!(!out.contains(&fake_token()), "{out}");
        assert!(!err.contains(&fake_token()), "{err}");
    }

    #[test]
    fn a_healthy_repository_passes_every_check() {
        let transport = replay("healthy");
        let deps = deps(true, Some(transport));
        let (code, out, err) = doctor(&[], "healthy", &deps);
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(err, "");
        assert_no_token(&out, &err);
        insta::assert_snapshot!("healthy", out);
    }

    #[test]
    fn a_token_only_factory_is_marked_so_that_the_pull_request_setting_is_a_failure() {
        use fact_config::SourceFile;
        let agent = "---\ndescription: Do one job.\nprovider: claude-code-action\ntrigger: intake\noutputs:\n  open-pr: { max: 1 }\napproval:\n  after: { wait-for: pr-merged }\n---\nGo.\n";
        let needs = |factory: &str| {
            let files = [
                SourceFile {
                    path: ".fact/agents/_factory.md".to_owned(),
                    text: factory.to_owned(),
                },
                SourceFile {
                    path: ".fact/agents/coder.md".to_owned(),
                    text: agent.to_owned(),
                },
            ];
            needs_of(&resolve(&files), ".fact/agents")
        };
        let token = needs(
            "---\nversion: 1\nname: acme\nidentities:\n  github: { kind: actions-token }\n---\nShared.\n",
        );
        assert!(token.token_only);
        assert!(token.agents.iter().all(|agent| agent.opens_pull_request));
        assert!(!needs("---\nversion: 1\nname: acme\n---\nShared.\n").token_only);
    }

    #[test]
    fn the_replay_for_a_healthy_repository_is_used_up() {
        let transport = Arc::new(replay("healthy"));
        let mut deps = deps(true, None);
        deps.transport = Some(Arc::clone(&transport) as Arc<dyn HttpTransport>);
        let (code, out, _) = doctor(&[], "healthy", &deps);
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            transport.remaining(),
            0,
            "doctor made fewer reads than recorded"
        );
    }

    #[test]
    fn findings_name_s009_s010_and_s017_and_a_missing_secret() {
        let deps = deps(true, Some(replay("findings")));
        let (code, out, err) = doctor(&[], "findings", &deps);
        assert_eq!(code, MISSING_PREREQUISITE, "{out}{err}");
        for rule in ["MW-S009", "MW-S010", "MW-S017"] {
            assert!(
                out.contains(&format!("see: fact explain {rule}")),
                "{rule}: {out}"
            );
        }
        assert!(out.contains("secret FACT_CURSOR_API_KEY missing"), "{out}");
        assert_no_token(&out, &err);
        insta::assert_snapshot!("findings", out);
    }

    #[test]
    fn json_output_carries_the_same_checks_and_counts() {
        let deps = deps(true, Some(replay("findings")));
        let (code, out, err) = doctor(&["--json"], "findings", &deps);
        assert_eq!(code, MISSING_PREREQUISITE, "{err}");
        let document: serde_json::Value = serde_json::from_str(&out).expect("stdout is JSON");
        assert_eq!(document["schema"], "fact.doctor/v1");
        assert_eq!(document["repository"], "acme/web");
        assert_eq!(document["failures"], 1);
        let rules: Vec<_> = document["checks"]
            .as_array()
            .expect("checks is a list")
            .iter()
            .filter_map(|check| check["rule"].as_str())
            .collect();
        assert_eq!(rules, ["MW-S009", "MW-S017", "MW-S010"]);
        let mut document = document;
        document["fact_version"] = "[version]".into();
        let pretty = serde_json::to_string_pretty(&document).expect("the document prints");
        insta::assert_snapshot!("findings_json", pretty);
    }

    #[test]
    fn settings_that_mw_cannot_read_are_warnings_and_never_findings() {
        let deps = deps(true, Some(replay("unreadable")));
        let (code, out, err) = doctor(&[], "healthy", &deps);
        assert_eq!(code, 0, "{out}{err}");
        assert!(
            !out.contains("(MW-S0"),
            "an unread setting is not a finding: {out}"
        );
        assert!(!out.contains("see: fact explain"), "{out}");
        insta::assert_snapshot!("unreadable", out);
    }

    #[test]
    fn offline_runs_the_local_checks_and_skips_github() {
        let deps = deps(true, None);
        let (code, out, err) = doctor(&["--offline"], "findings", &deps);
        assert_eq!(code, 0, "{out}{err}");
        insta::assert_snapshot!("offline", out);
    }

    #[test]
    fn missing_credentials_fail_with_the_auth_exit_code() {
        let deps = deps(false, None);
        let (code, out, _) = doctor(&[], "healthy", &deps);
        assert_eq!(code, AUTH_ERROR, "{out}");
        assert!(out.contains("fail  GitHub: no credentials found"), "{out}");
        assert!(out.contains("fix: "), "{out}");
    }

    #[test]
    fn a_rejected_credential_fails_with_the_auth_exit_code() {
        let rejected = Cassette::new(vec![Exchange {
            request: RecordedRequest {
                method: "GET".to_owned(),
                path: "/user".to_owned(),
                headers: BTreeMap::new(),
                body: None,
            },
            response: RecordedResponse {
                status: 401,
                headers: BTreeMap::new(),
                body: r#"{"message":"Bad credentials","status":"401"}"#.to_owned(),
            },
        }]);
        let deps = deps(true, Some(ReplayTransport::new(rejected)));
        let (code, out, err) = doctor(&[], "healthy", &deps);
        assert_eq!(code, AUTH_ERROR, "{out}{err}");
        assert!(
            out.contains("fail  GitHub: the credential was rejected"),
            "{out}"
        );
        assert_no_token(&out, &err);
    }

    #[test]
    fn an_invalid_factory_stops_before_any_remote_read() {
        let deps = deps(true, None);
        let (code, out, err) = doctor(&[], "invalid", &deps);
        assert_eq!(code, INVALID_DIRECTORY, "{out}{err}");
        assert!(err.contains("MW0410"), "{err}");
        assert!(out.contains("fail  .fact/agents has 1 error"), "{out}");
    }
}
