//! Human output stays within 100 columns, whether or not a terminal is attached.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

const LIMIT: usize = 100;

fn fact() -> Command {
    let mut command = Command::new(assert_cmd::cargo::cargo_bin!("fact"));
    command
        .env_remove("NO_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("CI")
        .env_remove("COLUMNS")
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

fn config_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fact-config/tests/fixtures")
}

/// Every directory two levels below `root`, in name order.
fn cases(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for group in sorted(root) {
        for case in sorted(&group) {
            if case.join(".fact").is_dir() {
                found.push(case);
            }
        }
    }
    found
}

fn sorted(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .collect()
        })
        .unwrap_or_default();
    paths.retain(|path| path.is_dir());
    paths.sort();
    paths
}

/// A line that quotes the user's file: the location arrow and the numbered source gutter.
/// fact cannot wrap what the user wrote.
fn quotes_a_file(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("--> ")
        || line.starts_with('|')
        || line.split_once(" |").is_some_and(|(number, _)| {
            !number.is_empty() && number.chars().all(|c| c.is_ascii_digit())
        })
}

fn too_wide(text: &str, limit: usize) -> Vec<String> {
    text.lines()
        .filter(|line| line.chars().count() > limit && !quotes_a_file(line))
        .map(|line| format!("{} columns: {line}", line.chars().count()))
        .collect()
}

fn run(directory: &Path, args: &[&str]) -> (String, String) {
    let output = fact()
        .arg("-C")
        .arg(directory)
        .args(["--repo", "acme/web"])
        .args(args)
        .assert()
        .get_output()
        .clone();
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn validate_output_fits_in_100_columns_for_every_lint_and_factory_fixture() {
    let root = config_fixtures();
    let mut directories = cases(&root.join("lint"));
    directories.extend(cases(&root.join("factories")));
    assert!(
        directories.len() > 40,
        "found {} fixtures",
        directories.len()
    );
    let mut wide = Vec::new();
    for directory in &directories {
        for flags in [
            &[][..],
            &["--visibility", "private"],
            &["--visibility", "public"],
        ] {
            let mut args = vec!["validate"];
            args.extend_from_slice(flags);
            let (out, err) = run(directory, &args);
            for line in too_wide(&out, LIMIT)
                .into_iter()
                .chain(too_wide(&err, LIMIT))
            {
                wide.push(format!("{} {flags:?}: {line}", directory.display()));
            }
        }
    }
    assert!(wide.is_empty(), "{}", wide.join("\n"));
}

#[test]
fn the_cases_the_recorder_found_fit_in_100_columns() {
    let lint = config_fixtures().join("lint");
    let mut wide = Vec::new();
    for (case, flags) in [
        ("mw-s001/fail-anyone-comments-and-web-fetch", vec![]),
        ("mw-s008/fail-no-gate", vec![]),
        ("mw-s001/pass-accepted", vec!["--visibility", "private"]),
    ] {
        let mut args = vec!["validate"];
        args.extend(flags);
        let (out, err) = run(&lint.join(case), &args);
        assert!(
            err.contains("MW-S") || err.contains("accepted risk"),
            "{case} printed no finding:\n{err}"
        );
        wide.extend(too_wide(&out, LIMIT));
        wide.extend(too_wide(&err, LIMIT));
    }
    assert!(wide.is_empty(), "{}", wide.join("\n"));
}

#[test]
fn doctor_output_fits_in_100_columns_offline() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/doctor");
    for directory in sorted(&fixtures) {
        let (out, err) = run(&directory, &["--offline", "doctor"]);
        let wide: Vec<String> = too_wide(&out, LIMIT)
            .into_iter()
            .chain(too_wide(&err, LIMIT))
            .collect();
        assert!(
            wide.is_empty(),
            "{}: {}",
            directory.display(),
            wide.join("\n")
        );
    }
}

#[test]
fn explain_output_fits_in_100_columns_for_every_code() {
    let mut wide = Vec::new();
    for info in fact_diag::all() {
        let output = fact()
            .args(["explain", info.id])
            .output()
            .expect("fact runs");
        let out = String::from_utf8_lossy(&output.stdout).into_owned();
        wide.extend(too_wide(&out, LIMIT));
    }
    assert!(wide.is_empty(), "{}", wide.join("\n"));
}

#[test]
fn columns_in_the_environment_narrows_the_output() {
    let directory = config_fixtures().join("lint/mw-s001/fail-anyone-comments-and-web-fetch");
    let output = fact()
        .env("COLUMNS", "70")
        .arg("-C")
        .arg(&directory)
        .args(["--repo", "acme/web", "validate"])
        .output()
        .expect("fact runs");
    let err = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        too_wide(&err, 70).is_empty(),
        "{}",
        too_wide(&err, 70).join("\n")
    );
}

#[test]
fn json_output_is_never_wrapped() {
    let directory = config_fixtures().join("lint/mw-s001/fail-anyone-comments-and-web-fetch");
    let (out, _) = run(&directory, &["validate", "--json"]);
    let value: serde_json::Value = serde_json::from_str(&out).expect("stdout is one JSON document");
    let note = value["diagnostics"][0]["notes"]
        .as_array()
        .and_then(|notes| {
            notes
                .iter()
                .filter_map(|n| n.as_str())
                .find(|n| n.len() > 100)
        });
    assert!(
        note.is_some(),
        "a note longer than 100 characters stays whole in JSON"
    );
}
