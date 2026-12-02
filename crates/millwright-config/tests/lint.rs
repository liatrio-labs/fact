//! Runs the security lint (layer 7) over the corpus in `tests/fixtures/lint`.
//!
//! Each rule has a directory, such as `mw-s001`, with cases named `pass-*` and `fail-*`. A
//! `pass` case must not produce the rule. A `fail` case must produce it, and nothing else but
//! the codes in its `also` file, and its human rendering is a snapshot. Optional files next to
//! `.millwright/`:
//!
//! - `visibility`: `public`, `private`, or `internal`. Without it the visibility is unknown.
//! - `legs`: the legs that each agent must have, one line per agent, such as
//!   `planner: untrusted private external`, or `planner: none`.
//! - `also`: other codes that the case produces, one per line.
//! - `accepted`: the risks that must be in force, such as `MW-S001 planner`, or `MW-S015 *` for
//!   an acceptance of every agent.
//!
//! The directory `accept` holds cases named by the code they produce, such as
//! `mw0424-unknown-rule`, for the shape of `security.accept`.

use std::fs;
use std::path::Path;

use millwright_config::discover::{FACTORY_DIR, read_factory_dir};
use millwright_config::lint::{Context, Visibility};
use millwright_config::policy::Date;
use millwright_config::{Resolved, resolve_with};
use millwright_diag::{Severity, Style, human};
use millwright_testkit::fixture::{self, Fixture};

/// The rules that this slice implements. Each needs a passing and a failing case.
const RULES: &[&str] = &[
    "mw-s001", "mw-s002", "mw-s003", "mw-s004", "mw-s005", "mw-s006", "mw-s007", "mw-s008",
    "mw-s011", "mw-s013", "mw-s014", "mw-s015", "mw-s016", "mw-s018", "mw-s019",
];

fn root(rule: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/lint")
        .join(rule)
}

fn sidecar(case: &Fixture, name: &str) -> Option<String> {
    fs::read_to_string(case.path().join(name)).ok()
}

fn lines(case: &Fixture, name: &str) -> Option<Vec<String>> {
    sidecar(case, name).map(|text| {
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

fn resolve_case(case: &Fixture) -> Result<Resolved, String> {
    let visibility = match sidecar(case, "visibility") {
        Some(text) => Visibility::parse(text.trim())
            .ok_or_else(|| format!("`{}` is not a visibility", text.trim()))?,
        None => Visibility::Unknown,
    };
    let context = Context {
        today: Date::new(2026, 12, 2),
        visibility,
    };
    let files = read_factory_dir(&case.path().join(FACTORY_DIR), FACTORY_DIR)
        .map_err(|error| error.to_string())?;
    Ok(resolve_with(&files, &context))
}

fn rendered(resolved: &Resolved) -> String {
    resolved
        .report
        .findings
        .iter()
        .map(|finding| human(finding, Style::Plain))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn check_legs(case: &Fixture, resolved: &Resolved) -> Result<(), String> {
    let Some(expected) = lines(case, "legs") else {
        return Ok(());
    };
    let actual: Vec<String> = resolved
        .legs
        .iter()
        .map(|legs| {
            let words: Vec<&str> = [
                (legs.untrusted, "untrusted"),
                (legs.private, "private"),
                (legs.external, "external"),
            ]
            .into_iter()
            .filter(|(present, _)| *present)
            .map(|(_, word)| word)
            .collect();
            let words = if words.is_empty() {
                "none".to_owned()
            } else {
                words.join(" ")
            };
            format!("{}: {words}", legs.agent)
        })
        .collect();
    if actual == expected {
        Ok(())
    } else {
        Err(format!("legs are {actual:?}, expected {expected:?}"))
    }
}

fn check_accepted(case: &Fixture, resolved: &Resolved) -> Result<(), String> {
    let Some(expected) = lines(case, "accepted") else {
        return Ok(());
    };
    let actual: Vec<String> = resolved
        .accepted
        .iter()
        .map(|risk| format!("{} {}", risk.rule, risk.agent.as_deref().unwrap_or("*")))
        .collect();
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "accepted risks are {actual:?}, expected {expected:?}"
        ))
    }
}

fn unexpected(case: &Fixture, resolved: &Resolved, rule: &str) -> Vec<&'static str> {
    let also = lines(case, "also").unwrap_or_default();
    resolved
        .report
        .findings
        .iter()
        .map(|finding| finding.code().id)
        .filter(|id| !id.eq_ignore_ascii_case(rule) && !also.iter().any(|code| code == id))
        .collect()
}

#[test]
fn every_rule_has_a_passing_and_a_failing_case() {
    for rule in RULES {
        let names: Vec<String> = fixture::cases(&root(rule))
            .expect("the rule has a directory")
            .iter()
            .map(|case| case.name().to_owned())
            .collect();
        assert!(
            names.iter().any(|name| name.starts_with("pass-")),
            "{rule} has no pass case"
        );
        assert!(
            names.iter().any(|name| name.starts_with("fail-")),
            "{rule} has no fail case"
        );
        for name in &names {
            assert!(
                name.starts_with("pass-") || name.starts_with("fail-"),
                "{rule}/{name} must start with pass- or fail-"
            );
        }
    }
}

#[test]
fn each_rule_fires_on_its_failing_cases_and_not_on_its_passing_ones() {
    let mut checked = 0;
    for rule in RULES {
        let code = millwright_diag::lookup(rule)
            .expect("the rule is registered")
            .id;
        checked += fixture::run_cases(&root(rule), |case| {
            let resolved = resolve_case(case)?;
            let raised = resolved
                .report
                .findings
                .iter()
                .filter(|finding| finding.code().id == code)
                .count();
            check_legs(case, &resolved)?;
            check_accepted(case, &resolved)?;
            if case.name().starts_with("pass-") {
                return if raised == 0 {
                    Ok(())
                } else {
                    Err(format!("{code} fired {raised} time(s) on a passing case"))
                };
            }
            if raised == 0 {
                return Err(format!("{code} did not fire"));
            }
            let wrong = unexpected(case, &resolved, code);
            if !wrong.is_empty() {
                return Err(format!("expected only {code}, also got {wrong:?}"));
            }
            insta::with_settings!({ snapshot_suffix => format!("{rule}-{}", case.name()) }, {
                insta::assert_snapshot!(rendered(&resolved));
            });
            Ok(())
        })
        .unwrap_or_else(|error| panic!("{rule}: {error:?}"));
    }
    assert!(checked >= 60, "only {checked} lint cases ran");
}

#[test]
fn a_malformed_acceptance_reports_its_shape() {
    let checked = fixture::run_cases(&root("accept"), |case| {
        let prefix = case
            .name()
            .split('-')
            .next()
            .ok_or("the case name must start with its code")?;
        let code = millwright_diag::lookup(prefix)
            .ok_or_else(|| format!("{prefix} is not a registered code"))?
            .id;
        let resolved = resolve_case(case)?;
        if resolved.report.errors() == 0 {
            return Err("no error findings".to_owned());
        }
        if !resolved
            .report
            .findings
            .iter()
            .any(|finding| finding.code().id == code && finding.severity() == Severity::Error)
        {
            return Err(format!("{code} did not fire"));
        }
        let wrong = unexpected(case, &resolved, code);
        if !wrong.is_empty() {
            return Err(format!("expected only {code}, also got {wrong:?}"));
        }
        insta::with_settings!({ snapshot_suffix => format!("accept-{}", case.name()) }, {
            insta::assert_snapshot!(rendered(&resolved));
        });
        Ok(())
    })
    .expect("every malformed acceptance reports its code");
    assert!(checked >= 6, "only {checked} acceptance cases ran");
}
