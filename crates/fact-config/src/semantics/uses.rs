//! The filters and tests that a template names, read from its tags.
//!
//! `MiniJinja`'s static analysis reports the variables a template reads, but not the filters or
//! tests it applies, and a render reaches only the branches that its data takes. So the names
//! are read from the text: the words after `|` and after `is` (or `is not`) inside `{{ }}` and
//! `{% %}`. String literals, comments, and `{% raw %}` blocks are skipped, so prose such as a
//! markdown table with a pipe is not a use.

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Filter,
    Test,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Use {
    pub kind: Kind,
    pub name: String,
}

#[must_use]
pub(super) fn uses(text: &str) -> Vec<Use> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at + 1 < bytes.len() {
        if bytes[at] != b'{' {
            at += 1;
            continue;
        }
        match bytes[at + 1] {
            b'#' => {
                at = text[at + 2..]
                    .find("#}")
                    .map_or(bytes.len(), |offset| at + 2 + offset + 2);
            }
            opener @ (b'{' | b'%') => {
                let close = if opener == b'{' { "}}" } else { "%}" };
                let start = at + 2;
                let end = closing(text, start, close).unwrap_or(bytes.len());
                scan_tag(text, start, end, &mut found);
                at = end + close.len();
                if opener == b'%' && text.get(start..end).is_some_and(|tag| tag.trim() == "raw") {
                    at = text[at.min(bytes.len())..]
                        .find("endraw")
                        .map_or(bytes.len(), |offset| at + offset + "endraw".len());
                }
            }
            _ => at += 1,
        }
    }
    found
}

/// The index where `close` starts, outside string literals, or `None` when it never does.
fn closing(text: &str, start: usize, close: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = start;
    while at < bytes.len() {
        match bytes[at] {
            quote @ (b'"' | b'\'') => at = string_end(bytes, at, quote),
            _ if bytes[at..].starts_with(close.as_bytes()) => return Some(at),
            _ => at += 1,
        }
    }
    None
}

/// The index just past the string literal that starts at `at`.
fn string_end(bytes: &[u8], at: usize, quote: u8) -> usize {
    let mut index = at + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            byte if byte == quote => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn scan_tag(text: &str, start: usize, end: usize, found: &mut Vec<Use>) {
    let bytes = text.as_bytes();
    let mut at = start;
    while at < end {
        match bytes[at] {
            quote @ (b'"' | b'\'') => at = string_end(bytes, at, quote),
            b'|' if bytes.get(at + 1) == Some(&b'|') => at += 2,
            b'|' => {
                let name_at = skip_space(bytes, at + 1, end);
                let (name, after) = word(bytes, name_at, end);
                if !name.is_empty() {
                    found.push(Use {
                        kind: Kind::Filter,
                        name: name.to_owned(),
                    });
                }
                at = after;
            }
            byte if is_word_start(byte) => {
                let (word_text, after) = word(bytes, at, end);
                let follows_dot = at > start && bytes[at - 1] == b'.';
                if word_text == "is" && !follows_dot {
                    let mut name_at = skip_space(bytes, after, end);
                    let (first, first_after) = word(bytes, name_at, end);
                    if first == "not" {
                        name_at = skip_space(bytes, first_after, end);
                    }
                    let (name, _) = word(bytes, name_at, end);
                    if !name.is_empty() {
                        found.push(Use {
                            kind: Kind::Test,
                            name: name.to_owned(),
                        });
                    }
                }
                at = after;
            }
            _ => at += 1,
        }
    }
}

fn skip_space(bytes: &[u8], mut at: usize, end: usize) -> usize {
    while at < end && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    at
}

/// The identifier at `at` and the index just past it, or an empty word when there is none.
fn word(bytes: &[u8], at: usize, end: usize) -> (&str, usize) {
    if at >= end || !is_word_start(bytes[at]) {
        return ("", at);
    }
    let mut stop = at;
    while stop < end && is_word_byte(bytes[stop]) {
        stop += 1;
    }
    (
        std::str::from_utf8(&bytes[at..stop]).unwrap_or_default(),
        stop,
    )
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[cfg(test)]
mod tests {
    use super::{Kind, Use, uses};

    fn filter(name: &str) -> Use {
        Use {
            kind: Kind::Filter,
            name: name.to_owned(),
        }
    }

    fn test(name: &str) -> Use {
        Use {
            kind: Kind::Test,
            name: name.to_owned(),
        }
    }

    #[test]
    fn finds_filters_and_tests_in_every_tag() {
        let text = "{{ a | upper | trim }}{% if b is defined %}{% if c is not none %}";
        assert_eq!(
            uses(text),
            [
                filter("upper"),
                filter("trim"),
                test("defined"),
                test("none")
            ]
        );
    }

    #[test]
    fn finds_a_use_in_a_branch_that_no_data_takes() {
        let text = "{% if item.title == \"release\" %}{{ item.title | misspelled }}{% endif %}";
        assert_eq!(uses(text), [filter("misspelled")]);
    }

    #[test]
    fn skips_strings_comments_and_plain_text() {
        let text = "| a | b |\n{# {{ x | commented }} #}{{ \"| quoted\" ~ 'x | y' }}";
        assert!(uses(text).is_empty(), "{:?}", uses(text));
    }

    #[test]
    fn skips_a_raw_block() {
        let text = "{% raw %}{{ x | not_a_filter }}{% endraw %}{{ y | real }}";
        assert_eq!(uses(text), [filter("real")]);
    }

    #[test]
    fn a_dotted_or_longer_word_is_not_a_test() {
        assert_eq!(uses("{{ this.is | label }}"), [filter("label")]);
        assert_eq!(uses("{{ island | label }}"), [filter("label")]);
    }

    #[test]
    fn a_double_pipe_is_not_a_filter() {
        assert_eq!(uses("{{ a || b }}"), Vec::<Use>::new());
    }
}
