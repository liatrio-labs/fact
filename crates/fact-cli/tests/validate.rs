//! `fact validate` against the factory fixtures in `fact-config`.

use std::path::{Path, PathBuf};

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
        .env_remove("FACT_OFFLINE")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "");
    command
}

fn fixture(kind: &str, case: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fact-config/tests/fixtures/factories")
        .join(kind)
        .join(case)
}

#[test]
fn a_valid_factory_exits_zero_and_summarizes_on_stdout() {
    fact()
        .current_dir(fixture("valid", "every-key"))
        .arg("validate")
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings in 2 files (",
        ))
        .stderr("");
}

#[test]
fn an_invalid_factory_exits_three_with_the_finding_on_stderr() {
    fact()
        .current_dir(fixture("invalid", "mw0410-unknown-key"))
        .arg("validate")
        .assert()
        .code(3)
        .stdout(predicate::str::starts_with(
            "validate: 1 error, 0 warnings in 1 file (",
        ))
        .stderr(predicate::str::contains(
            "error[MW0410]: unknown agent key `profle`",
        ))
        .stderr(predicate::str::contains(" --> .fact/agents/coder.md:3:1"));
}

#[test]
fn github_format_prints_one_workflow_command_per_finding() {
    let output = fact()
        .current_dir(fixture("invalid", "mw0409-case-collision"))
        .args(["validate", "--format", "github"])
        .assert()
        .code(3)
        .stderr("")
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).expect("UTF-8");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(
        lines
            .iter()
            .all(|line| line.starts_with("::error file=.fact/agents/"))
    );
    assert!(lines.iter().all(|line| line.contains("title=MW0409")));
}

#[test]
fn json_is_one_document_with_the_schema_and_every_finding() {
    let output = fact()
        .current_dir(fixture("invalid", "mw0413-long-intent"))
        .args(["--json", "validate"])
        .assert()
        .code(3)
        .stderr("")
        .get_output()
        .clone();
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    assert_eq!(value["schema"], "fact.validate/v1");
    assert_eq!(value["fact_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["directory"], ".fact/agents");
    assert_eq!(value["files"], 1);
    assert_eq!(value["errors"], 1);
    assert_eq!(value["warnings"], 0);
    assert_eq!(value["diagnostics"][0]["code"], "MW0413");
    assert_eq!(value["diagnostics"][0]["location"]["line"], 3);
}

#[test]
fn a_missing_factory_directory_is_mw0423() {
    fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["validate", "--dir", "no-such-directory"])
        .assert()
        .code(3)
        .stdout(predicate::str::starts_with(
            "validate: 1 error, 0 warnings in 0 files (",
        ))
        .stderr(predicate::str::contains(
            "error[MW0423]: cannot read the factory directory",
        ));
}

#[test]
fn json_reports_a_missing_factory_directory_as_one_document() {
    let output = fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["--json", "validate", "--dir", "no-such-directory"])
        .assert()
        .code(3)
        .stderr("")
        .get_output()
        .clone();
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    assert_eq!(value["schema"], "fact.validate/v1");
    assert_eq!(value["directory"], "no-such-directory");
    assert_eq!(value["files"], 0);
    assert_eq!(value["errors"], 1);
    assert_eq!(value["diagnostics"][0]["code"], "MW0423");
}

#[test]
fn no_factory_directory_above_the_repository_is_mw0423() {
    let dir = std::env::temp_dir().join(format!("fact-no-factory-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let nested = dir.join("crates/app/tests");
    std::fs::create_dir_all(dir.join(".git")).expect("git marker");
    std::fs::create_dir_all(&nested).expect("nested directory");
    let output = fact()
        .current_dir(&nested)
        .args(["--json", "validate"])
        .assert()
        .code(3)
        .stderr("")
        .get_output()
        .clone();
    let _ = std::fs::remove_dir_all(&dir);
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    assert_eq!(value["diagnostics"][0]["code"], "MW0423");
    assert_eq!(value["directory"], ".fact/agents");
}

#[test]
fn flags_for_later_layers_exit_one_as_not_yet_implemented() {
    for flags in [
        &["validate", "--watch"][..],
        &["validate", "--format", "sarif"],
    ] {
        fact()
            .current_dir(fixture("valid", "minimal"))
            .args(flags)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("is not yet implemented"));
    }
}

#[test]
fn a_factory_with_shared_settings_counts_every_file() {
    fact()
        .current_dir(fixture("valid", "inheritance"))
        .arg("validate")
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings in 3 files (",
        ))
        .stderr("");
}

#[test]
fn a_missing_required_setting_names_the_inheritance_chain() {
    fact()
        .current_dir(fixture("invalid", "mw0407-no-provider"))
        .arg("validate")
        .assert()
        .code(3)
        .stderr(predicate::str::contains(
            "error[MW0407]: `coder` has no `provider` after inheritance",
        ))
        .stderr(predicate::str::contains(
            "checked, in order: built-in defaults, `defaults` in `_factory.md`, `coder.md`",
        ));
}

#[test]
fn a_problem_in_the_shared_file_points_at_that_file() {
    fact()
        .current_dir(fixture("invalid", "mw0414-outputs-in-defaults"))
        .args(["validate", "--format", "github"])
        .assert()
        .code(3)
        .stdout(predicate::str::contains(
            "file=.fact/agents/_factory.md,line=4,col=3",
        ));
}

#[test]
fn a_warning_alone_exits_zero_and_counts_the_warning() {
    fact()
        .current_dir(fixture("warnings", "mw0415-cursor-max-turns"))
        .arg("validate")
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 1 warning in 1 file (",
        ))
        .stderr(predicate::str::contains(
            "warning[MW0415]: `cursor` cannot enforce `limits.max-turns`",
        ));
}

#[test]
fn strict_fails_on_a_warning() {
    fact()
        .current_dir(fixture("warnings", "mw0415-cursor-max-turns"))
        .args(["validate", "--strict"])
        .assert()
        .code(3);
}

#[test]
fn a_span_in_an_inline_map_ends_at_the_value() {
    let output = fact()
        .current_dir(fixture("invalid", "mw0421-max-turns-not-a-number"))
        .args(["--json", "validate"])
        .assert()
        .code(3)
        .get_output()
        .clone();
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    let location = &value["diagnostics"][0]["location"];
    assert_eq!(value["diagnostics"][0]["code"], "MW0421");
    assert_eq!(location["column"], 22);
    assert_eq!(location["end_column"], 26);
}

#[test]
fn a_bounded_review_loop_with_limits_is_clean() {
    fact()
        .current_dir(fixture("valid", "review-loop"))
        .arg("validate")
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings in 4 files (",
        ))
        .stderr("");
}

#[test]
fn a_misspelled_trigger_names_the_closest_agent() {
    fact()
        .current_dir(fixture("invalid", "mw0402-unknown-agent"))
        .arg("validate")
        .assert()
        .code(3)
        .stderr(predicate::str::contains(
            "error[MW0402]: unknown agent `planer` in trigger",
        ))
        .stderr(predicate::str::contains(
            "did you mean `planner.done`? (.fact/agents/planner.md)",
        ));
}

#[test]
fn a_cycle_without_max_loops_fails_and_names_the_cycle() {
    fact()
        .current_dir(fixture("invalid", "mw0406-cycle-without-max-loops"))
        .arg("validate")
        .assert()
        .code(3)
        .stderr(predicate::str::contains(
            "trigger cycle coder → reviewer → coder has no `max-loops`",
        ));
}

#[test]
fn a_cycle_without_team_set_limits_warns_and_strict_fails() {
    fact()
        .current_dir(fixture("warnings", "mw0412-cycle-without-limits"))
        .arg("validate")
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 2 warnings in 3 files (",
        ));
    fact()
        .current_dir(fixture("warnings", "mw0412-cycle-without-limits"))
        .args(["validate", "--strict"])
        .assert()
        .code(3);
}

#[test]
fn rule_shows_only_the_findings_of_that_rule() {
    let lint = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fact-config/tests/fixtures/lint/mw-s001/fail-anyone-comments-and-web-fetch");
    let both = fact()
        .current_dir(&lint)
        .args(["--repo", "acme/web", "validate"])
        .assert()
        .code(3)
        .get_output()
        .clone();
    let both = String::from_utf8_lossy(&both.stderr).into_owned();
    assert!(
        both.contains("MW-S001") && both.contains("MW-S011"),
        "{both}"
    );

    fact()
        .current_dir(&lint)
        .args(["--repo", "acme/web", "validate", "--rule", "mw-s001"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("error[MW-S001]"))
        .stderr(predicate::str::contains("MW-S011").not())
        .stdout(predicate::str::starts_with(
            "validate: 1 error, 0 warnings in 2 files (",
        ));

    fact()
        .current_dir(&lint)
        .args(["--repo", "acme/web", "validate", "--rule", "MW-S011"])
        .assert()
        .success()
        .stderr(predicate::str::contains("warning[MW-S011]"))
        .stderr(predicate::str::contains("error[MW-S001]").not());

    fact()
        .current_dir(&lint)
        .args(["--repo", "acme/web", "validate", "--rule", "MW0402"])
        .assert()
        .success()
        .stderr(predicate::str::contains("MW-S001").not())
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings in 2 files (",
        ));
}

#[test]
fn an_unknown_rule_exits_two_and_suggests_the_closest() {
    fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["validate", "--rule", "MW0420"])
        .assert()
        .success();
    fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["validate", "--rule", "MW-S01"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("unknown rule `MW-S01`"))
        .stderr(predicate::str::contains("did you mean"));
}

#[test]
fn a_rule_filter_never_hides_a_factory_that_could_not_be_read() {
    fact()
        .current_dir(fixture("valid", "minimal"))
        .args(["validate", "--dir", "no-such-factory", "--rule", "MW0402"])
        .assert()
        .code(3)
        .stderr(predicate::str::contains("error[MW0423]"));
}
