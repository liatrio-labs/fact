//! `mw init --no-input`: the files it writes validate with no findings, running it twice changes
//! nothing, and a conflict or a bad answer writes nothing.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;

#[expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; this is a helper of tests"
)]
fn project(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("init-{name}"));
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

fn init(dir: &Path, args: &[&str]) -> Command {
    let mut command = mw(dir);
    command
        .args(["--repo", "acme/web", "init", "--no-input"])
        .args(args);
    command
}

fn agents(dir: &Path) -> PathBuf {
    dir.join(".millwright/agents")
}

#[expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; this is a helper of tests"
)]
fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(agents(dir).join(name)).expect("a written file")
}

fn assert_validates_clean(dir: &Path) {
    mw(dir)
        .args(["validate", "--strict"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with(
            "validate: 0 errors, 0 warnings in ",
        ))
        .stderr("");
}

#[test]
fn every_template_and_provider_choice_validates_with_no_findings() {
    let cases: &[(&str, &[&str])] = &[
        ("standard", &[]),
        ("standard", &["--agent", "claude"]),
        ("standard", &["--agent", "claude", "--agent", "cursor"]),
        (
            "standard",
            &["--agent", "claude-managed", "--agent", "cursor"],
        ),
        (
            "standard",
            &["--agent", "claude-managed", "--agent", "claude"],
        ),
        ("code-review", &[]),
        ("code-review", &["--agent", "cursor", "--agent", "claude"]),
        ("minimal", &[]),
        ("minimal", &["--agent", "cursor"]),
        ("standard", &["--intake-label", "good first issue"]),
        ("minimal", &["--intake-label", "true"]),
    ];
    for (index, (template, extra)) in cases.iter().enumerate() {
        let dir = project(&format!("combo-{index}"));
        init(&dir, &["--template", template])
            .args(*extra)
            .assert()
            .success();
        assert_validates_clean(&dir);
    }
}

#[test]
fn it_lists_each_file_on_stdout_and_the_next_step_on_stderr() {
    let dir = project("lists");
    init(&dir, &["--template", "standard"])
        .assert()
        .success()
        .stdout(
            "created .millwright/agents/_factory.md\n\
             created .millwright/agents/planner.md\n\
             created .millwright/agents/coder.md\n\
             created .millwright/agents/reviewer.md\n\
             created .millwright/agents/README.md\n",
        )
        .stderr(
            "Next: run `mw validate`, then `mw plan`. `mw graph` shows the flow.\n\
             Install the `millwright` GitHub App on acme/web:\n  \
             https://github.com/apps/millwright/installations/new\n",
        );
}

#[test]
fn the_factory_is_named_after_the_repository_and_holds_only_secret_references() {
    let dir = project("factory-file");
    init(&dir, &["--template", "standard"]).assert().success();
    let factory = read(&dir, "_factory.md");
    assert!(factory.contains("name: web\n"), "{factory}");
    assert!(factory.contains("repo: acme/web\n"), "{factory}");
    assert!(factory.contains("label: factory\n"), "{factory}");
    assert!(factory.contains("provider: claude-managed\n"), "{factory}");
    assert!(!factory.contains("secret:"), "{factory}");
    assert!(read(&dir, "README.md").contains("identities:\n  anthropic:\n"));

    let dir = project("factory-file-action");
    init(&dir, &["--template", "standard", "--agent", "claude"])
        .assert()
        .success();
    let factory = read(&dir, "_factory.md");
    assert!(
        factory.contains("{ secret: MW_ANTHROPIC_API_KEY }"),
        "{factory}"
    );
    assert!(!factory.contains("claude-managed"), "{factory}");
    assert!(!factory.contains("MW_CURSOR_API_KEY"), "{factory}");
}

#[test]
fn a_second_run_changes_nothing() {
    let dir = project("idempotent");
    init(&dir, &["--template", "standard"]).assert().success();
    let before = read(&dir, "coder.md");
    init(&dir, &["--template", "standard"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "unchanged .millwright/agents/coder.md",
        ))
        .stdout(predicate::str::contains("created").not());
    assert_eq!(read(&dir, "coder.md"), before);
}

#[test]
fn an_edited_file_blocks_the_run_and_nothing_is_written_until_force() {
    let dir = project("conflict");
    init(&dir, &["--template", "minimal"]).assert().success();
    let edited = "edited by a person\n";
    fs::write(agents(&dir).join("coder.md"), edited).expect("edit");
    fs::remove_file(agents(&dir).join("README.md")).expect("remove");

    init(&dir, &["--template", "minimal"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(
            predicate::str::contains(
                "error[MW0802]: coder.md already exists in .millwright/agents with other content",
            )
            .and(predicate::str::contains("nothing was written"))
            .and(predicate::str::contains("--force")),
        );
    assert_eq!(read(&dir, "coder.md"), edited);
    assert!(!agents(&dir).join("README.md").exists());

    init(&dir, &["--template", "minimal", "--force"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("overwrote .millwright/agents/coder.md").and(
                predicate::str::contains("created .millwright/agents/README.md"),
            ),
        );
    assert_validates_clean(&dir);
}

#[test]
fn yes_answers_the_overwrite_question_like_force() {
    let dir = project("yes");
    init(&dir, &["--template", "minimal"]).assert().success();
    fs::write(agents(&dir).join("coder.md"), "edited\n").expect("edit");

    init(&dir, &["--template", "minimal", "--yes"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "overwrote .millwright/agents/coder.md",
        ));
    assert_validates_clean(&dir);
}

#[test]
fn without_a_template_and_without_a_terminal_it_asks_for_the_flag() {
    let dir = project("needs-template");
    init(&dir, &[]).assert().code(2).stdout("").stderr(
        predicate::str::contains("error[MW0801]: `mw init` needs a template when it cannot ask")
            .and(predicate::str::contains("--template standard")),
    );
    assert!(!agents(&dir).exists());
}

#[test]
fn ci_and_json_never_prompt_either() {
    let dir = project("ci");
    mw(&dir)
        .env("CI", "true")
        .args(["init"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("MW0801"));
    mw(&dir)
        .args(["--json", "init"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("MW0801"));
}

#[test]
fn cursor_alone_cannot_plan_or_review() {
    let dir = project("cursor-alone");
    init(&dir, &["--template", "standard", "--agent", "cursor"])
        .assert()
        .code(2)
        .stderr(
            predicate::str::contains("error[MW0803]: `cursor` cannot plan or review")
                .and(predicate::str::contains("--agent claude")),
        );
    assert!(!agents(&dir).exists());
}

#[test]
fn a_project_field_marker_and_a_bad_label_are_refused() {
    let dir = project("refused");
    init(
        &dir,
        &["--template", "minimal", "--stage-marker", "project-field"],
    )
    .assert()
    .code(2)
    .stderr(
        predicate::str::contains("error[MW0803]").and(predicate::str::contains("project-field")),
    );
    init(&dir, &["--template", "minimal", "--intake-label", "  "])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("the intake label is empty"));
    assert!(!agents(&dir).exists());
}

#[test]
fn json_lists_what_was_written() {
    let dir = project("json");
    let output = mw(&dir)
        .args([
            "--repo",
            "acme/web",
            "--json",
            "init",
            "--template",
            "code-review",
        ])
        .assert()
        .success()
        .stderr("")
        .get_output()
        .clone();
    let value: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    assert_eq!(value["schema"], "mw.init/v1");
    assert_eq!(value["mw_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["directory"], ".millwright/agents");
    assert_eq!(value["files"][0]["path"], "_factory.md");
    assert_eq!(value["files"][0]["action"], "created");
    assert_eq!(value["files"].as_array().map(Vec::len), Some(4));
    assert_eq!(value["next"][0], "mw validate");
}

#[test]
fn it_writes_at_the_repository_root_from_a_subdirectory() {
    let dir = project("subdir");
    let inner = dir.join("src/deep");
    fs::create_dir_all(&inner).expect("subdirectory");
    mw(&inner)
        .args([
            "--repo",
            "acme/web",
            "init",
            "--no-input",
            "--template",
            "minimal",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("created "));
    assert!(agents(&dir).join("coder.md").exists());
    assert!(!inner.join(".millwright").exists());
}

#[test]
fn dir_chooses_another_factory_directory() {
    let dir = project("dir");
    init(&dir, &["--template", "minimal", "--dir", "factory/agents"])
        .assert()
        .success()
        .stdout(predicate::str::contains("created factory/agents/coder.md"));
    mw(&dir)
        .args(["validate", "--strict", "--dir", "factory/agents"])
        .assert()
        .success();
}

#[test]
fn a_file_that_init_did_not_write_is_mentioned() {
    let dir = project("others");
    fs::create_dir_all(agents(&dir)).expect("factory directory");
    fs::write(agents(&dir).join("old-intake.md"), "---\n---\n").expect("other file");
    init(&dir, &["--template", "minimal"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "old-intake.md also in .millwright/agents; `mw validate` reads them as agent files too",
        ));
}

#[test]
fn the_repository_comes_from_the_git_remote_when_the_flag_is_absent() {
    let dir = project("remote");
    fs::write(
        dir.join(".git/config"),
        "[remote \"origin\"]\n\turl = https://github.com/liatrio-labs/millwright.git\n",
    )
    .expect("git config");
    mw(&dir)
        .args(["init", "--no-input", "--template", "minimal"])
        .assert()
        .success();
    let factory = read(&dir, "_factory.md");
    assert!(factory.contains("name: millwright\n"), "{factory}");
    assert!(
        factory.contains("repo: liatrio-labs/millwright\n"),
        "{factory}"
    );
}

#[test]
fn without_a_known_repository_the_factory_file_leaves_it_out_and_still_validates() {
    let dir = project("no-repo");
    mw(&dir)
        .args(["init", "--no-input", "--template", "minimal"])
        .assert()
        .success();
    let factory = read(&dir, "_factory.md");
    assert!(factory.contains("name: factory\n"), "{factory}");
    assert!(!factory.contains("repository:"), "{factory}");
    assert_validates_clean(&dir);
}
