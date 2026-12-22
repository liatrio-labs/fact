//! `fact run signal` end to end: real factory files, a stateful fake of GitHub, and event
//! payloads like the ones GitHub Actions writes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::http::HttpTransport;
use fact_run::Status;
use fact_run::comment::{View, render};
use fact_run::phase::Phase;
use fact_testkit::github::FakeGitHub;
use serde_json::{Value, json};

use super::*;
use crate::cli::{Cli, Command, RunCommand};
use crate::task::login_of;
use crate::testing::tasks::{BOT, plain_replies, record_of, repository, seed};
use crate::testing::{self, Env, factory_path};

struct Outcome {
    code: u8,
    out: String,
    err: String,
}

fn scratch() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "fact-signal-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn signal(fake: &FakeGitHub, name: &str, payload: &Value, extra: &[&str]) -> Outcome {
    signal_with(fake, name, payload, &[], extra)
}

fn signal_with(
    fake: &FakeGitHub,
    name: &str,
    payload: &Value,
    global: &[&str],
    extra: &[&str],
) -> Outcome {
    signal_in("factory", &[], fake, name, payload, global, extra)
}

fn signal_in(
    factory: &str,
    more_env: &[(&str, &str)],
    fake: &FakeGitHub,
    name: &str,
    payload: &Value,
    global: &[&str],
    extra: &[&str],
) -> Outcome {
    signal_over(
        factory,
        more_env,
        Arc::new(fake.clone()) as Arc<dyn HttpTransport>,
        name,
        payload,
        global,
        extra,
    )
}

fn signal_over(
    factory: &str,
    more_env: &[(&str, &str)],
    transport: Arc<dyn HttpTransport>,
    name: &str,
    payload: &Value,
    global: &[&str],
    extra: &[&str],
) -> Outcome {
    let dir = scratch();
    let event = dir.join("event.json");
    std::fs::write(&event, payload.to_string()).expect("write the event");
    let output_file = dir.join("output");
    let mut deps = testing::deps(true, Some(transport));
    let mut env = BTreeMap::from([
        ("GH_TOKEN".to_owned(), testing::fake_token()),
        ("GITHUB_EVENT_NAME".to_owned(), name.to_owned()),
        ("GITHUB_EVENT_PATH".to_owned(), event.display().to_string()),
        (
            "GITHUB_OUTPUT".to_owned(),
            output_file.display().to_string(),
        ),
    ]);
    env.extend(
        more_env
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
    );
    deps.env = Arc::new(Env(env));
    let directory = factory_path(factory);
    let mut line = vec!["fact", "--directory", &directory, "--repo", "acme/web"];
    line.extend_from_slice(global);
    line.extend_from_slice(&["run", "signal"]);
    line.extend_from_slice(extra);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::Run(RunCommand::Signal(args)) = &cli.command else {
        panic!("not a signal command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(args, &cli.global, &deps, &mut output);
    let (out, err) = output.into_parts();
    let out = String::from_utf8(out.into_inner()).expect("stdout is text");
    let err = String::from_utf8(err.into_inner()).expect("stderr is text");
    Outcome { code, out, err }
}

fn labeled(label: &str, by: &str) -> Value {
    json!({ "action": "labeled", "label": { "name": label }, "issue": { "number": 7 }, "sender": { "login": by } })
}

fn unlabeled(label: &str, by: &str) -> Value {
    json!({ "action": "unlabeled", "label": { "name": label }, "issue": { "number": 7 }, "sender": { "login": by } })
}

fn comment(body: &str, by: &str) -> Value {
    json!({ "action": "created", "issue": { "number": 7 },
            "comment": { "body": body, "user": { "login": by } }, "sender": { "login": by } })
}

fn pull_closed(merged: bool) -> Value {
    json!({ "action": "closed", "sender": { "login": "alice" },
            "pull_request": { "merged": merged, "head": { "ref": "fact/7-add-a-thing" },
                              "body": "Closes #7\n<!-- fact:item 7 -->" } })
}

fn at(stage: &str, status: Status, phase: Option<Phase>) -> fact_run::TaskRecord {
    let mut record = testing::tasks::at(stage, status, phase);
    record.graph_digest = Some(workflow::for_tests(Path::new(&factory_path("factory"))));
    record
}

fn waiting_at_coder() -> FakeGitHub {
    let fake = repository();
    seed(
        &fake,
        &at("coder", Status::Waiting, Some(Phase::ApprovalBefore)),
    );
    fake
}

#[test]
fn a_writer_who_applies_the_intake_label_starts_the_factory() {
    let fake = repository();
    let done = signal(&fake, "issues", &labeled("factory", "alice"), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = record_of(&fake).expect("a record");
    assert_eq!(
        (record.stage.as_str(), record.status),
        ("planner", Status::Running)
    );
    let labels: Vec<_> = fake.issue_labels(7).into_iter().collect();
    assert_eq!(labels, ["fact:running", "fact:stage:planner"]);
    assert!(
        done.out.contains("#7: now running at planner"),
        "{}",
        done.out
    );
}

#[test]
fn someone_without_write_access_cannot_start_the_factory() {
    let fake = repository();
    let done = signal(&fake, "issues", &labeled("factory", "rae"), &[]);
    assert_eq!(done.code, 0);
    assert!(record_of(&fake).is_none());
    assert!(plain_replies(&fake)[0].contains("@rae needs write access"));
}

#[test]
fn the_factory_queues_a_new_task_when_it_is_full() {
    let fake = repository();
    for n in 20..25 {
        fake.put_issue(n, "busy");
        fake.label_issue(n, "fact:running");
        fake.label_issue(n, "fact:stage:coder");
    }
    let done = signal(&fake, "issues", &labeled("factory", "alice"), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(record_of(&fake).map(|r| r.status), Some(Status::Queued));
    assert_eq!(
        record_of(&fake).unwrap().graph_digest,
        Some(workflow::for_tests(Path::new(&factory_path("factory"))))
    );
    assert!(fake.issue_labels(7).contains("fact:stage:queued"));
    assert!(plain_replies(&fake)[0].contains("queued"));
}

#[test]
fn an_approver_approves_and_the_stage_job_starts_again() {
    let fake = waiting_at_coder();
    let done = signal(
        &fake,
        "issue_comment",
        &comment("/fact approve", "alice"),
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = record_of(&fake).expect("record");
    assert_eq!(record.status, Status::Running);
    assert_eq!(
        record.stages["coder"]
            .approval_before
            .as_ref()
            .map(|a| a.by.as_str()),
        Some("alice")
    );
    let requests = fake.requests();
    assert!(
        requests
            .iter()
            .any(|r| r == "DELETE /repos/acme/web/issues/7/labels/fact%3Astage%3Acoder"),
        "{requests:?}"
    );
    assert!(fake.issue_labels(7).contains("fact:stage:coder"));
    assert!(done.out.contains("stage job started again"), "{}", done.out);
}

#[test]
fn a_writer_who_is_not_an_approver_is_told_why() {
    let fake = waiting_at_coder();
    fake.put_role("wendy", "write");
    let done = signal(
        &fake,
        "issue_comment",
        &comment("/fact approve", "wendy"),
        &[],
    );
    assert_eq!(done.code, 0);
    assert_eq!(record_of(&fake).map(|r| r.status), Some(Status::Waiting));
    assert!(plain_replies(&fake)[0].contains("not one of the approvers"));
}

#[test]
fn a_command_from_a_stranger_changes_nothing_and_gets_no_answer() {
    let fake = waiting_at_coder();
    let done = signal(
        &fake,
        "issue_comment",
        &comment("/fact approve", "mallory"),
        &[],
    );
    assert_eq!(done.code, 0);
    assert_eq!(record_of(&fake).map(|r| r.status), Some(Status::Waiting));
    assert_eq!(plain_replies(&fake).len(), 0);
}

#[test]
fn a_comment_from_the_factory_itself_is_not_a_command() {
    let fake = waiting_at_coder();
    let done = signal(&fake, "issue_comment", &comment("/fact approve", BOT), &[]);
    assert_eq!(done.code, 0);
    assert_eq!(record_of(&fake).map(|r| r.status), Some(Status::Waiting));
}

#[test]
fn a_merged_pull_request_approves_the_gate_after_the_reviewer() {
    let fake = repository();
    seed(
        &fake,
        &at("reviewer", Status::Waiting, Some(Phase::ApprovalAfter)),
    );
    let done = signal(&fake, "pull_request", &pull_closed(true), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = record_of(&fake).expect("record");
    assert_eq!(record.status, Status::Running);
    assert!(record.stages["reviewer"].approval_after.is_some());
}

#[test]
fn a_pull_request_that_is_closed_without_merging_closes_the_task() {
    let fake = repository();
    seed(
        &fake,
        &at("reviewer", Status::Waiting, Some(Phase::ApprovalAfter)),
    );
    let done = signal(&fake, "pull_request", &pull_closed(false), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(record_of(&fake).map(|r| r.status), Some(Status::Closed));
    assert!(
        !fake.issue_labels(7).iter().any(|l| l.starts_with("fact:")),
        "{:?}",
        fake.issue_labels(7)
    );
}

#[test]
fn a_writer_who_moves_the_marker_moves_the_task() {
    let fake = repository();
    seed(&fake, &at("coder", Status::Running, Some(Phase::Agent)));
    fake.label_issue(7, "fact:stage:reviewer");
    fake.put_role("wendy", "write");
    let done = signal(
        &fake,
        "issues",
        &labeled("fact:stage:reviewer", "wendy"),
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = record_of(&fake).expect("record");
    assert_eq!(
        (record.stage.as_str(), record.status),
        ("reviewer", Status::Running)
    );
    assert_eq!(
        record.events.last().map(|e| e.1.as_str()),
        Some("manual_move")
    );
    assert!(
        !done.out.contains("started again"),
        "the person's label started the job: {}",
        done.out
    );
}

#[test]
fn a_marker_change_below_write_access_is_put_back() {
    let fake = repository();
    seed(&fake, &at("coder", Status::Running, Some(Phase::Agent)));
    fake.label_issue(7, "fact:stage:reviewer");
    let done = signal(&fake, "issues", &labeled("fact:stage:reviewer", "rae"), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(record_of(&fake).map(|r| r.stage), Some("coder".to_owned()));
    let labels = fake.issue_labels(7);
    assert!(
        labels.contains("fact:stage:coder") && !labels.contains("fact:stage:reviewer"),
        "{labels:?}"
    );
    assert!(plain_replies(&fake)[0].contains("@rae needs write access"));
}

#[test]
fn removing_the_stage_label_without_permission_is_put_back_too() {
    let fake = repository();
    seed(&fake, &at("coder", Status::Running, Some(Phase::Agent)));
    fake.unlabel_issue(7, "fact:stage:coder");
    let done = signal(&fake, "issues", &unlabeled("fact:stage:coder", "rae"), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert!(fake.issue_labels(7).contains("fact:stage:coder"));
    assert_eq!(record_of(&fake).map(|r| r.stage), Some("coder".to_owned()));
}

#[test]
fn a_task_that_never_started_ignores_a_command() {
    let fake = repository();
    let done = signal(
        &fake,
        "issue_comment",
        &comment("/fact retry", "alice"),
        &[],
    );
    assert_eq!(done.code, 0);
    assert!(record_of(&fake).is_none());
    assert!(done.out.contains("nothing to do"), "{}", done.out);
}

#[test]
fn a_dry_run_writes_nothing() {
    let fake = waiting_at_coder();
    let writes = fake.writes();
    let done = signal(
        &fake,
        "issue_comment",
        &comment("/fact approve", "alice"),
        &["--dry-run"],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(fake.writes(), writes);
    assert!(done.out.contains("now running"), "{}", done.out);
}

#[test]
fn json_output_is_one_document() {
    let fake = waiting_at_coder();
    let done = signal_with(
        &fake,
        "issue_comment",
        &comment("/fact approve", "alice"),
        &["--json"],
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let document: Value = serde_json::from_str(done.out.trim()).expect("one JSON document");
    assert_eq!(document["schema"], "fact.run.signal/v1");
    assert_eq!(
        (document["item"].as_u64(), document["status"].as_str()),
        (Some(7), Some("running"))
    );
    assert_eq!(document["retriggered"], true);
}

#[test]
fn resolve_prints_the_task_number_and_writes_the_job_output() {
    let fake = repository();
    let issue = signal(
        &fake,
        "issues",
        &labeled("factory", "alice"),
        &["--resolve"],
    );
    assert_eq!((issue.code, issue.out.trim()), (0, "7"), "{}", issue.err);
    let pull = signal(&fake, "pull_request", &pull_closed(true), &["--resolve"]);
    assert_eq!(pull.out.trim(), "7");
    let stranger = signal(
        &fake,
        "pull_request",
        &json!({ "action": "closed", "sender": { "login": "x" },
                 "pull_request": { "merged": true, "head": { "ref": "feature/x" }, "body": "<!-- fact:item 7 -->" } }),
        &["--resolve"],
    );
    assert_eq!((stranger.code, stranger.out.as_str()), (0, ""));
    assert_eq!(fake.writes(), 0, "resolve reads nothing from GitHub");
}

#[test]
fn an_unreadable_event_is_an_error_with_a_code() {
    let fake = repository();
    let dir = scratch();
    let mut deps = testing::deps(true, Some(Arc::new(fake) as Arc<dyn HttpTransport>));
    deps.env = Arc::new(Env(BTreeMap::from([(
        "GH_TOKEN".to_owned(),
        testing::fake_token(),
    )])));
    let cli = Cli::try_parse_from([
        "fact",
        "--directory",
        &dir.display().to_string(),
        "run",
        "signal",
    ])
    .expect("parses");
    let Command::Run(RunCommand::Signal(args)) = &cli.command else {
        panic!("not a signal command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    assert_eq!(run_with_deps(args, &cli.global, &deps, &mut output), 2);
    let (_, err) = output.into_parts();
    assert!(
        String::from_utf8(err.into_inner())
            .expect("text")
            .contains("MW0901")
    );
}

#[test]
fn the_login_of_the_factory_comes_from_the_app_slug() {
    use fact_config::identity::{
        DEFAULT_AGENT_ENVIRONMENT, DEFAULT_APP_SLUG, DEFAULT_BROKER_URL, IdentityKind,
        IdentityShape,
    };
    let mut liatrio = IdentityShape {
        kind: IdentityKind::Liatrio,
        app: DEFAULT_APP_SLUG.to_owned(),
        broker_url: DEFAULT_BROKER_URL.to_owned(),
        audience: DEFAULT_BROKER_URL.to_owned(),
        environment: DEFAULT_AGENT_ENVIRONMENT.to_owned(),
    };
    assert_eq!(login_of(&liatrio), "fact[bot]");

    liatrio.app = "custom-broker-app".to_owned();
    assert_eq!(login_of(&liatrio), "custom-broker-app[bot]");

    let actions = IdentityShape {
        kind: IdentityKind::ActionsToken,
        ..liatrio
    };
    assert_eq!(login_of(&actions), "github-actions[bot]");
}

const AGENTS: &str = ".fact/agents";
const BASE: &str = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";
const HEAD: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";

fn pull_changed(number: u64, by: &str) -> Value {
    json!({ "action": "synchronize", "sender": { "login": by },
            "pull_request": { "number": number, "head": { "ref": "fact/7-add-a-thing", "sha": HEAD },
                              "base": { "sha": BASE }, "body": "Closes #7\n<!-- fact:item 7 -->" } })
}

fn factory_files() -> Vec<(String, String)> {
    let dir = PathBuf::from(factory_path("factory")).join(AGENTS);
    let mut files: Vec<(String, String)> = std::fs::read_dir(dir)
        .expect("the agents directory")
        .map(|entry| {
            let path = entry.expect("an entry").path();
            let name = path.file_name().expect("a name").to_string_lossy();
            (
                format!("{AGENTS}/{name}"),
                std::fs::read_to_string(&path).expect("an agent file"),
            )
        })
        .collect();
    files.sort();
    files
}

fn snapshot(fake: &FakeGitHub, reference: &str, files: &[(String, String)]) {
    let borrowed: Vec<(&str, &str)> = files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    fake.put_snapshot(reference, &borrowed);
}

#[test]
fn a_pull_request_that_changes_an_authority_key_pauses_the_task_and_names_the_key() {
    let fake = waiting_at_coder();
    let base = factory_files();
    let head: Vec<(String, String)> = base
        .iter()
        .map(|(path, text)| {
            let text = if path.ends_with("coder.md") {
                text.replace("budget: 8usd", "budget: 80usd")
            } else {
                text.clone()
            };
            (path.clone(), text)
        })
        .collect();
    assert_ne!(base, head, "the fixture has the key the test changes");
    snapshot(&fake, BASE, &base);
    snapshot(&fake, HEAD, &head);
    fake.put_issue(12, "Add a thing");
    fake.put_pull_files(12, &["src/lib.rs", ".fact/agents/coder.md"]);
    let done = signal(&fake, "pull_request", &pull_changed(12, BOT), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = record_of(&fake).expect("the record");
    assert_eq!(record.status, Status::Paused);
    let on_task = plain_replies(&fake).join("\n");
    assert!(on_task.contains("limits.budget"), "{on_task}");
    let on_pull: Vec<String> = fake
        .issue_comments(12)
        .into_iter()
        .map(|c| c.body)
        .collect();
    assert!(
        on_pull.iter().any(|body| body.contains("limits.budget")),
        "{on_pull:?}"
    );
}

#[test]
fn a_pull_request_that_leaves_the_factory_alone_changes_nothing() {
    let fake = waiting_at_coder();
    fake.put_pull_files(12, &["src/lib.rs", "README.md"]);
    let writes = fake.writes();
    let done = signal(&fake, "pull_request", &pull_changed(12, "alice"), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(fake.writes(), writes);
    assert_eq!(
        record_of(&fake).map(|record| record.status),
        Some(Status::Waiting)
    );
}

#[test]
fn a_pull_request_that_edits_a_workflow_pauses_the_task() {
    let fake = waiting_at_coder();
    fake.put_issue(12, "Add a thing");
    fake.put_pull_files(12, &[".github/workflows/ci.yml"]);
    let done = signal(&fake, "pull_request", &pull_changed(12, "alice"), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        record_of(&fake).map(|record| record.status),
        Some(Status::Paused)
    );
    let on_task = plain_replies(&fake).join("\n");
    assert!(on_task.contains(".github/workflows/ci.yml"), "{on_task}");
}

#[test]
fn a_pull_request_that_is_retargeted_is_checked_again() {
    let fake = waiting_at_coder();
    fake.put_issue(12, "Add a thing");
    fake.put_pull_files(12, &[".github/workflows/ci.yml"]);
    let mut payload = pull_changed(12, "alice");
    payload["action"] = json!("edited");
    payload["changes"] = json!({ "base": { "ref": { "from": "dev" } } });
    let done = signal(&fake, "pull_request", &payload, &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        record_of(&fake).map(|record| record.status),
        Some(Status::Paused)
    );
}

#[test]
fn an_edit_that_leaves_the_base_alone_is_not_a_pull_request_change() {
    let fake = waiting_at_coder();
    fake.put_pull_files(12, &[".github/workflows/ci.yml"]);
    let mut payload = pull_changed(12, "alice");
    payload["action"] = json!("edited");
    payload["changes"] = json!({ "title": { "from": "old" } });
    let writes = fake.writes();
    let done = signal(&fake, "pull_request", &payload, &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(fake.writes(), writes);
}

fn failed_at_coder() -> FakeGitHub {
    let fake = repository();
    let mut record = at("coder", Status::Failed, Some(Phase::Agent));
    record.current_mut().outcome = Some("failed".to_owned());
    seed(&fake, &record);
    fake
}

fn command_line(fake: &FakeGitHub, word: &str) -> u8 {
    use crate::cli::Command;
    use crate::control::{self, Verb};
    let mut deps = testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>));
    deps.env = Arc::new(Env(BTreeMap::from([(
        "GH_TOKEN".to_owned(),
        testing::fake_token(),
    )])));
    let directory = factory_path("factory");
    let cli = Cli::try_parse_from([
        "fact",
        "--directory",
        &directory,
        "--repo",
        "acme/web",
        word,
        "7",
    ])
    .expect("the command line parses");
    let (verb, item) = match &cli.command {
        Command::Retry(item) => (Verb::Retry, item),
        Command::Cancel(item) => (Verb::Cancel, item),
        _ => panic!("not a retry or cancel command"),
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    control::run_with_deps(verb, item, &cli.global, &deps, &mut output)
}

#[test]
fn a_command_line_and_a_comment_give_the_same_result() {
    for (word, comment_text) in [("retry", "/fact retry"), ("cancel", "/fact cancel")] {
        let by_command = failed_at_coder();
        let by_comment = failed_at_coder();
        assert_eq!(command_line(&by_command, word), 0);
        let done = signal(
            &by_comment,
            "issue_comment",
            &comment(comment_text, "alice"),
            &[],
        );
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        let key = |fake: &FakeGitHub| {
            record_of(fake).map(|r| (r.status, r.attempt, r.phase, r.stage, r.events.len()))
        };
        assert_eq!(key(&by_command), key(&by_comment), "{word}");
        assert_eq!(
            by_command.issue_labels(7),
            by_comment.issue_labels(7),
            "{word}"
        );
    }
}

const JOB_BOT: &str = "github-actions[bot]";

fn token_repository() -> FakeGitHub {
    let fake = repository();
    fake.set_factory_login(JOB_BOT);
    fake.put_run_path("9001", ".github/workflows/fact-signal.yml");
    fake.put_run_path("9002", ".github/workflows/build.yml");
    fake
}

fn in_actions(fake: &FakeGitHub, name: &str, payload: &Value) -> Outcome {
    signal_in(
        "token-only",
        &[("GITHUB_ACTIONS", "true"), ("GITHUB_RUN_ID", "9001")],
        fake,
        name,
        payload,
        &[],
        &[],
    )
}

#[test]
fn in_token_only_mode_intake_stamps_the_record_and_starts_the_stage_by_dispatch() {
    let fake = token_repository();
    let done = in_actions(&fake, "issues", &labeled("factory", "alice"));
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = fake
        .issue_comments(7)
        .into_iter()
        .find(|c| c.author == JOB_BOT && c.body.contains("fact:state"))
        .and_then(|c| fact_run::comment::parse(&c.body).expect("parses"))
        .expect("a record");
    assert_eq!(record.written_by_run.as_deref(), Some("9001"));
    assert_eq!(
        fake.dispatches()
            .iter()
            .map(|(file, _)| file.as_str())
            .collect::<Vec<_>>(),
        ["fact-stage-planner.yml"]
    );
}

#[test]
fn in_token_only_mode_a_command_reads_the_record_the_signal_job_wrote() {
    let fake = token_repository();
    in_actions(&fake, "issues", &labeled("factory", "alice"));
    let paused = in_actions(&fake, "issue_comment", &comment("/fact pause", "alice"));
    assert_eq!(paused.code, 0, "{}\n{}", paused.out, paused.err);
    assert_eq!(
        fake.issue_comments(7)
            .iter()
            .filter(|c| c.body.contains("fact:state"))
            .count(),
        1,
        "the record is updated in place, not written again"
    );
}

#[test]
fn in_token_only_mode_a_record_from_another_workflow_does_not_count() {
    let fake = token_repository();
    let mut forged = at("coder", Status::Waiting, Some(Phase::ApprovalBefore));
    forged.written_by_run = Some("9002".to_owned());
    let body = render(
        &forged,
        &View {
            rows: &[],
            description: "",
            intent: "",
        },
    );
    fake.put_comment(7, JOB_BOT, "MEMBER", &body);
    fake.label_issue(7, "fact:stage:coder");
    fake.label_issue(7, "fact:waiting");
    let done = in_actions(&fake, "issue_comment", &comment("/fact approve", "alice"));
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert!(fake.dispatches().is_empty(), "nothing started");
}

mod targets {
    use fact_run::TaskRecord;
    use fact_testkit::github::FakeOrganization;

    use super::*;

    struct Org {
        home: FakeGitHub,
        api: FakeGitHub,
        docs: FakeGitHub,
        transport: Arc<dyn HttpTransport>,
    }

    fn organization() -> Org {
        let home = repository();
        let api = FakeGitHub::new("acme", "api");
        let docs = FakeGitHub::new("acme", "docs");
        let transport: Arc<dyn HttpTransport> = Arc::new(FakeOrganization::new(vec![
            home.clone(),
            api.clone(),
            docs.clone(),
        ]));
        Org {
            home,
            api,
            docs,
            transport,
        }
    }

    fn run(org: &Org, name: &str, payload: &Value, extra: &[&str]) -> Outcome {
        signal_over(
            "targets",
            &[],
            Arc::clone(&org.transport),
            name,
            payload,
            &[],
            extra,
        )
    }

    fn dispatched(repository: &str, number: u64, event: &str) -> Value {
        json!({
            "repository": { "full_name": "acme/web" },
            "sender": { "login": BOT },
            "inputs": { "repository": repository, "number": number.to_string(), "event": event },
        })
    }

    fn task_for(target: &str, stage: &str, status: Status, phase: Option<Phase>) -> TaskRecord {
        let mut record = at(stage, status, phase);
        record.graph_digest = Some(workflow::for_tests(Path::new(&factory_path("targets"))));
        record.target = Some(target.to_owned());
        record
    }

    #[test]
    fn a_task_with_one_repo_label_works_on_that_repository() {
        let org = organization();
        org.home.label_issue(7, "fact:repo:docs");
        let done = run(&org, "issues", &labeled("factory", "alice"), &[]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        let record = record_of(&org.home).expect("a record");
        assert_eq!(
            record.graph_digest,
            Some(workflow::for_tests(Path::new(&factory_path("targets"))))
        );
        assert_eq!(record.target.as_deref(), Some("acme/docs"));
        assert_eq!(record.status, Status::Running);
    }

    #[test]
    fn a_task_with_no_repo_label_waits_and_asks_for_one() {
        let org = organization();
        let done = run(&org, "issues", &labeled("factory", "alice"), &[]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        let record = record_of(&org.home).expect("a record");
        assert_eq!((record.status, record.target), (Status::Waiting, None));
        let replies = plain_replies(&org.home);
        assert!(
            replies[0].contains("`fact:repo:api`") && replies[0].contains("`fact:repo:docs`"),
            "{replies:?}"
        );
    }

    #[test]
    fn a_task_with_two_repo_labels_is_asked_to_choose() {
        let org = organization();
        org.home.label_issue(7, "fact:repo:api");
        org.home.label_issue(7, "fact:repo:docs");
        run(&org, "issues", &labeled("factory", "alice"), &[]);
        assert_eq!(
            record_of(&org.home).map(|r| r.status),
            Some(Status::Waiting)
        );
    }

    #[test]
    fn the_label_that_a_waiting_task_asked_for_starts_it() {
        let org = organization();
        run(&org, "issues", &labeled("factory", "alice"), &[]);
        org.home.label_issue(7, "fact:repo:api");
        let done = run(&org, "issues", &labeled("fact:repo:api", "alice"), &[]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        let record = record_of(&org.home).expect("a record");
        assert_eq!(record.target.as_deref(), Some("acme/api"));
        assert_eq!(record.status, Status::Running);
    }

    #[test]
    fn a_late_choice_still_needs_one_label_permission_and_room() {
        let org = organization();
        run(&org, "issues", &labeled("factory", "alice"), &[]);
        org.home.label_issue(7, "fact:repo:api");
        run(&org, "issues", &labeled("fact:repo:api", "rae"), &[]);
        assert_eq!(record_of(&org.home).unwrap().target, None);
        org.home.label_issue(7, "fact:repo:docs");
        run(&org, "issues", &labeled("fact:repo:docs", "alice"), &[]);
        assert_eq!(record_of(&org.home).unwrap().target, None);

        let org = organization();
        run(&org, "issues", &labeled("factory", "alice"), &[]);
        for n in 20..25 {
            org.home.put_issue(n, "busy");
            org.home.label_issue(n, "fact:running");
            org.home.label_issue(n, "fact:stage:coder");
        }
        org.home.label_issue(7, "fact:repo:api");
        run(&org, "issues", &labeled("fact:repo:api", "alice"), &[]);
        let queued = record_of(&org.home).unwrap();
        assert_eq!(queued.status, Status::Queued);
        assert_eq!(queued.target.as_deref(), Some("acme/api"));
        assert!(queued.graph_digest.is_some());
    }

    #[test]
    fn a_home_pull_cannot_approve_a_task_for_another_repository() {
        let org = organization();
        let record = task_for(
            "acme/api",
            "reviewer",
            Status::Waiting,
            Some(Phase::ApprovalAfter),
        );
        seed(&org.home, &record);
        run(&org, "pull_request", &pull_closed(true), &[]);
        assert_eq!(record_of(&org.home), Some(record));
    }

    #[test]
    fn a_repo_label_on_a_task_that_has_a_repository_changes_nothing() {
        let org = organization();
        org.home.label_issue(7, "fact:repo:api");
        run(&org, "issues", &labeled("factory", "alice"), &[]);
        let before = record_of(&org.home).expect("a record");
        org.home.label_issue(7, "fact:repo:docs");
        run(&org, "issues", &labeled("fact:repo:docs", "alice"), &[]);
        assert_eq!(record_of(&org.home), Some(before));
    }

    #[test]
    fn a_forwarded_merge_is_read_from_the_target_and_advances_the_task() {
        let org = organization();
        seed(
            &org.home,
            &task_for(
                "acme/api",
                "reviewer",
                Status::Waiting,
                Some(Phase::ApprovalAfter),
            ),
        );
        org.api
            .put_pull(12, "fact/7-add-a-thing", "Closes #7\n<!-- fact:item 7 -->");
        org.api.close_pull(12, true);
        let event = dispatched("acme/api", 12, "pull_request");
        let resolved = run(&org, "workflow_dispatch", &event, &["--resolve"]);
        assert_eq!(
            (resolved.code, resolved.out.trim()),
            (0, "7"),
            "{}",
            resolved.err
        );
        let done = run(&org, "workflow_dispatch", &event, &["--item", "7"]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        let record = record_of(&org.home).expect("record");
        assert_eq!(record.status, Status::Running);
        assert!(record.stages["reviewer"].approval_after.is_some());
    }

    #[test]
    fn a_forwarded_review_is_read_from_the_target_not_from_the_event() {
        let org = organization();
        seed(
            &org.home,
            &task_for("acme/api", "coder", Status::Running, Some(Phase::Agent)),
        );
        org.api
            .put_pull(12, "fact/7-add-a-thing", "<!-- fact:item 7 -->");
        org.api.put_review(12, "alice", "CHANGES_REQUESTED");
        let mut event = dispatched("acme/api", 12, "pull_request_review");
        event["inputs"]["state"] = json!("APPROVED");
        event["review"] = json!({ "state": "APPROVED", "user": { "login": "alice" } });
        let done = run(&org, "workflow_dispatch", &event, &["--item", "7"]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        let requests = org.api.requests();
        assert!(
            requests
                .iter()
                .any(|r| r == "GET /repos/acme/api/pulls/12/reviews"),
            "{requests:?}"
        );
    }

    #[test]
    fn a_forward_from_a_repository_outside_repos_is_ignored_without_reading_it() {
        let org = organization();
        seed(
            &org.home,
            &task_for(
                "acme/api",
                "reviewer",
                Status::Waiting,
                Some(Phase::ApprovalAfter),
            ),
        );
        let before = record_of(&org.home);
        let event = dispatched("evil/repo", 12, "pull_request");
        let resolved = run(&org, "workflow_dispatch", &event, &["--resolve"]);
        assert_eq!((resolved.code, resolved.out.as_str()), (0, ""));
        let done = run(&org, "workflow_dispatch", &event, &["--item", "7"]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        assert_eq!(record_of(&org.home), before);
        assert!(
            org.api.requests().is_empty() && org.docs.requests().is_empty(),
            "no target was read"
        );
    }

    #[test]
    fn a_forged_forward_for_a_pull_request_that_is_not_the_factorys_changes_nothing() {
        let org = organization();
        seed(
            &org.home,
            &task_for(
                "acme/api",
                "reviewer",
                Status::Waiting,
                Some(Phase::ApprovalAfter),
            ),
        );
        let before = record_of(&org.home);
        org.api.put_pull(12, "feature/x", "<!-- fact:item 7 -->");
        org.api.close_pull(12, true);
        let event = dispatched("acme/api", 12, "pull_request");
        let done = run(&org, "workflow_dispatch", &event, &["--item", "7"]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        assert_eq!(record_of(&org.home), before);
    }

    #[test]
    fn a_pull_request_of_another_target_does_not_advance_the_task() {
        let org = organization();
        seed(
            &org.home,
            &task_for(
                "acme/api",
                "reviewer",
                Status::Waiting,
                Some(Phase::ApprovalAfter),
            ),
        );
        let before = record_of(&org.home);
        org.docs
            .put_pull(12, "fact/7-add-a-thing", "<!-- fact:item 7 -->");
        org.docs.close_pull(12, true);
        let event = dispatched("acme/docs", 12, "pull_request");
        let done = run(&org, "workflow_dispatch", &event, &["--item", "7"]);
        assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
        assert_eq!(record_of(&org.home), before);
        assert!(
            done.out.contains("the task does not work on acme/docs"),
            "{}",
            done.out
        );
    }
}

fn awaiting_the_automation(noted: bool) -> FakeGitHub {
    let fake = repository();
    let mut record = at("coder", Status::Running, Some(Phase::Agent));
    if noted {
        record.current_mut().run = Some(fact_run::automation::marker_note(record.attempt));
    }
    seed(&fake, &record);
    fake
}

const RESULT_COMMENT: &str = "Done.\n```json\n{\"outcome\":\"done\"}\n```";

#[test]
fn a_result_comment_from_cursor_starts_the_finish_of_a_task_that_waits_for_it() {
    let fake = awaiting_the_automation(true);
    let done = signal_with(
        &fake,
        "issue_comment",
        &comment(RESULT_COMMENT, "cursor[bot]"),
        &["--json"],
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let document: Value = serde_json::from_str(done.out.trim()).expect("one JSON document");
    assert_eq!(document["retriggered"], true, "{document}");
}

#[test]
fn a_result_comment_from_anyone_else_changes_nothing() {
    let fake = awaiting_the_automation(true);
    let done = signal_with(
        &fake,
        "issue_comment",
        &comment(RESULT_COMMENT, "mallory"),
        &["--json"],
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let document: Value = serde_json::from_str(done.out.trim()).expect("one JSON document");
    assert_eq!(document["retriggered"], false, "{document}");
}

#[test]
fn a_result_comment_before_the_run_marker_was_set_changes_nothing() {
    let fake = awaiting_the_automation(false);
    let done = signal_with(
        &fake,
        "issue_comment",
        &comment(RESULT_COMMENT, "cursor[bot]"),
        &["--json"],
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let document: Value = serde_json::from_str(done.out.trim()).expect("one JSON document");
    assert_eq!(document["retriggered"], false, "{document}");
}

#[test]
fn a_command_that_a_stage_names_starts_that_stage_for_an_approver() {
    let fake = repository();
    let mut record = at("planner", Status::Waiting, Some(Phase::ApprovalAfter));
    record.graph_digest = Some(workflow::for_tests(Path::new(&factory_path(
        "command-stage",
    ))));
    seed(&fake, &record);
    let done = signal_in(
        "command-stage",
        &[],
        &fake,
        "issue_comment",
        &comment("/fact triage", "alice"),
        &[],
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = record_of(&fake).expect("record");
    assert_eq!(
        (record.stage.as_str(), record.status, record.phase),
        ("triage", Status::Running, None)
    );
    assert!(fake.issue_labels(7).contains("fact:stage:triage"));
    assert!(!fake.issue_labels(7).contains("fact:stage:planner"));
}

#[test]
fn a_command_that_no_stage_names_is_only_reported() {
    let fake = repository();
    let mut record = at("planner", Status::Waiting, Some(Phase::ApprovalAfter));
    record.graph_digest = Some(workflow::for_tests(Path::new(&factory_path(
        "command-stage",
    ))));
    seed(&fake, &record);
    let done = signal_in(
        "command-stage",
        &[],
        &fake,
        "issue_comment",
        &comment("/fact polish", "alice"),
        &[],
        &[],
    );
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        record_of(&fake).map(|r| r.stage),
        Some("planner".to_owned())
    );
}
