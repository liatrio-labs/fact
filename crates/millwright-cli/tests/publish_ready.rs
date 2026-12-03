//! Publish readiness (slice 37). `publish = false` stays until the owner decides to release; these
//! tests check everything else that a crates.io upload of `millwright-cli` needs, so that the
//! decision is the only step left. They read the repository and run `cargo metadata` and
//! `cargo package --list`. They never use the network and never upload anything.
//!
//! The full dry run, which builds each package from its tarball, is `.github/scripts/package-dry-run.sh`.

#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; these are helpers of tests"
)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// The crates that `cargo publish` of `millwright-cli` needs on crates.io, in dependency order.
const PUBLISH_SET: [&str; 5] = [
    "millwright-diag",
    "millwright-config",
    "millwright-run",
    "millwright-adapters",
    "millwright-cli",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn cargo() -> Command {
    let program = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(program);
    command.current_dir(root());
    command
}

fn metadata() -> Value {
    let output = cargo()
        .args(["metadata", "--no-deps", "--locked", "--offline"])
        .args(["--format-version", "1"])
        .output()
        .expect("cargo metadata runs");
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).expect("metadata is JSON")
}

fn package<'a>(metadata: &'a Value, name: &str) -> &'a Value {
    metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|package| package["name"] == name)
        .expect("a workspace package")
}

/// Names of the workspace crates that `name` needs at run time or build time, not for tests.
fn internal_dependencies(metadata: &Value, name: &str) -> BTreeSet<String> {
    package(metadata, name)["dependencies"]
        .as_array()
        .expect("dependencies")
        .iter()
        .filter(|dependency| dependency["kind"].is_null() || dependency["kind"] == "build")
        .filter(|dependency| !dependency["path"].is_null())
        .map(|dependency| dependency["name"].as_str().expect("a name").to_owned())
        .collect()
}

fn publish_closure(metadata: &Value) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut queue = vec!["millwright-cli".to_owned()];
    while let Some(name) = queue.pop() {
        if seen.insert(name.clone()) {
            queue.extend(internal_dependencies(metadata, &name));
        }
    }
    seen
}

fn crate_dir(name: &str) -> PathBuf {
    root().join("crates").join(name)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).expect("a source directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// The string literals that `include_str!`, `include_bytes!`, and `include!` read.
fn included_paths(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for call in ["include_str!(", "include_bytes!(", "include!("] {
        let mut rest = source;
        while let Some(at) = rest.find(call) {
            rest = &rest[at + call.len()..];
            if let Some(after) = rest.trim_start().strip_prefix('"')
                && let Some(end) = after.find('"')
            {
                found.push(after[..end].to_owned());
            }
        }
    }
    found
}

/// Files under `src` that read a file from outside the crate directory. A tarball does not hold
/// such a file, so the packaged crate would not compile.
fn includes_outside(crate_dir: &Path) -> Vec<String> {
    let crate_dir = normalize(crate_dir);
    let mut escaping = Vec::new();
    for file in rust_files(&crate_dir.join("src")) {
        let source = fs::read_to_string(&file).expect("a source file");
        for literal in included_paths(&source) {
            let target = normalize(&file.parent().expect("a parent").join(&literal));
            if !target.starts_with(&crate_dir) {
                escaping.push(format!("{} includes {literal}", file.display()));
            }
        }
    }
    escaping
}

fn packaged_files(name: &str) -> Vec<String> {
    let output = cargo()
        .args([
            "package",
            "--list",
            "--allow-dirty",
            "--locked",
            "--offline",
        ])
        .args(["--package", name])
        .output()
        .expect("cargo package runs");
    assert!(
        output.status.success(),
        "cargo package --list -p {name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8 file names")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A file that must not be in a tarball: a key, an environment file, or build output.
fn looks_secret(file: &str) -> bool {
    let path = Path::new(file);
    let extension = path
        .extension()
        .and_then(|text| text.to_str())
        .unwrap_or("");
    let name = path
        .file_name()
        .and_then(|text| text.to_str())
        .unwrap_or("");
    extension.eq_ignore_ascii_case("pem")
        || extension.eq_ignore_ascii_case("env")
        || name.eq_ignore_ascii_case(".env")
        || file.starts_with("target/")
}

#[test]
fn the_secret_check_recognises_keys_environment_files_and_build_output() {
    for file in [
        "key.pem",
        "KEY.PEM",
        ".env",
        "src/.env",
        "prod.env",
        "target/debug/mw",
    ] {
        assert!(looks_secret(file), "{file}");
    }
    for file in ["src/main.rs", "Cargo.toml", "LICENSE", "src/environment.rs"] {
        assert!(!looks_secret(file), "{file}");
    }
}

#[test]
fn the_publish_set_is_the_cli_and_its_libraries_and_never_the_test_kit() {
    let metadata = metadata();
    let closure = publish_closure(&metadata);
    let expected: BTreeSet<String> = PUBLISH_SET.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(
        closure, expected,
        "millwright-cli needs a different set of workspace crates on crates.io; update PUBLISH_SET \
         and the dry run script (spec 0009, Q-CRATES-PUBLISH-SET), and keep millwright-testkit a dev-dependency"
    );
}

#[test]
fn the_dry_run_script_packages_the_publish_set() {
    let script = fs::read_to_string(root().join(".github/scripts/package-dry-run.sh"))
        .expect("read the dry run script");
    let packaged: BTreeSet<String> = script
        .lines()
        .filter_map(|line| line.trim().strip_prefix("--package "))
        .map(|name| name.trim_end_matches(" \\").to_owned())
        .collect();
    let expected: BTreeSet<String> = PUBLISH_SET.iter().map(|name| (*name).to_owned()).collect();
    assert_eq!(
        packaged, expected,
        "the dry run must package exactly the publish set"
    );
}

#[test]
fn each_crate_to_publish_has_the_metadata_that_crates_io_shows() {
    let metadata = metadata();
    for name in PUBLISH_SET {
        let package = package(&metadata, name);
        for field in ["description", "license", "repository", "rust_version"] {
            assert!(
                package[field].as_str().is_some_and(|text| !text.is_empty()),
                "{name} has no {field}"
            );
        }
        assert_eq!(package["license"], "MIT", "{name}");
        assert!(
            package["authors"]
                .as_array()
                .is_some_and(|authors| !authors.is_empty()),
            "{name} has no authors"
        );
    }
}

#[test]
fn each_internal_dependency_of_a_published_crate_names_a_version() {
    let metadata = metadata();
    for name in PUBLISH_SET {
        let dependencies = package(&metadata, name)["dependencies"]
            .as_array()
            .expect("dependencies");
        for dependency in dependencies {
            if dependency["path"].is_null() || dependency["kind"] == "dev" {
                continue;
            }
            assert_ne!(
                dependency["req"], "*",
                "{name} depends on {} by path with no version; crates.io rejects it",
                dependency["name"]
            );
        }
    }
}

#[test]
fn each_crate_to_publish_ships_the_license_text() {
    let license = fs::read(root().join("LICENSE")).expect("the root license");
    for name in PUBLISH_SET {
        let copy = fs::read(crate_dir(name).join("LICENSE"))
            .unwrap_or_else(|_| panic!("{name} has no LICENSE file; copy the root LICENSE"));
        assert!(
            copy == license,
            "{name}/LICENSE differs from the root LICENSE"
        );
    }
}

#[test]
fn no_published_crate_reads_a_file_from_outside_its_directory() {
    for name in PUBLISH_SET {
        let escaping = includes_outside(&crate_dir(name));
        assert!(escaping.is_empty(), "{name}: {escaping:#?}");
    }
}

#[test]
fn the_include_check_finds_a_file_outside_the_crate() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("publish-ready-outside");
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(dir.join("src/inner")).expect("a crate directory");
    fs::write(
        dir.join("src/lib.rs"),
        "const A: &str = include_str!(\"data.txt\");\nconst B: &[u8] = include_bytes!( \"../../../x.bin\");\n",
    )
    .expect("lib.rs");
    fs::write(
        dir.join("src/inner/mod.rs"),
        "const C: &str = include_str!(\"../../assets/page.html\");\nconst D: &str = include_str!(\"../data.txt\");\n",
    )
    .expect("mod.rs");
    let escaping = includes_outside(&dir);
    assert_eq!(escaping.len(), 1, "{escaping:#?}");
    assert!(escaping[0].contains("x.bin"), "{escaping:#?}");
}

#[test]
fn the_page_in_the_adapters_crate_is_the_page_of_the_site() {
    let site = fs::read(root().join("site/app/index.html")).expect("the site page");
    let packaged = fs::read(crate_dir("millwright-adapters").join("assets/app/index.html"))
        .expect("the packaged page");
    assert!(
        site == packaged,
        "crates/millwright-adapters/assets/app/index.html must be a byte-for-byte copy of \
         site/app/index.html; copy the site page over it"
    );
}

#[test]
fn each_tarball_holds_the_license_the_sources_and_nothing_secret() {
    for name in PUBLISH_SET {
        let files = packaged_files(name);
        for required in ["Cargo.toml", "LICENSE"] {
            assert!(
                files.iter().any(|file| file == required),
                "{name}: {required}"
            );
        }
        assert!(
            files.iter().any(|file| file.starts_with("src/")),
            "{name} ships no sources"
        );
        for file in &files {
            assert!(!looks_secret(file), "{name} would ship {file}");
        }
    }
    let cli = packaged_files("millwright-cli");
    assert!(
        cli.iter().any(|file| file == "README.md"),
        "the cli ships its README"
    );
    let adapters = packaged_files("millwright-adapters");
    assert!(
        adapters.iter().any(|file| file == "assets/app/index.html"),
        "the adapters tarball must hold the app page"
    );
}
