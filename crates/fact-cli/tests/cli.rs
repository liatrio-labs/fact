//! Behavior of the `fact` binary: version, help, stub commands, streams, exit codes, color.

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
    "auth",
    "explain",
    "schema",
    "completions",
    "export",
    "run",
    "reconcile",
    "self",
];

const NESTED_COMMANDS: &[&str] = &[
    "secrets list",
    "secrets set",
    "secrets check",
    "auth login",
    "auth status",
    "auth logout",
    "run stage",
    "run signal",
    "run forward",
    "run token",
    "export ofs",
    "self update",
];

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
fn version_prints_the_program_and_package_version() {
    let expected = format!("fact {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        fact()
            .arg(flag)
            .assert()
            .success()
            .stdout(expected.clone())
            .stderr("");
    }
}

#[test]
fn help_lists_every_command_on_stdout() {
    for flag in ["--help", "-h"] {
        let output = fact()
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
                "`fact {flag}` does not list `{command}`:\n{help}"
            );
        }
    }
}

#[test]
fn help_puts_the_main_loop_first() {
    let output = fact().arg("--help").output().expect("fact runs");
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
        fact()
            .args(&path)
            .arg("--help")
            .assert()
            .success()
            .stdout(
                predicate::str::contains("Usage: fact").and(predicate::str::contains("Examples:")),
            )
            .stderr("");
    }
}

#[test]
fn stubs_exit_one_with_nothing_on_stdout() {
    for args in [&["destroy"][..], &["self", "update"]] {
        fact()
            .args(args)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("is not yet implemented"));
    }
}

#[test]
fn json_mode_keeps_stdout_clean() {
    fact()
        .args(["--json", "self", "update"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(
            "`fact self update` is not yet implemented",
        ));
}

#[test]
fn global_flags_work_before_and_after_the_command() {
    fact()
        .args(["--dir", "x", "-q", "destroy", "--json", "-y"])
        .assert()
        .code(1);
    fact()
        .args(["destroy", "--color", "never", "-C", "."])
        .assert()
        .code(1);
}

#[test]
fn bad_usage_exits_two() {
    fact()
        .args(["plan", "--no-such-flag"])
        .assert()
        .code(2)
        .stdout("");
    fact()
        .args(["-q", "-v", "plan"])
        .assert()
        .code(2)
        .stdout("");
    fact()
        .args(["plan", "--item", "3"])
        .assert()
        .code(2)
        .stdout("");
    fact()
        .args(["--color", "purple", "plan"])
        .assert()
        .code(2)
        .stdout("");
}

#[test]
fn no_arguments_shows_usage_and_exits_two() {
    fact()
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("Usage: fact"));
}

#[test]
fn a_misspelled_command_gets_a_suggestion() {
    fact()
        .arg("stauts")
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains(
            "similar subcommand exists: 'status'",
        ));
}

#[test]
fn color_is_off_when_stdout_is_not_a_terminal() {
    fact()
        .arg("--help")
        .assert()
        .stdout(predicate::str::contains(ESC).not());
    fact()
        .arg("destroy")
        .assert()
        .stderr(predicate::str::contains(ESC).not());
}

#[test]
fn color_always_and_clicolor_force_turn_color_on() {
    fact()
        .args(["--color", "always", "--help"])
        .assert()
        .stdout(predicate::str::contains(ESC));
    fact()
        .args(["--color=always", "destroy"])
        .assert()
        .stderr(predicate::str::contains(ESC).and(predicate::str::contains("error")));
    fact()
        .env("CLICOLOR_FORCE", "1")
        .arg("--help")
        .assert()
        .stdout(predicate::str::contains(ESC));
}

#[test]
fn no_color_and_color_never_turn_color_off() {
    fact()
        .env("NO_COLOR", "1")
        .env("CLICOLOR_FORCE", "1")
        .arg("destroy")
        .assert()
        .stderr(predicate::str::contains(ESC).not());
    fact()
        .args(["--color", "never", "--help"])
        .env("CLICOLOR_FORCE", "1")
        .assert()
        .stdout(predicate::str::contains(ESC).not());
    fact()
        .args(["--color", "never", "destroy"])
        .env("CLICOLOR_FORCE", "1")
        .assert()
        .stderr(predicate::str::contains(ESC).not());
}

#[test]
fn environment_supplies_flag_values() {
    fact()
        .env("FACT_NO_INPUT", "1")
        .env("FACT_OFFLINE", "true")
        .env("FACT_DIR", "somewhere")
        .arg("destroy")
        .assert()
        .code(1);
}

#[test]
fn offline_blocks_auth_login_and_status_with_exit_seven() {
    for sub in ["login", "status"] {
        fact()
            .args(["--offline", "auth", sub, "github"])
            .assert()
            .code(7)
            .stdout("")
            .stderr(predicate::str::contains("MW0707"));
    }
}

#[test]
fn auth_status_without_credentials_exits_four() {
    fact()
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "")
        .args(["auth", "status", "github"])
        .assert()
        .code(4)
        .stdout("")
        .stderr(predicate::str::contains("MW0701"));
}

#[test]
fn run_forward_outside_a_job_exits_two_and_names_the_event_variable() {
    fact()
        .args(["run", "forward", "--home", "acme/factory"])
        .env_remove("GITHUB_EVENT_NAME")
        .env_remove("GITHUB_EVENT_PATH")
        .assert()
        .code(2)
        .stdout("")
        .stderr(
            predicates::str::contains("MW0901")
                .and(predicates::str::contains("GITHUB_EVENT_NAME is not set")),
        );
}
