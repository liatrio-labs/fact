//! The shared redaction function (AGENTS.md 5.2). Every renderer calls it on every string
//! it prints, so a diagnostic cannot carry a credential into a terminal or a CI log.
//!
//! Redaction keeps the byte length of the text. A span that points at a token before
//! redaction points at the same bytes after it, so snippets stay aligned.
//!
//! [`find_tokens`] uses the same table of shapes, so `fact validate` and the redaction
//! cannot disagree about what a token looks like.

use std::ops::Range;

/// One token prefix: the vendor's name for it, and the fewest characters that must follow
/// the prefix for the text to count as a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// The text that a token starts with.
    pub prefix: &'static str,
    /// The fewest token characters after the prefix.
    pub minimum: usize,
    /// What the token is, for messages.
    pub kind: &'static str,
}

/// Token prefixes. Longer prefixes come first so `sk-ant-` wins over `sk-` at the same
/// position.
pub const SHAPES: &[Shape] = &[
    Shape {
        prefix: "github_pat_",
        minimum: 20,
        kind: "a GitHub personal access token",
    },
    Shape {
        prefix: "sk-ant-",
        minimum: 20,
        kind: "an Anthropic API key",
    },
    Shape {
        prefix: "lin_api_",
        minimum: 20,
        kind: "a Linear API key",
    },
    Shape {
        prefix: "ghp_",
        minimum: 20,
        kind: "a GitHub personal access token",
    },
    Shape {
        prefix: "gho_",
        minimum: 20,
        kind: "a GitHub OAuth token",
    },
    Shape {
        prefix: "ghu_",
        minimum: 20,
        kind: "a GitHub user token",
    },
    Shape {
        prefix: "ghs_",
        minimum: 20,
        kind: "a GitHub installation token",
    },
    Shape {
        prefix: "ghr_",
        minimum: 20,
        kind: "a GitHub refresh token",
    },
    Shape {
        prefix: "sk-",
        minimum: 20,
        kind: "an API key that starts with `sk-`",
    },
    Shape {
        prefix: "xoxb-",
        minimum: 10,
        kind: "a Slack token",
    },
    Shape {
        prefix: "xoxp-",
        minimum: 10,
        kind: "a Slack token",
    },
    Shape {
        prefix: "xoxa-",
        minimum: 10,
        kind: "a Slack token",
    },
    Shape {
        prefix: "xoxr-",
        minimum: 10,
        kind: "a Slack token",
    },
    Shape {
        prefix: "xoxs-",
        minimum: 10,
        kind: "a Slack token",
    },
    Shape {
        prefix: "AKIA",
        minimum: 16,
        kind: "an AWS access key id",
    },
];

const PEM_BEGIN: &str = "-----BEGIN ";
const PEM_END: &str = "-----END ";
const PEM_DASHES: &str = "-----";
const PEM_KIND: &str = "a PEM private key";

/// A token-shaped piece of text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// The whole token, as a byte range of the text. For a PEM private key it runs from the
    /// `-----BEGIN` line to the end of the `-----END` line, or to the end of the text.
    pub range: Range<usize>,
    /// The part to point at in a message: the whole token, or the header of a PEM key.
    pub marker: Range<usize>,
    /// What the token is.
    pub kind: &'static str,
    keep: usize,
}

/// Every token-shaped piece of `text`, in order. A prefix counts only at the start of a word, so
/// `task-` does not match `sk-`.
#[must_use]
pub fn find_tokens(text: &str) -> Vec<Token> {
    let pem = find_pem(text);
    let mut tokens: Vec<Token> = Vec::new();
    let mut cursor = 0;
    let mut previous: Option<char> = None;
    while let Some(rest) = text.get(cursor..).filter(|rest| !rest.is_empty()) {
        let Some((offset, shape)) = next_shape(rest, previous) else {
            break;
        };
        let start = cursor + offset;
        let after = start + shape.prefix.len();
        let body = text
            .get(after..)
            .unwrap_or_default()
            .bytes()
            .take_while(|byte| is_token_byte(*byte))
            .count();
        let end = after + body;
        if body >= shape.minimum && !pem.iter().any(|block| block.range.contains(&start)) {
            tokens.push(Token {
                range: start..end,
                marker: start..end,
                kind: shape.kind,
                keep: shape.prefix.len(),
            });
        }
        previous = text
            .get(start..end)
            .and_then(|taken| taken.chars().last())
            .or_else(|| shape.prefix.chars().last());
        cursor = end;
    }
    tokens.extend(pem);
    tokens.sort_by_key(|token| token.range.start);
    tokens
}

fn find_pem(text: &str) -> Vec<Token> {
    let mut blocks = Vec::new();
    let mut cursor = 0;
    while let Some(found) = text.get(cursor..).and_then(|rest| rest.find(PEM_BEGIN)) {
        let start = cursor + found;
        let label_start = start + PEM_BEGIN.len();
        let line_end = text
            .get(label_start..)
            .and_then(|rest| rest.find('\n'))
            .map_or(text.len(), |newline| label_start + newline);
        let label = text.get(label_start..line_end).unwrap_or_default();
        let closed = label.find(PEM_DASHES);
        let private = closed.is_some_and(|close| {
            label
                .get(..close)
                .is_some_and(|name| name.contains("PRIVATE KEY"))
        });
        cursor = line_end;
        let Some(close) = closed.filter(|_| private) else {
            continue;
        };
        let header_end = label_start + close + PEM_DASHES.len();
        let end = text
            .get(header_end..)
            .and_then(|rest| rest.find(PEM_END))
            .map_or(text.len(), |found| {
                let end_start = header_end + found;
                text.get(end_start..)
                    .and_then(|rest| rest.find('\n'))
                    .map_or(text.len(), |newline| end_start + newline)
            });
        blocks.push(Token {
            range: start..end,
            marker: start..header_end,
            kind: PEM_KIND,
            keep: header_end - start,
        });
        cursor = end.max(header_end);
    }
    blocks
}

/// Replace the secret part of each token-shaped string with `*`, keeping the prefix and the
/// length. A prefix counts only at the start of a word, so `task-` does not match `sk-`.
#[must_use]
pub fn redact(text: &str) -> String {
    let mut redacted = String::with_capacity(text.len());
    let mut at = 0;
    for token in find_tokens(text) {
        let kept = token.range.start + token.keep;
        redacted.push_str(text.get(at..kept).unwrap_or_default());
        for character in text.get(kept..token.range.end).unwrap_or_default().chars() {
            if character.is_whitespace() {
                redacted.push(character);
            } else {
                redacted.extend(std::iter::repeat_n('*', character.len_utf8()));
            }
        }
        at = token.range.end;
    }
    redacted.push_str(text.get(at..).unwrap_or_default());
    redacted
}

fn next_shape(rest: &str, mut previous: Option<char>) -> Option<(usize, &'static Shape)> {
    for (offset, character) in rest.char_indices() {
        if starts_word(previous) {
            let tail = rest.get(offset..).unwrap_or_default();
            if let Some(shape) = SHAPES.iter().find(|shape| tail.starts_with(shape.prefix)) {
                return Some((offset, shape));
            }
        }
        previous = Some(character);
    }
    None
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
            "lin_api_FAKE0000000000000000000000000000000000",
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

    fn sample(shape: &Shape) -> String {
        format!(
            "{}{}",
            shape.prefix,
            "FAKE0".repeat(shape.minimum.div_ceil(5) + 1)
        )
    }

    #[test]
    fn every_shape_in_the_table_is_found_and_redacted() {
        for shape in SHAPES {
            let token = sample(shape);
            let text = format!("key: {token} end");
            let found = find_tokens(&text);
            assert_eq!(found.len(), 1, "{}: {found:?}", shape.prefix);
            assert_eq!(found[0].kind, shape.kind);
            assert_eq!(text.get(found[0].range.clone()), Some(token.as_str()));
            let redacted = redact(&text);
            assert!(!redacted.contains("FAKE"), "{}: {redacted}", shape.prefix);
            assert!(redacted.contains(shape.prefix));
            assert_eq!(redacted.len(), text.len());
        }
    }

    #[test]
    fn a_shape_with_too_few_characters_is_not_a_token() {
        for shape in SHAPES {
            let short = format!("{}{}", shape.prefix, "a".repeat(shape.minimum - 1));
            assert!(find_tokens(&short).is_empty(), "{}", shape.prefix);
            assert_eq!(redact(&short), short);
        }
    }

    #[test]
    fn the_longer_prefix_wins_at_one_position() {
        let found = find_tokens(&format!("sk-ant-{}", "FAKE0".repeat(6)));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, "an Anthropic API key");
    }

    /// A PEM header, built from parts so that no committed file holds a full key and a secret
    /// scanner has nothing to report.
    fn header(label: &str) -> String {
        let dashes = "-".repeat(5);
        format!("{dashes}BEGIN {label}{dashes}")
    }

    fn pem(label: &str, body: &str) -> String {
        let dashes = "-".repeat(5);
        format!("{}\n{body}\n{dashes}END {label}{dashes}", header(label))
    }

    #[test]
    fn a_pem_private_key_is_found_and_its_body_is_redacted() {
        let label = "RSA PRIVATE KEY";
        let text = format!(
            "before\n{}\nafter",
            pem(label, "MIIFAKEFAKEFAKE\nFAKEFAKE==")
        );
        let found = find_tokens(&text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, "a PEM private key");
        assert_eq!(
            text.get(found[0].marker.clone()),
            Some(header(label).as_str())
        );
        let redacted = redact(&text);
        assert!(!redacted.contains("FAKE"), "{redacted}");
        assert!(redacted.contains(&header(label)));
        assert!(redacted.starts_with("before\n"));
        assert!(redacted.ends_with("\nafter"));
        assert_eq!(redacted.len(), text.len());
        assert_eq!(redacted.matches('\n').count(), text.matches('\n').count());
    }

    #[test]
    fn every_kind_of_pem_private_key_header_is_found() {
        for label in [
            "PRIVATE KEY",
            "RSA PRIVATE KEY",
            "EC PRIVATE KEY",
            "OPENSSH PRIVATE KEY",
            "ENCRYPTED PRIVATE KEY",
            "PGP PRIVATE KEY BLOCK",
        ] {
            let text = format!("{}\nFAKEFAKE\n", header(label));
            assert_eq!(find_tokens(&text).len(), 1, "{label}");
            assert!(!redact(&text).contains("FAKE"), "{label}");
        }
    }

    #[test]
    fn a_public_key_or_certificate_is_not_a_secret() {
        for label in ["PUBLIC KEY", "CERTIFICATE"] {
            let text = format!("{}\n", pem(label, "MIIFAKE"));
            assert!(find_tokens(&text).is_empty(), "{label}");
            assert_eq!(redact(&text), text);
        }
    }

    #[test]
    fn a_token_shape_inside_a_pem_body_is_one_token() {
        let text = pem("PRIVATE KEY", "AKIAFAKE0FAKE0FAKE0FAKE0");
        assert_eq!(find_tokens(&text).len(), 1);
    }
}
