//! The GitHub identity the factory acts as (`docs/specs/0010-github-identity-broker.md`,
//! `docs/specs/0006-identity-and-secrets.md`).
//!
//! By default, a factory uses the Liatrio-hosted public `millwright` GitHub App backed by an
//! OIDC token broker (`mode: liatrio`). Broker URL, OIDC audience, app slug, and GitHub
//! environment are config values rather than separate code paths so a self-hosted broker can be
//! pointed to with no redesign.

use std::collections::BTreeMap;

use crate::node::{Entry, Node};

/// Default public GitHub App slug owned by Liatrio.
pub const DEFAULT_APP_SLUG: &str = "millwright";

/// Default Liatrio-hosted OIDC token broker URL (and default OIDC audience).
pub const DEFAULT_BROKER_URL: &str = "https://broker.millwright.liatr.io";

/// Default GitHub environment that broker-authenticated and `claude-managed` jobs run in.
pub const DEFAULT_AGENT_ENVIRONMENT: &str = "mw-agents";

/// What kind of GitHub identity `identities.github` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityKind {
    /// Public `millwright` GitHub App + OIDC token broker (`mode: liatrio`, the default).
    Liatrio,
    /// The job's own `GITHUB_TOKEN` (`mode: actions-token` or `kind: actions-token`).
    ActionsToken,
}

/// The `identities.github` block, with Liatrio-hosted defaults for any omitted value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityShape {
    /// The mode (`Liatrio` by default).
    pub kind: IdentityKind,
    /// GitHub App slug (`identities.github.app`, default `"millwright"`).
    pub app: String,
    /// OIDC token broker URL (`identities.github.broker-url`).
    pub broker_url: String,
    /// OIDC `aud` claim sent to GitHub Actions (`identities.github.audience`, defaults to `broker_url`).
    pub audience: String,
    /// GitHub deployment environment (`identities.github.environment`, default `"mw-agents"`).
    pub environment: String,
}

impl IdentityShape {
    /// Whether this factory exchanges GitHub Actions OIDC tokens with the broker.
    #[must_use]
    pub const fn uses_broker(&self) -> bool {
        matches!(self.kind, IdentityKind::Liatrio)
    }

    /// URL where a repository owner installs this GitHub App.
    #[must_use]
    pub fn install_url(&self) -> String {
        format!("https://github.com/apps/{}/installations/new", self.app)
    }

    /// GitHub login of the app's bot user (`<app>[bot]`), or `github-actions[bot]` in
    /// `actions-token` mode.
    #[must_use]
    pub fn bot_login(&self) -> String {
        if self.kind == IdentityKind::ActionsToken {
            "github-actions[bot]".to_owned()
        } else {
            format!("{}[bot]", self.app)
        }
    }
}

/// The identity of a factory, defaulting to the Liatrio-hosted `millwright` app and broker.
#[must_use]
pub fn identity(entries: &[Entry], _factory_name: Option<&str>) -> IdentityShape {
    let block = block(entries);
    let text = |key: &str| {
        block.iter().find_map(|entry| match &entry.value.value {
            Node::Text(text) if entry.key.value == key && !text.trim().is_empty() => {
                Some(text.trim().to_owned())
            }
            _ => None,
        })
    };
    let mode = text("mode").or_else(|| text("kind"));
    let kind = match mode.as_deref() {
        Some("actions-token") => IdentityKind::ActionsToken,
        _ => IdentityKind::Liatrio,
    };
    let app = text("app").unwrap_or_else(|| DEFAULT_APP_SLUG.to_owned());
    let broker_url = text("broker-url").unwrap_or_else(|| DEFAULT_BROKER_URL.to_owned());
    let audience = text("audience").unwrap_or_else(|| broker_url.clone());
    let environment = text("environment").unwrap_or_else(|| DEFAULT_AGENT_ENVIRONMENT.to_owned());
    IdentityShape {
        kind,
        app,
        broker_url,
        audience,
        environment,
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
