//! `mw validate` and the org policy (layer 8): the policy file, `--policy`, `--ignore-policy`,
//! `--offline`, and the cache. The factories are the policy fixtures of `millwright-config`.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; these are helpers of tests"
)]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;

const OVER_CAP: &str = "invalid/mw0500-budget-over-cap";
const UNDER_CAP: &str = "valid/budget-below-the-cap";
const CACHE_ENTRY: &str = "acme_2f.github_2f_2fmillwright_2fpolicy.md";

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
        .env_remove("XDG_CACHE_HOME");
    command
}

fn factory(case: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../millwright-config/tests/fixtures/policy/evaluate")
        .join(case)
}

fn policy(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/policy")
        .join(name)
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("policy-{name}"));
    fs::remove_dir_all(&dir).ok();
    dir
}

fn cached(dir: &Path, text: &str, commit: &str) {
    let entry = dir.join("policy").join(CACHE_ENTRY);
    fs::create_dir_all(&entry).expect("cache directory");
    fs::write(entry.join("policy.md"), text).expect("cached policy");
    fs::write(entry.join("commit"), commit).expect("cached commit");
}

fn validate(case: &str, policy_file: &str) -> Command {
    let mut command = mw();
    command
        .current_dir(factory(case))
        .args(["--repo", "acme/web", "validate", "--policy"])
        .arg(policy(policy_file));
    command
}

fn json(command: &mut Command, code: i32) -> serde_json::Value {
    let output = command
        .arg("--format=json")
        .assert()
        .code(code)
        .get_output()
        .clone();
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
}

#[test]
fn a_rule_violation_is_an_error_with_the_policy_named() {
    validate(OVER_CAP, "cap.md")
        .assert()
        .code(3)
        .stdout(predicate::str::starts_with("validate: 1 error, 0 warnings"))
        .stderr(
            predicate::str::contains(
                "error[MW0500]: `coder` breaks policy rule acme-baseline/budget-cap",
            )
            .and(predicate::str::contains("at most 10usd allowed"))
            .and(predicate::str::contains("`agent.limits.budget` is 12usd")),
        );
}

#[test]
fn a_compliant_factory_passes() {
    validate(UNDER_CAP, "cap.md")
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings",
        ))
        .stderr("");
}

#[test]
fn json_reports_the_policy_that_was_applied() {
    let value = json(&mut validate(OVER_CAP, "cap.md"), 3);
    assert_eq!(value["policy"]["status"], "applied");
    assert_eq!(value["policy"]["name"], "acme-baseline");
    assert_eq!(value["errors"], 1);
    assert_eq!(value["diagnostics"][0]["code"], "MW0500");
}

#[test]
fn a_waiver_that_is_live_excuses_the_rule_and_is_reported() {
    let value = json(&mut validate(OVER_CAP, "cap-waived.md"), 0);
    assert_eq!(value["errors"], 0);
    assert_eq!(value["policy"]["waivers"][0]["rule"], "budget-cap");
    assert_eq!(value["policy"]["waivers"][0]["expires"], "2999-12-31");
    assert_eq!(
        value["policy"]["waivers"][0]["reason"],
        "Reviewed with #platform for the migration."
    );
}

#[test]
fn an_expired_waiver_is_an_error_and_the_rule_is_checked_again() {
    validate(OVER_CAP, "cap-waiver-expired.md")
        .assert()
        .code(3)
        .stdout(predicate::str::starts_with("validate: 2 errors"))
        .stderr(
            predicate::str::contains("error[MW0504]: the waiver of acme-baseline/budget-cap for acme/web expired on 2000-01-01")
                .and(predicate::str::contains("error[MW0500]")),
        );
}

#[test]
fn a_waiver_without_a_reason_fails_for_a_repository_the_policy_does_not_cover() {
    mw().current_dir(factory(UNDER_CAP))
        .args(["--repo", "other/web", "validate", "--policy"])
        .arg(policy("cap-waiver-without-reason.md"))
        .assert()
        .code(3)
        .stderr(predicate::str::contains(
            "error[MW0505]: a waiver has no reason",
        ));
}

#[test]
fn a_policy_file_with_a_typo_is_mw0501() {
    validate(UNDER_CAP, "misspelled.md")
        .assert()
        .code(3)
        .stderr(
            predicate::str::contains("error[MW0501]: unknown policy key `rulez`")
                .and(predicate::str::contains("did you mean `rules`?")),
        );
}

#[test]
fn a_warn_rule_passes_and_fails_only_with_strict() {
    validate(OVER_CAP, "cap-warning-only.md")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("validate: 0 errors, 1 warning"))
        .stderr(predicate::str::contains("warning[MW0500]"));
    validate(OVER_CAP, "cap-warning-only.md")
        .arg("--strict")
        .assert()
        .code(3);
}

#[test]
fn a_policy_that_does_not_cover_the_repository_adds_nothing() {
    let run = |repo: &str| {
        let mut command = mw();
        command
            .current_dir(factory(OVER_CAP))
            .args(["--repo", repo, "validate", "--policy"])
            .arg(policy("cap-acme-only.md"));
        command
    };
    assert_eq!(json(&mut run("acme/web"), 3)["policy"]["status"], "applied");
    assert_eq!(
        json(&mut run("other/web"), 0)["policy"]["status"],
        "not-covered"
    );
}

#[test]
fn ignore_policy_skips_the_layer_and_says_so() {
    mw().current_dir(factory(OVER_CAP))
        .args(["--repo", "acme/web", "validate", "--ignore-policy"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "--ignore-policy; the required check still applies",
        ));
    let mut command = mw();
    command.current_dir(factory(OVER_CAP)).args([
        "--repo",
        "acme/web",
        "validate",
        "--ignore-policy",
    ]);
    assert_eq!(json(&mut command, 0)["policy"]["status"], "ignored");
}

#[test]
fn a_missing_policy_file_is_a_warning_mw0502() {
    mw().current_dir(factory(UNDER_CAP))
        .args(["validate", "--policy", "no-such-policy.md"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "warning[MW0502]: cannot read the policy file",
        ));
}

#[test]
fn a_malformed_policy_location_is_a_warning_with_the_fix() {
    mw().current_dir(factory(UNDER_CAP))
        .args(["validate", "--policy", "acme//p.md"])
        .assert()
        .success()
        .stderr(
            predicate::str::contains("warning[MW0502]: cannot read the policy `acme//p.md`")
                .and(predicate::str::contains("owner/name//path")),
        );
}

#[test]
fn offline_with_no_cache_warns_and_strict_fails() {
    let cache = scratch("empty");
    let run = |strict: bool| {
        let mut command = mw();
        command
            .env("MW_CACHE_DIR", &cache)
            .current_dir(factory(UNDER_CAP))
            .args(["--repo", "acme/web", "--offline", "validate"]);
        if strict {
            command.arg("--strict");
        }
        command.assert()
    };
    run(false)
        .success()
        .stderr(predicate::str::contains("warning[MW0502]: cannot read the policy `acme/.github//millwright/policy.md`: mw is offline"));
    run(true).code(3);
}

#[test]
fn offline_evaluates_the_last_policy_mw_read() {
    let cache = scratch("seeded");
    cached(
        &cache,
        &fs::read_to_string(policy("cap.md")).expect("policy"),
        "3f2a91c\n",
    );
    let mut command = mw();
    command
        .env("MW_CACHE_DIR", &cache)
        .current_dir(factory(OVER_CAP))
        .args(["--repo", "acme/web", "--offline", "validate"]);
    let value = json(&mut command, 3);
    assert_eq!(value["policy"]["status"], "applied");
    assert_eq!(value["policy"]["commit"], "3f2a91c");
    assert_eq!(
        value["policy"]["source"],
        "acme/.github/millwright/policy.md"
    );
    assert_eq!(value["diagnostics"][0]["code"], "MW0500");
}

#[test]
fn online_without_a_reachable_policy_applies_none_and_stays_quiet() {
    let cache = scratch("online");
    mw().env("MW_CACHE_DIR", &cache)
        .current_dir(factory(OVER_CAP))
        .args(["--repo", "acme/web", "validate"])
        .assert()
        .success()
        .stderr("");
}

#[test]
fn the_policy_is_not_read_when_the_agent_files_already_fail() {
    let broken = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../millwright-config/tests/fixtures/factories/invalid/mw0401-no-agents");
    let mut command = mw();
    command
        .current_dir(broken)
        .args(["validate", "--policy"])
        .arg(policy("cap.md"));
    let value = json(&mut command, 3);
    assert_eq!(value["policy"]["status"], "skipped");
}
