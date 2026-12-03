//! The org policy in `mw validate` (layer 8): where the policy file is, how it is read, and the
//! one cached fetch (`docs/specs/0008-guardrails.md`). Parsing and evaluation are pure and live
//! in `millwright_config::policy`. This module is the edge: files, the cache, and the clock.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use millwright_adapters::actions;
use millwright_adapters::auth::resolve_github_token;
use millwright_adapters::github::GitHubClient;
use millwright_adapters::http::block_on;
use millwright_config::SourceFile;
use millwright_config::lock::PolicyLock;
use millwright_config::policy::{self, Context, Date, Facts, RepoName, Version};
use millwright_diag::{Diagnostic, Severity, codes};
use serde::Serialize;

use crate::auth::AuthDeps;
use crate::cli::GlobalArgs;
use crate::lockfile;

const DEFAULT_PATH: &str = "millwright/policy.md";
const DEFAULT_REPO: &str = ".github";

/// A policy file in a repository on the code host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Remote {
    repo: RepoName,
    path: String,
    reference: Option<String>,
}

impl Remote {
    /// The owner's default policy: `<owner>/.github//millwright/policy.md`.
    fn default_for(home: &RepoName) -> Option<Self> {
        Some(Self {
            repo: RepoName::parse(&format!("{}/{DEFAULT_REPO}", home.owner()))?,
            path: DEFAULT_PATH.to_owned(),
            reference: None,
        })
    }

    /// Reads `owner/name//path[@ref]`. `None` when the repository part is not `owner/name`.
    fn parse(text: &str) -> Option<Self> {
        let (repo, rest) = text.split_once("//")?;
        let (path, reference) = match rest.split_once('@') {
            Some((path, reference)) => (path, Some(reference.to_owned())),
            None => (rest, None),
        };
        if path.is_empty() || reference.as_deref() == Some("") {
            return None;
        }
        Some(Self {
            repo: RepoName::parse(repo)?,
            path: path.to_owned(),
            reference,
        })
    }

    fn key(&self) -> String {
        let reference = self
            .reference
            .as_deref()
            .map_or_else(String::new, |r| format!("@{r}"));
        format!("{}//{}{reference}", self.repo, self.path)
    }

    /// The path that findings show for the file.
    fn label(&self) -> String {
        format!("{}/{}", self.repo, self.path)
    }
}

/// What a person asked for, and what mw falls back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Request {
    /// `--ignore-policy`.
    Ignore,
    /// No `--policy`, and the repository that holds the factory is not known.
    Nothing,
    /// `--policy FILE`.
    File(PathBuf),
    /// The owner's default file. Absent or unreachable means no policy applies.
    Default(Remote),
    /// `--policy owner/name//path[@ref]`. It must be readable.
    Named(Remote),
    /// A `--policy` value that names no file and no repository path.
    Malformed(String),
}

impl Request {
    pub(crate) fn new(
        policy: Option<&str>,
        ignore: bool,
        home: Option<&RepoName>,
        base: &Path,
    ) -> Self {
        if ignore {
            return Self::Ignore;
        }
        match policy {
            Some(text) if text.contains("//") => {
                Remote::parse(text).map_or_else(|| Self::Malformed(text.to_owned()), Self::Named)
            }
            Some(text) if base == Path::new(".") => Self::File(PathBuf::from(text)),
            Some(text) => Self::File(base.join(text)),
            None => home
                .and_then(Remote::default_for)
                .map_or(Self::Nothing, Self::Default),
        }
    }

    pub(crate) fn lock_source(&self, policy_arg: Option<&str>) -> Option<String> {
        match self {
            Self::Default(remote) | Self::Named(remote) => Some(remote.key()),
            Self::File(path) => {
                Some(policy_arg.map_or_else(|| path.display().to_string(), str::to_owned))
            }
            Self::Ignore | Self::Nothing | Self::Malformed(_) => None,
        }
    }
}

/// What the code host said about one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fetched {
    Found { text: String, commit: String },
    Missing,
    Failed(String),
    Unsupported,
}

/// Whether the repository itself is readable when a contents request returns `404`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepoAccess {
    Readable,
    Unavailable,
}

/// Reads one file from a repository on the code host.
pub(crate) trait CodeHost {
    fn fetch(&self, remote: &Remote) -> Fetched;
    fn check_repo_access(&self, _remote: &Remote) -> Result<RepoAccess, String> {
        Ok(RepoAccess::Readable)
    }
}

/// Reads policy files from GitHub through [`GitHubClient`].
pub(crate) struct GitHubCodeHost<'a>(pub(crate) &'a GitHubClient);

impl CodeHost for GitHubCodeHost<'_> {
    fn fetch(&self, remote: &Remote) -> Fetched {
        let result = block_on(self.0.read_file_with_commit(
            remote.repo.owner(),
            remote.repo.name(),
            &remote.path,
            remote.reference.as_deref(),
        ));
        match result {
            Ok(Ok(Some(file))) => Fetched::Found {
                text: file.text,
                commit: file.commit,
            },
            Ok(Ok(None)) => Fetched::Missing,
            Ok(Err(error)) => Fetched::Failed(error.to_string()),
            Err(error) => Fetched::Failed(error.to_string()),
        }
    }

    fn check_repo_access(&self, remote: &Remote) -> Result<RepoAccess, String> {
        match block_on(self.0.repository(remote.repo.owner(), remote.repo.name())) {
            Ok(Ok(_)) => Ok(RepoAccess::Readable),
            Ok(Err(error)) if error.status() == Some(404) => Ok(RepoAccess::Unavailable),
            Ok(Err(error)) => Err(error.to_string()),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// The host of this build: it has no client, so a remote policy comes only from the cache.
#[derive(Debug)]
pub(crate) struct NoClient;

impl CodeHost for NoClient {
    fn fetch(&self, _: &Remote) -> Fetched {
        Fetched::Unsupported
    }
}

/// A policy file that mw read before, with the commit it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cached {
    pub(crate) text: String,
    pub(crate) commit: String,
}

pub(crate) trait Cache {
    fn read(&self, remote: &Remote) -> Option<Cached>;
    fn write(&self, remote: &Remote, cached: &Cached);
    fn remove(&self, remote: &Remote);
}

/// The cache on disk: one directory for each remote file. A cache that cannot be written is a
/// missing cache, never an error.
#[derive(Debug)]
pub(crate) struct DiskCache {
    root: PathBuf,
}

impl DiskCache {
    /// `MW_CACHE_DIR`, else `$XDG_CACHE_HOME/mw`, else `$HOME/.cache/mw`. `None` with none of them.
    pub(crate) fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let root = get("MW_CACHE_DIR")
            .map(PathBuf::from)
            .or_else(|| get("XDG_CACHE_HOME").map(|dir| Path::new(&dir).join("mw")))
            .or_else(|| get("HOME").map(|dir| Path::new(&dir).join(".cache").join("mw")))?;
        Some(Self {
            root: root.join("policy"),
        })
    }

    fn entry(&self, remote: &Remote) -> PathBuf {
        let slug: String = remote
            .key()
            .bytes()
            .map(|byte| {
                if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-') {
                    char::from(byte).to_string()
                } else {
                    format!("_{byte:02x}")
                }
            })
            .collect();
        self.root.join(slug)
    }
}

impl Cache for DiskCache {
    fn read(&self, remote: &Remote) -> Option<Cached> {
        let entry = self.entry(remote);
        let text = fs::read_to_string(entry.join("policy.md")).ok()?;
        let commit = fs::read_to_string(entry.join("commit")).ok()?;
        Some(Cached {
            text,
            commit: commit.trim().to_owned(),
        })
    }

    fn write(&self, remote: &Remote, cached: &Cached) {
        let entry = self.entry(remote);
        if fs::create_dir_all(&entry).is_ok() {
            fs::write(entry.join("policy.md"), &cached.text).ok();
            fs::write(entry.join("commit"), &cached.commit).ok();
        }
    }

    fn remove(&self, remote: &Remote) {
        fs::remove_dir_all(self.entry(remote)).ok();
    }
}

/// How a policy file was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Status {
    Ignored,
    None,
    Applied,
    NotCovered,
    Unreadable,
    Invalid,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct WaiverSummary {
    pub(crate) rule: String,
    pub(crate) repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent: Option<String>,
    pub(crate) reason: String,
    pub(crate) expires: String,
}

/// The `policy` object of the JSON report.
#[derive(Debug, Serialize)]
pub(crate) struct Summary {
    pub(crate) status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) commit: Option<String>,
    pub(crate) waivers: Vec<WaiverSummary>,
}

impl Summary {
    pub(crate) fn of(status: Status) -> Self {
        Self {
            status,
            name: None,
            source: None,
            commit: None,
            waivers: Vec::new(),
        }
    }
}

/// The findings of layer 8 and the summary of how the policy was found.
#[derive(Debug)]
pub(crate) struct Outcome {
    pub(crate) findings: Vec<Diagnostic>,
    pub(crate) summary: Summary,
    pub(crate) digest: Option<String>,
    pub(crate) lock_source: Option<String>,
    pub(crate) unreachable_remote: bool,
}

impl Outcome {
    pub(crate) fn has_errors(&self) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.severity() == Severity::Error)
    }

    /// The `[policy]` table to write to `millwright.lock`, preserving `previous` when remote
    /// policy lookup could not reach the code host (`--skip-remote`, offline without cache, etc.).
    pub(crate) fn effective_policy_lock(
        &self,
        previous: Option<&PolicyLock>,
    ) -> Option<PolicyLock> {
        let lock = match self.summary.status {
            Status::Ignored => Some(PolicyLock {
                source: self
                    .lock_source
                    .clone()
                    .or_else(|| previous.and_then(|policy| policy.source.clone())),
                commit: None,
                digest: None,
                ignored: true,
            }),
            Status::Applied => Some(PolicyLock {
                source: self.lock_source.clone(),
                commit: self.summary.commit.clone(),
                digest: self.digest.clone(),
                ignored: false,
            }),
            Status::NotCovered => None,
            Status::Unreadable | Status::Invalid | Status::Skipped => previous.cloned(),
            Status::None => self.unreachable_remote.then(|| previous.cloned()).flatten(),
        };
        lock.filter(|policy| !policy.is_empty())
    }
}

/// Where the policy text came from.
struct Found {
    file: SourceFile,
    owner: Option<String>,
    commit: Option<String>,
}

enum Loaded {
    Nothing { unreachable_remote: bool },
    Policy(Found),
    Unreadable { summary: String, help: String },
}

/// What the run knows besides the factory.
pub(crate) struct World<'a> {
    pub(crate) offline: bool,
    pub(crate) home: Option<&'a RepoName>,
    pub(crate) today: Date,
    pub(crate) mw: &'a Version,
    pub(crate) lock_mw: Option<&'a Version>,
    pub(crate) locked_policy_source: Option<&'a str>,
    pub(crate) host: &'a dyn CodeHost,
    pub(crate) cache: Option<&'a dyn Cache>,
}

/// Layer 8: finds the policy, reads it, and evaluates it against the factory.
pub(crate) fn check(request: &Request, facts: &Facts, world: &World<'_>) -> Outcome {
    let found = match load(request, world) {
        Loaded::Nothing { unreachable_remote } => {
            return Outcome {
                unreachable_remote,
                ..nothing(Status::None)
            };
        }
        Loaded::Unreadable { summary, help } => {
            let finding = Diagnostic::new(&codes::MW0502, summary)
                .with_severity(Severity::Warning)
                .help(help);
            return Outcome {
                findings: vec![finding],
                summary: Summary::of(Status::Unreadable),
                digest: None,
                lock_source: request.lock_source(None),
                unreachable_remote: false,
            };
        }
        Loaded::Policy(found) => found,
    };
    let digest = Some(actions::text_digest(&found.file.text));
    let lock_source = request
        .lock_source(None)
        .or_else(|| Some(found.file.path.clone()));
    let policy = match policy::parse(&found.file, found.owner.as_deref()) {
        Ok(policy) => policy,
        Err(findings) => {
            let mut summary = Summary::of(Status::Invalid);
            summary.source = Some(found.file.path);
            summary.commit = found.commit;
            return Outcome {
                findings,
                summary,
                digest,
                lock_source,
                unreachable_remote: false,
            };
        }
    };
    let context = Context {
        home: world.home,
        targets: &[],
        today: world.today,
        mw: world.mw,
        lock: world.lock_mw,
    };
    let evaluation = policy::evaluate(&policy, facts, &context);
    let summary = Summary {
        status: if evaluation.covered {
            Status::Applied
        } else {
            Status::NotCovered
        },
        name: Some(policy.name.clone()),
        source: Some(found.file.path),
        commit: found.commit,
        waivers: evaluation
            .waivers
            .iter()
            .map(|waiver| WaiverSummary {
                rule: waiver.rule.clone(),
                repo: waiver.repo.to_string(),
                agent: waiver.agent.clone(),
                reason: waiver.reason.clone(),
                expires: waiver.expires.to_string(),
            })
            .collect(),
    };
    Outcome {
        findings: evaluation.findings,
        summary,
        digest,
        lock_source,
        unreachable_remote: false,
    }
}

pub(crate) fn nothing(status: Status) -> Outcome {
    Outcome {
        findings: Vec::new(),
        summary: Summary::of(status),
        digest: None,
        lock_source: None,
        unreachable_remote: false,
    }
}

/// Evaluates layer 8 for a validated factory directory using `deps` and an optional GitHub client.
/// Also returns the `[policy]` table currently recorded in `millwright.lock`, if any.
pub(crate) fn evaluate_factory(
    dir: &Path,
    facts: &Facts,
    policy_arg: Option<&str>,
    ignore_policy: bool,
    global: &GlobalArgs,
    deps: &AuthDeps,
    client: Option<&GitHubClient>,
) -> (Outcome, Option<PolicyLock>) {
    let base = global
        .directory
        .clone()
        .unwrap_or_else(|| PathBuf::from("."));
    let home = home_repo(dir, global.repo.as_deref());
    let disk_lock = match lockfile::read(dir) {
        Ok(lockfile::OnDisk::Found { lock, .. }) => Some(lock),
        _ => None,
    };
    let previous_policy = disk_lock.as_ref().and_then(|lock| lock.policy.clone());
    if ignore_policy {
        let mut outcome = nothing(Status::Ignored);
        outcome.lock_source =
            Request::new(policy_arg, false, home.as_ref(), &base).lock_source(policy_arg);
        return (outcome, previous_policy);
    }
    let request = Request::new(policy_arg, false, home.as_ref(), &base);
    let cache = DiskCache::from_env(|name| deps.env.var(name));
    let mw = Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0));
    let lock_mw = disk_lock
        .as_ref()
        .and_then(|lock| Version::parse(&lock.mw_version).ok());
    let gh_host;
    let host: &dyn CodeHost = match client {
        Some(client) if !global.offline => {
            gh_host = GitHubCodeHost(client);
            &gh_host
        }
        _ => &NoClient,
    };
    let world = World {
        offline: global.offline,
        home: home.as_ref(),
        today: date_of(deps.clock.now()),
        mw: &mw,
        lock_mw: lock_mw.as_ref(),
        locked_policy_source: previous_policy.as_ref().and_then(|p| p.source.as_deref()),
        host,
        cache: cache.as_ref().map(|cache| cache as &dyn Cache),
    };
    let mut outcome = check(&request, facts, &world);
    if outcome.lock_source.is_some() {
        outcome.lock_source = request.lock_source(policy_arg).or(outcome.lock_source);
    }
    (outcome, previous_policy)
}

/// Build an optional [`GitHubClient`] for read-only org policy checks when credentials exist and
/// `--offline` is not set. Missing credentials yield `None` quietly.
pub(crate) fn optional_client(global: &GlobalArgs, deps: &AuthDeps) -> Option<GitHubClient> {
    if global.offline {
        return None;
    }
    let resolved =
        resolve_github_token(deps.env.as_ref(), deps.store.as_ref(), deps.gh.as_ref()).ok()?;
    let transport = deps.http_transport().ok()?;
    Some(
        GitHubClient::with_transport(resolved.token, transport)
            .with_api_base_url(deps.api_base_url.clone())
            .with_clock(std::sync::Arc::clone(&deps.clock))
            .with_sleeper(std::sync::Arc::clone(&deps.sleeper))
            .with_jitter(std::sync::Arc::clone(&deps.jitter)),
    )
}

fn load(request: &Request, world: &World<'_>) -> Loaded {
    match request {
        Request::Ignore | Request::Nothing => Loaded::Nothing {
            unreachable_remote: false,
        },
        Request::Malformed(text) => Loaded::Unreadable {
            summary: format!("cannot read the policy `{text}`"),
            help: "write `owner/name//path` for a file in a repository, with an optional `@ref`, or a path to a local file".to_owned(),
        },
        Request::File(path) => read_file(path),
        Request::Default(remote) => load_remote(remote, false, world),
        Request::Named(remote) => load_remote(remote, true, world),
    }
}

fn read_file(path: &Path) -> Loaded {
    match fs::read_to_string(path) {
        Ok(text) => Loaded::Policy(Found {
            file: SourceFile {
                path: path.display().to_string(),
                text,
            },
            owner: None,
            commit: None,
        }),
        Err(error) => Loaded::Unreadable {
            summary: format!("{}: {}", file_problem(error.kind()), path.display()),
            help: "check the path that you gave to --policy, or write `owner/name//path` for a file in a repository"
                .to_owned(),
        },
    }
}

fn file_problem(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotFound => "policy file not found",
        io::ErrorKind::PermissionDenied => "policy file is not readable (permission denied)",
        io::ErrorKind::IsADirectory => "policy path is a directory, not a file",
        _ => "policy file cannot be read",
    }
}

fn load_remote(remote: &Remote, named: bool, world: &World<'_>) -> Loaded {
    let cached = world.cache.and_then(|cache| cache.read(remote));
    if world.offline {
        return from_cache(remote, cached, "mw is offline");
    }
    match world.host.fetch(remote) {
        Fetched::Found { text, commit } => {
            let fresh = Cached { text, commit };
            if let Some(cache) = world.cache {
                cache.write(remote, &fresh);
            }
            policy_of(remote, fresh)
        }
        Fetched::Missing => resolve_missing(remote, named, cached, world),
        Fetched::Failed(reason) => from_cache(remote, cached, &reason),
        Fetched::Unsupported if !named && cached.is_none() => Loaded::Nothing {
            unreachable_remote: true,
        },
        Fetched::Unsupported => from_cache(
            remote,
            cached,
            "this mw cannot reach the code host to read it",
        ),
    }
}

fn resolve_missing(
    remote: &Remote,
    named: bool,
    cached: Option<Cached>,
    world: &World<'_>,
) -> Loaded {
    let locked_here = world.locked_policy_source == Some(remote.key().as_str());
    if !named && cached.is_none() && !locked_here {
        return Loaded::Nothing {
            unreachable_remote: false,
        };
    }
    match world.host.check_repo_access(remote) {
        Ok(RepoAccess::Readable) => {
            if let Some(cache) = world.cache {
                cache.remove(remote);
            }
            if named {
                Loaded::Unreadable {
                    summary: format!("there is no policy file at `{}`", remote.key()),
                    help: "check the repository, the path, and the ref".to_owned(),
                }
            } else {
                Loaded::Nothing {
                    unreachable_remote: false,
                }
            }
        }
        Ok(RepoAccess::Unavailable) => {
            if cached.is_some() {
                return from_cache(
                    remote,
                    cached,
                    "repository was not found or is inaccessible",
                );
            }
            Loaded::Unreadable {
                summary: format!(
                    "cannot read the policy `{}`: repository `{}` was not found or is inaccessible",
                    remote.key(),
                    remote.repo
                ),
                help: "check access to that repository, run `mw validate` online with access to cache it, or pass `--offline` / `--policy FILE`"
                    .to_owned(),
            }
        }
        Err(reason) => from_cache(remote, cached, &reason),
    }
}

fn from_cache(remote: &Remote, cached: Option<Cached>, why: &str) -> Loaded {
    match cached {
        Some(cached) => policy_of(remote, cached),
        None => Loaded::Unreadable {
            summary: format!("cannot read the policy `{}`: {why}", remote.key()),
            help: "run `mw validate` online once to cache it, or pass --policy FILE, or --ignore-policy (the required check still applies)".to_owned(),
        },
    }
}

fn policy_of(remote: &Remote, cached: Cached) -> Loaded {
    Loaded::Policy(Found {
        file: SourceFile {
            path: remote.label(),
            text: cached.text,
        },
        owner: Some(remote.repo.owner().to_owned()),
        commit: Some(cached.commit),
    })
}

/// Today, in UTC.
pub(crate) fn today() -> Date {
    date_of(SystemTime::now())
}

/// The UTC calendar date of `time`.
pub(crate) fn date_of(time: SystemTime) -> Date {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    Date::from_unix_seconds(seconds)
}

/// The repository that holds the factory: `--repo owner/name`, else the `origin` remote of the
/// git checkout that holds `from`. `None` when neither names a GitHub repository.
pub(crate) fn home_repo(from: &Path, over: Option<&str>) -> Option<RepoName> {
    if let Some(name) = over.and_then(RepoName::parse) {
        return Some(name);
    }
    let checkout = from.ancestors().find(|dir| dir.join(".git").exists())?;
    origin_url(&git_config(checkout)?).and_then(|url| repo_of_url(&url))
}

fn git_config(dir: &Path) -> Option<String> {
    let dot_git = dir.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let pointer = fs::read_to_string(&dot_git).ok()?;
        let target = pointer.trim().strip_prefix("gitdir:")?.trim();
        let git_dir = dir.join(target);
        match fs::read_to_string(git_dir.join("commondir")) {
            Ok(common) => git_dir.join(common.trim()),
            Err(_) => git_dir,
        }
    };
    fs::read_to_string(git_dir.join("config")).ok()
}

fn origin_url(config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            in_origin = line.replace(' ', "") == "[remote\"origin\"]";
            continue;
        }
        let url = line.strip_prefix("url").map(str::trim_start);
        if let Some(value) = url
            .and_then(|rest| rest.strip_prefix('='))
            .filter(|_| in_origin)
        {
            return Some(value.trim().to_owned());
        }
    }
    None
}

fn repo_of_url(url: &str) -> Option<RepoName> {
    let rest = url
        .split_once("github.com")
        .map(|(_, rest)| rest.trim_start_matches([':', '/']))?;
    let rest = rest.trim_end_matches('/');
    RepoName::parse(rest.strip_suffix(".git").unwrap_or(rest))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;

    fn repo(text: &str) -> RepoName {
        RepoName::parse(text).expect("a repository name")
    }

    #[test]
    fn the_default_policy_is_in_the_dot_github_repository_of_the_owner() {
        let request = Request::new(None, false, Some(&repo("acme/web")), Path::new("."));
        let Request::Default(remote) = request else {
            panic!("expected the default policy");
        };
        assert_eq!(remote.key(), "acme/.github//millwright/policy.md");
    }

    #[test]
    fn policy_values_are_a_file_or_a_repository_path() {
        let base = Path::new("/work");
        assert_eq!(
            Request::new(Some("p.md"), false, None, base),
            Request::File(PathBuf::from("/work/p.md"))
        );
        assert_eq!(
            Request::new(Some("p.md"), false, None, Path::new(".")),
            Request::File(PathBuf::from("p.md"))
        );
        let named = Request::new(Some("acme/sec//rules/p.md@v2"), false, None, base);
        let Request::Named(remote) = named else {
            panic!("expected a named remote");
        };
        assert_eq!(remote.key(), "acme/sec//rules/p.md@v2");
        assert_eq!(remote.label(), "acme/sec/rules/p.md");
        assert!(matches!(
            Request::new(Some("sec//p.md"), false, None, base),
            Request::Malformed(_)
        ));
        assert!(matches!(
            Request::new(Some("acme/sec//"), false, None, base),
            Request::Malformed(_)
        ));
        assert_eq!(
            Request::new(Some("p.md"), true, None, base),
            Request::Ignore
        );
        assert_eq!(Request::new(None, false, None, base), Request::Nothing);
    }

    #[test]
    fn git_remotes_name_the_home_repository() {
        for url in [
            "https://github.com/acme/web.git",
            "https://github.com/acme/web",
            "git@github.com:acme/web.git",
            "ssh://git@github.com/acme/web.git",
            "https://x-access-token:ghs_FAKE@github.com/acme/web/",
        ] {
            assert_eq!(repo_of_url(url), Some(repo("acme/web")), "{url}");
        }
        assert_eq!(repo_of_url("https://gitlab.com/acme/web.git"), None);
        assert_eq!(repo_of_url("https://github.com/acme"), None);
    }

    #[test]
    fn the_origin_remote_is_read_from_the_git_config() {
        let config = "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = https://github.com/other/web.git\n[remote \"origin\"]\n\turl = git@github.com:acme/web.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n";
        assert_eq!(
            origin_url(config).as_deref(),
            Some("git@github.com:acme/web.git")
        );
        assert_eq!(origin_url("[core]\n"), None);
    }

    #[test]
    fn the_nearest_checkout_decides_even_when_it_has_no_remote() {
        let root = std::env::temp_dir().join(format!("mw-home-repo-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let inner = root.join("inner");
        fs::create_dir_all(root.join(".git")).expect("outer checkout");
        fs::create_dir_all(inner.join(".git")).expect("inner checkout");
        fs::write(
            root.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:acme/outer.git\n",
        )
        .expect("outer config");
        assert_eq!(home_repo(&root, None), Some(repo("acme/outer")));
        assert_eq!(home_repo(&inner, None), None);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_repo_flag_wins_over_git() {
        assert_eq!(
            home_repo(Path::new("/nowhere"), Some("acme/api")),
            Some(repo("acme/api"))
        );
        assert_eq!(home_repo(Path::new("/nowhere"), Some("api")), None);
    }

    #[test]
    fn cache_directories_come_from_the_environment_in_order() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        let root = |cache: Option<DiskCache>| cache.map(|cache| cache.root);
        assert_eq!(
            root(DiskCache::from_env(env(&[
                ("MW_CACHE_DIR", "/c"),
                ("HOME", "/h")
            ]))),
            Some(PathBuf::from("/c/policy"))
        );
        assert_eq!(
            root(DiskCache::from_env(env(&[
                ("XDG_CACHE_HOME", "/x"),
                ("HOME", "/h")
            ]))),
            Some(PathBuf::from("/x/mw/policy"))
        );
        assert_eq!(
            root(DiskCache::from_env(env(&[("HOME", "/h")]))),
            Some(PathBuf::from("/h/.cache/mw/policy"))
        );
        assert_eq!(root(DiskCache::from_env(env(&[]))), None);
    }

    #[test]
    fn the_disk_cache_reads_back_writes_and_forgets() {
        let root = std::env::temp_dir().join(format!("mw-policy-cache-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let cache = DiskCache { root: root.clone() };
        let remote = Remote::parse("acme/.github//millwright/policy.md").expect("remote");
        assert_eq!(cache.read(&remote), None);
        let cached = Cached {
            text: "---\nversion: 1\n---\n".to_owned(),
            commit: "3f2a91c".to_owned(),
        };
        cache.write(&remote, &cached);
        assert_eq!(cache.read(&remote), Some(cached));
        cache.remove(&remote);
        assert_eq!(cache.read(&remote), None);
        fs::remove_dir_all(&root).ok();
    }

    #[derive(Default)]
    struct Memory(RefCell<BTreeMap<String, Cached>>);

    impl Cache for Memory {
        fn read(&self, remote: &Remote) -> Option<Cached> {
            self.0.borrow().get(&remote.key()).cloned()
        }
        fn write(&self, remote: &Remote, cached: &Cached) {
            self.0.borrow_mut().insert(remote.key(), cached.clone());
        }
        fn remove(&self, remote: &Remote) {
            self.0.borrow_mut().remove(&remote.key());
        }
    }

    struct Host {
        fetched: Fetched,
        access: Result<RepoAccess, String>,
    }

    impl Host {
        fn returning(fetched: Fetched) -> Self {
            Self {
                fetched,
                access: Ok(RepoAccess::Readable),
            }
        }
    }

    impl CodeHost for Host {
        fn fetch(&self, _: &Remote) -> Fetched {
            self.fetched.clone()
        }

        fn check_repo_access(&self, _: &Remote) -> Result<RepoAccess, String> {
            self.access.clone()
        }
    }

    const POLICY: &str = "---\nversion: 1\nname: acme-baseline\n---\n";

    fn found() -> Fetched {
        Fetched::Found {
            text: POLICY.to_owned(),
            commit: "3f2a91c".to_owned(),
        }
    }

    fn cached() -> Cached {
        Cached {
            text: POLICY.to_owned(),
            commit: "1111111".to_owned(),
        }
    }

    fn remote() -> Remote {
        Remote::parse("acme/.github//millwright/policy.md").expect("remote")
    }

    fn outcome_with_host(
        host: &Host,
        named: bool,
        offline: bool,
        locked_policy_source: Option<&str>,
        cache: &Memory,
    ) -> Loaded {
        let version = Version::new(0, 1, 0);
        let world = World {
            offline,
            home: None,
            today: Date::new(2026, 12, 2).expect("date"),
            mw: &version,
            lock_mw: None,
            locked_policy_source,
            host,
            cache: Some(cache),
        };
        load_remote(&remote(), named, &world)
    }

    fn outcome(fetched: Fetched, named: bool, offline: bool, cache: &Memory) -> Loaded {
        outcome_with_host(&Host::returning(fetched), named, offline, None, cache)
    }

    fn commit_of(loaded: &Loaded) -> Option<&str> {
        match loaded {
            Loaded::Policy(found) => found.commit.as_deref(),
            _ => None,
        }
    }

    #[test]
    fn a_fetched_policy_is_used_and_cached() {
        let cache = Memory::default();
        let loaded = outcome(found(), false, false, &cache);
        assert_eq!(commit_of(&loaded), Some("3f2a91c"));
        assert_eq!(
            cache.read(&remote()).map(|c| c.commit).as_deref(),
            Some("3f2a91c")
        );
    }

    #[test]
    fn a_policy_that_is_gone_is_forgotten_and_no_policy_applies() {
        let cache = Memory::default();
        cache.write(&remote(), &cached());
        let loaded = outcome(Fetched::Missing, false, false, &cache);
        assert!(matches!(
            loaded,
            Loaded::Nothing {
                unreachable_remote: false
            }
        ));
        assert_eq!(cache.read(&remote()), None);
    }

    #[test]
    fn a_named_policy_that_is_gone_is_unreadable() {
        let loaded = outcome(Fetched::Missing, true, false, &Memory::default());
        assert!(matches!(loaded, Loaded::Unreadable { .. }));
    }

    #[test]
    fn an_outage_falls_back_to_the_last_policy_mw_read() {
        let cache = Memory::default();
        cache.write(&remote(), &cached());
        let loaded = outcome(
            Fetched::Failed("timed out".to_owned()),
            false,
            false,
            &cache,
        );
        assert_eq!(commit_of(&loaded), Some("1111111"));
    }

    #[test]
    fn an_outage_with_no_cache_is_unreadable_and_names_the_reason() {
        let loaded = outcome(
            Fetched::Failed("timed out".to_owned()),
            false,
            false,
            &Memory::default(),
        );
        let Loaded::Unreadable { summary, .. } = loaded else {
            panic!("expected unreadable");
        };
        assert!(summary.contains("timed out"), "{summary}");
    }

    #[test]
    fn offline_never_asks_the_host() {
        let cache = Memory::default();
        cache.write(&remote(), &cached());
        let loaded = outcome(found(), false, true, &cache);
        assert_eq!(commit_of(&loaded), Some("1111111"));
        let loaded = outcome(found(), false, true, &Memory::default());
        assert!(matches!(loaded, Loaded::Unreadable { .. }));
    }

    #[test]
    fn a_host_with_no_client_is_silent_for_the_default_and_loud_for_a_named_policy() {
        let empty = Memory::default();
        assert!(matches!(
            outcome(Fetched::Unsupported, false, false, &empty),
            Loaded::Nothing {
                unreachable_remote: true
            }
        ));
        assert!(matches!(
            outcome(Fetched::Unsupported, true, false, &empty),
            Loaded::Unreadable { .. }
        ));
        let cache = Memory::default();
        cache.write(&remote(), &cached());
        assert_eq!(
            commit_of(&outcome(Fetched::Unsupported, false, false, &cache)),
            Some("1111111")
        );
    }

    #[test]
    fn an_inaccessible_repo_keeps_cached_policy_and_warns_when_locked_without_cache() {
        let unavailable = Host {
            fetched: Fetched::Missing,
            access: Ok(RepoAccess::Unavailable),
        };
        let cache = Memory::default();
        cache.write(&remote(), &cached());
        let loaded = outcome_with_host(&unavailable, false, false, None, &cache);
        assert_eq!(commit_of(&loaded), Some("1111111"));
        assert!(cache.read(&remote()).is_some());

        let empty = Memory::default();
        assert!(matches!(
            outcome_with_host(
                &unavailable,
                false,
                false,
                Some("acme/.github//millwright/policy.md"),
                &empty,
            ),
            Loaded::Unreadable { .. }
        ));
        assert!(matches!(
            outcome_with_host(&unavailable, false, false, None, &empty),
            Loaded::Nothing {
                unreachable_remote: false
            }
        ));

        let forbidden = Host {
            fetched: Fetched::Missing,
            access: Err("403 Forbidden".to_owned()),
        };
        assert_eq!(
            commit_of(&outcome_with_host(&forbidden, false, false, None, &cache)),
            Some("1111111")
        );
    }
}
