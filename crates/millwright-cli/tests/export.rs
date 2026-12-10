//! End-to-end CLI tests for `mw export ofs`.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::Value;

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
        .env_remove("MW_OFFLINE");
    command
}

#[test]
fn export_ofs_writes_valid_directory_and_json_summary() {
    let tmp = std::env::temp_dir().join(format!("mw-export-ofs-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);

    let output = mw()
        .current_dir(repo_root())
        .args(["export", "ofs", "--out", tmp.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .stderr("")
        .get_output()
        .clone();

    let json: Value = serde_json::from_slice(&output.stdout).expect("valid JSON output");
    assert_eq!(json["schema"], "mw.export.ofs/v1");
    assert_eq!(json["ofs_schema_version"], "0.1");
    assert_eq!(
        json["ofs_source_commit"],
        millwright_config::ofs::OFS_SOURCE_COMMIT
    );
    assert!(tmp.join("factory.yaml").is_file());
    assert!(tmp.join("workers/foreman/worker.md").is_file());
    assert!(tmp.join("automations/intake/automation.md").is_file());

    // Refuses to overwrite non-empty directory without --force.
    mw().current_dir(repo_root())
        .args(["export", "ofs", "--out", tmp.to_str().unwrap()])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("already exists and is not empty"));

    // Succeeds with --force and prints human summary.
    mw().current_dir(repo_root())
        .args(["export", "ofs", "--out", tmp.to_str().unwrap(), "--force"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Exported `millwright`"))
        .stdout(predicate::str::contains("x-millwright extensions:"))
        .stdout(predicate::str::contains(
            "not enforced by generic OFS runtimes:",
        ));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn export_ofs_exits_three_on_invalid_factory() {
    let invalid = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan/invalid");
    let tmp = std::env::temp_dir().join(format!("mw-export-ofs-invalid-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);

    mw().args([
        "-C",
        invalid.to_str().unwrap(),
        "export",
        "ofs",
        "--out",
        tmp.to_str().unwrap(),
    ])
    .assert()
    .code(3)
    .stdout("");

    assert!(!tmp.exists());
}
