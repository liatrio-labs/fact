//! Properties of the splitter, the parser, and the grammar: no input panics, and printed forms
//! parse back to the value they came from.

use std::time::Duration;

use millwright_config::frontmatter;
use millwright_config::grammar::{format_duration, parse_amount, parse_duration};
use millwright_config::parse;
use proptest::prelude::*;

proptest! {
    #[test]
    fn splitting_never_panics(text in ".*") {
        let _ = frontmatter::split(&text);
    }

    #[test]
    fn parsing_never_panics(text in ".*") {
        let _ = parse::parse_entries(&text);
    }

    #[test]
    fn parsing_fenced_text_never_panics(settings in "[ -~\n]{0,200}", body in ".{0,50}") {
        let text = format!("---\n{settings}\n---\n{body}");
        if let Ok(split) = frontmatter::split(&text) {
            let _ = parse::parse_entries(split.frontmatter);
        }
    }

    #[test]
    fn durations_print_and_parse_back(seconds in 0u64..=100_000_000) {
        let duration = Duration::from_secs(seconds);
        let printed = format_duration(duration);
        prop_assert_eq!(parse_duration(&printed).ok(), Some(duration), "printed as {}", printed);
    }

    #[test]
    fn durations_never_panic(text in ".*") {
        let _ = parse_duration(&text);
    }

    #[test]
    fn amounts_parse_to_their_cents(whole in 0u64..=10_000_000_000, fraction in 0u64..100) {
        let text = format!("{whole}.{fraction:02}usd");
        let amount = parse_amount(&text).expect("a whole and two-digit fraction parse");
        prop_assert_eq!(amount.cents(), whole * 100 + fraction);
        let again = parse_amount(&amount.to_string()).expect("the printed form parses");
        prop_assert_eq!(again.cents(), amount.cents());
    }

    #[test]
    fn amounts_never_panic(text in ".*") {
        let _ = parse_amount(&text);
    }
}
