//! `fact retry` and `fact cancel` end to end, against a stateful fake of GitHub. The person is
//! `alice`, who the fake's `/user` answers with.

use std::collections::BTreeMap;
use std::sync::Arc;

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::http::HttpTransport;
use fact_run::Status;
use fact_run::phase::Phase;
use fact_testkit::github::FakeGitHub;
use serde_json::Value;

use super::*;
use crate::cli::{Cli, Command};
use crate::testing::tasks::{BOT, at, plain_replies, record_of, repository, seed};
use crate::testing::{self, Env, factory_path};

struct Outcome {
    code: u8,
    out: String,
    err: String,
}

fn give(fake: &FakeGitHub, global: &[&str], line: &[&str]) -> Outcome {
    let mut deps = testing::deps(true, Some(Arc::new(fake.clone()) as Arc<dyn HttpTransport>));
    deps.env = Arc::new(Env(BTreeMap::from([(
        "GH_TOKEN".to_owned(),
        testing::fake_token(),
    )])));
    let directory = factory_path("factory");
    let mut args = vec!["fact", "--directory", &directory, "--repo", "acme/web"];
    args.extend_from_slice(global);
    args.extend_from_slice(line);
    let cli = Cli::try_parse_from(&args).expect("the command line parses");
    let (verb, item) = match &cli.command {
        Command::Retry(item) => (Verb::Retry, item),
        Command::Cancel(item) => (Verb::Cancel, item),
        _ => panic!("not a retry or cancel command"),
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(verb, item, &cli.global, &deps, &mut output);
    let (out, err) = output.into_parts();
    Outcome {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

fn failed_at_coder() -> FakeGitHub {
    let fake = repository();
    let mut record = at("coder", Status::Failed, Some(Phase::Agent));
    record.graph_digest = Some(crate::workflow::for_tests(std::path::Path::new(
        &factory_path("factory"),
    )));
    record.current_mut().outcome = Some("failed".to_owned());
    record.attempt = 1;
    seed(&fake, &record);
    fake
}

fn labels(fake: &FakeGitHub) -> Vec<String> {
    fake.issue_labels(7).into_iter().collect()
}

#[test]
fn retry_restarts_a_failed_stage_and_starts_its_job_again() {
    let fake = failed_at_coder();
    let done = give(&fake, &[], &["retry", "7"]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    let record = record_of(&fake).expect("a record");
    assert_eq!(
        (record.status, record.attempt, record.phase),
        (Status::Running, 2, None)
    );
    assert_eq!(record.stages["coder"].outcome, None);
    assert_eq!(labels(&fake), ["fact:running", "fact:stage:coder"]);
    assert!(
        fake.requests()
            .iter()
            .any(|r| r == "DELETE /repos/acme/web/issues/7/labels/fact%3Astage%3Acoder"),
        "{:?}",
        fake.requests()
    );
    assert_eq!(
        done.out,
        "  #7: retry done, now running at coder, stage job started again\n"
    );
    assert_eq!(
        record.events.last().map(|e| (e.1.as_str(), e.2.as_str())),
        Some(("retry", "alice"))
    );
}

#[test]
fn cancel_closes_a_failed_task_and_clears_its_markers() {
    let fake = failed_at_coder();
    let done = give(&fake, &[], &["cancel", "7"]);
    assert_eq!(done.code, 0, "{}\n{}", done.out, done.err);
    assert_eq!(record_of(&fake).map(|r| r.status), Some(Status::Closed));
    assert!(labels(&fake).is_empty(), "{:?}", labels(&fake));
    assert_eq!(done.out, "  #7: cancel done, now closed at coder\n");
}

#[test]
fn a_task_that_is_not_failed_is_refused_and_nothing_changes() {
    for (verb, status) in [
        ("retry", Status::Running),
        ("retry", Status::Waiting),
        ("retry", Status::Done),
        ("cancel", Status::Running),
        ("cancel", Status::Paused),
        ("cancel", Status::Done),
    ] {
        let fake = repository();
        seed(&fake, &at("coder", status, Some(Phase::Agent)));
        fake.reset_writes();
        let done = give(&fake, &[], &[verb, "7"]);
        assert_eq!(done.code, 1, "{verb} {status}: {}", done.err);
        assert_eq!(done.out, "");
        assert!(
            done.err.contains("error[MW0903]: task #7 cannot"),
            "{verb} {status}: {}",
            done.err
        );
        assert!(done.err.contains(&format!("the task is {status} at coder")));
        assert_eq!(fake.writes(), 0, "{verb} {status}");
        assert_eq!(record_of(&fake).map(|r| r.status), Some(status));
    }
}

#[test]
fn someone_without_write_access_may_not_give_the_command() {
    let fake = failed_at_coder();
    fake.put_role("alice", "read");
    fake.reset_writes();
    let done = give(&fake, &[], &["retry", "7"]);
    assert_eq!(done.code, 4);
    assert!(
        done.err
            .contains("error[MW0904]: @alice may not retry a task"),
        "{}",
        done.err
    );
    assert!(done.err.contains("read access"), "{}", done.err);
    assert_eq!(fake.writes(), 0);
    assert_eq!(record_of(&fake).map(|r| r.status), Some(Status::Failed));
}

#[test]
fn an_issue_with_no_record_is_not_in_the_factory() {
    let fake = repository();
    for item in ["7", "#7", "404"] {
        let done = give(&fake, &[], &["cancel", item]);
        assert_eq!(done.code, 1, "{item}: {}", done.err);
        assert!(done.err.contains("error[MW0902]"), "{item}: {}", done.err);
    }
    assert_eq!(fake.writes(), 0);
}

#[test]
fn a_record_this_mw_cannot_read_is_reported_and_left_alone() {
    let fake = repository();
    fake.put_comment(7, BOT, "MEMBER", "<!-- fact:state v9\n{}\n-->");
    let done = give(&fake, &[], &["retry", "7"]);
    assert_eq!(done.code, 1);
    assert!(
        done.err.contains("record of task #7 cannot be read"),
        "{}",
        done.err
    );
    assert!(done.err.contains("`v9`"), "{}", done.err);
}

#[test]
fn a_pull_request_is_not_a_task() {
    let fake = repository();
    fake.put_pull_issue(9, "A change");
    let done = give(&fake, &[], &["retry", "9"]);
    assert_eq!(done.code, 1);
    assert!(done.err.contains("MW0902"), "{}", done.err);
}

#[test]
fn json_has_one_versioned_document() {
    let fake = failed_at_coder();
    let done = give(&fake, &["--json"], &["retry", "7"]);
    assert_eq!(done.code, 0, "{}", done.err);
    let document: Value = serde_json::from_str(&done.out).expect("one JSON document");
    assert_eq!(document["schema"], "fact.retry/v1");
    assert_eq!(document["item"], "7");
    assert_eq!(document["status"], "running");
    assert_eq!(document["stage"], "coder");
    assert_eq!(document["changed"], true);
    assert_eq!(document["retriggered"], true);

    let fake = failed_at_coder();
    let done = give(&fake, &["--json"], &["cancel", "7"]);
    let document: Value = serde_json::from_str(&done.out).expect("one JSON document");
    assert_eq!(document["schema"], "fact.cancel/v1");
    assert_eq!(document["status"], "closed");
    assert_eq!(document["retriggered"], false);
}

#[test]
fn a_second_retry_after_the_first_changes_nothing_more() {
    let fake = failed_at_coder();
    assert_eq!(give(&fake, &[], &["retry", "7"]).code, 0);
    let again = give(&fake, &[], &["retry", "7"]);
    assert_eq!(again.code, 1, "{}", again.err);
    assert_eq!(record_of(&fake).map(|r| r.attempt), Some(2));
    assert_eq!(plain_replies(&fake).len(), 0);
}

#[test]
fn offline_needs_the_network() {
    let done = give(&failed_at_coder(), &["--offline"], &["retry", "7"]);
    assert_eq!(done.code, 7);
    assert!(done.err.contains("MW0707"), "{}", done.err);
}
