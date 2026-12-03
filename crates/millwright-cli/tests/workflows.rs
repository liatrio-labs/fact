//! The generated workflows for every valid factory fixture: byte-identical snapshots, a
//! permission check per fixture (`MW-S012`: no job holds more than the stage's computed set),
//! and a second apply that finds nothing to change.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use assert_cmd::Command;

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
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env("PATH", "");
    command
}

fn config_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../millwright-config/tests/fixtures/factories")
}

fn cli_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/plan")
}

/// Every valid factory: the configuration fixtures and the plan fixtures that validate.
fn fixtures() -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(config_fixtures().join("valid"))? {
        let entry = entry?;
        found.push((
            format!("valid-{}", entry.file_name().to_string_lossy()),
            entry.path(),
        ));
    }
    for name in ["factory", "changed", "rich", "quiet"] {
        found.push((format!("plan-{name}"), cli_fixtures().join(name)));
    }
    found.sort();
    Ok(found)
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

fn scratch(name: &str) -> PathBuf {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join("mw-workflows").join(format!(
        "{}-{}-{name}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn generate(name: &str, source: &Path) -> std::io::Result<PathBuf> {
    let directory = scratch(name);
    copy(source, &directory)?;
    let output = mw()
        .current_dir(&directory)
        .args(["--repo", "acme/web", "--yes", "apply", "--skip-remote"])
        .output()?;
    assert!(
        output.status.success(),
        "{name}: apply failed\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(directory)
}

fn workflow_files(directory: &Path) -> std::io::Result<Vec<(String, String)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory.join(".github/workflows"))? {
        let entry = entry?;
        files.push((
            entry.file_name().to_string_lossy().into_owned(),
            fs::read_to_string(entry.path())?,
        ));
    }
    files.sort();
    Ok(files)
}

fn versionless(text: &str) -> String {
    text.replace(
        &format!("with: {{ version: {} }}", env!("CARGO_PKG_VERSION")),
        "with: { version: [version] }",
    )
}

#[test]
fn every_valid_fixture_generates_the_same_bytes() {
    for (name, source) in fixtures().expect("the fixtures are listed") {
        let directory = generate(&name, &source).expect("the workflows are generated");
        let mut text = String::new();
        for (file, body) in workflow_files(&directory).expect("the workflows are read") {
            let _ = writeln!(text, "=== {file}");
            text.push_str(&versionless(&body));
        }
        insta::assert_snapshot!(format!("workflows-{name}"), text);
        fs::remove_dir_all(&directory).ok();
    }
}

#[test]
fn no_generated_job_holds_more_than_read_access() {
    for (name, source) in fixtures().expect("the fixtures are listed") {
        let directory = generate(&name, &source).expect("the workflows are generated");
        for (file, body) in workflow_files(&directory).expect("the workflows are read") {
            assert!(
                body.lines().any(|line| line == "permissions: {}"),
                "{name}/{file}: the workflow does not start from no permissions"
            );
            for line in body.lines().filter(|line| line.contains("permissions:")) {
                let allowed = [
                    "permissions: {}",
                    "permissions: { attestations: read, contents: read }",
                ];
                assert!(
                    allowed.contains(&line.trim()),
                    "{name}/{file}: broader permissions: {line}"
                );
            }
            assert!(
                !body.contains("write"),
                "{name}/{file}: a job asks for write access"
            );
            for (index, part) in body.split("persist-credentials").enumerate().skip(1) {
                assert!(
                    part.starts_with(": false"),
                    "{name}/{file}: checkout {index} keeps its credentials"
                );
            }
        }
        fs::remove_dir_all(&directory).ok();
    }
}

#[test]
fn a_second_apply_has_nothing_to_change() {
    for (name, source) in fixtures().expect("the fixtures are listed") {
        let directory = generate(&name, &source).expect("the workflows are generated");
        let before = workflow_files(&directory).expect("the workflows are read");
        let output = mw()
            .current_dir(&directory)
            .args(["--repo", "acme/web", "--yes", "apply", "--skip-remote"])
            .output()
            .expect("apply runs");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && text.contains("No changes"),
            "{name}: {text}"
        );
        assert_eq!(
            before,
            workflow_files(&directory).expect("read again"),
            "{name}"
        );
        fs::remove_dir_all(&directory).ok();
    }
}

#[test]
fn an_invalid_factory_writes_no_workflow() {
    let directory = scratch("invalid");
    copy(&cli_fixtures().join("invalid"), &directory).expect("the fixture is copied");
    let output = mw()
        .current_dir(&directory)
        .args(["--repo", "acme/web", "--yes", "apply", "--skip-remote"])
        .output()
        .expect("apply runs");
    assert!(!output.status.success());
    assert!(!directory.join(".github").exists());
    fs::remove_dir_all(&directory).ok();
}

#[test]
fn workflows_go_to_the_repository_root_when_the_factory_directory_is_elsewhere() {
    let repository = scratch("custom");
    copy(
        &cli_fixtures().join("quiet/.millwright/agents"),
        &repository.join("agents"),
    )
    .expect("the fixture is copied");
    fs::create_dir_all(repository.join(".git")).expect("a repository");
    fs::create_dir_all(repository.join("sub")).expect("a subdirectory");
    let output = mw()
        .current_dir(repository.join("sub"))
        .args([
            "--repo",
            "acme/web",
            "--dir",
            "../agents",
            "--yes",
            "apply",
            "--skip-remote",
        ])
        .output()
        .expect("apply runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let files = workflow_files(&repository).expect("the workflows are at the root");
    assert_eq!(files.len(), 3);
    assert!(!repository.join("sub/.github").exists());
    let stage = files
        .iter()
        .find(|(name, _)| name == "mw-stage-solo.yml")
        .expect("the stage workflow");
    assert!(stage.1.contains("source=agents/solo.md"), "{}", stage.1);
    fs::remove_dir_all(&repository).ok();
}
