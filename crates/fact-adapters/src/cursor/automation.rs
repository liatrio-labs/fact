//! Cursor automation mode: the settings a person enters in Cursor, the result comment the agent
//! leaves, and the digest that shows the automation runs the prompt in the lock.
//!
//! fact cannot create or read a Cursor Automation. It prints the settings, and the agent echoes the
//! digest of the prompt it was given in its result, so a prompt that was edited in Cursor, or not
//! updated after the agent file changed, fails the stage. See
//! `docs/specs/0004-providers.md#cursor-automation-mode`.

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::{ResultError, extract_result};
use crate::capability::{Capability, CapabilityLevel, CapabilitySet, ProviderKind};
use fact_run::automation::{STALE_REASON, run_marker};
use fact_run::outputs::{self, ResultDocument};

/// The prefix of the line that carries the digest of the prompt.
pub const DIGEST_PREFIX: &str = "fact:prompt sha256:";

/// The GitHub logins of Cursor's integration, whose comments count as the automation's result.
pub const AUTHOR_LOGINS: [&str; 2] = ["cursor[bot]", "cursor"];

/// Whether `login` is Cursor's integration.
#[must_use]
pub fn is_author(login: &str) -> bool {
    AUTHOR_LOGINS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(login))
}

/// The key of the digest in the result document.
pub const DIGEST_KEY: &str = "prompt_digest";

/// The digest of a prompt body: `sha256:` and the lowercase hex of the SHA-256 of the body with
/// surrounding whitespace removed.
#[must_use]
pub fn prompt_digest(body: &str) -> String {
    let hash = Sha256::digest(body.trim().as_bytes());
    let mut text = String::from("sha256:");
    for byte in hash {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// The settings to enter in Cursor for one stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The name of the automation.
    pub name: String,
    /// The label whose change fires the automation.
    pub trigger: String,
    /// The repository the automation works in.
    pub repository: String,
    /// The prompt text: the body with static values only, then the instructions for the result.
    pub prompt: String,
    /// The digest that the result must echo.
    pub digest: String,
}

/// The settings for the agent `agent` of `factory`, from its body already rendered with static
/// values only.
#[must_use]
pub fn settings(factory: &str, agent: &str, repository: &str, body: &str) -> Settings {
    let digest = prompt_digest(body);
    let prompt = format!(
        "{}\n\nWhen you finish, post one comment on the task (the issue)\n\
         that ends with a fenced json block holding your result:\n\
         {{\"outcome\": ..., \"summary\": ...,\n\
         \"writes\": [...],\n\
         \"{DIGEST_KEY}\": \"{digest}\"}}\n\n{DIGEST_PREFIX}{}",
        body.trim(),
        digest.trim_start_matches("sha256:"),
    );
    Settings {
        name: format!("fact {factory} {agent}"),
        trigger: format!("Issue label changed: {}", run_marker(agent)),
        repository: repository.to_owned(),
        prompt,
        digest,
    }
}

/// The settings as the text `fact apply` prints for a person to enter in Cursor.
#[must_use]
pub fn render_settings(settings: &Settings) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "Cursor automation: {}", settings.name);
    let _ = writeln!(text, "  Trigger:    {}", settings.trigger);
    let _ = writeln!(text, "  Repository: {}", settings.repository);
    let _ = writeln!(text, "  Run as:     a service account");
    let _ = writeln!(text, "  Prompt:");
    for line in settings.prompt.lines() {
        if line.is_empty() {
            text.push('\n');
        } else {
            let _ = writeln!(text, "    {line}");
        }
    }
    text
}

/// What the agent left in its result comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationResult {
    /// The result document, as in API mode.
    pub document: ResultDocument,
    /// The digest the agent echoed, when it did.
    pub digest: Option<String>,
}

/// Why a comment is not a usable result.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CommentError {
    /// The comment does not end with a fenced JSON block.
    #[error(transparent)]
    Result(#[from] ResultError),
    /// The block is not a result document.
    #[error("the result is not valid: {0}")]
    Document(String),
}

/// Reads the result from the comment of the agent, which ends with a fenced JSON block. The
/// digest is the `prompt_digest` of the block, or else the `fact:prompt` line of the comment.
///
/// # Errors
///
/// The comment has no result block, or the block is not a result document.
pub fn parse_result_comment(body: &str) -> Result<AutomationResult, CommentError> {
    let value = extract_result(body)?;
    let digest = value
        .get(DIGEST_KEY)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| digest_line(body));
    let document = outputs::parse(&value.to_string())
        .map_err(|error| CommentError::Document(format!("{error:?}")))?;
    Ok(AutomationResult { document, digest })
}

fn digest_line(body: &str) -> Option<String> {
    body.lines()
        .find_map(|line| line.trim().strip_prefix(DIGEST_PREFIX))
        .map(|hex| format!("sha256:{}", hex.trim()))
}

/// The automation runs a prompt other than the one in the lock.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("{}: the automation for `{agent}` {detail}", STALE_REASON)]
pub struct Stale {
    /// The agent whose automation is stale.
    pub agent: String,
    /// What was seen, and what to update.
    pub detail: String,
}

impl Stale {
    /// The failure reason of the stage.
    #[must_use]
    pub const fn reason(&self) -> &'static str {
        STALE_REASON
    }
}

/// Checks the digest the agent echoed against the one in the lock.
///
/// # Errors
///
/// The agent echoed no digest, or a different one.
pub fn check_digest(agent: &str, expected: &str, echoed: Option<&str>) -> Result<(), Stale> {
    match echoed {
        Some(found) if found == expected => Ok(()),
        Some(found) => Err(Stale {
            agent: agent.to_owned(),
            detail: format!(
                "ran the prompt {found}, but the lock has {expected}; update the prompt in \
                 Cursor to the one `fact apply` prints"
            ),
        }),
        None => Err(Stale {
            agent: agent.to_owned(),
            detail: format!(
                "did not echo the prompt digest {expected}; update the prompt in Cursor to the \
                 one `fact apply` prints"
            ),
        }),
    }
}

/// The capability table of automation mode.
#[must_use]
pub fn capabilities() -> CapabilitySet {
    let declared = Capability::for_kind(ProviderKind::Agents).map(|capability| {
        let level = match capability {
            Capability::Provision => CapabilityLevel::Manual,
            Capability::DriftRead
            | Capability::Dispatch
            | Capability::DispatchIdempotent
            | Capability::Status
            | Capability::Cancel
            | Capability::LimitsTimeout => CapabilityLevel::Emulated,
            _ => CapabilityLevel::Unsupported,
        };
        (capability, level)
    });
    CapabilitySet::new(ProviderKind::Agents, declared).unwrap_or_else(|_| {
        CapabilitySet::uniform(ProviderKind::Agents, CapabilityLevel::Unsupported)
    })
}

#[cfg(test)]
mod tests;
