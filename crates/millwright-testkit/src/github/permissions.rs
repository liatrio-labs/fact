//! What an installation token of the fake may do. A token that the fake minted holds the
//! permissions it was minted with, for the repository it was minted for, and nothing else: a
//! request outside that gets `403` (or `404` for another repository), as it does on GitHub. A
//! token that the fake did not mint is not limited.

use serde_json::json;

use millwright_adapters::http::{HttpResponse, Method};

use super::{State, not_found, reply};
use crate::app::TokenGrant;

pub(crate) fn covers(held: &str, wanted: &str) -> bool {
    match (held, wanted) {
        ("write", "write" | "read") | ("read", "read") => true,
        _ => held == wanted,
    }
}

/// The answer to a request that the token may not make, or `None` when it may.
pub(super) fn denied(
    state: &State,
    grant: &TokenGrant,
    method: Method,
    path: &str,
) -> Option<HttpResponse> {
    let tail = path.strip_prefix("/repos/")?;
    let mut parts = tail.splitn(3, '/');
    let (_owner, repo) = (parts.next()?, parts.next()?);
    let rest = parts
        .next()
        .map_or_else(String::new, |rest| format!("/{rest}"));
    if !grant.repositories.iter().any(|held| held == repo) {
        return Some(not_found());
    }
    let level = if method == Method::Get {
        "read"
    } else {
        "write"
    };
    let any_of = needs(state, &rest, level);
    if any_of.is_empty()
        || any_of.iter().any(|(scope, wanted)| {
            grant
                .permissions
                .get(*scope)
                .is_some_and(|held| covers(held, wanted))
        })
    {
        return None;
    }
    Some(reply(
        403,
        &json!({ "message": "Resource not accessible by integration" }),
    ))
}

/// The permissions of which one is enough for a request to `rest` at `level`. Empty when the fake
/// does not limit the path.
fn needs<'a>(state: &State, rest: &str, level: &'a str) -> Vec<(&'static str, &'a str)> {
    if rest.starts_with("/git/") || rest.starts_with("/contents/") {
        return vec![("contents", level)];
    }
    if rest == "/pulls" || rest.starts_with("/pulls/") {
        return vec![("pull_requests", level)];
    }
    if rest.starts_with("/commits/") && rest.ends_with("/check-runs") {
        return vec![("checks", level)];
    }
    if rest == "/labels" || rest.starts_with("/labels/") || rest.starts_with("/collaborators/") {
        return vec![("issues", level)];
    }
    if let Some(tail) = rest.strip_prefix("/issues/") {
        let number: Option<u64> = tail.split('/').next().and_then(|n| n.parse().ok());
        let mut any_of = vec![("issues", level)];
        if number.is_some_and(|number| is_pull(state, number)) {
            any_of.push(("pull_requests", level));
        }
        return any_of;
    }
    if rest.starts_with("/actions/") {
        return vec![("actions", level)];
    }
    Vec::new()
}

/// A pull request stands for the number, and no issue does: the issues API shows it as a pull
/// request, and a token that may write pull requests may write to it.
fn is_pull(state: &State, number: u64) -> bool {
    state.pulls.iter().any(|pull| pull.number == number) && !state.issues.has(number)
}
