//! Shared setup for the command tests: no real credentials, a fixed clock, and a transport that
//! the test supplies.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use fact_adapters::auth::{
    BrowserOpener, DEFAULT_GITHUB_WEB_URL, EnvLookup, GhCli, TokenStore, TokenStoreError,
};
use fact_adapters::github::DEFAULT_GITHUB_API_URL;
use fact_adapters::http::{HttpTransport, ZeroJitter};
use fact_adapters::secret::SecretString;
use fact_testkit::SyncClock;

use crate::auth::AuthDeps;

#[derive(Debug, Default)]
pub(crate) struct Env(pub(crate) BTreeMap<String, String>);

impl EnvLookup for Env {
    fn var(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

#[derive(Debug)]
pub(crate) struct EmptyStore;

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
pub(crate) struct NoGh;

impl GhCli for NoGh {
    fn auth_token(&self) -> Result<Option<SecretString>, String> {
        Ok(None)
    }
}

#[derive(Debug)]
pub(crate) struct NoBrowser;

impl BrowserOpener for NoBrowser {
    fn open(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// GitHub and Claude Managed Agents behind one transport.
#[derive(Debug)]
pub(crate) struct WithManaged {
    pub(crate) github: fact_testkit::github::FakeGitHub,
    pub(crate) managed: fact_testkit::managed::FakeManagedAgents,
}

impl HttpTransport for WithManaged {
    fn send(
        &self,
        request: fact_adapters::http::HttpRequest,
    ) -> fact_adapters::http::BoxFuture<
        '_,
        Result<fact_adapters::http::HttpResponse, fact_adapters::http::TransportError>,
    > {
        if fact_testkit::managed::FakeManagedAgents::serves(&request.url) {
            self.managed.send(request)
        } else {
            self.github.send(request)
        }
    }
}

pub(crate) fn fake_token() -> String {
    format!("{}{}", "ghp_", "FAKE0000000000000000000000000000000")
}

/// An unsigned JWT that is valid until the year 2033. Built at run time so that no
/// token-shaped literal sits in the source.
pub(crate) fn fake_cursor_access_token() -> String {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    let payload = URL_SAFE_NO_PAD.encode(br#"{"exp":2000000000}"#);
    format!("{header}.{payload}.")
}

pub(crate) fn cassette_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../fact-testkit/tests/cassettes")
        .join(format!("{name}.json"))
}

/// A private copy of a fixture factory, so that a test that applies workflow files writes into
/// a directory of its own and not into the repository.
pub(crate) fn factory_path(name: &str) -> String {
    static COPIES: AtomicUsize = AtomicUsize::new(0);
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/plan")
        .join(name);
    let target = std::env::temp_dir()
        .join("fact-fixtures")
        .join(format!(
            "{}-{}",
            std::process::id(),
            COPIES.fetch_add(1, Ordering::Relaxed)
        ))
        .join(name);
    copy_directory(&source, &target);
    target.display().to_string()
}

fn copy_directory(source: &Path, target: &Path) {
    std::fs::create_dir_all(target).expect("create the fixture copy");
    for entry in std::fs::read_dir(source).expect("read the fixture") {
        let entry = entry.expect("read a fixture entry");
        let to = target.join(entry.file_name());
        if entry.path().is_dir() {
            copy_directory(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).expect("copy a fixture file");
        }
    }
}

pub(crate) fn deps(token: bool, transport: Option<Arc<dyn HttpTransport>>) -> AuthDeps {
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
        cursor_store: Arc::new(fact_adapters::cursor::auth::MemoryCredentialStore::default()),
        gh: Arc::new(NoGh),
        browser: Arc::new(NoBrowser),
        transport,
        clock: clock.clone(),
        sleeper: clock,
        jitter: Arc::new(ZeroJitter),
        api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
        web_base_url: DEFAULT_GITHUB_WEB_URL.to_owned(),
        cursor_api_base_url: fact_adapters::cursor::auth::DEFAULT_CURSOR_API_URL.to_owned(),
        cursor_web_base_url: fact_adapters::cursor::auth::DEFAULT_CURSOR_WEB_URL.to_owned(),
    }
}

/// A repository with tasks in it, as the commands that act on tasks find it.
pub(crate) mod tasks {
    use fact_run::comment::{View, render};
    use fact_run::phase::Phase;
    use fact_run::{Status, TaskRecord};
    use fact_testkit::github::FakeGitHub;

    /// The login that the factory's writes carry in these tests.
    pub(crate) const BOT: &str = "fact[bot]";

    /// `acme/web` with issue 7 and four people: `alice` writes, `mia` maintains, `rae` reads.
    pub(crate) fn repository() -> FakeGitHub {
        let fake = FakeGitHub::new("acme", "web");
        fake.set_factory_login(BOT);
        fake.put_issue(7, "Add a thing");
        for (login, role) in [("alice", "write"), ("mia", "maintain"), ("rae", "read")] {
            fake.put_role(login, role);
        }
        fake.put_team_member("acme", "web-maintainers", "alice");
        fake
    }

    /// A record of task 7 at `stage`.
    pub(crate) fn at(stage: &str, status: Status, phase: Option<Phase>) -> TaskRecord {
        let mut record = TaskRecord::new("acme-web", "acme/web#7", stage);
        record.status = status;
        record.phase = phase;
        record
    }

    /// Gives task 7 the record and the labels that show it.
    pub(crate) fn seed(fake: &FakeGitHub, record: &TaskRecord) {
        seed_task(fake, 7, record);
    }

    /// Gives task `number` the record and the labels that show it.
    pub(crate) fn seed_task(fake: &FakeGitHub, number: u64, record: &TaskRecord) {
        let body = render(
            record,
            &View {
                rows: &[],
                description: "",
                intent: "",
            },
        );
        fake.put_comment(number, BOT, "MEMBER", &body);
        if record.status == Status::Queued {
            fake.label_issue(number, "fact:stage:queued");
            return;
        }
        fake.label_issue(number, &format!("fact:stage:{}", record.stage));
        fake.label_issue(number, &format!("fact:{}", record.status));
    }

    /// The comments the factory wrote on task 7 that are not the record.
    pub(crate) fn plain_replies(fake: &FakeGitHub) -> Vec<String> {
        plain_replies_on(fake, 7)
    }

    /// The comments the factory wrote on task `number` that are not the record.
    pub(crate) fn plain_replies_on(fake: &FakeGitHub, number: u64) -> Vec<String> {
        fake.issue_comments(number)
            .into_iter()
            .filter(|c| c.author == BOT && !c.body.contains("fact:state"))
            .map(|c| c.body)
            .collect()
    }

    /// The record that the factory last wrote on task 7.
    pub(crate) fn record_of(fake: &FakeGitHub) -> Option<TaskRecord> {
        record_on(fake, 7)
    }

    /// The record that the factory last wrote on task `number`.
    pub(crate) fn record_on(fake: &FakeGitHub, number: u64) -> Option<TaskRecord> {
        let text = fake
            .issue_comments(number)
            .into_iter()
            .rev()
            .find(|c| c.author == BOT && c.body.contains("fact:state"))?
            .body;
        fact_run::comment::parse(&text).expect("parses")
    }
}
