//! Shared setup for the command tests: no real credentials, a fixed clock, and a transport that
//! the test supplies.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use millwright_adapters::auth::{
    BrowserOpener, DEFAULT_GITHUB_WEB_URL, EnvLookup, GhCli, TokenStore, TokenStoreError,
};
use millwright_adapters::github::DEFAULT_GITHUB_API_URL;
use millwright_adapters::http::{HttpTransport, ZeroJitter};
use millwright_adapters::secret::SecretString;
use millwright_testkit::SyncClock;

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

pub(crate) fn fake_token() -> String {
    format!("{}{}", "ghp_", "FAKE0000000000000000000000000000000")
}

pub(crate) fn cassette_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../millwright-testkit/tests/cassettes")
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
        .join("mw-fixtures")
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
        gh: Arc::new(NoGh),
        browser: Arc::new(NoBrowser),
        transport,
        clock: clock.clone(),
        sleeper: clock,
        jitter: Arc::new(ZeroJitter),
        api_base_url: DEFAULT_GITHUB_API_URL.to_owned(),
        web_base_url: DEFAULT_GITHUB_WEB_URL.to_owned(),
    }
}
