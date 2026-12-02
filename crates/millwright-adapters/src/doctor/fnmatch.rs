//! The path patterns of GitHub push rulesets.
//!
//! A ruleset restricts the paths that match an `fnmatch` pattern. A pattern that names a
//! directory does not cover the files in it, so `.github/workflows` alone blocks nothing. The
//! pattern is repository data, so the matcher uses a table and never backtracks.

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

/// Whether `pattern` matches all of `path`. The pattern is not anchored by a leading `/` and
/// has no special meaning for a trailing `/`: a pattern must match the path as written.
#[must_use]
pub fn matches(pattern: &str, path: &str) -> bool {
    if pattern.len() > MAX_PATTERN {
        return false;
    }
    let tokens = tokenize(pattern);
    let text = path.as_bytes();
    let width = text.len() + 1;
    let mut reached = vec![false; (tokens.len() + 1) * width];
    reached[0] = true;
    for (i, token) in tokens.iter().enumerate() {
        for j in 0..=text.len() {
            if !reached[i * width + j] {
                continue;
            }
            match token {
                Token::Literal(byte) => {
                    if text.get(j) == Some(byte) {
                        reached[(i + 1) * width + j + 1] = true;
                    }
                }
                Token::One => {
                    if text.get(j).is_some_and(|byte| *byte != b'/') {
                        reached[(i + 1) * width + j + 1] = true;
                    }
                }
                Token::Star | Token::Any => {
                    reached[(i + 1) * width + j] = true;
                    let next = text
                        .get(j)
                        .is_some_and(|byte| *token == Token::Any || *byte != b'/');
                    if next {
                        reached[i * width + j + 1] = true;
                    }
                }
                Token::AnyDirs => {
                    reached[(i + 1) * width + j] = true;
                    if let Some(slash) = text[j..].iter().position(|byte| *byte == b'/') {
                        reached[i * width + j + slash + 1] = true;
                    }
                }
            }
        }
    }
    reached[tokens.len() * width + text.len()]
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn a_directory_name_does_not_cover_its_files() {
        assert!(!matches(".github/workflows", ".github/workflows/ci.yml"));
        assert!(!matches(".github/workflows/", ".github/workflows/ci.yml"));
        assert!(!matches("/.github/workflows/", ".github/workflows/ci.yml"));
    }

    #[test]
    fn stars_follow_fnmatch() {
        assert!(matches(".github/workflows/**", ".github/workflows/ci.yml"));
        assert!(matches(".github/workflows/*", ".github/workflows/ci.yml"));
        assert!(matches(".github/**", ".github/workflows/ci.yml"));
        assert!(matches(".github/**/*", ".github/workflows/ci.yml"));
        assert!(matches("**", ".github/workflows/ci.yml"));
        assert!(matches(
            ".github/workflows/*.yml",
            ".github/workflows/ci.yml"
        ));
        assert!(!matches(
            ".github/workflows/*.yml",
            ".github/workflows/ci.yaml"
        ));
        assert!(!matches(".github/*", ".github/workflows/ci.yml"));
        assert!(matches(
            ".github/workflows/c?.yml",
            ".github/workflows/ci.yml"
        ));
    }

    #[test]
    fn a_double_star_directory_matches_zero_or_more_directories() {
        assert!(matches(".github/**/ci.yml", ".github/ci.yml"));
        assert!(matches(".github/**/ci.yml", ".github/workflows/ci.yml"));
        assert!(!matches(".github/**/ci.yml", ".github/workflows/cd.yml"));
    }

    #[test]
    fn a_hostile_pattern_stays_cheap() {
        let pattern = format!("{}b", "*a".repeat(200));
        assert!(!matches(&pattern, &"a".repeat(2000)));
        assert!(!matches(&"a".repeat(600), &"a".repeat(600)));
    }
}
