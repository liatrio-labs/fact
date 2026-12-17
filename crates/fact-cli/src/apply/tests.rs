//! `fact apply` end to end: real factory files, a stateful fake of GitHub, and scripted answers.

use std::sync::Arc;

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::http::HttpTransport;
use fact_testkit::github::FakeGitHub;

use super::*;
use crate::cli::{Cli, Command};
use crate::testing::{self, factory_path};

pub(super) struct Script {
    pub(super) interactive: bool,
    pub(super) answers: Vec<bool>,
    pub(super) asked: Vec<String>,
}

impl Script {
    pub(super) fn none() -> Self {
        Self {
            interactive: false,
            answers: Vec::new(),
            asked: Vec::new(),
        }
    }

    pub(super) fn answering(answers: &[bool]) -> Self {
        Self {
            interactive: true,
            answers: answers.iter().rev().copied().collect(),
            asked: Vec::new(),
        }
    }
}

impl Prompter for Script {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn confirm(&mut self, question: &str) -> bool {
        self.asked.push(question.to_owned());
        self.answers.pop().unwrap_or(false)
    }
}

pub(super) struct Run {
    pub(super) code: u8,
    pub(super) out: String,
    pub(super) err: String,
}

fn deps(fake: &FakeGitHub) -> AuthDeps {
    testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>))
}

fn apply(args: &[&str], factory: &str, fake: &FakeGitHub, prompter: &mut Script) -> Run {
    let mut line = args.to_vec();
    line.push("--skip-local");
    apply_files(&line, factory, fake, prompter)
}

fn apply_files(args: &[&str], factory: &str, fake: &FakeGitHub, prompter: &mut Script) -> Run {
    apply_in(&factory_path(factory), args, fake, prompter)
}

fn apply_in(directory: &str, args: &[&str], fake: &FakeGitHub, prompter: &mut Script) -> Run {
    apply_over(directory, args, &deps(fake), prompter)
}

pub(super) fn apply_over(
    directory: &str,
    args: &[&str],
    deps: &AuthDeps,
    prompter: &mut Script,
) -> Run {
    let mut line = vec![
        "fact",
        "--directory",
        directory,
        "--repo",
        "acme/web",
        "apply",
    ];
    line.extend_from_slice(args);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::Apply(apply_args) = &cli.command else {
        panic!("not an apply command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(apply_args, &cli.global, deps, prompter, &mut output);
    let (out, err) = output.into_parts();
    let out = String::from_utf8(out.into_inner()).expect("stdout is text");
    let err = String::from_utf8(err.into_inner()).expect("stderr is text");
    if !line.contains(&"--json") {
        for text in out.lines().chain(err.lines()) {
            if text.trim().starts_with("https://") {
                continue;
            }
            assert!(
                text.chars().count() <= 100,
                "a human line is wider than 100 columns: {text}"
            );
        }
    }
    assert!(
        !out.contains("fake-token-value") && !err.contains("fake-token-value"),
        "the token leaked"
    );
    Run { code, out, err }
}

/// A repository that has the secrets that the fixtures refer to, so that they are not blocked.
fn fake() -> FakeGitHub {
    let github = bare();
    for name in ["FACT_ANTHROPIC_API_KEY", "FACT_CURSOR_API_KEY"] {
        github.put_secret(name, "a value");
    }
    github
}

fn bare() -> FakeGitHub {
    let github = FakeGitHub::new("acme", "web");
    github.set_up_app();
    github
}

fn yes(args: &[&str], factory: &str, fake: &FakeGitHub) -> Run {
    let mut line = vec!["--yes"];
    line.extend_from_slice(args);
    apply(&line, factory, fake, &mut Script::none())
}

#[test]
fn apply_creates_the_labels_and_a_second_apply_has_nothing_to_do() {
    let github = fake();
    let first = yes(&[], "factory", &github);
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    insta::assert_snapshot!("apply_creates_labels", first.out);
    assert!(github.labels().len() >= 10);
    assert!(github.inventory_text().is_some());

    github.reset_writes();
    let second = yes(&[], "factory", &github);
    assert_eq!(second.code, 0, "{}\n{}", second.out, second.err);
    assert_eq!(github.writes(), 0, "a second apply writes nothing");
    assert!(second.out.contains("No changes"), "{}", second.out);
}

#[test]
fn without_yes_and_without_a_terminal_apply_stops_before_writing() {
    let github = fake();
    let run = apply(&[], "factory", &github, &mut Script::none());
    assert_eq!(run.code, 2);
    assert!(run.err.contains("MW0605"), "{}", run.err);
    assert_eq!(github.writes(), 0);
}

#[test]
fn answering_no_writes_nothing() {
    let github = fake();
    let mut script = Script::answering(&[false]);
    let run = apply(&[], "factory", &github, &mut script);
    assert_eq!(run.code, 1);
    assert_eq!(github.writes(), 0);
    assert_eq!(script.asked.len(), 1);
    assert!(script.asked[0].starts_with("Apply "), "{:?}", script.asked);
    assert!(run.err.contains("Nothing was written"), "{}", run.err);
}

#[test]
fn answering_yes_applies() {
    let github = fake();
    let mut script = Script::answering(&[true]);
    let run = apply(&[], "factory", &github, &mut script);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_ne!(github.labels().len(), 0);
}

#[test]
fn yes_does_not_adopt_but_adopt_does() {
    let github = fake();
    github.put_label("factory", "ededed", "my own label");
    let first = yes(&[], "factory", &github);
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    let kept = github
        .labels()
        .into_iter()
        .find(|label| label.name == "factory")
        .expect("the label is still there");
    assert_eq!(kept.description, "my own label", "--yes must not adopt");
    assert!(first.out.contains("skipped"), "{}", first.out);

    let second = yes(
        &["--adopt", "github-issues.label.factory"],
        "factory",
        &github,
    );
    assert_eq!(second.code, 0, "{}\n{}", second.out, second.err);
    let adopted = github
        .labels()
        .into_iter()
        .find(|label| label.name == "factory")
        .expect("the label is still there");
    assert!(
        adopted.description.ends_with("(managed by fact)"),
        "{}",
        adopted.description
    );
}

#[test]
fn an_adoption_is_asked_about_when_there_is_a_person() {
    let github = fake();
    github.put_label("factory", "ededed", "my own label");
    let mut script = Script::answering(&[true, false]);
    let run = apply(&[], "factory", &github, &mut script);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(script.asked.len(), 2, "{:?}", script.asked);
    assert!(script.asked[1].contains("factory"), "{:?}", script.asked);
    let kept = github
        .labels()
        .into_iter()
        .find(|label| label.name == "factory")
        .expect("the label is still there");
    assert_eq!(kept.description, "my own label");
}

#[test]
fn a_stopped_apply_says_so_and_the_next_one_finishes() {
    let github = fake();
    github.fail_writes_from(Some(4));
    let stopped = yes(&[], "factory", &github);
    assert_eq!(stopped.code, 6, "{}\n{}", stopped.out, stopped.err);
    assert!(
        stopped.err.contains("Apply stopped after"),
        "{}",
        stopped.err
    );
    assert!(stopped.err.contains("`fact apply`"), "{}", stopped.err);

    github.fail_writes_from(None);
    let finished = yes(&[], "factory", &github);
    assert_eq!(finished.code, 0, "{}\n{}", finished.out, finished.err);
    let third = yes(&[], "factory", &github);
    assert!(third.out.contains("No changes"), "{}", third.out);
}

#[test]
fn a_read_only_credential_gets_an_error_not_a_failed_write() {
    let github = fake();
    github.set_read_only(true);
    let run = yes(&[], "factory", &github);
    assert_eq!(run.code, 4);
    assert!(run.err.contains("MW0604"), "{}", run.err);
    assert_eq!(github.writes(), 0);
}

#[test]
fn offline_apply_refuses() {
    let github = fake();
    let run = apply(
        &["--yes", "--offline"],
        "factory",
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("MW0707"), "{}", run.err);
    assert_eq!(github.requests().len(), 0);
}

fn journal_text(started_at: &str) -> String {
    serde_json::json!({
        "inventory_version": 1,
        "factory": "acme",
        "resources": [],
        "journal": {
            "apply_id": "ap_0123abcd",
            "started_at": started_at,
            "by": "bob",
            "planned": ["github-issues.label.factory"],
            "done": []
        }
    })
    .to_string()
}

#[test]
fn a_fresh_journal_names_who_else_is_applying_and_asks() {
    let github = fake();
    github.put_inventory(&journal_text("2026-12-02T00:39:00Z"));
    let mut script = Script::answering(&[false]);
    let run = apply(&[], "factory", &github, &mut script);
    assert!(run.err.contains("bob"), "{}", run.err);
    assert!(run.err.contains("ap_0123abcd"), "{}", run.err);
    assert_eq!(script.asked.len(), 1, "{:?}", script.asked);
    assert!(script.asked[0].contains("Continue"), "{:?}", script.asked);
    assert_eq!(run.code, 1);
    assert_eq!(github.labels().len(), 0);
}

#[test]
fn continuing_past_a_fresh_journal_applies_after_the_next_question() {
    let github = fake();
    github.put_inventory(&journal_text("2026-12-02T00:39:00Z"));
    let mut script = Script::answering(&[true, true]);
    let run = apply(&[], "factory", &github, &mut script);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(script.asked.len(), 2, "{:?}", script.asked);
    assert_eq!(github.labels().len(), 11);
}

#[test]
fn yes_goes_past_a_fresh_journal_and_still_names_it() {
    let github = fake();
    github.put_inventory(&journal_text("2026-12-02T00:39:00Z"));
    let run = yes(&[], "factory", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("bob"), "{}", run.err);
}

#[test]
fn an_old_journal_is_reported_and_replaced() {
    let github = fake();
    github.put_inventory(&journal_text("2026-12-01T00:00:00Z"));
    let run = yes(&[], "factory", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("stopped"), "{}", run.err);
    let text = github.inventory_text().expect("the inventory exists");
    assert!(
        text.contains("\"journal\": null") || text.contains("\"journal\":null"),
        "{text}"
    );
}

#[test]
fn with_nothing_to_do_an_old_journal_is_cleared() {
    let github = fake();
    assert_eq!(yes(&[], "factory", &github).code, 0);
    let mut stale = github.inventory_text().expect("the inventory exists");
    stale = stale.replace(
        "\"journal\": null",
        "\"journal\": {\"apply_id\": \"ap_0123abcd\", \"started_at\": \"2026-12-01T00:00:00Z\", \"by\": \"bob\", \"planned\": [], \"done\": []}",
    );
    github.put_inventory(&stale);
    let run = yes(&[], "factory", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let text = github.inventory_text().expect("the inventory exists");
    assert!(!text.contains("ap_0123abcd"), "{text}");
}

#[test]
fn a_target_limits_what_is_applied() {
    let github = fake();
    let run = yes(
        &["--target", "github-issues.label.factory"],
        "factory",
        &github,
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let names: Vec<String> = github
        .labels()
        .into_iter()
        .map(|label| label.name)
        .collect();
    assert_eq!(names, ["factory"]);
}

#[test]
fn json_output_is_one_document_with_a_schema() {
    let github = fake();
    let run = yes(&["--json"], "factory", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let document: serde_json::Value = serde_json::from_str(&run.out).expect("stdout is JSON");
    assert_eq!(document["schema"], "fact.apply/v1");
    assert_eq!(document["repository"], "acme/web");
    assert_eq!(document["steps"].as_array().map(Vec::len), Some(12));
    assert_eq!(document["summary"]["done"], 12);
}

fn workflow_names(directory: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(format!("{directory}/.github/workflows"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn skip_remote_writes_the_workflow_files_and_touches_nothing_remote() {
    let github = fake();
    let directory = factory_path("factory");
    let first = apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    assert_eq!(github.requests().len(), 0, "no request is made");
    assert_eq!(
        workflow_names(&directory),
        [
            "fact-reconcile.yml",
            "fact-signal.yml",
            "fact-stage-coder.yml",
            "fact-stage-planner.yml",
            "fact-stage-reviewer.yml"
        ]
    );
    assert!(first.out.contains("✓ create"), "{}", first.out);

    let second = apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(second.code, 0);
    assert!(second.out.contains("No changes"), "{}", second.out);
}

fn lock_in(directory: &str) -> String {
    std::fs::read_to_string(format!("{directory}/.fact/agents/fact.lock")).unwrap_or_default()
}

#[test]
fn apply_writes_the_lock_with_the_digests_and_the_pins() {
    let github = fake();
    let directory = factory_path("factory");
    let run = apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.out.contains("fact.lock"), "{}", run.out);
    assert!(
        run.err.contains("git add .github/workflows .fact/agents"),
        "{}",
        run.err
    );
    let lock = fact_config::lock::Lock::parse(&lock_in(&directory)).expect("a valid lock");
    assert_eq!(lock.fact_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(
        lock.files.keys().map(String::as_str).collect::<Vec<_>>(),
        ["_factory.md", "coder.md", "planner.md", "reviewer.md"]
    );
    assert_eq!(
        lock.actions
            .get("actions/checkout")
            .map(|pin| pin.sha.as_str()),
        Some(fact_adapters::actions::CHECKOUT.sha)
    );
    assert!(lock.graph.starts_with("sha256:"));
}

#[test]
fn an_edit_to_an_agent_file_makes_the_lock_stale_in_the_plan() {
    let github = fake();
    let directory = factory_path("factory");
    let flags = ["--yes", "--skip-remote"];
    let first = apply_in(&directory, &flags, &github, &mut Script::none());
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    let before = lock_in(&directory);

    let coder = format!("{directory}/.fact/agents/coder.md");
    let text = std::fs::read_to_string(&coder).expect("the agent file");
    std::fs::write(&coder, format!("{text}\nAlso write a test.\n")).expect("edit the file");

    let second = apply_in(&directory, &flags, &github, &mut Script::none());
    assert_eq!(second.code, 0, "{}\n{}", second.out, second.err);
    assert!(second.out.contains("digests: coder.md"), "{}", second.out);
    assert_ne!(lock_in(&directory), before);

    let third = apply_in(&directory, &flags, &github, &mut Script::none());
    assert!(third.out.contains("No changes"), "{}", third.out);
}

#[test]
fn a_tag_that_names_another_commit_than_the_pin_is_a_warning() {
    let github = fake();
    github.put_commit(
        "actions/checkout",
        fact_adapters::actions::CHECKOUT.tag,
        "0123456789abcdef0123456789abcdef01234567",
    );
    let directory = factory_path("factory");
    let run = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("warning[MW0617]"), "{}", run.err);
    assert!(run.err.contains("actions/checkout@"), "{}", run.err);
}

#[test]
fn a_tag_that_still_names_the_pin_says_nothing() {
    let github = fake();
    let directory = factory_path("factory");
    let run = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(!run.err.contains("MW0617"), "{}", run.err);
}

#[test]
fn skip_local_writes_no_file() {
    let github = fake();
    let directory = factory_path("factory");
    let run = apply_in(
        &directory,
        &["--yes", "--skip-local"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(workflow_names(&directory).len(), 0);
    assert!(github.labels().len() >= 10);
}

#[test]
fn a_full_apply_creates_the_labels_and_writes_the_files() {
    let github = fake();
    let directory = factory_path("factory");
    let run = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(workflow_names(&directory).len(), 5);
    assert!(github.labels().len() >= 10);
    let document = apply_in(
        &directory,
        &["--yes", "--json"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(document.code, 0);
}

#[test]
fn a_hand_edited_workflow_is_reported_as_drift_and_restored() {
    let github = fake();
    let directory = factory_path("factory");
    apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    let path = format!("{directory}/.github/workflows/fact-stage-coder.yml");
    let text = std::fs::read_to_string(&path).expect("the workflow exists");
    std::fs::write(
        &path,
        text.replace("timeout-minutes: 5", "timeout-minutes: 500"),
    )
    .expect("the file is written");

    let run = apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.out.contains("restore"), "{}", run.out);
    let restored = std::fs::read_to_string(&path).expect("the workflow exists");
    assert_eq!(restored, text);
}

#[test]
fn a_workflow_that_mw_did_not_write_is_not_replaced_without_adopt() {
    let github = fake();
    let directory = factory_path("factory");
    std::fs::create_dir_all(format!("{directory}/.github/workflows")).expect("directory");
    let path = format!("{directory}/.github/workflows/fact-signal.yml");
    std::fs::write(&path, "name: mine\non: push\njobs: {}\n").expect("file");

    let refused = apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(refused.code, 0, "{}\n{}", refused.out, refused.err);
    assert!(
        std::fs::read_to_string(&path)
            .expect("file")
            .contains("name: mine"),
        "the file is untouched"
    );
    assert!(refused.out.contains("--adopt"), "{}", refused.out);

    let adopted = apply_in(
        &directory,
        &["--yes", "--skip-remote", "--adopt", "workflow.fact-signal"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(adopted.code, 0, "{}\n{}", adopted.out, adopted.err);
    assert!(
        std::fs::read_to_string(&path)
            .expect("file")
            .starts_with("# Generated by fact"),
        "the file is replaced"
    );
}

#[test]
fn a_workflow_for_a_removed_stage_is_deleted() {
    let github = fake();
    let directory = factory_path("factory");
    apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    let stale = format!("{directory}/.github/workflows/fact-stage-old.yml");
    std::fs::write(
        &stale,
        "# Generated by fact. Do not edit; change .fact/agents/old.md and run `fact apply`.\n# fact:owned factory=acme-web stage=old source=.fact/agents/old.md digest=sha256:00\nname: old\n",
    )
    .expect("file");
    let run = apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.out.contains("✓ delete"), "{}", run.out);
    assert!(!std::path::Path::new(&stale).exists(), "the file is gone");
}

#[test]
fn pr_opens_a_pull_request_with_the_files_and_leaves_the_working_tree_alone() {
    let github = fake();
    let directory = factory_path("factory");
    let run = apply_in(
        &directory,
        &["--yes", "--pr", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(workflow_names(&directory).len(), 0);
    let pulls = github.pulls();
    assert_eq!(pulls.len(), 1, "{pulls:?}");
    let files = github.branch_files(&pulls[0].head);
    assert_eq!(files.len(), 6, "{files:?}");
    assert!(
        files.iter().all(|(path, _)| {
            path.starts_with(".github/workflows/fact-") || path.ends_with("/fact.lock")
        }),
        "{files:?}"
    );
    assert!(run.err.contains("Opened pull request"), "{}", run.err);
    assert!(run.out.contains("pull request #"), "{}", run.out);
}

#[test]
fn running_pr_again_finds_the_open_pull_request_and_opens_no_second() {
    let github = fake();
    let directory = factory_path("factory");
    let args = ["--yes", "--pr", "--skip-remote"];
    let first = apply_in(&directory, &args, &github, &mut Script::none());
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    let second = apply_in(&directory, &args, &github, &mut Script::none());
    assert_eq!(second.code, 0, "{}\n{}", second.out, second.err);
    assert_eq!(github.pulls().len(), 1, "no second pull request");
    assert!(second.err.contains("already open"), "{}", second.err);
}

#[test]
fn offline_blocks_everything_but_a_files_only_apply() {
    let github = fake();
    let blocked = apply_files(
        &["--yes", "--offline"],
        "factory",
        &github,
        &mut Script::none(),
    );
    assert_eq!(blocked.code, 7);
    let directory = factory_path("factory");
    let files = apply_in(
        &directory,
        &["--yes", "--offline", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(files.code, 0, "{}\n{}", files.out, files.err);
    assert_eq!(workflow_names(&directory).len(), 5);
}

fn saved_plan(factory: &str, github: &FakeGitHub, name: &str) -> String {
    let directory = factory_path(factory);
    let cli = Cli::try_parse_from([
        "fact",
        "--directory",
        &directory,
        "--repo",
        "acme/web",
        "plan",
        "--json",
    ])
    .expect("the command line parses");
    let Command::Plan(args) = &cli.command else {
        panic!("not a plan command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    assert_eq!(
        crate::plan::run_with_deps(args, &cli.global, &deps(github), &mut output),
        0
    );
    let (out, _) = output.into_parts();
    let path = std::env::temp_dir().join(format!("fact-apply-{}-{name}.json", std::process::id()));
    fs::write(&path, out.into_inner()).expect("the plan is saved");
    path.to_string_lossy().into_owned()
}

#[test]
fn a_saved_plan_that_still_matches_is_applied() {
    let github = fake();
    let path = saved_plan("factory", &github, "matches");
    let run = apply_files(
        &["--yes", "--plan", &path],
        "factory",
        &github,
        &mut Script::none(),
    );
    fs::remove_file(&path).ok();
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(github.labels().len(), 11);
}

#[test]
fn a_saved_plan_that_no_longer_matches_is_refused() {
    let github = fake();
    let path = saved_plan("factory", &github, "stale");
    github.put_label("fact:running", "ededed", "someone added this");
    let run = apply_files(
        &["--yes", "--plan", &path],
        "factory",
        &github,
        &mut Script::none(),
    );
    fs::remove_file(&path).ok();
    assert_eq!(run.code, 9, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("MW0603"), "{}", run.err);
    assert_eq!(github.writes(), 0);
}

#[test]
fn a_missing_secret_blocks_its_step_and_names_the_command_but_the_rest_is_applied() {
    let github = bare();
    let run = yes(&[], "factory", &github);
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
    assert!(
        run.out.contains(
            "! blocked  secret FACT_ANTHROPIC_API_KEY   set it: fact secrets set FACT_ANTHROPIC_API_KEY"
        ),
        "{}",
        run.out
    );
    assert!(run.out.contains("1 blocked."), "{}", run.out);
    assert!(github.labels().len() >= 10, "the labels were still created");
    assert!(github.inventory_text().is_some());

    github.put_secret("FACT_ANTHROPIC_API_KEY", "a value");
    let again = yes(&[], "factory", &github);
    assert_eq!(again.code, 0, "{}\n{}", again.out, again.err);
}

#[test]
fn a_missing_secret_still_exits_7_with_json_output() {
    let github = bare();
    let run = yes(&["--json"], "factory", &github);
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
    let document: serde_json::Value = serde_json::from_str(&run.out).expect("stdout is JSON");
    assert_eq!(document["summary"]["blocked"], 1);
}

#[test]
fn only_a_missing_secret_left_needs_no_confirmation_and_still_blocks() {
    let github = bare();
    assert_eq!(yes(&[], "factory", &github).code, 7);
    let run = apply(&[], "factory", &github, &mut Script::none());
    assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
    assert!(!run.err.contains("MW0605"), "{}", run.err);
}

#[test]
fn a_credential_that_cannot_read_secrets_does_not_block_apply() {
    let github = fake();
    github.forbid_secret_names(true);
    let run = yes(&[], "factory", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("Secrets not checked"), "{}", run.err);
}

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

#[test]
fn org_policy_violation_refuses_apply_before_writing_anything() {
    let github = fake();
    github.put_remote_file(
        "acme/.github",
        "fact/policy.md",
        None,
        STRICT_POLICY,
        "aaaaaaa000000000000000000000000000000000",
    );
    let directory = factory_path("factory");
    let run = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(run.code, 3, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("MW0500"), "{}", run.err);
    assert!(run.err.contains("--ignore-policy"), "{}", run.err);
    assert_eq!(github.writes(), 0);
    assert!(
        !std::path::Path::new(&directory)
            .join(".github/workflows")
            .exists()
    );
    assert_eq!(lock_in(&directory), "");
}

#[test]
fn ignore_policy_records_the_override_in_fact_lock_and_prints_it_in_plan() {
    let github = fake();
    github.put_remote_file(
        "acme/.github",
        "fact/policy.md",
        None,
        STRICT_POLICY,
        "aaaaaaa000000000000000000000000000000000",
    );
    let directory = factory_path("factory");
    let run = apply_in(
        &directory,
        &["--yes", "--ignore-policy"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.out
            .contains("  ignored  --ignore-policy is set; the required check still applies"),
        "{}",
        run.out
    );
    let lock = fact_config::lock::Lock::parse(&lock_in(&directory)).expect("valid lock");
    let policy = lock.policy.expect("policy table recorded");
    assert_eq!(
        policy.source.as_deref(),
        Some("acme/.github//fact/policy.md")
    );
    assert!(policy.ignored);
    assert_eq!(policy.commit, None);
    assert_eq!(policy.digest, None);

    let again = apply_in(
        &directory,
        &["--yes", "--ignore-policy"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(again.code, 0, "{}\n{}", again.out, again.err);
    assert!(again.out.contains("No changes"), "{}", again.out);
}

#[test]
fn compliant_org_policy_records_lock_is_idempotent_and_updates_when_policy_changes() {
    let github = fake();
    github.put_remote_file(
        "acme/.github",
        "fact/policy.md",
        None,
        COMPLIANT_POLICY,
        "1111111000000000000000000000000000000000",
    );
    let directory = factory_path("factory");

    let first = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    assert!(first.out.contains("Policy\n"), "{}", first.out);

    let lock = fact_config::lock::Lock::parse(&lock_in(&directory)).expect("valid lock");
    let policy = lock.policy.expect("policy table");
    assert_eq!(
        policy.source.as_deref(),
        Some("acme/.github//fact/policy.md")
    );
    assert_eq!(
        policy.commit.as_deref(),
        Some("1111111000000000000000000000000000000000")
    );
    assert_eq!(policy.digest, Some(actions::text_digest(COMPLIANT_POLICY)));
    assert!(!policy.ignored);

    let second = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(second.code, 0, "{}\n{}", second.out, second.err);
    assert!(second.out.contains("No changes"), "{}", second.out);

    // Offline / --skip-remote without cache preserves [policy] in fact.lock.
    let skip_remote = apply_in(
        &directory,
        &["--yes", "--skip-remote"],
        &github,
        &mut Script::none(),
    );
    assert_eq!(
        skip_remote.code, 0,
        "{}\n{}",
        skip_remote.out, skip_remote.err
    );
    assert!(
        skip_remote.out.contains("No changes"),
        "{}",
        skip_remote.out
    );

    // Policy digest updated on GitHub triggers lock update on next apply.
    let revised = format!("{COMPLIANT_POLICY}\nClarified.\n");
    github.put_remote_file(
        "acme/.github",
        "fact/policy.md",
        None,
        &revised,
        "2222222000000000000000000000000000000000",
    );
    let third = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(third.code, 0, "{}\n{}", third.out, third.err);
    assert!(
        third.out.contains("the org policy changed"),
        "{}",
        third.out
    );

    let updated = fact_config::lock::Lock::parse(&lock_in(&directory)).expect("valid lock");
    assert_eq!(
        updated.policy.as_ref().and_then(|p| p.commit.as_deref()),
        Some("2222222000000000000000000000000000000000")
    );
    assert_eq!(
        updated.policy.as_ref().and_then(|p| p.digest.as_deref()),
        Some(actions::text_digest(&revised).as_str())
    );

    // Private/inaccessible `.github` returning 404 warns MW0502 and preserves [policy] lock.
    github.fail_remote_files("acme/.github", Some((404, "Not Found")));
    let inaccessible = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(
        inaccessible.code, 0,
        "{}\n{}",
        inaccessible.out, inaccessible.err
    );
    assert!(inaccessible.err.contains("MW0502"), "{}", inaccessible.err);
    let kept = fact_config::lock::Lock::parse(&lock_in(&directory)).expect("valid lock");
    assert_eq!(
        kept.policy.as_ref().and_then(|p| p.commit.as_deref()),
        Some("2222222000000000000000000000000000000000")
    );

    // Once `.github` is readable again and the policy file is confirmed removed, lock drops [policy].
    github.fail_remote_files("acme/.github", None);
    github.remove_remote_file("acme/.github", "fact/policy.md", None);
    let removed = apply_in(&directory, &["--yes"], &github, &mut Script::none());
    assert_eq!(removed.code, 0, "{}\n{}", removed.out, removed.err);
    let dropped = fact_config::lock::Lock::parse(&lock_in(&directory)).expect("valid lock");
    assert_eq!(dropped.policy, None);
}

#[test]
fn skip_remote_with_local_policy_file_refuses_violations() {
    let github = fake();
    let directory = factory_path("factory");
    let policy_file = std::path::Path::new(&directory).join("local-policy.md");
    fs::write(&policy_file, STRICT_POLICY).expect("write policy");
    let policy_arg = policy_file.display().to_string();

    let run = apply_in(
        &directory,
        &["--yes", "--skip-remote", "--policy", &policy_arg],
        &github,
        &mut Script::none(),
    );
    assert_eq!(run.code, 3, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("MW0500"), "{}", run.err);
    assert_eq!(lock_in(&directory), "");
}

mod targets {
    use fact_testkit::github::FakeOrganization;

    use super::*;

    fn organization() -> (FakeGitHub, FakeGitHub, FakeGitHub, AuthDeps) {
        let home = fake();
        let api = FakeGitHub::new("acme", "api");
        let docs = FakeGitHub::new("acme", "docs");
        let transport: Arc<dyn HttpTransport> = Arc::new(FakeOrganization::new(vec![
            home.clone(),
            api.clone(),
            docs.clone(),
        ]));
        (home, api, docs, testing::deps(true, Some(transport)))
    }

    fn forward_file(target: &FakeGitHub) -> String {
        let pulls = target.pulls();
        assert_eq!(pulls.len(), 1, "{pulls:?}");
        let files = target.branch_files(&pulls[0].head);
        assert_eq!(files.len(), 1, "{files:?}");
        files
            .get(".github/workflows/fact-forward.yml")
            .unwrap_or_else(|| panic!("no forwarding workflow in {files:?}"))
            .clone()
    }

    #[test]
    fn apply_opens_one_pull_request_in_each_target_and_a_second_apply_opens_none() {
        let (home, api, docs, deps) = organization();
        let directory = factory_path("targets");
        let args = ["--yes"];
        let run = apply_over(&directory, &args, &deps, &mut Script::none());
        assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
        assert!(
            run.out.contains("workflow fact-forward in acme/api ")
                && run.out.contains("pull request #1"),
            "{}",
            run.out
        );
        let text = forward_file(&api);
        assert_eq!(forward_file(&docs), text);
        assert!(text.contains("fact run forward --home acme/web"), "{text}");
        assert!(
            home.pulls().is_empty(),
            "the home repository gets no pull request"
        );

        api.put_file(".github/workflows/fact-forward.yml", &text);
        docs.put_file(".github/workflows/fact-forward.yml", &text);
        let again = apply_over(&directory, &args, &deps, &mut Script::none());
        assert_eq!(again.code, 0, "{}\n{}", again.out, again.err);
        assert_eq!(api.pulls().len(), 1, "no second pull request in api");
        assert_eq!(docs.pulls().len(), 1, "no second pull request in docs");
        assert!(!again.out.contains("fact-forward"), "{}", again.out);
    }

    #[test]
    fn turning_forwarding_off_deletes_the_workflow_that_mw_wrote() {
        let (_, api, docs, deps) = organization();
        let directory = factory_path("targets");
        let args = ["--yes"];
        assert_eq!(
            apply_over(&directory, &args, &deps, &mut Script::none()).code,
            0
        );
        let text = forward_file(&api);
        api.put_file(".github/workflows/fact-forward.yml", &text);
        docs.put_file(".github/workflows/fact-forward.yml", &forward_file(&docs));

        let factory = std::path::Path::new(&directory).join(".fact/agents/_factory.md");
        let before = fs::read_to_string(&factory).expect("the factory file is there");
        fs::write(
            &factory,
            before.replace("repository:", "events:\n  forward: false\nrepository:"),
        )
        .expect("the factory file is written");
        let run = apply_over(&directory, &args, &deps, &mut Script::none());
        assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
        assert!(
            run.out
                .contains("delete   workflow fact-forward in acme/api"),
            "{}",
            run.out
        );
        assert_eq!(api.pulls().len(), 2, "a pull request that deletes the file");
        let deleted = api.pulls()[1].clone();
        assert!(
            !api.branch_files(&deleted.head)
                .contains_key(".github/workflows/fact-forward.yml")
        );
    }

    #[test]
    fn a_target_that_cannot_be_read_blocks_only_its_own_step() {
        let home = fake();
        let api = FakeGitHub::new("acme", "api");
        let transport: Arc<dyn HttpTransport> =
            Arc::new(FakeOrganization::new(vec![home, api.clone()]));
        let deps = testing::deps(true, Some(transport));
        let directory = factory_path("targets");
        let run = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
        assert_eq!(run.code, 7, "{}\n{}", run.out, run.err);
        assert!(run.out.contains("acme/docs"), "{}", run.out);
        assert_eq!(
            api.pulls().len(),
            1,
            "the readable target still gets its pull request"
        );
    }
}

#[test]
fn apply_prints_the_settings_of_a_cursor_automation_and_nothing_for_other_factories() {
    let github = fake();
    let run = yes(&[], "cursor-automation", &github);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.out
            .contains("Cursor automation: fact acme-web reviewer"),
        "{}",
        run.out
    );
    assert!(run.out.contains("Issue label changed: fact:run:reviewer"));
    assert!(run.out.contains("fact:prompt sha256:"));
    assert!(
        run.out
            .contains("Review the work for acme-web as reviewer.")
    );

    let again = yes(&[], "cursor-automation", &github);
    assert!(
        again
            .out
            .contains("Cursor automation: fact acme-web reviewer"),
        "the settings are printed on every apply: {}",
        again.out
    );

    let other = yes(&[], "factory", &fake());
    assert!(!other.out.contains("Cursor automation"), "{}", other.out);
}

const ANTHROPIC_KEY: &str = "anthropic-test-key";

fn managed_deps(
    github: &FakeGitHub,
    managed: &fact_testkit::managed::FakeManagedAgents,
    key: bool,
) -> AuthDeps {
    let mut deps = testing::deps(
        true,
        Some(Arc::new(testing::WithManaged {
            github: github.clone(),
            managed: managed.clone(),
        }) as Arc<dyn HttpTransport>),
    );
    let mut env =
        std::collections::BTreeMap::from([("GH_TOKEN".to_owned(), testing::fake_token())]);
    if key {
        env.insert("ANTHROPIC_API_KEY".to_owned(), ANTHROPIC_KEY.to_owned());
    }
    deps.env = Arc::new(testing::Env(env));
    deps
}

#[test]
fn apply_makes_the_managed_agents_the_environment_and_the_workload_identity_settings() {
    let github = bare();
    let managed = fact_testkit::managed::FakeManagedAgents::new(ANTHROPIC_KEY);
    let deps = managed_deps(&github, &managed, true);
    let directory = factory_path("managed");
    let run = apply_over(
        &directory,
        &["--yes", "--skip-local"],
        &deps,
        &mut Script::none(),
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);

    let agents = managed.agents();
    let names: Vec<&str> = agents
        .values()
        .filter_map(|agent| agent["name"].as_str())
        .collect();
    assert_eq!(names, ["fact-acme-web-planner", "fact-acme-web-coder"]);
    let planner = agents
        .values()
        .find(|agent| agent["name"] == "fact-acme-web-planner")
        .expect("planner");
    let enabled: Vec<&str> = planner["tools"][0]["configs"]
        .as_array()
        .expect("configs")
        .iter()
        .filter(|config| config["enabled"] == true)
        .filter_map(|config| config["name"].as_str())
        .collect();
    assert_eq!(
        enabled,
        ["glob", "grep", "read"],
        "the planner is read-only"
    );
    assert_eq!(planner["model"], "claude-sonnet-5-5");
    assert_eq!(planner["metadata"]["fact_stage"], "planner");

    let environments = managed.environments();
    let environment = environments.values().next().expect("an environment");
    assert_eq!(environment["name"], "fact-acme-web");
    assert_eq!(environment["config"]["networking"]["type"], "limited");

    assert!(github.environment("fact-agents"));
    assert_eq!(
        github.variable("ANTHROPIC_FEDERATION_RULE_ID").as_deref(),
        Some("fdrl_01example")
    );
    assert_eq!(
        github.variable("ANTHROPIC_ORGANIZATION_ID").as_deref(),
        Some("00000000-0000-0000-0000-000000000000")
    );
    let inventory = github.inventory_text().expect("inventory");
    for address in [
        "claude-managed.agent.planner",
        "claude-managed.agent.coder",
        "claude-managed.environment.fact-acme-web",
        "github.environment.fact-agents",
    ] {
        assert!(inventory.contains(address), "{address} in {inventory}");
    }
    let planner_id = agents
        .iter()
        .find(|(_, agent)| agent["name"] == "fact-acme-web-planner")
        .map(|(id, _)| id.clone())
        .expect("planner id");
    assert!(inventory.contains(&planner_id));
    assert!(!run.out.contains(ANTHROPIC_KEY) && !run.err.contains(ANTHROPIC_KEY));

    let again = apply_over(
        &directory,
        &["--yes", "--skip-local"],
        &deps,
        &mut Script::none(),
    );
    assert_eq!(again.code, 0, "{}\n{}", again.out, again.err);
    assert_eq!(managed.agents().len(), 2, "a second apply creates nothing");
    assert!(
        !again.out.contains("claude-managed.agent"),
        "nothing left to change: {}",
        again.out
    );
}

#[test]
fn apply_updates_a_managed_agent_that_drifted_and_blocks_without_a_credential() {
    let github = bare();
    let managed = fact_testkit::managed::FakeManagedAgents::new(ANTHROPIC_KEY);
    let directory = factory_path("managed");
    let first = apply_over(
        &directory,
        &["--yes", "--skip-local"],
        &managed_deps(&github, &managed, true),
        &mut Script::none(),
    );
    assert_eq!(first.code, 0, "{}", first.err);

    let id = managed
        .agents()
        .into_iter()
        .find(|(_, agent)| agent["name"] == "fact-acme-web-coder")
        .map(|(id, _)| id)
        .expect("coder");
    managed.edit_agent(&id, "model", serde_json::json!("claude-opus-5-5"));
    let fixed = apply_over(
        &directory,
        &["--yes", "--skip-local"],
        &managed_deps(&github, &managed, true),
        &mut Script::none(),
    );
    assert_eq!(fixed.code, 0, "{}\n{}", fixed.out, fixed.err);
    assert!(fixed.out.contains("agent coder"), "{}", fixed.out);
    let coder = &managed.agents()[&id];
    assert_eq!(coder["model"], "claude-sonnet-5-5", "the drift was undone");
    assert_eq!(coder["version"], 3);
    assert_eq!(managed.agents().len(), 2, "updated in place");

    let blocked = apply_over(
        &directory,
        &["--yes", "--skip-local"],
        &managed_deps(&github, &managed, false),
        &mut Script::none(),
    );
    assert!(
        blocked.out.contains("Claude Managed Agents cannot be read")
            || blocked.err.contains("Claude Managed Agents cannot be read"),
        "{}\n{}",
        blocked.out,
        blocked.err
    );
}
