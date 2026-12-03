//! Dogfood tests against `.millwright/agents/` at the repository root (slice 38).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use assert_cmd::Command;
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_adapters::issues::GitHubIssues;
use millwright_adapters::{
    CoordinationProvider, Handoff, RunCx, SecretString, Stage, StageMarker, StageStatus, TaskId,
};
use millwright_config::discover::{is_markdown, read_factory_dir};
use millwright_config::inherit::{Plain, Value};
use millwright_config::lint::Context as LintContext;
use millwright_config::plan::FactoryShape;
use millwright_config::resolve_with;
use millwright_run::TaskRecord;
use millwright_run::phase::{Outcome, Phase, PhaseEvent, PhaseStep, step};
use millwright_run::signal::{
    Command as MwCommand, Context as SignalContext, Gate, Incoming, Permission, Person, WaitFor,
    decide,
};
use millwright_run::status::{Status, TaskEvent, next_status};
use millwright_run::time::format_utc;
use millwright_testkit::github::FakeGitHub;
use predicates::prelude::*;

const BOT: &str = "millwright-factory[bot]";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn mw() -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("mw"));
    command
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("CI")
        .env_remove("MW_NO_INPUT")
        .env_remove("MW_DIR")
        .env_remove("MW_REPO")
        .env_remove("MW_OFFLINE")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "");
    command
}

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "mw-dogfood-{}-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn versionless(text: &str) -> String {
    text.replace(
        &format!("with: {{ version: {} }}", env!("CARGO_PKG_VERSION")),
        "with: { version: [version] }",
    )
}

#[test]
fn dogfood_factory_validates_strict_and_locked() {
    for extra in [
        &[][..],
        &["--visibility", "private"],
        &["--visibility", "public"],
    ] {
        let mut args = vec!["validate", "--strict", "--locked"];
        args.extend_from_slice(extra);
        mw().current_dir(repo_root())
            .args(args)
            .assert()
            .success()
            .stdout(predicate::str::starts_with(
                "validate: 0 errors, 0 warnings in 5 files (",
            ))
            .stderr("");
    }
}

#[test]
fn dogfood_graph_renders_expected_flow() {
    let output = mw()
        .current_dir(repo_root())
        .arg("graph")
        .assert()
        .success()
        .stderr("")
        .get_output()
        .clone();
    let text = String::from_utf8(output.stdout).expect("UTF-8");
    insta::assert_snapshot!("dogfood-graph", text);

    let json_output = mw()
        .current_dir(repo_root())
        .args(["graph", "--format", "json"])
        .assert()
        .success()
        .stderr("")
        .get_output()
        .clone();
    let value: serde_json::Value =
        serde_json::from_slice(&json_output.stdout).expect("valid graph JSON");
    assert_eq!(value["stages"].as_array().map(Vec::len), Some(3));
    let edges = value["edges"].as_array().expect("edges array");
    assert!(
        edges.iter().any(|edge| {
            edge["from"] == "reviewer"
                && edge["outcome"] == "changes-requested"
                && edge["to"] == "coder"
                && edge["max_loops"] == 2
        }),
        "expected reviewer.changes-requested -> coder edge with max_loops=2: {edges:?}"
    );
}

#[test]
fn dogfood_apply_skip_remote_matches_lock_and_generates_valid_workflows() {
    let dir = scratch("apply");
    let _ = fs::remove_dir_all(&dir);
    let agents_dst = dir.join(".millwright/agents");
    fs::create_dir_all(dir.join(".git")).expect(".git dir");
    fs::create_dir_all(&agents_dst).expect("agents dir");

    let agents_src = repo_root().join(".millwright/agents");
    for entry in fs::read_dir(&agents_src).expect("read .millwright/agents") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        if name.to_str().is_some_and(is_markdown) {
            fs::copy(entry.path(), agents_dst.join(name)).expect("copy md");
        }
    }

    mw().current_dir(&dir)
        .args([
            "--repo",
            "liatrio-labs/millwright",
            "--yes",
            "apply",
            "--skip-remote",
        ])
        .assert()
        .success();

    let committed_lock =
        fs::read_to_string(agents_src.join("millwright.lock")).expect("read committed lock");
    let generated_lock =
        fs::read_to_string(agents_dst.join("millwright.lock")).expect("read generated lock");
    assert_eq!(
        generated_lock, committed_lock,
        "committed millwright.lock must match `mw apply --skip-remote`"
    );

    let mut workflows = Vec::new();
    for entry in fs::read_dir(dir.join(".github/workflows")).expect("workflows dir") {
        let entry = entry.expect("workflow entry");
        workflows.push((
            entry.file_name().to_string_lossy().into_owned(),
            fs::read_to_string(entry.path()).expect("read workflow"),
        ));
    }
    workflows.sort();
    let names: Vec<&str> = workflows.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "mw-reconcile.yml",
            "mw-signal.yml",
            "mw-stage-coder.yml",
            "mw-stage-planner.yml",
            "mw-stage-reviewer.yml",
        ]
    );

    let mut rendered = String::new();
    for (file, body) in workflows {
        let _ = writeln!(rendered, "=== {file}");
        rendered.push_str(&versionless(&body));
    }
    insta::assert_snapshot!("dogfood-workflows", rendered);

    let second = mw()
        .current_dir(&dir)
        .args([
            "--repo",
            "liatrio-labs/millwright",
            "--yes",
            "apply",
            "--skip-remote",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let second_out = String::from_utf8(second.stdout).expect("UTF-8");
    assert!(
        second_out.contains("Nothing to change") || second_out.contains("No changes"),
        "expected no-op second apply, got:\n{second_out}"
    );

    let _ = fs::remove_dir_all(&dir);
}

fn to_stage_status(status: Status) -> StageStatus {
    match status {
        Status::Queued => StageStatus::Queued,
        Status::Running => StageStatus::Running,
        Status::Waiting => StageStatus::Waiting,
        Status::Failed => StageStatus::Failed,
        Status::Paused => StageStatus::Paused,
        Status::Done => StageStatus::Done,
        Status::Closed => StageStatus::Closed,
    }
}

fn person(login: &str, permission: Permission) -> Person {
    Person {
        login: login.to_owned(),
        permission,
        approver: true,
    }
}

fn make_signal_cx<'a>(
    stages: &'a [&'a str],
    now: u64,
    gate: Option<&'a Gate>,
) -> SignalContext<'a> {
    SignalContext {
        factory: "millwright",
        item: "liatrio-labs/millwright#101",
        intake_stage: "planner",
        stages,
        queue_intake: false,
        gate,
        rejected_routes: false,
        changes_routes: false,
        now,
        target: millwright_run::Target::Home,
        starts: &[],
    }
}

fn drive_ok<T, E: std::fmt::Display>(future: impl std::future::Future<Output = Result<T, E>>) -> T {
    let Ok(inner) = block_on(future) else {
        unreachable!("test runtime failed");
    };
    match inner {
        Ok(value) => value,
        Err(error) => unreachable!("provider failed: {error}"),
    }
}

fn persist_state(issues: &GitHubIssues, cx: &RunCx, task_id: &TaskId, record: &TaskRecord) {
    drive_ok(issues.write_record(cx, task_id, record));
    drive_ok(issues.set_stage(
        cx,
        task_id,
        &StageMarker {
            stage: Stage::new(&record.stage),
            status: to_stage_status(record.status),
        },
    ));
}

fn advance_stage(
    record: &mut TaskRecord,
    outcome: &str,
    attempts: u32,
    summary: &str,
    next_stage: &str,
    next_phase: Phase,
    next_status_value: Status,
) {
    {
        let stage_rec = record.current_mut();
        stage_rec.outcome = Some(outcome.to_owned());
        stage_rec.attempts = attempts;
        stage_rec.summary = Some(summary.to_owned());
    }
    next_stage.clone_into(&mut record.stage);
    record.phase = Some(next_phase);
    record.status = next_status_value;
    record.attempt = 1;
}

fn setup_fake_factory() -> (Vec<String>, FactoryShape, FakeGitHub, GitHubIssues) {
    let dir = repo_root().join(".millwright/agents");
    let files = match read_factory_dir(&dir, ".millwright/agents") {
        Ok(files) => files,
        Err(error) => unreachable!("read dogfood factory: {error}"),
    };
    let resolved = resolve_with(&files, &LintContext::default());
    assert_eq!(resolved.report.errors(), 0);
    let Some(shape) = resolved.shape else {
        unreachable!("factory shape");
    };
    let stage_names: Vec<String> = shape.agents.iter().map(|agent| agent.id.clone()).collect();
    assert_eq!(stage_names, vec!["planner", "coder", "reviewer"]);

    let fake = FakeGitHub::new("liatrio-labs", "millwright");
    fake.set_factory_login(BOT);
    fake.put_issue(101, "Add dogfood verification");
    fake.put_role("alice", "write");
    fake.put_role("casey", "maintain");

    let token = format!("ghp_{}", "FAKE0000000000000000000000000000000");
    let client = GitHubClient::with_transport(SecretString::new(token), Arc::new(fake.clone()));
    let flow = resolved
        .agents
        .iter()
        .map(|agent| {
            let desc = match agent.get("description").map(|s| &s.value) {
                Some(Value::Plain(Plain::Text(text))) => text.clone(),
                _ => String::new(),
            };
            (agent.id.clone(), desc)
        })
        .collect();
    let issues = GitHubIssues::new(client, "liatrio-labs", "millwright", BOT).with_flow(flow);
    (stage_names, shape, fake, issues)
}

fn run_planner_stage(
    issues: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    stages: &[&str],
) -> TaskRecord {
    let d1 = decide(
        None,
        &Incoming::Intake {
            by: person("alice", Permission::Write),
        },
        &make_signal_cx(stages, 1_800_000_000, None),
    );
    let Some(mut record) = d1.record else {
        unreachable!("intake record");
    };
    assert_eq!(
        (record.stage.as_str(), record.status),
        ("planner", Status::Running)
    );
    persist_state(issues, cx, task_id, &record);
    assert_eq!(
        step(
            Phase::HooksBefore,
            PhaseEvent::HooksPassed {
                cooldown_over: true
            }
        ),
        Ok(PhaseStep::Enter(Phase::Agent))
    );
    assert_eq!(
        step(
            Phase::HooksAfter,
            PhaseEvent::AfterHooksDone {
                approval_after: false
            }
        ),
        Ok(PhaseStep::Finish(Outcome::Agent))
    );
    drive_ok(issues.post_handoff(
        cx,
        task_id,
        &Handoff {
            stage: Stage::new("planner"),
            attempt: 1,
            body: "Goal: verify dogfood flow.".to_owned(),
        },
    ));
    let Ok(wait_status) = next_status(Some(record.status), TaskEvent::GateReached) else {
        unreachable!("waiting");
    };
    advance_stage(
        &mut record,
        "done",
        1,
        "Spec posted",
        "coder",
        Phase::start(true),
        wait_status,
    );
    record.log(&format_utc(1_800_000_060), "stage", "planner.done -> coder");
    persist_state(issues, cx, task_id, &record);
    record
}

fn run_coder_review_loop(
    issues: &GitHubIssues,
    cx: &RunCx,
    task_id: &TaskId,
    stages: &[&str],
    record: &mut TaskRecord,
) {
    let before_gate = Gate {
        wait_for: WaitFor::Command,
        min_role: Permission::Write,
    };
    assert_eq!(MwCommand::parse("/mw approve"), Some(MwCommand::Approve));
    let approved = decide(
        Some(record),
        &Incoming::Comment {
            by: person("casey", Permission::Maintain),
            trusted: true,
            body: "/mw approve".to_owned(),
        },
        &make_signal_cx(stages, 1_800_000_120, Some(&before_gate)),
    );
    assert!(approved.retrigger);
    let Some(next) = approved.record else {
        unreachable!("approved record");
    };
    *record = next;
    assert_eq!(record.phase, Some(Phase::ApprovalBefore));
    assert_eq!(
        step(Phase::ApprovalBefore, PhaseEvent::Approved),
        Ok(PhaseStep::Enter(Phase::HooksBefore))
    );
    record.phase = Some(Phase::HooksBefore);
    record.current_mut().branch = Some("mw/101-add-dogfood-verification".to_owned());
    advance_stage(
        record,
        "done",
        1,
        "Opened draft PR #1",
        "reviewer",
        Phase::start(false),
        Status::Running,
    );
    advance_stage(
        record,
        "changes-requested",
        1,
        "Add edge case test",
        "coder",
        Phase::start(false),
        Status::Running,
    );
    record.attempt = 2;
    advance_stage(
        record,
        "done",
        2,
        "Updated PR #1",
        "reviewer",
        Phase::ApprovalAfter,
        Status::Waiting,
    );
    record.current_mut().attempts = 2;
    record.current_mut().summary = Some("Approved PR #1".to_owned());
    persist_state(issues, cx, task_id, record);
}

#[test]
fn dogfood_factory_replay_delivers_merged_pr_against_fake_github() {
    let (stage_names, shape, _fake, issues) = setup_fake_factory();
    let stages: Vec<&str> = stage_names.iter().map(String::as_str).collect();
    let coder = shape
        .agents
        .iter()
        .find(|a| a.id == "coder")
        .expect("coder");
    let reviewer = shape
        .agents
        .iter()
        .find(|a| a.id == "reviewer")
        .expect("reviewer");
    assert_eq!(
        coder.gate_before.as_ref().map(|g| g.wait_for.as_str()),
        Some("command")
    );
    assert_eq!(
        reviewer.gate_after.as_ref().map(|g| g.wait_for.as_str()),
        Some("pr-merged")
    );

    let cx = RunCx::factory();
    let task_id = TaskId::new("101");
    let mut record = run_planner_stage(&issues, &cx, &task_id, &stages);
    run_coder_review_loop(&issues, &cx, &task_id, &stages, &mut record);

    let merge_gate = Gate {
        wait_for: WaitFor::PrMerged,
        min_role: Permission::Write,
    };
    let d7 = decide(
        Some(&record),
        &Incoming::PrMerged,
        &make_signal_cx(&stages, 1_800_000_300, Some(&merge_gate)),
    );
    let Some(mut final_record) = d7.record else {
        unreachable!("pr-merged decision record");
    };
    assert!(d7.retrigger);
    assert_eq!(final_record.status, Status::Running);
    assert_eq!(
        step(Phase::ApprovalAfter, PhaseEvent::Approved),
        Ok(PhaseStep::Finish(Outcome::Done))
    );
    let Ok(done_status) = next_status(
        Some(final_record.status),
        TaskEvent::Completed {
            triggers_file: false,
        },
    ) else {
        unreachable!("done transition");
    };
    final_record.status = done_status;
    final_record.phase = None;
    persist_state(&issues, &cx, &task_id, &final_record);

    let Some(persisted) = drive_ok(issues.record(&cx, &task_id)) else {
        unreachable!("persisted record exists");
    };
    assert_eq!(persisted.status, Status::Done);
    assert!(persisted.stages.contains_key("planner"));
    assert!(persisted.stages.contains_key("coder"));
    assert!(persisted.stages.contains_key("reviewer"));

    let task = drive_ok(issues.task(&cx, &task_id));
    assert!(task.labels.contains("mw:done"));
    assert_eq!(
        task.stage,
        Some(StageMarker {
            stage: Stage::new("reviewer"),
            status: StageStatus::Done,
        })
    );
}
