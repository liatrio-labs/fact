//! The starter factory against a real sandbox repository (slice 35). It is gated: it is ignored
//! unless run with `--ignored`, and it skips itself unless `FACT_SANDBOX_REPO` (`owner/name`) and
//! `FACT_SANDBOX_TOKEN` are set. Use a throwaway repository, such as `liatrio-labs/fact-sandbox-<id>`.
//!
//! The offline half is `starter_e2e.rs`. This half adds the one step that needs GitHub: `fact plan`
//! reads the sandbox and prints a `fact.plan/v1` document. `fact plan` never writes to a remote system.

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
    let repo = std::env::var("FACT_SANDBOX_REPO").ok()?;
    let token = std::env::var("FACT_SANDBOX_TOKEN").ok()?;
    repo.contains('/').then_some(Sandbox { repo, token })
}

fn project() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("starter-live");
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join(".git")).expect("project directory");
    dir
}

fn fact(dir: &Path, sandbox: &Sandbox) -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("fact"));
    command
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("CI")
        .env_remove("FACT_NO_INPUT")
        .env_remove("FACT_DIR")
        .env_remove("FACT_OFFLINE")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "")
        .env("GH_TOKEN", &sandbox.token)
        .env("FACT_REPO", &sandbox.repo)
        .current_dir(dir);
    command
}

#[test]
#[ignore = "needs a sandbox repository; run with --ignored and FACT_SANDBOX_REPO and FACT_SANDBOX_TOKEN"]
fn the_starter_factory_plans_against_a_real_repository() {
    let Some(sandbox) = sandbox() else {
        return;
    };
    let dir = project();
    fact(&dir, &sandbox)
        .args(["init", "--no-input", "--template", "standard"])
        .assert()
        .success();
    fact(&dir, &sandbox)
        .args(["validate", "--strict"])
        .assert()
        .success();

    let output = fact(&dir, &sandbox)
        .args(["plan", "--format", "json"])
        .output()
        .expect("fact plan runs");
    assert!(
        output.status.success(),
        "fact plan exited {:?}:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let document: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("fact plan printed one JSON document");
    assert_eq!(document["schema"], "fact.plan/v1", "{document}");
}
