//! `mw plan` end to end: real factory files, a replayed GitHub, and the printed result.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use millwright_adapters::auth::{
    BrowserOpener, DEFAULT_GITHUB_WEB_URL, EnvLookup, GhCli, TokenStore, TokenStoreError,
};
use millwright_adapters::github::DEFAULT_GITHUB_API_URL;
use millwright_adapters::http::{HttpTransport, ZeroJitter};
use millwright_adapters::secret::SecretString;
use millwright_testkit::SyncClock;
use millwright_testkit::http::ReplayTransport;

use super::*;
use crate::cli::{Cli, Command};

#[derive(Debug, Default)]
struct Env(BTreeMap<String, String>);

impl EnvLookup for Env {
    fn var(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

#[derive(Debug)]
struct EmptyStore;

impl TokenStore for EmptyStore {
    fn get(&self, _: &str, _: &str) -> Result<Option<SecretString>, TokenStoreError> {
        Ok(None)
    }

    fn set(&self, _: &str, _: &str, _: &SecretString) -> Result<(), TokenStoreError> {
        Ok(())
    }

    fn delete(&self, _: &str, _: &str) -> Result<bool, TokenStoreError> {
        Ok(false)
    }
}

#[derive(Debug)]
struct NoGh;

impl GhCli for NoGh {
    fn auth_token(&self) -> Result<Option<SecretString>, String> {
        Ok(None)
    }
}

#[derive(Debug)]
struct NoBrowser;

impl BrowserOpener for NoBrowser {
    fn open(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn fake_token() -> String {
    format!("{}{}", "ghp_", "FAKE0000000000000000000000000000000")
}

fn cassette_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../millwright-testkit/tests/cassettes")
        .join(format!("{name}.json"))
}

fn factory_path(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/plan")
        .join(name)
        .display()
        .to_string()
}

fn deps(token: bool, transport: Option<Arc<ReplayTransport>>) -> AuthDeps {
    let clock = Arc::new(SyncClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_172_012),
    ));
    let env = if token {
        Env(BTreeMap::from([("GH_TOKEN".to_owned(), fake_token())]))
    } else {
        Env::default()
    };
    AuthDeps {
        env: Arc::new(env),
        store: Arc::new(EmptyStore),
        gh: Arc::new(NoGh),
        browser: Arc::new(NoBrowser),
        transport: transport.map(|replay| replay as Arc<dyn HttpTransport>),
        clock: clock.clone(),
        sleeper: clock,
        jitter: Arc::new(ZeroJitter),
        api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
        web_base_url: DEFAULT_GITHUB_WEB_URL.to_owned(),
    }
}

fn replay(name: &str) -> Arc<ReplayTransport> {
    Arc::new(ReplayTransport::from_file(&cassette_path(name)).expect("the cassette loads"))
}

fn plan(args: &[&str], factory: &str, deps: &AuthDeps) -> (u8, String, String) {
    let directory = factory_path(factory);
    let mut line = vec![
        "mw",
        "--directory",
        &directory,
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
    document["mw_version"] = "[version]".into();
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
    let (code, out, err) = online("plan-unchanged", &["--exit-code"], "factory");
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
    assert_eq!(document["schema"], "mw.plan/v1");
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
        (Some(3), Some(2), Some(1)),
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
        has("github-issues.label.mw:stage:queued", "create", "drift"),
        "{reasons:?}"
    );
    assert!(
        has("github-issues.label.mw:stage:coder", "update", "drift"),
        "{reasons:?}"
    );
    assert!(
        has("github-issues.label.mw:stage:reviewer", "update", "config"),
        "{reasons:?}"
    );
    assert!(
        has("github-issues.label.mw:stage:legacy", "delete", "removed"),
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
            "label.mw:stage:c*",
            "--target",
            "label.needs-tests",
        ],
        "changed",
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("mw:stage:coder") && out.contains("needs-tests"),
        "{out}"
    );
    assert!(
        !out.contains("legacy") && !out.contains("mw:stage:reviewer"),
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
        "mw",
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
    assert!(
        out.starts_with("coder (.millwright/agents/coder.md)\n"),
        "{out}"
    );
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
    let cli = Cli::try_parse_from(["mw", "--offline", "--directory", &directory, "plan"])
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
    let path = std::env::temp_dir().join(format!("mw-plan-test-{}.json", std::process::id()));
    let path_text = path.display().to_string();
    let (code, out, err) = online("plan-change", &["--out", &path_text], "changed");
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("mw will make these changes"), "{out}");
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("the plan was saved"))
            .expect("the saved plan is JSON");
    std::fs::remove_file(&path).ok();
    assert_eq!(saved["schema"], "mw.plan/v1");
    assert!(
        saved["graph_digest"]
            .as_str()
            .is_some_and(|d| d.starts_with("sha256:"))
    );
    let observed = saved["observed"].as_object().expect("observed is a map");
    assert!(observed.contains_key("github-issues.label.mw:stage:coder"));
    assert!(
        observed
            .values()
            .all(|digest| digest.as_str().is_some_and(|d| d.starts_with("sha256:")))
    );
}
