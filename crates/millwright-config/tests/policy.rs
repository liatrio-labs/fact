//! The org policy: parsing, the schema, evaluation, and the floor property. Fixtures live in
//! `tests/fixtures/policy/`. A policy file case is named by the code it must report, such as
//! `mw0505-waiver-reason-empty`. An evaluation case holds a factory, `policy.md`, `context`
//! (the repository, the date, and the `mw` versions), and `expect` (the codes it must report).
#![expect(
    clippy::expect_used,
    reason = "clippy.toml exempts #[test] functions only; these are helpers of tests"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use millwright_config::discover::{FACTORY_DIR, read_factory_dir};
use millwright_config::frontmatter;
use millwright_config::policy::schema::{PolicyDocument, json};
use millwright_config::policy::{Context, Date, RepoGlob, RepoName, evaluate, parse};
use millwright_config::{SourceFile, resolve};
use millwright_diag::{Diagnostic, Severity, Style, human};
use millwright_testkit::fixture::{self, Fixture};
use millwright_testkit::{Clock, FixedClock};
use proptest::prelude::*;
use semver::Version;

const POLICY_LABEL: &str = "acme/.github/millwright/policy.md";

fn root(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/policy")
        .join(path)
}

fn policy_file(case: &Fixture) -> Result<SourceFile, String> {
    let text = std::fs::read_to_string(case.path().join("policy.md")).map_err(|e| e.to_string())?;
    Ok(SourceFile {
        path: POLICY_LABEL.to_owned(),
        text,
    })
}

fn case_named(dir: &str, name: &str) -> Fixture {
    fixture::cases(&root(dir))
        .expect("fixture cases")
        .into_iter()
        .find(|case| case.name() == name)
        .expect("the case exists")
}

fn render(findings: &[Diagnostic]) -> String {
    findings
        .iter()
        .map(|finding| human(finding, Style::Plain))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn expected_code(case: &str) -> Result<&'static str, String> {
    let prefix = case.split('-').next().unwrap_or_default();
    millwright_diag::lookup(prefix)
        .map(|code| code.id)
        .ok_or_else(|| format!("{prefix} is not a registered code"))
}

fn frontmatter_of(file: &SourceFile) -> Result<String, String> {
    let split = frontmatter::split(&file.text).map_err(|e| format!("{e:?}"))?;
    Ok(split.frontmatter.to_owned())
}

#[test]
fn valid_policy_files_parse_and_fit_the_schema() {
    let checked = fixture::run_cases(&root("files/valid"), |case| {
        let file = policy_file(case)?;
        parse(&file, Some("acme")).map_err(|findings| render(&findings))?;
        serde_saphyr::from_str::<PolicyDocument>(&frontmatter_of(&file)?)
            .map_err(|error| format!("the schema types reject it: {error}"))?;
        Ok(())
    })
    .expect("every valid policy parses");
    assert!(checked >= 3, "only {checked} valid policy files ran");
}

#[test]
fn invalid_policy_files_report_the_code_in_their_name() {
    let checked = fixture::run_cases(&root("files/invalid"), |case| {
        let expected = expected_code(case.name())?;
        let findings = parse(&policy_file(case)?, Some("acme"))
            .err()
            .ok_or("the policy parsed")?;
        let wrong: Vec<&str> = findings
            .iter()
            .map(|finding| finding.code().id)
            .filter(|id| *id != expected)
            .collect();
        if !wrong.is_empty() {
            return Err(format!("expected only {expected}, also got {wrong:?}"));
        }
        if findings
            .iter()
            .any(|finding| finding.severity() != Severity::Error)
        {
            return Err("a finding is not an error".to_owned());
        }
        insta::with_settings!({ snapshot_suffix => case.name() }, {
            insta::assert_snapshot!(render(&findings));
        });
        Ok(())
    })
    .expect("every invalid policy reports its code");
    assert!(checked >= 40, "only {checked} invalid policy files ran");
}

#[test]
fn the_schema_types_reject_unknown_keys() {
    for name in [
        "mw0501-unknown-key",
        "mw0501-extends-is-not-a-key",
        "mw0501-unknown-applies-key",
        "mw0501-unknown-rule-key",
        "mw0501-waiver-unknown-key",
        "mw0501-version-not-a-number",
    ] {
        let text = std::fs::read_to_string(root("files/invalid").join(name).join("policy.md"))
            .expect("fixture");
        let file = SourceFile {
            path: POLICY_LABEL.to_owned(),
            text,
        };
        let front = frontmatter_of(&file).expect("frontmatter");
        assert!(
            serde_saphyr::from_str::<PolicyDocument>(&front).is_err(),
            "{name} fits the schema types"
        );
    }
}

#[test]
fn the_policy_schema_matches_the_golden_file() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/v1/policy.json");
    let schema = json();
    if std::env::var_os("MW_UPDATE_SCHEMA").is_some() {
        std::fs::create_dir_all(golden.parent().expect("parent")).expect("create schema dir");
        std::fs::write(&golden, &schema).expect("write the golden file");
    }
    let committed = std::fs::read_to_string(&golden)
        .expect("schema/v1/policy.json exists; run with MW_UPDATE_SCHEMA=1 to write it");
    assert_eq!(
        committed, schema,
        "schema/v1/policy.json is stale; run `MW_UPDATE_SCHEMA=1 cargo test -p millwright-config --test policy`"
    );
}

/// The `context` file of an evaluation case.
struct World {
    home: Option<RepoName>,
    today: Date,
    mw: Version,
    lock: Option<Version>,
}

fn world(case: &Fixture) -> Result<World, String> {
    let text = std::fs::read_to_string(case.path().join("context")).map_err(|e| e.to_string())?;
    let pairs: BTreeMap<&str, &str> = text
        .lines()
        .filter_map(|line| line.split_once(": "))
        .collect();
    let version = |key: &str| pairs.get(key).map(|text| Version::parse(text));
    Ok(World {
        home: pairs
            .get("repo")
            .map(|text| RepoName::parse(text).ok_or("bad repo"))
            .transpose()?,
        today: Date::parse(pairs.get("today").ok_or("no today")?).ok_or("bad today")?,
        mw: version("mw").ok_or("no mw")?.map_err(|e| e.to_string())?,
        lock: version("lock").transpose().map_err(|e| e.to_string())?,
    })
}

fn evaluate_case(case: &Fixture) -> Result<Vec<Diagnostic>, String> {
    let policy = parse(&policy_file(case)?, Some("acme")).map_err(|findings| render(&findings))?;
    let files = read_factory_dir(&case.path().join(FACTORY_DIR), FACTORY_DIR)
        .map_err(|error| error.to_string())?;
    let resolved = resolve(&files);
    let others: Vec<String> = resolved
        .report
        .findings
        .iter()
        .filter(|finding| !finding.code().id.starts_with("MW-S"))
        .map(|finding| human(finding, Style::Plain))
        .collect();
    if !others.is_empty() {
        return Err(format!(
            "the factory is not clean:\n{}",
            others.join("\n\n")
        ));
    }
    let facts = resolved.facts.ok_or("no facts")?;
    let world = world(case)?;
    let context = Context {
        home: world.home.as_ref(),
        targets: &[],
        today: world.today,
        mw: &world.mw,
        lock: world.lock.as_ref(),
    };
    Ok(evaluate(&policy, &facts, &context).findings)
}

fn codes_of(findings: &[Diagnostic]) -> Vec<&'static str> {
    let mut codes: Vec<&str> = findings.iter().map(|finding| finding.code().id).collect();
    codes.sort_unstable();
    codes.dedup();
    codes
}

fn expected_codes(case: &Fixture) -> Vec<String> {
    std::fs::read_to_string(case.path().join("expect"))
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn check_evaluation(case: &Fixture, errors: bool) -> Result<(), String> {
    let findings = evaluate_case(case)?;
    if codes_of(&findings) != expected_codes(case) {
        return Err(format!(
            "expected {:?}, got {:?}\n{}",
            expected_codes(case),
            codes_of(&findings),
            render(&findings)
        ));
    }
    let has_error = findings
        .iter()
        .any(|finding| finding.severity() == Severity::Error);
    if has_error != errors {
        return Err(format!("errors expected: {errors}\n{}", render(&findings)));
    }
    if !findings.is_empty() {
        insta::with_settings!({ snapshot_suffix => case.name() }, {
            insta::assert_snapshot!(render(&findings));
        });
    }
    Ok(())
}

#[test]
fn evaluation_errors_report_the_expected_codes() {
    let checked = fixture::run_cases(&root("evaluate/invalid"), |case| {
        check_evaluation(case, true)
    })
    .expect("every invalid factory reports its codes");
    assert!(checked >= 20, "only {checked} cases ran");
}

#[test]
fn evaluation_warnings_do_not_fail() {
    let checked = fixture::run_cases(&root("evaluate/warnings"), |case| {
        check_evaluation(case, false)
    })
    .expect("every warned factory reports its codes");
    assert!(checked >= 3, "only {checked} cases ran");
}

#[test]
fn compliant_factories_have_no_findings() {
    let checked = fixture::run_cases(&root("evaluate/valid"), |case| {
        check_evaluation(case, false)
    })
    .expect("every valid factory passes");
    assert!(checked >= 10, "only {checked} cases ran");
}

#[test]
fn a_waiver_without_a_reason_fails_for_every_reader() {
    let checked = fixture::run_cases(&root("files/invalid"), |case| {
        if !case.name().starts_with("mw0505-") {
            return Ok(());
        }
        let file = policy_file(case)?;
        for owner in [None, Some("acme"), Some("another-org")] {
            let findings = parse(&file, owner).err().ok_or("the policy parsed")?;
            if codes_of(&findings) != ["MW0505"] {
                return Err(format!("owner {owner:?}: {:?}", codes_of(&findings)));
            }
        }
        Ok(())
    })
    .expect("a reasonless waiver never parses");
    assert!(checked >= 4);
}

#[test]
fn waivers_expire_the_day_after_their_expiry_by_the_clock() {
    let case = case_named("evaluate/valid", "waiver-on-its-last-day");
    let policy = parse(&policy_file(&case).expect("policy"), Some("acme")).expect("parses");
    let files =
        read_factory_dir(&case.path().join(FACTORY_DIR), FACTORY_DIR).expect("factory files");
    let facts = resolve(&files).facts.expect("facts");
    let home = RepoName::parse("acme/web");
    let mw = Version::new(0, 2, 0);

    let start = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_169_600);
    let clock = FixedClock::new(start);
    let findings_at = |clock: &FixedClock| {
        let seconds = clock
            .now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs();
        let context = Context {
            home: home.as_ref(),
            targets: &[],
            today: Date::from_unix_seconds(seconds),
            mw: &mw,
            lock: None,
        };
        codes_of(&evaluate(&policy, &facts, &context).findings)
    };

    assert!(findings_at(&clock).is_empty(), "00:00 on the last day");
    clock.advance(Duration::from_secs(86_399));
    assert!(findings_at(&clock).is_empty(), "23:59:59 on the last day");
    clock.advance(Duration::from_secs(1));
    assert_eq!(findings_at(&clock), ["MW0500", "MW0504"], "the next day");
}

#[test]
fn enforce_from_turns_a_warning_into_an_error_by_the_clock() {
    let case = case_named("evaluate/warnings", "mw0500-enforce-from-tomorrow");
    let policy = parse(&policy_file(&case).expect("policy"), Some("acme")).expect("parses");
    let files =
        read_factory_dir(&case.path().join(FACTORY_DIR), FACTORY_DIR).expect("factory files");
    let facts = resolve(&files).facts.expect("facts");
    let home = RepoName::parse("acme/web");
    let mw = Version::new(0, 2, 0);
    let severity_on = |today: &str| {
        let context = Context {
            home: home.as_ref(),
            targets: &[],
            today: Date::parse(today).expect("date"),
            mw: &mw,
            lock: None,
        };
        let findings = evaluate(&policy, &facts, &context).findings;
        findings.first().map(Diagnostic::severity)
    };
    assert_eq!(severity_on("2026-12-02"), Some(Severity::Warning));
    assert_eq!(severity_on("2026-12-03"), Some(Severity::Error));
}

#[test]
fn a_factory_in_several_repositories_is_covered_when_any_is_selected() {
    let case = case_named("evaluate/valid", "not-covered-by-applies-to");
    let policy = parse(&policy_file(&case).expect("policy"), Some("acme")).expect("parses");
    let outside = RepoName::parse("other/web").expect("repo");
    let inside = RepoName::parse("acme/web").expect("repo");
    assert!(!policy.covers(std::slice::from_ref(&outside)));
    assert!(policy.covers(&[outside.clone(), inside]));
    assert!(policy.covers(&[]), "an unknown repository is covered");
}

fn factory_with_budget(cents: u32) -> Vec<SourceFile> {
    let budget = format!("{}.{:02}usd", cents / 100, cents % 100);
    vec![SourceFile {
        path: ".millwright/agents/coder.md".to_owned(),
        text: format!(
            "---\ndescription: Do it.\nprovider: claude-code-action\ntrigger: intake\nlimits: {{ budget: {budget} }}\n---\nWork.\n"
        ),
    }]
}

fn gate_text(level: u8) -> &'static str {
    match level {
        0 => "",
        1 => "approval:\n  after: { wait-for: command }\n",
        _ => "approval:\n  after: { wait-for: pr-merged }\n",
    }
}

fn factory_with_gates(coder: u8, reviewer: u8) -> Vec<SourceFile> {
    let file = |path: &str, text: String| SourceFile {
        path: format!(".millwright/agents/{path}"),
        text,
    };
    vec![
        file(
            "coder.md",
            format!(
                "---\ndescription: Do it.\nprovider: claude-code-action\ntrigger: intake\noutputs:\n  open-pr: {{ max: 1 }}\n{}---\nWork.\n",
                gate_text(coder)
            ),
        ),
        file(
            "reviewer.md",
            format!(
                "---\ndescription: Review it.\nprovider: claude-code-action\ntrigger: coder.done\n{}---\nReview.\n",
                gate_text(reviewer)
            ),
        ),
    ]
}

fn violations(files: &[SourceFile], rules: &str) -> usize {
    let policy = parse(
        &SourceFile {
            path: POLICY_LABEL.to_owned(),
            text: format!("---\nversion: 1\nname: acme-baseline\nrules:\n{rules}---\n"),
        },
        Some("acme"),
    )
    .expect("policy parses");
    let facts = resolve(files).facts.expect("the factory is valid");
    let mw = Version::new(0, 2, 0);
    let context = Context {
        home: None,
        targets: &[],
        today: Date::parse("2026-12-02").expect("date"),
        mw: &mw,
        lock: None,
    };
    evaluate(&policy, &facts, &context).findings.len()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn a_lower_budget_never_creates_a_violation(a in 1u32..5_000, b in 1u32..5_000) {
        let (low, high) = (a.min(b), a.max(b));
        let rule = "  - id: cap\n    field: agent.limits.budget\n    at-most: 20usd\n";
        let tight = violations(&factory_with_budget(low), rule);
        let loose = violations(&factory_with_budget(high), rule);
        prop_assert!(tight <= loose, "{low} -> {tight}, {high} -> {loose}");
    }

    #[test]
    fn a_higher_floor_budget_never_creates_a_violation(a in 1u32..5_000, b in 1u32..5_000) {
        let (low, high) = (a.min(b), a.max(b));
        let rule = "  - id: floor\n    field: agent.limits.budget\n    at-least: 20usd\n";
        let tight = violations(&factory_with_budget(high), rule);
        let loose = violations(&factory_with_budget(low), rule);
        prop_assert!(tight <= loose, "{high} -> {tight}, {low} -> {loose}");
    }

    #[test]
    fn a_stronger_approval_never_creates_a_violation(
        coder in 0u8..3, reviewer in 0u8..3, more_coder in 0u8..3, more_reviewer in 0u8..3,
    ) {
        let (strong_coder, strong_reviewer) = (coder.max(more_coder), reviewer.max(more_reviewer));
        let rule = "  - id: merge\n    field: graph.approval-after-open-pr\n    equals: true\n";
        let weak = violations(&factory_with_gates(coder, reviewer), rule);
        let strong = violations(&factory_with_gates(strong_coder, strong_reviewer), rule);
        prop_assert!(strong <= weak, "({coder},{reviewer}) -> {weak}, ({strong_coder},{strong_reviewer}) -> {strong}");
    }

    #[test]
    fn globs_never_panic(pattern in "[a-z*?/.-]{0,12}", owner in "[a-z.-]{1,8}", name in "[a-z.-]{1,8}") {
        if let (Some(glob), Some(repo)) = (RepoGlob::parse(&pattern), RepoName::parse(&format!("{owner}/{name}"))) {
            let _ = glob.matches(&repo);
        }
    }

    #[test]
    fn a_date_reads_back_what_it_prints(seconds in 0u64..4_000_000_000) {
        let date = Date::from_unix_seconds(seconds);
        prop_assert_eq!(Date::parse(&date.to_string()), Some(date));
        prop_assert!(Date::from_unix_seconds(seconds + 86_400) > date);
    }
}
