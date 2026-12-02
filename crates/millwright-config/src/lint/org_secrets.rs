//! `MW-S014`: a secret reference that shares an organization secret with every repository.
//!
//! The reference form is `{ secret: NAME, scope: org-all }`. It is written in `auth`, hooks,
//! MCP servers, and adapter settings of any file, so this rule walks the whole parse tree of
//! each agent file and of `_factory.md` instead of looking at known keys.

use millwright_diag::codes;
use serde_saphyr::Spanned;

use super::world::{Raised, World};
use crate::node::{Entry, Node};
use crate::policy::facts::Place;
use crate::shape::value_range;
use crate::source::Source;

/// The scope that shares an organization secret with every repository.
const SHARED: &str = "org-all";

/// `MW-S014`.
pub(super) fn org_wide(world: &World<'_>) -> Vec<Raised> {
    let mut raised = Vec::new();
    for member in world.members() {
        let mut found = Vec::new();
        entries(&member.agent.source, &member.agent.entries, &mut found);
        for (name, at) in found {
            raised.push(Raised {
                rule: &codes::MW_S014,
                agent: Some(member.agent.id.clone()),
                diagnostic: finding(world, &name, &at),
            });
        }
    }
    if let Some(factory) = world.factory {
        let mut found = Vec::new();
        entries(&factory.source, &factory.entries, &mut found);
        for (name, at) in found {
            raised.push(Raised {
                rule: &codes::MW_S014,
                agent: None,
                diagnostic: finding(world, &name, &at),
            });
        }
    }
    raised
}

fn finding(world: &World<'_>, name: &str, at: &Place) -> millwright_diag::Diagnostic {
    world
        .finding(
            &codes::MW_S014,
            format!("the secret `{name}` is shared with every repository in the organization"),
            at,
        )
        .note("`scope: org-all` makes an organization secret visible to all repositories, so a leak or a steered agent in any of them can read it")
        .help("remove `scope: org-all`; with `scope: org`, mw gives only this repository access to the secret")
        .help("or accept the risk under `security.accept`, with a reason and an expiry date")
}

fn entries(source: &Source, list: &[Entry], found: &mut Vec<(String, Place)>) {
    if let Some(secret) = text_of(list, "secret")
        && let Some(scope) = list.iter().find(|entry| entry.key.value == "scope")
        && matches!(&scope.value.value, Node::Text(text) if text == SHARED)
    {
        found.push((
            secret.to_owned(),
            Place {
                path: source.path.clone(),
                range: value_range(source, scope),
            },
        ));
    }
    for entry in list {
        node(source, &entry.value, found);
    }
}

fn node(source: &Source, value: &Spanned<Node>, found: &mut Vec<(String, Place)>) {
    match &value.value {
        Node::Map(list) => entries(source, list, found),
        Node::List(items) => {
            for item in items {
                node(source, item, found);
            }
        }
        Node::Text(_) | Node::Other(_) => {}
    }
}

fn text_of<'e>(list: &'e [Entry], key: &str) -> Option<&'e str> {
    list.iter()
        .find(|entry| entry.key.value == key)
        .and_then(|entry| match &entry.value.value {
            Node::Text(text) => Some(text.as_str()),
            _ => None,
        })
}
