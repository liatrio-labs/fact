//! The adapter capability tables that `fact validate` checks: which limits a provider enforces
//! (`docs/specs/0004-providers.md`), and which providers are built into this fact.

use std::ops::Range;

use fact_diag::{Diagnostic, codes};

use crate::agent::AgentFile;
use crate::factory::FactoryFile;
use crate::graph::output_entry;
use crate::identity::{IdentityKind, identity};
use crate::inherit::{EffectiveAgent, Layer, Plain, Setting, Value};
use crate::node::Node;
use crate::shape::key_range;
use crate::source::Source;
use crate::targets;

/// How far a provider enforces a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// The vendor enforces it.
    Native,
    /// fact enforces it with a deadline or with checks on reported usage.
    Emulated,
    /// Nothing enforces it.
    Unsupported,
}

/// The providers built into this fact.
pub const PROVIDERS: &[&str] = &["claude-managed", "claude-code-action", "cursor"];
const LATER_PROVIDERS: &[&str] = &["claude-cloud", "devin", "copilot", "codex"];

/// How far `provider` enforces `limit`. `None` for a limit that fact enforces itself, such as
/// `cooldown`, or a provider that is not built in.
#[must_use]
pub fn limit_support(provider: &str, limit: &str) -> Option<Support> {
    match (provider, limit) {
        ("claude-code-action", "timeout" | "max-turns" | "budget")
        | ("claude-managed", "budget") => Some(Support::Native),
        ("cursor" | "claude-managed", "timeout") => Some(Support::Emulated),
        ("cursor", "max-turns" | "budget") | ("claude-managed", "max-turns") => {
            Some(Support::Unsupported)
        }
        _ => None,
    }
}

/// The providers that push to GitHub with their own identity, not the factory's. Whether they
/// can push workflow changes is `OPEN (Q-VENDOR-WORKFLOWS)`, so until it is answered each one is
/// treated as able to (`docs/specs/0007-security.md`, lint `MW-S017`).
const PUSHES_WITH_OWN_IDENTITY: &[&str] = &["cursor", "claude-cloud"];

/// Whether `provider` pushes to GitHub with its own identity.
#[must_use]
pub fn pushes_with_own_identity(provider: &str) -> bool {
    PUSHES_WITH_OWN_IDENTITY.contains(&provider)
}

/// A limit that the team set for an agent, with the support of the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetLimit {
    /// The key under `limits`.
    pub name: String,
    /// The support, or `None` for a limit that fact enforces itself.
    pub support: Option<Support>,
}

/// The limits that the team set for `effective`: built-in defaults and `none` are left out.
#[must_use]
pub fn set_limits(effective: &EffectiveAgent) -> Vec<SetLimit> {
    let provider = match effective.get("provider").map(|setting| &setting.value) {
        Some(Value::Plain(value)) => value.to_string(),
        _ => String::new(),
    };
    let Some(Value::Map(limits)) = effective.get("limits").map(|setting| &setting.value) else {
        return Vec::new();
    };
    limits
        .iter()
        .filter(|limit| limit.origin.layer != Layer::Builtin && !is_none(&limit.value))
        .map(|limit| SetLimit {
            name: limit.key.clone(),
            support: limit_support(&provider, &limit.key),
        })
        .collect()
}

/// Checks the provider and the limits of one agent after inheritance. Built-in defaults are
/// not reported: only a limit that the team set can be a mistake.
#[must_use]
pub fn check(
    agent: &AgentFile,
    factory: Option<&FactoryFile>,
    effective: &EffectiveAgent,
) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    let Some(provider) = effective.get("provider") else {
        return findings;
    };
    let name = match &provider.value {
        Value::Plain(value) => value.to_string(),
        Value::Map(_) => String::new(),
    };
    if !PROVIDERS.contains(&name.as_str()) {
        if let Some(source) = source_of(&provider.origin.layer, agent, factory) {
            findings.push(unknown_provider(
                source,
                &name,
                provider.origin.range.clone(),
            ));
        }
        return findings;
    }

    let Some(limits) = effective.get("limits") else {
        return findings;
    };
    let Value::Map(limits) = &limits.value else {
        return findings;
    };
    for limit in limits {
        if limit.origin.layer == Layer::Builtin || is_none(&limit.value) {
            continue;
        }
        if limit_support(&name, &limit.key) != Some(Support::Unsupported) {
            continue;
        }
        let Some(source) = source_of(&limit.origin.layer, agent, factory) else {
            continue;
        };
        findings.push(
            source
                .finding(
                    &codes::MW0415,
                    format!("`{name}` cannot enforce `limits.{}`", limit.key),
                    limit.origin.range.clone(),
                )
                .help(format!(
                    "remove `{}`, or choose a provider that enforces it; `claude-code-action` enforces every limit",
                    limit.key
                )),
        );
    }
    findings
}

/// `MW0416` for token-only mode (`identities.github.kind: actions-token`). The job's own token
/// cannot read the Projects of an organization, and a pull request that it opens or pushes does
/// not start the workflows that check it, so a factory cannot use a Projects field, the
/// `set-status` hook, the `ci-green` check, or the `ci-logs` context.
#[must_use]
pub fn token_only(
    agents: &[AgentFile],
    effective: &[EffectiveAgent],
    factory: Option<&FactoryFile>,
) -> Vec<Diagnostic> {
    let entries = factory.map_or(&[][..], |file| file.entries.as_slice());
    if identity(entries, None).kind != IdentityKind::ActionsToken {
        return Vec::new();
    }
    let mut findings = Vec::new();
    if let Some(factory) = factory {
        findings.extend(project_field(factory));
        findings.extend(several_repositories(factory));
    }
    for (agent, settings) in agents.iter().zip(effective) {
        findings.extend(agent_needs(agent, factory, settings));
    }
    findings
}

fn several_repositories(factory: &FactoryFile) -> Option<Diagnostic> {
    if targets::read(&factory.entries).len() < 2 {
        return None;
    }
    let repos = factory
        .section("repository")
        .iter()
        .find(|entry| entry.key.value == "repos")?;
    Some(
        factory
            .source
            .finding(
                &codes::MW0416,
                "`repository.repos` lists several repositories, and token-only mode works in one",
                key_range(&factory.source, repos),
            )
            .note("the job's own `GITHUB_TOKEN` reads and writes only the repository that runs it, so the forwarding jobs cannot reach the home repository or the other targets")
            .help("list one repository, or set `identities.github.mode: liatrio`"),
    )
}

fn project_field(factory: &FactoryFile) -> Option<Diagnostic> {
    let project_tool = factory
        .entries
        .iter()
        .find(|entry| entry.key.value == "project-tool")?;
    let Node::Map(inner) = &project_tool.value.value else {
        return None;
    };
    let marker = inner.iter().find(|entry| {
        entry.key.value == "stage-marker"
            && matches!(&entry.value.value, Node::Text(text) if text == "project-field")
    })?;
    Some(
        factory
            .source
            .finding(
                &codes::MW0416,
                "`stage-marker: project-field` needs a Projects field, and token-only mode cannot reach Projects",
                crate::shape::key_range(&factory.source, marker),
            )
            .note("the job's own `GITHUB_TOKEN` cannot read or write an organization Project")
            .help("remove `stage-marker: project-field`, or set `identities.github.mode: liatrio`"),
    )
}

fn agent_needs(
    agent: &AgentFile,
    factory: Option<&FactoryFile>,
    effective: &EffectiveAgent,
) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    if let Some(Setting {
        value: Value::Map(phases),
        ..
    }) = effective.get("hooks")
    {
        for phase in phases {
            let Value::Plain(Plain::List(actions)) = &phase.value else {
                continue;
            };
            for action in actions {
                let Plain::Map(pairs) = action else { continue };
                for (key, value) in pairs {
                    let wanted = match (key.as_str(), value) {
                        ("set-status", _) => {
                            Some(("the `set-status` hook", "writes a Projects field"))
                        }
                        ("check", Plain::Text(name)) if name == "ci-green" => Some((
                            "the `ci-green` check",
                            "waits for checks that a pull request opened with `GITHUB_TOKEN` never starts",
                        )),
                        _ => None,
                    };
                    let Some((what, why)) = wanted else { continue };
                    let Some(source) = source_of(&phase.origin.layer, agent, factory) else {
                        continue;
                    };
                    findings.push(unavailable(
                        source,
                        agent,
                        what,
                        why,
                        phase.origin.range.clone(),
                    ));
                }
            }
        }
    }
    if let Some(context) = effective.get("context")
        && let Value::Plain(Plain::List(items)) = &context.value
        && items
            .iter()
            .any(|item| matches!(item, Plain::Text(text) if text == "ci-logs"))
        && let Some(source) = source_of(&context.origin.layer, agent, factory)
    {
        findings.push(unavailable(
            source,
            agent,
            "the `ci-logs` context",
            "reads the logs of checks that a pull request opened with `GITHUB_TOKEN` never starts",
            context.origin.range.clone(),
        ));
    }
    findings
}

fn unavailable(
    source: &Source,
    agent: &AgentFile,
    what: &str,
    why: &str,
    range: Range<usize>,
) -> Diagnostic {
    source
        .finding(
            &codes::MW0416,
            format!(
                "`{}` uses {what}, which token-only mode cannot provide",
                agent.id
            ),
            range,
        )
        .note(format!("it {why}"))
        .help("remove it, or set `identities.github.mode: liatrio`")
}

/// What an agent needs from its provider, which `MW0411` rejects when the provider cannot give
/// it: a Cursor agent needs an `open-pr` output, and Cursor cannot restrict `tools`.
#[must_use]
pub fn needs(
    agent: &AgentFile,
    factory: Option<&FactoryFile>,
    effective: &EffectiveAgent,
) -> Vec<Diagnostic> {
    let mut findings = Vec::new();
    let Some(provider) = effective.get("provider") else {
        return findings;
    };
    let Value::Plain(Plain::Text(name)) = &provider.value else {
        return findings;
    };
    if name == "claude-managed" {
        return managed_tools(agent, factory, effective);
    }
    if name != "cursor" {
        return findings;
    }

    let cursor_automations = factory.is_some_and(|file| {
        matches!(
            crate::plan::text_in(&file.entries, &["events", "provider"]).as_deref(),
            Some("cursor-automations" | "cursor")
        )
    });
    if !cursor_automations && output_entry(agent, "open-pr").is_none() {
        let range = agent
            .entries
            .iter()
            .find(|entry| entry.key.value == "outputs")
            .map_or_else(
                || provider.origin.range.clone(),
                |entry| key_range(&agent.source, entry),
            );
        let file = agent.source.path.rsplit('/').next().unwrap_or_default();
        if let Some(source) = source_of(&Layer::Agent, agent, factory) {
            findings.push(
                source
                    .finding(
                        &codes::MW0411,
                        format!("`cursor` agent `{}` has no `open-pr` output", agent.id),
                        range,
                    )
                    .note("a Cursor agent can always push to its `fact/` branch, and fact cannot stop it, so the push must be a declared write")
                    .help(format!(
                        "add `outputs: {{ open-pr: {{ max: 1 }} }}` to `{file}`, or choose `claude-code-action`"
                    )),
            );
        }
    }

    if let Some(tools) = effective.get("tools")
        && matches!(tools.origin.layer, Layer::Agent | Layer::Profile(_))
        && let Some(source) = source_of(&tools.origin.layer, agent, factory)
    {
        findings.push(
            source
                .finding(
                    &codes::MW0411,
                    "`cursor` cannot restrict `tools`",
                    tools.origin.range.clone(),
                )
                .note("the Cloud Agents API has no tool allowlist")
                .help("remove `tools`, or choose `claude-code-action`, which can restrict tools"),
        );
    }
    findings
}

/// The tools a `claude-managed` stage may list: the read-only ones, and for a stage with an
/// `open-pr` output also the ones that run commands and change files. The web tools are never
/// enabled.
const MANAGED_READ_ONLY: &[&str] = &["read", "glob", "grep"];
const MANAGED_CODE: &[&str] = &["read", "glob", "grep", "bash", "write", "edit", "multiedit"];

fn managed_tools(
    agent: &AgentFile,
    factory: Option<&FactoryFile>,
    effective: &EffectiveAgent,
) -> Vec<Diagnostic> {
    let Some(tools) = effective.get("tools") else {
        return Vec::new();
    };
    let Some(source) = source_of(&tools.origin.layer, agent, factory) else {
        return Vec::new();
    };
    let listed: Vec<String> = match &tools.value {
        Value::Plain(Plain::List(items)) => items
            .iter()
            .filter_map(|item| match item {
                Plain::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect(),
        Value::Plain(Plain::Text(text)) => vec![text.clone()],
        _ => return Vec::new(),
    };
    let changes_code = output_entry(agent, "open-pr").is_some();
    let allowed = if changes_code {
        MANAGED_CODE
    } else {
        MANAGED_READ_ONLY
    };
    let refused: Vec<String> = listed
        .iter()
        .filter(|tool| {
            let base: String = tool
                .split('(')
                .next()
                .unwrap_or_default()
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_lowercase();
            !allowed.contains(&base.as_str())
        })
        .cloned()
        .collect();
    if refused.is_empty() {
        return Vec::new();
    }
    let why = if changes_code {
        "a `claude-managed` stage never gets the web tools"
    } else {
        "a `claude-managed` stage without an `open-pr` output is read-only: it gets `Read`, `Glob`, and `Grep`"
    };
    vec![
        source
            .finding(
                &codes::MW0411,
                format!(
                    "`claude-managed` agent `{}` cannot have {}",
                    agent.id,
                    refused
                        .iter()
                        .map(|tool| format!("`{tool}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                tools.origin.range.clone(),
            )
            .note(why)
            .help("remove them from `tools`"),
    ]
}

pub(crate) fn source_of<'a>(
    layer: &Layer,
    agent: &'a AgentFile,
    factory: Option<&'a FactoryFile>,
) -> Option<&'a Source> {
    match layer {
        Layer::Agent => Some(&agent.source),
        Layer::Defaults | Layer::Profile(_) => factory.map(|factory| &factory.source),
        Layer::Builtin => None,
    }
}

fn is_none(value: &Value) -> bool {
    matches!(value, Value::Plain(crate::inherit::Plain::Text(text)) if text == "none")
}

fn unknown_provider(source: &Source, name: &str, range: Range<usize>) -> Diagnostic {
    let summary = if LATER_PROVIDERS.contains(&name) {
        format!("`{name}` is not built into this version of fact")
    } else {
        format!("`{name}` is not an adapter")
    };
    source
        .finding(&codes::MW0424, summary, range)
        .help(format!("use one of: {}", PROVIDERS.join(", ")))
}
