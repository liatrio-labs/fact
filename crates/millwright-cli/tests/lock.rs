//! `millwright.lock` from the outside: `mw apply` writes it, and `mw validate --locked` fails
//! when the files have moved on from it. Everything here is offline.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use assert_cmd::Command;
use predicates::prelude::*;

fn mw(directory: &Path) -> Command {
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
        .env("PATH", "")
        .current_dir(directory);
    command
}

fn copy(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let to = target.join(entry.file_name());
        if entry.path().is_dir() {
            copy(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn factory() -> std::io::Result<PathBuf> {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let target = std::env::temp_dir().join("mw-lock").join(format!(
        "{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan/factory"),
        &target,
    )?;
    Ok(target)
}

fn apply(directory: &Path) {
    mw(directory)
        .args(["--repo", "acme/web", "--yes", "apply", "--skip-remote"])
        .assert()
        .success();
}

#[test]
fn without_a_lock_locked_fails_and_says_to_apply() {
    let directory = factory().expect("a copy of the fixture");
    mw(&directory)
        .args(["validate", "--locked"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("error[MW0614]"))
        .stderr(predicate::str::contains("run `mw apply`"));
    fs::remove_dir_all(directory).ok();
}

#[test]
fn after_apply_locked_passes_and_makes_no_request() {
    let directory = factory().expect("a copy of the fixture");
    apply(&directory);
    mw(&directory)
        .args(["--offline", "validate", "--locked"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings",
        ))
        .stderr("");
    fs::remove_dir_all(directory).ok();
}

#[test]
fn an_edit_to_a_file_fails_locked_and_names_the_file() {
    let directory = factory().expect("a copy of the fixture");
    apply(&directory);
    let coder = directory.join(".millwright/agents/coder.md");
    let text = fs::read_to_string(&coder).expect("the agent file");
    fs::write(&coder, format!("{text}\nAlso write a test.\n")).expect("edit the file");
    mw(&directory)
        .args(["validate", "--locked"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("error[MW0615]"))
        .stderr(predicate::str::contains("digests: coder.md"));
    apply(&directory);
    mw(&directory)
        .args(["validate", "--locked"])
        .assert()
        .success();
    fs::remove_dir_all(directory).ok();
}

const EXTRA: &str = "---
description: Summarize the finished task.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: MW_ANTHROPIC_API_KEY }
tools: [Read]
trigger: reviewer.done
limits: { timeout: 10m, max-turns: 10, budget: 1usd }
---
Summarize what happened.
";

#[test]
fn a_new_file_and_a_removed_file_are_named_with_the_graph() {
    let directory = factory().expect("a copy of the fixture");
    apply(&directory);
    let extra = directory.join(".millwright/agents/extra.md");
    fs::write(&extra, EXTRA).expect("add an agent");
    mw(&directory)
        .args(["validate", "--locked"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("new files: extra.md"))
        .stderr(predicate::str::contains("the flow graph changed"));
    apply(&directory);
    fs::remove_file(&extra).expect("remove the agent");
    mw(&directory)
        .args(["validate", "--locked"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("removed files: extra.md"))
        .stderr(predicate::str::contains("the flow graph changed"));
    fs::remove_dir_all(directory).ok();
}

#[test]
fn a_lock_that_is_not_toml_is_its_own_error() {
    let directory = factory().expect("a copy of the fixture");
    fs::write(
        directory.join(".millwright/agents/millwright.lock"),
        "this is = = not toml",
    )
    .expect("write the lock");
    mw(&directory)
        .args(["validate", "--locked"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("error[MW0616]"));
    fs::remove_dir_all(directory).ok();
}

#[test]
fn without_locked_a_missing_lock_is_not_a_finding() {
    let directory = factory().expect("a copy of the fixture");
    mw(&directory).arg("validate").assert().success().stderr("");
    fs::remove_dir_all(directory).ok();
}
