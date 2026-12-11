//! The GitHub Actions event adapter (`docs/specs/0004-providers.md`, "GitHub Actions event
//! adapter"): the workflows that `fact apply` writes, and the comparison of them with what is on
//! disk.
//!
//! Generation is pure. The same input gives the same bytes, so a snapshot can pin the output and
//! a plan can say exactly which file changed. Every workflow starts with an ownership header,
//! and that header is how a later plan tells a file fact wrote from one that a person wrote.

mod dispatch;
mod pins;
mod render;
pub mod target;

pub use dispatch::dispatch;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use crate::plan::{Action, Address, Change, FieldChange, Reason};

pub use pins::{
    ALL as PINS, CHECKOUT, CLAUDE_CODE_ACTION, DOWNLOAD_ARTIFACT, Pin, SETUP, UPLOAD_ARTIFACT,
};

/// The adapter id in an address.
pub const ADAPTER: &str = "github-actions";
/// The kind in an address.
pub const KIND: &str = "workflow";
/// Where the workflows go, from the repository root.
pub const DIRECTORY: &str = ".github/workflows";
/// The version of the generator. It changes when the same input would give other workflows.
pub const GENERATOR: i64 = 1;

/// Why a workflow could not be generated.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A value would change what the workflow does, or would not be read back as written.
    #[error("{what} cannot go into a generated workflow: {value:?}")]
    Unsafe {
        /// What the value is.
        what: String,
        /// The value.
        value: String,
    },
}

/// The agent provider, as far as the generated agent job is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provider {
    /// `anthropics/claude-code-action` runs the agent inside the job.
    ClaudeCodeAction,
    /// Claude Managed Agents: `fact` starts a session, and the job runs in the GitHub environment
    /// that the federation rule names, with `id-token: write` for the OIDC token.
    ClaudeManaged,
    /// Any other provider: `fact` starts the agent itself, and the job only holds its secrets.
    Other(String),
}

/// What the factory as a whole needs.
#[derive(Debug, Clone)]
pub struct FactorySpec {
    /// The factory name. It goes into concurrency groups and headers.
    pub name: String,
    /// The version of `fact` that the workflows install.
    pub fact_version: String,
    /// `runs-on` labels. One label is written as a scalar, several as a list.
    pub runner: Vec<String>,
    /// How often reconcile runs, in minutes. `None` turns it off and writes no workflow.
    pub reconcile_every_minutes: Option<u32>,
    /// The digest of every agent file, for the workflows that belong to no one agent.
    pub digest: String,
    /// The directory of the agent files from the repository root.
    pub directory: String,
    /// Token-only mode (`kind: actions-token`): each job acts with its own `GITHUB_TOKEN`, and
    /// its `permissions:` are what the job needs. Without it (`mode: liatrio`), each job runs in
    /// `environment` with `id-token: write` and exchanges its OIDC JWT with the token broker.
    pub job_token: bool,
    /// OIDC token broker URL (`identities.github.broker-url`).
    pub broker_url: String,
    /// OIDC audience (`identities.github.audience`).
    pub broker_audience: String,
    /// The GitHub deployment environment for broker-authenticated and `claude-managed` jobs
    /// (default `fact-agents`, restricted to the default branch only).
    pub agent_environment: String,
    /// The optional federation variables that `identities.anthropic` sets, such as
    /// `ANTHROPIC_WORKSPACE_ID`, passed to `claude-managed` agent jobs besides the rule and
    /// organization ids.
    pub anthropic_variables: Vec<String>,
}

/// One agent file, as the generator needs it.
#[derive(Debug, Clone)]
pub struct Stage {
    /// The agent id.
    pub id: String,
    /// The path of the agent file from the repository root.
    pub source: String,
    /// The digest of the agent file.
    pub source_digest: String,
    /// How the agent runs.
    pub provider: Provider,
    /// `limits.timeout` in minutes.
    pub timeout_minutes: u32,
    /// The names of the secrets that the agent job reads.
    pub secrets: Vec<String>,
    /// The credentials under `auth`: the key and the name of the secret.
    pub credentials: Vec<(String, String)>,
    /// The names of the secrets that the prepare job reads.
    pub prepare_secrets: Vec<String>,
    pub prepare_variables: Vec<String>,
    /// The names of the secrets that the finish job reads.
    pub finish_secrets: Vec<String>,
    pub finish_variables: Vec<String>,
    /// The stage label that starts the workflow. `None` when the stage marker is not a label.
    pub label: Option<String>,
    /// What the prepare job needs to write, as `scope:level`.
    pub prepare: BTreeSet<String>,
    /// What the finish job needs to write, as `scope:level`.
    pub finish: BTreeSet<String>,
    /// What the agent's read-only token reads besides contents, issues, and pull requests, as
    /// `scope:read`.
    pub agent: BTreeSet<String>,
}

/// Which job of a workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    /// The first job of `fact-signal.yml`.
    Resolve,
    /// The second job of `fact-signal.yml`.
    Handle,
    /// The job of `fact-reconcile.yml`.
    Reconcile,
    /// Approval before and hooks before.
    Prepare,
    /// The agent, read only.
    Agent,
    /// Outputs, hooks after, and approval after.
    Finish,
    /// The job of `fact-forward.yml` in a target repository. It holds no token of its own.
    Forward,
}

/// A job and the permissions of its own `GITHUB_TOKEN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// The job id.
    pub id: String,
    /// Which job it is.
    pub kind: JobKind,
    /// The `permissions:` of the job, scope to level.
    pub token: BTreeMap<String, String>,
}

/// One generated workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workflow {
    /// The name in the address, for example `fact-stage-coder`.
    pub name: String,
    /// The path from the repository root.
    pub path: String,
    /// The file.
    pub text: String,
    /// The jobs, with their token permissions.
    pub jobs: Vec<Job>,
}

impl Workflow {
    /// The address of the workflow.
    #[must_use]
    pub fn address(&self) -> Address {
        address(&self.name)
    }
}

/// The address of the workflow with this name.
#[must_use]
pub fn address(name: &str) -> Address {
    Address::new(ADAPTER, KIND, name)
}

/// `sha256:` and 64 hex digits of the text.
#[must_use]
pub fn text_digest(text: &str) -> String {
    let mut out = String::from("sha256:");
    for byte in Sha256::digest(text.as_bytes()) {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// The digest that the signal and reconcile workflows record, from `(id, digest)` of each agent
/// file.
#[must_use]
pub fn factory_digest(parts: &[(&str, &str)]) -> String {
    render::factory_digest(parts)
}

/// Generates every workflow of the factory: signal, one per stage, and reconcile.
///
/// # Errors
///
/// [`Error::Unsafe`] when a name, label, or secret could not be written safely.
pub fn generate(spec: &FactorySpec, stages: &[Stage]) -> Result<Vec<Workflow>, Error> {
    let mut all = vec![render::signal(spec)?];
    for stage in stages {
        all.push(render::stage(spec, stage)?);
    }
    all.extend(render::reconcile(spec)?);
    Ok(all)
}

/// Generates `fact-forward.yml`, which each target of a factory repository gets when events are
/// forwarded. `home` is the repository that holds the agent files, as `owner/name`.
///
/// # Errors
///
/// [`Error::Unsafe`] when a name or the home repository could not be written safely.
pub fn generate_forward(spec: &FactorySpec, home: &str) -> Result<Workflow, Error> {
    render::forward(spec, home)
}

/// A job whose token has more than its stage allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excess {
    /// The workflow name.
    pub workflow: String,
    /// The job id.
    pub job: String,
    /// The permission scope, for example `issues`.
    pub scope: String,
    /// The level the job has.
    pub has: String,
    /// The level the stage allows, or `none`.
    pub allowed: String,
}

fn rank(level: &str) -> u8 {
    match level {
        "write" => 2,
        "read" => 1,
        _ => 0,
    }
}

/// The scope as GitHub writes it in a `permissions:` block: the stage files say `pull_requests`.
fn scope_name(scope: &str) -> String {
    scope.replace('_', "-")
}

/// The most that the job's own token may hold in token-only mode: read access to what every
/// job reads (`actions` too, because a job that reads a task record checks the run that wrote
/// it), and the writes that its stage's `outputs`, hooks, and approvals need. A finish job
/// also dispatches the next stage, and the jobs that start tasks also dispatch.
fn token_ceiling(kind: JobKind, stage: Option<&Stage>) -> BTreeMap<String, String> {
    let mut allowed = BTreeMap::new();
    for scope in ["actions", "contents", "issues", "pull-requests"] {
        allowed.insert(scope.to_owned(), "read".to_owned());
    }
    let mut writes: Vec<&str> = Vec::new();
    match (kind, stage) {
        (JobKind::Prepare, Some(stage)) => writes.extend(stage.prepare.iter().map(String::as_str)),
        (JobKind::Finish, Some(stage)) => {
            writes.extend(stage.finish.iter().map(String::as_str));
            writes.push("actions:write");
        }
        (JobKind::Handle | JobKind::Reconcile, _) => {
            writes.extend(["issues:write", "actions:write"]);
        }
        _ => {}
    }
    if federated(kind, stage) {
        writes.push("id-token:write");
    }
    for permission in writes {
        if let Some((scope, level)) = permission.split_once(':') {
            raise(&mut allowed, &scope_name(scope), level);
        }
    }
    allowed
}

/// Whether the job is the agent job of a `claude-managed` stage, which asks GitHub for an OIDC
/// token to exchange with the Claude API.
fn federated(kind: JobKind, stage: Option<&Stage>) -> bool {
    kind == JobKind::Agent && stage.is_some_and(|stage| stage.provider == Provider::ClaudeManaged)
}

fn raise(allowed: &mut BTreeMap<String, String>, scope: &str, level: &str) {
    let entry = allowed
        .entry(scope.to_owned())
        .or_insert_with(|| "none".to_owned());
    if rank(level) > rank(entry) {
        level.clone_into(entry);
    }
}

/// The permissions that a generated job asks for in its `permissions:` block.
pub(crate) fn job_permissions(
    job_token: bool,
    kind: JobKind,
    stage: Option<&Stage>,
) -> BTreeMap<String, String> {
    if job_token {
        token_ceiling(kind, stage)
    } else {
        BTreeMap::from([
            ("attestations".to_owned(), "read".to_owned()),
            ("contents".to_owned(), "read".to_owned()),
            ("id-token".to_owned(), "write".to_owned()),
        ])
    }
}

fn ceiling(kind: JobKind, stage: Option<&Stage>, job_token: bool) -> BTreeMap<String, String> {
    if job_token {
        return token_ceiling(kind, stage);
    }
    let mut allowed = BTreeMap::new();
    allowed.insert("attestations".to_owned(), "read".to_owned());
    allowed.insert("contents".to_owned(), "read".to_owned());
    allowed.insert("id-token".to_owned(), "write".to_owned());
    let writes = match (kind, stage) {
        (JobKind::Prepare, Some(stage)) => &stage.prepare,
        (JobKind::Finish, Some(stage)) => &stage.finish,
        _ => return allowed,
    };
    for permission in writes {
        if let Some((scope, level)) = permission.split_once(':') {
            raise(&mut allowed, scope, level);
        }
    }
    allowed
}

/// `MW-S012`: every job's token permissions, against the set that its stage computed. The agent
/// job never has more than `attestations: read` and `contents: read`, and a job of the signal or
/// reconcile workflow never has more than that either. `job_token` is true in token-only mode, where
/// the other jobs also act with the job's own token and the allowed set grows by what their hooks need.
#[must_use]
pub fn excess(workflows: &[Workflow], stages: &[Stage], job_token: bool) -> Vec<Excess> {
    let mut found = Vec::new();
    for workflow in workflows {
        let stage = workflow
            .name
            .strip_prefix("fact-stage-")
            .and_then(|id| stages.iter().find(|stage| stage.id == id));
        for job in &workflow.jobs {
            let allowed = ceiling(job.kind, stage, job_token);
            for (scope, level) in &job.token {
                let limit = allowed.get(scope).map_or("none", String::as_str);
                if rank(level) > rank(limit) {
                    found.push(Excess {
                        workflow: workflow.name.clone(),
                        job: job.id.clone(),
                        scope: scope.clone(),
                        has: level.clone(),
                        allowed: limit.to_owned(),
                    });
                }
            }
        }
    }
    found
}

/// The pins that these workflows use, by looking for each action in the text.
#[must_use]
pub fn used_pins(workflows: &[Workflow]) -> Vec<Pin> {
    PINS.iter()
        .filter(|pin| {
            let needle = format!("{}@", pin.action);
            workflows
                .iter()
                .any(|workflow| workflow.text.contains(&needle))
        })
        .copied()
        .collect()
}

/// Why a tag could not be resolved.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// The action is not of the form `owner/repo[/path]`.
    #[error("`{0}` is not an action name")]
    Name(String),
    /// GitHub refused or failed.
    #[error(transparent)]
    GitHub(#[from] crate::github::GitHubError),
    /// GitHub answered without a commit SHA.
    #[error("GitHub did not name a commit for `{action}@{reference}`")]
    NoCommit {
        /// The action.
        action: String,
        /// The tag or branch.
        reference: String,
    },
}

#[derive(serde::Deserialize)]
struct Commit {
    sha: String,
}

/// The commit that a tag or branch of an action names now. The tag may have moved since a
/// person last looked, which is why a workflow pins the SHA.
///
/// # Errors
///
/// [`ResolveError`] when the name is not an action, GitHub fails, or no commit comes back.
pub async fn resolve(
    client: &crate::github::GitHubClient,
    action: &str,
    reference: &str,
) -> Result<String, ResolveError> {
    let mut parts = action.splitn(3, '/');
    let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
        return Err(ResolveError::Name(action.to_owned()));
    };
    let commit: Commit = client
        .get_json(&format!("/repos/{owner}/{repo}/commits/{reference}"))
        .await?;
    if commit.sha.len() != 40 || !commit.sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ResolveError::NoCommit {
            action: action.to_owned(),
            reference: reference.to_owned(),
        });
    }
    Ok(commit.sha)
}

/// The ownership header of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// The factory that owns the file.
    pub factory: String,
    /// The digest of the source, as recorded.
    pub digest: String,
}

/// Reads the `# fact:owned` line from the top of a file.
#[must_use]
pub fn header(text: &str) -> Option<Header> {
    let line = text
        .lines()
        .take(4)
        .find_map(|line| line.strip_prefix("# fact:owned "))?;
    let field = |name: &str| {
        line.split(' ')
            .find_map(|part| part.strip_prefix(name))
            .map(str::to_owned)
    };
    Some(Header {
        factory: field("factory=")?,
        digest: field("digest=")?,
    })
}

/// A file found on disk under `.github/workflows`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    /// The file name without `.yml`, for example `fact-stage-coder`.
    pub name: String,
    /// The text.
    pub text: String,
}

/// What comparing the generated files with the working tree found.
#[derive(Debug, Default)]
pub struct Comparison {
    /// The changes, in the order of the generated files and then the removals.
    pub changes: Vec<Change>,
    /// The workflows that already match.
    pub unchanged: Vec<Address>,
    /// `fact-*.yml` files that fact did not write and does not want.
    pub not_managed: Vec<Address>,
    /// The digest of each file that exists, by address, for a saved plan to check.
    pub observed: BTreeMap<String, String>,
}

fn field(path: &str, before: Option<&str>, after: Option<&str>) -> FieldChange {
    FieldChange {
        path: path.to_owned(),
        before: before.map(str::to_owned),
        after: after.map(str::to_owned),
    }
}

/// The kind of the repository setting that lets Actions create pull requests.
const SETTING_KIND: &str = "setting";

/// The step for "Allow GitHub Actions to create and approve pull requests", which a factory in
/// token-only mode needs when an agent opens a pull request. `enabled` is what GitHub says, or
/// `None` when the credential cannot read the setting. A setting that is on, or unreadable, is
/// not a change. The step is manual: a factory identity never changes repository settings.
#[must_use]
pub fn compare_pull_request_setting(
    enabled: Option<bool>,
    repository: &str,
) -> (Vec<Change>, Vec<Address>) {
    let address = Address::new(ADAPTER, SETTING_KIND, "create-pull-requests");
    match enabled {
        Some(false) => (
            vec![Change {
                address,
                action: Action::Manual,
                reason: Reason::Blocked,
                fields: Vec::new(),
                why: vec![
                    "Actions cannot create pull requests, and an agent of this factory opens them with GITHUB_TOKEN"
                        .to_owned(),
                ],
                help: vec![format!(
                    "turn on \"Allow GitHub Actions to create and approve pull requests\": https://github.com/{repository}/settings/actions"
                )],
            }],
            Vec::new(),
        ),
        Some(true) => (Vec::new(), vec![address]),
        None => (Vec::new(), Vec::new()),
    }
}

/// Compares the generated workflows with the files on disk. Ownership comes from the header, so
/// it needs no inventory and a fresh clone sees the same thing as the person who applied.
#[must_use]
pub fn compare(factory: &str, wanted: &[Workflow], found: &[FoundFile]) -> Comparison {
    let mut out = Comparison::default();
    for file in found {
        out.observed
            .insert(address(&file.name).to_string(), text_digest(&file.text));
    }
    for workflow in wanted {
        let existing = found.iter().find(|file| file.name == workflow.name);
        let digest = text_digest(&workflow.text);
        let (action, reason, fields) = match existing {
            None => (
                Action::Create,
                Reason::Config,
                vec![field("file", None, Some(&digest))],
            ),
            Some(file) if file.text == workflow.text => {
                out.unchanged.push(workflow.address());
                continue;
            }
            Some(file) => {
                let ours = header(&file.text).is_some_and(|found| found.factory == factory);
                let before = text_digest(&file.text);
                let fields = vec![field("file", Some(&before), Some(&digest))];
                if !ours {
                    (Action::Adopt, Reason::Unowned, fields)
                } else if header(&file.text) == header(&workflow.text) {
                    (Action::Update, Reason::Drift, fields)
                } else {
                    (Action::Update, Reason::Config, fields)
                }
            }
        };
        out.changes.push(Change {
            address: workflow.address(),
            action,
            reason,
            fields,
            why: vec![workflow.path.clone()],
            help: Vec::new(),
        });
    }
    for file in found {
        if wanted.iter().any(|workflow| workflow.name == file.name) {
            continue;
        }
        let ours = header(&file.text).is_some_and(|found| found.factory == factory);
        if ours {
            out.changes.push(Change {
                address: address(&file.name),
                action: Action::Delete,
                reason: Reason::Removed,
                fields: Vec::new(),
                why: vec![format!("{DIRECTORY}/{}.yml", file.name)],
                help: Vec::new(),
            });
        } else if file.name.starts_with("fact-") {
            out.not_managed.push(address(&file.name));
        }
    }
    out
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod digest_tests {
    use proptest::prelude::*;

    use super::text_digest;

    proptest! {
        #[test]
        fn a_different_text_has_a_different_digest(left in ".{0,200}", right in ".{0,200}") {
            prop_assume!(left != right);
            prop_assert_ne!(text_digest(&left), text_digest(&right));
        }

        #[test]
        fn one_changed_character_changes_the_digest(text in ".{1,200}", at in 0usize..200) {
            let mut chars: Vec<char> = text.chars().collect();
            let index = at % chars.len();
            chars[index] = if chars[index] == 'x' { 'y' } else { 'x' };
            let changed: String = chars.into_iter().collect();
            prop_assert_ne!(text_digest(&text), text_digest(&changed));
        }

        #[test]
        fn the_digest_is_sha256_and_64_hex(text in ".{0,100}") {
            let digest = text_digest(&text);
            prop_assert!(digest.starts_with("sha256:"));
            prop_assert_eq!(digest.len(), 7 + 64);
        }
    }
}
