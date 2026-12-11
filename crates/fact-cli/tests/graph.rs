//! `fact graph` against the factory fixtures in `fact-config`: every fixture in every format,
//! including the invalid edges of the graph-rule fixtures.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;

const FORMATS: [&str; 4] = ["text", "mermaid", "dot", "json"];

fn fact() -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("fact"));
    command
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("CI")
        .env_remove("FACT_NO_INPUT")
        .env_remove("FACT_DIR")
        .env_remove("FACT_REPO")
        .env_remove("FACT_OFFLINE");
    command
}

fn factories() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fact-config/tests/fixtures/factories")
}

fn fixture(kind: &str, case: &str) -> PathBuf {
    factories().join(kind).join(case)
}

fn cases(kind: &str) -> std::io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(factories().join(kind))?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    names.sort();
    Ok(names)
}

fn every_format(case_dir: &Path) -> std::io::Result<String> {
    let mut text = String::new();
    for format in FORMATS {
        let output = fact()
            .current_dir(case_dir)
            .args(["graph", "--format", format, "--settings"])
            .output()?;
        let _ = writeln!(
            text,
            "$ fact graph --format {format} --settings  (exit {})",
            output.status.code().unwrap_or(-1)
        );
        text.push_str(&String::from_utf8_lossy(&output.stdout));
        if !output.stderr.is_empty() {
            text.push_str("--- stderr\n");
            text.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        text.push('\n');
    }
    Ok(text)
}

fn snapshot_every_case(kind: &str) -> std::io::Result<()> {
    for case in cases(kind)? {
        let drawn = every_format(&fixture(kind, &case))?;
        insta::assert_snapshot!(format!("{kind}-{case}"), drawn);
    }
    Ok(())
}

#[test]
fn every_valid_fixture_is_drawn_in_every_format() {
    snapshot_every_case("valid").expect("the valid fixtures are drawn");
}

#[test]
fn every_warning_fixture_is_drawn_in_every_format() {
    snapshot_every_case("warnings").expect("the warning fixtures are drawn");
}

#[test]
fn every_invalid_fixture_is_drawn_in_every_format() {
    snapshot_every_case("invalid").expect("the invalid fixtures are drawn");
}

#[test]
fn a_graph_with_invalid_edges_draws_them_and_exits_three() {
    fact()
        .current_dir(fixture(
            "invalid",
            "mw0403-outcome-the-stage-cannot-produce",
        ))
        .args(["graph", "--format", "mermaid"])
        .assert()
        .code(3)
        .stdout(predicate::str::starts_with("flowchart LR\n"))
        .stdout(predicate::str::contains(
            "-.->|\"changes-requested (invalid)\"|",
        ))
        .stderr(predicate::str::contains("error[MW0403]"));
}

#[test]
fn a_layer_error_draws_no_graph() {
    fact()
        .current_dir(fixture("invalid", "mw0407-no-trigger"))
        .arg("graph")
        .assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains("error[MW0407]"));
}

#[test]
fn the_json_flag_selects_json_output() {
    fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["--json", "graph"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"schema\": \"fact.graph/v1\""))
        .stderr("");
}

#[test]
fn out_writes_the_graph_to_a_file() {
    let path = std::env::temp_dir().join(format!("fact-graph-{}.mmd", std::process::id()));
    fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["graph", "--format", "mermaid", "--out"])
        .arg(&path)
        .assert()
        .success()
        .stdout("");
    let written = fs::read_to_string(&path).expect("the file was written");
    fs::remove_file(&path).ok();
    assert!(written.starts_with("flowchart LR\n"), "{written}");
}

#[test]
fn a_piped_graph_keeps_long_lines_whole() {
    let long = "word ".repeat(60);
    let dir = std::env::temp_dir().join(format!("fact-graph-long-{}", std::process::id()));
    fs::create_dir_all(dir.join(".fact/agents")).expect("the directory is created");
    fs::write(
        dir.join(".fact/agents/_factory.md"),
        "---\nversion: 1\nname: demo\n---\n",
    )
    .expect("the factory is written");
    fs::write(
        dir.join(".fact/agents/coder.md"),
        format!(
            "---\ndescription: Do it.\nintent: {long}\nprovider: claude-code-action\ntrigger: intake\n---\nGo.\n"
        ),
    )
    .expect("the agent is written");
    let output = fact()
        .current_dir(&dir)
        .args(["graph", "--intent"])
        .output()
        .expect("fact runs");
    fs::remove_dir_all(&dir).ok();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains(long.trim_end()), "{text}");
}

#[test]
fn an_output_kind_without_max_allows_one_write() {
    let dir = std::env::temp_dir().join(format!("fact-graph-max-{}", std::process::id()));
    fs::create_dir_all(dir.join(".fact/agents")).expect("the directory is created");
    fs::write(
        dir.join(".fact/agents/_factory.md"),
        "---\nversion: 1\nname: demo\n---\n",
    )
    .expect("the factory is written");
    fs::write(
        dir.join(".fact/agents/coder.md"),
        "---\ndescription: Do it.\nprovider: claude-code-action\ntrigger: intake\noutputs:\n  comment: {}\n  add-labels:\n    labels: [bug]\n    max: 3\n---\nGo.\n",
    )
    .expect("the agent is written");
    let output = fact()
        .current_dir(&dir)
        .args(["--json", "graph"])
        .output()
        .expect("fact runs");
    fs::remove_dir_all(&dir).ok();
    let document: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the graph is JSON");
    assert_eq!(
        document["stages"][0]["outputs"],
        serde_json::json!({"comment": "1", "add-labels": "3"}),
        "{document}"
    );
}

#[test]
fn mermaid_declares_the_invalid_class_only_when_a_node_uses_it() {
    let valid = fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["graph", "--format", "mermaid"])
        .output()
        .expect("fact runs");
    assert!(
        !String::from_utf8_lossy(&valid.stdout).contains("classDef"),
        "a graph with no unknown stage declares no class"
    );
    fact()
        .current_dir(fixture("invalid", "mw0402-unknown-agent"))
        .args(["graph", "--format", "mermaid"])
        .assert()
        .stdout(predicate::str::contains(":::invalid\n"))
        .stdout(predicate::str::contains("classDef invalid "));
}
