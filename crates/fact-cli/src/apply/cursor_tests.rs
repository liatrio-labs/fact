//! End-to-end tests for Option 1: zero-workflow, zero-broker Cursor / Grok Build Automations
//! (`events.provider: cursor-automations`) + PKCE browser-poll auto-login + `.github/ISSUE_TEMPLATE/`.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::cursor::auth::{
    CursorCredentialStore, DEFAULT_CURSOR_API_URL, DEFAULT_CURSOR_WEB_URL, MemoryCredentialStore,
};
use fact_adapters::github::DEFAULT_GITHUB_API_URL;
use fact_adapters::http::{
    BoxFuture, HttpRequest, HttpResponse, HttpTransport, TransportError, ZeroJitter,
};
use fact_testkit::SyncClock;
use fact_testkit::github::FakeGitHub;
use serde_json::{Value, json};

use super::tests::{Script, apply_over};
use crate::auth::AuthDeps;
use crate::cli::{Cli, Command};
use crate::output::Output;
use crate::testing::{EmptyStore, Env, NoBrowser, NoGh, fake_cursor_access_token, fake_token};

const FACTORY_MD: &str = "\
---
version: 1
name: acme-web

project-tool:
  provider: github-issues
  intake:
    label: factory
    require-permission: triage
  stage-marker: label

events:
  provider: cursor-automations

profiles:
  cursor:
    provider: cursor
    model: composer-2

defaults:
  limits: { timeout: 30m, cooldown: 1m }
---
The acme-web factory.
";

const CODER_MD: &str = "\
---
description: Implement the issue and open a draft pull request.
profile: cursor
trigger: intake
outputs:
  open-pr: { max: 1, draft: true }
  comment: { max: 2 }
approval:
  after: { wait-for: pr-merged }
---
Read the issue and implement the requested change.
";

/// Stateful in-memory fake of Cursor's `api2.cursor.sh` (`/auth/poll`,
/// `/auth/exchange_user_api_key`, and `aiserver.v1.AutomationsService/*`).
#[derive(Debug, Default)]
struct FakeCursor {
    automations: Mutex<BTreeMap<String, Value>>,
    next_id: AtomicUsize,
    create_calls: AtomicUsize,
    update_calls: AtomicUsize,
    delete_calls: AtomicUsize,
    poll_calls: AtomicUsize,
    exchange_calls: AtomicUsize,
}

impl FakeCursor {
    fn serves(url: &str) -> bool {
        url.starts_with(DEFAULT_CURSOR_API_URL)
    }

    fn count(&self) -> usize {
        self.automations.lock().unwrap().len()
    }

    fn snapshot(&self) -> BTreeMap<String, Value> {
        self.automations.lock().unwrap().clone()
    }
}

impl FakeCursor {
    fn handle_rpc(&self, path: &str, body: &Value) -> HttpResponse {
        match path {
            "/aiserver.v1.AutomationsService/CreateAutomation" => {
                self.create_calls.fetch_add(1, Ordering::SeqCst);
                let id = format!("auto_{}", self.next_id.fetch_add(1, Ordering::SeqCst) + 1);
                let record = json!({
                    "automationId": id,
                    "name": body["name"],
                    "enabled": body["enabled"],
                    "scope": body["scope"],
                    "description": body["description"],
                    "workflow": body["workflow"],
                });
                self.automations.lock().unwrap().insert(id, record.clone());
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: json!({ "workflow": { "workflow": record } }).to_string(),
                }
            }
            "/aiserver.v1.AutomationsService/GetAutomation" => {
                let id = body["automationId"].as_str().unwrap_or_default();
                let found = self.automations.lock().unwrap().get(id).cloned();
                match found {
                    Some(record) => HttpResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: json!({ "workflow": { "workflow": record } }).to_string(),
                    },
                    None => HttpResponse {
                        status: 404,
                        headers: BTreeMap::new(),
                        body: json!({ "code": "not_found", "message": "not found" }).to_string(),
                    },
                }
            }
            "/aiserver.v1.AutomationsService/UpdateAutomation" => {
                self.update_calls.fetch_add(1, Ordering::SeqCst);
                let id = body["automationId"].as_str().unwrap_or_default().to_owned();
                let record = json!({
                    "automationId": id,
                    "name": body["name"],
                    "enabled": body["enabled"],
                    "scope": body["scope"],
                    "description": body["description"],
                    "workflow": body["workflow"],
                });
                self.automations.lock().unwrap().insert(id, record.clone());
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: json!({ "workflow": { "workflow": record } }).to_string(),
                }
            }
            "/aiserver.v1.AutomationsService/DeleteAutomation" => {
                self.delete_calls.fetch_add(1, Ordering::SeqCst);
                let id = body["automationId"].as_str().unwrap_or_default();
                self.automations.lock().unwrap().remove(id);
                HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: "{}".to_owned(),
                }
            }
            other => panic!("unexpected Cursor API request: {other}"),
        }
    }
}

impl HttpTransport for FakeCursor {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let path = request
                .url
                .strip_prefix(DEFAULT_CURSOR_API_URL)
                .unwrap_or(&request.url);

            if path.starts_with("/auth/poll?") {
                let n = self.poll_calls.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return Ok(HttpResponse {
                        status: 404,
                        headers: BTreeMap::new(),
                        body: r#"{"error":"pending"}"#.to_owned(),
                    });
                }
                return Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: json!({
                        "accessToken": fake_cursor_access_token(),
                        "refreshToken": "ref_FAKE_PKCE"
                    })
                    .to_string(),
                });
            }

            if path == "/auth/exchange_user_api_key" {
                self.exchange_calls.fetch_add(1, Ordering::SeqCst);
                return Ok(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: json!({
                        "accessToken": fake_cursor_access_token(),
                        "refreshToken": "ref_FAKE_EXCHANGED"
                    })
                    .to_string(),
                });
            }

            assert_eq!(
                request
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("connect-protocol-version"))
                    .map(|(_, v)| v.as_str()),
                Some("1"),
                "missing Connect-Protocol-Version: 1 header on {path}"
            );
            assert!(
                request
                    .headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("authorization")
                        && v.starts_with("Bearer ")),
                "missing Bearer Authorization header on {path}"
            );

            let body: Value =
                serde_json::from_str(request.body.as_deref().unwrap_or("{}")).unwrap();
            Ok(self.handle_rpc(path, &body))
        })
    }
}

#[derive(Debug)]
struct WithCursor {
    github: FakeGitHub,
    cursor: Arc<FakeCursor>,
}

impl HttpTransport for WithCursor {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        if FakeCursor::serves(&request.url) {
            self.cursor.send(request)
        } else {
            self.github.send(request)
        }
    }
}

fn make_factory_dir(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir()
        .join("fact-cursor-automations-e2e")
        .join(format!(
            "{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    let agents_dir = root.join(".fact/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(agents_dir.join("_factory.md"), FACTORY_MD).unwrap();
    fs::write(agents_dir.join("coder.md"), CODER_MD).unwrap();
    root
}

fn cursor_deps(
    github: &FakeGitHub,
    cursor: &Arc<FakeCursor>,
    api_key: Option<&str>,
    cursor_store: Arc<dyn CursorCredentialStore>,
) -> AuthDeps {
    let clock = Arc::new(SyncClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_172_012),
    ));
    let mut vars = BTreeMap::from([("GH_TOKEN".to_owned(), fake_token())]);
    if let Some(key) = api_key {
        vars.insert("CURSOR_API_KEY".to_owned(), key.to_owned());
    }
    let transport = Arc::new(WithCursor {
        github: github.clone(),
        cursor: Arc::clone(cursor),
    });
    AuthDeps {
        env: Arc::new(Env(vars)),
        store: Arc::new(EmptyStore),
        cursor_store,
        gh: Arc::new(NoGh),
        browser: Arc::new(NoBrowser),
        transport: Some(transport),
        clock: clock.clone(),
        sleeper: clock,
        jitter: Arc::new(ZeroJitter),
        api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
        web_base_url: fact_adapters::auth::DEFAULT_GITHUB_WEB_URL.to_owned(),
        cursor_api_base_url: DEFAULT_CURSOR_API_URL.to_owned(),
        cursor_web_base_url: DEFAULT_CURSOR_WEB_URL.to_owned(),
    }
}

#[test]
fn cursor_automations_apply_is_zero_workflow_idempotent_and_updates_in_place() {
    let root = make_factory_dir("create-update");
    let directory = root.join(".fact/agents").display().to_string();
    let github = FakeGitHub::new("acme", "web");
    let cursor = Arc::new(FakeCursor::default());
    let store = Arc::new(MemoryCredentialStore::default());
    let deps = cursor_deps(
        &github,
        &cursor,
        Some("crsr_FAKE00000000000000000000"),
        store,
    );

    // 1. Initial apply creates automation, writes issue template, and creates ZERO workflows.
    let first = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    assert_eq!(cursor.exchange_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cursor.count(), 1);

    let created = cursor.snapshot().into_values().next().unwrap();
    assert_eq!(created["scope"], "AUTOMATION_SCOPE_TEAM");
    assert_eq!(created["enabled"], true);
    let label_trigger = &created["workflow"]["triggers"][0]["git"]["label"];
    assert_eq!(label_trigger["repos"], json!(["acme/web"]));
    assert_eq!(label_trigger["labelName"], "factory");
    assert_eq!(label_trigger["issues"], true);
    assert_eq!(label_trigger["onAdded"], true);

    // Zero GitHub Actions workflow files generated.
    assert!(
        !root.join(".github/workflows").exists(),
        "cursor-automations mode must not generate .github/workflows"
    );

    // Issue template generated with intake trigger label.
    let template_path = root.join(".github/ISSUE_TEMPLATE/fact-task.yml");
    let template = fs::read_to_string(&template_path).expect("issue template exists");
    assert!(template.contains("# Generated by fact"), "{template}");
    assert!(template.contains("- \"factory\""), "{template}");

    // 2. Second apply is idempotent: zero create/update calls.
    let second = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
    assert_eq!(second.code, 0, "{}\n{}", second.out, second.err);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cursor.update_calls.load(Ordering::SeqCst), 0);

    // 3. Editing the prompt updates the existing automation in place (no duplicate created).
    let updated_coder = CODER_MD.replace(
        "Read the issue and implement the requested change.",
        "Read the issue, write tests first, and open a draft PR.",
    );
    fs::write(root.join(".fact/agents/coder.md"), updated_coder).unwrap();

    let third = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
    assert_eq!(third.code, 0, "{}\n{}", third.out, third.err);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cursor.update_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cursor.count(), 1);
}

#[test]
fn cursor_automations_apply_prompts_interactive_pkce_login_when_unauthenticated() {
    let root = make_factory_dir("interactive-login");
    let directory = root.join(".fact/agents").display().to_string();
    let github = FakeGitHub::new("acme", "web");
    let cursor = Arc::new(FakeCursor::default());
    let store = Arc::new(MemoryCredentialStore::default());
    let deps = cursor_deps(&github, &cursor, None, store.clone());

    // Script answers: yes to "Sign in now via browser?", yes to "Apply N changes to acme/web?".
    let mut script = Script::answering(&[true, true]);
    let res = apply_over(&directory, &[], &deps, &mut script);
    assert_eq!(res.code, 0, "{}\n{}", res.out, res.err);
    assert_eq!(cursor.poll_calls.load(Ordering::SeqCst), 2);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 1);
    assert!(store.load().unwrap().is_some(), "credentials persisted");
    assert!(
        script
            .asked
            .iter()
            .any(|q| q.contains("Sign in now via browser")),
        "{:?}",
        script.asked
    );
}

const SPEC_MD: &str = "\
---
description: Write a technical spec on the issue.
profile: cursor
trigger: intake
outputs:
  comment: { max: 1 }
---
Write a concise technical spec.
";

const IMPLEMENT_MD: &str = "\
---
description: Implement the Stage 1 spec and open a PR.
profile: cursor
trigger:
  - spec.done
  - { on: review.changes-requested, max-loops: 2 }
outputs:
  open-pr: { max: 1, draft: false }
  comment: { max: 1 }
---
Implement the spec and open a pull request.
";

const REVIEW_MD: &str = "\
---
description: Monitor the PR for review comments, requested changes, and approvals.
profile: cursor
trigger: implement.done
outputs:
  review: { max: 1 }
  comment: { max: 1 }
approval:
  after:
    wait-for: pr-merged
---
Address PR review comments and report when ready to merge.
";

fn make_three_stage_factory_dir(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = std::env::temp_dir()
        .join("fact-cursor-automations-3stage")
        .join(format!(
            "{}-{}-{name}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    let agents_dir = root.join(".fact/agents");
    fs::create_dir_all(&agents_dir).unwrap();
    fs::write(agents_dir.join("_factory.md"), FACTORY_MD).unwrap();
    fs::write(agents_dir.join("spec.md"), SPEC_MD).unwrap();
    fs::write(agents_dir.join("implement.md"), IMPLEMENT_MD).unwrap();
    fs::write(agents_dir.join("review.md"), REVIEW_MD).unwrap();
    root
}

fn plan_over(directory: &str, args: &[&str], deps: &AuthDeps) -> (u8, String, String) {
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
    let code = crate::plan::run_with_deps(plan_args, &cli.global, deps, &mut output);
    let (out, err) = output.into_parts();
    let out = String::from_utf8(out.into_inner()).expect("stdout is text");
    let err = String::from_utf8(err.into_inner()).expect("stderr is text");
    (code, out, err)
}

fn assert_review_automation_triggers_and_actions(review: &Value) {
    let review_triggers = review["workflow"]["triggers"].as_array().unwrap();
    assert_eq!(review_triggers.len(), 4);
    assert_eq!(
        review_triggers[0]["git"]["label"]["labelName"],
        "fact:stage:review"
    );
    assert_eq!(
        review_triggers[1]["git"]["pullRequest"],
        json!({
            "repos": ["acme/web"],
            "ignoreDraftPrs": true,
            "prAction": "GIT_PULL_REQUEST_ACTION_COMMENTED"
        })
    );
    assert_eq!(
        review_triggers[2]["git"]["pullRequestReviewComment"],
        json!({
            "repos": ["acme/web"]
        })
    );
    assert_eq!(
        review_triggers[3]["git"]["pullRequestReview"],
        json!({
            "repos": ["acme/web"],
            "onApproved": true,
            "onChangesRequested": true,
            "onCommented": true
        })
    );
    let review_actions = review["workflow"]["actions"].as_array().unwrap();
    assert_eq!(
        review_actions,
        &vec![
            json!({"prComment": {"allowInlineComments": true}}),
            json!({"resolveReviewThreads": {}}),
        ]
    );
}

#[test]
fn three_stage_review_automation_wires_pr_triggers_and_updates_on_trigger_drift() {
    let root = make_three_stage_factory_dir("pr-review-triggers");
    let directory = root.join(".fact/agents").display().to_string();
    let github = FakeGitHub::new("acme", "web");
    let cursor = Arc::new(FakeCursor::default());
    let store = Arc::new(MemoryCredentialStore::default());
    let deps = cursor_deps(
        &github,
        &cursor,
        Some("crsr_FAKE00000000000000000000"),
        store,
    );

    // 1. `fact plan` reports label-only triggers for spec/implement and PR triggers for review.
    let (plan_code, plan_out, plan_err) = plan_over(&directory, &[], &deps);
    assert_eq!(plan_code, 0, "{plan_out}\n{plan_err}");
    let normalized_plan: String = plan_out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        normalized_plan
            .contains("automation spec (spec: triggered by label `factory` on acme/web)"),
        "{plan_out}"
    );
    assert!(
        normalized_plan.contains(
            "automation implement (implement: triggered by label `fact:stage:implement` on acme/web)"
        ),
        "{plan_out}"
    );
    assert!(
        normalized_plan.contains(
            "automation review (review: triggered by label `fact:stage:review`, PR comments, inline review comments, PR reviews on acme/web)"
        ),
        "{plan_out}"
    );

    // 2. Initial apply creates all 3 automations with the exact trigger sets and actions.
    let first = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
    assert_eq!(first.code, 0, "{}\n{}", first.out, first.err);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 3);
    assert_eq!(cursor.update_calls.load(Ordering::SeqCst), 0);

    let by_name: BTreeMap<String, Value> = cursor
        .snapshot()
        .into_values()
        .map(|record| (record["name"].as_str().unwrap().to_owned(), record))
        .collect();

    // Intake (`spec`) and non-review (`implement`) stages stay on their single label trigger.
    let spec = &by_name["fact / acme-web / spec"];
    assert_eq!(spec["workflow"]["triggers"].as_array().unwrap().len(), 1);
    assert_eq!(
        spec["workflow"]["triggers"][0]["git"]["label"]["labelName"],
        "factory"
    );

    let implement = &by_name["fact / acme-web / implement"];
    assert_eq!(
        implement["workflow"]["triggers"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        implement["workflow"]["triggers"][0]["git"]["label"]["labelName"],
        "fact:stage:implement"
    );
    assert!(
        implement["workflow"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|action| action.get("resolveReviewThreads").is_none()),
        "non-review stage must not enable resolveReviewThreads"
    );

    // Review stage (`review`) wakes on stage label + PR comments + inline review comments + PR reviews.
    let review = &by_name["fact / acme-web / review"];
    let review_id = review["automationId"].as_str().unwrap().to_owned();
    assert_review_automation_triggers_and_actions(review);

    // 3. Re-running apply is idempotent: zero create/update calls.
    let second = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
    assert_eq!(second.code, 0, "{}\n{}", second.out, second.err);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 3);
    assert_eq!(cursor.update_calls.load(Ordering::SeqCst), 0);

    // 4. Simulate an older remote automation that only had the label trigger (pre-PR drift).
    {
        let mut guard = cursor.automations.lock().unwrap();
        let remote = guard.get_mut(&review_id).unwrap();
        let only_label = remote["workflow"]["triggers"][0].clone();
        remote["workflow"]["triggers"] = json!([only_label]);
    }

    // `fact plan` detects the trigger drift on `cursor.automation.review`.
    let (drift_code, drift_out, drift_err) = plan_over(&directory, &[], &deps);
    assert_eq!(drift_code, 0, "{drift_out}\n{drift_err}");
    assert!(drift_out.contains("automation review"), "{drift_out}");
    assert!(drift_out.contains("triggers"), "{drift_out}");

    // `fact apply` updates the existing automation in place (no duplicate created).
    let third = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
    assert_eq!(third.code, 0, "{}\n{}", third.out, third.err);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 3);
    assert_eq!(cursor.update_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cursor.count(), 3);

    let restored = &cursor.snapshot()[&review_id];
    assert_eq!(
        restored["workflow"]["triggers"].as_array().unwrap().len(),
        4
    );

    // 5. Re-running apply after in-place update is again idempotent.
    let fourth = apply_over(&directory, &["--yes"], &deps, &mut Script::none());
    assert_eq!(fourth.code, 0, "{}\n{}", fourth.out, fourth.err);
    assert_eq!(cursor.create_calls.load(Ordering::SeqCst), 3);
    assert_eq!(cursor.update_calls.load(Ordering::SeqCst), 1);
}
