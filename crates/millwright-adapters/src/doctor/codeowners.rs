//! A reader for CODEOWNERS files, for lint `MW-S010`.
//!
//! The file is repository data, so the matcher must stay cheap on any input. It matches with a
//! table, never with backtracking. The last rule that matches a path decides the owners, as on
//! GitHub, and a rule with no owner removes ownership from the paths that it matches.

use std::collections::BTreeMap;

/// Where GitHub looks for the file, in order. The first file that exists is the only one used.
pub const LOCATIONS: [&str; 3] = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

/// The longest pattern that the matcher accepts. A longer pattern never matches.
const MAX_PATTERN: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    /// `**/`: zero or more whole directories.
    AnyDirs,
    /// `**`: any run of characters, including `/`.
    Any,
    /// `*`: any run of characters except `/`.
    Star,
    /// `?`: one character except `/`.
    One,
    Literal(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    tokens: Vec<Token>,
    anchored: bool,
    directory_only: bool,
    has_owner: bool,
}

/// A parsed CODEOWNERS file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Codeowners {
    rules: Vec<Rule>,
}

impl Codeowners {
    /// Reads the text of a CODEOWNERS file. Comments and blank lines are skipped. Every owner
    /// counts, as if GitHub accepted all of them.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        Self::parse_checked(text, &BTreeMap::new())
    }

    /// Reads the text of a CODEOWNERS file, and drops the owners that GitHub rejects.
    /// `rejected` maps a 1-based line number to the number of owners on it that GitHub
    /// rejects. A line with no owner left removes ownership, as a line with no owner does.
    #[must_use]
    pub fn parse_checked(text: &str, rejected: &BTreeMap<usize, usize>) -> Self {
        let rules = text
            .lines()
            .enumerate()
            .filter_map(|(index, line)| {
                let bad = rejected.get(&(index + 1)).copied().unwrap_or(0);
                parse_line(line, bad)
            })
            .collect();
        Self { rules }
    }

    /// Whether a named owner covers the file at `path`, a path from the repository root.
    #[must_use]
    pub fn covers(&self, path: &str) -> bool {
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        self.rules
            .iter()
            .rev()
            .find(|rule| rule_matches(rule, &parts))
            .is_some_and(|rule| rule.has_owner)
    }
}

fn parse_line(line: &str, rejected_owners: usize) -> Option<Rule> {
    let content = line.split('#').next().unwrap_or_default();
    let mut words = content.split_whitespace();
    let pattern = words.next()?;
    let has_owner = words.count() > rejected_owners;
    if pattern.len() > MAX_PATTERN {
        return None;
    }
    let directory_only = pattern.ends_with('/');
    let body = pattern.trim_end_matches('/');
    let anchored = pattern.starts_with('/') || body.contains('/');
    Some(Rule {
        tokens: tokenize(body.trim_start_matches('/')),
        anchored,
        directory_only,
        has_owner,
    })
}

fn tokenize(pattern: &str) -> Vec<Token> {
    let bytes = pattern.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let rest = &bytes[index..];
        if rest.starts_with(b"**/") {
            tokens.push(Token::AnyDirs);
            index += 3;
        } else if rest.starts_with(b"**") {
            tokens.push(Token::Any);
            index += 2;
        } else {
            tokens.push(match rest[0] {
                b'*' => Token::Star,
                b'?' => Token::One,
                byte => Token::Literal(byte),
            });
            index += 1;
        }
    }
    tokens
}

/// A rule that matches a directory covers every path below it, so the rule is tried on each
/// leading part of the path. A directory-only rule never matches the last part: that is a file.
fn rule_matches(rule: &Rule, parts: &[&str]) -> bool {
    let last = if rule.directory_only {
        parts.len().saturating_sub(1)
    } else {
        parts.len()
    };
    if rule.anchored {
        (1..=last).any(|end| glob(&rule.tokens, parts[..end].join("/").as_bytes()))
    } else {
        parts[..last]
            .iter()
            .any(|part| glob(&rule.tokens, part.as_bytes()))
    }
}

/// Matches `text` against `tokens` with a table of (token, byte) positions. The work is at most
/// the product of the two lengths.
fn glob(tokens: &[Token], text: &[u8]) -> bool {
    let width = text.len() + 1;
    let mut table = vec![false; (tokens.len() + 1) * width];
    table[tokens.len() * width + text.len()] = true;
    for token_at in (0..tokens.len()).rev() {
        for text_at in (0..=text.len()).rev() {
            let cell = Cell {
                table: &table,
                width,
            };
            let matched = step(&cell, tokens[token_at], text, token_at, text_at);
            table[token_at * width + text_at] = matched;
        }
    }
    table[0]
}

struct Cell<'a> {
    table: &'a [bool],
    width: usize,
}

impl Cell<'_> {
    fn at(&self, token: usize, text: usize) -> bool {
        self.table[token * self.width + text]
    }
}

fn step(cell: &Cell<'_>, token: Token, text: &[u8], token_at: usize, at: usize) -> bool {
    let next = token_at + 1;
    let in_part = text.get(at).is_some_and(|byte| *byte != b'/');
    match token {
        Token::Literal(byte) => text.get(at) == Some(&byte) && cell.at(next, at + 1),
        Token::One => in_part && cell.at(next, at + 1),
        Token::Star => cell.at(next, at) || (in_part && cell.at(token_at, at + 1)),
        Token::Any => cell.at(next, at) || (at < text.len() && cell.at(token_at, at + 1)),
        Token::AnyDirs => {
            cell.at(next, at) || {
                let slash = text[at..].iter().position(|byte| *byte == b'/');
                slash.is_some_and(|offset| cell.at(token_at, at + offset + 1))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covered(file: &str, path: &str) -> bool {
        Codeowners::parse(file).covers(path)
    }

    #[test]
    fn a_directory_rule_covers_everything_below_it() {
        let file = "/.millwright/ @acme/platform\n";
        assert!(covered(file, ".millwright/agents/coder.md"));
        assert!(covered(file, ".millwright/agents/_factory.md"));
        assert!(!covered(file, "src/.millwright/agents/coder.md"));
        assert!(!covered(file, "docs/readme.md"));
    }

    #[test]
    fn a_rule_without_a_slash_matches_at_any_depth() {
        let file = "workflows @alice\n";
        assert!(covered(file, ".github/workflows/ci.yml"));
        assert!(covered(file, "workflows/ci.yml"));
        assert!(!covered(file, ".github/actions/ci.yml"));
    }

    #[test]
    fn a_rule_with_a_middle_slash_is_anchored_at_the_root() {
        let file = ".github/workflows @alice\n";
        assert!(covered(file, ".github/workflows/ci.yml"));
        assert!(!covered(file, "sub/.github/workflows/ci.yml"));
    }

    #[test]
    fn stars_stay_inside_one_directory_and_double_stars_cross() {
        assert!(covered(
            "/.github/workflows/*.yml @alice\n",
            ".github/workflows/ci.yml"
        ));
        assert!(!covered(
            "/.github/*.yml @alice\n",
            ".github/workflows/ci.yml"
        ));
        assert!(covered("/.github/** @alice\n", ".github/workflows/ci.yml"));
        assert!(covered(
            "**/workflows/ @alice\n",
            ".github/workflows/ci.yml"
        ));
        assert!(covered("**/workflows/ @alice\n", "workflows/ci.yml"));
        assert!(covered("* @alice\n", ".millwright/agents/coder.md"));
    }

    #[test]
    fn the_last_matching_rule_decides() {
        let file = "* @alice\n/.github/workflows/ @acme/security\n";
        assert!(covered(file, ".github/workflows/ci.yml"));
        let removed = "* @alice\n/.github/workflows/\n";
        assert!(!covered(removed, ".github/workflows/ci.yml"));
        assert!(covered(removed, "src/main.rs"));
    }

    #[test]
    fn comments_blank_lines_and_trailing_comments_are_ignored() {
        let file = "# owners\n\n/.github/ @alice # the workflows\n";
        assert!(covered(file, ".github/workflows/ci.yml"));
        assert!(!covered("# /.github/ @alice\n", ".github/workflows/ci.yml"));
    }

    #[test]
    fn a_directory_only_rule_does_not_match_a_file_of_that_name() {
        assert!(!covered("/workflows/ @alice\n", "workflows"));
        assert!(covered("/workflows @alice\n", "workflows"));
    }

    #[test]
    fn a_hostile_pattern_stays_cheap() {
        let pattern = "*a".repeat(200);
        let file = format!("{pattern} @alice\n");
        let path = "b".repeat(400);
        assert!(!covered(&file, &path));
        let too_long = format!("{} @alice\n", "a".repeat(MAX_PATTERN + 1));
        assert!(!covered(&too_long, "a"));
    }

    #[test]
    fn an_empty_file_covers_nothing() {
        assert!(!covered("", ".github/workflows/ci.yml"));
    }
}
