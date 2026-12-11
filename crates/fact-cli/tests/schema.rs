//! `fact schema`: the JSON Schemas of agent-file and `_factory.md` frontmatter.

use std::fs;
use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::*;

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

fn committed(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema/v1")
        .join(file);
    fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn the_agent_schema_prints_the_committed_file() {
    fact()
        .args(["schema", "agent"])
        .assert()
        .success()
        .stdout(committed("agent.json"))
        .stderr("");
}

#[test]
fn the_factory_schema_prints_the_committed_file() {
    fact()
        .args(["schema", "factory"])
        .assert()
        .success()
        .stdout(committed("factory.json"))
        .stderr("");
}

#[test]
fn out_writes_both_files() {
    let dir = std::env::temp_dir().join(format!("fact-schema-{}", std::process::id()));
    fact()
        .args(["schema", "--out"])
        .arg(&dir)
        .assert()
        .success()
        .stdout(predicate::str::contains("agent.json"))
        .stdout(predicate::str::contains("factory.json"));
    let agent = fs::read_to_string(dir.join("agent.json")).expect("agent.json is written");
    let factory = fs::read_to_string(dir.join("factory.json")).expect("factory.json is written");
    fs::remove_dir_all(&dir).ok();
    assert_eq!(agent, committed("agent.json"));
    assert_eq!(factory, committed("factory.json"));
}

#[test]
fn a_schema_is_one_json_document() {
    let output = fact()
        .args(["schema", "agent"])
        .output()
        .expect("fact runs");
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("the schema is JSON");
    assert_eq!(value["additionalProperties"], false);
}

#[test]
fn naming_no_schema_is_a_usage_error() {
    fact()
        .arg("schema")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("<KIND>"));
}

#[test]
fn a_kind_and_out_cannot_be_combined() {
    fact()
        .args(["schema", "agent", "--out", "somewhere"])
        .assert()
        .code(2);
}
