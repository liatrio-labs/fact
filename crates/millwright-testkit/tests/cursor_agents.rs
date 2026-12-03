#![allow(clippy::expect_used)]

use std::sync::Arc;

use millwright_adapters::capability::Capability;
use millwright_adapters::cursor::{self, CursorAgents, CursorClient};
use millwright_adapters::http::block_on as drive;
use millwright_adapters::{
    AgentProvider, AgentStage, Limits, Provider, ProviderError, RunCx, RunRef, RunStatus,
    SecretString, Stage, TaskContext, TaskId, WriteAccess,
};
use millwright_testkit::conformance::{self, AgentFixtures};
use millwright_testkit::cursor::FakeCursor;
use serde_json::json;

const REPO: &str = "https://github.com/acme/web";
const KEY: &str = "key_fake";

fn setup() -> (FakeCursor, CursorAgents) {
    let fake = FakeCursor::new(KEY);
    let client = CursorClient::with_transport(SecretString::new(KEY), Arc::new(fake.clone()));
    (fake, CursorAgents::new(client, REPO))
}

fn task() -> TaskContext {
    TaskContext {
        task: TaskId::new("7"),
        attempt: 1,
    }
}

fn stage(limits: Limits) -> AgentStage {
    AgentStage {
        stage: Stage::new("coder"),
        prompt: "Do it.".to_owned(),
        limits,
    }
}

fn run<T>(future: impl std::future::Future<Output = T>) -> T {
    drive(future).expect("the future ran")
}

#[test]
fn the_adapter_passes_the_agents_suite() {
    let (fake, adapter) = setup();
    fake.put_agent("bc-existing");
    let fixtures = AgentFixtures {
        task: task(),
        run: RunRef::new("bc-existing"),
    };
    let report = conformance::agents(&adapter, &fixtures, &|key| adapter.runs_started(key));
    let failures: Vec<String> = report
        .failures()
        .map(|check| format!("{:?}: {:?}", check.capability, check.outcome))
        .collect();
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(report.capabilities().len(), 9);
}

#[test]
fn prepare_proposes_only_and_names_a_branch_under_mw() {
    let (_, adapter) = setup();
    let prepared = adapter
        .prepare(&stage(Limits::default()), &task())
        .expect("prepared");
    assert_eq!(prepared.write_access, WriteAccess::ProposeOnly);
    assert_eq!(prepared.key, "7:coder:1");
    assert_eq!(prepared.branch, "mw/7-coder");
    assert_eq!(prepared.prompt, "Do it.");
}

#[test]
fn limits_cursor_cannot_enforce_are_refused_and_a_timeout_is_carried() {
    let (_, adapter) = setup();
    for (limits, capability) in [
        (
            Limits {
                max_turns: Some(5),
                ..Limits::default()
            },
            Capability::LimitsMaxTurns,
        ),
        (
            Limits {
                budget_cents: Some(500),
                ..Limits::default()
            },
            Capability::LimitsBudget,
        ),
    ] {
        let error = adapter
            .prepare(&stage(limits), &task())
            .expect_err("refused");
        assert!(
            matches!(&error, ProviderError::Unsupported { capability: c, .. } if *c == capability),
            "{error:?}"
        );
    }
    let timed = Limits {
        timeout: Some(std::time::Duration::from_secs(600)),
        ..Limits::default()
    };
    assert_eq!(
        adapter.prepare(&stage(timed), &task()).expect("ok").limits,
        timed
    );
}

#[test]
fn a_result_schema_puts_the_contract_in_the_prompt() {
    let (_, adapter) = setup();
    let adapter = adapter.with_result_schema(json!({ "type": "object" }));
    let prepared = adapter
        .prepare(&stage(Limits::default()), &task())
        .expect("prepared");
    assert!(prepared.prompt.starts_with("Do it."));
    assert!(prepared.prompt.contains("end your last message"));
    assert!(prepared.prompt.contains("\"type\": \"object\""));
}

#[test]
fn dispatch_creates_one_agent_on_the_branch_with_no_vendor_pull_request() {
    let (fake, adapter) = setup();
    let adapter = adapter.with_model("composer-2");
    let prepared = adapter
        .prepare(&stage(Limits::default()), &task())
        .expect("prepared");
    let first = run(adapter.dispatch(&RunCx::factory(), &prepared)).expect("dispatched");
    let again = run(adapter.dispatch(&RunCx::factory(), &prepared)).expect("already dispatched");
    assert_eq!(first, again);
    assert_eq!(first.as_str(), cursor::agent_id(REPO, "7:coder:1"));
    assert_eq!(adapter.runs_started("7:coder:1"), 1);
    let body = fake.created_with(first.as_str()).expect("created");
    assert_eq!(body["repos"][0]["url"], REPO);
    assert_eq!(body["repos"][0]["startingRef"], "mw/7-coder");
    assert_eq!(body["workOnCurrentBranch"], true);
    assert_eq!(body["autoCreatePR"], false);
    assert_eq!(body["model"]["id"], "composer-2");
    assert!(body.get("envVars").is_none());
}

#[test]
fn model_inherit_names_no_model() {
    let (fake, adapter) = setup();
    let adapter = adapter.with_model("inherit");
    let prepared = adapter
        .prepare(&stage(Limits::default()), &task())
        .expect("prepared");
    let agent = run(adapter.dispatch(&RunCx::factory(), &prepared)).expect("dispatched");
    assert!(
        fake.created_with(agent.as_str())
            .expect("created")
            .get("model")
            .is_none()
    );
}

#[test]
fn a_new_attempt_is_a_new_agent() {
    let (_, adapter) = setup();
    let mut context = task();
    let first = adapter
        .prepare(&stage(Limits::default()), &context)
        .expect("prepared");
    context.attempt = 2;
    let second = adapter
        .prepare(&stage(Limits::default()), &context)
        .expect("prepared");
    let one = run(adapter.dispatch(&RunCx::factory(), &first)).expect("one");
    let two = run(adapter.dispatch(&RunCx::factory(), &second)).expect("two");
    assert_ne!(one, two);
}

#[test]
fn a_run_reports_its_message_and_branches_when_it_ends() {
    let (fake, adapter) = setup();
    fake.put_agent("bc-1");
    let agent = RunRef::new("bc-1");
    fake.push_branch("bc-1", "mw/7-coder", None);
    fake.end(
        "bc-1",
        "FINISHED",
        "Done.\n```json\n{\"outcome\":\"done\"}\n```",
    );
    let report = run(adapter.report(&agent)).expect("report");
    assert_eq!(report.status, RunStatus::Finished);
    assert_eq!(report.branches[0].branch, "mw/7-coder");
    assert_eq!(
        report.url.as_deref(),
        Some("https://cursor.com/agents/bc-1")
    );
    let result =
        cursor::extract_result(report.message.as_deref().expect("a message")).expect("a result");
    assert_eq!(result["outcome"], "done");
}

#[test]
fn an_error_or_expired_run_fails_the_stage_with_the_vendors_reason() {
    let (fake, adapter) = setup();
    fake.put_agent("bc-1");
    fake.end("bc-1", "ERROR", "could not clone acme/web");
    let status = run(adapter.status(&RunCx::factory(), &RunRef::new("bc-1"))).expect("status");
    assert_eq!(
        status,
        RunStatus::Failed("could not clone acme/web".to_owned())
    );
}

#[test]
fn a_followup_to_a_finished_agent_starts_a_new_run_on_the_same_agent() {
    let (fake, adapter) = setup();
    fake.put_agent("bc-1");
    fake.end("bc-1", "FINISHED", "Done.");
    let agent = RunRef::new("bc-1");
    let same =
        run(adapter.followup(&RunCx::factory(), &agent, "Address the review.")).expect("followup");
    assert_eq!(same, agent);
    assert_eq!(fake.runs_of("bc-1"), 2);
    let status = run(adapter.status(&RunCx::factory(), &agent)).expect("status");
    assert_eq!(status, RunStatus::Active);
}

#[test]
fn a_followup_to_a_working_agent_steers_it_and_starts_no_run() {
    let (fake, adapter) = setup();
    fake.put_agent("bc-1");
    run(adapter.followup(&RunCx::factory(), &RunRef::new("bc-1"), "Also this.")).expect("steered");
    assert_eq!(fake.runs_of("bc-1"), 1);
}

#[test]
fn an_unknown_agent_is_not_found() {
    let (_, adapter) = setup();
    let error = run(adapter.cancel(&RunCx::factory(), &RunRef::new("bc-none"))).expect_err("gone");
    assert!(matches!(error, ProviderError::NotFound { .. }), "{error:?}");
}

#[test]
fn a_refused_key_names_the_secret_to_fix() {
    let fake = FakeCursor::new(KEY);
    let client = CursorClient::with_transport(SecretString::new("wrong"), Arc::new(fake));
    let adapter = CursorAgents::new(client, REPO);
    let error = run(adapter.status(&RunCx::factory(), &RunRef::new("bc-1"))).expect_err("refused");
    assert!(
        matches!(&error, ProviderError::Failed { reason } if reason.contains("MW_CURSOR_API_KEY")),
        "{error:?}"
    );
}

#[test]
fn the_models_of_the_key_are_listed_for_doctor() {
    let fake = FakeCursor::new(KEY);
    let client = CursorClient::with_transport(SecretString::new(KEY), Arc::new(fake));
    let models = run(client.models()).expect("models");
    assert_eq!(models, vec!["composer-2".to_owned()]);
}

#[test]
fn the_capability_table_is_the_one_in_the_spec() {
    let (_, adapter) = setup();
    assert_eq!(adapter.id(), "cursor");
    assert!(
        adapter
            .capabilities()
            .level(Capability::Followup)
            .is_available()
    );
}
