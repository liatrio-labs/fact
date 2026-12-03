//! The rules that read one setting of `_factory.md`, or scan a parse tree for a key:
//! `MW-S002`, `MW-S003`, `MW-S007`, `MW-S011`, and the factory half of `MW-S015`.

use millwright_diag::codes;
use serde_json::Value as Json;

use super::world::{Found, Raised, World};
use crate::node::{Entry, Node};
use crate::parse::position;
use crate::policy::facts::Place;
use crate::shape::value_range;
use crate::source::Source;

/// The most runs per task that `MW-S015` accepts without a warning.
const MAX_RUNS_PER_ITEM: u64 = 20;

/// `MW-S002`.
pub(super) fn intake_permission(world: &World<'_>) -> Vec<Raised> {
    let Some(Found { value, at }) =
        world.factory_text(&["project-tool", "intake", "require-permission"])
    else {
        return Vec::new();
    };
    if value != "none" {
        return Vec::new();
    }
    let diagnostic = world
        .finding(
            &codes::MW_S002,
            "intake does not check who applied the label",
            &at,
        )
        .note("anyone who can apply the intake label can start a task, and every stage then reads what that person wrote")
        .help("set `require-permission: triage`, so only people who can triage issues start a task")
        .help("or accept the risk under `security.accept`, with a reason and an expiry date");
    vec![factory_wide(&codes::MW_S002, diagnostic)]
}

/// `MW-S011`.
pub(super) fn comment_sources(world: &World<'_>) -> Vec<Raised> {
    let Some(Found { value, at }) =
        world.factory_text(&["project-tool", "comments", "include-from"])
    else {
        return Vec::new();
    };
    if value != "anyone" {
        return Vec::new();
    }
    let public = world.visibility().is_public();
    let mut diagnostic = world
        .finding(
            &codes::MW_S011,
            "comments from anyone reach the agents",
            &at,
        )
        .note("anyone who can comment can write text that an agent reads as part of the task");
    if public {
        diagnostic = diagnostic
            .with_severity(millwright_diag::Severity::Error)
            .note("the repository is public, so anyone on the internet can comment");
    }
    diagnostic = diagnostic
        .help("set `include-from: collaborators`")
        .help("or accept the risk under `security.accept`, with a reason and an expiry date");
    vec![factory_wide(&codes::MW_S011, diagnostic)]
}

/// `MW-S015`, for `limits.max-runs-per-item` in `_factory.md`.
pub(super) fn run_cap(world: &World<'_>) -> Vec<Raised> {
    let Some(entry) = world.factory_entry(&["limits", "max-runs-per-item"]) else {
        return Vec::new();
    };
    let unbounded = matches!(
        &entry.value.value,
        Node::Other(Json::Number(number))
            if number.as_u64().is_some_and(|value| value > MAX_RUNS_PER_ITEM)
    );
    let Some(at) = world.factory_value(entry) else {
        return Vec::new();
    };
    if !unbounded {
        return Vec::new();
    }
    let diagnostic = world
        .finding(
            &codes::MW_S015,
            format!(
                "`limits.max-runs-per-item` is `{}`, which allows more than {MAX_RUNS_PER_ITEM} runs for one task",
                world.excerpt(&at)
            ),
            &at,
        )
        .help(format!("set a value of {MAX_RUNS_PER_ITEM} or less"));
    vec![factory_wide(&codes::MW_S015, diagnostic)]
}

/// `MW-S007`. Needs the GitHub Actions adapter.
pub(super) fn setup_actions(world: &World<'_>) -> Vec<Raised> {
    if !world.adapters.github_actions {
        return Vec::new();
    }
    let (Some(factory), Some(setup)) = (world.factory, world.factory_entry(&["events", "setup"]))
    else {
        return Vec::new();
    };
    let Node::List(steps) = &setup.value.value else {
        return Vec::new();
    };
    let mut raised = Vec::new();
    for step in steps {
        let Node::Map(entries) = &step.value else {
            continue;
        };
        let Some(uses) = entries.iter().find(|entry| entry.key.value == "uses") else {
            continue;
        };
        let Node::Text(action) = &uses.value.value else {
            continue;
        };
        if pinned(action) {
            continue;
        }
        let at = Place {
            path: factory.source.path.clone(),
            range: value_range(&factory.source, uses),
        };
        let diagnostic = world
            .finding(
                &codes::MW_S007,
                format!("`{action}` is not pinned to a full commit SHA"),
                &at,
            )
            .note("a tag or a branch can be moved to different code after you reviewed it, and the action runs in a job with the factory's permissions")
            .help("pin it to the full 40-character SHA of a commit, and keep the tag in a comment: `uses: owner/action@<sha> # v1.2.3`");
        raised.push(factory_wide(&codes::MW_S007, diagnostic));
    }
    raised
}

fn pinned(action: &str) -> bool {
    if action.starts_with("./") {
        return true;
    }
    if let Some(image) = action.strip_prefix("docker://") {
        return image
            .rsplit_once("@sha256:")
            .is_some_and(|(_, digest)| digest.len() == 64 && is_hex(digest));
    }
    action
        .rsplit_once('@')
        .is_some_and(|(_, reference)| reference.len() == 40 && is_hex(reference))
}

fn is_hex(text: &str) -> bool {
    text.chars().all(|character| character.is_ascii_hexdigit())
}

/// `MW-S003`. Needs the GitHub adapter. Looks at every key, `x-` keys and `adapter` settings
/// included, because mw never writes the setting and the rule exists for what a team adds.
pub(super) fn bot_wildcards(world: &World<'_>) -> Vec<Raised> {
    if !world.adapters.github {
        return Vec::new();
    }
    let mut raised = Vec::new();
    if let Some(factory) = world.factory {
        scan(world, &factory.source, &factory.entries, None, &mut raised);
    }
    for agent in world.agents {
        scan(
            world,
            &agent.source,
            &agent.entries,
            Some(&agent.id),
            &mut raised,
        );
    }
    raised
}

fn scan(
    world: &World<'_>,
    source: &Source,
    entries: &[Entry],
    agent: Option<&String>,
    raised: &mut Vec<Raised>,
) {
    for entry in entries {
        if allowed_bots(&entry.key.value) {
            for at in wildcards(source, entry) {
                let diagnostic = world
                    .finding(
                        &codes::MW_S003,
                        "`allowed_bots` allows every bot with a wildcard",
                        &Place {
                            path: source.path.clone(),
                            range: at,
                        },
                    )
                    .note("any GitHub App or bot account could then start a stage, and a bot is not a person who agreed to start it")
                    .help("list the bots by name");
                raised.push(Raised {
                    rule: &codes::MW_S003,
                    agent: agent.cloned(),
                    diagnostic,
                });
            }
        }
        scan_node(world, source, &entry.value.value, agent, raised);
    }
}

fn scan_node(
    world: &World<'_>,
    source: &Source,
    node: &Node,
    agent: Option<&String>,
    raised: &mut Vec<Raised>,
) {
    match node {
        Node::Map(entries) => scan(world, source, entries, agent, raised),
        Node::List(items) => {
            for item in items {
                scan_node(world, source, &item.value, agent, raised);
            }
        }
        _ => {}
    }
}

fn allowed_bots(key: &str) -> bool {
    let key = key.strip_prefix("x-").unwrap_or(key);
    let normalised: String = key
        .chars()
        .filter(|character| !matches!(character, '-' | '_'))
        .map(|character| character.to_ascii_lowercase())
        .collect();
    normalised == "allowedbots"
}

fn wildcards(source: &Source, entry: &Entry) -> Vec<std::ops::Range<usize>> {
    match &entry.value.value {
        Node::Text(text) if text.contains('*') => vec![value_range(source, entry)],
        Node::List(items) => items
            .iter()
            .filter(|item| matches!(&item.value, Node::Text(text) if text.contains('*')))
            .map(|item| source.value_range(position(&item.referenced)))
            .collect(),
        _ => Vec::new(),
    }
}

fn factory_wide(
    rule: &'static millwright_diag::CodeInfo,
    diagnostic: millwright_diag::Diagnostic,
) -> Raised {
    Raised {
        rule,
        agent: None,
        diagnostic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_sha_is_a_pin() {
        let sha = "a".repeat(40);
        assert!(pinned(&format!("actions/checkout@{sha}")));
        assert!(pinned("./.github/actions/setup"));
        assert!(!pinned("actions/checkout@v4"));
        assert!(!pinned("actions/checkout@main"));
        assert!(!pinned("actions/checkout"));
        assert!(!pinned(&format!("actions/checkout@{}", "a".repeat(39))));
        assert!(!pinned(&format!("actions/checkout@{}", "g".repeat(40))));
    }

    #[test]
    fn a_container_needs_a_digest() {
        let digest = "b".repeat(64);
        assert!(pinned(&format!("docker://alpine@sha256:{digest}")));
        assert!(!pinned("docker://alpine:3.20"));
    }

    #[test]
    fn the_bot_key_matches_in_every_spelling() {
        for key in [
            "allowed_bots",
            "allowed-bots",
            "x-allowed-bots",
            "AllowedBots",
        ] {
            assert!(allowed_bots(key), "{key}");
        }
        assert!(!allowed_bots("allowed-users"));
    }
}
