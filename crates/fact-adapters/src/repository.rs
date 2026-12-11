//! The GitHub repository adapter, adapter id `github`
//! (`docs/specs/0004-providers.md#github-repository-adapter`).
//!
//! Branches, pull requests, reviews, and checks of one repository through the REST API, as the
//! identity of the client. Every call goes through the shared [`GitHubClient`], so retries and
//! rate limits behave as they do everywhere else. The outputs step calls it with a token that is
//! narrowed to the permissions of the file's `outputs` (see [`crate::outputs`]).

use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::capability::{Capability, CapabilityLevel, CapabilitySet, ProviderKind};
use crate::github::{GitHubClient, GitHubError};
use crate::http::Method;
use crate::model::{
    Actor, Check, CheckState, Event, NewPullRequest, PrRef, PrState, ProviderError, PullRequest,
    RawEvent, Review, RunCx, Verdict,
};
use crate::provider::{Provider, RepositoryProvider};

/// The adapter id.
pub const ADAPTER: &str = "github";

/// The branches that fact creates start with this.
const BRANCH_PREFIX: &str = "fact/";
const PER_PAGE: usize = 100;
/// The most pages that a list follows.
const MAX_PAGES: usize = 50;

/// The capability table of this adapter. `provision` and `drift.read` belong to the adapters that
/// own resources of the factory: this adapter creates no resource that `fact plan` shows.
#[must_use]
pub fn capabilities() -> CapabilitySet {
    let declared = Capability::for_kind(ProviderKind::Repository).map(|capability| {
        let level = match capability {
            Capability::Provision | Capability::DriftRead => CapabilityLevel::Unsupported,
            _ => CapabilityLevel::Native,
        };
        (capability, level)
    });
    CapabilitySet::new(ProviderKind::Repository, declared).unwrap_or_else(|_| {
        CapabilitySet::uniform(ProviderKind::Repository, CapabilityLevel::Unsupported)
    })
}

/// The branches, pull requests, reviews, and checks of one repository.
#[derive(Debug)]
pub struct GitHubRepository {
    client: GitHubClient,
    owner: String,
    repo: String,
    capabilities: CapabilitySet,
}

impl GitHubRepository {
    /// The repository `owner/repo`, reached with `client`.
    #[must_use]
    pub fn new(client: GitHubClient, owner: &str, repo: &str) -> Self {
        Self {
            client,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            capabilities: capabilities(),
        }
    }

    fn path(&self, rest: &str) -> String {
        format!("/repos/{}/{}{rest}", self.owner, self.repo)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, GitHubError> {
        let response = self
            .client
            .request(method, path, body.map(|value| value.to_string()))
            .await?;
        if response.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&response.body).map_err(|error| GitHubError::InvalidResponse {
            method,
            path: path.to_owned(),
            message: error.to_string(),
        })
    }

    async fn pages(&self, path: &str, key: Option<&str>) -> Result<Vec<Value>, GitHubError> {
        let joiner = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        for page in 1..=MAX_PAGES {
            let body = self
                .send(
                    Method::Get,
                    &format!("{path}{joiner}per_page={PER_PAGE}&page={page}"),
                    None,
                )
                .await?;
            let items = match key {
                Some(key) => body.get(key).cloned().unwrap_or(Value::Null),
                None => body,
            };
            let items = items.as_array().cloned().unwrap_or_default();
            let last = items.len() < PER_PAGE;
            all.extend(items);
            if last {
                break;
            }
        }
        Ok(all)
    }

    /// The sha of the branch, or `None` when it does not exist.
    async fn branch_sha(&self, name: &str) -> Result<Option<String>, GitHubError> {
        let path = self.path(&format!("/git/ref/heads/{}", encode(name)));
        match self.send(Method::Get, &path, None).await {
            Ok(found) => Ok(found
                .pointer("/object/sha")
                .and_then(Value::as_str)
                .map(str::to_owned)),
            Err(error) if error.status() == Some(404) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The open pull request of `branch`, as the list shows it.
    async fn open_pull_of(&self, branch: &str) -> Result<Option<Value>, GitHubError> {
        let path = self.path(&format!(
            "/pulls?state=open&head={}:{}",
            encode(&self.owner),
            encode(branch)
        ));
        Ok(self
            .pages(&path, None)
            .await?
            .into_iter()
            .find(|pull| pull.pointer("/head/ref").and_then(Value::as_str) == Some(branch)))
    }

    /// Puts on the pull request the labels that it lacks. Labels that it holds cost no write.
    async fn label(&self, number: u64, held: &Value, wanted: &[String]) -> Result<(), GitHubError> {
        let held = names(held.get("labels"));
        let missing: Vec<&String> = wanted
            .iter()
            .filter(|label| !held.contains(label))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        self.send(
            Method::Post,
            &self.path(&format!("/issues/{number}/labels")),
            Some(json!({ "labels": missing })),
        )
        .await?;
        Ok(())
    }
}

impl Provider for GitHubRepository {
    fn id(&self) -> &str {
        ADAPTER
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Repository
    }

    fn capabilities(&self) -> &CapabilitySet {
        &self.capabilities
    }
}

impl RepositoryProvider for GitHubRepository {
    async fn create_branch(
        &self,
        _cx: &RunCx,
        name: &str,
        from: &str,
    ) -> Result<(), ProviderError> {
        self.require(Capability::BranchCreate)?;
        if !name.starts_with(BRANCH_PREFIX) {
            return Err(ProviderError::Refused {
                reason: format!("`{name}` is not a `{BRANCH_PREFIX}` branch"),
            });
        }
        let base = self
            .branch_sha(from)
            .await
            .map_err(|error| failure(&error, &format!("branch {from}")))?
            .ok_or_else(|| ProviderError::NotFound {
                what: format!("branch {from}"),
            })?;
        let created = self
            .send(
                Method::Post,
                &self.path("/git/refs"),
                Some(json!({ "ref": format!("refs/heads/{name}"), "sha": base })),
            )
            .await;
        match created {
            Ok(_) => Ok(()),
            Err(error) if error.status() == Some(422) => {
                let exists = self
                    .branch_sha(name)
                    .await
                    .map_err(|inner| failure(&inner, &format!("branch {name}")))?
                    .is_some();
                if exists {
                    Ok(())
                } else {
                    Err(failure(&error, &format!("branch {name}")))
                }
            }
            Err(error) => Err(failure(&error, &format!("branch {name}"))),
        }
    }

    async fn open_pr(&self, _cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError> {
        self.require(Capability::PrOpen)?;
        let what = format!("branch {}", pr.branch);
        let found = self
            .branch_sha(&pr.branch)
            .await
            .map_err(|error| failure(&error, &what))?;
        if found.is_none() {
            return Err(ProviderError::NotFound { what });
        }
        let existing = self
            .open_pull_of(&pr.branch)
            .await
            .map_err(|error| failure(&error, "pull requests"))?;
        let (number, held) = match existing {
            Some(pull) => (pull_number(&pull)?, pull),
            None => self.create_pull(pr).await?,
        };
        self.label(number, &held, &pr.labels)
            .await
            .map_err(|error| failure(&error, &format!("pull request #{number}")))?;
        Ok(PrRef::new(format!("#{number}")))
    }

    async fn pr(&self, _cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError> {
        self.require(Capability::PrRead)?;
        let number = number(pr)?;
        let what = format!("pull request {}", pr.as_str());
        let pull = self
            .send(Method::Get, &self.path(&format!("/pulls/{number}")), None)
            .await
            .map_err(|error| failure(&error, &what))?;
        let reviews = self
            .pages(&self.path(&format!("/pulls/{number}/reviews")), None)
            .await
            .map_err(|error| failure(&error, &what))?;
        Ok(PullRequest {
            branch: head_branch(&pull),
            state: state_of(&pull),
            reviews: reviews.iter().filter_map(review_of).collect(),
        })
    }

    async fn review(&self, _cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError> {
        self.require(Capability::PrReview)?;
        let number = number(pr)?;
        let what = format!("pull request {}", pr.as_str());
        let sent = self
            .send(
                Method::Post,
                &self.path(&format!("/pulls/{number}/reviews")),
                Some(json!({ "event": event_of(review.verdict), "body": review.body })),
            )
            .await;
        match sent {
            Ok(_) => Ok(()),
            Err(error) if error.status() == Some(422) => Err(ProviderError::Refused {
                reason: error.to_string(),
            }),
            Err(error) => Err(failure(&error, &what)),
        }
    }

    async fn checks(&self, _cx: &RunCx, pr: &PrRef) -> Result<Vec<Check>, ProviderError> {
        self.require(Capability::ChecksRead)?;
        let number = number(pr)?;
        let what = format!("pull request {}", pr.as_str());
        let pull = self
            .send(Method::Get, &self.path(&format!("/pulls/{number}")), None)
            .await
            .map_err(|error| failure(&error, &what))?;
        let Some(sha) = pull.pointer("/head/sha").and_then(Value::as_str) else {
            return Err(ProviderError::Failed {
                reason: format!("GitHub sent no head commit for {what}"),
            });
        };
        let runs = self
            .pages(
                &self.path(&format!("/commits/{sha}/check-runs")),
                Some("check_runs"),
            )
            .await
            .map_err(|error| failure(&error, &what))?;
        Ok(runs.iter().filter_map(check_of).collect())
    }

    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.require(Capability::EventsPush)?;
        let field = |name: &str| raw.fields.get(name).map(String::as_str);
        let Some(branch) = field("branch").map(str::to_owned) else {
            return Ok(None);
        };
        Ok(match (raw.name.as_str(), field("action")) {
            ("pull_request", Some("opened" | "reopened")) => Some(Event::PrOpened { branch }),
            ("pull_request", Some("closed")) if field("merged") == Some("true") => {
                Some(Event::PrMerged { branch })
            }
            ("pull_request_review", Some("submitted")) => Some(Event::PrReviewed { branch }),
            _ => None,
        })
    }
}

impl GitHubRepository {
    /// Opens the pull request. Another client may open one for the branch between the list and
    /// this call, which GitHub answers with `422`; the pull request that exists then is the
    /// answer.
    async fn create_pull(&self, pr: &NewPullRequest) -> Result<(u64, Value), ProviderError> {
        let what = format!("pull request for {}", pr.branch);
        let created = self
            .send(
                Method::Post,
                &self.path("/pulls"),
                Some(json!({
                    "title": pr.title,
                    "head": pr.branch,
                    "base": pr.base,
                    "body": pr.body,
                    "draft": pr.draft,
                })),
            )
            .await;
        match created {
            Ok(pull) => Ok((pull_number(&pull)?, pull)),
            Err(error) if error.status() == Some(422) => {
                match self.open_pull_of(&pr.branch).await {
                    Ok(Some(pull)) => Ok((pull_number(&pull)?, pull)),
                    _ => Err(failure(&error, &what)),
                }
            }
            Err(error) => Err(failure(&error, &what)),
        }
    }
}

fn failure(error: &GitHubError, what: &str) -> ProviderError {
    if error.status() == Some(404) {
        return ProviderError::NotFound {
            what: what.to_owned(),
        };
    }
    ProviderError::Failed {
        reason: error.to_string(),
    }
}

fn number(pr: &PrRef) -> Result<u64, ProviderError> {
    pr.as_str()
        .trim_start_matches('#')
        .parse()
        .map_err(|_| ProviderError::NotFound {
            what: format!("pull request {}", pr.as_str()),
        })
}

fn pull_number(pull: &Value) -> Result<u64, ProviderError> {
    pull.get("number")
        .and_then(Value::as_u64)
        .filter(|number| *number > 0)
        .ok_or_else(|| ProviderError::Failed {
            reason: "GitHub sent a pull request with no number".to_owned(),
        })
}

fn names(labels: Option<&Value>) -> Vec<String> {
    labels
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|label| label.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn head_branch(pull: &Value) -> String {
    pull.pointer("/head/ref")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn state_of(pull: &Value) -> PrState {
    if pull.get("merged").and_then(Value::as_bool) == Some(true) {
        PrState::Merged
    } else if pull.get("state").and_then(Value::as_str) == Some("closed") {
        PrState::Closed
    } else {
        PrState::Open
    }
}

fn event_of(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Approve => "APPROVE",
        Verdict::RequestChanges => "REQUEST_CHANGES",
        Verdict::Comment => "COMMENT",
    }
}

/// A review that still stands. A pending review is a draft that nobody can see, and a dismissed
/// one no longer counts.
fn review_of(review: &Value) -> Option<Review> {
    let verdict = match review.get("state").and_then(Value::as_str)? {
        "APPROVED" => Verdict::Approve,
        "CHANGES_REQUESTED" => Verdict::RequestChanges,
        "COMMENTED" => Verdict::Comment,
        _ => return None,
    };
    Some(Review {
        author: Actor::new(review.pointer("/user/login").and_then(Value::as_str)?),
        verdict,
        body: review
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    })
}

fn check_of(run: &Value) -> Option<Check> {
    let name = run.get("name").and_then(Value::as_str)?;
    let state = if run.get("status").and_then(Value::as_str) == Some("completed") {
        match run.get("conclusion").and_then(Value::as_str) {
            Some("success" | "neutral" | "skipped") => CheckState::Passed,
            _ => CheckState::Failed,
        }
    } else {
        CheckState::Pending
    };
    Some(Check {
        name: name.to_owned(),
        state,
    })
}

/// A branch name as a path: each byte that is not a letter, a digit, or one of `-._~/` becomes
/// `%XX`.
fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(name: &str, fields: &[(&str, &str)]) -> RawEvent {
        RawEvent {
            name: name.to_owned(),
            fields: fields
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    fn adapter() -> GitHubRepository {
        let client = GitHubClient::with_transport(
            crate::SecretString::new("tok_fake"),
            std::sync::Arc::new(Unreachable),
        );
        GitHubRepository::new(client, "acme", "web")
    }

    #[derive(Debug)]
    struct Unreachable;

    impl crate::http::HttpTransport for Unreachable {
        fn send(
            &self,
            _request: crate::http::HttpRequest,
        ) -> crate::http::BoxFuture<
            '_,
            Result<crate::http::HttpResponse, crate::http::TransportError>,
        > {
            Box::pin(async { Err(crate::http::TransportError::Config("no network".to_owned())) })
        }
    }

    #[test]
    fn the_table_declares_what_the_adapter_does() {
        let table = capabilities();
        for capability in [
            Capability::BranchCreate,
            Capability::PrOpen,
            Capability::PrRead,
            Capability::PrReview,
            Capability::ChecksRead,
            Capability::EventsPush,
        ] {
            assert_eq!(table.level(capability), CapabilityLevel::Native);
        }
        assert_eq!(
            table.level(Capability::Provision),
            CapabilityLevel::Unsupported
        );
    }

    #[test]
    fn pull_request_events_are_read_by_action() {
        let adapter = adapter();
        let read = |name: &str, fields: &[(&str, &str)]| {
            adapter
                .interpret(&raw(name, fields))
                .expect("a table that allows events")
        };
        let branch = "fact/7-fix".to_owned();
        assert_eq!(
            read(
                "pull_request",
                &[("action", "opened"), ("branch", "fact/7-fix")]
            ),
            Some(Event::PrOpened {
                branch: branch.clone()
            })
        );
        assert_eq!(
            read(
                "pull_request",
                &[
                    ("action", "closed"),
                    ("merged", "true"),
                    ("branch", "fact/7-fix")
                ]
            ),
            Some(Event::PrMerged {
                branch: branch.clone()
            })
        );
        assert_eq!(
            read(
                "pull_request",
                &[
                    ("action", "closed"),
                    ("merged", "false"),
                    ("branch", "fact/7-fix")
                ]
            ),
            None
        );
        assert_eq!(
            read(
                "pull_request_review",
                &[("action", "submitted"), ("branch", "fact/7-fix")]
            ),
            Some(Event::PrReviewed { branch })
        );
        assert_eq!(read("pull_request", &[("action", "opened")]), None);
        assert_eq!(read("push", &[("branch", "fact/7-fix")]), None);
    }

    #[test]
    fn a_review_that_does_not_stand_is_not_read() {
        let review = |state: &str| {
            review_of(&json!({ "state": state, "body": "x", "user": { "login": "rae" } }))
        };
        assert_eq!(
            review("APPROVED").map(|r| r.verdict),
            Some(Verdict::Approve)
        );
        assert_eq!(
            review("CHANGES_REQUESTED").map(|r| r.verdict),
            Some(Verdict::RequestChanges)
        );
        assert_eq!(
            review("COMMENTED").map(|r| r.verdict),
            Some(Verdict::Comment)
        );
        assert_eq!(review("PENDING"), None);
        assert_eq!(review("DISMISSED"), None);
    }

    #[test]
    fn a_check_run_is_pending_until_it_completes() {
        let state = |status: &str, conclusion: Value| {
            check_of(&json!({ "name": "ci", "status": status, "conclusion": conclusion }))
                .map(|check| check.state)
        };
        assert_eq!(state("queued", Value::Null), Some(CheckState::Pending));
        assert_eq!(state("in_progress", Value::Null), Some(CheckState::Pending));
        assert_eq!(
            state("completed", json!("success")),
            Some(CheckState::Passed)
        );
        assert_eq!(
            state("completed", json!("skipped")),
            Some(CheckState::Passed)
        );
        assert_eq!(
            state("completed", json!("failure")),
            Some(CheckState::Failed)
        );
        assert_eq!(
            state("completed", json!("cancelled")),
            Some(CheckState::Failed)
        );
        assert_eq!(state("completed", Value::Null), Some(CheckState::Failed));
    }

    #[test]
    fn a_pull_request_that_is_merged_is_not_just_closed() {
        let state = |value: Value| state_of(&value);
        assert_eq!(state(json!({ "state": "open" })), PrState::Open);
        assert_eq!(state(json!({ "state": "closed" })), PrState::Closed);
        assert_eq!(
            state(json!({ "state": "closed", "merged": true })),
            PrState::Merged
        );
    }

    #[test]
    fn a_branch_in_a_path_keeps_its_slashes_and_escapes_the_rest() {
        assert_eq!(encode("fact/7-fix_it.v2"), "fact/7-fix_it.v2");
        assert_eq!(encode("fact/a b#c"), "fact/a%20b%23c");
    }

    #[test]
    fn a_reference_that_is_not_a_number_names_no_pull_request() {
        assert!(matches!(
            number(&PrRef::new("pr-x")),
            Err(ProviderError::NotFound { .. })
        ));
        assert_eq!(number(&PrRef::new("#12")).ok(), Some(12));
        assert_eq!(number(&PrRef::new("12")).ok(), Some(12));
    }
}
