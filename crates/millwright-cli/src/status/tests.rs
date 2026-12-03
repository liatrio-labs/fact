//! `mw status` end to end: the status fixture factory, a stateful fake of GitHub, and records
//! like the ones the stage runner will write.

use std::collections::BTreeMap;
use std::sync::Arc;

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use millwright_adapters::http::HttpTransport;
use millwright_run::phase::Phase;
use millwright_run::record::{Approval, Pause, StageRecord, WriteRecord};
use millwright_run::time::format_utc;
use millwright_run::{Status, TaskRecord};
use millwright_testkit::github::FakeGitHub;
use serde_json::Value;

use super::*;
use crate::cli::{Cli, Command};
use crate::testing::tasks::{BOT, at, repository, seed_task};
use crate::testing::{self, Env, factory_path};

const NOW: u64 = 1_796_172_012;

struct Outcome {
    code: u8,
    out: String,
    err: String,
}

fn status_with(fake: &FakeGitHub, global: &[&str], extra: &[&str], rounds: usize) -> Outcome {
    let mut deps = testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>));
    deps.env = Arc::new(Env(BTreeMap::from([(
        "GH_TOKEN".to_owned(),
        testing::fake_token(),
    )])));
    let directory = factory_path("status");
    let mut line = vec!["mw", "--directory", &directory, "--repo", "acme/web"];
    line.extend_from_slice(global);
    line.push("status");
    line.extend_from_slice(extra);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::Status(args) = &cli.command else {
        panic!("not a status command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let watch = Watch {
        rounds: Some(rounds),
        redraw: false,
    };
    let code = run_with_deps(args, &cli.global, &deps, &watch, &mut output);
    let (out, err) = output.into_parts();
    Outcome {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

fn status(fake: &FakeGitHub, extra: &[&str]) -> Outcome {
    status_with(fake, &[], extra, 1)
}

/// The output without the version of mw, so a release does not change a snapshot.
fn versionless(text: &str) -> String {
    text.replace(env!("CARGO_PKG_VERSION"), "X.Y.Z")
}

fn ago(seconds: u64) -> String {
    format_utc(NOW - seconds)
}

fn task(fake: &FakeGitHub, number: u64, title: &str, record: &TaskRecord) {
    fake.put_issue(number, title);
    seed_task(fake, number, record);
}

fn record(item: u64, stage: &str, status: Status, phase: Option<Phase>) -> TaskRecord {
    let mut record = at(stage, status, phase);
    record.item = format!("acme/web#{item}");
    record.log(&ago(7200), "intake", "alice");
    record
}

/// Seven tasks like the sample in the spec: running, waiting, failed, queued, and a done one.
fn busy() -> FakeGitHub {
    let fake = repository();

    let mut planner = record(41, "planner", Status::Running, Some(Phase::Agent));
    planner.log(&ago(180), "dispatched", "");
    let stage = planner.current_mut();
    stage.run = Some("13800291".to_owned());
    stage.cost_usd = Some(0.31);
    stage.deadline = Some(format_utc(NOW + 1620));
    task(&fake, 41, "Export invoices as CSV", &planner);

    let mut coder = record(38, "coder", Status::Running, Some(Phase::Agent));
    coder.attempt = 2;
    coder.log(&ago(1320), "dispatched", "");
    coder.stages.insert(
        "planner".to_owned(),
        StageRecord {
            outcome: Some("done".to_owned()),
            attempts: 1,
            cost_usd: Some(0.41),
            started_at: Some(ago(7000)),
            last_run_ended_at: Some(ago(6760)),
            writes: vec![WriteRecord {
                kind: "comment".to_owned(),
                id: Some("2291".to_owned()),
                applied: true,
                staged: false,
                rejected: None,
            }],
            ..StageRecord::default()
        },
    );
    let stage = coder.current_mut();
    stage.run = Some("13800104".to_owned());
    stage.cost_usd = Some(2.1);
    stage.approval_before = Some(Approval {
        by: "bob".to_owned(),
        at: ago(1400),
    });
    stage.deadline = Some(format_utc(NOW + 1380));
    task(&fake, 38, "Dark mode toggle", &coder);

    let mut waiting = record(39, "coder", Status::Waiting, Some(Phase::ApprovalBefore));
    waiting.log(&ago(3600), "ready", "");
    task(&fake, 39, "Bulk delete", &waiting);

    let mut review = record(33, "reviewer", Status::Waiting, Some(Phase::ApprovalAfter));
    review.log(&ago(172_800), "pull-request", "");
    task(&fake, 33, "Rate-limit webhooks", &review);

    let mut failed = record(30, "coder", Status::Failed, Some(Phase::Agent));
    failed.log(&ago(14_400), "failed", "");
    failed.current_mut().summary = Some("limit budget (8usd)".to_owned());
    task(&fake, 30, "Upgrade to Node 24", &failed);

    let queued = record(44, "coder", Status::Queued, None);
    task(&fake, 44, "Add audit log", &queued);

    let mut paused = record(45, "planner", Status::Paused, None);
    paused.pause = Some(Pause {
        reason: "paused by @mia".to_owned(),
        resume_role: "write".to_owned(),
    });
    task(&fake, 45, "Rework onboarding", &paused);

    let done = record(12, "reviewer", Status::Done, None);
    task(&fake, 12, "Fix flaky login test", &done);
    fake.close_issue(12);
    fake
}

#[test]
fn the_list_shows_every_task_in_flight_and_counts_them() {
    let done = status(&busy(), &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    insta::assert_snapshot!("list", versionless(&done.out));
}

#[test]
fn a_finished_task_is_listed_only_with_all() {
    let fake = busy();
    assert!(!status(&fake, &[]).out.contains("Fix flaky login test"));
    let all = status(&fake, &["--all"]);
    assert_eq!(all.code, 0, "{}", all.err);
    assert!(all.out.contains("Fix flaky login test"), "{}", all.out);
    assert!(
        fake.requests()
            .iter()
            .any(|r| r.starts_with("GET /search/issues")),
        "{:?}",
        fake.requests()
    );
}

#[test]
fn stage_limits_the_list_to_one_stage() {
    let done = status(&busy(), &["--stage", "reviewer"]);
    assert_eq!(done.code, 0);
    assert!(done.out.contains("Rate-limit webhooks"), "{}", done.out);
    assert!(!done.out.contains("Dark mode toggle"), "{}", done.out);
    assert!(done.out.contains("1 item"), "{}", done.out);
}

#[test]
fn one_task_shows_each_stage_with_what_it_did_and_may_do() {
    let done = status(&busy(), &["38"]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    insta::assert_snapshot!("item", versionless(&done.out));
}

#[test]
fn a_hash_before_the_number_is_accepted() {
    let done = status(&busy(), &["#38"]);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(
        done.out.starts_with("acme/web · factory acme-web"),
        "{}",
        done.out
    );
    assert!(done.out.contains("#38 Dark mode toggle"), "{}", done.out);
}

#[test]
fn an_issue_the_factory_never_took_in_is_named_in_an_error() {
    let fake = busy();
    fake.put_issue(60, "Not ours");
    let done = status(&fake, &["60"]);
    assert_eq!(done.code, 1);
    assert_eq!(done.out, "");
    assert!(
        done.err
            .contains("error[MW0902]: task #60 is not in the factory"),
        "{}",
        done.err
    );
    let missing = status(&fake, &["999"]);
    assert_eq!(missing.code, 1);
    assert!(missing.err.contains("MW0902"), "{}", missing.err);
}

#[test]
fn a_record_this_mw_cannot_read_is_shown_and_does_not_stop_the_list() {
    let fake = busy();
    fake.put_issue(50, "From the future");
    fake.put_comment(
        50,
        BOT,
        "MEMBER",
        "**millwright**\n<!-- mw:state v9\n{}\n-->",
    );
    fake.label_issue(50, "mw:stage:coder");
    fake.label_issue(50, "mw:running");
    let done = status(&fake, &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert!(done.out.contains("From the future"), "{}", done.out);
    assert!(done.out.contains("Dark mode toggle"), "{}", done.out);
    let json = status_with(&fake, &["--json"], &[], 1);
    let document: Value = serde_json::from_str(&json.out).expect("one JSON document");
    let item = document["items"]
        .as_array()
        .and_then(|items| items.iter().find(|i| i["item"] == "50"))
        .expect("the task is listed");
    let note = item["note"].as_str().unwrap_or_default();
    assert!(
        note.contains("`v9`") && note.contains("reads `v1`"),
        "{note}"
    );
}

#[test]
fn json_has_one_versioned_document_with_counts() {
    let done = status(&busy(), &[]);
    let json = status_with(&busy(), &["--json"], &[], 1);
    assert_eq!(json.code, 0, "{}", json.err);
    assert_eq!(done.code, 0);
    let document: Value = serde_json::from_str(&json.out).expect("one JSON document");
    assert_eq!(document["schema"], "mw.status/v1");
    assert_eq!(document["repository"], "acme/web");
    assert_eq!(document["factory"], "acme-web");
    assert_eq!(document["counts"]["total"], 7);
    assert_eq!(document["counts"]["failed"], 1);
    let items = document["items"].as_array().expect("items");
    let numbers: Vec<&str> = items.iter().filter_map(|i| i["item"].as_str()).collect();
    assert_eq!(numbers, ["30", "33", "38", "39", "41", "44", "45"]);
    let coder = &items[2];
    assert_eq!(coder["status"], "running");
    assert_eq!(coder["phase"], "agent");
    assert_eq!(coder["attempt"], 2);
    assert!(coder.get("stages").is_none());
}

#[test]
fn json_of_one_task_lists_its_stages() {
    let json = status_with(&busy(), &["--json"], &["38"], 1);
    assert_eq!(json.code, 0, "{}", json.err);
    let document: Value = serde_json::from_str(&json.out).expect("one JSON document");
    let stages = document["items"][0]["stages"].as_array().expect("stages");
    let marks: Vec<(&str, &str)> = stages
        .iter()
        .map(|s| {
            (
                s["id"].as_str().unwrap_or(""),
                s["state"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        marks,
        [
            ("planner", "done"),
            ("coder", "current"),
            ("reviewer", "pending")
        ]
    );
    assert_eq!(stages[0]["writes"][0]["kind"], "comment");
}

#[test]
fn status_changes_nothing_on_github() {
    let fake = busy();
    fake.reset_writes();
    let _ = status(&fake, &[]);
    let _ = status(&fake, &["38"]);
    let _ = status(&fake, &["--all"]);
    assert_eq!(fake.writes(), 0);
    assert!(
        fake.requests()
            .iter()
            .all(|request| request.starts_with("GET ")),
        "{:?}",
        fake.requests()
    );
}

#[test]
fn watch_reads_again_after_ten_seconds() {
    let fake = busy();
    let done = status_with(&fake, &[], &["--watch", "--stage", "reviewer"], 2);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(
        done.out.matches("Rate-limit webhooks").count(),
        2,
        "{}",
        done.out
    );
    let lists = |fake: &FakeGitHub| {
        fake.requests()
            .iter()
            .filter(|r| *r == "GET /repos/acme/web/issues")
            .count()
    };
    let once = busy();
    assert_eq!(status(&once, &["--stage", "reviewer"]).code, 0);
    assert!(lists(&once) > 0);
    assert_eq!(lists(&fake), 2 * lists(&once));
}

#[test]
fn watch_with_json_prints_one_document_per_line() {
    let done = status_with(&busy(), &["--json"], &["--watch"], 3);
    assert_eq!(done.code, 0, "{}", done.err);
    let lines: Vec<&str> = done.out.lines().collect();
    assert_eq!(lines.len(), 3, "{}", done.out);
    for line in lines {
        let document: Value = serde_json::from_str(line).expect("one document per line");
        assert_eq!(document["schema"], "mw.status/v1");
    }
}

#[test]
fn a_task_that_was_just_queued_is_listed_before_search_has_caught_up() {
    let fake = repository();
    task(
        &fake,
        44,
        "Add audit log",
        &record(44, "coder", Status::Queued, None),
    );
    fake.stale_search();
    let done = status(&fake, &[]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert!(done.out.contains("Add audit log"), "{}", done.out);
    assert!(!done.out.contains("Nothing is in flight."), "{}", done.out);
}

#[test]
fn an_empty_factory_says_so() {
    let done = status(&repository(), &[]);
    assert_eq!(done.code, 0, "{}", done.err);
    assert!(done.out.contains("Nothing is in flight."), "{}", done.out);
}

#[test]
fn offline_status_says_it_needs_the_network() {
    let done = status_with(&busy(), &["--offline"], &[], 1);
    assert_eq!(done.code, 7);
    assert!(done.err.contains("MW0707"), "{}", done.err);
}

fn budget_stopped_factory() -> FakeGitHub {
    let fake = repository();

    let mut per_run = record(30, "coder", Status::Failed, Some(Phase::Agent));
    per_run.stages.insert(
        "planner".to_owned(),
        StageRecord {
            outcome: Some("done".to_owned()),
            attempts: 1,
            cost_usd: Some(0.41),
            started_at: Some(ago(18_000)),
            last_run_ended_at: Some(ago(17_760)),
            writes: vec![WriteRecord {
                kind: "comment".to_owned(),
                id: Some("2210".to_owned()),
                applied: true,
                staged: false,
                rejected: None,
            }],
            ..StageRecord::default()
        },
    );
    let stage = per_run.current_mut();
    stage.run = Some("13800199".to_owned());
    stage.cost_usd = Some(8.42);
    stage.approval_before = Some(Approval {
        by: "bob".to_owned(),
        at: ago(15_000),
    });
    stage.summary = Some("limit budget (8usd)".to_owned());
    per_run.log(&ago(14_400), "failed", "");
    task(&fake, 30, "Upgrade to Node 24", &per_run);

    let mut per_day = record(31, "reviewer", Status::Failed, Some(Phase::HooksBefore));
    per_day.current_mut().summary = Some("limit budget-per-day (50usd)".to_owned());
    per_day.cost_usd_today = 50.15;
    per_day.log(&ago(900), "failed", "");
    task(&fake, 31, "Add billing export", &per_day);

    fake
}

#[test]
fn a_budget_stop_shows_limit_cost_and_retry() {
    let fake = budget_stopped_factory();
    let item = status(&fake, &["30"]);
    assert_eq!(item.code, 0, "{}\n{}", item.out, item.err);
    insta::assert_snapshot!("budget_stop", versionless(&item.out));

    let list = status(&fake, &[]);
    assert_eq!(list.code, 0, "{}\n{}", list.out, list.err);
    insta::assert_snapshot!("budget_stop_list", versionless(&list.out));

    let json = status_with(&fake, &["--json"], &["30"], 1);
    assert_eq!(json.code, 0, "{}", json.err);
    let document: Value = serde_json::from_str(&json.out).expect("one JSON document");
    assert_eq!(
        document["items"][0]["detail"],
        "coder: limit budget (8usd) · $8.42"
    );
    assert_eq!(document["items"][0]["stages"][1]["cost_usd"], 8.42);
}

mod view {
    use super::super::view::span;

    #[test]
    fn a_span_uses_the_largest_whole_unit() {
        assert_eq!(span(0), "0s");
        assert_eq!(span(59), "59s");
        assert_eq!(span(60), "1m");
        assert_eq!(span(3599), "59m");
        assert_eq!(span(3600), "1h");
        assert_eq!(span(86_399), "23h");
        assert_eq!(span(86_400 * 2), "2d");
    }
}
