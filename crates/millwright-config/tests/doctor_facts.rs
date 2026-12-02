//! The facts that `mw doctor` reads from a resolved factory: secret references, the limits that
//! the team set, and the providers that push with their own GitHub identity.

use millwright_config::capability::{Support, pushes_with_own_identity, set_limits};
use millwright_config::references::{RefKind, RefScope, SecretRef, references};
use millwright_config::{SourceFile, resolve};

fn file(path: &str, text: &str) -> SourceFile {
    SourceFile {
        path: format!(".millwright/agents/{path}"),
        text: text.to_owned(),
    }
}

const FACTORY: &str = "---
version: 1
name: demo
security:
  accept:
    - rule: MW-S014
      reason: \"The docs server token is shared by every repository.\"
      expires: 2099-12-31
defaults:
  limits: { timeout: 20m }
---
Shared settings.
";

const PLANNER: &str = "---
description: Write a spec.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: MW_ANTHROPIC_API_KEY }
trigger: intake
hooks:
  before:
    - run: ./scripts/preflight.sh
      env:
        API_TOKEN: { secret: MW_PREFLIGHT_TOKEN, scope: org }
        REGION: { variable: MW_REGION }
        LOCAL_ONLY: { env: LOCAL_ONLY }
mcp-servers:
  - name: docs
    url: https://example.com/mcp
    headers:
      Authorization: { secret: MW_DOCS_TOKEN, scope: org-all }
limits: { max-turns: 40, budget: 5usd, cooldown: 5m }
---
Write the spec for {{ item.title }}.
";

const BUILDER: &str = "---
description: Build it.
provider: cursor
auth:
  api-key: { secret: MW_CURSOR_API_KEY }
trigger: planner.done
outputs:
  open-pr: { max: 1 }
approval:
  after: { wait-for: pr-merged }
limits: { timeout: 10m }
---
Build it for {{ item.title }}.
";

fn resolved() -> millwright_config::Resolved {
    let resolved = resolve(&[
        file("_factory.md", FACTORY),
        file("planner.md", PLANNER),
        file("builder.md", BUILDER),
    ]);
    let ids: Vec<_> = resolved
        .report
        .findings
        .iter()
        .map(|finding| finding.code().id)
        .collect();
    assert!(ids.is_empty(), "the factory must be valid: {ids:?}");
    resolved
}

fn reference(kind: RefKind, name: &str, scope: RefScope) -> SecretRef {
    SecretRef {
        kind,
        name: name.to_owned(),
        scope,
    }
}

#[test]
fn references_are_found_in_auth_hook_env_and_mcp_headers() {
    let resolved = resolved();
    let planner = resolved
        .agents
        .iter()
        .find(|agent| agent.id == "planner")
        .expect("planner resolves");
    assert_eq!(
        references(planner),
        [
            reference(
                RefKind::Secret,
                "MW_ANTHROPIC_API_KEY",
                RefScope::Unspecified
            ),
            reference(RefKind::Secret, "MW_DOCS_TOKEN", RefScope::OrgAll),
            reference(RefKind::Secret, "MW_PREFLIGHT_TOKEN", RefScope::Org),
            reference(RefKind::Variable, "MW_REGION", RefScope::Unspecified),
        ],
        "the `env` form is for local runs and is not listed"
    );
}

#[test]
fn an_agent_without_references_has_none() {
    let resolved = resolve(&[file(
        "solo.md",
        "---\ndescription: Solo.\nprovider: claude-code-action\ntrigger: intake\n---\nDo it for {{ item.title }}.\n",
    )]);
    let solo = resolved.agents.first().expect("solo resolves");
    assert_eq!(references(solo), []);
}

#[test]
fn set_limits_list_what_the_team_wrote_and_how_far_the_provider_enforces_it() {
    let resolved = resolved();
    let limits = |id: &str| {
        let agent = resolved
            .agents
            .iter()
            .find(|agent| agent.id == id)
            .expect("agent resolves");
        set_limits(agent)
            .into_iter()
            .map(|limit| (limit.name, limit.support))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        limits("planner"),
        [
            ("timeout".to_owned(), Some(Support::Native)),
            ("max-turns".to_owned(), Some(Support::Native)),
            ("budget".to_owned(), Some(Support::Native)),
            ("cooldown".to_owned(), None),
        ]
    );
    assert_eq!(
        limits("builder"),
        [("timeout".to_owned(), Some(Support::Emulated))],
        "built-in defaults are not limits that the team set"
    );
}

#[test]
fn a_limit_that_the_provider_cannot_enforce_is_listed_as_unsupported() {
    let resolved = resolve(&[file(
        "builder.md",
        "---\ndescription: Build it.\nprovider: cursor\ntrigger: intake\noutputs:\n  open-pr: { max: 1 }\nlimits: { max-turns: 10, budget: none }\n---\nBuild it for {{ item.title }}.\n",
    )]);
    let ids: Vec<_> = resolved
        .report
        .findings
        .iter()
        .map(|finding| finding.code().id)
        .collect();
    assert!(
        ids.contains(&"MW0415"),
        "validate rejects it before doctor runs: {ids:?}"
    );
    let builder = resolved.agents.first().expect("builder still resolves");
    let limits: Vec<_> = set_limits(builder)
        .into_iter()
        .map(|limit| (limit.name, limit.support))
        .collect();
    assert_eq!(
        limits,
        [("max-turns".to_owned(), Some(Support::Unsupported))],
        "`none` is not a limit"
    );
}

#[test]
fn only_providers_with_their_own_identity_can_trip_s017() {
    assert!(pushes_with_own_identity("cursor"));
    assert!(pushes_with_own_identity("claude-cloud"));
    assert!(!pushes_with_own_identity("claude-code-action"));
}
