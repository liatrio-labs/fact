//! The JSON Schemas against the factory fixtures (`docs/roadmap.md`, slice 9): the committed
//! files match the generated ones, every valid fixture passes, and every fixture whose error
//! is a shape error fails.

use std::fs;
use std::path::{Path, PathBuf};

use millwright_config::discover::{is_markdown, read_factory_dir};
use millwright_config::frontmatter::split;
use millwright_config::schema::{self, Kind};
use serde_json::Value;

const FACTORY_DIR: &str = ".millwright/agents";

/// Codes of errors that a schema can express: a key, a type, a grammar, or a value.
const SHAPE_CODES: [&str; 5] = ["mw0410", "mw0414", "mw0421", "mw0422", "mw0424"];

/// Shape-invalid fixtures that a schema cannot reject, each with the reason.
const NOT_IN_A_SCHEMA: [(&str, &str); 3] = [
    (
        "mw0424-repos-same-name",
        "two repositories with one name under different owners need a comparison between list items",
    ),
    (
        "mw0424-repos-label-too-long",
        "the length of a label joins a prefix and a repository name from different keys",
    ),
    (
        "mw0424-repos-intake-label",
        "the intake label is compared with labels made from other keys",
    ),
];

fn factories() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/factories")
}

fn committed(kind: Kind) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schema/v1")
        .join(kind.file_name())
}

fn cases(kind: &str) -> Result<Vec<(String, PathBuf)>, String> {
    let entries = fs::read_dir(factories().join(kind)).map_err(|error| error.to_string())?;
    let mut cases: Vec<(String, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((entry.file_name().into_string().ok()?, entry.path()))
        })
        .collect();
    cases.sort();
    Ok(cases)
}

/// The frontmatter of each Markdown file of a fixture, with the schema kind that applies.
fn frontmatters(case: &Path) -> Result<Vec<(String, Kind, Value)>, String> {
    let dir = case.join(FACTORY_DIR);
    let files = read_factory_dir(&dir, FACTORY_DIR).map_err(|error| error.to_string())?;
    Ok(files
        .iter()
        .filter_map(|file| {
            let name = file.path.rsplit('/').next()?.to_owned();
            if !is_markdown(&name) || name == "README.md" {
                return None;
            }
            let split = split(&file.text).ok()?;
            let value: Value = serde_saphyr::from_str(split.frontmatter).ok()?;
            let kind = if name == "_factory.md" {
                Kind::Factory
            } else {
                Kind::Agent
            };
            Some((name, kind, value))
        })
        .collect())
}

fn validator(kind: Kind) -> Result<jsonschema::Validator, String> {
    jsonschema::validator_for(&schema::schema(kind)).map_err(|error| error.to_string())
}

fn failures(case: &Path) -> Result<Vec<String>, String> {
    let agent = validator(Kind::Agent)?;
    let factory = validator(Kind::Factory)?;
    Ok(frontmatters(case)?
        .into_iter()
        .flat_map(|(name, kind, value)| {
            let validator = match kind {
                Kind::Agent => &agent,
                Kind::Factory => &factory,
            };
            validator
                .iter_errors(&value)
                .map(|error| format!("{name}: {error}"))
                .collect::<Vec<_>>()
        })
        .collect())
}

#[test]
fn the_committed_schemas_match_the_generated_ones() {
    for kind in Kind::ALL {
        let path = committed(kind);
        let on_disk = fs::read_to_string(&path).unwrap_or_default();
        assert!(
            on_disk == schema::render(kind),
            "{} is out of date; run `mw schema --out schema/v1` and commit the result",
            path.display()
        );
    }
}

#[test]
fn every_valid_fixture_passes_the_schemas() {
    let mut checked = 0;
    for kind in ["valid", "warnings"] {
        for (name, case) in cases(kind).expect("the fixture kind exists") {
            assert!(
                !frontmatters(&case)
                    .expect("the fixture is readable")
                    .is_empty(),
                "{kind}/{name} has no frontmatter to check"
            );
            let found = failures(&case).expect("the schemas apply");
            assert!(found.is_empty(), "{kind}/{name}: {found:#?}");
            checked += 1;
        }
    }
    assert!(checked >= 15, "only {checked} fixtures were checked");
}

#[test]
fn every_shape_invalid_fixture_fails_the_schemas() {
    let mut checked = 0;
    for (name, case) in cases("invalid").expect("the invalid fixtures exist") {
        if !SHAPE_CODES.iter().any(|code| name.starts_with(code)) {
            continue;
        }
        if NOT_IN_A_SCHEMA.iter().any(|(skipped, _)| *skipped == name) {
            continue;
        }
        assert!(
            !failures(&case).expect("the schemas apply").is_empty(),
            "invalid/{name} passes the schemas, but mw rejects it"
        );
        checked += 1;
    }
    assert!(checked >= 40, "only {checked} fixtures were checked");
}

#[test]
fn the_schemas_reject_what_the_spec_calls_out() {
    let agent = validator(Kind::Agent).expect("the schema compiles");
    let valid = |text: &str| {
        let value: Value = serde_saphyr::from_str(text).expect("the YAML parses");
        agent.is_valid(&value)
    };
    let base = "description: Do it.\ntrigger: intake\n";
    assert!(valid(base));
    assert!(valid(&format!("{base}x-team: web\n")));
    assert!(!valid(&format!("{base}typo: 1\n")));
    assert!(!valid(&format!(
        "{base}outputs:\n  comment: {{ labels: [a] }}\n"
    )));
    assert!(!valid(&format!(
        "{base}outputs:\n  open-pr: {{ branch: other/x }}\n"
    )));
    assert!(!valid(&format!("{base}limits: {{ timeout: 1h30m }}\n")));
    assert!(valid(&format!("{base}limits: {{ timeout: none }}\n")));
    assert!(!valid("description: Do it.\n"));
    assert!(!valid("trigger: intake\n"));
    assert!(!valid(
        "description: Do it.\ntrigger: { command: \"/mw approve\" }\n"
    ));
}

#[test]
fn the_factory_schema_rejects_null_sections() {
    let factory = validator(Kind::Factory).expect("the schema compiles");
    let valid = |text: &str| {
        let value: Value = serde_saphyr::from_str(text).expect("the YAML parses");
        factory.is_valid(&value)
    };
    let base = "version: 1\n";
    assert!(valid(base));
    assert!(valid(&format!(
        "{base}defaults:\n  model: m\nlimits:\n  budget-per-day: 50usd\nprofiles:\n  worker:\n    model: m\n"
    )));
    assert!(!valid(&format!("{base}defaults: null\n")));
    assert!(!valid(&format!("{base}limits: null\n")));
    assert!(!valid(&format!("{base}profiles: null\n")));
    assert!(!valid(&format!("{base}profiles:\n  worker: null\n")));
}
