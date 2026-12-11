//! `fact secrets` against a stateful fake of GitHub that opens what it is sent.

use std::sync::Arc;

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::http::HttpTransport;
use fact_testkit::github::FakeGitHub;

use super::*;
use crate::cli::{Cli, Command};
use crate::testing::{self, factory_path};

struct Script {
    value: Result<Vec<u8>, Unreadable>,
    prompts: Vec<String>,
}

impl Script {
    fn typing(value: &str) -> Self {
        Self {
            value: Ok(value.as_bytes().to_vec()),
            prompts: Vec::new(),
        }
    }

    fn failing(error: Unreadable) -> Self {
        Self {
            value: Err(error),
            prompts: Vec::new(),
        }
    }
}

impl ValueSource for Script {
    fn read(&mut self, prompt: &str) -> Result<Zeroizing<Vec<u8>>, Unreadable> {
        self.prompts.push(prompt.to_owned());
        match &self.value {
            Ok(bytes) => Ok(Zeroizing::new(bytes.clone())),
            Err(Unreadable::NoInput) => Err(Unreadable::NoInput),
            Err(Unreadable::Cancelled) => Err(Unreadable::Cancelled),
            Err(Unreadable::Failed(why)) => Err(Unreadable::Failed(why.clone())),
        }
    }
}

struct Run {
    code: u8,
    out: String,
    err: String,
}

fn fake() -> FakeGitHub {
    FakeGitHub::new("acme", "web")
}

fn run(args: &[&str], directory: &str, github: &FakeGitHub, source: &mut Script) -> Run {
    let mut line = vec![
        "fact",
        "--directory",
        directory,
        "--repo",
        "acme/web",
        "secrets",
    ];
    line.extend_from_slice(args);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::Secrets(command) = &cli.command else {
        panic!("not a secrets command");
    };
    let transport = Arc::new(github.clone()) as Arc<dyn HttpTransport>;
    let deps = testing::deps(true, Some(transport));
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(command, &cli.global, &deps, source, &mut output);
    let (out, err) = output.into_parts();
    let out = String::from_utf8(out.into_inner()).expect("stdout is text");
    let err = String::from_utf8(err.into_inner()).expect("stderr is text");
    if !line.contains(&"--json") {
        for text in out.lines().chain(err.lines()) {
            assert!(
                text.chars().count() <= 100,
                "a human line is wider than 100 columns: {text}"
            );
        }
    }
    Run { code, out, err }
}

fn list(args: &[&str], factory: &str, github: &FakeGitHub) -> Run {
    run(
        args,
        &factory_path(factory),
        github,
        &mut Script::typing(""),
    )
}

/// A copy of the `quiet` factory whose only secret reference reads `reference`.
fn with_reference(reference: &str) -> String {
    let directory = factory_path("quiet");
    let path = std::path::Path::new(&directory).join(".fact/agents/solo.md");
    let text = std::fs::read_to_string(&path).expect("the agent file exists");
    let changed = text.replace("{ secret: FACT_ANTHROPIC_API_KEY }", reference);
    assert_ne!(text, changed, "the reference was replaced");
    std::fs::write(&path, changed).expect("the agent file is written");
    directory
}

const VALUE: &str = "a-value-nobody-may-see";

#[test]
fn list_says_which_referenced_secrets_exist_and_who_uses_them() {
    let github = fake();
    github.put_secret("FACT_ANTHROPIC_API_KEY", "x");
    let run = list(&["list"], "rich", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    insta::assert_snapshot!("list_human", run.out);
    assert!(
        run.err.contains("1 of 2 secrets are missing"),
        "{}",
        run.err
    );
}

#[test]
fn list_as_json_is_one_document() {
    let github = fake();
    github.put_secret("FACT_ANTHROPIC_API_KEY", "x");
    let run = list(&["--json", "list"], "rich", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    insta::assert_snapshot!(
        "list_json",
        run.out.replace(env!("CARGO_PKG_VERSION"), "[version]")
    );
}

#[test]
fn check_fails_while_a_secret_is_missing_and_passes_when_all_exist() {
    let github = fake();
    github.put_secret("FACT_ANTHROPIC_API_KEY", "x");
    let failing = list(&["check"], "rich", &github);
    assert_eq!(failing.code, 7, "{}\n{}", failing.out, failing.err);
    assert!(failing.out.contains("! missing"), "{}", failing.out);
    assert!(
        !failing.out.contains("✓"),
        "check lists only what is missing"
    );

    github.put_secret("FACT_CURSOR_API_KEY", "x");
    let passing = list(&["check"], "rich", &github);
    assert_eq!(passing.code, 0, "{}\n{}", passing.out, passing.err);
    assert!(passing.out.contains("All 2 secrets"), "{}", passing.out);
}

#[test]
fn an_organization_secret_satisfies_a_reference_without_a_scope() {
    let github = fake();
    github.put_org_secret(
        "FACT_ANTHROPIC_API_KEY",
        "x",
        "selected",
        &[FakeGitHub::repository_id()],
    );
    let run = list(&["check"], "quiet", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);

    let other = fake();
    other.put_org_secret("FACT_ANTHROPIC_API_KEY", "x", "selected", &[5]);
    let hidden = list(&["check"], "quiet", &other);
    assert_eq!(
        hidden.code, 7,
        "a secret that is not shared with this repository is missing"
    );
}

#[test]
fn a_reference_with_a_scope_looks_only_there() {
    let directory = with_reference("{ secret: FACT_ANTHROPIC_API_KEY, scope: org }");
    let github = fake();
    github.put_secret("FACT_ANTHROPIC_API_KEY", "x");
    let run = run(&["check"], &directory, &github, &mut Script::typing(""));
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
}

#[test]
fn set_encrypts_the_value_and_never_prints_it() {
    let github = fake();
    let mut script = Script::typing(&format!("{VALUE}\n"));
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &factory_path("quiet"),
        &github,
        &mut script,
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    insta::assert_snapshot!("set_human", run.out);
    assert_eq!(
        github.secret_value("FACT_ANTHROPIC_API_KEY").as_deref(),
        Some(VALUE),
        "the fake opened the sealed value, without the newline of the pipe"
    );
    assert_eq!(
        script.prompts,
        ["Value for FACT_ANTHROPIC_API_KEY (input hidden)"]
    );
    for text in [&run.out, &run.err] {
        assert!(!text.contains(VALUE), "the value leaked: {text}");
    }
    assert!(
        github
            .requests()
            .iter()
            .all(|request| !request.contains(VALUE)),
        "the value is not in a path"
    );
}

#[test]
fn set_replaces_an_existing_secret() {
    let github = fake();
    github.put_secret("FACT_ANTHROPIC_API_KEY", "old");
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &factory_path("quiet"),
        &github,
        &mut Script::typing("new"),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(
        github.secret_value("FACT_ANTHROPIC_API_KEY").as_deref(),
        Some("new")
    );
}

#[test]
fn set_as_json_reports_where_it_went_and_nothing_else() {
    let github = fake();
    let run = run(
        &["--json", "set", "FACT_ANTHROPIC_API_KEY"],
        &factory_path("quiet"),
        &github,
        &mut Script::typing(VALUE),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    insta::assert_snapshot!(
        "set_json",
        run.out.replace(env!("CARGO_PKG_VERSION"), "[version]")
    );
}

#[test]
fn set_refuses_a_name_that_is_not_a_secret_name() {
    for name in ["lower", "1ABC", "GITHUB_TOKEN", "A-B"] {
        let github = fake();
        let run = run(
            &["set", name],
            &factory_path("quiet"),
            &github,
            &mut Script::typing("v"),
        );
        assert_eq!(run.code, 2, "{name}: {}", run.err);
        assert!(run.err.contains("MW0609"), "{name}: {}", run.err);
        assert_eq!(github.writes(), 0);
    }
}

#[test]
fn set_without_a_value_stops_before_writing() {
    let github = fake();
    for script in [
        Script::typing(""),
        Script::typing("\n"),
        Script::failing(Unreadable::NoInput),
    ] {
        let mut script = script;
        let run = run(
            &["set", "FACT_ANTHROPIC_API_KEY"],
            &factory_path("quiet"),
            &github,
            &mut script,
        );
        assert_eq!(run.code, 2, "{}", run.err);
        assert!(run.err.contains("MW0607"), "{}", run.err);
    }
    assert_eq!(github.writes(), 0);
}

#[test]
fn cancelling_the_prompt_writes_nothing() {
    let github = fake();
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &factory_path("quiet"),
        &github,
        &mut Script::failing(Unreadable::Cancelled),
    );
    assert_eq!(run.code, 1);
    assert!(run.err.contains("Cancelled"), "{}", run.err);
    assert_eq!(github.writes(), 0);
}

#[test]
fn a_name_that_no_file_refers_to_is_set_with_a_note() {
    let github = fake();
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEI"],
        &factory_path("quiet"),
        &github,
        &mut Script::typing("v"),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.err
            .replace("\n    ", " ")
            .contains("Did you mean `FACT_ANTHROPIC_API_KEY`?"),
        "{}",
        run.err
    );
    assert!(github.secret_value("FACT_ANTHROPIC_API_KEI").is_some());
}

#[test]
fn an_organization_secret_is_shared_with_this_repository_only() {
    let directory = with_reference("{ secret: FACT_ANTHROPIC_API_KEY, scope: org }");
    let github = fake();
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &directory,
        &github,
        &mut Script::typing(VALUE),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let secret = github
        .org_secret("FACT_ANTHROPIC_API_KEY")
        .expect("it was written");
    assert_eq!(secret.value, VALUE);
    assert_eq!(secret.visibility, "selected");
    assert_eq!(secret.repositories, [FakeGitHub::repository_id()]);
    assert!(github.secret_value("FACT_ANTHROPIC_API_KEY").is_none());
}

#[test]
fn one_name_with_two_scopes_is_refused_before_anything_is_read_or_written() {
    let directory = with_reference("{ secret: FACT_ANTHROPIC_API_KEY, scope: org }");
    let agents = std::path::Path::new(&directory).join(".fact/agents");
    let solo = std::fs::read_to_string(agents.join("solo.md")).expect("the agent file exists");
    let other = solo
        .replace("scope: org }", "scope: repo }")
        .replace("trigger: intake", "trigger: solo.done");
    assert_ne!(solo, other);
    std::fs::write(agents.join("other.md"), other).expect("the second file is written");
    let github = fake();
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &directory,
        &github,
        &mut Script::typing("new"),
    );
    assert_eq!(run.code, 2, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("MW0610"), "{}", run.err);
    assert!(run.err.contains("repo, org"), "{}", run.err);
    assert!(github.secret_value("FACT_ANTHROPIC_API_KEY").is_none());
    assert!(github.org_secret("FACT_ANTHROPIC_API_KEY").is_none());
}

#[test]
fn updating_an_organization_secret_keeps_the_repositories_it_was_shared_with() {
    let directory = with_reference("{ secret: FACT_ANTHROPIC_API_KEY, scope: org }");
    let github = fake();
    github.put_org_secret("FACT_ANTHROPIC_API_KEY", "old", "selected", &[5, 6]);
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &directory,
        &github,
        &mut Script::typing("new"),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let secret = github
        .org_secret("FACT_ANTHROPIC_API_KEY")
        .expect("it exists");
    assert_eq!(secret.value, "new");
    assert_eq!(secret.repositories, [5, 6, FakeGitHub::repository_id()]);
}

#[test]
fn updating_an_organization_secret_shared_with_many_repositories_keeps_all_of_them() {
    let directory = with_reference("{ secret: FACT_ANTHROPIC_API_KEY, scope: org }");
    let github = fake();
    let shared: Vec<u64> = (1000..1120).collect();
    github.put_org_secret("FACT_ANTHROPIC_API_KEY", "old", "selected", &shared);
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &directory,
        &github,
        &mut Script::typing("new"),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let secret = github
        .org_secret("FACT_ANTHROPIC_API_KEY")
        .expect("it exists");
    let mut expected = shared;
    expected.push(FakeGitHub::repository_id());
    assert_eq!(secret.repositories, expected);
}

#[test]
fn an_organization_secret_that_is_already_shared_widely_keeps_its_visibility() {
    let directory = with_reference("{ secret: FACT_ANTHROPIC_API_KEY, scope: org }");
    let github = fake();
    github.put_org_secret("FACT_ANTHROPIC_API_KEY", "old", "private", &[]);
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &directory,
        &github,
        &mut Script::typing("new"),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let secret = github
        .org_secret("FACT_ANTHROPIC_API_KEY")
        .expect("it exists");
    assert_eq!(
        (secret.value.as_str(), secret.visibility.as_str()),
        ("new", "private")
    );
}

#[test]
fn only_an_explicit_org_all_shares_with_every_repository() {
    let directory = with_reference("{ secret: FACT_ANTHROPIC_API_KEY, scope: org-all }");
    let factory = std::path::Path::new(&directory).join(".fact/agents/_factory.md");
    let text = std::fs::read_to_string(&factory).expect("the factory file exists");
    let accepted = text.replacen(
        "events:",
        "security:\n  accept:\n    - rule: MW-S014\n      reason: \"Every repository needs this key.\"\n      expires: 2099-12-31\nevents:",
        1,
    );
    std::fs::write(&factory, accepted).expect("the factory file is written");
    let github = fake();
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &directory,
        &github,
        &mut Script::typing("v"),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(
        github
            .org_secret("FACT_ANTHROPIC_API_KEY")
            .map(|s| s.visibility),
        Some("all".to_owned())
    );
}

#[test]
fn a_credential_that_cannot_read_secrets_is_told_so() {
    let github = fake();
    github.forbid_secret_names(true);
    for command in ["list", "check"] {
        let run = list(&[command], "quiet", &github);
        assert_eq!(run.code, 4, "{command}: {}", run.err);
        assert!(run.err.contains("MW0608"), "{command}: {}", run.err);
    }
}

#[test]
fn a_failed_write_reports_without_the_value() {
    let github = fake();
    github.fail_writes_from(Some(0));
    let run = run(
        &["set", "FACT_ANTHROPIC_API_KEY"],
        &factory_path("quiet"),
        &github,
        &mut Script::typing(VALUE),
    );
    assert_eq!(run.code, 5, "{}\n{}", run.out, run.err);
    assert!(!run.err.contains(VALUE) && !run.out.contains(VALUE));
    assert!(github.secret_value("FACT_ANTHROPIC_API_KEY").is_none());
}

#[test]
fn offline_reads_nothing() {
    let github = fake();
    let run = run(
        &["--offline", "check"],
        &factory_path("quiet"),
        &github,
        &mut Script::typing(""),
    );
    assert_eq!(run.code, 7, "{}", run.err);
    assert!(run.err.contains("MW0707"), "{}", run.err);
    assert_eq!(github.requests().len(), 0);
}

#[test]
fn one_trailing_newline_is_not_part_of_the_value() {
    for (text, want) in [
        ("abc\r\n", "abc"),
        ("abc\n", "abc"),
        ("abc", "abc"),
        ("abc\n\n", "abc\n"),
        ("a\rb", "a\rb"),
    ] {
        let stripped = strip_newline(Zeroizing::new(text.as_bytes().to_vec()));
        assert_eq!(stripped.as_slice(), want.as_bytes(), "{text:?}");
    }
}
