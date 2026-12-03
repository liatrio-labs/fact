//! The `claude-code-action` adapter against the stateful fake of GitHub and the agents suite.
#![allow(clippy::expect_used)]

use std::sync::Arc;

use millwright_adapters::capability::Capability;
use millwright_adapters::claude::ClaudeCodeAction;
use millwright_adapters::http::block_on as drive;
use millwright_adapters::{
    AgentProvider, AgentStage, GitHubClient, Limits, Provider, ProviderError, RunCx, RunRef,
    RunStatus, SecretString, Stage, TaskContext, TaskId, WriteAccess,
};
use millwright_testkit::conformance::{self, AgentFixtures};
use millwright_testkit::github::FakeGitHub;

const RUN: &str = "1001";

fn setup(current: Option<&str>) -> (FakeGitHub, ClaudeCodeAction) {
    let fake = FakeGitHub::new("acme", "web");
    fake.put_run(RUN, "in_progress", None);
    let client =
        GitHubClient::with_transport(SecretString::new("tok_fake"), Arc::new(fake.clone()));
    (fake, ClaudeCodeAction::new(client, "acme", "web", current))
}

fn fixtures() -> AgentFixtures {
    AgentFixtures {
        task: TaskContext {
            task: TaskId::new("7"),
            attempt: 1,
        },
        run: RunRef::new(RUN),
    }
}

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    drive(future).expect("the future ran")
}

#[test]
fn the_adapter_passes_the_agents_suite() {
    let (_, adapter) = setup(Some("2002"));
    let report = conformance::agents(&adapter, &fixtures(), &|key| adapter.runs_started(key));
    let failures: Vec<String> = report
        .failures()
        .map(|check| format!("{:?}: {:?}", check.capability, check.outcome))
        .collect();
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(report.capabilities().len(), 9);
}

#[test]
fn prepare_proposes_only_and_names_a_branch_under_mw() {
    let (_, adapter) = setup(None);
    let stage = AgentStage {
        stage: Stage::new("Coder"),
        prompt: "Do it.".to_owned(),
        limits: Limits::default(),
    };
    let prepared = adapter.prepare(&stage, &fixtures().task).expect("prepared");
    assert_eq!(prepared.write_access, WriteAccess::ProposeOnly);
    assert_eq!(prepared.key, "7:Coder:1");
    assert_eq!(prepared.branch, "mw/7-coder");
}

#[test]
fn dispatch_outside_a_job_says_why() {
    let (_, adapter) = setup(None);
    let stage = AgentStage {
        stage: Stage::new("coder"),
        prompt: String::new(),
        limits: Limits::default(),
    };
    let prepared = adapter.prepare(&stage, &fixtures().task).expect("prepared");
    let error = run(adapter.dispatch(&RunCx::factory(), &prepared)).expect_err("refused");
    assert!(
        matches!(&error, ProviderError::Failed { reason } if reason.contains("GITHUB_RUN_ID")),
        "{error:?}"
    );
}

#[test]
fn a_run_that_the_job_cancelled_reads_as_cancelled_and_cancelling_again_is_fine() {
    let (fake, adapter) = setup(Some(RUN));
    let cx = RunCx::factory();
    let run_ref = RunRef::new(RUN);
    run(adapter.cancel(&cx, &run_ref)).expect("cancelled");
    run(adapter.cancel(&cx, &run_ref)).expect("cancelled twice");
    assert_eq!(
        run(adapter.status(&cx, &run_ref)).expect("status"),
        RunStatus::Cancelled
    );
    fake.put_run("1002", "completed", Some("failure"));
    assert_eq!(
        run(adapter.status(&cx, &RunRef::new("1002"))).expect("status"),
        RunStatus::Failed("failure".to_owned())
    );
}

#[test]
fn a_follow_up_is_kept_for_the_next_attempt() {
    let (_, adapter) = setup(Some(RUN));
    let continued =
        run(adapter.followup(&RunCx::factory(), &RunRef::new(RUN), "add a test")).expect("kept");
    assert_eq!(continued, RunRef::new(RUN));
    assert_eq!(
        adapter.followups(),
        [(RunRef::new(RUN), "add a test".to_owned())]
    );
    let missing = run(adapter.followup(&RunCx::factory(), &RunRef::new("nope"), "x"));
    assert!(matches!(missing, Err(ProviderError::NotFound { .. })));
}

#[test]
fn the_declared_limits_need_their_capabilities() {
    let (_, adapter) = setup(None);
    assert!(adapter.require(Capability::LimitsBudget).is_ok());
    assert!(matches!(
        adapter.require(Capability::Provision),
        Err(ProviderError::Unsupported { .. })
    ));
}
