//! The shared redaction function (AGENTS.md 5.2). Every renderer calls it on every string
//! it prints, so a diagnostic cannot carry a credential into a terminal or a CI log.
//!
//! Redaction keeps the byte length of the text. A span that points at a token before
//! redaction points at the same bytes after it, so snippets stay aligned.

/// Token prefixes and the fewest characters that must follow for the text to count as a
/// token. Longer prefixes come first so `sk-ant-` wins over `sk-` at the same position.
const SHAPES: &[(&str, usize)] = &[
    ("github_pat_", 20),
    ("sk-ant-", 20),
    ("ghp_", 20),
    ("gho_", 20),
    ("ghu_", 20),
    ("ghs_", 20),
    ("ghr_", 20),
    ("sk-", 20),
    ("xoxb-", 10),
    ("xoxp-", 10),
    ("xoxa-", 10),
    ("xoxr-", 10),
    ("xoxs-", 10),
    ("AKIA", 16),
];

/// Replace the secret part of each token-shaped string with `*`, keeping the prefix and the
/// length. A prefix counts only at the start of a word, so `task-` does not match `sk-`.
#[must_use]
pub fn redact(text: &str) -> String {
    let mut redacted = String::with_capacity(text.len());
    let mut rest = text;
    let mut previous: Option<char> = None;
    while let Some((offset, prefix, minimum)) = next_shape(rest, previous) {
        let (before, from_prefix) = rest.split_at(offset);
        let after = from_prefix.get(prefix.len()..).unwrap_or_default();
        let body = after
            .bytes()
            .take_while(|byte| is_token_byte(*byte))
            .count();
        redacted.push_str(before);
        redacted.push_str(prefix);
        if body >= minimum {
            redacted.extend(std::iter::repeat_n('*', body));
        } else {
            redacted.push_str(after.get(..body).unwrap_or_default());
        }
        previous = after
            .get(..body)
            .and_then(|taken| taken.chars().last())
            .or_else(|| prefix.chars().last());
        rest = after.get(body..).unwrap_or_default();
    }
    redacted.push_str(rest);
    redacted
}

fn next_shape(rest: &str, mut previous: Option<char>) -> Option<(usize, &'static str, usize)> {
    let mut best: Option<(usize, &'static str, usize)> = None;
    for (offset, character) in rest.char_indices() {
        if starts_word(previous) {
            let tail = rest.get(offset..).unwrap_or_default();
            if let Some((prefix, minimum)) =
                SHAPES.iter().find(|(prefix, _)| tail.starts_with(prefix))
            {
                best = Some((offset, prefix, *minimum));
                break;
            }
        }
        previous = Some(character);
    }
    best
}

fn starts_word(previous: Option<char>) -> bool {
    previous.is_none_or(|character| {
        !(character.is_ascii_alphanumeric() || character == '_' || character == '-')
    })
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_GITHUB: &str = "ghp_FAKE0000000000000000000000000000000";

    #[test]
    fn redacts_each_known_shape_and_keeps_the_prefix_and_length() {
        let samples = [
            FAKE_GITHUB,
            "gho_FAKE0000000000000000000000000000000",
            "github_pat_FAKE000000000000000000_FAKE0000000000000000",
            "sk-ant-api03-FAKE000000000000000000000000",
            "sk-FAKE0000000000000000000000000000",
            "xoxb-FAKE0000000000",
            "AKIAFAKE000000000000",
        ];
        for sample in samples {
            let redacted = redact(&format!("token: {sample} end"));
            assert!(
                !redacted.contains("FAKE"),
                "{sample} was not redacted: {redacted}"
            );
            assert_eq!(redacted.len(), "token:  end".len() + sample.len());
            assert!(redacted.starts_with("token: "));
            assert!(redacted.ends_with(" end"));
        }
    }

    #[test]
    fn keeps_the_prefix_so_the_kind_of_token_is_visible() {
        assert_eq!(
            redact(FAKE_GITHUB),
            format!("ghp_{}", "*".repeat(FAKE_GITHUB.len() - 4))
        );
    }

    #[test]
    fn a_prefix_inside_a_prefix_is_not_a_second_token() {
        assert_eq!(redact("ghp_ghp_short"), "ghp_ghp_short");
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        for text in [
            "",
            "unknown agent `planer` in trigger",
            "task-list-item-with-a-long-name-here",
            "ghp_short",
            "sk-short",
            "a risk-assessment-with-a-very-long-hyphenated-name",
            "→ unicode é text",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn redacts_several_tokens_and_tokens_next_to_punctuation() {
        let text = format!("a={FAKE_GITHUB},b=({FAKE_GITHUB}) \"{FAKE_GITHUB}\"");
        let redacted = redact(&text);
        assert!(!redacted.contains("FAKE"));
        assert_eq!(redacted.len(), text.len());
    }
}
