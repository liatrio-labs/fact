//! `mw validate`: the agent files (`docs/specs/0002-agent-files.md`) and the org policy
//! (`docs/specs/0008-guardrails.md`). `--locked` also compares the files with `millwright.lock`.
//! `--watch` and SARIF are reported as not yet implemented.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use millwright_config::discover::{self, FACTORY_DIR};
use millwright_config::lint::{Accepted, Context, Visibility};
use millwright_config::policy::Facts;
use millwright_config::{Report, SourceFile, resolve_with};
use millwright_diag::render::JsonDiagnostic;
use millwright_diag::{Diagnostic, Severity, code, codes, github, json};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::{GlobalArgs, ValidateArgs, ValidateFormat, VisibilityArg};
use crate::commands;
use crate::lockfile;
use crate::output::Output;
use crate::policy::{self, Status, Summary};

/// Exit code for a factory directory that is invalid (spec 0003, exit code 3).
const INVALID_DIRECTORY: u8 = 3;
/// Exit code for a failure that is not a usage error.
const RUNTIME: u8 = 1;
/// Exit code for a usage mistake.
const USAGE: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Human,
    Json,
    Github,
}

#[derive(Debug, Serialize)]
struct ValidateDocument<'a> {
    schema: &'static str,
    mw_version: &'static str,
    directory: &'a str,
    files: usize,
    errors: usize,
    warnings: usize,
    policy: &'a Summary,
    accepted_risks: Vec<AcceptedRisk>,
    diagnostics: Vec<JsonDiagnostic>,
}

/// A risk that `security.accept` covers, as `--format json` shows it.
#[derive(Debug, Serialize)]
struct AcceptedRisk {
    rule: &'static str,
    agent: Option<String>,
    reason: String,
    expires: String,
    covered: usize,
}

impl From<&Accepted> for AcceptedRisk {
    fn from(accepted: &Accepted) -> Self {
        Self {
            rule: accepted.rule,
            agent: accepted.agent.clone(),
            reason: accepted.reason.clone(),
            expires: accepted.expires.to_string(),
            covered: accepted.covered,
        }
    }
}

/// What the security lint needs that the files do not say: today, and who can see the
/// repository, which `--visibility` gives until mw can ask GitHub.
pub(crate) fn lint_context(visibility: Option<VisibilityArg>) -> Context {
    Context {
        today: Some(policy::today()),
        visibility: visibility.map_or(Visibility::Unknown, Visibility::from),
    }
}

/// The factory directory as found: its label, its path, and its files.
pub(crate) struct Discovered {
    pub(crate) label: String,
    pub(crate) dir: PathBuf,
    pub(crate) files: Vec<SourceFile>,
}

/// Run `mw validate` and return the process exit code.
pub(crate) fn run<O: Write, E: Write>(
    args: &ValidateArgs,
    global: &GlobalArgs,
    output: &mut Output<O, E>,
) -> u8 {
    run_with_deps(args, global, &AuthDeps::live(), output)
}

pub(crate) fn run_with_deps<O: Write, E: Write>(
    args: &ValidateArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    output: &mut Output<O, E>,
) -> u8 {
    if let Some(flag) = unsupported_flag(args) {
        return commands::not_implemented(&format!("mw validate {flag}"), output);
    }
    let format = match format_of(args, global) {
        Ok(format) => format,
        Err(flag) => return commands::not_implemented(&format!("mw validate {flag}"), output),
    };

    if let Some(unknown) = args.rule.iter().find(|id| code::lookup(id).is_none()) {
        let help = match code::suggest(unknown) {
            Some(near) => format!("did you mean `{}`?", near.id),
            None => "rules look like `MW0402` or `MW-S001`".to_owned(),
        };
        output.diagnostic(
            &Diagnostic::new(&codes::MW0001, format!("unknown rule `{unknown}`")).help(help),
        );
        return USAGE;
    }

    let started = Instant::now();
    let (label, report, policy, accepted) = match find(global) {
        Ok(found) => {
            let resolved = resolve_with(&found.files, &lint_context(args.visibility));
            let mut report = resolved.report;
            let outcome = layer_8(
                args,
                global,
                deps,
                &found.dir,
                resolved.facts.as_ref(),
                output,
            );
            report.findings.extend(outcome.findings);
            if args.locked
                && report.errors() == 0
                && let Some(graph) = &resolved.graph
            {
                let shown = format!("{}/{}", found.label, millwright_config::lock::FILE_NAME);
                report.findings.extend(lockfile::locked_findings(
                    &found.dir,
                    &shown,
                    &found.files,
                    graph,
                ));
            }
            (found.label, report, outcome.summary, resolved.accepted)
        }
        Err((label, diagnostic)) => (
            label,
            Report {
                files: 0,
                findings: vec![*diagnostic],
            },
            Summary::of(Status::Skipped),
            Vec::new(),
        ),
    };

    let report = only_rules(report, &args.rule);
    let report = if args.strict { strict(report) } else { report };

    match format {
        Format::Human => print_human(&report, &accepted, started, output),
        Format::Json => {
            if let Err(error) = print_json(&report, &label, &policy, &accepted, output) {
                output.diagnostic(
                    &Diagnostic::new(&codes::MW0003, "could not write the report as JSON")
                        .note(error.to_string()),
                );
                return RUNTIME;
            }
        }
        Format::Github => {
            for finding in &report.findings {
                output.result(&github(finding));
            }
        }
    }
    exit_code(&report)
}

/// Layer 8: the org policy. It needs the settings of a factory with no errors.
fn layer_8<O: Write, E: Write>(
    args: &ValidateArgs,
    global: &GlobalArgs,
    deps: &AuthDeps,
    dir: &Path,
    facts: Option<&Facts>,
    output: &mut Output<O, E>,
) -> policy::Outcome {
    if args.ignore_policy {
        output.hint("policy: skipped by --ignore-policy; the required check still applies");
        return policy::nothing(Status::Ignored);
    }
    let Some(facts) = facts else {
        return policy::nothing(Status::Skipped);
    };
    let client = policy::optional_client(global, deps);
    policy::evaluate_factory(
        dir,
        facts,
        args.policy.as_deref(),
        false,
        global,
        deps,
        client.as_ref(),
    )
    .0
}

/// The label and the agent files of the factory directory. A failure carries the label to show
/// and the finding, so every output format can report it.
pub(crate) fn discover(
    global: &GlobalArgs,
) -> Result<(String, Vec<SourceFile>), (String, Box<Diagnostic>)> {
    find(global).map(|found| (found.label, found.files))
}

pub(crate) fn find(global: &GlobalArgs) -> Result<Discovered, (String, Box<Diagnostic>)> {
    let base = global
        .directory
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let fallback = global
        .dir
        .as_deref()
        .map_or_else(|| FACTORY_DIR.to_owned(), |dir| dir.display().to_string());
    let (label, dir) =
        locate(&base, global.dir.as_deref()).map_err(|diagnostic| (fallback, diagnostic))?;
    let files = discover::read_factory_dir(&dir, &label).map_err(|error| {
        (
            label.clone(),
            Box::new(
                Diagnostic::new(&codes::MW0423, "cannot read the factory directory")
                    .note(error.to_string()),
            ),
        )
    })?;
    Ok(Discovered { label, dir, files })
}

fn unsupported_flag(args: &ValidateArgs) -> Option<&'static str> {
    if args.watch { Some("--watch") } else { None }
}

fn format_of(args: &ValidateArgs, global: &GlobalArgs) -> Result<Format, &'static str> {
    if global.json {
        return Ok(Format::Json);
    }
    match args.format {
        ValidateFormat::Human => Ok(Format::Human),
        ValidateFormat::Json => Ok(Format::Json),
        ValidateFormat::Github => Ok(Format::Github),
        ValidateFormat::Sarif => Err("--format sarif"),
    }
}

/// The factory directory, and the label that diagnostics show for it. The label is relative to
/// `base` when it can be, so a finding reads `.millwright/agents/coder.md`.
fn locate(base: &Path, dir: Option<&Path>) -> Result<(String, PathBuf), Box<Diagnostic>> {
    let base = fs::canonicalize(base).map_err(|error| {
        Box::new(
            Diagnostic::new(&codes::MW0423, format!("cannot open `{}`", base.display()))
                .note(error.to_string()),
        )
    })?;
    let dir = match dir {
        Some(dir) => base.join(dir),
        None => discover::find_factory_dir(&base).ok_or_else(|| {
            Box::new(
                Diagnostic::new(&codes::MW0423, "no factory directory found")
                    .note(format!(
                        "looked for `{FACTORY_DIR}` from `{}` up to the repository root",
                        base.display()
                    ))
                    .help(format!(
                        "create `{FACTORY_DIR}/` at the repository root, or pass --dir"
                    )),
            )
        })?,
    };
    Ok((label(&base, &dir), dir))
}

fn label(base: &Path, dir: &Path) -> String {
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

fn print_human<O: Write, E: Write>(
    report: &Report,
    accepted: &[Accepted],
    started: Instant,
    output: &mut Output<O, E>,
) {
    for finding in &report.findings {
        output.diagnostic(finding);
    }
    for risk in accepted {
        output.hint(&format!(
            "accepted risk: {} for {} until {}: {}",
            risk.rule,
            risk.agent
                .as_deref()
                .map_or_else(|| "every agent".to_owned(), |agent| format!("`{agent}`")),
            risk.expires,
            risk.reason
        ));
    }
    output.result(&format!(
        "validate: {}, {} in {} ({})",
        plural(report.errors(), "error", "errors"),
        plural(report.warnings(), "warning", "warnings"),
        plural(report.files, "file", "files"),
        elapsed_text(started.elapsed())
    ));
}

fn elapsed_text(elapsed: std::time::Duration) -> String {
    if elapsed < std::time::Duration::from_millis(1) {
        "<1 ms".to_owned()
    } else {
        format!("{} ms", elapsed.as_millis())
    }
}

fn print_json<O: Write, E: Write>(
    report: &Report,
    label: &str,
    policy: &Summary,
    accepted: &[Accepted],
    output: &mut Output<O, E>,
) -> Result<(), serde_json::Error> {
    let document = ValidateDocument {
        schema: "mw.validate/v1",
        mw_version: env!("CARGO_PKG_VERSION"),
        directory: label,
        files: report.files,
        errors: report.errors(),
        warnings: report.warnings(),
        policy,
        accepted_risks: accepted.iter().map(AcceptedRisk::from).collect(),
        diagnostics: report.findings.iter().map(json).collect(),
    };
    let text = serde_json::to_string_pretty(&document)?;
    output.result(&text);
    Ok(())
}

/// Findings that say the factory could not be read. A filter never hides them, because a run
/// that read nothing has validated nothing.
const UNREAD: [&str; 2] = ["MW0420", "MW0423"];

/// Keeps the findings of the named rules. No rules keeps every finding. Every layer still runs,
/// because a later layer needs the facts of the earlier ones.
fn only_rules(mut report: Report, rules: &[String]) -> Report {
    if !rules.is_empty() {
        report.findings.retain(|finding| {
            let id = finding.code().id;
            UNREAD.contains(&id) || rules.iter().any(|rule| id.eq_ignore_ascii_case(rule))
        });
    }
    report
}

/// Under `--strict` a warning fails the run, so it is shown and counted as the error it is.
fn strict(mut report: Report) -> Report {
    report.findings = report
        .findings
        .into_iter()
        .map(|finding| match finding.severity() {
            Severity::Warning => finding
                .with_severity(Severity::Error)
                .note("--strict is set, so this warning counts as an error"),
            Severity::Error => finding,
        })
        .collect();
    report
}

fn exit_code(report: &Report) -> u8 {
    if report.errors() > 0 {
        INVALID_DIRECTORY
    } else {
        0
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    let word = if count == 1 { one } else { many };
    format!("{count} {word}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_time_under_a_millisecond_is_less_than_one() {
        assert_eq!(elapsed_text(std::time::Duration::from_micros(40)), "<1 ms");
        assert_eq!(elapsed_text(std::time::Duration::from_micros(999)), "<1 ms");
        assert_eq!(elapsed_text(std::time::Duration::from_millis(12)), "12 ms");
    }

    fn report_with(findings: Vec<Diagnostic>) -> Report {
        Report { files: 1, findings }
    }

    #[test]
    fn errors_fail_and_warnings_pass_unless_strict() {
        let warning = Diagnostic::new(&codes::MW0410, "a warning").with_severity(Severity::Warning);
        let error = Diagnostic::new(&codes::MW0410, "an error");

        let warnings_only = report_with(vec![warning]);
        assert_eq!(exit_code(&warnings_only), 0);
        let strict_run = strict(warnings_only);
        assert_eq!((strict_run.errors(), strict_run.warnings()), (1, 0));
        assert_eq!(exit_code(&strict_run), INVALID_DIRECTORY);

        let with_error = report_with(vec![error]);
        assert_eq!(exit_code(&with_error), INVALID_DIRECTORY);
        assert_eq!(exit_code(&strict(report_with(Vec::new()))), 0);
    }

    #[test]
    fn counts_use_the_singular_for_one() {
        assert_eq!(plural(1, "error", "errors"), "1 error");
        assert_eq!(plural(0, "error", "errors"), "0 errors");
        assert_eq!(plural(3, "file", "files"), "3 files");
    }

    #[test]
    fn labels_are_relative_to_the_base_when_they_can_be() {
        let base = Path::new("/repo");
        assert_eq!(
            label(base, Path::new("/repo/.millwright/agents")),
            ".millwright/agents"
        );
        assert_eq!(
            label(base, Path::new("/elsewhere/agents")),
            "/elsewhere/agents"
        );
    }

    mod remote_policy {
        use std::sync::Arc;

        use anstream::{AutoStream, ColorChoice};
        use clap::Parser;
        use millwright_adapters::http::HttpTransport;
        use millwright_config::lock::Lock;
        use millwright_testkit::github::FakeGitHub;

        use super::*;
        use crate::cli::{Cli, Command};
        use crate::testing::{self, factory_path};

        const COMPLIANT_POLICY: &str = "\
---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
---
";

        const STRICT_POLICY: &str = "\
---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 5usd
---
";

        fn run_validate(dir: &str, args: &[&str], deps: &AuthDeps) -> (u8, String, String) {
            let mut line = vec!["mw", "--directory", dir, "--repo", "acme/web", "validate"];
            line.extend_from_slice(args);
            let cli = Cli::try_parse_from(&line).expect("validate parses");
            let Command::Validate(validate_args) = &cli.command else {
                panic!("not validate");
            };
            let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
            let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
            let code = run_with_deps(validate_args, &cli.global, deps, &mut output);
            let (out, err) = output.into_parts();
            (
                code,
                String::from_utf8(out.into_inner()).expect("utf8 stdout"),
                String::from_utf8(err.into_inner()).expect("utf8 stderr"),
            )
        }

        #[test]
        fn fetches_default_org_policy_over_github_and_reports_violations() {
            let github = FakeGitHub::new("acme", "web");
            github.put_remote_file(
                "acme/.github",
                "millwright/policy.md",
                None,
                COMPLIANT_POLICY,
                "1234567890abcdef1234567890abcdef12345678",
            );
            let dir = factory_path("factory");
            let deps = testing::deps(
                true,
                Some(Arc::new(github.clone()) as Arc<dyn HttpTransport>),
            );
            let (code, out, err) = run_validate(&dir, &["--format", "json"], &deps);
            assert_eq!(code, 0, "{out}{err}");
            let doc: serde_json::Value = serde_json::from_str(&out).expect("json");
            assert_eq!(doc["policy"]["status"], "applied");
            assert_eq!(doc["policy"]["name"], "acme-baseline");
            assert_eq!(
                doc["policy"]["commit"],
                "1234567890abcdef1234567890abcdef12345678"
            );

            github.put_remote_file(
                "acme/.github",
                "millwright/policy.md",
                None,
                STRICT_POLICY,
                "fedcba0987654321fedcba0987654321fedcba09",
            );
            let (code, out, err) = run_validate(&dir, &["--format", "json"], &deps);
            assert_eq!(code, 3, "{out}{err}");
            let doc: serde_json::Value = serde_json::from_str(&out).expect("json");
            assert_eq!(doc["diagnostics"][0]["code"], "MW0500");
        }

        #[test]
        fn checks_mw_version_against_millwright_lock() {
            let github = FakeGitHub::new("acme", "web");
            let range = format!("={}", env!("CARGO_PKG_VERSION"));
            let policy =
                format!("---\nversion: 1\nname: acme-baseline\nmw-version: \"{range}\"\n---\n");
            github.put_remote_file(
                "acme/.github",
                "millwright/policy.md",
                None,
                &policy,
                "1234567890abcdef1234567890abcdef12345678",
            );
            let dir = factory_path("factory");
            let lock = Lock {
                mw_version: "0.0.1".to_owned(),
                graph: "sha256:0000".to_owned(),
                ..Lock::default()
            };
            std::fs::write(
                Path::new(&dir).join(".millwright/agents/millwright.lock"),
                lock.render(),
            )
            .expect("write lock");
            let deps = testing::deps(true, Some(Arc::new(github) as Arc<dyn HttpTransport>));
            let (code, out, err) = run_validate(&dir, &[], &deps);
            assert_eq!(code, 3, "{out}{err}");
            assert!(err.contains("MW0506"), "{err}");
            assert!(err.contains("millwright.lock is 0.0.1"), "{err}");
        }
    }
}
