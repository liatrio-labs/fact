//! The starter factory against a real sandbox repository (slice 35). It is gated: it is ignored
//! unless run with `--ignored`, and it skips itself unless `MW_SANDBOX_REPO` (`owner/name`) and
//! `MW_SANDBOX_TOKEN` are set. Use a throwaway repository, such as `liatrio-labs/mw-sandbox-<id>`.
//!
//! The offline half is `starter_e2e.rs`. This half adds the one step that needs GitHub: `mw plan`
//! reads the sandbox and prints a `mw.plan/v1` document. `mw plan` never writes to a remote system.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; these are helpers of tests"
)]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

struct Sandbox {
    repo: String,
    token: String,
}

fn sandbox() -> Option<Sandbox> {
    let repo = std::env::var("MW_SANDBOX_REPO").ok()?;
    let token = std::env::var("MW_SANDBOX_TOKEN").ok()?;
    repo.contains('/').then_some(Sandbox { repo, token })
}

fn project() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("starter-live");
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join(".git")).expect("project directory");
    dir
}

fn mw(dir: &Path, sandbox: &Sandbox) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("mw"));
    command
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("CI")
        .env_remove("MW_NO_INPUT")
        .env_remove("MW_DIR")
        .env_remove("MW_OFFLINE")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "")
        .env("GH_TOKEN", &sandbox.token)
        .env("MW_REPO", &sandbox.repo)
        .current_dir(dir);
    command
}

#[test]
#[ignore = "needs a sandbox repository; run with --ignored and MW_SANDBOX_REPO and MW_SANDBOX_TOKEN"]
fn the_starter_factory_plans_against_a_real_repository() {
    let Some(sandbox) = sandbox() else {
        return;
    };
    let dir = project();
    mw(&dir, &sandbox)
        .args(["init", "--no-input", "--template", "standard"])
        .assert()
        .success();
    mw(&dir, &sandbox)
        .args(["validate", "--strict"])
        .assert()
        .success();

    let output = mw(&dir, &sandbox)
        .args(["plan", "--format", "json"])
        .output()
        .expect("mw plan runs");
    assert!(
        output.status.success(),
        "mw plan exited {:?}:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("mw plan printed one JSON document");
    assert_eq!(document["schema"], "mw.plan/v1", "{document}");
}
