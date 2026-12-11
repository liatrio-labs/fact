use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::http::HttpTransport;
use fact_testkit::github::FakeGitHub;
use serde_json::{Value, json};

use super::*;
use crate::cli::{Cli, Command, RunCommand};
use crate::testing::{self, Env};

fn pull(event: &str, branch: &str, number: u64) -> (String, Value) {
    (
        event.to_owned(),
        json!({
            "action": "closed",
            "repository": { "full_name": "acme/api" },
            "pull_request": { "number": number, "head": { "ref": branch } },
        }),
    )
}

fn forwards(event: &(String, Value)) -> Vec<(String, u64, String)> {
    read(&event.0, &event.1, None)
        .into_iter()
        .map(|forward| (forward.repository, forward.number, forward.event))
        .collect()
}

#[test]
fn a_pull_request_on_a_factory_branch_is_forwarded_by_number_and_event_name() {
    assert_eq!(
        forwards(&pull("pull_request", "fact/7-add-thing", 12)),
        [("acme/api".to_owned(), 12, "pull_request".to_owned())]
    );
    assert_eq!(
        forwards(&pull("pull_request_review", "fact/7-add-thing", 12)),
        [("acme/api".to_owned(), 12, "pull_request_review".to_owned())]
    );
}

#[test]
fn a_pull_request_on_any_other_branch_is_not_forwarded() {
    assert_eq!(forwards(&pull("pull_request", "feature/x", 12)).len(), 0);
    assert_eq!(forwards(&pull("pull_request", "mwx/7", 12)).len(), 0);
}

#[test]
fn a_check_suite_forwards_each_pull_request_it_names_up_to_a_limit() {
    let payload = json!({
        "repository": { "full_name": "acme/api" },
        "check_suite": {
            "head_branch": "fact/7-x",
            "pull_requests": [{ "number": 1 }, { "number": 2 }, { "number": 3 },
                { "number": 4 }, { "number": 5 }, { "number": 6 }],
        },
    });
    let numbers: Vec<u64> = read("check_suite", &payload, None)
        .into_iter()
        .map(|forward| forward.number)
        .collect();
    assert_eq!(numbers, [1, 2, 3, 4, 5]);
    let other = json!({ "repository": { "full_name": "acme/api" },
        "check_suite": { "head_branch": "main", "pull_requests": [{ "number": 1 }] } });
    assert_eq!(read("check_suite", &other, None).len(), 0);
}

#[test]
fn only_a_comment_on_a_pull_request_is_forwarded() {
    let comment = |pull: bool| {
        let mut payload = json!({ "repository": { "full_name": "acme/api" },
            "issue": { "number": 4 } });
        if pull {
            payload["issue"]["pull_request"] = json!({ "url": "x" });
        }
        payload
    };
    assert_eq!(read("issue_comment", &comment(true), None).len(), 1);
    assert_eq!(read("issue_comment", &comment(false), None).len(), 0);
}

#[test]
fn other_events_and_a_payload_without_a_repository_forward_nothing() {
    assert_eq!(read("push", &json!({}), Some("acme/api")).len(), 0);
    let (name, mut payload) = pull("pull_request", "fact/7-x", 3);
    payload["repository"] = Value::Null;
    assert_eq!(read(&name, &payload, None).len(), 0);
    assert_eq!(read(&name, &payload, Some("acme/api")).len(), 1);
}

struct Run {
    code: u8,
    out: String,
    err: String,
}

fn forward(home: &FakeGitHub, event: &(String, Value), extra: &[&str]) -> Run {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "fact-forward-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    let file = dir.join("event.json");
    std::fs::write(&file, event.1.to_string()).expect("write the event");
    let mut deps = testing::deps(true, Some(Arc::new(home.clone()) as Arc<dyn HttpTransport>));
    deps.env = Arc::new(Env(BTreeMap::from([
        ("GH_TOKEN".to_owned(), testing::fake_token()),
        ("GITHUB_EVENT_NAME".to_owned(), event.0.clone()),
        ("GITHUB_EVENT_PATH".to_owned(), file.display().to_string()),
    ])));
    let mut line = vec!["fact", "run", "forward", "--home", "acme/web"];
    line.extend_from_slice(extra);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::Run(RunCommand::Forward(args)) = &cli.command else {
        panic!("not a forward command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(args, &cli.global, &deps, &mut output);
    let (out, err) = output.into_parts();
    Run {
        code,
        out: String::from_utf8(out.into_inner()).expect("stdout is text"),
        err: String::from_utf8(err.into_inner()).expect("stderr is text"),
    }
}

#[test]
fn the_job_starts_the_signal_workflow_in_the_home_repository_with_three_inputs() {
    let home = FakeGitHub::new("acme", "web");
    let run = forward(&home, &pull("pull_request", "fact/7-add-thing", 12), &[]);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.out
            .contains("Forwarded pull_request acme/api#12 to acme/web"),
        "{}",
        run.out
    );
    assert_eq!(
        home.dispatches(),
        [(
            "fact-signal.yml".to_owned(),
            json!({
                "ref": "main",
                "inputs": { "event": "pull_request", "number": "12", "repository": "acme/api" }
            })
        )]
    );
}

#[test]
fn an_event_that_is_not_the_factorys_sends_nothing_and_succeeds() {
    let home = FakeGitHub::new("acme", "web");
    let run = forward(&home, &pull("pull_request", "feature/x", 12), &[]);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert_eq!(home.dispatches().len(), 0);
    assert!(run.err.contains("nothing is sent"), "{}", run.err);
}

#[test]
fn dry_run_prints_what_would_be_sent_and_sends_nothing() {
    let home = FakeGitHub::new("acme", "web");
    let run = forward(&home, &pull("pull_request", "fact/7-x", 12), &["--dry-run"]);
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    assert!(
        run.out.contains("Would forward pull_request"),
        "{}",
        run.out
    );
    assert_eq!(home.dispatches().len(), 0);
}

#[test]
fn json_is_a_versioned_document() {
    let home = FakeGitHub::new("acme", "web");
    let run = forward(
        &home,
        &pull("pull_request", "fact/7-x", 12),
        &["--dry-run", "--json"],
    );
    assert_eq!(run.code, 0, "{}\n{}", run.out, run.err);
    let document: Value = serde_json::from_str(&run.out).expect("stdout is JSON");
    assert_eq!(document["schema"], "fact.run.forward/v1");
    assert_eq!(document["home"], "acme/web");
    assert_eq!(document["dry_run"], true);
    assert_eq!(document["forwarded"][0]["number"], 12);
}

#[test]
fn a_job_outside_actions_says_which_variable_is_missing() {
    let home = FakeGitHub::new("acme", "web");
    let deps = testing::deps(true, Some(Arc::new(home) as Arc<dyn HttpTransport>));
    let cli =
        Cli::try_parse_from(["fact", "run", "forward", "--home", "acme/web"]).expect("parses");
    let Command::Run(RunCommand::Forward(args)) = &cli.command else {
        panic!("not a forward command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    let code = run_with_deps(args, &cli.global, &deps, &mut output);
    let (_, err) = output.into_parts();
    let err = String::from_utf8(err.into_inner()).expect("stderr is text");
    assert_eq!(code, 2);
    assert!(err.contains("MW0901"), "{err}");
}
