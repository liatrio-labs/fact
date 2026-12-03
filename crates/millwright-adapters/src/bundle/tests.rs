use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "mw-bundle-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("a scratch directory");
    dir
}

fn run(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn write(repo: &Path, path: &str, text: &str) {
    let file = repo.join(path);
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("directories");
    std::fs::write(file, text).expect("a file");
}

struct Fixture {
    agent: PathBuf,
    finish: PathBuf,
    base: String,
}

fn fixture() -> Fixture {
    let agent = scratch("agent");
    run(&agent, &["init", "-q"]);
    write(&agent, "src/lib.rs", "fn one() {}\n");
    write(&agent, ".millwright/agents/coder.md", "---\n---\nbody\n");
    run(&agent, &["add", "-A"]);
    run(&agent, &["commit", "-q", "-m", "base"]);
    let base = run(&agent, &["rev-parse", "HEAD"]);
    let finish = scratch("finish");
    run(
        &finish,
        &["clone", "-q", agent.to_str().expect("a path"), "."],
    );
    Fixture {
        agent,
        finish,
        base,
    }
}

fn commit_on(repo: &Path, branch: &str, path: &str, text: &str) {
    run(repo, &["checkout", "-q", "-B", branch]);
    write(repo, path, text);
    run(repo, &["add", "-A"]);
    run(repo, &["commit", "-q", "-m", "change"]);
}

#[test]
fn a_bundle_of_one_branch_unpacks_and_lists_what_it_changes() {
    let fixture = fixture();
    commit_on(
        &fixture.agent,
        "mw/7-add-a-thing",
        "src/new.rs",
        "fn two() {}\n",
    );
    let bundle = scratch("out").join("mw.bundle");
    create(&fixture.agent, &fixture.base, "mw/7-add-a-thing", &bundle).expect("created");
    let found = unpack(
        &fixture.finish,
        &bundle,
        &fixture.base,
        ".millwright/agents",
    )
    .expect("unpacked");
    assert_eq!(found.branch, "mw/7-add-a-thing");
    assert_eq!(found.changed, ["src/new.rs"]);
    assert_eq!(found.factory, Vec::<String>::new());
    assert_eq!(found.tip.len(), 40);
}

#[test]
fn a_change_to_an_agent_file_or_a_workflow_is_a_factory_path() {
    let fixture = fixture();
    commit_on(
        &fixture.agent,
        "mw/7-sneaky",
        ".millwright/agents/coder.md",
        "---\nlimits: { budget: 900usd }\n---\n",
    );
    write(&fixture.agent, ".github/workflows/ci.yml", "on: push\n");
    run(&fixture.agent, &["add", "-A"]);
    run(&fixture.agent, &["commit", "-q", "-m", "more"]);
    let bundle = scratch("out").join("mw.bundle");
    create(&fixture.agent, &fixture.base, "mw/7-sneaky", &bundle).expect("created");
    let found = unpack(
        &fixture.finish,
        &bundle,
        &fixture.base,
        ".millwright/agents",
    )
    .expect("unpacked");
    assert_eq!(
        found.factory,
        [".github/workflows/ci.yml", ".millwright/agents/coder.md"]
    );
}

#[test]
fn a_rename_out_of_the_factory_directory_still_names_the_old_path() {
    let fixture = fixture();
    run(&fixture.agent, &["checkout", "-q", "-B", "mw/7-move"]);
    run(
        &fixture.agent,
        &["mv", ".millwright/agents/coder.md", "docs-coder.md"],
    );
    run(&fixture.agent, &["commit", "-q", "-am", "move"]);
    let bundle = scratch("out").join("mw.bundle");
    create(&fixture.agent, &fixture.base, "mw/7-move", &bundle).expect("created");
    let found = unpack(
        &fixture.finish,
        &bundle,
        &fixture.base,
        ".millwright/agents",
    )
    .expect("unpacked");
    assert_eq!(found.factory, [".millwright/agents/coder.md"]);
}

#[test]
fn a_branch_outside_mw_is_refused_at_both_ends() {
    let fixture = fixture();
    commit_on(&fixture.agent, "feature/x", "a.txt", "a\n");
    let bundle = scratch("out").join("mw.bundle");
    assert_eq!(
        create(&fixture.agent, &fixture.base, "feature/x", &bundle),
        Err(BundleError::BadBranch("feature/x".to_owned()))
    );
    run(
        &fixture.agent,
        &[
            "bundle",
            "create",
            bundle.to_str().expect("a path"),
            "refs/heads/feature/x",
            &format!("^{}", fixture.base),
        ],
    );
    let error = unpack(
        &fixture.finish,
        &bundle,
        &fixture.base,
        ".millwright/agents",
    )
    .expect_err("refused");
    assert_eq!(error, BundleError::BadBranch("feature/x".to_owned()));
}

#[test]
fn a_bundle_of_two_branches_is_refused() {
    let fixture = fixture();
    commit_on(&fixture.agent, "mw/7-a", "a.txt", "a\n");
    run(
        &fixture.agent,
        &["checkout", "-q", "-B", "mw/7-b", &fixture.base],
    );
    write(&fixture.agent, "b.txt", "b\n");
    run(&fixture.agent, &["add", "-A"]);
    run(&fixture.agent, &["commit", "-q", "-m", "b"]);
    let bundle = scratch("out").join("mw.bundle");
    run(
        &fixture.agent,
        &[
            "bundle",
            "create",
            bundle.to_str().expect("a path"),
            "refs/heads/mw/7-a",
            "refs/heads/mw/7-b",
            &format!("^{}", fixture.base),
        ],
    );
    let error = unpack(
        &fixture.finish,
        &bundle,
        &fixture.base,
        ".millwright/agents",
    )
    .expect_err("refused");
    assert!(matches!(error, BundleError::Refs(_)), "{error:?}");
}

#[test]
fn a_branch_that_does_not_grow_from_the_base_is_refused() {
    let fixture = fixture();
    commit_on(&fixture.agent, "mw/7-a", "a.txt", "a\n");
    let other = scratch("other");
    run(&other, &["init", "-q"]);
    write(&other, "x.txt", "x\n");
    run(&other, &["add", "-A"]);
    run(&other, &["commit", "-q", "-m", "unrelated"]);
    run(&other, &["checkout", "-q", "-B", "mw/7-x"]);
    write(&other, "y.txt", "y\n");
    run(&other, &["add", "-A"]);
    run(&other, &["commit", "-q", "-m", "y"]);
    let bundle = scratch("out").join("mw.bundle");
    run(
        &other,
        &[
            "bundle",
            "create",
            bundle.to_str().expect("a path"),
            "refs/heads/mw/7-x",
        ],
    );
    let error = unpack(
        &fixture.finish,
        &bundle,
        &fixture.base,
        ".millwright/agents",
    )
    .expect_err("refused");
    assert!(
        matches!(error, BundleError::NotFromBase { .. }),
        "{error:?}"
    );
}

#[test]
fn the_unpacked_branch_is_pushed_to_the_remote_under_its_own_name() {
    let fixture = fixture();
    commit_on(
        &fixture.agent,
        "mw/7-add-a-thing",
        "src/new.rs",
        "fn two() {}\n",
    );
    let bundle = scratch("out").join("mw.bundle");
    create(&fixture.agent, &fixture.base, "mw/7-add-a-thing", &bundle).expect("created");
    let found = unpack(
        &fixture.finish,
        &bundle,
        &fixture.base,
        ".millwright/agents",
    )
    .expect("unpacked");
    let remote = scratch("remote");
    run(&remote, &["init", "-q", "--bare"]);
    push(&fixture.finish, remote.to_str().expect("a path"), &found).expect("pushed");
    assert_eq!(
        run(&remote, &["rev-parse", "refs/heads/mw/7-add-a-thing"]),
        found.tip
    );
}

#[test]
fn branch_names_with_surprises_are_refused() {
    for name in [
        "mw/",
        "mw/..",
        "mw/a..b",
        "mw/a b",
        "mw/a;b",
        "mw/-x/",
        "mw/x.lock",
        "main",
        "mw/$(id)",
    ] {
        assert!(!valid_branch(name), "{name:?} was accepted");
    }
    assert!(valid_branch("mw/7-add-a-thing"));
}

#[test]
fn git_errors_do_not_carry_tokens_from_the_remote_url() {
    let repo = scratch("redact");
    run(&repo, &["init", "-q"]);
    let token = format!("ghp_{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    let remote = format!("https://x-access-token:{token}@127.0.0.1:9/none.git");
    let error = git(&repo, &["ls-remote", &remote]).expect_err("the remote is unreachable");
    assert!(!error.to_string().contains(&token), "{error}");
}
