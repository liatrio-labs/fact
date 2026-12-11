//! The forwarding workflow in a target repository of a factory repository: reading what is
//! there and comparing it with `fact-forward.yml` as generated. `fact plan` only reads; `fact apply`
//! opens a pull request in the target, because the target has no working tree to write to.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;

use super::{Comparison, DIRECTORY, FoundFile, Workflow, compare};
use crate::github::{GitHubClient, RepoRole};
use crate::plan::{Action, Change, Reason};

/// The name of the forwarding workflow, without `.yml`.
pub const FORWARD: &str = "fact-forward";

/// What one read of a target found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    /// The repository can be read.
    Found {
        /// What the credential may do there, when GitHub says.
        role: Option<RepoRole>,
        /// The text of `fact-forward.yml` on the default branch, or `None` when there is none.
        forward: Option<String>,
    },
    /// The repository or the file could not be read.
    Unreadable {
        /// Why, without credentials.
        reason: String,
    },
}

/// A target repository and what was read from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// `owner/name`.
    pub repository: String,
    /// What was read.
    pub read: Read,
}

#[derive(Deserialize)]
struct RawFile {
    #[serde(default)]
    content: String,
}

/// Reads the repository and its forwarding workflow. A repository that cannot be read is a
/// result, not an error, so that one bad target does not hide the others.
pub async fn read(client: &GitHubClient, owner: &str, name: &str) -> Target {
    let repository = format!("{owner}/{name}");
    let info = match client.repository(owner, name).await {
        Ok(info) => info,
        Err(error) => {
            return Target {
                repository,
                read: Read::Unreadable {
                    reason: error.to_string(),
                },
            };
        }
    };
    let path = format!("/repos/{owner}/{name}/contents/{DIRECTORY}/{FORWARD}.yml");
    let forward = match client.get_json::<RawFile>(&path).await {
        Ok(file) => {
            let packed: String = file.content.split_whitespace().collect();
            STANDARD
                .decode(packed)
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        }
        Err(error) if error.status() == Some(404) => None,
        Err(error) => {
            return Target {
                repository,
                read: Read::Unreadable {
                    reason: error.to_string(),
                },
            };
        }
    };
    Target {
        repository,
        read: Read::Found {
            role: info.permissions,
            forward,
        },
    }
}

/// The plan for one target: the forwarding workflow is created, updated, or deleted so that it
/// matches `wanted` (`None` when events are not forwarded). Every address names the target. A
/// target that cannot be read is blocked even when nothing is wanted, because a workflow that an
/// earlier apply wrote could still forward events.
#[must_use]
pub fn plan(factory: &str, target: &Target, wanted: Option<&Workflow>) -> Comparison {
    let address = |name: &str| super::address(name).in_repository(&target.repository);
    let forward = match &target.read {
        Read::Found { forward, .. } => forward,
        Read::Unreadable { reason } => {
            let mut blocked = Comparison::default();
            blocked.changes.push(Change {
                address: address(FORWARD),
                action: Action::Blocked,
                reason: Reason::Blocked,
                fields: Vec::new(),
                why: vec![format!("{} cannot be read: {reason}", target.repository)],
                help: vec![format!(
                    "check the name in `repository.repos`, and that the credential can read {}",
                    target.repository
                )],
            });
            return blocked;
        }
    };
    let found: Vec<FoundFile> = forward
        .iter()
        .map(|text| FoundFile {
            name: FORWARD.to_owned(),
            text: text.clone(),
        })
        .collect();
    let wanted: Vec<Workflow> = wanted.into_iter().cloned().collect();
    let mut comparison = compare(factory, &wanted, &found);
    comparison.not_managed.clear();
    for change in &mut comparison.changes {
        change.address = address(change.address.name());
    }
    for unchanged in &mut comparison.unchanged {
        *unchanged = address(unchanged.name());
    }
    comparison.observed = forward
        .iter()
        .map(|text| (address(FORWARD).to_string(), super::text_digest(text)))
        .collect();
    comparison
}
