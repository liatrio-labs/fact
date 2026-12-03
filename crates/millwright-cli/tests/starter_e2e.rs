//! The starter factory, end to end through the `mw` binary and nothing else (slice 35):
//! `init`, `validate --strict`, `apply --skip-remote`, a second `apply` that changes nothing,
//! and `validate --strict --locked`. No network and no token. The live half of this check
//! runs in the nightly sandbox job.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;

const WORKFLOWS: &str = ".github/workflows";
const LOCK: &str = ".millwright/agents/millwright.lock";

#[expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; this is a helper of tests"
)]
fn project(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("starter-e2e-{name}"));
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join(".git")).expect("project directory");
    dir
}

fn mw(dir: &Path) -> Command {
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
        .current_dir(dir);
    command
}

fn apply(dir: &Path) -> assert_cmd::assert::Assert {
    mw(dir)
        .args(["--repo", "acme/web", "--yes", "apply", "--skip-remote"])
        .assert()
        .success()
}

/// Every file `apply` wrote, by path relative to the project, with its bytes.
#[expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; this is a helper of tests"
)]
fn written(dir: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut names = vec![LOCK.to_owned()];
    for entry in fs::read_dir(dir.join(WORKFLOWS)).expect("workflows directory") {
        let name = entry.expect("workflow entry").file_name();
        names.push(format!("{WORKFLOWS}/{}", name.to_string_lossy()));
    }
    for name in names {
        let body = fs::read_to_string(dir.join(&name)).expect("a written file");
        files.insert(name, body);
    }
    files
}

fn workflow_names(files: &BTreeMap<String, String>) -> Vec<&str> {
    files
        .keys()
        .filter_map(|path| path.strip_prefix(".github/workflows/"))
        .collect()
}

#[test]
fn each_starter_factory_goes_from_init_to_a_locked_deployment_without_the_network() {
    let cases: &[(&str, &[&str], &[&str])] = &[
        ("standard", &[], &["planner", "coder", "reviewer"]),
        (
            "standard",
            &["--agent", "claude", "--agent", "cursor"],
            &["planner", "coder", "reviewer"],
        ),
        (
            "code-review",
            &["--agent", "cursor", "--agent", "claude"],
            &["coder", "reviewer"],
        ),
        ("minimal", &[], &["coder"]),
        ("minimal", &["--agent", "cursor"], &["coder"]),
    ];
    for (index, (template, extra, stages)) in cases.iter().enumerate() {
        let dir = project(&format!("flow-{index}"));
        mw(&dir)
            .args(["--repo", "acme/web", "init", "--no-input", "--template"])
            .arg(template)
            .args(*extra)
            .assert()
            .success();
        mw(&dir)
            .args(["validate", "--strict"])
            .assert()
            .success()
            .stdout(predicate::str::starts_with(
                "validate: 0 errors, 0 warnings in ",
            ))
            .stderr("");

        apply(&dir);
        let first = written(&dir);
        let mut expected: Vec<String> = ["mw-reconcile.yml", "mw-signal.yml"]
            .iter()
            .map(|name| (*name).to_owned())
            .chain(stages.iter().map(|stage| format!("mw-stage-{stage}.yml")))
            .collect();
        expected.sort();
        assert_eq!(workflow_names(&first), expected, "{template} {extra:?}");

        apply(&dir).stdout(predicate::str::contains("No changes."));
        assert_eq!(
            written(&dir),
            first,
            "a second apply must not touch a file ({template} {extra:?})"
        );

        mw(&dir)
            .args(["validate", "--strict", "--locked"])
            .assert()
            .success()
            .stderr("");
    }
}

#[test]
fn an_edit_after_apply_fails_the_locked_check_until_apply_runs_again() {
    let dir = project("drift");
    mw(&dir)
        .args([
            "--repo",
            "acme/web",
            "init",
            "--no-input",
            "--template",
            "minimal",
        ])
        .assert()
        .success();
    apply(&dir);
    let before = written(&dir);

    let coder = dir.join(".millwright/agents/coder.md");
    let mut text = fs::read_to_string(&coder).expect("coder file");
    text.push_str("Run the tests before you open the pull request.\n");
    fs::write(&coder, text).expect("edit the coder");

    mw(&dir)
        .args(["validate", "--strict", "--locked"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("MW0615"));

    apply(&dir).stdout(predicate::str::contains("Plan: 0 to create, "));
    assert_ne!(written(&dir), before, "the lock follows the edit");
    mw(&dir)
        .args(["validate", "--strict", "--locked"])
        .assert()
        .success()
        .stderr("");
    apply(&dir).stdout(predicate::str::contains("No changes."));
}
