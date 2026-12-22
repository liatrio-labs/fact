//! End-to-end tests for `fact run stage`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anstream::{AutoStream, ColorChoice};
use clap::Parser;
use fact_adapters::auth::DEFAULT_GITHUB_WEB_URL;
use fact_adapters::github::DEFAULT_GITHUB_API_URL;
use fact_adapters::http::{
    BoxFuture, HttpRequest, HttpResponse, HttpTransport, Method, TransportError, ZeroJitter,
};
use fact_run::limits::{FactoryLimits, RunLimits};
use fact_run::phase::Phase as RunPhase;
use fact_run::record::WriteRecord;
use fact_run::stage::AgentResult;
use fact_run::time::format_utc;
use fact_run::{Status, TaskRecord};
use fact_testkit::SyncClock;
use fact_testkit::cursor::FakeCursor;
use fact_testkit::github::FakeGitHub;
use fact_testkit::managed::{self as fake_managed, FakeManagedAgents};
use serde_json::{Value as Json, json};

use super::admit::{admit, admit_factory_run};
use super::apply_spend_limit;
use crate::auth::AuthDeps;
use crate::cli::{Cli, Command, RunCommand};
use crate::output::Output;
use crate::testing::{EmptyStore, Env, NoBrowser, NoGh, fake_token, tasks};

static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_factory(files: &[(&str, &str)]) -> PathBuf {
    let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("fact-stage-test-{}-{id}", std::process::id()));
    if root.exists() {
        let _ = fs::remove_dir_all(&root);
    }
    let agents = root.join(".fact/agents");
    fs::create_dir_all(&agents).expect("create factory dir");
    for (name, content) in files {
        fs::write(agents.join(name), content).expect("write factory file");
    }
    root
}

#[derive(Debug)]
struct StageTransport {
    inner: FakeGitHub,
    token_requests: Mutex<Vec<BTreeMap<String, String>>>,
    graphql_calls: Mutex<Vec<Json>>,
    issue_bodies: Mutex<BTreeMap<u64, String>>,
    pulls_json: Mutex<Vec<Json>>,
    check_runs_json: Mutex<Json>,
    combined_status_json: Mutex<Json>,
    reviews: Mutex<Vec<(u64, Json)>>,
    installation_perms: Mutex<Option<Json>>,
    cursor: Mutex<Option<FakeCursor>>,
    managed: Mutex<Option<FakeManagedAgents>>,
    refs: Mutex<Vec<String>>,
}

impl StageTransport {
    fn new(inner: FakeGitHub) -> Self {
        Self {
            inner,
            token_requests: Mutex::new(Vec::new()),
            graphql_calls: Mutex::new(Vec::new()),
            issue_bodies: Mutex::new(BTreeMap::new()),
            pulls_json: Mutex::new(Vec::new()),
            check_runs_json: Mutex::new(json!({ "check_runs": [] })),
            combined_status_json: Mutex::new(json!({ "state": "pending", "total_count": 0 })),
            reviews: Mutex::new(Vec::new()),
            installation_perms: Mutex::new(None),
            cursor: Mutex::new(None),
            managed: Mutex::new(None),
            refs: Mutex::new(Vec::new()),
        }
    }

    fn set_managed(&self, managed: FakeManagedAgents) {
        *self.managed.lock().expect("lock") = Some(managed);
    }

    fn set_cursor(&self, cursor: FakeCursor) {
        *self.cursor.lock().expect("lock") = Some(cursor);
    }

    fn set_issue_body(&self, item: u64, body: &str) {
        self.issue_bodies
            .lock()
            .expect("lock")
            .insert(item, body.to_owned());
    }

    fn set_pulls(&self, pulls: Vec<Json>) {
        *self.pulls_json.lock().expect("lock") = pulls;
    }

    fn set_check_runs(&self, runs: Json) {
        *self.check_runs_json.lock().expect("lock") = runs;
    }

    fn set_combined_status(&self, status: Json) {
        *self.combined_status_json.lock().expect("lock") = status;
    }

    fn default_installation_perms() -> Json {
        json!({
            "metadata": "read",
            "contents": "write",
            "issues": "write",
            "pull_requests": "write",
            "checks": "read",
            "organization_projects": "write",
            "actions": "write"
        })
    }

    fn effective_installation_perms(&self) -> Json {
        self.installation_perms
            .lock()
            .expect("lock")
            .clone()
            .unwrap_or_else(Self::default_installation_perms)
    }

    fn intercept_refs(
        &self,
        method: Method,
        path: &str,
        body: Option<&str>,
    ) -> Option<HttpResponse> {
        if method == Method::Get && path.starts_with("/repos/acme/web/git/ref/heads/") {
            return Some(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: json!({ "object": { "sha": "0123456789abcdef0123456789abcdef01234567" } })
                    .to_string(),
            });
        }
        if method == Method::Post && path == "/repos/acme/web/git/refs" {
            let parsed: Json = body
                .and_then(|b| serde_json::from_str(b).ok())
                .unwrap_or(Json::Null);
            let name = parsed["ref"].as_str().unwrap_or_default().to_owned();
            let mut refs = self.refs.lock().expect("lock");
            let status = if refs.contains(&name) { 422 } else { 201 };
            refs.push(name);
            return Some(HttpResponse {
                status,
                headers: BTreeMap::new(),
                body: json!({ "message": "Reference already exists" }).to_string(),
            });
        }
        None
    }

    fn intercept(&self, method: Method, path: &str, body: Option<&str>) -> Option<HttpResponse> {
        if method == Method::Get && path == "/repos/acme/web/installation" {
            let perms = self.effective_installation_perms();
            return Some(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: json!({
                    "id": 99,
                    "permissions": perms,
                })
                .to_string(),
            });
        }
        if method == Method::Post && path == "/app/installations/99/access_tokens" {
            let parsed: Json = body
                .and_then(|b| serde_json::from_str(b).ok())
                .unwrap_or(Json::Null);
            let mut perms = BTreeMap::new();
            let mut granted = BTreeMap::new();
            let inst_perms = self.effective_installation_perms();
            if let Some(map) = parsed.get("permissions").and_then(Json::as_object) {
                for (k, v) in map {
                    if let Some(level) = v.as_str() {
                        perms.insert(k.clone(), level.to_owned());
                        if let Some(inst_level) = inst_perms.get(k).and_then(Json::as_str) {
                            let effective = if level == "write" && inst_level == "write" {
                                "write"
                            } else {
                                "read"
                            };
                            granted.insert(k.clone(), effective.to_owned());
                        }
                    }
                }
            }
            self.token_requests.lock().expect("lock").push(perms);
            return Some(HttpResponse {
                status: 201,
                headers: BTreeMap::new(),
                body: json!({
                    "token": fake_token(),
                    "expires_at": "2026-12-03T06:00:00Z",
                    "permissions": granted,
                })
                .to_string(),
            });
        }
        if self.cursor.lock().expect("lock").is_some()
            && let Some(hit) = self.intercept_refs(method, path, body)
        {
            return Some(hit);
        }
        if method == Method::Post && path == "/graphql" {
            return Some(self.intercept_graphql(body));
        }
        if method == Method::Get && path.contains("/commits/") && path.ends_with("/check-runs") {
            return Some(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: self.check_runs_json.lock().expect("lock").to_string(),
            });
        }
        if method == Method::Get && path.contains("/commits/") && path.ends_with("/status") {
            return Some(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: self.combined_status_json.lock().expect("lock").to_string(),
            });
        }
        if method == Method::Get && path.starts_with("/repos/acme/web/pulls?") {
            let pulls = self.pulls_json.lock().expect("lock");
            if !pulls.is_empty() {
                return Some(HttpResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: Json::Array(pulls.clone()).to_string(),
                });
            }
        }
        if method == Method::Post
            && let Some(rest) = path.strip_prefix("/repos/acme/web/pulls/")
            && let Some(num_str) = rest.strip_suffix("/reviews")
            && let Ok(number) = num_str.parse::<u64>()
        {
            let parsed: Json = body
                .and_then(|b| serde_json::from_str(b).ok())
                .unwrap_or(Json::Null);
            self.reviews
                .lock()
                .expect("lock")
                .push((number, parsed.clone()));
            return Some(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: json!({ "id": 101, "state": parsed["event"] }).to_string(),
            });
        }
        None
    }

    fn intercept_graphql(&self, body: Option<&str>) -> HttpResponse {
        let parsed: Json = body
            .and_then(|b| serde_json::from_str(b).ok())
            .unwrap_or(Json::Null);
        self.graphql_calls
            .lock()
            .expect("lock")
            .push(parsed.clone());
        let query = parsed
            .get("query")
            .and_then(Json::as_str)
            .unwrap_or_default();
        let resp = if query.contains("projectV2") {
            json!({
                "data": {
                    "organization": {
                        "projectV2": {
                            "id": "PVT_1",
                            "field": {
                                "id": "PVTSSF_1",
                                "options": [
                                    { "id": "OPT_REVIEW", "name": "In Review" },
                                    { "id": "OPT_DONE", "name": "Done" }
                                ]
                            }
                        }
                    },
                    "repository": {
                        "issueOrPullRequest": {
                            "id": "I_7",
                            "projectItems": { "nodes": [{ "id": "PVTI_7", "project": { "id": "PVT_1" } }] }
                        }
                    }
                }
            })
        } else {
            json!({ "data": { "updateProjectV2ItemFieldValue": { "projectV2Item": { "id": "PVTI_7" } } } })
        };
        HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: resp.to_string(),
        }
    }
}

impl HttpTransport for StageTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            let managed = self.managed.lock().expect("lock").clone();
            if FakeManagedAgents::serves(&request.url)
                && let Some(managed) = managed
            {
                return managed.send(request).await;
            }
            let cursor = self.cursor.lock().expect("lock").clone();
            if request.url.starts_with("https://api.cursor.com")
                && let Some(cursor) = cursor
            {
                return cursor.send(request).await;
            }
            let path = request
                .url
                .strip_prefix(DEFAULT_GITHUB_API_URL)
                .unwrap_or(&request.url)
                .to_owned();
            if let Some(hit) = self.intercept(request.method, &path, request.body.as_deref()) {
                return Ok(hit);
            }
            let response = self.inner.send(request).await?;
            if path.starts_with("/repos/acme/web/issues/")
                && !path["/repos/acme/web/issues/".len()..].contains('/')
                && let Ok(item) = path["/repos/acme/web/issues/".len()..].parse::<u64>()
                && let Some(body_text) = self.issue_bodies.lock().expect("lock").get(&item)
                && let Ok(mut parsed) = serde_json::from_str::<Json>(&response.body)
                && let Some(obj) = parsed.as_object_mut()
            {
                obj.insert("body".to_owned(), Json::String(body_text.clone()));
                return Ok(HttpResponse {
                    status: response.status,
                    headers: response.headers,
                    body: Json::Object(obj.clone()).to_string(),
                });
            }
            Ok(response)
        })
    }
}

fn deps_with_env(
    transport: Arc<dyn HttpTransport>,
    extra: &[(&str, String)],
    now_secs: u64,
) -> AuthDeps {
    let clock = Arc::new(SyncClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(now_secs),
    ));
    let mut vars = BTreeMap::from([
        ("GH_TOKEN".to_owned(), fake_token()),
        ("FACT_FACTORY_LOGIN".to_owned(), tasks::BOT.to_owned()),
    ]);
    for (k, v) in extra {
        vars.insert((*k).to_owned(), v.clone());
    }
    AuthDeps {
        env: Arc::new(Env(vars)),
        store: Arc::new(EmptyStore),
        cursor_store: Arc::new(fact_adapters::cursor::auth::MemoryCredentialStore::default()),
        gh: Arc::new(NoGh),
        browser: Arc::new(NoBrowser),
        transport: Some(transport),
        clock: clock.clone(),
        sleeper: clock,
        jitter: Arc::new(ZeroJitter),
        api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
        web_base_url: DEFAULT_GITHUB_WEB_URL.to_owned(),
        cursor_api_base_url: fact_adapters::cursor::auth::DEFAULT_CURSOR_API_URL.to_owned(),
        cursor_web_base_url: fact_adapters::cursor::auth::DEFAULT_CURSOR_WEB_URL.to_owned(),
    }
}

struct RunOutput {
    code: u8,
    out: String,
    err: String,
}

fn run_stage(root: &Path, args: &[&str], deps: &AuthDeps) -> RunOutput {
    let mut cmd_args = vec![
        "fact",
        "--directory",
        root.to_str().expect("utf8 root"),
        "--repo",
        "acme/web",
    ];
    cmd_args.extend_from_slice(args);
    let cli = Cli::try_parse_from(cmd_args).expect("parse fact run stage");
    let Command::Run(RunCommand::Stage(stage_args)) = &cli.command else {
        panic!("expected run stage command");
    };
    let plain = || AutoStream::new(Vec::new(), ColorChoice::Never);
    let mut output = Output::new(plain(), plain());
    let code = super::run_with_deps(stage_args, &cli.global, deps, &mut output);
    let (out, err) = output.into_parts();
    RunOutput {
        code,
        out: String::from_utf8(out.into_inner()).unwrap_or_default(),
        err: String::from_utf8(err.into_inner()).unwrap_or_default(),
    }
}

fn basic_factory_md() -> &'static str {
    r"---
version: 1
name: acme-web
identities:
  github:
    kind: github-app
    name: acme-web-factory
---
"
}

fn default_coder_md() -> &'static str {
    r"---
description: Implement the task.
trigger: intake
provider: claude-code-action
model: claude-sonnet-4-6
limits:
  timeout: 15m
  max-turns: 20
  budget: 2.50usd
outputs:
  open-pr:
    max: 1
    draft: false
  add-labels:
    labels: [ready-for-review]
approval:
  after:
    wait-for: pr-merged
---
Implement {{ item.key }} ({{ item.title }}) on {{ stage.branch }}.
"
}

fn seed_stage(root: &Path, fake: &FakeGitHub, record: &TaskRecord) {
    let mut saved = record.clone();
    let workflow = crate::workflow::for_tests(root);
    saved.graph_digest = Some(workflow.clone());
    if saved.phase == Some(RunPhase::Agent) {
        let intent = super::IntentFile {
            stage: saved.stage.clone(),
            item: 7,
            attempt: saved.attempt,
            branch: saved
                .stages
                .get(&saved.stage)
                .and_then(|stage| stage.branch.clone()),
            graph_digest: workflow,
            target: saved.target.clone(),
        };
        super::write_local_file(
            root.join(super::INTENT_PATH),
            &serde_json::to_string(&intent).unwrap(),
        )
        .unwrap();
    }
    tasks::seed(fake, &saved);
}

fn seed_coder_running(root: &Path, fake: &FakeGitHub) {
    let rec = tasks::at("coder", Status::Running, None);
    seed_stage(root, fake, &rec);
}

#[test]
fn unknown_stage_returns_usage_with_mw0204() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", default_coder_md()),
    ]);
    let fake = tasks::repository();
    let deps = deps_with_env(Arc::new(StageTransport::new(fake)), &[], 1_796_172_000);
    let res = run_stage(&root, &["run", "stage", "cder", "--item", "7"], &deps);
    assert_eq!(res.code, 2);
    assert!(res.err.contains("MW0204"), "{}", res.err);
    assert!(res.err.contains("coder"), "{}", res.err);
}

#[test]
fn prepare_approval_before_gate_waits_then_resumes_to_agent() {
    let coder = r#"---
description: Implement with approval gate.
trigger: intake
provider: claude-code-action
approval:
  before:
    wait-for: command
    message: "Approve {{ stage.id }} for {{ item.key }}?"
limits:
  timeout: 15m
---
Work on {{ item.key }}.
"#;
    let root = temp_factory(&[("_factory.md", basic_factory_md()), ("coder.md", coder)]);
    let fake = tasks::repository();
    seed_coder_running(&root, &fake);
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let gh_out = root.join("gh_out.txt");
    let deps = deps_with_env(
        transport,
        &[("GITHUB_OUTPUT", gh_out.display().to_string())],
        1_796_172_000,
    );

    let first = run_stage(
        &root,
        &["run", "stage", "coder", "--item", "7", "--phase", "prepare"],
        &deps,
    );
    assert_eq!(first.code, 0, "{}", first.err);
    assert!(first.out.contains("waiting"), "{}", first.out);
    let out_text = fs::read_to_string(&gh_out).unwrap_or_default();
    assert!(out_text.contains("next=\n"), "{out_text}");
    assert!(fake.issue_labels(7).contains("fact:waiting"));
    assert!(
        fake.issue_comments(7)
            .iter()
            .any(|c| c.body.contains("Approve coder for #7?"))
    );

    // Approve gate on the existing task record and re-run prepare.
    let client = fact_adapters::github::GitHubClient::with_transport(
        fact_adapters::secret::SecretString::new(fake_token()),
        Arc::new(StageTransport::new(fake.clone())),
    );
    let adapter = fact_adapters::issues::GitHubIssues::new(client, "acme", "web", tasks::BOT);
    let mut rec = tasks::at("coder", Status::Running, Some(RunPhase::ApprovalBefore));
    rec.graph_digest = Some(crate::workflow::for_tests(&root));
    rec.current_mut().approval_before = Some(fact_run::record::Approval {
        by: "alice".to_owned(),
        at: "2026-12-03T05:00:00Z".to_owned(),
    });
    fact_adapters::http::block_on(fact_adapters::ProjectToolProvider::write_record(
        &adapter,
        &fact_adapters::RunCx::factory(),
        &fact_adapters::TaskId::new("7"),
        &rec,
    ))
    .expect("runtime")
    .expect("write approved record");
    fs::write(&gh_out, "").expect("clear output");
    let second = run_stage(
        &root,
        &["run", "stage", "coder", "--item", "7", "--phase", "prepare"],
        &deps,
    );
    assert_eq!(second.code, 0, "{}", second.err);
    let out_text2 = fs::read_to_string(&gh_out).unwrap_or_default();
    assert!(out_text2.contains("next=agent\n"), "{out_text2}");
}

#[test]
fn prepare_runs_before_shell_hook_and_enforces_cooldown() {
    let coder = r#"---
description: Run before hook with cooldown.
trigger: intake
provider: claude-code-action
hooks:
  before:
    - run: "test -n \"$FACT_ITEM_ID\" && test \"$MY_VAR\" = \"secret-ok\" && test -z \"${GH_TOKEN:-}\""
      env:
        MY_VAR: { secret: HOOK_SECRET }
limits:
  timeout: 15m
  cooldown: 5m
---
Run hook.
"#;
    let root = temp_factory(&[("_factory.md", basic_factory_md()), ("coder.md", coder)]);
    let fake = tasks::repository();
    let ended_at = 1_796_274_000_u64;
    let mut rec = tasks::at("coder", Status::Running, None);
    rec.current_mut().last_run_ended_at = Some(fact_run::time::format_utc(ended_at));
    seed_stage(&root, &fake, &rec);

    let transport = Arc::new(StageTransport::new(fake.clone()));
    let gh_out = root.join("gh_out.txt");
    // 60s after ended_at (cooldown 5m NOT over)
    let deps_early = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[
            ("GITHUB_OUTPUT", gh_out.display().to_string()),
            ("HOOK_SECRET", "secret-ok".to_owned()),
        ],
        ended_at + 60,
    );
    let early = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps_early,
    );
    assert_eq!(early.code, 0, "{}", early.err);
    let doc: Json = serde_json::from_str(&early.out).expect("json");
    assert_eq!(doc["next"], "");
    assert_eq!(doc["status"], "queued");

    // Advance clock past 5m cooldown (+360s).
    let deps_ready = deps_with_env(
        transport,
        &[
            ("GITHUB_OUTPUT", gh_out.display().to_string()),
            ("HOOK_SECRET", "secret-ok".to_owned()),
        ],
        ended_at + 360,
    );
    let ready = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps_ready,
    );
    assert_eq!(ready.code, 0, "{}", ready.err);
    let doc2: Json = serde_json::from_str(&ready.out).expect("json");
    assert_eq!(doc2["next"], "agent");
    assert_eq!(doc2["status"], "running");
}

#[test]
fn a_claude_stage_records_its_workflow_run_when_the_agent_starts() {
    let coder = r"---
description: Implement the task.
trigger: intake
provider: claude-code-action
limits:
  timeout: 15m
---
Go.
";
    let root = temp_factory(&[("_factory.md", basic_factory_md()), ("coder.md", coder)]);
    let fake = tasks::repository();
    seed_stage(&root, &fake, &tasks::at("coder", Status::Running, None));
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let deps = deps_with_env(
        transport,
        &[("GITHUB_RUN_ID", "9001".to_owned())],
        1_796_274_000,
    );
    let prepared = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps,
    );
    assert_eq!(prepared.code, 0, "{}", prepared.err);
    let record = tasks::record_on(&fake, 7).expect("record");
    let stage = &record.stages["coder"];
    assert_eq!(stage.provider.as_deref(), Some("claude-code-action"));
    assert_eq!(stage.run.as_deref(), Some("9001"));
}

#[test]
fn agent_phase_reads_broker_token_file_and_masks_secrets() {
    let factory_app = r"---
version: 1
name: acme-web
identities:
  github:
    mode: liatrio
---
";
    let coder = r"---
description: Implement with read-only broker token.
trigger: intake
provider: claude-code-action
model: claude-sonnet-4-6
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
context: [ci-logs]
limits:
  timeout: 15m
  max-turns: 12
  budget: 3.50usd
outputs:
  open-pr: { max: 1 }
approval:
  after:
    wait-for: pr-merged
---
Implement {{ item.key }}: {{ item.title }}.
";
    let root = temp_factory(&[("_factory.md", factory_app), ("coder.md", coder)]);
    let fake = tasks::repository();
    let mut rec = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    rec.current_mut().branch = Some("fact/7-add-a-thing".to_owned());
    seed_stage(&root, &fake, &rec);
    let writes_before = fake.writes();

    let transport = Arc::new(StageTransport::new(fake.clone()));
    let gh_out = root.join("gh_out.txt");
    let token_file = root.join("fact-token");
    fs::write(&token_file, fake_token()).expect("write token file");
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[
            ("GITHUB_OUTPUT", gh_out.display().to_string()),
            ("GITHUB_ACTIONS", "true".to_owned()),
            ("FACT_TOKEN_FILE", token_file.display().to_string()),
            (
                "FACT_ANTHROPIC_API_KEY",
                "sk-ant-test-secret-value".to_owned(),
            ),
        ],
        1_796_172_000,
    );

    let res = run_stage(
        &root,
        &["run", "stage", "coder", "--item", "7", "--phase", "agent"],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    assert_eq!(
        fake.writes(),
        writes_before,
        "agent job must make zero writes"
    );
    assert!(
        res.out.contains("::add-mask::sk-ant-test-secret-value"),
        "{}",
        res.out
    );

    let outputs = fs::read_to_string(&gh_out).expect("outputs");
    assert!(outputs.contains("Implement #7: Add a thing."), "{outputs}");
    assert!(outputs.contains("allowed_bots=fact[bot]\n"), "{outputs}");
    assert!(outputs.contains("--model claude-sonnet-4-6"), "{outputs}");
    assert!(outputs.contains("--max-turns 12"), "{outputs}");
    assert!(outputs.contains("--max-budget-usd 3.50"), "{outputs}");
    assert!(
        fact_diag::find_tokens(&outputs).is_empty(),
        "the step outputs hold a token-shaped value"
    );
    assert!(root.join(".fact/result/intent.json").exists());
}

#[test]
fn a_local_agent_run_writes_no_token_to_github_output() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", default_coder_md()),
    ]);
    let fake = tasks::repository();
    let mut rec = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    rec.current_mut().branch = Some("fact/7-add-a-thing".to_owned());
    seed_stage(&root, &fake, &rec);
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let gh_out = root.join("gh_out.txt");
    let user_token = format!("gho_{}", "a1B2".repeat(9));
    assert!(
        !fact_diag::find_tokens(&user_token).is_empty(),
        "the test token is token-shaped"
    );
    let deps = deps_with_env(
        transport,
        &[
            ("GITHUB_OUTPUT", gh_out.display().to_string()),
            ("GH_TOKEN", user_token.clone()),
        ],
        1_796_172_000,
    );

    let res = run_stage(
        &root,
        &["run", "stage", "coder", "--item", "7", "--phase", "agent"],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    let outputs = fs::read_to_string(&gh_out).expect("outputs");
    assert!(outputs.contains("prompt"), "the prompt output is written");
    assert!(
        !outputs.contains(&user_token),
        "the caller's token is in the step outputs"
    );
    assert!(
        !outputs
            .lines()
            .any(|line| line.starts_with("token=") || line.starts_with("token<<")),
        "a token output is written"
    );
    assert!(
        fact_diag::find_tokens(&outputs).is_empty(),
        "the step outputs hold a token-shaped value"
    );
}

#[test]
fn collect_normalizes_success_timeout_and_cancel() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", default_coder_md()),
    ]);
    let fake = tasks::repository();
    seed_stage(
        &root,
        &fake,
        &tasks::at("coder", Status::Running, Some(RunPhase::Agent)),
    );
    let transport = Arc::new(StageTransport::new(fake));

    let payload = json!({
        "outcome": "done",
        "summary": "Implemented feature",
        "writes": [{ "kind": "add-labels", "labels": ["ready-for-review"] }],
        "cost_usd": 0.42
    });
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[
            ("FACT_AGENT_CONCLUSION", "success".to_owned()),
            ("FACT_AGENT_OUTPUT", payload.to_string()),
        ],
        1_796_172_000,
    );
    let ok = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "collect",
        ],
        &deps,
    );
    assert_eq!(ok.code, 0);
    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("res"),
    )
    .expect("json");
    assert_eq!(saved["outcome"], "done");
    assert_eq!(saved["cost_usd"], 0.42);

    let timed = deps_with_env(
        transport,
        &[("FACT_AGENT_CONCLUSION", "timed_out".to_owned())],
        1_796_172_000,
    );
    let t_res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "collect",
        ],
        &timed,
    );
    assert_eq!(t_res.code, 0);
    let saved_t: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("res"),
    )
    .expect("json");
    assert_eq!(saved_t["outcome"], "failed");
    assert_eq!(saved_t["failure_reason"], "timeout");
}

fn finish_fixture_factory() -> PathBuf {
    let factory = r"---
version: 1
name: acme-web
identities:
  github:
    kind: github-app
    name: acme-web-factory
project-tool:
  project:
    owner: acme
    number: 3
---
";
    let coder = r"---
description: Code changes.
trigger: intake
provider: claude-code-action
limits:
  timeout: 15m
outputs:
  open-pr:
    max: 1
  add-labels:
    labels: [ready-for-review]
hooks:
  after:
    - if: done
      set-status: In Review
---
Code.
";
    let reviewer = r"---
description: Review PR.
trigger: coder.done
provider: claude-code-action
approval:
  after:
    wait-for: pr-merged
limits:
  timeout: 15m
---
Review.
";
    let root = temp_factory(&[
        ("_factory.md", factory),
        ("coder.md", coder),
        ("reviewer.md", reviewer),
    ]);
    fs::create_dir_all(root.join(".fact/result")).expect("dir");
    let raw_result = json!({
        "outcome": "done",
        "summary": "Added tests",
        "cost_usd": 0.75,
        "writes": [
            {
                "kind": "open-pr",
                "title": "Add feature",
                "body": "Done.",
                "files": [{ "path": "src/lib.rs", "text": "// ok\n" }]
            },
            {
                "kind": "add-labels",
                "labels": ["ready-for-review"]
            },
            {
                "kind": "add-labels",
                "labels": ["forbidden-label"]
            },
            {
                "kind": "merge"
            }
        ]
    });
    fs::write(
        root.join(".fact/result/result.json"),
        raw_result.to_string(),
    )
    .expect("write result");
    root
}

#[test]
fn an_open_pr_with_files_opens_a_draft_when_the_output_says_draft() {
    let root = finish_fixture_factory();
    let coder = root.join(".fact/agents/coder.md");
    let text = fs::read_to_string(&coder).expect("coder");
    let drafted = text.replace(
        "  open-pr:\n    max: 1\n",
        "  open-pr:\n    max: 1\n    draft: true\n",
    );
    assert_ne!(drafted, text);
    fs::write(&coder, drafted).expect("coder");

    let fake = tasks::repository();
    seed_stage(
        &root,
        &fake,
        &tasks::at("coder", Status::Running, Some(RunPhase::Agent)),
    );
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[],
        1_796_172_000,
    );
    let res = run_stage(
        &root,
        &["run", "stage", "coder", "--item", "7", "--phase", "finish"],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    let pulls = fake.pulls();
    assert_eq!(pulls.len(), 1);
    assert!(pulls[0].draft, "{pulls:?}");
}

#[test]
fn finish_applies_allowed_outputs_rejects_disallowed_and_advances_stage() {
    let root = finish_fixture_factory();

    let fake = tasks::repository();
    let rec = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    seed_stage(&root, &fake, &rec);

    let transport = Arc::new(StageTransport::new(fake.clone()));
    let summary_file = root.join("step_summary.md");
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[("GITHUB_STEP_SUMMARY", summary_file.display().to_string())],
        1_796_172_000,
    );

    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "finish",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    let doc: Json = serde_json::from_str(&res.out).expect("json");
    assert_eq!(doc["status"], "running");
    assert_eq!(doc["outcome"], "coder.done");
    assert_eq!(doc["retriggered"], true);

    assert_eq!(fake.pulls().len(), 1);
    assert!(fake.pulls()[0].body.contains("<!-- fact:item 7 -->"));
    assert!(fake.issue_labels(7).contains("ready-for-review"));
    assert!(!fake.issue_labels(7).contains("forbidden-label"));
    assert!(fake.issue_labels(7).contains("fact:stage:reviewer"));
    assert!(!fake.issue_labels(7).contains("fact:stage:coder"));
    assert!(
        !transport.graphql_calls.lock().expect("lock").is_empty(),
        "expected set-status graphql mutation"
    );
    assert!(summary_file.exists());
}

#[test]
fn finish_needs_info_waits_and_dry_run_makes_zero_writes() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", default_coder_md()),
    ]);
    fs::create_dir_all(root.join(".fact/result")).expect("dir");
    fs::write(
        root.join(".fact/result/result.json"),
        json!({ "outcome": "needs-info", "summary": "Which API version?" }).to_string(),
    )
    .expect("result");

    let fake = tasks::repository();
    let rec = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    seed_stage(&root, &fake, &rec);
    let writes_before = fake.writes();
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let deps = deps_with_env(transport, &[], 1_796_172_000);

    let dry = run_stage(
        &root,
        &[
            "run",
            "stage",
            "coder",
            "--item",
            "7",
            "--phase",
            "finish",
            "--dry-run",
        ],
        &deps,
    );
    assert_eq!(dry.code, 0, "{}", dry.err);
    assert_eq!(fake.writes(), writes_before, "dry-run must write nothing");

    let live = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "finish",
        ],
        &deps,
    );
    assert_eq!(live.code, 0, "{}", live.err);
    let doc: Json = serde_json::from_str(&live.out).expect("json");
    assert_eq!(doc["status"], "waiting");
    assert!(fake.issue_labels(7).contains("fact:waiting"));
    assert!(
        fake.issue_comments(7)
            .iter()
            .any(|c| c.body.contains("Which API version?"))
    );
}

#[test]
fn hooks_checks_and_masking_on_failure() {
    let coder = r#"---
description: Check hooks and mask secrets.
trigger: intake
provider: claude-code-action
hooks:
  before:
    - check: acceptance-criteria
    - check: linked-task
    - check: ci-green
    - run: "echo \"boom $SECRET_VAL\"; exit 1"
      env:
        SECRET_VAL: { secret: MY_TEST_SECRET }
limits:
  timeout: 15m
---
Check.
"#;
    let root = temp_factory(&[("_factory.md", basic_factory_md()), ("coder.md", coder)]);
    let fake = tasks::repository();
    seed_coder_running(&root, &fake);

    let transport = Arc::new(StageTransport::new(fake.clone()));
    transport.set_issue_body(7, "## Acceptance criteria\n- [ ] Works end to end\n");
    transport.set_pulls(vec![json!({
        "number": 12,
        "html_url": "https://github.example/pull/12",
        "body": "Fixes #7 <!-- fact:item 7 -->",
        "head": { "ref": "fact/7-add-a-thing", "sha": "abc123" },
        "base": { "ref": "main" }
    })]);
    transport.set_check_runs(json!({
        "check_runs": [{ "name": "ci", "status": "completed", "conclusion": "success" }]
    }));

    let deps = deps_with_env(
        transport,
        &[("MY_TEST_SECRET", "super-secret-value-123".to_owned())],
        1_796_172_000,
    );
    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    let doc: Json = serde_json::from_str(&res.out).expect("json");
    assert_eq!(doc["status"], "failed");
    assert_eq!(doc["next"], "");

    let comments = fake.issue_comments(7);
    let failure_msg = &comments.last().expect("failure comment").body;
    assert!(failure_msg.contains("exited with 1"), "{failure_msg}");
    assert!(
        !failure_msg.contains("super-secret-value-123"),
        "secret leaked into failure comment: {failure_msg}"
    );
}

#[test]
fn summary_snapshot_renders_deterministic_markdown() {
    let writes = vec![
        WriteRecord {
            kind: "open-pr".to_owned(),
            id: Some("#42".to_owned()),
            applied: true,
            staged: false,
            rejected: None,
        },
        WriteRecord {
            kind: "add-labels".to_owned(),
            id: None,
            applied: false,
            staged: false,
            rejected: Some("not in allowlist".to_owned()),
        },
    ];
    let md = super::summary::render(&super::summary::SummaryInput {
        factory: "acme-web",
        stage: "coder",
        phase: "finish",
        item: 7,
        attempt: 1,
        status: "running",
        outcome: Some("coder.done"),
        summary: Some("Implemented feature and opened PR #42."),
        cost_usd: Some(0.85),
        writes: &writes,
        note: Some("Next stage: `reviewer`"),
    });
    insta::assert_snapshot!("stage_step_summary", md);
}

fn reviewer_stage_md(outputs_block: &str) -> String {
    format!(
        "---\ndescription: Review PR.\ntrigger: intake\nprovider: claude-code-action\n\
         limits:\n  timeout: 15m\noutputs:\n{outputs_block}\n\
         approval:\n  after:\n    wait-for: pr-merged\n---\nReview {{{{ item.key }}}}.\n"
    )
}

fn pr_12_json() -> Json {
    json!({
        "number": 12,
        "html_url": "https://github.example/pull/12",
        "body": "<!-- fact:item 7 -->",
        "head": { "ref": "fact/7-add-a-thing", "sha": "abc123" },
        "base": { "ref": "main" }
    })
}

#[test]
fn collect_then_finish_preserves_writes_and_review_changes_requested() {
    let reviewer =
        reviewer_stage_md("  open-pr: { max: 1 }\n  comment: { max: 1 }\n  review: { max: 1 }");
    let fixer = "---\ndescription: Fix review.\ntrigger: reviewer.changes-requested\n\
                 provider: claude-code-action\nlimits:\n  timeout: 15m\n\
                 approval:\n  after:\n    wait-for: pr-merged\n---\nFix.\n";
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("reviewer.md", &reviewer),
        ("fixer.md", fixer),
    ]);
    let fake = tasks::repository();
    let pem = fake.register_app(
        4242,
        "acme-web-factory",
        &[
            ("contents", "write"),
            ("issues", "write"),
            ("pull_requests", "write"),
        ],
    );
    seed_stage(
        &root,
        &fake,
        &tasks::at("reviewer", Status::Running, Some(RunPhase::Agent)),
    );

    let transport = Arc::new(StageTransport::new(fake.clone()));
    transport.set_pulls(vec![pr_12_json()]);
    let raw_output = json!({
        "outcome": "done",
        "summary": "Found missing error handling",
        "cost_usd": 0.35,
        "writes": [
            { "kind": "open-pr", "title": "Valid PR", "body": "Follow-up fix", "files": [{ "path": "good.txt", "text": "yes" }] },
            { "kind": "open-pr", "branch": "wrong-prefix", "title": "Rejected", "files": [{ "path": "bad.txt", "text": "no" }] },
            { "kind": "comment", "body": "Please handle timeouts cleanly." },
            { "kind": "review", "verdict": "request-changes", "body": "Needs timeout handling." }
        ]
    });
    let collect_deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[
            ("FACT_AGENT_CONCLUSION", "success".to_owned()),
            ("FACT_AGENT_OUTPUT", raw_output.to_string()),
        ],
        1_796_172_000,
    );
    let collected = run_stage(
        &root,
        &[
            "--json", "run", "stage", "reviewer", "--item", "7", "--phase", "collect",
        ],
        &collect_deps,
    );
    assert_eq!(collected.code, 0, "{}", collected.err);
    assert!(root.join(".fact/result/raw.json").exists());

    let finish_deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[
            ("FACT_APP_ID", "4242".to_owned()),
            ("FACT_APP_PRIVATE_KEY", pem),
        ],
        1_796_172_010,
    );
    let finished = run_stage(
        &root,
        &[
            "--json", "run", "stage", "reviewer", "--item", "7", "--phase", "finish",
        ],
        &finish_deps,
    );
    assert_eq!(finished.code, 0, "{}", finished.err);
    let doc: Json = serde_json::from_str(&finished.out).expect("json");
    assert_eq!(doc["outcome"], "reviewer.changes-requested");
    assert_eq!(fake.pulls().len(), 1);
    assert_eq!(fake.pulls()[0].title, "Valid PR");
    assert!(
        fake.issue_comments(7)
            .iter()
            .any(|c| c.body.contains("Please handle timeouts cleanly."))
    );
    let reviews = transport.reviews.lock().expect("lock");
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].0, 12);
    assert_eq!(reviews[0].1["event"], "REQUEST_CHANGES");
    assert_eq!(reviews[0].1["body"], "Needs timeout handling.");
}

#[test]
fn finish_rejects_undeclared_write_kind() {
    let reviewer = r"---
description: Review PR.
trigger: intake
provider: claude-code-action
limits:
  timeout: 15m
outputs:
  comment: { max: 1 }
---
Review.
";
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("reviewer.md", reviewer),
    ]);
    let fake = tasks::repository();
    let rec = tasks::at("reviewer", Status::Running, Some(RunPhase::Agent));
    seed_stage(&root, &fake, &rec);

    let transport = Arc::new(StageTransport::new(fake.clone()));
    transport.set_pulls(vec![json!({
        "number": 12,
        "html_url": "https://github.example/pull/12",
        "body": "<!-- fact:item 7 -->",
        "head": { "ref": "fact/7-add-a-thing", "sha": "abc123" },
        "base": { "ref": "main" }
    })]);

    fs::create_dir_all(root.join(".fact/result")).expect("dir");
    fs::write(
        root.join(".fact/result/raw.json"),
        json!({
            "outcome": "done",
            "writes": [{ "kind": "review", "verdict": "approve", "body": "LGTM" }]
        })
        .to_string(),
    )
    .expect("write raw");
    fs::write(
        root.join(".fact/result/result.json"),
        json!({ "outcome": "done", "writes": [] }).to_string(),
    )
    .expect("write result");

    let token_file = root.join("fact-token");
    fs::write(&token_file, fake_token()).expect("write token file");
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[("FACT_TOKEN_FILE", token_file.display().to_string())],
        1_796_172_000,
    );
    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "reviewer", "--item", "7", "--phase", "finish",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    assert!(transport.reviews.lock().expect("lock").is_empty());

    let client = fact_adapters::github::GitHubClient::with_transport(
        fact_adapters::secret::SecretString::new(fake_token()),
        transport,
    );
    let adapter = fact_adapters::issues::GitHubIssues::new(client, "acme", "web", tasks::BOT);
    let saved = fact_adapters::http::block_on(fact_adapters::ProjectToolProvider::record(
        &adapter,
        &fact_adapters::RunCx::factory(),
        &fact_adapters::TaskId::new("7"),
    ))
    .expect("runtime")
    .expect("record")
    .expect("some");
    let review_write = saved.stages["reviewer"]
        .writes
        .iter()
        .find(|w| w.kind == "review")
        .expect("review write recorded");
    assert!(!review_write.applied);
    assert!(review_write.rejected.is_some(), "{review_write:?}");
}

#[test]
fn a_task_number_is_matched_whole_in_pull_request_bodies() {
    use super::hooks::mentions_item;
    assert!(mentions_item("Fixes #12", 12));
    assert!(mentions_item("Fixes #12.", 12));
    assert!(mentions_item("see #123 and #12", 12));
    assert!(!mentions_item("Fixes #123", 12));
    assert!(!mentions_item("Fixes #12a", 12));
    assert!(!mentions_item("no reference", 12));
}

#[test]
fn collect_without_a_structured_result_fails_closed() {
    for env in [
        vec![("FACT_AGENT_CONCLUSION", "success".to_owned())],
        Vec::new(),
    ] {
        let root = temp_factory(&[
            ("_factory.md", basic_factory_md()),
            ("coder.md", default_coder_md()),
        ]);
        let fake = tasks::repository();
        seed_stage(
            &root,
            &fake,
            &tasks::at("coder", Status::Running, Some(RunPhase::Agent)),
        );
        let transport = Arc::new(StageTransport::new(fake));
        let deps = deps_with_env(transport as Arc<dyn HttpTransport>, &env, 1_796_172_000);
        let res = run_stage(
            &root,
            &[
                "--json", "run", "stage", "coder", "--item", "7", "--phase", "collect",
            ],
            &deps,
        );
        assert_eq!(res.code, 0, "{}", res.err);
        let saved: Json = serde_json::from_str(
            &fs::read_to_string(root.join(".fact/result/result.json")).expect("res"),
        )
        .expect("json");
        assert_eq!(saved["outcome"], "failed", "{env:?}");
        assert_eq!(saved["failure_reason"], "invalid_output", "{env:?}");
    }
}

fn ci_green_prepare(status: Json) -> RunOutput {
    let coder = r"---
description: Gate on CI.
trigger: intake
provider: claude-code-action
hooks:
  before:
    - check: ci-green
limits:
  timeout: 15m
---
Go.
";
    let root = temp_factory(&[("_factory.md", basic_factory_md()), ("coder.md", coder)]);
    let fake = tasks::repository();
    seed_coder_running(&root, &fake);
    let transport = Arc::new(StageTransport::new(fake));
    transport.set_pulls(vec![json!({
        "number": 12,
        "html_url": "https://github.example/pull/12",
        "body": "<!-- fact:item 7 -->",
        "head": { "ref": "fact/7-add-a-thing", "sha": "abc123" },
        "base": { "ref": "main" }
    })]);
    transport.set_check_runs(json!({
        "check_runs": [{ "name": "ci", "status": "completed", "conclusion": "success" }]
    }));
    transport.set_combined_status(status);
    let deps = deps_with_env(transport, &[], 1_796_172_000);
    run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps,
    )
}

#[test]
fn ci_green_also_requires_the_commit_statuses_to_pass() {
    let failing = ci_green_prepare(json!({ "state": "failure", "total_count": 1 }));
    let doc: Json = serde_json::from_str(&failing.out).expect("json");
    assert_eq!(doc["status"], "failed", "{}", failing.err);

    let pending = ci_green_prepare(json!({ "state": "pending", "total_count": 2 }));
    let doc: Json = serde_json::from_str(&pending.out).expect("json");
    assert_eq!(doc["status"], "failed", "{}", pending.err);

    let passing = ci_green_prepare(json!({ "state": "success", "total_count": 1 }));
    let doc: Json = serde_json::from_str(&passing.out).expect("json");
    assert_ne!(doc["status"], "failed", "{}", passing.err);

    let none = ci_green_prepare(json!({ "state": "pending", "total_count": 0 }));
    let doc: Json = serde_json::from_str(&none.out).expect("json");
    assert_ne!(doc["status"], "failed", "{}", none.err);
}

#[test]
fn finish_cut_off_in_outputs_fails_and_applies_nothing_twice() {
    let root = finish_fixture_factory();
    let fake = tasks::repository();
    let rec = tasks::at("coder", Status::Running, Some(RunPhase::Outputs));
    seed_stage(&root, &fake, &rec);
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let deps = deps_with_env(transport, &[], 1_796_172_000);
    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "finish",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    assert_eq!(fake.pulls().len(), 0);
    assert!(!fake.issue_labels(7).contains("ready-for-review"));
    let doc: Json = serde_json::from_str(&res.out).expect("json");
    assert_eq!(doc["status"], "failed", "{doc}");
}

#[test]
fn finish_resumed_in_hooks_after_does_not_apply_the_outputs_again() {
    let root = finish_fixture_factory();
    let fake = tasks::repository();
    let mut rec = tasks::at("coder", Status::Running, Some(RunPhase::HooksAfter));
    rec.current_mut().outcome = Some("done".to_owned());
    seed_stage(&root, &fake, &rec);
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let deps = deps_with_env(transport, &[], 1_796_172_000);
    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "finish",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    assert_eq!(fake.pulls().len(), 0, "the pull request was opened again");
    assert!(!fake.issue_labels(7).contains("ready-for-review"));
}

const ADMIT_NOW: u64 = 1_796_172_012;

fn no_factory_limits() -> FactoryLimits {
    FactoryLimits {
        max_items_in_flight: None,
        max_runs_per_item: None,
        max_runs_per_day: None,
        budget_per_day: None,
    }
}

/// A record of task `number` whose agent started once for each of `runs_ago` seconds before now.
fn task_with_runs(number: u64, status: Status, runs_ago: &[u64], cost: f64) -> TaskRecord {
    let mut record = TaskRecord::new("acme-web", &format!("acme/web#{number}"), "coder");
    record.status = status;
    for ago in runs_ago {
        record.log(&format_utc(ADMIT_NOW - ago), "agent_started", "");
    }
    record.agent_runs = u32::try_from(runs_ago.len()).unwrap_or(u32::MAX);
    if let Some(ago) = runs_ago.last() {
        record.attempt = record.agent_runs;
        record.current_mut().attempts = record.attempt;
        record.record_charge(ADMIT_NOW - ago, cost);
    }
    record
}

fn shape_with_limits(lines: &str) -> fact_config::plan::FactoryShape {
    use fact_config::layers::{SourceFile, resolve};
    let factory = format!("---\nversion: 1\nname: acme\nlimits:\n{lines}---\nShared.\n");
    let solo = "---\ndescription: Answer.\nprovider: claude-code-action\ntrigger: intake\ntools: [Read]\noutputs:\n  comment: { max: 1 }\n---\nGo.\n";
    let files: Vec<SourceFile> = [("_factory.md", factory.as_str()), ("solo.md", solo)]
        .iter()
        .map(|(name, text)| SourceFile {
            path: format!(".fact/agents/{name}"),
            text: (*text).to_owned(),
        })
        .collect();
    let resolved = resolve(&files);
    resolved.shape.unwrap_or_else(|| {
        panic!(
            "no shape: {:?}",
            resolved
                .report
                .findings
                .iter()
                .map(|finding| finding.summary().to_owned())
                .collect::<Vec<_>>()
        )
    })
}

fn issues_over(transport: Arc<dyn HttpTransport>) -> fact_adapters::issues::GitHubIssues {
    let client = fact_adapters::github::GitHubClient::with_transport(
        fact_adapters::secret::SecretString::new(fake_token()),
        transport,
    );
    fact_adapters::issues::GitHubIssues::new(client, "acme", "web", tasks::BOT)
}

fn seed_day(fake: &FakeGitHub) {
    let seeded = [
        task_with_runs(8, Status::Running, &[1_200, 900], 0.0),
        task_with_runs(9, Status::Done, &[7_200, 3_600], 0.0),
        task_with_runs(10, Status::Done, &[90_000, 100_000], 0.0),
    ];
    for (number, record) in (8..).zip(&seeded) {
        fake.put_issue(number, "A task");
        tasks::seed_task(fake, number, record);
    }
}

fn admit_on(
    adapter: &fact_adapters::issues::GitHubIssues,
    shape: &fact_config::plan::FactoryShape,
    record: &TaskRecord,
) -> Result<(), String> {
    fact_adapters::http::block_on(admit_factory_run(
        adapter,
        &fact_adapters::RunCx::factory(),
        shape,
        &fact_adapters::TaskId::new("7"),
        record,
        ADMIT_NOW,
    ))
    .expect("runtime")
}

#[test]
fn factory_admits_a_run_until_the_item_reaches_max_runs_per_item() {
    let limits = FactoryLimits {
        max_runs_per_item: Some(10),
        ..no_factory_limits()
    };
    let mut record = TaskRecord::new("acme-web", "38", "coder");
    record.agent_runs = 9;
    assert!(admit(&limits, &record, &[], ADMIT_NOW).is_ok());

    record.agent_runs = 10;
    let refused = admit(&limits, &record, &[], ADMIT_NOW).expect_err("refused");
    assert_eq!(refused, "limit max-runs-per-item (10)");

    let unlimited = FactoryLimits {
        max_runs_per_item: None,
        ..limits
    };
    assert!(admit(&unlimited, &record, &[], ADMIT_NOW).is_ok());
}

#[test]
fn the_day_limit_counts_the_runs_of_every_task_in_the_last_24_hours() {
    let current = task_with_runs(7, Status::Running, &[600], 0.0);
    let history = [
        task_with_runs(8, Status::Running, &[1_200, 900], 0.0),
        task_with_runs(9, Status::Done, &[7_200, 3_600], 0.0),
        task_with_runs(10, Status::Done, &[90_000, 100_000], 0.0),
    ];
    let five = FactoryLimits {
        max_runs_per_day: Some(5),
        ..no_factory_limits()
    };
    let refused = admit(&five, &current, &history, ADMIT_NOW).expect_err("refused");
    assert_eq!(refused, "limit max-runs-per-day (5)");

    let six = FactoryLimits {
        max_runs_per_day: Some(6),
        ..no_factory_limits()
    };
    assert!(admit(&six, &current, &history, ADMIT_NOW).is_ok());
}

#[test]
fn the_daily_budget_adds_up_the_spend_that_tasks_reported_today() {
    let current = task_with_runs(7, Status::Running, &[600], 1.5);
    let history = [
        task_with_runs(8, Status::Running, &[1_200], 2.0),
        task_with_runs(9, Status::Done, &[3_600], 1.5),
        task_with_runs(10, Status::Done, &[90_000], 100.0),
    ];
    let five_dollars = FactoryLimits {
        budget_per_day: Some(fact_config::grammar::Amount::from_cents(500)),
        ..no_factory_limits()
    };
    let refused = admit(&five_dollars, &current, &history, ADMIT_NOW).expect_err("refused");
    assert_eq!(refused, "limit budget-per-day (5usd)");

    let more = FactoryLimits {
        budget_per_day: Some(fact_config::grammar::Amount::from_cents(501)),
        ..no_factory_limits()
    };
    assert!(admit(&more, &current, &history, ADMIT_NOW).is_ok());
}

#[test]
fn a_daily_budget_requires_dated_charges_and_readable_history() {
    let current = task_with_runs(7, Status::Running, &[600], 0.0);
    let capped = shape_with_limits("  budget-per-day: 100usd\n");
    let runs_only = shape_with_limits("  max-runs-per-day: 5\n");
    let fake = tasks::repository();
    fake.put_issue(8, "Legacy task");
    let mut legacy = TaskRecord::new("acme-web", "acme/web#8", "coder");
    legacy.cost_usd_today = 7.0;
    legacy.log(&format_utc(ADMIT_NOW), "commented", "alice");
    tasks::seed_task(&fake, 8, &legacy);
    let adapter = issues_over(Arc::new(fake));
    let refused = admit_on(&adapter, &capped, &current).expect_err("unknown charge time");
    assert!(
        refused.contains("charge history is incomplete"),
        "{refused}"
    );
    assert!(admit_on(&adapter, &runs_only, &current).is_ok());

    let fake = tasks::repository();
    fake.put_issue(9, "Unreadable task");
    fake.label_issue(9, "fact:stage:coder");
    fake.label_issue(9, "fact:running");
    fake.put_comment(9, tasks::BOT, "MEMBER", "<!-- fact:state v9\n{}\n-->");
    let adapter = issues_over(Arc::new(fake));
    let refused = admit_on(&adapter, &capped, &current).expect_err("unreadable prior record");
    assert!(
        refused.contains("task 9 has an unreadable record"),
        "{refused}"
    );
}

#[test]
fn the_daily_budget_includes_the_exact_cutoff_and_excludes_a_later_comment() {
    let current = task_with_runs(7, Status::Running, &[600], 99.99);
    let capped = shape_with_limits("  budget-per-day: 100usd\n");
    for (age, allowed) in [(86_400, false), (86_401, true)] {
        let fake = tasks::repository();
        fake.put_issue(8, "Other task");
        let mut other = task_with_runs(8, Status::Done, &[age], 0.01);
        other.log(&format_utc(ADMIT_NOW), "commented", "alice");
        tasks::seed_task(&fake, 8, &other);
        let adapter = issues_over(Arc::new(fake));
        let result = admit_on(&adapter, &capped, &current);
        assert_eq!(result.is_ok(), allowed, "age {age}, admission {result:?}");
    }
}

#[test]
fn the_run_history_comes_from_tasks_in_flight_and_tasks_done_in_the_last_day() {
    let fake = tasks::repository();
    seed_day(&fake);
    let adapter = issues_over(Arc::new(fake.clone()));
    let current = task_with_runs(7, Status::Running, &[600], 0.0);

    let refused = admit_on(
        &adapter,
        &shape_with_limits("  max-runs-per-day: 5\n"),
        &current,
    )
    .expect_err("one run over");
    assert_eq!(refused, "limit max-runs-per-day (5)");

    assert!(
        admit_on(
            &adapter,
            &shape_with_limits("  max-runs-per-day: 6\n"),
            &current
        )
        .is_ok()
    );
}

#[test]
fn the_history_is_not_read_when_no_day_limit_is_set() {
    let fake = tasks::repository();
    seed_day(&fake);
    let adapter = issues_over(Arc::new(fake.clone()));
    let current = task_with_runs(7, Status::Running, &[600], 0.0);
    let mut shape = shape_with_limits("  max-runs-per-day: 50\n");
    shape.max_runs_per_day = None;

    assert!(admit_on(&adapter, &shape, &current).is_ok());
    assert!(
        fake.requests()
            .iter()
            .all(|request| !request.starts_with("GET /search/issues")),
        "{:?}",
        fake.requests()
    );
}

#[derive(Debug)]
struct SearchDenied(FakeGitHub);

impl HttpTransport for SearchDenied {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async move {
            if request.url.contains("/search/issues") {
                return Ok(HttpResponse {
                    status: 403,
                    headers: BTreeMap::new(),
                    body: r#"{"message":"Resource not accessible by integration"}"#.to_owned(),
                });
            }
            self.0.send(request).await
        })
    }
}

#[test]
fn a_run_is_refused_when_the_history_of_the_day_cannot_be_read() {
    let fake = tasks::repository();
    seed_day(&fake);
    let adapter = issues_over(Arc::new(SearchDenied(fake)));
    let current = task_with_runs(7, Status::Running, &[600], 0.0);

    let refused = admit_on(
        &adapter,
        &shape_with_limits("  max-runs-per-day: 50\n"),
        &current,
    )
    .expect_err("refused");
    assert!(
        refused.starts_with("could not read the runs of the last day"),
        "{refused}"
    );
}

#[test]
fn a_run_over_its_budget_fails_with_a_budget_reason() {
    let limits = RunLimits {
        budget: Some(fact_config::grammar::Amount::from_cents(500)),
        ..RunLimits::default()
    };
    let mut result = AgentResult {
        outcome: "success".to_owned(),
        summary: Some("done".to_owned()),
        writes: Vec::new(),
        cost_usd: Some(6.25),
        failure_reason: None,
    };
    apply_spend_limit(&mut result, &limits, 1_796_172_000);
    assert_eq!(result.failure_reason.as_deref(), Some("budget"));
    assert_eq!(result.summary.as_deref(), Some("limit budget (5usd)"));

    let mut under = AgentResult {
        cost_usd: Some(4.0),
        failure_reason: None,
        ..result.clone()
    };
    apply_spend_limit(&mut under, &limits, 1_796_172_000);
    assert_eq!(under.failure_reason, None);

    let mut already_failed = AgentResult {
        failure_reason: Some("max-turns".to_owned()),
        ..result
    };
    apply_spend_limit(&mut already_failed, &limits, 1_796_172_000);
    assert_eq!(already_failed.failure_reason.as_deref(), Some("max-turns"));
}

const CURSOR_KEY: &str = "cursor-test-key";

fn cursor_coder() -> &'static str {
    r"---
description: Implement the task.
trigger: intake
provider: cursor
model: composer-2
auth:
  api-key: { secret: FACT_CURSOR_API_KEY }
limits:
  timeout: 15m
outputs:
  open-pr:
    max: 1
    draft: false
approval:
  after:
    wait-for: pr-merged
---
Implement {{ item.key }} on {{ stage.branch }}.
"
}

fn cursor_agent_id() -> String {
    fact_adapters::cursor::agent_id("https://github.com/acme/web", "7:coder:1")
}

fn run_cursor_agent(
    root: &Path,
    cursor: &FakeCursor,
    key: Option<&str>,
) -> (RunOutput, Arc<StageTransport>, FakeGitHub) {
    let fake = tasks::repository();
    let pem = fake.register_app(
        4242,
        "acme-web-factory",
        &[("contents", "write"), ("issues", "write")],
    );
    let rec = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    seed_stage(root, &fake, &rec);
    let transport = Arc::new(StageTransport::new(fake.clone()));
    transport.set_cursor(cursor.clone());
    let mut env = vec![
        ("FACT_APP_ID", "4242".to_owned()),
        ("FACT_APP_PRIVATE_KEY", pem),
    ];
    if let Some(key) = key {
        env.push(("FACT_CURSOR_API_KEY", key.to_owned()));
    }
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &env,
        1_796_172_000,
    );
    let res = run_stage(
        root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "agent",
        ],
        &deps,
    );
    (res, transport, fake)
}

#[test]
fn a_cursor_agent_is_dispatched_once_and_its_message_becomes_the_result() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", cursor_coder()),
    ]);
    let cursor = FakeCursor::new(CURSOR_KEY);
    let id = cursor_agent_id();
    cursor.put_agent(&id);
    cursor.end(
        &id,
        "FINISHED",
        "Done.\n```json\n{\"outcome\":\"done\",\"summary\":\"Added it\",\"writes\":[{\"kind\":\"open-pr\",\"title\":\"Add it\",\"body\":\"Adds it\"}]}\n```",
    );
    let (res, transport, _fake) = run_cursor_agent(&root, &cursor, Some(CURSOR_KEY));
    assert_eq!(res.code, 0, "{}", res.err);

    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(saved["outcome"], "done");
    assert_eq!(saved["summary"], "Added it");
    let raw: Json =
        serde_json::from_str(&fs::read_to_string(root.join(".fact/result/raw.json")).expect("raw"))
            .expect("json");
    assert_eq!(raw["writes"][0]["kind"], "open-pr");

    assert_eq!(cursor.runs_of(&id), 1, "no second run was started");
    assert_eq!(transport.refs.lock().expect("lock").len(), 0);

    let collected = deps_with_env(transport, &[], 1_796_172_000);
    let again = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "collect",
        ],
        &collected,
    );
    assert_eq!(again.code, 0, "{}", again.err);
    let kept: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(
        kept["outcome"], "done",
        "collect kept the result of the agent phase"
    );
}

#[test]
fn a_cursor_stage_creates_its_branch_in_the_prepare_job_with_contents_write() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", cursor_coder()),
    ]);
    let fake = tasks::repository();
    seed_stage(&root, &fake, &tasks::at("coder", Status::Running, None));
    let transport = Arc::new(StageTransport::new(fake.clone()));
    transport.set_cursor(FakeCursor::new(CURSOR_KEY));
    let token_file = root.join("fact-token");
    fs::write(&token_file, fake_token()).expect("write token file");
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &[("FACT_TOKEN_FILE", token_file.display().to_string())],
        1_796_172_000,
    );
    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    let doc: Json = serde_json::from_str(&res.out).expect("json");
    assert_eq!(doc["next"], "agent");
    let created = transport.refs.lock().expect("lock").clone();
    assert_eq!(created.len(), 1);
    assert!(created[0].starts_with("refs/heads/fact/7-"), "{created:?}");
}

#[test]
fn a_cursor_run_that_errors_becomes_a_failed_result() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", cursor_coder()),
    ]);
    let cursor = FakeCursor::new(CURSOR_KEY);
    let id = cursor_agent_id();
    cursor.put_agent(&id);
    cursor.end(&id, "ERROR", "the clone failed");
    let (res, _transport, _fake) = run_cursor_agent(&root, &cursor, Some(CURSOR_KEY));
    assert_eq!(res.code, 0, "{}", res.err);
    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(saved["outcome"], "failed");
    assert_eq!(saved["failure_reason"], "agent_failed");
    assert!(!root.join(".fact/result/raw.json").exists());
}

#[test]
fn a_cursor_run_still_working_at_the_timeout_is_cancelled_and_fails_with_timeout() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", cursor_coder()),
    ]);
    let cursor = FakeCursor::new(CURSOR_KEY);
    cursor.put_agent(&cursor_agent_id());
    let (res, _transport, _fake) = run_cursor_agent(&root, &cursor, Some(CURSOR_KEY));
    assert_eq!(res.code, 0, "{}", res.err);
    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(saved["outcome"], "failed");
    assert_eq!(saved["failure_reason"], "timeout");
    assert!(
        cursor
            .requests()
            .iter()
            .any(|line| line.contains("/cancel")),
        "the run was cancelled: {:?}",
        cursor.requests()
    );
}

#[test]
fn limits_cursor_cannot_enforce_are_not_sent_to_its_agent() {
    let with_limits = cursor_coder().replace(
        "  timeout: 15m\n",
        "  timeout: 15m\n  max-turns: 30\n  budget: 5usd\n",
    );
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", &with_limits),
    ]);
    let cursor = FakeCursor::new(CURSOR_KEY);
    let id = cursor_agent_id();
    cursor.put_agent(&id);
    cursor.end(&id, "ERROR", "stopped");
    let (res, _transport, _fake) = run_cursor_agent(&root, &cursor, Some(CURSOR_KEY));
    assert_eq!(res.code, 0, "{}", res.err);
    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(saved["failure_reason"], "agent_failed");
}

#[test]
fn a_cursor_message_without_a_result_block_fails_closed() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", cursor_coder()),
    ]);
    let cursor = FakeCursor::new(CURSOR_KEY);
    let id = cursor_agent_id();
    cursor.put_agent(&id);
    cursor.end(&id, "FINISHED", "I made the change.");
    let (res, _transport, _fake) = run_cursor_agent(&root, &cursor, Some(CURSOR_KEY));
    assert_eq!(res.code, 0, "{}", res.err);
    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(saved["outcome"], "failed");
    assert_eq!(saved["failure_reason"], "invalid_output");
}

#[test]
fn a_cursor_stage_without_its_key_stops_before_any_call() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", cursor_coder()),
    ]);
    let cursor = FakeCursor::new(CURSOR_KEY);
    let (res, transport, _fake) = run_cursor_agent(&root, &cursor, None);
    assert_ne!(res.code, 0);
    assert!(res.err.contains("FACT_CURSOR_API_KEY"), "{}", res.err);
    assert_eq!(cursor.requests().len(), 0);
    assert!(transport.refs.lock().expect("lock").is_empty());
}

const AUTOMATION_AUTHOR: &str = "cursor[bot]";

fn automation_reviewer() -> &'static str {
    r"---
description: Review the task.
trigger: intake
provider: cursor
adapter: { mode: automation, experimental: true }
outputs:
  comment: { max: 1 }
  open-pr: { max: 1, draft: false }
approval:
  after:
    wait-for: pr-merged
---
Review as {{ stage.id }} for {{ factory.name }}.
"
}

fn automation_digest() -> String {
    fact_adapters::cursor::automation::prompt_digest("Review as coder for acme-web.")
}

fn automation_result_comment(digest: &str) -> String {
    format!(
        "Done.\n```json\n{{\"outcome\":\"done\",\"summary\":\"Looks fine\",\"prompt_digest\":\"{digest}\"}}\n```"
    )
}

struct Automation {
    root: PathBuf,
    fake: FakeGitHub,
    transport: Arc<StageTransport>,
    env: Vec<(&'static str, String)>,
}

impl Automation {
    fn new(rec: &TaskRecord) -> Automation {
        let root = temp_factory(&[
            ("_factory.md", basic_factory_md()),
            ("coder.md", automation_reviewer()),
        ]);
        let fake = tasks::repository();
        let pem = fake.register_app(
            4242,
            "acme-web-factory",
            &[("contents", "write"), ("issues", "write")],
        );
        seed_stage(&root, &fake, rec);
        let transport = Arc::new(StageTransport::new(fake.clone()));
        let env = vec![
            ("FACT_APP_ID", "4242".to_owned()),
            ("FACT_APP_PRIVATE_KEY", pem),
        ];
        Automation {
            root,
            fake,
            transport,
            env,
        }
    }

    fn phase(&self, phase: &str) -> (Json, RunOutput) {
        let deps = deps_with_env(
            Arc::clone(&self.transport) as Arc<dyn HttpTransport>,
            &self.env,
            1_796_172_000,
        );
        let res = run_stage(
            &self.root,
            &[
                "--json", "run", "stage", "coder", "--item", "7", "--phase", phase,
            ],
            &deps,
        );
        assert_eq!(res.code, 0, "{}", res.err);
        (serde_json::from_str(&res.out).unwrap_or(Json::Null), res)
    }
}

fn awaiting_result() -> TaskRecord {
    let mut rec = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    rec.current_mut().run = Some(fact_run::automation::marker_note(rec.attempt));
    rec
}

#[test]
fn an_automation_stage_sets_its_run_marker_once_and_starts_no_agent_job() {
    let auto = Automation::new(&tasks::at("coder", Status::Running, None));
    let (doc, _) = auto.phase("prepare");
    assert_eq!(doc["next"], "");
    assert_eq!(doc["status"], "running");
    assert!(auto.fake.issue_labels(7).contains("fact:run:coder"));
    let record = tasks::record_of(&auto.fake).expect("record");
    assert_eq!(
        record.stages["coder"].run.as_deref(),
        Some("run-marker:1"),
        "the record notes the marker"
    );
    assert!(
        record.stages["coder"].deadline.is_some(),
        "the deadline is recorded so reconcile can fail an automation that never answers"
    );

    auto.fake.unlabel_issue(7, "fact:run:coder");
    let (again, _) = auto.phase("prepare");
    assert_eq!(again["next"], "");
    assert!(
        !auto.fake.issue_labels(7).contains("fact:run:coder"),
        "a retry of the job does not fire the automation twice"
    );
}

#[test]
fn an_automation_stage_waits_until_the_result_comment_arrives() {
    let auto = Automation::new(&awaiting_result());
    let (doc, _) = auto.phase("prepare");
    assert_eq!(doc["next"], "");
    auto.fake.put_comment(
        7,
        "mallory",
        "NONE",
        &automation_result_comment(&automation_digest()),
    );
    let (still, _) = auto.phase("prepare");
    assert_eq!(
        still["next"], "",
        "a comment from anyone else is not the result"
    );
    auto.fake.put_comment(
        7,
        AUTOMATION_AUTHOR,
        "NONE",
        &automation_result_comment(&automation_digest()),
    );
    let (ready, _) = auto.phase("prepare");
    assert_eq!(ready["next"], "finish");
}

#[test]
fn the_finish_job_records_the_result_the_automation_commented() {
    let auto = Automation::new(&awaiting_result());
    auto.fake.label_issue(7, "fact:run:coder");
    auto.fake.put_comment(
        7,
        AUTOMATION_AUTHOR,
        "NONE",
        &automation_result_comment(&automation_digest()),
    );
    let (doc, _) = auto.phase("finish");
    assert_eq!(doc["status"], "waiting", "{doc}");
    let record = tasks::record_of(&auto.fake).expect("record");
    assert_eq!(record.stages["coder"].outcome.as_deref(), Some("done"));
    assert_eq!(
        record.stages["coder"].summary.as_deref(),
        Some("Looks fine")
    );
    assert!(!auto.fake.issue_labels(7).contains("fact:run:coder"));
}

#[test]
fn a_stale_prompt_fails_the_stage_with_automation_stale() {
    let auto = Automation::new(&awaiting_result());
    auto.fake.put_comment(
        7,
        AUTOMATION_AUTHOR,
        "NONE",
        &automation_result_comment("sha256:0000"),
    );
    let (doc, _) = auto.phase("finish");
    assert_eq!(doc["status"], "failed", "{doc}");
    let record = tasks::record_of(&auto.fake).expect("record");
    assert_eq!(record.status, Status::Failed);
    let summary = record.stages["coder"].summary.clone().unwrap_or_default();
    assert!(summary.starts_with("automation-stale"), "{summary}");
}

#[test]
fn writes_beyond_outputs_pause_the_task() {
    let auto = Automation::new(&awaiting_result());
    auto.fake.put_comment(
        7,
        AUTOMATION_AUTHOR,
        "NONE",
        &automation_result_comment(&automation_digest()),
    );
    auto.fake
        .put_comment(7, AUTOMATION_AUTHOR, "NONE", "First note.");
    auto.fake
        .put_comment(7, AUTOMATION_AUTHOR, "NONE", "Second note.");
    auto.fake.put_label_event(7, AUTOMATION_AUTHOR, "security");
    let (doc, _) = auto.phase("finish");
    assert_eq!(doc["status"], "paused", "{doc}");
    let record = tasks::record_of(&auto.fake).expect("record");
    assert_eq!(record.status, Status::Paused);
    let reason = record.pause.map(|pause| pause.reason).unwrap_or_default();
    assert!(reason.contains("add-labels"), "{reason}");
    assert!(reason.contains("comment"), "{reason}");
}

fn policy_file(cap: &str) -> String {
    format!(
        "---\nversion: 1\nname: acme-baseline\nrules:\n  - id: budget-cap\n    field: agent.limits.budget\n    at-most: {cap}\n---\nKeep the budget under the cap.\n"
    )
}

fn lock_with_policy(extra: &str) -> String {
    format!(
        "lock_version = 1\nformat_version = 1\n\n[fact]\nversion = \"0.0.29\"\n\n[files]\n\n[graph]\ndigest = \"sha256:0\"\n\n[policy]\nsource = \"policy.md\"\n{extra}"
    )
}

fn prepare_under_policy(cap: &str, lock_extra: &str) -> (Json, FakeGitHub) {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", default_coder_md()),
        ("fact.lock", &lock_with_policy(lock_extra)),
    ]);
    fs::write(root.join("policy.md"), policy_file(cap)).expect("write policy");
    let fake = tasks::repository();
    seed_coder_running(&root, &fake);
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let deps = deps_with_env(transport, &[], 1_796_172_000);
    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    (serde_json::from_str(&res.out).expect("json"), fake)
}

#[test]
fn a_stage_that_breaks_the_recorded_policy_fails_with_reason_policy_before_any_agent_starts() {
    let (doc, fake) = prepare_under_policy("2usd", "");
    assert_eq!(doc["next"], "");
    assert_eq!(doc["status"], "failed");
    let record = tasks::record_of(&fake).expect("record");
    let summary = record.stages["coder"].summary.clone().unwrap_or_default();
    assert!(summary.starts_with("policy: "), "{summary}");
    assert!(summary.contains("budget-cap"), "{summary}");
}

#[test]
fn a_stage_that_meets_the_recorded_policy_runs() {
    let (doc, _) = prepare_under_policy("3usd", "");
    assert_eq!(doc["next"], "agent");
    assert_eq!(doc["status"], "running");
}

#[test]
fn a_policy_that_apply_ignored_is_not_checked_at_run_time() {
    let (doc, _) = prepare_under_policy("2usd", "ignored = true\n");
    assert_eq!(doc["next"], "agent");
}

fn prepare_under_lock(coder_digest: &str) -> (Json, FakeGitHub) {
    let lock = format!(
        "lock_version = 1\nformat_version = 1\n\n[fact]\nversion = \"0.0.29\"\n\n[files]\n\"coder.md\" = \"{coder_digest}\"\n\n[graph]\ndigest = \"sha256:0\"\n"
    );
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", default_coder_md()),
        ("fact.lock", &lock),
    ]);
    let fake = tasks::repository();
    seed_coder_running(&root, &fake);
    let transport = Arc::new(StageTransport::new(fake.clone()));
    let deps = deps_with_env(transport, &[], 1_796_172_000);
    let res = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "prepare",
        ],
        &deps,
    );
    assert_eq!(res.code, 0, "{}", res.err);
    (serde_json::from_str(&res.out).expect("json"), fake)
}

#[test]
fn a_stage_whose_files_differ_from_the_lock_fails_with_reason_lock_stale() {
    let (doc, fake) = prepare_under_lock("sha256:0000");
    assert_eq!(doc["next"], "");
    assert_eq!(doc["status"], "failed");
    let record = tasks::record_of(&fake).expect("record");
    let summary = record.stages["coder"].summary.clone().unwrap_or_default();
    assert!(summary.starts_with("lock-stale: "), "{summary}");
    assert!(summary.contains("coder.md"), "{summary}");
    assert!(summary.contains("fact apply"), "{summary}");
}

#[test]
fn a_stage_whose_files_match_the_lock_runs() {
    let digest = fact_adapters::actions::text_digest(default_coder_md());
    let (doc, _) = prepare_under_lock(&digest);
    assert_eq!(doc["next"], "agent");
    assert_eq!(doc["status"], "running");
}

fn managed_coder() -> &'static str {
    r"---
description: Implement the task.
trigger: intake
provider: claude-managed
limits:
  timeout: 15m
  budget: 5usd
outputs:
  open-pr:
    max: 1
    draft: false
approval:
  after:
    wait-for: pr-merged
---
Implement {{ item.key }}.
"
}

struct ManagedRun {
    res: RunOutput,
    fake: FakeGitHub,
    temp: PathBuf,
}

fn run_managed_agent(root: &Path, managed: &FakeManagedAgents, inventory: bool) -> ManagedRun {
    let fake = tasks::repository();
    seed_stage(
        root,
        &fake,
        &tasks::at("coder", Status::Running, Some(RunPhase::Agent)),
    );
    if inventory {
        let agent = managed.put_agent(json!({ "name": "fact-acme-web-coder" }));
        let environment = managed.put_environment(json!({ "name": "fact-acme-web" }));
        fake.put_inventory(
            &json!({
                "inventory_version": 1,
                "factory": "acme-web",
                "resources": [
                    { "address": "claude-managed.agent.coder", "ownership": "owned", "id": agent },
                    { "address": "claude-managed.environment.fact-acme-web", "ownership": "owned", "id": environment },
                ],
                "journal": null,
            })
            .to_string(),
        );
    }
    let transport = Arc::new(StageTransport::new(fake.clone()));
    transport.set_managed(managed.clone());
    let temp = root.join("runner-temp");
    fs::create_dir_all(&temp).expect("runner temp");
    let token_file = temp.join("fact-token");
    fs::write(&token_file, fake_token()).expect("write token file");
    let identity = temp
        .join("fact-anthropic-identity.jwt")
        .display()
        .to_string();
    let env = vec![
        ("FACT_TOKEN_FILE", token_file.display().to_string()),
        ("GITHUB_ACTIONS", "true".to_owned()),
        ("ANTHROPIC_FEDERATION_RULE_ID", "fdrl_test".to_owned()),
        ("ANTHROPIC_ORGANIZATION_ID", "org-test".to_owned()),
        ("ANTHROPIC_IDENTITY_TOKEN_FILE", identity),
        (
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            fake_managed::OIDC_URL.to_owned(),
        ),
        (
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
            fake_managed::OIDC_REQUEST_TOKEN.to_owned(),
        ),
        ("RUNNER_TEMP", temp.display().to_string()),
    ];
    let deps = deps_with_env(
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
        &env,
        1_796_172_000,
    );
    let res = run_stage(
        root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "agent",
        ],
        &deps,
    );
    ManagedRun { res, fake, temp }
}

#[test]
fn a_managed_session_runs_with_workload_identity_and_its_message_becomes_the_result() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", managed_coder()),
    ]);
    let managed = FakeManagedAgents::new("unused-key").with_rule("fdrl_test");
    managed.script(vec![
        json!({ "type": "session.status_running" }),
        json!({ "type": "agent.tool_use", "name": "bash", "input": { "command": "cargo test" } }),
        json!({ "type": "agent.message", "content": [{ "type": "text", "text":
            "Done.\n```json\n{\"outcome\":\"done\",\"summary\":\"Added it\",\"writes\":[{\"kind\":\"open-pr\",\"title\":\"Add it\",\"body\":\"Adds it\",\"files\":[{\"path\":\"src/it.rs\",\"text\":\"pub fn it() {}\\n\"}]}]}\n```" }] }),
        json!({ "type": "session.status_idle", "stop_reason": { "type": "end_turn" } }),
    ]);
    let ran = run_managed_agent(&root, &managed, true);
    assert_eq!(ran.res.code, 0, "{}", ran.res.err);

    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(saved["outcome"], "done");
    let raw: Json =
        serde_json::from_str(&fs::read_to_string(root.join(".fact/result/raw.json")).expect("raw"))
            .expect("json");
    assert_eq!(raw["writes"][0]["files"][0]["path"], "src/it.rs");

    assert_eq!(managed.audiences(), ["https://api.anthropic.com"]);
    let exchange = &managed.exchanges()[0];
    assert_eq!(exchange["federation_rule_id"], "fdrl_test");
    assert_eq!(exchange["organization_id"], "org-test");
    let identity = ran.temp.join("fact-anthropic-identity.jwt");
    assert_eq!(
        fs::read_to_string(&identity).expect("identity file"),
        fake_managed::IDENTITY_TOKEN
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&identity).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let sessions = managed.sessions();
    assert_eq!(sessions.len(), 1, "one session per run");
    let session = &sessions[0];
    let repository = &session["resources"][0];
    assert_eq!(repository["type"], "github_repository");
    assert_eq!(repository["url"], "https://github.com/acme/web");
    let mounted = repository["authorization_token"].as_str().expect("token");
    assert_eq!(
        mounted,
        fake_token(),
        "the broker token from FACT_TOKEN_FILE"
    );
    assert_eq!(session["budget"]["max_list_cost"]["amount"], "500");
    assert_eq!(session["metadata"]["fact_stage"], "coder");
    let prompt = session["initial_events"][0]["content"][0]["text"]
        .as_str()
        .expect("prompt");
    assert!(prompt.starts_with("Implement #7."), "{prompt}");
    assert!(prompt.contains("```json"), "the result instructions follow");

    let id = "sesn_00000003";
    assert!(managed.archived(id));
    assert!(
        ran.res.err.contains(&format!(
            "session: {id} started with workload identity federation"
        )),
        "{}",
        ran.res.err
    );
    assert!(ran.res.err.contains("tool: bash"), "{}", ran.res.err);
    for secret in [
        fake_managed::ACCESS_TOKEN,
        fake_managed::IDENTITY_TOKEN,
        mounted,
    ] {
        assert!(!ran.res.out.contains(secret) && !ran.res.err.contains(secret));
    }

    let record = tasks::record_of(&ran.fake).expect("record");
    let stage = record.stages.get("coder").expect("stage");
    assert_eq!(stage.provider.as_deref(), Some("claude-managed"));
    assert_eq!(stage.run.as_deref(), Some(id));
}

#[test]
fn a_managed_stage_without_an_applied_agent_says_to_run_apply() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", managed_coder()),
    ]);
    let managed = FakeManagedAgents::new("unused-key").with_rule("fdrl_test");
    let ran = run_managed_agent(&root, &managed, false);
    assert_ne!(ran.res.code, 0);
    assert!(ran.res.err.contains("run `fact apply`"), "{}", ran.res.err);
    assert_eq!(managed.sessions().len(), 0);
}

#[test]
fn a_managed_session_that_reaches_its_budget_fails_with_the_budget_reason() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", managed_coder()),
    ]);
    let managed = FakeManagedAgents::new("unused-key").with_rule("fdrl_test");
    managed.script(vec![json!({
        "type": "session.status_idle",
        "stop_reason": { "type": "budget_reached" },
    })]);
    let ran = run_managed_agent(&root, &managed, true);
    assert_eq!(ran.res.code, 0, "{}", ran.res.err);
    let saved: Json = serde_json::from_str(
        &fs::read_to_string(root.join(".fact/result/result.json")).expect("result"),
    )
    .expect("json");
    assert_eq!(saved["outcome"], "failed");
    assert_eq!(saved["failure_reason"], "budget");
}

#[derive(Debug)]
struct CutOffSave {
    inner: StageTransport,
    patch: AtomicUsize,
    reject: usize,
}

impl HttpTransport for CutOffSave {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        if request.method == Method::Patch
            && request.url.contains("/issues/comments/")
            && self.patch.fetch_add(1, Ordering::SeqCst) + 1 == self.reject
        {
            return Box::pin(async move {
                Ok(HttpResponse {
                    status: 422,
                    headers: BTreeMap::new(),
                    body: json!({"message":"fixture rejected record save"}).to_string(),
                })
            });
        }
        self.inner.send(request)
    }
}

#[test]
fn finish_never_repeats_an_uncertain_output_or_hook() {
    // Patches save output intent, output results, hook intent, hook receipt, then completion.
    for reject in [2, 3, 4, 5] {
        let root = finish_fixture_factory();
        let coder = root.join(".fact/agents/coder.md");
        let config = fs::read_to_string(&coder).unwrap();
        let head = config.split_once("outputs:").unwrap().0;
        fs::write(&coder, format!("{head}outputs:\n  comment: {{ max: 1 }}\nhooks:\n  after:\n    - comment: hook-notice\n---\nCode.\n")).unwrap();
        let raw = json!({"outcome":"done","summary":"complete","cost_usd":0.75,
                         "writes":[{"kind":"comment","body":"output-notice"}]});
        fs::write(root.join(".fact/result/result.json"), raw.to_string()).unwrap();
        let fake = tasks::repository();
        let mut record = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
        record.current_mut().started_at = Some(format_utc(1_796_171_000));
        record.current_mut().deadline = Some(format_utc(1_796_172_800));
        seed_stage(&root, &fake, &record);
        let deps = deps_with_env(
            Arc::new(CutOffSave {
                inner: StageTransport::new(fake.clone()),
                patch: AtomicUsize::new(0),
                reject,
            }),
            &[],
            1_796_172_000,
        );
        let finish = || {
            run_stage(
                &root,
                &[
                    "--json", "run", "stage", "coder", "--item", "7", "--phase", "finish",
                ],
                &deps,
            )
        };
        let first = finish();
        assert_eq!(first.code, 5, "patch {reject}: {}", first.err);
        let second = finish();
        assert_eq!(second.code, 0, "patch {reject}: {}", second.err);
        assert_eq!(finish().code, 0);
        let replies = tasks::plain_replies(&fake);
        let count = |word: &str| replies.iter().filter(|s| s.contains(word)).count();
        assert_eq!(count("output-notice"), 1);
        assert_eq!(
            count("hook-notice"),
            usize::from(reject != 2),
            "patch {reject}"
        );
        let stored = tasks::record_of(&fake).unwrap();
        assert_eq!(stored.cost_usd_today, 0.75);
        if matches!(reject, 2 | 4) {
            assert_eq!(stored.status, Status::Failed);
            assert_eq!(stored.stage, "coder");
        } else {
            assert_eq!(stored.stage, "reviewer");
        }
    }
}

#[test]
fn stale_artifact_cannot_finish_a_new_attempt() {
    let root = finish_fixture_factory();
    let fake = tasks::repository();
    let mut record = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    record.attempt = 2;
    seed_stage(&root, &fake, &record);
    let path = root.join(super::INTENT_PATH);
    let mut intent: Json = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    intent["attempt"] = json!(1);
    fs::write(path, intent.to_string()).unwrap();
    let deps = deps_with_env(
        Arc::new(StageTransport::new(fake.clone())),
        &[],
        1_796_172_000,
    );
    let result = run_stage(
        &root,
        &[
            "--json", "run", "stage", "coder", "--item", "7", "--phase", "finish",
        ],
        &deps,
    );
    assert_ne!(result.code, 0);
    assert_eq!(fake.pulls(), Vec::<fact_testkit::github::FakePull>::new());
    assert_eq!(
        tasks::record_of(&fake).unwrap().phase,
        Some(RunPhase::Agent)
    );
}

#[derive(Debug)]
struct LostReply(StageTransport);

impl HttpTransport for LostReply {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let pull = request.method == Method::Post && request.url.ends_with("/pulls");
        let lose = request.method == Method::Post
            && request.url.ends_with("/issues/7/comments")
            && request
                .body
                .as_deref()
                .is_some_and(|s| s.contains("one-visible-comment"));
        Box::pin(async move {
            let mut response = self.0.send(request).await?;
            if pull {
                response.status = 503;
                response.body = "{}".to_owned();
            }
            if lose {
                Err(TransportError::Timeout)
            } else {
                Ok(response)
            }
        })
    }
}

#[test]
fn an_accepted_comment_with_a_lost_response_stops_before_after_hooks() {
    let root = finish_fixture_factory();
    let file = root.join(".fact/agents/coder.md");
    let text = fs::read_to_string(&file).unwrap();
    let head = text.split_once("outputs:").unwrap().0;
    fs::write(&file, format!("{head}outputs:\n  comment: {{ max: 1 }}\nhooks:\n  after:\n    - comment: follow-up-notice\n---\nCode.\n")).unwrap();
    let raw = json!({"outcome":"done","writes":[{"kind":"comment","body":"one-visible-comment"}]});
    fs::write(root.join(super::RESULT_PATH), raw.to_string()).unwrap();
    let fake = tasks::repository();
    seed_stage(
        &root,
        &fake,
        &tasks::at("coder", Status::Running, Some(RunPhase::Agent)),
    );
    let deps = deps_with_env(
        Arc::new(LostReply(StageTransport::new(fake.clone()))),
        &[],
        1_796_172_000,
    );
    for _ in 0..2 {
        let result = run_stage(
            &root,
            &[
                "--json", "run", "stage", "coder", "--item", "7", "--phase", "finish",
            ],
            &deps,
        );
        assert_eq!(result.code, 0, "{}", result.err);
    }
    let record = tasks::record_of(&fake).unwrap();
    assert_eq!(record.status, Status::Failed);
    assert_eq!(record.stage, "coder");
    let posts = tasks::plain_replies(&fake);
    assert_eq!(
        posts
            .iter()
            .filter(|s| s.contains("one-visible-comment"))
            .count(),
        1
    );
    assert!(!posts.iter().any(|s| s.contains("follow-up-notice")));
}

#[test]
fn a_targeted_pull_and_its_review_stay_together_while_the_task_stays_home() {
    use fact_testkit::github::FakeOrganization;
    let root = finish_fixture_factory();
    let agents = root.join(".fact/agents");
    fs::write(
        agents.join("_factory.md"),
        basic_factory_md().replace(
            "version: 1",
            "version: 1\nrepository:\n  repos: [acme/api, acme/docs]",
        ),
    )
    .unwrap();
    let coder = agents.join("coder.md");
    fs::write(
        &coder,
        fs::read_to_string(&coder)
            .unwrap()
            .replace("    max: 1", "    max: 1\n    draft: true")
            .replace(
                "      set-status: In Review",
                "      comment: Ordered review",
            ),
    )
    .unwrap();
    let reviewer = reviewer_stage_md("  review: { max: 1 }")
        .replace("trigger: intake", "trigger: coder.done")
        .replace(
            "Review {{ item.key }}.",
            "Review {{ repo.full_name }} PR {{ pr.number }} for {{ item.title }}.",
        );
    fs::write(agents.join("reviewer.md"), reviewer).unwrap();
    let home = tasks::repository();
    let api = FakeGitHub::new("acme", "api");
    let transport = Arc::new(FakeOrganization::new(vec![home.clone(), api.clone()]));
    let mut saved = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    saved.target = Some("acme/api".to_owned());
    seed_stage(&root, &home, &saved);
    let output = root.join("step-outputs");
    let deps = deps_with_env(
        transport.clone(),
        &[("GITHUB_OUTPUT", output.display().to_string())],
        ADMIT_NOW,
    );
    let phase = |stage: &str, phase: &str, deps: &AuthDeps| {
        let result = run_stage(
            &root,
            &["run", "stage", stage, "--item", "7", "--phase", phase],
            deps,
        );
        assert_eq!(
            result.code, 0,
            "{stage} {phase} {} {}",
            result.out, result.err
        );
    };
    phase("coder", "finish", &deps);
    assert_eq!(home.pulls(), Vec::<fact_testkit::github::FakePull>::new());
    assert_eq!(api.pulls().len(), 1);
    let pull = &api.pulls()[0];
    assert!(pull.draft);
    assert!(home.issue_labels(7).contains("fact:stage:reviewer"));
    assert!(home.issue_labels(7).contains("ready-for-review"));
    assert!(
        home.issue_comments(7)
            .iter()
            .any(|comment| comment.body.contains("Ordered review"))
    );
    phase("reviewer", "prepare", &deps);
    phase("reviewer", "agent", &deps);
    let text = fs::read_to_string(output).unwrap();
    assert!(text.contains("target=acme/api"), "{text}");
    assert!(
        text.contains(&format!(
            "Review acme/api PR {} for Add a thing",
            pull.number
        )),
        "{text}"
    );
    let raw = json!({"outcome": "done", "writes": [{"kind": "review", "verdict": "comment", "body": "Reviewed."}]});
    let result = deps_with_env(
        transport,
        &[("FACT_AGENT_OUTPUT", raw.to_string())],
        ADMIT_NOW,
    );
    phase("reviewer", "collect", &result);
    phase("reviewer", "finish", &deps);
    assert_eq!(api.pull_reviews(pull.number).len(), 1);
    assert_eq!(api.pulls().len(), 1);
    assert_eq!(tasks::record_of(&home).unwrap().status, Status::Waiting);
    assert!(
        home.requests()
            .iter()
            .all(|r| !r.contains("/repos/acme/web/pulls"))
    );
    assert!(
        api.requests()
            .iter()
            .all(|r| !r.contains("/repos/acme/api/issues/7"))
    );
}

#[test]
fn a_changed_gate_or_legacy_workflow_stops_finish_before_a_pull_or_transition() {
    for legacy in [false, true] {
        let root = finish_fixture_factory();
        let fake = tasks::repository();
        let record = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
        if legacy {
            tasks::seed(&fake, &record);
        } else {
            seed_stage(&root, &fake, &record);
            let path = root.join(".fact/agents/coder.md");
            let coder = fs::read_to_string(&path).unwrap();
            fs::write(
                &path,
                coder.replace(
                    "trigger: intake",
                    "trigger: intake\napproval:\n  before: { wait-for: command }",
                ),
            )
            .unwrap();
        }
        let deps = deps_with_env(Arc::new(StageTransport::new(fake.clone())), &[], ADMIT_NOW);
        let result = run_stage(
            &root,
            &["run", "stage", "coder", "--item", "7", "--phase", "finish"],
            &deps,
        );
        assert_eq!(result.code, 1, "{}", result.err);
        assert!(
            result.err.contains(if legacy {
                "missing workflow identity"
            } else {
                "workflow mismatch"
            }),
            "{}",
            result.err
        );
        let saved = tasks::record_of(&fake).unwrap();
        assert_eq!(saved.stage, "coder");
        assert_eq!(saved.status, Status::Paused);
        assert_eq!(fake.pulls(), Vec::<fact_testkit::github::FakePull>::new());
        assert!(!fake.issue_labels(7).contains("fact:stage:reviewer"));
    }
}

#[test]
fn an_undeclared_target_stops_before_branch_or_pull_access() {
    let root = finish_fixture_factory();
    let fake = tasks::repository();
    let mut record = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    record.target = Some("acme/api".to_owned());
    seed_stage(&root, &fake, &record);
    let deps = deps_with_env(Arc::new(StageTransport::new(fake.clone())), &[], ADMIT_NOW);
    let result = run_stage(
        &root,
        &["run", "stage", "coder", "--item", "7", "--phase", "finish"],
        &deps,
    );
    assert_eq!(result.code, 1, "{}", result.err);
    assert!(result.err.contains("invalid destination"), "{}", result.err);
    assert_eq!(tasks::record_of(&fake).unwrap().status, Status::Paused);
    assert!(
        fake.requests()
            .iter()
            .all(|r| !r.contains("/pulls") && !r.contains("/git/"))
    );
}

#[test]
fn a_superseded_job_cannot_dispatch_or_collect() {
    let root = temp_factory(&[
        ("_factory.md", basic_factory_md()),
        ("coder.md", default_coder_md()),
    ]);
    let fake = tasks::repository();
    let mut record = tasks::at("coder", Status::Running, Some(RunPhase::Agent));
    record.current_mut().workflow_run = Some("23".to_owned());
    seed_stage(&root, &fake, &record);
    let deps = deps_with_env(
        Arc::new(StageTransport::new(fake.clone())),
        &[("GITHUB_RUN_ID", "22".to_owned())],
        ADMIT_NOW,
    );
    for phase in ["agent", "collect"] {
        let result = run_stage(
            &root,
            &["run", "stage", "coder", "--item", "7", "--phase", phase],
            &deps,
        );
        assert_eq!(result.code, 1, "{}", result.err);
        assert!(result.err.contains("workflow"), "{}", result.err);
        assert!(!root.join(super::RESULT_PATH).exists());
    }
    assert!(fake.requests().iter().all(|r| !r.contains("/pulls")));
}

#[test]
fn a_definition_survives_map_reordering_but_binds_prompts_limits_and_routes() {
    let definition = |factory: &str, coder: &str| {
        let root = temp_factory(&[("_factory.md", factory), ("coder.md", coder)]);
        crate::workflow::for_tests(&root)
    };
    let factory = basic_factory_md();
    let coder = default_coder_md();
    let expected = definition(factory, coder);
    let ordered = coder.replace(
        "    max: 1\n    draft: false",
        "    draft: false\n    max: 1",
    );
    let sorted = factory.replace("version: 1\nname: acme-web", "name: acme-web\nversion: 1");
    assert_eq!(expected, definition(&sorted, &ordered));
    for changed in [
        coder.replace("Implement {{", "Change {{"),
        coder.replace("timeout: 15m", "timeout: 25m"),
        coder.replace("draft: false", "draft: true"),
        coder.replace("wait-for: pr-merged", "wait-for: command"),
    ] {
        assert_ne!(expected, definition(factory, &changed));
    }
    let targets = factory.replace("version: 1", "version: 1\nrepository:\n  repos: [acme/api]");
    assert_ne!(expected, definition(&targets, coder));
}

#[test]
fn a_server_error_after_accepting_a_pull_request_cannot_trigger_a_second_creation() {
    let root = finish_fixture_factory();
    let fake = tasks::repository();
    seed_stage(
        &root,
        &fake,
        &tasks::at("coder", Status::Running, Some(RunPhase::Agent)),
    );
    let deps = deps_with_env(
        Arc::new(LostReply(StageTransport::new(fake.clone()))),
        &[],
        ADMIT_NOW,
    );
    for _ in 0..2 {
        let result = run_stage(
            &root,
            &["run", "stage", "coder", "--item", "7", "--phase", "finish"],
            &deps,
        );
        assert_eq!(result.code, 0, "{}", result.err);
    }
    let record = tasks::record_of(&fake).unwrap();
    assert_eq!(record.status, Status::Failed);
    assert_eq!(record.stage, "coder");
    assert_eq!(fake.pulls().len(), 1);
    assert_eq!(
        fake.requests()
            .iter()
            .filter(|s| s.as_str() == "POST /repos/acme/web/pulls")
            .count(),
        1
    );
}

#[test]
fn a_requested_replacement_finishes_from_the_receipts_without_an_agent_artifact() {
    use fact_run::finish::{Checkpoint, FinishAttempt};
    let root = finish_fixture_factory();
    fs::remove_dir_all(root.join(".fact/result")).unwrap();
    let fake = tasks::repository();
    let mut record = tasks::at("coder", Status::Running, Some(RunPhase::HooksAfter));
    record.current_mut().outcome = Some("done".to_owned());
    record.record_charge(ADMIT_NOW - 10, 7.0);
    let mut saved = FinishAttempt::start(&record, "123".to_owned());
    saved.point = Checkpoint::NextHook(1);
    saved.requested_at = Some(ADMIT_NOW - 1);
    record.finish = Some(saved);
    seed_stage(&root, &fake, &record);
    for (run, code) in [("123", 1), ("124", 0), ("124", 0)] {
        let deps = deps_with_env(
            Arc::new(StageTransport::new(fake.clone())),
            &[("GITHUB_RUN_ID", run.to_owned())],
            ADMIT_NOW,
        );
        let result = run_stage(
            &root,
            &["run", "stage", "coder", "--item", "7", "--phase", "finish"],
            &deps,
        );
        assert_eq!(result.code, code, "{} {}", result.out, result.err);
    }
    let done = tasks::record_of(&fake).unwrap();
    assert_eq!(done.stage, "reviewer");
    assert!(done.finish.is_none());
    assert_eq!(done.stages["coder"].charges.len(), 1);
    assert_eq!(fake.pulls(), Vec::<fact_testkit::github::FakePull>::new());
}
