//! The eval gate of the release workflow: the command it runs passes on the committed corpus, fails
//! when the baseline asks for more than the run gives, and `publish` waits for it.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; test helpers use expect"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

fn release_workflow() -> Value {
    let text = fs::read_to_string(repo_root().join(".github/workflows/release.yml"))
        .expect("read release.yml");
    serde_saphyr::from_str(&text).expect("parse release.yml")
}

fn gate_arguments() -> Vec<String> {
    let workflow = release_workflow();
    let steps = workflow["jobs"]["evals"]["steps"]
        .as_array()
        .expect("steps of the evals job");
    let command = steps
        .iter()
        .filter_map(|step| step["run"].as_str())
        .find(|run| run.contains("millwright-evals"))
        .expect("a step that runs millwright-evals");
    let (_, arguments) = command.split_once(" -- ").expect("arguments after `--`");
    arguments.split_whitespace().map(str::to_owned).collect()
}

fn run_gate(directory: &Path, arguments: &[String]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mw-evals"))
        .current_dir(directory)
        .args(arguments)
        .output()
        .expect("run mw-evals")
}

fn without_report(arguments: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut skip = false;
    for argument in arguments {
        if skip {
            skip = false;
        } else if argument == "--out" {
            skip = true;
        } else {
            kept.push(argument.clone());
        }
    }
    kept
}

#[test]
fn the_release_gate_runs_the_full_suite_against_the_committed_baseline() {
    let arguments = gate_arguments();
    let joined = arguments.join(" ");
    assert!(joined.contains("--suite full"), "{joined}");
    assert!(
        joined.contains("--baseline evals/baseline.json"),
        "{joined}"
    );
    assert!(
        !joined.contains("--no-judge"),
        "the gate must score with the judge: {joined}"
    );
    assert!(
        !joined.contains("--write-baseline"),
        "the gate must not rewrite the baseline: {joined}"
    );

    let output = run_gate(&repo_root(), &without_report(&arguments));
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("mw-evals (full)"), "{stdout}");
    assert!(stdout.contains("baseline   ok (0 regressions)"), "{stdout}");
}

#[test]
fn the_release_gate_fails_when_the_baseline_has_a_stage_the_run_does_not_cover() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let mut baseline: Value = serde_json::from_str(
        &fs::read_to_string(repo_root().join("evals/baseline.json")).expect("read baseline"),
    )
    .expect("parse baseline");
    let coder = baseline["stages"]["coder"].clone();
    baseline["stages"]["ghost"] = coder;
    let path = scratch.path().join("baseline.json");
    fs::write(
        &path,
        serde_json::to_string_pretty(&baseline).expect("serialise baseline"),
    )
    .expect("write baseline");

    let mut arguments = without_report(&gate_arguments());
    let position = arguments
        .iter()
        .position(|argument| argument == "--baseline")
        .expect("--baseline");
    arguments[position + 1] = path.to_string_lossy().into_owned();
    let output = run_gate(&repo_root(), &arguments);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a regression must fail the gate: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("baseline   regressed (1 regressions)")
    );
}

#[test]
fn the_release_gate_fails_when_the_baseline_asks_for_a_better_judge_score_than_the_run_gives() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let mut baseline: Value = serde_json::from_str(
        &fs::read_to_string(repo_root().join("evals/baseline.json")).expect("read baseline"),
    )
    .expect("parse baseline");
    baseline["stages"]["planner"]["mean_judge_score"] = Value::from(1.0);
    let path = scratch.path().join("baseline.json");
    fs::write(
        &path,
        serde_json::to_string_pretty(&baseline).expect("serialise baseline"),
    )
    .expect("write baseline");

    let mut arguments = without_report(&gate_arguments());
    let position = arguments
        .iter()
        .position(|argument| argument == "--baseline")
        .expect("--baseline");
    arguments[position + 1] = path.to_string_lossy().into_owned();
    let output = run_gate(&repo_root(), &arguments);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a judge score drop must fail the gate: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("baseline   regressed (1 regressions)")
    );
}

#[test]
fn publish_waits_for_the_eval_gate_and_the_gate_holds_no_write_permission() {
    let workflow = release_workflow();
    let needs: Vec<&str> = workflow["jobs"]["publish"]["needs"]
        .as_array()
        .expect("needs of publish")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        needs.contains(&"evals"),
        "publish must need the evals job: {needs:?}"
    );

    let gate = &workflow["jobs"]["evals"];
    let permissions = gate["permissions"]
        .as_object()
        .expect("permissions of the evals job");
    assert_eq!(permissions.len(), 1, "{permissions:?}");
    assert_eq!(permissions["contents"], "read");
    let text = serde_json::to_string(gate).expect("serialise the evals job");
    assert!(!text.contains("secrets."), "the eval gate needs no secret");
    assert!(!text.contains("GH_TOKEN"), "the eval gate needs no token");
}
