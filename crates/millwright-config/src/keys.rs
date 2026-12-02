//! The keys that an agent file and `_factory.md` may hold (`docs/specs/0002-agent-files.md`).
//! A key that is not in these tables is an error, so a typo cannot silently do nothing.

use millwright_diag::code::edit_distance;

/// The keys of an agent file. Keys whose shape is checked by a later layer are listed here
/// too, so that they are not reported as unknown.
pub const AGENT_KEYS: &[&str] = &[
    "name",
    "description",
    "intent",
    "model",
    "tools",
    "profile",
    "provider",
    "auth",
    "trigger",
    "context",
    "outputs",
    "limits",
    "approval",
    "hooks",
    "mcp-servers",
    "adapter",
];

/// The keys that only `_factory.md` may hold. An agent file that holds one gets a hint to move it.
pub const FACTORY_KEYS: &[&str] = &[
    "version",
    "coordination",
    "repository",
    "events",
    "identities",
    "profiles",
    "defaults",
    "security",
];

/// Keys from Claude Code subagent files that mw spells differently.
pub const RENAMED_KEYS: &[(&str, &str)] = &[
    ("maxTurns", "limits.max-turns"),
    ("mcpServers", "mcp-servers"),
];

/// The prefix of keys that teams may use for their own metadata. mw ignores them.
pub const IGNORED_PREFIX: &str = "x-";

/// Whether `key` is an agent key.
#[must_use]
pub fn is_agent_key(key: &str) -> bool {
    AGENT_KEYS.contains(&key)
}

/// Whether `key` is ignored by mw.
#[must_use]
pub fn is_ignored(key: &str) -> bool {
    key.starts_with(IGNORED_PREFIX)
}

/// The candidate closest to `key`, when it is within two edits.
#[must_use]
pub fn closest<'a>(key: &str, candidates: &[&'a str]) -> Option<&'a str> {
    candidates
        .iter()
        .copied()
        .map(|candidate| (edit_distance(key, candidate), candidate))
        .filter(|(distance, _)| *distance <= 2)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typo_suggests_the_closest_agent_key() {
        assert_eq!(closest("profle", AGENT_KEYS), Some("profile"));
        assert_eq!(closest("plannr", AGENT_KEYS), None);
        assert_eq!(closest("descriptio", AGENT_KEYS), Some("description"));
        assert_eq!(closest("Description", AGENT_KEYS), Some("description"));
        assert_eq!(closest("zzzzzzzz", AGENT_KEYS), None);
    }

    #[test]
    fn the_key_tables_do_not_overlap() {
        for key in FACTORY_KEYS {
            assert!(!is_agent_key(key), "{key} is in both tables");
        }
        for (renamed, _) in RENAMED_KEYS {
            assert!(!is_agent_key(renamed), "{renamed} is an agent key");
        }
    }
}
