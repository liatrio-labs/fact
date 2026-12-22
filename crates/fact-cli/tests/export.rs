//! End-to-end CLI tests for `fact export ofs`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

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

#[test]
fn export_ofs_writes_valid_directory_and_json_summary() {
    let tmp = std::env::temp_dir().join(format!("fact-export-ofs-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);

    let output = fact()
        .current_dir(repo_root())
        .args(["export", "ofs", "--out", tmp.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .stderr("")
        .get_output()
        .clone();

    let json: Value = serde_json::from_slice(&output.stdout).expect("valid JSON output");
    assert_eq!(json["schema"], "fact.export.ofs/v1");
    assert_eq!(json["ofs_schema_version"], "0.1");
    assert_eq!(json["stages"], 3);
    let files = json["files"].as_array().expect("manifest");
    let paths: BTreeSet<_> = files.iter().map(|v| v.as_str().expect("path")).collect();
    assert_eq!(files.len(), paths.len());
    assert_eq!(paths.len(), 9);
    assert!(paths.iter().all(|path| tmp.join(path).is_file()));
    assert_eq!(
        json["ofs_source_commit"],
        fact_config::ofs::OFS_SOURCE_COMMIT
    );
    assert!(tmp.join("factory.yaml").is_file());
    assert!(tmp.join("workers/foreman/worker.md").is_file());
    assert!(tmp.join("automations/intake/automation.md").is_file());

    // Refuses to overwrite non-empty directory without --force.
    fact()
        .current_dir(repo_root())
        .args(["export", "ofs", "--out", tmp.to_str().unwrap()])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("already exists and is not empty"));

    // Succeeds with --force and prints human summary.
    fact()
        .current_dir(repo_root())
        .args(["export", "ofs", "--out", tmp.to_str().unwrap(), "--force"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Exported `fact`"))
        .stdout(predicate::str::contains("x-fact extensions:"))
        .stdout(predicate::str::contains(
            "not enforced by generic OFS runtimes:",
        ));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn export_name_conflicts_leave_the_destination_untouched() -> std::io::Result<()> {
    for (first, second, force) in [
        ("start", "stage-start", true),
        ("end", "stage-end", false),
        ("foreman", "stage-foreman", true),
        ("foreman", "fact-foreman", false),
    ] {
        let root =
            std::env::temp_dir().join(format!("fact-export-{second}-{}", std::process::id()));
        fs::create_dir(&root)?;
        let agents = root.join(".fact/agents");
        fs::create_dir_all(&agents)?;
        for (id, trigger) in [
            (first, "intake".to_owned()),
            (second, format!("{first}.done")),
        ] {
            fs::write(
                agents.join(format!("{id}.md")),
                format!(
                    "---\ndescription: Run {id}.\nprovider: claude-code-action\ntrigger: {trigger}\n---\nPrompt for {id}.\n"
                ),
            )?;
        }
        let out = root.join("out");
        if force {
            fs::create_dir(&out)?;
            fs::write(out.join("old.txt"), b"keep me")?;
            fs::write(out.join("factory.yaml"), b"previous export")?;
        }
        for json in [false, true] {
            let mut command = fact();
            command
                .current_dir(&root)
                .args(["export", "ofs", "--out", "out"]);
            if force {
                command.arg("--force");
            }
            if json {
                command.arg("--json");
            }
            command
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicate::str::contains(format!("`{first}`")))
                .stderr(predicate::str::contains(format!("`{second}`")));
            if force {
                assert_eq!(fs::read_dir(&out)?.count(), 2);
                assert_eq!(fs::read(out.join("old.txt"))?, b"keep me");
                assert_eq!(fs::read(out.join("factory.yaml"))?, b"previous export");
            } else {
                assert!(!out.exists());
            }
        }
        fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[test]
fn a_write_failure_does_not_print_a_success_manifest() -> std::io::Result<()> {
    let out = std::env::temp_dir().join(format!("fact-export-write-error-{}", std::process::id()));
    fs::create_dir(&out)?;
    fs::create_dir(out.join("factory.yaml"))?;
    fact()
        .current_dir(repo_root())
        .args(["export", "ofs", "--force", "--json", "--out"])
        .arg(&out)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("could not write"));
    assert!(out.join("automations/intake/automation.md").is_file());
    fs::remove_dir_all(out)
}

#[test]
fn export_ofs_exits_three_on_invalid_factory() {
    let invalid = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan/invalid");
    let tmp = std::env::temp_dir().join(format!("fact-export-ofs-invalid-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);

    fact()
        .args([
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
