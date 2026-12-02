//! `mw apply` end to end: real factory files, a stateful fake of GitHub, and scripted answers.

use std::sync::Arc;

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use millwright_adapters::http::HttpTransport;
use millwright_testkit::github::FakeGitHub;

use super::*;
use crate::cli::{Cli, Command};
use crate::testing::{self, factory_path};

struct Script {
    interactive: bool,
    answers: Vec<bool>,
    asked: Vec<String>,
}

impl Script {
    fn none() -> Self {
        Self {
            interactive: false,
            answers: Vec::new(),
            asked: Vec::new(),
        }
    }

    fn answering(answers: &[bool]) -> Self {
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

struct Run {
    code: u8,
    out: String,
    err: String,
}

fn deps(fake: &FakeGitHub) -> AuthDeps {
    testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>))
}

fn apply(args: &[&str], factory: &str, fake: &FakeGitHub, prompter: &mut Script) -> Run {
    let directory = factory_path(factory);
    let mut line = vec![
        "mw",
        "--directory",
        &directory,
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
    let code = run_with_deps(apply_args, &cli.global, &deps(fake), prompter, &mut output);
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
    assert!(
        !out.contains("fake-token-value") && !err.contains("fake-token-value"),
        "the token leaked"
    );
    Run { code, out, err }
}

fn fake() -> FakeGitHub {
    FakeGitHub::new("acme", "web")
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
        adopted.description.ends_with("(managed by millwright)"),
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
    assert!(stopped.err.contains("`mw apply`"), "{}", stopped.err);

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
    assert_eq!(document["schema"], "mw.apply/v1");
    assert_eq!(document["repository"], "acme/web");
    assert_eq!(document["steps"].as_array().map(Vec::len), Some(11));
    assert_eq!(document["summary"]["done"], 11);
}

#[test]
fn pr_mode_is_not_built_yet() {
    let github = fake();
    let run = apply(&["--pr"], "factory", &github, &mut Script::none());
    assert_eq!(run.code, 1);
    assert_eq!(github.requests().len(), 0);
}

#[test]
fn skip_remote_writes_nothing() {
    let github = fake();
    let run = apply(&["--skip-remote"], "factory", &github, &mut Script::none());
    assert_eq!(run.code, 0);
    assert_eq!(github.requests().len(), 0);
}

fn saved_plan(factory: &str, github: &FakeGitHub, name: &str) -> String {
    let directory = factory_path(factory);
    let cli = Cli::try_parse_from([
        "mw",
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
    let path = std::env::temp_dir().join(format!("mw-apply-{}-{name}.json", std::process::id()));
    fs::write(&path, out.into_inner()).expect("the plan is saved");
    path.to_string_lossy().into_owned()
}

#[test]
fn a_saved_plan_that_still_matches_is_applied() {
    let github = fake();
    let path = saved_plan("factory", &github, "matches");
    let run = yes(&["--plan", &path], "factory", &github);
    fs::remove_file(&path).ok();
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(github.labels().len(), 11);
}

#[test]
fn a_saved_plan_that_no_longer_matches_is_refused() {
    let github = fake();
    let path = saved_plan("factory", &github, "stale");
    github.put_label("mw:running", "ededed", "someone added this");
    let run = yes(&["--plan", &path], "factory", &github);
    fs::remove_file(&path).ok();
    assert_eq!(run.code, 9, "{}\n{}", run.out, run.err);
    assert!(run.err.contains("MW0603"), "{}", run.err);
    assert_eq!(github.writes(), 0);
}
