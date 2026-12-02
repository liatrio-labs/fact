//! Diagnostics for millwright: one finding type, the registry of error codes, and three
//! renderers (human, JSON, GitHub workflow commands).
//!
//! See `docs/specs/0003-cli-ux.md` (Errors) and `docs/roadmap.md` (slice 2).

pub mod code;
pub mod codes;
pub mod diagnostic;
pub mod redact;
pub mod render;
pub mod wrap;

pub use code::{CodeInfo, Severity, all, lookup, suggest};
pub use diagnostic::{Diagnostic, Location, Position, SourceSpan};
pub use redact::{SHAPES, Shape, Token, find_tokens, redact};
pub use render::{Style, github, human, human_wrapped, json};
pub use wrap::wrap;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_code_has_a_title_and_an_explanation() {
        for info in all() {
            assert!(!info.title.trim().is_empty(), "{} has no title", info.id);
            assert!(
                info.explain.trim().len() > 40,
                "{} has no explanation",
                info.id
            );
        }
    }

    #[test]
    fn the_security_rules_explain_the_attack_an_example_and_the_fix() {
        let rules = [
            "MW-S001", "MW-S002", "MW-S003", "MW-S004", "MW-S005", "MW-S006", "MW-S007", "MW-S008",
            "MW-S011", "MW-S013", "MW-S015", "MW-S016", "MW-S018", "MW-S019",
        ];
        for id in rules {
            let info = lookup(id).expect("the rule is registered");
            for part in ["Attack. ", "Example. ", "Fix. "] {
                assert!(
                    info.explain.contains(part),
                    "{id} has no `{part}` paragraph"
                );
            }
        }
    }

    #[test]
    fn every_id_is_unique_and_well_formed() {
        let mut seen = HashSet::new();
        for info in all() {
            assert!(seen.insert(info.id), "{} is registered twice", info.id);
            let well_formed = is_agent_code(info.id) || is_security_code(info.id);
            assert!(well_formed, "{} is not MW0000 or MW-S000", info.id);
        }
    }

    #[test]
    fn lookup_ignores_case_and_rejects_unknown_ids() {
        assert_eq!(lookup("mw0402").map(|info| info.id), Some("MW0402"));
        assert_eq!(lookup("MW-S009").map(|info| info.id), Some("MW-S009"));
        assert!(lookup("MW9999").is_none());
    }

    #[test]
    fn suggest_finds_a_near_miss_only() {
        assert_eq!(suggest("MW0402x").map(|info| info.id), Some("MW0402"));
        assert!(suggest("NOPE").is_none());
    }

    fn is_agent_code(id: &str) -> bool {
        id.len() == 6 && id.starts_with("MW") && id[2..].chars().all(|c| c.is_ascii_digit())
    }

    fn is_security_code(id: &str) -> bool {
        id.len() == 7 && id.starts_with("MW-S") && id[4..].chars().all(|c| c.is_ascii_digit())
    }
}
