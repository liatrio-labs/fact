//! Behavior of the `mw` binary: version, help, stub commands, streams, exit codes, color.

use assert_cmd::Command;
use predicates::prelude::*;

const ESC: &str = "\u{1b}[";

const COMMANDS: &[&str] = &[
    "init",
    "validate",
    "plan",
    "apply",
    "status",
    "graph",
    "doctor",
    "retry",
    "cancel",
    "destroy",
    "secrets",
    "app",
    "auth",
    "explain",
    "schema",
    "completions",
    "run",
    "reconcile",
    "self",
];

const NESTED_COMMANDS: &[&str] = &[
    "secrets list",
    "secrets set",
    "secrets check",
    "app create",
    "app show",
    "app rotate-key",
    "auth login",
    "auth status",
    "auth logout",
    "run stage",
    "run signal",
    "self update",
];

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
fn version_prints_the_program_and_package_version() {
    let expected = format!("mw {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        mw().arg(flag)
            .assert()
            .success()
            .stdout(expected.clone())
            .stderr("");
    }
}

#[test]
fn help_lists_every_command_on_stdout() {
    for flag in ["--help", "-h"] {
        let output = mw()
            .arg(flag)
            .assert()
            .success()
            .stderr("")
            .get_output()
            .clone();
        let help = String::from_utf8(output.stdout).expect("help is UTF-8");
        for command in COMMANDS {
            assert!(
                help.contains(&format!("\n  {command} ")),
                "`mw {flag}` does not list `{command}`:\n{help}"
            );
        }
    }
}

#[test]
fn help_puts_the_main_loop_first() {
    let output = mw().arg("--help").output().expect("mw runs");
    let help = String::from_utf8(output.stdout).expect("help is UTF-8");
    let position = |command: &str| help.find(&format!("\n  {command} ")).expect(command);
    let loop_order = ["init", "validate", "plan", "apply", "status"].map(position);
    assert!(loop_order.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(loop_order[4] < position("graph"));
    assert!(loop_order[4] < position("run"));
}

#[test]
fn every_command_has_help_with_examples() {
    let paths: Vec<Vec<&str>> = COMMANDS
        .iter()
        .map(|command| vec![*command])
        .chain(NESTED_COMMANDS.iter().map(|path| path.split(' ').collect()))
        .collect();
    for path in paths {
        mw().args(&path)
            .arg("--help")
            .assert()
            .success()
            .stdout(
                predicate::str::contains("Usage: mw").and(predicate::str::contains("Examples:")),
            )
            .stderr("");
    }
}

#[test]
fn stubs_exit_one_with_nothing_on_stdout() {
    for args in [
        &["status"][..],
        &["validate", "--locked"],
        &["app", "rotate-key"],
        &["run", "signal"],
    ] {
        mw().args(args)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("is not yet implemented"));
    }
}

#[test]
fn json_mode_keeps_stdout_clean() {
    mw().args(["--json", "status"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(
            "`mw status` is not yet implemented",
        ));
}

#[test]
fn global_flags_work_before_and_after_the_command() {
    mw().args(["--dir", "x", "-q", "status", "--json", "-y"])
        .assert()
        .code(1);
    mw().args(["status", "--color", "never", "-C", "."])
        .assert()
        .code(1);
}

#[test]
fn bad_usage_exits_two() {
    mw().args(["plan", "--no-such-flag"])
        .assert()
        .code(2)
        .stdout("");
    mw().args(["-q", "-v", "plan"]).assert().code(2).stdout("");
    mw().args(["plan", "--item", "3"])
        .assert()
        .code(2)
        .stdout("");
    mw().args(["--color", "purple", "plan"])
        .assert()
        .code(2)
        .stdout("");
}

#[test]
fn no_arguments_shows_usage_and_exits_two() {
    mw().assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("Usage: mw"));
}

#[test]
fn a_misspelled_command_gets_a_suggestion() {
    mw().arg("stauts")
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains(
            "similar subcommand exists: 'status'",
        ));
}

#[test]
fn color_is_off_when_stdout_is_not_a_terminal() {
    mw().arg("--help")
        .assert()
        .stdout(predicate::str::contains(ESC).not());
    mw().arg("status")
        .assert()
        .stderr(predicate::str::contains(ESC).not());
}

#[test]
fn color_always_and_clicolor_force_turn_color_on() {
    mw().args(["--color", "always", "--help"])
        .assert()
        .stdout(predicate::str::contains(ESC));
    mw().args(["--color=always", "status"])
        .assert()
        .stderr(predicate::str::contains(ESC).and(predicate::str::contains("error")));
    mw().env("CLICOLOR_FORCE", "1")
        .arg("--help")
        .assert()
        .stdout(predicate::str::contains(ESC));
}

#[test]
fn no_color_and_color_never_turn_color_off() {
    mw().env("NO_COLOR", "1")
        .env("CLICOLOR_FORCE", "1")
        .arg("status")
        .assert()
        .stderr(predicate::str::contains(ESC).not());
    mw().args(["--color", "never", "--help"])
        .env("CLICOLOR_FORCE", "1")
        .assert()
        .stdout(predicate::str::contains(ESC).not());
    mw().args(["--color", "never", "status"])
        .env("CLICOLOR_FORCE", "1")
        .assert()
        .stderr(predicate::str::contains(ESC).not());
}

#[test]
fn environment_supplies_flag_values() {
    mw().env("MW_NO_INPUT", "1")
        .env("MW_OFFLINE", "true")
        .env("MW_DIR", "somewhere")
        .arg("status")
        .assert()
        .code(1);
}

#[test]
fn offline_blocks_auth_login_and_status_with_exit_seven() {
    for sub in ["login", "status"] {
        mw().args(["--offline", "auth", sub, "github"])
            .assert()
            .code(7)
            .stdout("")
            .stderr(predicate::str::contains("MW0707"));
    }
}

#[test]
fn auth_status_without_credentials_exits_four() {
    mw().env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "")
        .args(["auth", "status", "github"])
        .assert()
        .code(4)
        .stdout("")
        .stderr(predicate::str::contains("MW0701"));
}
