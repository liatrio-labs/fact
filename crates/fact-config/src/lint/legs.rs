//! The lethal trifecta (`docs/specs/0007-security.md`): `MW-S001` when one agent file has all
//! three legs, and `MW-S005` when an agent that reads untrusted input can open a pull request.
//!
//! The legs are read from the files, so each one has the causes that put it there, and a
//! finding can say which lines to change. The test is deliberately conservative: a leg that
//! fact cannot rule out is present.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use fact_diag::codes;

use super::world::{Found, Member, Raised, World, items_of, setting, text_of};
use crate::graph::{Stage, output_entry};
use crate::inherit::{Plain, Setting, Value};
use crate::policy::facts::Place;
use crate::trigger::Kind;

/// One reason that a leg is present, and the place to change it when it is in a file.
#[derive(Debug, Clone)]
pub(super) struct Cause {
    pub text: String,
    pub at: Option<Place>,
    /// What to change to remove this cause, for the untrusted-input leg.
    pub fix: Option<&'static str>,
}

/// The three legs of one agent file.
#[derive(Debug, Clone, Default)]
pub(super) struct Legs {
    pub untrusted: Vec<Cause>,
    pub private: Vec<Cause>,
    pub external: Vec<Cause>,
}

impl Legs {
    pub(super) fn complete(&self) -> bool {
        !self.untrusted.is_empty() && !self.private.is_empty() && !self.external.is_empty()
    }
}

/// The legs of every agent file, by agent id.
pub(super) fn compute(world: &World<'_>) -> BTreeMap<String, Legs> {
    let mut untrusted = untrusted_input(world);
    world
        .members()
        .map(|member| {
            let legs = Legs {
                untrusted: untrusted.remove(&member.agent.id).unwrap_or_default(),
                private: private_data(world, member),
                external: external_communication(world, member),
            };
            (member.agent.id.clone(), legs)
        })
        .collect()
}

/// `MW-S001` and `MW-S005`.
pub(super) fn check(world: &World<'_>, legs: &BTreeMap<String, Legs>) -> Vec<Raised> {
    let mut raised = Vec::new();
    for member in world.members() {
        let Some(legs) = legs.get(&member.agent.id) else {
            continue;
        };
        if legs.complete() {
            raised.push(trifecta(world, member, legs));
        }
        if !legs.untrusted.is_empty() {
            raised.extend(pull_request(world, member, legs));
        }
    }
    raised
}

fn trifecta(world: &World<'_>, member: Member<'_>, legs: &Legs) -> Raised {
    let id = &member.agent.id;
    let anchor = legs
        .untrusted
        .iter()
        .find_map(|cause| cause.at.clone())
        .or_else(|| legs.external.iter().find_map(|cause| cause.at.clone()))
        .unwrap_or_else(|| Place {
            path: member.agent.source.path.clone(),
            range: member.agent.source.opening.clone(),
        });
    let mut diagnostic = world
        .finding(
            &codes::FACT_S001,
            format!("agent `{id}` has all three legs of the lethal trifecta"),
            &anchor,
        )
        .note(leg_note(world, "untrusted input", &legs.untrusted))
        .note(leg_note(world, "private data", &legs.private))
        .note(leg_note(world, "external communication", &legs.external));
    if world.visibility() == super::context::Visibility::Unknown {
        diagnostic = diagnostic.note(
            "the visibility of the repository is not known, so fact assumed that it is private; \
             pass `--visibility public|private|internal` to say",
        );
    }
    diagnostic = diagnostic
        .help(removal(legs))
        .help("or accept the risk under `security.accept` in `_factory.md`, with a reason and an expiry date");
    Raised {
        rule: &codes::FACT_S001,
        agent: Some(id.clone()),
        diagnostic,
    }
}

/// The way to remove the leg that is cheapest to remove: the untrusted input, which is
/// usually a setting. The other two legs are what the agent is for.
fn removal(legs: &Legs) -> String {
    let mut fixes: Vec<&str> = Vec::new();
    for fix in legs.untrusted.iter().filter_map(|cause| cause.fix) {
        if !fixes.contains(&fix) {
            fixes.push(fix);
        }
    }
    format!(
        "remove one leg; for the untrusted input: {}",
        fixes.join("; ")
    )
}

fn leg_note(world: &World<'_>, leg: &str, causes: &[Cause]) -> String {
    let mut note = format!("{leg}:");
    for cause in causes {
        note.push_str("\n  - ");
        note.push_str(&cause.text);
        if let Some(at) = &cause.at {
            write!(note, " ({})", world.describe(at)).ok();
        }
    }
    note
}

fn pull_request(world: &World<'_>, member: Member<'_>, legs: &Legs) -> Option<Raised> {
    let entry = output_entry(member.agent, "open-pr")?;
    let id = &member.agent.id;
    let at = World::agent_key(member.agent, entry);
    let mut diagnostic = world
        .finding(
            &codes::FACT_S005,
            format!("agent `{id}` reads untrusted input and can open a pull request"),
            &at,
        )
        .note(leg_note(world, "untrusted input", &legs.untrusted));
    diagnostic = diagnostic
        .help("review every pull request that this agent opens, and keep the human merge")
        .help("or remove the untrusted input");
    Some(Raised {
        rule: &codes::FACT_S005,
        agent: Some(id.clone()),
        diagnostic,
    })
}

const COMMENT_SOURCES: &[&str] = &["pr-diff", "ci-logs"];

/// The untrusted-input causes of each agent: the settings of the factory that let outsiders
/// write to the task, a stage that a raw pull request event starts and that reads what the
/// pull request holds, and a handoff from a stage that has one of those.
fn untrusted_input(world: &World<'_>) -> BTreeMap<String, Vec<Cause>> {
    let factory_wide = factory_causes(world);
    let mut causes: BTreeMap<String, Vec<Cause>> = BTreeMap::new();
    for member in world.members() {
        let mut own = factory_wide.clone();
        own.extend(event_causes(member));
        causes.insert(member.agent.id.clone(), own);
    }
    loop {
        let mut changed = false;
        for member in world.members() {
            let id = &member.agent.id;
            if !causes.get(id).is_some_and(Vec::is_empty) || !reads_handoffs(member) {
                continue;
            }
            for edge in world.graph.valid_edges().filter(|edge| edge.to == *id) {
                if causes
                    .get(&edge.from)
                    .is_some_and(|upstream| !upstream.is_empty())
                {
                    let cause = Cause {
                        text: format!(
                            "it reads the handoff of `{}`, which reads untrusted input",
                            edge.from
                        ),
                        fix: Some(
                            "remove `handoffs` from `context`, or remove the untrusted input upstream",
                        ),
                        at: Some(Place {
                            path: member.agent.source.path.clone(),
                            range: edge.at.clone(),
                        }),
                    };
                    causes.entry(id.clone()).or_default().push(cause);
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    causes
}

fn factory_causes(world: &World<'_>) -> Vec<Cause> {
    let mut causes = Vec::new();
    if let Some(Found { value, at }) =
        world.factory_text(&["project-tool", "comments", "include-from"])
        && value == "anyone"
    {
        causes.push(Cause {
            text: "comments from anyone are part of the task".to_owned(),
            fix: Some("set `project-tool.comments.include-from: collaborators`"),
            at: Some(at),
        });
    }
    if let Some(Found { value, at }) =
        world.factory_text(&["project-tool", "intake", "require-permission"])
        && value == "none"
    {
        causes.push(Cause {
            text: "anyone who can apply the intake label starts a task".to_owned(),
            fix: Some("set `project-tool.intake.require-permission: triage` or higher"),
            at: Some(at),
        });
    }
    causes
}

fn event_causes(member: Member<'_>) -> Vec<Cause> {
    let Some(context) = setting(member.effective, &["context"]) else {
        return Vec::new();
    };
    let reads: Vec<&str> = items_of(context)
        .iter()
        .filter_map(|item| match item {
            Plain::Text(text) if COMMENT_SOURCES.contains(&text.as_str()) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    if reads.is_empty() {
        return Vec::new();
    }
    let stage = Stage::new(member.agent, member.effective);
    stage
        .triggers
        .iter()
        .filter_map(|trigger| match &trigger.kind {
            Kind::Event(name) => Some(Cause {
                text: format!(
                    "a `{name}` event starts the stage, and it reads {} from the pull request",
                    reads.join(" and ")
                ),
                fix: Some("remove `pr-diff` and `ci-logs` from `context`, or start the stage from a trigger that is not a pull request event"),
                at: Some(Place {
                    path: member.agent.source.path.clone(),
                    range: trigger.at.clone(),
                }),
            }),
            _ => None,
        })
        .collect()
}

fn reads_handoffs(member: Member<'_>) -> bool {
    match setting(member.effective, &["context"]) {
        None => true,
        Some(context) => items_of(context)
            .iter()
            .any(|item| matches!(item, Plain::Text(text) if text == "handoffs")),
    }
}

fn private_data(world: &World<'_>, member: Member<'_>) -> Vec<Cause> {
    let mut causes = Vec::new();
    let visibility = world.visibility();
    if !visibility.is_public() {
        causes.push(Cause {
            text: format!("the repository is {visibility}, so its code is private data"),
            fix: None,
            at: None,
        });
    }
    if let Some(servers) = setting(member.effective, &["mcp-servers"]) {
        let secret = servers_of(servers).iter().any(|server| {
            ["env", "headers"]
                .iter()
                .any(|key| has_secret(field(server, key)))
        });
        if secret {
            causes.push(Cause {
                text: "an MCP server is given a secret".to_owned(),
                fix: None,
                at: world.setting_place(servers),
            });
        }
    }
    if text_of_path(member, &["provider"]) == Some("cursor")
        && let Some(environment) = setting(member.effective, &["adapter", "environment"])
        && !matches!(environment.value, Value::Plain(Plain::Null))
    {
        causes.push(Cause {
            text: "the Cursor cloud environment has its own secrets and data".to_owned(),
            fix: None,
            at: world.setting_place(environment),
        });
    }
    causes
}

fn external_communication(world: &World<'_>, member: Member<'_>) -> Vec<Cause> {
    let mut causes = Vec::new();
    let provider = setting(member.effective, &["provider"]);
    let at = provider.and_then(|setting| world.setting_place(setting));
    match provider.and_then(text_of) {
        Some("cursor") => causes.push(Cause {
            text: "Cursor cloud agents can reach the internet".to_owned(),
            fix: None,
            at,
        }),
        Some("claude-managed") if managed_runs_commands(member) => causes.push(Cause {
            text: "the agent runs commands in a sandbox that reaches the package registries"
                .to_owned(),
            fix: None,
            at: setting(member.effective, &["tools"])
                .and_then(|tools| world.setting_place(tools))
                .or(at),
        }),
        Some("claude-code-action") if reaches_network(member) => causes.push(Cause {
            text: "the agent can fetch URLs or run commands that reach the network".to_owned(),
            fix: None,
            at: setting(member.effective, &["tools"])
                .and_then(|tools| world.setting_place(tools))
                .or(at),
        }),
        _ => {}
    }
    if world.visibility().is_public() {
        for kind in ["comment", "review", "open-pr"] {
            if let Some(entry) = output_entry(member.agent, kind) {
                causes.push(Cause {
                    text: format!("a `{kind}` output writes where anyone can read it"),
                    fix: None,
                    at: Some(World::agent_key(member.agent, entry)),
                });
            }
        }
    }
    if let Some(servers) = setting(member.effective, &["mcp-servers"])
        && servers_of(servers)
            .iter()
            .any(|server| field(server, "url").is_some())
    {
        causes.push(Cause {
            text: "an MCP server is reached over the network".to_owned(),
            fix: None,
            at: world.setting_place(servers),
        });
    }
    causes
}

fn text_of_path<'e>(member: Member<'e>, path: &[&str]) -> Option<&'e str> {
    super::world::text_at(member.effective, path)
}

/// Whether a `claude-managed` stage gets `bash`: only a stage with an `open-pr` output does, and
/// then unless its `tools` leave it out.
fn managed_runs_commands(member: Member<'_>) -> bool {
    if output_entry(member.agent, "open-pr").is_none() {
        return false;
    }
    let Some(tools) = setting(member.effective, &["tools"]) else {
        return true;
    };
    let names: Vec<String> = match &tools.value {
        Value::Plain(Plain::Text(text)) => split_tools(text),
        Value::Plain(Plain::List(items)) => items
            .iter()
            .flat_map(|item| match item {
                Plain::Text(text) => split_tools(text),
                _ => Vec::new(),
            })
            .collect(),
        _ => return true,
    };
    names
        .iter()
        .any(|entry| entry.split('(').next().unwrap_or(entry).trim() == "Bash")
}

const NETWORK_COMMANDS: &[&str] = &["curl", "wget", "nc", "ncat", "ssh", "scp", "ftp", "http"];

/// Whether the tool allowlist of a `claude-code-action` stage leaves a way onto the network.
/// Without a `tools` setting the adapter default applies, and that includes `WebFetch` and an
/// unrestricted shell.
fn reaches_network(member: Member<'_>) -> bool {
    let Some(tools) = setting(member.effective, &["tools"]) else {
        return true;
    };
    let entries: Vec<String> = match &tools.value {
        Value::Plain(Plain::Text(text)) => split_tools(text),
        Value::Plain(Plain::List(items)) => items
            .iter()
            .flat_map(|item| match item {
                Plain::Text(text) => split_tools(text),
                _ => Vec::new(),
            })
            .collect(),
        _ => return true,
    };
    entries.iter().any(|entry| {
        let name = entry.split('(').next().unwrap_or(entry).trim();
        match name {
            "WebFetch" | "WebSearch" => true,
            "Bash" => {
                !entry.contains('(')
                    || NETWORK_COMMANDS.iter().any(|command| {
                        entry
                            .split(&[' ', ':', '(', ')', '*'][..])
                            .any(|word| word == *command)
                    })
            }
            _ => false,
        }
    })
}

/// Splits a comma-separated allowlist, but not inside parentheses, so `Bash(git log:*, git
/// diff:*)` stays one entry.
fn split_tools(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut depth = 0_usize;
    let mut current = String::new();
    for character in text.chars() {
        match character {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                entries.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(character);
    }
    entries.push(current);
    entries
        .into_iter()
        .map(|entry| entry.trim().to_owned())
        .filter(|entry| !entry.is_empty())
        .collect()
}

pub(super) fn servers_of(servers: &Setting) -> &[Plain] {
    items_of(servers)
}

pub(super) fn field<'p>(server: &'p Plain, key: &str) -> Option<&'p Plain> {
    match server {
        Plain::Map(pairs) => pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value),
        _ => None,
    }
}

/// Whether a value holds a `{ secret: NAME }` reference anywhere inside it. A variable or an
/// environment reference is not a secret.
pub(super) fn has_secret(value: Option<&Plain>) -> bool {
    match value {
        Some(Plain::Map(pairs)) => pairs
            .iter()
            .any(|(key, inner)| key == "secret" || has_secret(Some(inner))),
        Some(Plain::List(items)) => items.iter().any(|item| has_secret(Some(item))),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comma_inside_parentheses_does_not_split() {
        assert_eq!(
            split_tools("Read, Bash(git log:*, git diff:*), Grep"),
            ["Read", "Bash(git log:*, git diff:*)", "Grep"]
        );
    }

    #[test]
    fn a_secret_is_found_inside_a_map() {
        let reference = Plain::Map(vec![(
            "TOKEN".to_owned(),
            Plain::Map(vec![("secret".to_owned(), Plain::Text("X".to_owned()))]),
        )]);
        assert!(has_secret(Some(&reference)));
        let variable = Plain::Map(vec![(
            "TOKEN".to_owned(),
            Plain::Map(vec![("variable".to_owned(), Plain::Text("X".to_owned()))]),
        )]);
        assert!(!has_secret(Some(&variable)));
        assert!(!has_secret(None));
    }
}
