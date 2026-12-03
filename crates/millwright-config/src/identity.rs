//! The GitHub identity the factory acts as, and the permissions its app needs
//! (`docs/specs/0006-identity-and-secrets.md`, "GitHub adapter: the factory GitHub App").
//!
//! The permissions are computed from the files, never taken from a template: an app that never
//! opens a pull request does not get `pull_requests: write`, and a factory with no `set-status`
//! hook and no Projects field gets no project permission.

use std::collections::BTreeMap;

use crate::node::{Entry, Node};

/// What kind of identity `identities.github` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityKind {
    /// A GitHub App that mw creates, or that already exists.
    GithubApp,
    /// The job's own token. It cannot start the next stage, so the factory loses chaining.
    ActionsToken,
}

/// The `identities.github` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityShape {
    /// The kind.
    pub kind: IdentityKind,
    /// The name of the app: `identities.github.name`, or the default.
    pub name: String,
    /// `identities.github.existing`: the app is not created by mw.
    pub existing: bool,
    /// `identities.github.shared`: one app shared by many repositories, owned by someone else.
    pub shared: bool,
}

impl IdentityShape {
    /// Whether mw may change the app (create it, and set its keys and variables).
    #[must_use]
    pub const fn mw_manages_app(&self) -> bool {
        !self.existing && !self.shared
    }
}

/// The identity of a factory with no `identities` block, named after the factory.
#[must_use]
pub fn identity(entries: &[Entry], factory_name: Option<&str>) -> IdentityShape {
    let block = block(entries);
    let text = |key: &str| {
        block.iter().find_map(|entry| match &entry.value.value {
            Node::Text(text) if entry.key.value == key => Some(text.clone()),
            _ => None,
        })
    };
    let flag = |key: &str| {
        block.iter().any(|entry| {
            entry.key.value == key
                && matches!(
                    &entry.value.value,
                    Node::Other(serde_json::Value::Bool(true)) | Node::Map(_)
                )
        })
    };
    let kind = match text("kind").as_deref() {
        Some("actions-token") => IdentityKind::ActionsToken,
        _ => IdentityKind::GithubApp,
    };
    let shared = flag("shared");
    IdentityShape {
        kind,
        name: text("name").unwrap_or_else(|| default_name(factory_name)),
        existing: flag("existing") || shared,
        shared,
    }
}

fn block(entries: &[Entry]) -> &[Entry] {
    named_block(entries, "github")
}

fn named_block<'a>(entries: &'a [Entry], name: &str) -> &'a [Entry] {
    let Some(identities) = entries.iter().find(|entry| entry.key.value == "identities") else {
        return &[];
    };
    let Node::Map(inner) = &identities.value.value else {
        return &[];
    };
    match inner
        .iter()
        .find(|entry| entry.key.value == name)
        .map(|entry| &entry.value.value)
    {
        Some(Node::Map(block)) => block,
        _ => &[],
    }
}

/// The GitHub environment that `claude-managed` agent jobs run in by default.
pub const DEFAULT_AGENT_ENVIRONMENT: &str = "mw-agents";

/// The `identities.anthropic` block: how `claude-managed` agent jobs reach the Claude API with
/// workload identity federation. None of these ids is a secret; `mw apply` stores them as
/// Actions variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnthropicShape {
    /// `environment`: the GitHub environment of the agent jobs, which the OIDC subject names.
    pub environment: String,
    /// `federation-rule`: `fdrl_...`.
    pub federation_rule: Option<String>,
    /// `organization`: the organization UUID.
    pub organization: Option<String>,
    /// `workspace`: `wrkspc_...`, for a rule that spans several workspaces.
    pub workspace: Option<String>,
    /// `service-account`: `svac_...`, for a rule that targets several service accounts.
    pub service_account: Option<String>,
}

impl Default for AnthropicShape {
    fn default() -> Self {
        Self {
            environment: DEFAULT_AGENT_ENVIRONMENT.to_owned(),
            federation_rule: None,
            organization: None,
            workspace: None,
            service_account: None,
        }
    }
}

/// The `identities.anthropic` block, with defaults for what it does not say.
#[must_use]
pub fn anthropic(entries: &[Entry]) -> AnthropicShape {
    let block = named_block(entries, "anthropic");
    let text = |key: &str| {
        block.iter().find_map(|entry| match &entry.value.value {
            Node::Text(text) if entry.key.value == key && !text.trim().is_empty() => {
                Some(text.trim().to_owned())
            }
            _ => None,
        })
    };
    AnthropicShape {
        environment: text("environment").unwrap_or_else(|| DEFAULT_AGENT_ENVIRONMENT.to_owned()),
        federation_rule: text("federation-rule"),
        organization: text("organization"),
        workspace: text("workspace"),
        service_account: text("service-account"),
    }
}

fn default_name(factory_name: Option<&str>) -> String {
    let base = factory_name.unwrap_or("millwright");
    let name = format!("{base}-factory");
    name.chars().take(MAX_APP_NAME).collect()
}

/// GitHub allows at most 34 characters in the name of an app.
pub const MAX_APP_NAME: usize = 34;

/// What the factory needs from the app: permission scope to level (`read` or `write`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Needs {
    levels: BTreeMap<String, &'static str>,
}

impl Needs {
    /// Notes that `scope` is needed at `level`. The higher level wins.
    pub fn require(&mut self, scope: &str, level: &'static str) {
        let entry = self.levels.entry(scope.to_owned()).or_insert(level);
        if rank(level) > rank(entry) {
            *entry = level;
        }
    }

    /// Notes a need written as `scope:level`, as the stages record them.
    pub fn require_pair(&mut self, pair: &str) {
        let Some((scope, level)) = pair.split_once(':') else {
            return;
        };
        let level = if level == "write" { "write" } else { "read" };
        // The permission that GitHub calls `organization_projects` is `projects` in a stage.
        let scope = if scope == "projects" {
            "organization_projects"
        } else {
            scope
        };
        self.require(scope, level);
    }

    /// The permissions, sorted by scope.
    #[must_use]
    pub fn levels(&self) -> BTreeMap<String, String> {
        self.levels
            .iter()
            .map(|(scope, level)| (scope.clone(), (*level).to_owned()))
            .collect()
    }
}

fn rank(level: &str) -> u8 {
    match level {
        "write" => 2,
        "read" => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_higher_level_wins() {
        let mut needs = Needs::default();
        needs.require("contents", "read");
        needs.require_pair("contents:write");
        needs.require("contents", "read");
        assert_eq!(needs.levels()["contents"], "write");
    }

    #[test]
    fn a_projects_need_is_the_organization_projects_permission() {
        let mut needs = Needs::default();
        needs.require_pair("projects:write");
        assert_eq!(needs.levels()["organization_projects"], "write");
        assert!(!needs.levels().contains_key("projects"));
    }
}
