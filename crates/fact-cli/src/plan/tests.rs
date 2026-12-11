//! `fact plan` end to end: real factory files, a replayed GitHub, and the printed result.

use std::sync::Arc;

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::http::HttpTransport;
use fact_testkit::github::FakeGitHub;
use fact_testkit::http::ReplayTransport;

use super::*;
use crate::cli::{Cli, Command};
use crate::testing::{cassette_path, factory_path, fake_token};

fn deps(token: bool, transport: Option<Arc<ReplayTransport>>) -> AuthDeps {
    crate::testing::deps(
        token,
        transport.map(|replay| replay as Arc<dyn HttpTransport>),
    )
}

fn replay(name: &str) -> Arc<ReplayTransport> {
    Arc::new(ReplayTransport::from_file(&cassette_path(name)).expect("the cassette loads"))
}

fn plan(args: &[&str], factory: &str, deps: &AuthDeps) -> (u8, String, String) {
    plan_in(&factory_path(factory), args, deps)
}

/// Writes the workflow files into a copy of a factory, as `fact apply --skip-remote` does.
fn write_workflows(directory: &str) {
    let cli = Cli::try_parse_from([
        "fact",
        "--directory",
        directory,
        "--repo",
        "acme/web",
        "--yes",
        "apply",
        "--skip-remote",
    ])
    .expect("the command line parses");
    let Command::Apply(apply_args) = &cli.command else {
        panic!("not an apply command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    let mut prompter = crate::apply::LivePrompter::new(&cli.global);
    let code = crate::apply::run_with_deps(
        apply_args,
        &cli.global,
        &deps(false, None),
        &mut prompter,
        &mut output,
    );
    assert_eq!(code, 0);
}

fn plan_in(directory: &str, args: &[&str], deps: &AuthDeps) -> (u8, String, String) {
    let mut line = vec![
        "fact",
        "--directory",
        directory,
        "--repo",
        "acme/web",
        "plan",
    ];
    line.extend_from_slice(args);
    let cli = Cli::try_parse_from(&line).expect("the command line parses");
    let Command::Plan(plan_args) = &cli.command else {
        panic!("not a plan command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
    let code = run_with_deps(plan_args, &cli.global, deps, &mut output);
    let (out, err) = output.into_parts();
    let out = String::from_utf8(out.into_inner()).expect("stdout is text");
    let err = String::from_utf8(err.into_inner()).expect("stderr is text");
    let human = !args
        .iter()
        .any(|arg| arg.contains("json") || arg.contains("markdown"));
    if human {
        for line in out.lines().chain(err.lines()) {
            assert!(
                line.chars().count() <= 100,
                "a human line is wider than 100 columns: {line}"
            );
        }
    }
    (code, out, err)
}

fn repo() -> FakeGitHub {
    let github = FakeGitHub::new("acme", "web");
    github.set_up_app();
    github
}

fn online(cassette: &str, args: &[&str], factory: &str) -> (u8, String, String) {
    let transport = replay(cassette);
    let deps = deps(true, Some(Arc::clone(&transport)));
    let result = plan(args, factory, &deps);
    assert_eq!(
        transport.remaining(),
        0,
        "plan made fewer reads than the cassette recorded"
    );
    assert!(!result.1.contains(&fake_token()) && !result.2.contains(&fake_token()));
    result
}

#[test]
fn a_new_factory_shows_its_authority_and_what_apply_would_create() {
    let (code, out, err) = online("plan-new", &[], "factory");
    assert_eq!(code, 0, "{out}{err}");
    insta::assert_snapshot!("new_human", out);
}

fn versionless(text: &str) -> String {
    let mut document: serde_json::Value = serde_json::from_str(text).expect("stdout is JSON");
    document["fact_version"] = "[version]".into();
    // A workflow file and the lock embed the fact version, so their digests change with every
    // release.
    for change in document["changes"].as_array_mut().into_iter().flatten() {
        let workflow = change["address"].as_str().is_some_and(|address| {
            address.starts_with("github-actions") || address.starts_with("fact.lock.")
        });
        if workflow {
            for field in change["fields"].as_array_mut().into_iter().flatten() {
                field["after"] = "[digest]".into();
            }
        }
    }
    serde_json::to_string_pretty(&document).expect("the document prints")
}

#[test]
fn json_of_a_new_factory_is_the_plan_document() {
    let (code, out, err) = online("plan-new", &["--format", "json"], "factory");
    assert_eq!(code, 0, "{out}{err}");
    insta::assert_snapshot!("new_json", versionless(&out));
}

#[test]
fn a_factory_that_matches_github_has_no_changes() {
    let directory = factory_path("factory");
    write_workflows(&directory);
    let transport = replay("plan-unchanged");
    let deps = deps(true, Some(Arc::clone(&transport)));
    let (code, out, err) = plan_in(&directory, &["--exit-code"], &deps);
    assert_eq!(code, 0, "{out}{err}");
    insta::assert_snapshot!("unchanged_human", out);
}

#[test]
fn changes_on_a_factory_that_exists_show_authority_first_then_every_action() {
    let (code, out, err) = online("plan-change", &[], "changed");
    assert_eq!(code, 0, "{out}{err}");
    insta::assert_snapshot!("change_human", out);
}

#[test]
fn exit_code_is_eight_when_there_are_changes() {
    let (code, out, _) = online("plan-change", &["--exit-code"], "changed");
    assert_eq!(code, 8, "{out}");
}

#[test]
fn json_counts_each_action_and_names_the_reason() {
    let (code, out, err) = online("plan-change", &["--format", "json"], "changed");
    assert_eq!(code, 0, "{err}");
    let document: serde_json::Value = serde_json::from_str(&out).expect("stdout is JSON");
    assert_eq!(document["schema"], "fact.plan/v1");
    assert_eq!(document["repository"], "acme/web");
    assert_eq!(document["graph_changed"], false);
    assert_eq!(document["authority_baseline"], "default_branch");
    let summary = &document["summary"];
    assert_eq!(
        (
            summary["create"].as_u64(),
            summary["update"].as_u64(),
            summary["delete"].as_u64()
        ),
        (Some(10), Some(2), Some(1)),
        "{summary}"
    );
    let reasons: Vec<(String, String, String)> = document["changes"]
        .as_array()
        .expect("changes is a list")
        .iter()
        .map(|change| {
            (
                change["address"].as_str().unwrap_or_default().to_owned(),
                change["action"].as_str().unwrap_or_default().to_owned(),
                change["reason"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let has = |address: &str, action: &str, reason: &str| {
        reasons
            .iter()
            .any(|(a, b, c)| a == address && b == action && c == reason)
    };
    assert!(
        has("github-issues.label.fact:stage:queued", "create", "drift"),
        "{reasons:?}"
    );
    assert!(
        has("github-issues.label.fact:stage:coder", "update", "drift"),
        "{reasons:?}"
    );
    assert!(
        has(
            "github-issues.label.fact:stage:reviewer",
            "update",
            "config"
        ),
        "{reasons:?}"
    );
    assert!(
        has("github-issues.label.fact:stage:legacy", "delete", "removed"),
        "{reasons:?}"
    );
    assert!(
        has("github-issues.label.needs-tests", "create", "config"),
        "{reasons:?}"
    );
    let authority: Vec<&str> = document["authority_changes"]
        .as_array()
        .expect("authority_changes is a list")
        .iter()
        .filter_map(|change| change["path"].as_str())
        .collect();
    assert_eq!(
        authority,
        [
            "limits.budget",
            "outputs.add-labels.max",
            "outputs.add-labels.labels"
        ],
        "{authority:?}"
    );
    assert_eq!(document["observed_at"], "2026-12-02T00:40:12Z");
    insta::assert_snapshot!("change_json", versionless(&out));
}

#[test]
fn markdown_is_for_a_pull_request_comment() {
    let (code, out, err) = online("plan-change", &["--format", "markdown"], "changed");
    assert_eq!(code, 0, "{err}");
    insta::assert_snapshot!("change_markdown", out);
}

#[test]
fn refresh_only_reports_drift_and_nothing_else() {
    let (code, out, err) = online("plan-change-refresh", &["--refresh-only"], "changed");
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("Authority") && !out.contains("Flow"), "{out}");
    insta::assert_snapshot!("refresh_only", out);
}

#[test]
fn refresh_only_json_does_not_claim_a_baseline_it_never_read() {
    let (code, out, err) = online(
        "plan-change-refresh",
        &["--refresh-only", "--format", "json"],
        "changed",
    );
    assert_eq!(code, 0, "{err}");
    let document: serde_json::Value = serde_json::from_str(&out).expect("the plan is JSON");
    assert_eq!(document["authority_baseline"], "not_read", "{out}");
    assert_eq!(document["graph_changed"], false, "{out}");
    assert_eq!(
        document["authority_changes"],
        serde_json::json!([]),
        "{out}"
    );
    assert_eq!(
        document["permission_changes"],
        serde_json::json!([]),
        "{out}"
    );
}

#[test]
fn target_limits_the_plan_to_matching_addresses() {
    let (code, out, err) = online(
        "plan-change",
        &[
            "--target",
            "label.fact:stage:c*",
            "--target",
            "label.needs-tests",
        ],
        "changed",
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("fact:stage:coder") && out.contains("needs-tests"),
        "{out}"
    );
    assert!(
        !out.contains("legacy") && !out.contains("fact:stage:reviewer"),
        "{out}"
    );
    insta::assert_snapshot!("target", out);
}

#[test]
fn verbose_lists_what_mw_does_not_manage() {
    let transport = replay("plan-change");
    let deps = deps(true, Some(transport));
    let directory = factory_path("changed");
    let cli = Cli::try_parse_from([
        "fact",
        "-v",
        "--directory",
        &directory,
        "--repo",
        "acme/web",
        "plan",
    ])
    .expect("the command line parses");
    let Command::Plan(args) = &cli.command else {
        panic!("not a plan command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    assert_eq!(run_with_deps(args, &cli.global, &deps, &mut output), 0);
    let out = String::from_utf8(output.into_parts().0.into_inner()).expect("stdout is text");
    assert!(
        out.contains("      label.bug\n      label.enhancement"),
        "{out}"
    );
}

#[test]
fn files_on_the_default_branch_that_do_not_validate_say_so_and_skip_the_comparison() {
    let (code, out, err) = online("plan-baseline-invalid", &["--format", "json"], "factory");
    assert_eq!(code, 0, "{err}");
    let document: serde_json::Value = serde_json::from_str(&out).expect("stdout is JSON");
    assert_eq!(document["authority_baseline"], "unknown");
    assert_eq!(
        document["authority_changes"].as_array().map(Vec::len),
        Some(0)
    );
    let (_, human, _) = online("plan-baseline-invalid", &[], "factory");
    assert!(
        human.contains("Authority (the files on main have 2 errors, so changes cannot be shown;"),
        "{human}"
    );
}

#[test]
fn staged_previews_the_writes_without_credentials_or_network() {
    let deps = deps(false, None);
    let (code, out, err) = plan(&["--staged"], "changed", &deps);
    assert_eq!(code, 0, "{err}");
    insta::assert_snapshot!("staged_human", out);
    let (code, json, _) = plan(&["--staged", "--format", "json"], "changed", &deps);
    assert_eq!(code, 0);
    insta::assert_snapshot!("staged_json", versionless(&json));
    let (code, markdown, _) = plan(&["--staged", "--format", "markdown"], "changed", &deps);
    assert_eq!(code, 0);
    insta::assert_snapshot!("staged_markdown", markdown);
}

#[test]
fn staged_item_is_not_built_yet() {
    let deps = deps(false, None);
    let (code, out, err) = plan(&["--staged", "--item", "41"], "factory", &deps);
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("not yet implemented"), "{err}");
}

#[test]
fn explain_shows_where_each_setting_came_from() {
    let deps = deps(false, None);
    let (code, out, err) = plan(&["--explain", "coder"], "changed", &deps);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("coder (.fact/agents/coder.md)\n"), "{out}");
    assert!(
        out.contains("limits.budget") && out.contains("12usd"),
        "{out}"
    );
    let (code, out, err) = plan(&["--explain", "codr"], "changed", &deps);
    assert_eq!(code, 2, "{out}");
    assert!(
        err.contains("unknown agent `codr`") && err.contains("did you mean `coder`?"),
        "{err}"
    );
}

#[test]
fn an_invalid_factory_stops_before_any_remote_read() {
    let deps = deps(true, None);
    let (code, out, err) = plan(&[], "invalid", &deps);
    assert_eq!(code, 3, "{out}{err}");
    assert!(err.contains("MW0410"), "{err}");
    assert_eq!(out, "");
}

#[test]
fn offline_is_refused_with_the_network_exit_code() {
    let deps = deps(true, None);
    let directory = factory_path("factory");
    let cli = Cli::try_parse_from(["fact", "--offline", "--directory", &directory, "plan"])
        .expect("the command line parses");
    let Command::Plan(args) = &cli.command else {
        panic!("not a plan command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    assert_eq!(run_with_deps(args, &cli.global, &deps, &mut output), 7);
    let err = String::from_utf8(output.into_parts().1.into_inner()).expect("stderr is text");
    assert!(err.contains("MW0707"), "{err}");
}

#[test]
fn missing_credentials_exit_four() {
    let deps = deps(false, None);
    let (code, _, err) = plan(&[], "factory", &deps);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("MW0701"), "{err}");
}

#[test]
fn a_rejected_credential_exits_four_without_printing_it() {
    let transport = replay("plan-unauthorized");
    let deps = deps(true, Some(transport));
    let (code, out, err) = plan(&[], "factory", &deps);
    assert_eq!(code, 4, "{out}{err}");
    assert!(!err.contains(&fake_token()), "{err}");
}

#[test]
fn a_repository_that_cannot_be_seen_exits_four_with_the_fix() {
    let transport = replay("plan-repo-missing");
    let deps = deps(true, Some(transport));
    let (code, _, err) = plan(&[], "factory", &deps);
    assert_eq!(code, 4, "{err}");
    assert!(err.contains("--repo owner/name"), "{err}");
}

#[test]
fn an_inventory_that_cannot_be_read_stops_the_plan() {
    let transport = replay("plan-inventory-malformed");
    let deps = deps(true, Some(transport));
    let (code, out, err) = plan(&[], "factory", &deps);
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("MW0601"), "{err}");
}

#[test]
fn out_saves_the_plan_document_with_what_was_observed() {
    let path = std::env::temp_dir().join(format!("fact-plan-test-{}.json", std::process::id()));
    let path_text = path.display().to_string();
    let (code, out, err) = online("plan-change", &["--out", &path_text], "changed");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("fact will make these changes"), "{out}");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("the plan was saved"))
            .expect("the saved plan is JSON");
    std::fs::remove_file(&path).ok();
    assert_eq!(saved["schema"], "fact.plan/v1");
    assert!(
        saved["graph_digest"]
            .as_str()
            .is_some_and(|d| d.starts_with("sha256:"))
    );
    let observed = saved["observed"].as_object().expect("observed is a map");
    assert!(observed.contains_key("github-issues.label.fact:stage:coder"));
    assert!(
        observed
            .values()
            .all(|digest| digest.as_str().is_some_and(|d| d.starts_with("sha256:")))
    );
}

mod secrets {

    use super::*;

    fn against(github: &FakeGitHub, args: &[&str]) -> (u8, String, String) {
        let transport = Arc::new(github.clone()) as Arc<dyn HttpTransport>;
        plan(
            args,
            "factory",
            &crate::testing::deps(true, Some(transport)),
        )
    }

    #[test]
    fn a_missing_secret_is_a_blocked_row_with_the_command_that_fixes_it() {
        let github = repo();
        let (code, out, _) = against(&github, &["--exit-code"]);
        assert_eq!(code, 8, "{out}");
        assert!(out.contains("  Variables and secrets\n"), "{out}");
        assert!(
            out.contains("! missing  secret FACT_ANTHROPIC_API_KEY   set it: fact secrets set FACT_ANTHROPIC_API_KEY"),
            "{out}"
        );
        assert!(
            out.contains(
                "Blocked: 1 missing secret. `fact apply` stops before the steps that need it."
            ),
            "{out}"
        );
        assert!(
            out.contains("Next: fact secrets set FACT_ANTHROPIC_API_KEY && fact apply"),
            "{out}"
        );
    }

    #[test]
    fn an_existing_secret_is_not_in_the_plan() {
        let github = repo();
        github.put_secret("FACT_ANTHROPIC_API_KEY", "a value");
        let (code, out, _) = against(&github, &[]);
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains("secret"), "{out}");
    }

    #[test]
    fn json_lists_the_missing_secret_as_a_blocked_change() {
        let github = repo();
        let (_, out, _) = against(&github, &["--format", "json"]);
        let document: serde_json::Value = serde_json::from_str(&out).expect("one JSON document");
        let change = document["changes"]
            .as_array()
            .expect("changes")
            .iter()
            .find(|change| change["address"] == "github-actions.secret.FACT_ANTHROPIC_API_KEY")
            .expect("the secret is a change");
        assert_eq!(change["action"], "blocked");
        assert_eq!(
            change["help"][0],
            "set it: fact secrets set FACT_ANTHROPIC_API_KEY"
        );
    }

    #[test]
    fn a_credential_that_cannot_read_secrets_gets_a_note_and_no_rows() {
        let github = repo();
        github.forbid_secret_names(true);
        let (_, out, err) = against(&github, &[]);
        assert!(!out.contains("secret"), "{out}");
        assert!(err.contains("Secrets not checked"), "{err}");
    }

    #[test]
    fn a_secret_that_an_organization_shares_with_the_repository_counts() {
        let github = repo();
        github.put_org_secret(
            "FACT_ANTHROPIC_API_KEY",
            "a value",
            "selected",
            &[FakeGitHub::repository_id()],
        );
        let (_, out, _) = against(&github, &[]);
        assert!(!out.contains("missing"), "{out}");
    }
}

mod policy {
    use std::fs;
    use std::path::Path;

    use fact_config::lock::Lock;

    use super::*;

    const POLICY_WITH_WAIVER: &str = "\
---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 5usd
waivers:
  - rule: budget-cap
    repo: acme/web
    agent: coder
    reason: \"Migration task needs extra budget.\"
    expires: 2027-01-01
---
";

    const STRICT_POLICY: &str = "\
---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 5usd
---
";

    fn against(directory: &str, github: &FakeGitHub, args: &[&str]) -> (u8, String, String) {
        let transport = Arc::new(github.clone()) as Arc<dyn HttpTransport>;
        plan_in(
            directory,
            args,
            &crate::testing::deps(true, Some(transport)),
        )
    }

    fn apply_yes(directory: &str, github: &FakeGitHub, args: &[&str]) -> u8 {
        let mut line = vec![
            "fact",
            "--directory",
            directory,
            "--repo",
            "acme/web",
            "--yes",
            "apply",
        ];
        line.extend_from_slice(args);
        let cli = Cli::try_parse_from(&line).expect("apply parses");
        let Command::Apply(apply_args) = &cli.command else {
            panic!("not apply");
        };
        let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
        let mut output = Output::new(plain(), plain()).with_widths(Some(100), Some(100));
        let mut prompter = crate::apply::LivePrompter::new(&cli.global);
        let transport = Arc::new(github.clone()) as Arc<dyn HttpTransport>;
        crate::apply::run_with_deps(
            apply_args,
            &cli.global,
            &crate::testing::deps(true, Some(transport)),
            &mut prompter,
            &mut output,
        )
    }

    #[test]
    fn org_policy_and_waivers_appear_in_human_markdown_and_json() {
        let github = repo();
        github.put_secret("FACT_ANTHROPIC_API_KEY", "a value");
        github.put_remote_file(
            "acme/.github",
            "fact/policy.md",
            None,
            POLICY_WITH_WAIVER,
            "3f2a91c000000000000000000000000000000000",
        );
        let directory = factory_path("factory");

        let (code, out, err) = against(&directory, &github, &[]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(out.contains("Policy\n"), "{out}");
        assert!(out.contains("  name     acme-baseline\n"), "{out}");
        assert!(
            out.contains("  source   acme/.github/fact/policy.md (3f2a91c)\n"),
            "{out}"
        );
        assert!(out.contains("  digest   sha256:"), "{out}");
        assert!(
            out.contains(
                "  waiver   budget-cap on acme/web (coder): Migration task needs extra budget."
            ),
            "{out}"
        );
        assert!(out.contains("expires 2027-01-01"), "{out}");
        insta::assert_snapshot!("policy_human", out);

        let (code, md, err) = against(&directory, &github, &["--format", "markdown"]);
        assert_eq!(code, 0, "{md}{err}");
        assert!(md.contains("### Policy\n"), "{md}");
        assert!(md.contains("name     acme-baseline"), "{md}");
        insta::assert_snapshot!("policy_markdown", md);

        let (code, json_out, err) = against(&directory, &github, &["--format", "json"]);
        assert_eq!(code, 0, "{json_out}{err}");
        let doc: serde_json::Value = serde_json::from_str(&json_out).expect("json");
        assert_eq!(doc["policy"]["status"], "applied");
        assert_eq!(doc["policy"]["name"], "acme-baseline");
        assert_eq!(doc["policy"]["waivers"][0]["rule"], "budget-cap");
    }

    #[test]
    fn policy_violation_shows_in_plan_and_exits_three_unless_ignored() {
        let github = repo();
        github.put_secret("FACT_ANTHROPIC_API_KEY", "a value");
        github.put_remote_file(
            "acme/.github",
            "fact/policy.md",
            None,
            STRICT_POLICY,
            "3f2a91c000000000000000000000000000000000",
        );
        let directory = factory_path("factory");

        let (code, out, err) = against(&directory, &github, &[]);
        assert_eq!(code, 3, "{out}{err}");
        assert!(out.contains("error    MW0500:"), "{out}");
        assert!(
            out.contains("Blocked: org policy violations must be fixed before `fact apply`."),
            "{out}"
        );
        assert!(err.contains("MW0500"), "{err}");
        insta::assert_snapshot!("policy_violation_human", out);

        let (code, out, err) = against(&directory, &github, &["--ignore-policy"]);
        assert_eq!(code, 0, "{out}{err}");
        assert!(
            out.contains("  ignored  --ignore-policy is set; the required check still applies"),
            "{out}"
        );
        assert!(!err.contains("MW0500"), "{err}");
    }

    #[test]
    fn policy_digest_change_since_last_apply_is_reported_in_plan() {
        let github = repo();
        github.put_secret("FACT_ANTHROPIC_API_KEY", "a value");
        github.put_remote_file(
            "acme/.github",
            "fact/policy.md",
            None,
            POLICY_WITH_WAIVER,
            "1111111000000000000000000000000000000000",
        );
        let directory = factory_path("factory");
        assert_eq!(apply_yes(&directory, &github, &[]), 0);

        let updated_policy = format!("{POLICY_WITH_WAIVER}Updated note.\n");
        github.put_remote_file(
            "acme/.github",
            "fact/policy.md",
            None,
            &updated_policy,
            "2222222000000000000000000000000000000000",
        );

        let (code, out, err) = against(&directory, &github, &["--exit-code"]);
        assert_eq!(code, 8, "{out}{err}");
        assert!(
            out.contains("  changed  org policy changed since the last apply\n"),
            "{out}"
        );
        assert!(out.contains("the org policy changed"), "{out}");

        let lock_text =
            fs::read_to_string(Path::new(&directory).join(".fact/agents/fact.lock")).expect("lock");
        let parsed = Lock::parse(&lock_text).expect("valid lock");
        assert_eq!(
            parsed.policy.as_ref().and_then(|p| p.commit.as_deref()),
            Some("1111111000000000000000000000000000000000")
        );
    }
}

mod pull_request_setting {
    use super::*;

    fn against(github: &FakeGitHub, factory: &str, args: &[&str]) -> (u8, String, String) {
        github.put_secret("FACT_ANTHROPIC_API_KEY", "a value");
        let transport = Arc::new(github.clone()) as Arc<dyn HttpTransport>;
        plan(args, factory, &crate::testing::deps(true, Some(transport)))
    }

    #[test]
    fn a_token_only_factory_that_opens_pull_requests_needs_the_setting_on() {
        let github = FakeGitHub::new("acme", "web");
        let (code, out, _) = against(&github, "token-only", &["--exit-code"]);
        assert_eq!(code, 8, "{out}");
        assert!(out.contains("manual setting create-pull-requests"), "{out}");
        assert!(
            out.contains("turn on \"Allow GitHub Actions to create and approve pull requests\""),
            "{out}"
        );
        assert!(
            out.contains("https://github.com/acme/web/settings/actions"),
            "{out}"
        );
        insta::assert_snapshot!("token_only_setting_off", out);
    }

    #[test]
    fn the_json_plan_marks_the_setting_as_a_manual_change() {
        let github = FakeGitHub::new("acme", "web");
        let (_, out, _) = against(&github, "token-only", &["--format", "json"]);
        let document: serde_json::Value = serde_json::from_str(&out).expect("one JSON document");
        let change = document["changes"]
            .as_array()
            .expect("changes")
            .iter()
            .find(|change| change["address"] == "github-actions.setting.create-pull-requests")
            .expect("the setting is a change");
        assert_eq!(change["action"], "manual");
    }

    #[test]
    fn the_setting_being_on_leaves_no_row() {
        let github = FakeGitHub::new("acme", "web");
        github.set_pull_request_creation(true);
        let (_, out, _) = against(&github, "token-only", &[]);
        assert!(!out.contains("create-pull-requests"), "{out}");
        assert!(!out.contains("Allow GitHub Actions"), "{out}");
    }

    #[test]
    fn a_factory_with_an_app_does_not_read_the_setting() {
        let github = repo();
        let (_, out, _) = against(&github, "factory", &[]);
        assert!(!out.contains("create-pull-requests"), "{out}");
    }
}

mod targets {
    use fact_testkit::github::FakeOrganization;

    use super::*;

    fn organization() -> (FakeGitHub, FakeGitHub, FakeGitHub, Arc<dyn HttpTransport>) {
        let home = repo();
        for name in ["FACT_ANTHROPIC_API_KEY", "FACT_CURSOR_API_KEY"] {
            home.put_secret(name, "a value");
        }
        let api = FakeGitHub::new("acme", "api");
        let docs = FakeGitHub::new("acme", "docs");
        let transport: Arc<dyn HttpTransport> = Arc::new(FakeOrganization::new(vec![
            home.clone(),
            api.clone(),
            docs.clone(),
        ]));
        (home, api, docs, transport)
    }

    fn against(transport: &Arc<dyn HttpTransport>, args: &[&str]) -> (u8, String, String) {
        plan(
            args,
            "targets",
            &crate::testing::deps(true, Some(Arc::clone(transport))),
        )
    }

    #[test]
    fn each_target_gets_a_section_that_creates_its_forwarding_workflow() {
        let (_, _, _, transport) = organization();
        let (code, out, err) = against(&transport, &["--exit-code"]);
        assert_eq!(code, 8, "{out}{err}");
        assert!(
            out.contains("  Repository acme/api (apply opens a pull request there; a human merges it)\n  + create   workflow fact-forward"),
            "{out}"
        );
        insta::assert_snapshot!("targets_human", out);
        assert!(out.contains("  Repository acme/docs ("), "{out}");
        assert!(out.contains("fact:repo:api"), "{out}");
        assert!(out.contains("fact:repo:docs"), "{out}");
    }

    #[test]
    fn json_addresses_a_target_resource_with_its_repository() {
        let (_, _, _, transport) = organization();
        let (code, out, err) = against(&transport, &["--format", "json"]);
        assert_eq!(code, 0, "{out}{err}");
        insta::assert_snapshot!("targets_json", versionless(&out));
        let document: serde_json::Value = serde_json::from_str(&out).expect("stdout is JSON");
        let addresses: Vec<&str> = document["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|change| change["address"].as_str())
            .filter(|address| address.contains('['))
            .collect();
        assert_eq!(
            addresses,
            [
                "github-actions[acme/api].workflow.fact-forward",
                "github-actions[acme/docs].workflow.fact-forward"
            ]
        );
    }
}

#[test]
fn plan_prints_the_workload_identity_issuer_and_rule_for_claude_managed_stages() {
    let github = FakeGitHub::new("acme", "web");
    github.set_up_app();
    let managed = fact_testkit::managed::FakeManagedAgents::new("anthropic-test-key");
    let mut deps = crate::testing::deps(
        true,
        Some(Arc::new(crate::testing::WithManaged {
            github: github.clone(),
            managed,
        }) as Arc<dyn HttpTransport>),
    );
    deps.env = Arc::new(crate::testing::Env(std::collections::BTreeMap::from([
        ("GH_TOKEN".to_owned(), fake_token()),
        (
            "ANTHROPIC_API_KEY".to_owned(),
            "anthropic-test-key".to_owned(),
        ),
    ])));
    let (code, out, err) = plan(&["-v"], "managed", &deps);
    assert_eq!(code, 0, "{out}\n{err}");
    for line in [
        "agent planner",
        "agent coder",
        "environment fact-acme-web",
        "environment fact-agents",
        "variable ANTHROPIC_FEDERATION_RULE_ID",
    ] {
        assert!(out.contains(line), "{line} in {out}");
    }
    assert!(
        err.contains("\"issuer_url\": \"https://token.actions.githubusercontent.com\""),
        "{err}"
    );
    assert!(
        err.contains("\"subject_prefix\": \"repo:acme/web:environment:fact-agents\""),
        "{err}"
    );
    assert!(
        err.contains("\"oauth_scope\": \"workspace:developer\""),
        "{err}"
    );
}
