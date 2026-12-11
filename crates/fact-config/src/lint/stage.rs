//! The rules that read one agent file after inheritance: `MW-S004`, `MW-S006`, `MW-S008`,
//! the agent half of `MW-S015`, `MW-S018`, and `MW-S019`.

use std::collections::BTreeSet;

use fact_diag::codes;

use super::legs::{field, has_secret};
use super::world::{Member, Raised, World, items_of, setting, text_at, text_of};
use crate::graph::{Stage, output_entry};
use crate::inherit::{Layer, Plain, Value};
use crate::node::Node;
use crate::parse::position;
use crate::policy::facts::Place;
use crate::trigger::Kind;

/// The raw events that carry the head of a pull request, which may come from a fork.
const PULL_REQUEST_EVENTS: &[&str] = &[
    "pull_request.synchronize",
    "pull_request_review.submitted",
    "check_suite.completed",
];

/// `MW-S004`. Needs the GitHub Actions adapter.
pub(super) fn untrusted_code_with_secrets(world: &World<'_>) -> Vec<Raised> {
    if !world.adapters.github_actions {
        return Vec::new();
    }
    let mut raised = Vec::new();
    for member in world.members() {
        let stage = Stage::new(member.agent, member.effective);
        let events: Vec<&str> = stage
            .triggers
            .iter()
            .filter_map(|trigger| match &trigger.kind {
                Kind::Event(name) if PULL_REQUEST_EVENTS.contains(&name.as_str()) => {
                    Some(name.as_str())
                }
                _ => None,
            })
            .collect();
        let Some(event) = events.first() else {
            continue;
        };
        let Some(hooks) = setting(member.effective, &["hooks"]) else {
            continue;
        };
        let Value::Map(phases) = &hooks.value else {
            continue;
        };
        for phase in phases {
            for action in items_of(phase) {
                let Some(Plain::Text(command)) = field(action, "run") else {
                    continue;
                };
                if !has_secret(field(action, "env")) {
                    continue;
                }
                let Some(at) = world.setting_place(hooks) else {
                    continue;
                };
                let diagnostic = world
                    .finding(
                        &codes::FACT_S004,
                        format!(
                            "the `run` hook `{command}` of `{}` has secrets, and a `{event}` event starts the stage",
                            member.agent.id
                        ),
                        &at,
                    )
                    .note("the event can come from a fork, and the hook runs in a checkout of the pull request head, so the code in it can read the secrets in `env`")
                    .help("remove the secret from the hook's `env`")
                    .help("or start the stage from a trigger that is not a pull request event");
                raised.push(agent_finding(&codes::FACT_S004, member, diagnostic));
            }
        }
    }
    raised
}

/// The `auth` keys that each provider reads.
fn credential_keys(provider: &str) -> &'static [&'static str] {
    match provider {
        "cursor" => &["api-key"],
        "claude-code-action" => &["anthropic-api-key", "claude-code-oauth-token"],
        "claude-cloud" => &["routine-token"],
        _ => &[],
    }
}

/// `MW-S006`.
pub(super) fn unused_secrets(world: &World<'_>) -> Vec<Raised> {
    let mut raised = Vec::new();
    for member in world.members() {
        let Some(provider) = text_at(member.effective, &["provider"]) else {
            continue;
        };
        let Some(auth) = setting(member.effective, &["auth"]) else {
            continue;
        };
        let Value::Map(credentials) = &auth.value else {
            continue;
        };
        let used = credential_keys(provider);
        for credential in credentials {
            if used.contains(&credential.key.as_str())
                || matches!(credential.value, Value::Plain(Plain::Null))
            {
                continue;
            }
            let Some(at) = world.setting_place(credential) else {
                continue;
            };
            let diagnostic = world
                .finding(
                    &codes::FACT_S006,
                    format!(
                        "`auth.{}` is not used by `{provider}`, the provider of `{}`",
                        credential.key, member.agent.id
                    ),
                    &at,
                )
                .note(format!("`{provider}` reads: {}", used.join(", ")))
                .help("remove the credential from this stage; a secret that a stage does not use is a secret that it can leak");
            raised.push(agent_finding(&codes::FACT_S006, member, diagnostic));
        }
    }
    raised
}

/// `MW-S008`, from the pull requests that the policy facts found.
pub(super) fn unguarded_pull_requests(world: &World<'_>) -> Vec<Raised> {
    let mut raised = Vec::new();
    for facts in &world.facts.agents {
        let Some(pull_request) = &facts.pull_request else {
            continue;
        };
        if pull_request.guarded {
            continue;
        }
        let diagnostic = world
            .finding(
                &codes::FACT_S008,
                format!(
                    "a path can end with `done` after `{}` opens a pull request, with no person to approve it",
                    facts.id
                ),
                &pull_request.at,
            )
            .note("no approval gate with `wait-for: pr-merged` or `wait-for: pr-approval` stands between the pull request and the end of the task")
            .help("add `approval.after: { wait-for: pr-merged }` to this agent, or to a stage that every path passes");
        raised.push(Raised {
            rule: &codes::FACT_S008,
            agent: Some(facts.id.clone()),
            diagnostic,
        });
    }
    raised
}

/// `MW-S015`, for the limits of an agent file that the team set to `none`.
pub(super) fn unbounded_limits(world: &World<'_>) -> Vec<Raised> {
    let mut raised = Vec::new();
    for member in world.members() {
        let Some(limits) = setting(member.effective, &["limits"]) else {
            continue;
        };
        let Value::Map(limits) = &limits.value else {
            continue;
        };
        for limit in limits {
            let unbounded =
                matches!(&limit.value, Value::Plain(Plain::Text(text)) if text == "none");
            if !unbounded || limit.origin.layer == Layer::Builtin {
                continue;
            }
            let Some(at) = world.setting_place(limit) else {
                continue;
            };
            let diagnostic = world
                .finding(
                    &codes::FACT_S015,
                    format!(
                        "`limits.{}` is `none` for `{}`, so nothing bounds it",
                        limit.key, member.agent.id
                    ),
                    &at,
                )
                .note(format!("set in {}", limit.origin.layer))
                .help("set a value; a stage with no bound can spend without limit when it loops or is steered");
            raised.push(agent_finding(&codes::FACT_S015, member, diagnostic));
        }
    }
    raised
}

/// `MW-S018`. Needs a project tool adapter that uses labels.
pub(super) fn protected_labels(world: &World<'_>) -> Vec<Raised> {
    if !world.adapters.github_issues {
        return Vec::new();
    }
    let intake = world
        .factory_text(&["project-tool", "intake", "label"])
        .map_or_else(|| "factory".to_owned(), |found| found.value);
    let prefix = world
        .factory_text(&["project-tool", "labels", "prefix"])
        .map_or_else(|| "fact:".to_owned(), |found| found.value);
    let signals = signal_labels(world);
    let mut raised = Vec::new();
    for member in world.members() {
        let Some(entry) = output_entry(member.agent, "add-labels") else {
            continue;
        };
        let Node::Map(options) = &entry.value.value else {
            continue;
        };
        let Some(labels) = options.iter().find(|option| option.key.value == "labels") else {
            continue;
        };
        let Node::List(items) = &labels.value.value else {
            continue;
        };
        for item in items {
            let Node::Text(label) = &item.value else {
                continue;
            };
            let lower = label.to_lowercase();
            let reason = if lower == intake.to_lowercase() {
                Some("it is the intake label, which starts a task")
            } else if lower.starts_with(&prefix.to_lowercase()) {
                Some("it has the prefix that fact uses for its own state")
            } else if signals.contains(&lower) {
                Some("an approval gate reads it as approve or reject")
            } else {
                None
            };
            let Some(reason) = reason else {
                continue;
            };
            let at = Place {
                path: member.agent.source.path.clone(),
                range: member.agent.source.value_range(position(&item.referenced)),
            };
            let diagnostic = world
                .finding(
                    &codes::FACT_S018,
                    format!(
                        "`{}` may add the label `{label}`, and {reason}",
                        member.agent.id
                    ),
                    &at,
                )
                .note("an agent that can add this label could start the factory, move a task, or approve its own work")
                .help("remove the label from `add-labels`");
            raised.push(agent_finding(&codes::FACT_S018, member, diagnostic));
        }
    }
    raised
}

fn signal_labels(world: &World<'_>) -> BTreeSet<String> {
    let mut labels = BTreeSet::new();
    for member in world.members() {
        for gate in ["before", "after"] {
            for key in ["approve-label", "reject-label"] {
                if let Some(label) = text_at(member.effective, &["approval", gate, "signal", key]) {
                    labels.insert(label.to_lowercase());
                }
            }
        }
    }
    labels
}

/// `MW-S019`.
pub(super) fn direct_writers(world: &World<'_>) -> Vec<Raised> {
    let mut raised = Vec::new();
    for member in world.members() {
        let Some(provider) = setting(member.effective, &["provider"]) else {
            continue;
        };
        let (name, cause) = match text_of(provider) {
            Some("cursor") => match setting(member.effective, &["adapter", "mode"]) {
                Some(mode) if text_of(mode) == Some("automation") => {
                    ("Cursor automation mode", mode)
                }
                _ => continue,
            },
            Some("claude-cloud") => ("`claude-cloud`", provider),
            _ => continue,
        };
        let Some(at) = world.setting_place(cause) else {
            continue;
        };
        let diagnostic = world
            .finding(
                &codes::FACT_S019,
                format!(
                    "`{}` uses {name}, which writes directly instead of through safe outputs",
                    member.agent.id
                ),
                &at,
            )
            .note("fact cannot check `outputs` before the write, so the allowlist does not hold for this stage")
            .help("use `mode: api`, or accept the risk under `security.accept`");
        raised.push(agent_finding(&codes::FACT_S019, member, diagnostic));
    }
    raised
}

fn agent_finding(
    rule: &'static fact_diag::CodeInfo,
    member: Member<'_>,
    diagnostic: fact_diag::Diagnostic,
) -> Raised {
    Raised {
        rule,
        agent: Some(member.agent.id.clone()),
        diagnostic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_provider_reads_its_own_credentials() {
        assert_eq!(credential_keys("cursor"), ["api-key"]);
        assert!(credential_keys("claude-code-action").contains(&"anthropic-api-key"));
        assert_eq!(credential_keys("unknown"), &[] as &[&str]);
    }

    #[test]
    fn a_server_without_secrets_has_none() {
        let server = Plain::Map(vec![(
            "url".to_owned(),
            Plain::Text("https://x".to_owned()),
        )]);
        assert!(!has_secret(field(&server, "env")));
    }
}
