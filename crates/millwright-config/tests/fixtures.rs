//! Runs `mw validate` layers 1 to 3 over the factory fixtures. A valid case must have no
//! findings. An invalid case is named by the code it must produce, such as
//! `mw0409-invalid-name`, and every finding it produces must carry that code.

use std::path::Path;

use millwright_config::discover::{FACTORY_DIR, read_factory_dir};
use millwright_config::{Report, validate};
use millwright_diag::{Style, human};
use millwright_testkit::fixture::{self, Fixture};

fn root(kind: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/factories")
        .join(kind)
}

fn report_for(case: &Fixture) -> Result<Report, String> {
    let dir = case.path().join(FACTORY_DIR);
    let files = read_factory_dir(&dir, FACTORY_DIR).map_err(|error| error.to_string())?;
    Ok(validate(&files))
}

#[test]
fn valid_factories_have_no_findings() {
    let checked = fixture::run_cases(&root("valid"), |case| {
        let report = report_for(case)?;
        if report.findings.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{} unexpected finding(s): {}",
                report.findings.len(),
                report
                    .findings
                    .iter()
                    .map(|finding| finding.code().id)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    })
    .expect("every valid factory passes");
    assert!(checked >= 8, "only {checked} valid cases ran");
}

#[test]
fn invalid_factories_report_the_code_in_their_name() {
    let checked = fixture::run_cases(&root("invalid"), |case| {
        let expected = expected_code(case.name())?;
        let report = report_for(case)?;
        if report.errors() == 0 {
            return Err("no error findings".to_owned());
        }
        let wrong: Vec<&str> = report
            .findings
            .iter()
            .map(|finding| finding.code().id)
            .filter(|id| *id != expected)
            .collect();
        if !wrong.is_empty() {
            return Err(format!("expected only {expected}, also got {wrong:?}"));
        }
        let rendered = report
            .findings
            .iter()
            .map(|finding| human(finding, Style::Plain))
            .collect::<Vec<_>>()
            .join("\n\n");
        insta::with_settings!({ snapshot_suffix => case.name() }, {
            insta::assert_snapshot!(rendered);
        });
        Ok(())
    })
    .expect("every invalid factory reports its code");
    assert!(checked >= 20, "only {checked} invalid cases ran");
}

#[test]
fn warned_factories_report_only_the_code_in_their_name() {
    let checked = fixture::run_cases(&root("warnings"), |case| {
        let expected = expected_code(case.name())?;
        let report = report_for(case)?;
        if report.errors() != 0 {
            return Err(format!("{} unexpected error(s)", report.errors()));
        }
        if report.findings.is_empty() {
            return Err("no warning".to_owned());
        }
        let wrong: Vec<&str> = report
            .findings
            .iter()
            .map(|finding| finding.code().id)
            .filter(|id| *id != expected)
            .collect();
        if !wrong.is_empty() {
            return Err(format!("expected only {expected}, also got {wrong:?}"));
        }
        let rendered = report
            .findings
            .iter()
            .map(|finding| human(finding, Style::Plain))
            .collect::<Vec<_>>()
            .join("\n\n");
        insta::with_settings!({ snapshot_suffix => case.name() }, {
            insta::assert_snapshot!(rendered);
        });
        Ok(())
    })
    .expect("every warned factory reports its code");
    assert!(checked >= 3, "only {checked} warning cases ran");
}

fn expected_code(case: &str) -> Result<&'static str, String> {
    let prefix = case
        .split('-')
        .next()
        .filter(|prefix| prefix.len() == 6 && prefix.starts_with("mw"))
        .ok_or_else(|| "the case name must start with its code, such as mw0409-".to_owned())?;
    let code = millwright_diag::lookup(prefix)
        .ok_or_else(|| format!("{prefix} is not a registered code"))?;
    Ok(code.id)
}
