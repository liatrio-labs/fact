//! The repository state that `fact doctor` reads from GitHub. Every call is a `GET`.
//!
//! Each setting is a [`Probe`]. A setting that GitHub says does not exist is [`Probe::Absent`].
//! A setting that fact could not read, for example because the credential lacks the admin role,
//! is [`Probe::Unavailable`] with a reason. The checks never treat "could not read" as "not
//! set", so a missing permission cannot raise a false finding.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::codeowners::LOCATIONS;
use crate::github::{GitHubClient, GitHubError, RepositoryInfo};
use crate::http::Method;

/// The most pages that one list is read for. A page holds up to 100 names.
const MAX_PAGES: usize = 10;

/// One setting of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe<T> {
    /// GitHub returned the setting.
    Found(T),
    /// GitHub answered that the setting does not exist.
    Absent,
    /// fact could not read the setting. The text says why, without a token or a raw response.
    Unavailable(String),
}

/// The default permission of the `GITHUB_TOKEN`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenPermissions {
    /// Read access to the contents and packages.
    Read,
    /// Read and write access.
    Write,
    /// A value that this fact does not know.
    Other(String),
}

/// The Actions settings of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionsSettings {
    /// Whether Actions run.
    pub enabled: bool,
    /// The default permission of the `GITHUB_TOKEN`.
    pub default_token: TokenPermissions,
    /// Whether Actions may create and approve pull requests.
    pub can_create_pull_requests: bool,
}

/// How a rule that requires pull requests reaches the default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleSource {
    /// Classic branch protection.
    Protection,
    /// A repository or organization ruleset.
    Ruleset,
}

/// What the rules on the default branch say about pull requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRules {
    /// The way a pull request is required, or `None` when nothing requires one.
    pub requires_pull_request: Option<RuleSource>,
}

/// A ruleset that applies to pushes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushRuleset {
    /// The name of the ruleset.
    pub name: String,
    /// Whether it is enforced (`active`), only tested (`evaluate`), or off (`disabled`).
    pub enforcement: String,
    /// The paths that it blocks, as written.
    pub restricted_paths: Vec<String>,
    /// The paths that it allows despite a restriction, as written.
    pub ignored_paths: Vec<String>,
    /// Whether an app can bypass it. `None` when GitHub did not list the bypass actors, which
    /// it does for a credential that cannot edit the ruleset.
    pub app_can_bypass: Option<bool>,
}

/// The text of the CODEOWNERS file that GitHub uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeownersFile {
    /// Where it is in the repository.
    pub path: String,
    /// The text.
    pub text: String,
    /// For each line that GitHub rejects, how many of its owners GitHub rejects. A line whose
    /// pattern GitHub rejects counts as `usize::MAX`. `Unavailable` when the errors could not
    /// be read.
    pub rejected: Probe<BTreeMap<usize, usize>>,
}

/// The names in the Actions secret and variable stores that the repository can use.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreNames {
    /// Secrets of the repository.
    pub repo_secrets: BTreeSet<String>,
    /// Secrets of the organization that the repository can read.
    pub org_secrets: BTreeSet<String>,
    /// Variables of the repository.
    pub repo_variables: BTreeSet<String>,
    /// Variables of the organization that the repository can read.
    pub org_variables: BTreeSet<String>,
}

/// The settings that the GitHub checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoState {
    /// The repository.
    pub repository: RepositoryInfo,
    /// The Actions settings.
    pub actions: Probe<ActionsSettings>,
    /// The rules on the default branch.
    pub branch_rules: Probe<BranchRules>,
    /// The rulesets that apply to pushes.
    pub push_rulesets: Probe<Vec<PushRuleset>>,
    /// The CODEOWNERS file.
    pub codeowners: Probe<CodeownersFile>,
    /// The secret and variable names. `None` when no agent names a secret or a variable.
    pub stores: Option<Probe<StoreNames>>,
}

/// Reads the state of `repository`. It reads the secret and variable names only when
/// `read_stores` is true, so a factory that names none needs no permission for them.
pub async fn collect(
    client: &GitHubClient,
    repository: RepositoryInfo,
    read_stores: bool,
) -> RepoState {
    let (owner, name) = split(&repository.full_name);
    let branch = repository.default_branch.clone();
    let actions = actions_settings(client, &owner, &name).await;
    let branch_rules = branch_rules(client, &owner, &name, &branch).await;
    let push_rulesets = push_rulesets(client, &owner, &name).await;
    let codeowners = codeowners(client, &owner, &name, &branch).await;
    let stores = if read_stores {
        Some(store_names(client, &owner, &name).await)
    } else {
        None
    };
    RepoState {
        repository,
        actions,
        branch_rules,
        push_rulesets,
        codeowners,
        stores,
    }
}

fn split(full_name: &str) -> (String, String) {
    let (owner, name) = full_name.split_once('/').unwrap_or((full_name, ""));
    (owner.to_owned(), name.to_owned())
}

enum Fetched<T> {
    Body(T),
    Missing(String),
    Failed(String),
}

async fn fetch<T: DeserializeOwned>(client: &GitHubClient, path: &str) -> Fetched<T> {
    match client.request(Method::Get, path, None).await {
        Ok(response) => match serde_json::from_str(&response.body) {
            Ok(body) => Fetched::Body(body),
            Err(_) => Fetched::Failed(format!("GitHub returned an unexpected response on {path}")),
        },
        Err(GitHubError::Api {
            status: 404,
            message,
            ..
        }) => Fetched::Missing(message),
        Err(error) => Fetched::Failed(reason(&error)),
    }
}

fn reason(error: &GitHubError) -> String {
    match error {
        GitHubError::Unauthorized { .. } => "GitHub rejected the credential".to_owned(),
        GitHubError::RateLimited { .. } => "the GitHub API rate limit is used up".to_owned(),
        GitHubError::Api {
            status, message, ..
        } => format!("GitHub answered {status}: {message}"),
        GitHubError::Transport { .. } => "fact could not reach GitHub".to_owned(),
        GitHubError::InvalidResponse { path, .. } => {
            format!("GitHub returned an unexpected response on {path}")
        }
    }
}

#[derive(Deserialize)]
struct RawActions {
    enabled: bool,
}

#[derive(Deserialize)]
struct RawWorkflow {
    default_workflow_permissions: String,
    #[serde(default)]
    can_approve_pull_request_reviews: bool,
}

async fn actions_settings(
    client: &GitHubClient,
    owner: &str,
    name: &str,
) -> Probe<ActionsSettings> {
    let base = format!("/repos/{owner}/{name}/actions/permissions");
    let enabled: Fetched<RawActions> = fetch(client, &base).await;
    let workflow: Fetched<RawWorkflow> = fetch(client, &format!("{base}/workflow")).await;
    match (enabled, workflow) {
        (Fetched::Body(enabled), Fetched::Body(workflow)) => Probe::Found(ActionsSettings {
            enabled: enabled.enabled,
            default_token: match workflow.default_workflow_permissions.as_str() {
                "read" => TokenPermissions::Read,
                "write" => TokenPermissions::Write,
                other => TokenPermissions::Other(other.to_owned()),
            },
            can_create_pull_requests: workflow.can_approve_pull_request_reviews,
        }),
        (Fetched::Failed(reason), _) | (_, Fetched::Failed(reason)) => Probe::Unavailable(reason),
        (Fetched::Missing(message), _) | (_, Fetched::Missing(message)) => {
            Probe::Unavailable(format!("GitHub answered 404: {message}"))
        }
    }
}

/// Whether "Allow GitHub Actions to create and approve pull requests" is on. One `GET`.
pub async fn can_create_pull_requests(
    client: &GitHubClient,
    owner: &str,
    name: &str,
) -> Probe<bool> {
    let workflow: Fetched<RawWorkflow> = fetch(
        client,
        &format!("/repos/{owner}/{name}/actions/permissions/workflow"),
    )
    .await;
    match workflow {
        Fetched::Body(workflow) => Probe::Found(workflow.can_approve_pull_request_reviews),
        Fetched::Failed(reason) => Probe::Unavailable(reason),
        Fetched::Missing(message) => Probe::Unavailable(format!("GitHub answered 404: {message}")),
    }
}

#[derive(Deserialize)]
struct RawBranchRule {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct RawProtection {
    required_pull_request_reviews: Option<serde_json::Value>,
}

async fn branch_rules(
    client: &GitHubClient,
    owner: &str,
    name: &str,
    branch: &str,
) -> Probe<BranchRules> {
    let branch = encode(branch);
    let rules: Fetched<Vec<RawBranchRule>> = fetch(
        client,
        &format!("/repos/{owner}/{name}/rules/branches/{branch}"),
    )
    .await;
    let protection: Fetched<RawProtection> = fetch(
        client,
        &format!("/repos/{owner}/{name}/branches/{branch}/protection"),
    )
    .await;

    let by_ruleset = matches!(&rules, Fetched::Body(list) if list.iter().any(|rule| rule.kind == "pull_request"));
    let by_protection =
        matches!(&protection, Fetched::Body(body) if body.required_pull_request_reviews.is_some());
    if by_protection || by_ruleset {
        let source = if by_ruleset {
            RuleSource::Ruleset
        } else {
            RuleSource::Protection
        };
        return Probe::Found(BranchRules {
            requires_pull_request: Some(source),
        });
    }
    let rules_read = matches!(rules, Fetched::Body(_));
    let protection_read = match &protection {
        Fetched::Body(_) => true,
        Fetched::Missing(message) => message.contains("Branch not protected"),
        Fetched::Failed(_) => false,
    };
    if rules_read && protection_read {
        return Probe::Found(BranchRules {
            requires_pull_request: None,
        });
    }
    let why = match (rules, protection) {
        (Fetched::Failed(reason), _) | (_, Fetched::Failed(reason)) => reason,
        (Fetched::Missing(message), _) | (_, Fetched::Missing(message)) => {
            format!("GitHub answered 404: {message}")
        }
        _ => "GitHub did not answer".to_owned(),
    };
    Probe::Unavailable(why)
}

#[derive(Deserialize)]
struct RawRulesetSummary {
    id: u64,
    #[serde(default)]
    target: String,
}

#[derive(Deserialize)]
struct RawRuleset {
    name: String,
    #[serde(default)]
    enforcement: String,
    #[serde(default)]
    bypass_actors: Option<Vec<RawBypass>>,
    #[serde(default)]
    rules: Vec<RawRulesetRule>,
}

#[derive(Deserialize)]
struct RawBypass {
    #[serde(default)]
    actor_type: String,
}

#[derive(Deserialize)]
struct RawRulesetRule {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    parameters: Option<RawRuleParameters>,
}

#[derive(Deserialize)]
struct RawRuleParameters {
    #[serde(default)]
    restricted_file_paths: Vec<String>,
    #[serde(default)]
    ignored_file_paths: Vec<String>,
}

async fn push_rulesets(client: &GitHubClient, owner: &str, name: &str) -> Probe<Vec<PushRuleset>> {
    let base = format!("/repos/{owner}/{name}/rulesets");
    let listed: Fetched<Vec<RawRulesetSummary>> = fetch(
        client,
        &format!("{base}?includes_parents=true&targets=push&per_page=100"),
    )
    .await;
    let summaries = match listed {
        Fetched::Body(list) => list,
        Fetched::Missing(message) => {
            return Probe::Unavailable(format!("GitHub answered 404: {message}"));
        }
        Fetched::Failed(reason) => return Probe::Unavailable(reason),
    };
    let mut found = Vec::new();
    for summary in summaries.iter().filter(|summary| summary.target == "push") {
        let detail: Fetched<RawRuleset> = fetch(
            client,
            &format!("{base}/{}?includes_parents=true", summary.id),
        )
        .await;
        match detail {
            Fetched::Body(ruleset) => found.push(push_ruleset(ruleset)),
            Fetched::Missing(message) => {
                return Probe::Unavailable(format!("GitHub answered 404: {message}"));
            }
            Fetched::Failed(reason) => return Probe::Unavailable(reason),
        }
    }
    Probe::Found(found)
}

fn push_ruleset(raw: RawRuleset) -> PushRuleset {
    let parameters: Vec<RawRuleParameters> = raw
        .rules
        .into_iter()
        .filter(|rule| rule.kind == "file_path_restriction")
        .filter_map(|rule| rule.parameters)
        .collect();
    let (restricted_paths, ignored_paths) = parameters.into_iter().fold(
        (Vec::new(), Vec::new()),
        |(mut restricted, mut ignored), parameters| {
            restricted.extend(parameters.restricted_file_paths);
            ignored.extend(parameters.ignored_file_paths);
            (restricted, ignored)
        },
    );
    PushRuleset {
        name: raw.name,
        enforcement: raw.enforcement,
        restricted_paths,
        ignored_paths,
        app_can_bypass: raw
            .bypass_actors
            .map(|actors| actors.iter().any(|actor| actor.actor_type == "Integration")),
    }
}

#[derive(Deserialize)]
struct RawContent {
    #[serde(default)]
    content: String,
    #[serde(default)]
    encoding: String,
}

async fn codeowners(
    client: &GitHubClient,
    owner: &str,
    name: &str,
    branch: &str,
) -> Probe<CodeownersFile> {
    let reference = encode(branch);
    for location in LOCATIONS {
        let path = format!("/repos/{owner}/{name}/contents/{location}?ref={reference}");
        match fetch::<RawContent>(client, &path).await {
            Fetched::Body(raw) => {
                return match decode(&raw) {
                    Some(text) => Probe::Found(CodeownersFile {
                        path: location.to_owned(),
                        text,
                        rejected: rejected_owners(client, owner, name, &reference).await,
                    }),
                    None => Probe::Unavailable(format!("fact could not read {location} as text")),
                };
            }
            Fetched::Missing(_) => {}
            Fetched::Failed(reason) => return Probe::Unavailable(reason),
        }
    }
    Probe::Absent
}

#[derive(Deserialize)]
struct RawCodeownersErrors {
    #[serde(default)]
    errors: Vec<RawCodeownersError>,
}

#[derive(Deserialize)]
struct RawCodeownersError {
    #[serde(default)]
    line: usize,
    #[serde(default)]
    kind: String,
}

/// The lines that GitHub rejects in the CODEOWNERS file of `reference`. GitHub does not
/// request a review from an owner that it rejects: one that does not exist, or a team without
/// write access.
async fn rejected_owners(
    client: &GitHubClient,
    owner: &str,
    name: &str,
    reference: &str,
) -> Probe<BTreeMap<usize, usize>> {
    let path = format!("/repos/{owner}/{name}/codeowners/errors?ref={reference}");
    match fetch::<RawCodeownersErrors>(client, &path).await {
        Fetched::Body(raw) => {
            let mut lines = BTreeMap::new();
            for error in raw.errors {
                let count = lines.entry(error.line).or_insert(0_usize);
                *count = if error.kind.to_ascii_lowercase().contains("owner") {
                    count.saturating_add(1)
                } else {
                    usize::MAX
                };
            }
            Probe::Found(lines)
        }
        Fetched::Missing(message) => Probe::Unavailable(format!("GitHub answered 404: {message}")),
        Fetched::Failed(reason) => Probe::Unavailable(reason),
    }
}

fn decode(raw: &RawContent) -> Option<String> {
    if raw.encoding != "base64" {
        return None;
    }
    let bytes = decode_base64(&raw.content)?;
    String::from_utf8(bytes).ok()
}

/// Decodes standard base64, ignoring the line breaks that GitHub inserts.
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer = 0_u32;
    let mut bits = 0_u32;
    for byte in text.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }
    Some(bytes)
}

#[derive(Deserialize)]
struct RawNames {
    #[serde(default)]
    total_count: usize,
    #[serde(default)]
    secrets: Vec<RawName>,
    #[serde(default)]
    variables: Vec<RawName>,
}

#[derive(Deserialize)]
struct RawName {
    name: String,
}

async fn store_names(client: &GitHubClient, owner: &str, name: &str) -> Probe<StoreNames> {
    let base = format!("/repos/{owner}/{name}/actions");
    let mut names = StoreNames::default();
    for (list, target) in [
        ("secrets", &mut names.repo_secrets),
        ("organization-secrets", &mut names.org_secrets),
        ("variables", &mut names.repo_variables),
        ("organization-variables", &mut names.org_variables),
    ] {
        match read_names(client, &format!("{base}/{list}")).await {
            Ok(found) => *target = found,
            Err(reason) => return Probe::Unavailable(reason),
        }
    }
    Probe::Found(names)
}

async fn read_names(client: &GitHubClient, path: &str) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for page in 1..=MAX_PAGES {
        let url = format!("{path}?per_page=100&page={page}");
        let raw: RawNames = match fetch(client, &url).await {
            Fetched::Body(raw) => raw,
            Fetched::Missing(message) => return Err(format!("GitHub answered 404: {message}")),
            Fetched::Failed(reason) => return Err(reason),
        };
        names.extend(
            raw.secrets
                .into_iter()
                .chain(raw.variables)
                .map(|item| item.name),
        );
        if names.len() >= raw.total_count {
            break;
        }
    }
    Ok(names)
}

/// Percent-encodes the characters of a branch name that a URL cannot hold.
fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").ok();
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_github_content_with_line_breaks() {
        let raw = RawContent {
            content: "L3NyYy8gQGFsaWNl\nCg==\n".to_owned(),
            encoding: "base64".to_owned(),
        };
        assert_eq!(decode(&raw).as_deref(), Some("/src/ @alice\n"));
    }

    #[test]
    fn base64_rejects_bytes_outside_the_alphabet_and_other_encodings() {
        assert_eq!(decode_base64("ab$d"), None);
        let raw = RawContent {
            content: "abcd".to_owned(),
            encoding: "none".to_owned(),
        };
        assert_eq!(decode(&raw), None);
    }

    #[test]
    fn a_branch_name_keeps_its_slashes_and_encodes_the_rest() {
        assert_eq!(encode("release/1.0"), "release/1.0");
        assert_eq!(encode("odd name#1"), "odd%20name%231");
    }
}
