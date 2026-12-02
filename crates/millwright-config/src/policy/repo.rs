//! Repository names and the `owner/name` globs of `applies-to`.

use std::fmt;

/// A repository, as `owner/name`. GitHub names are case-insensitive, so equality is too.
#[derive(Debug, Clone, Eq)]
pub struct RepoName {
    owner: String,
    name: String,
}

impl RepoName {
    /// Reads `owner/name`. Both parts use letters, digits, `_`, `.`, and `-`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (owner, name) = text.split_once('/')?;
        let valid = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        };
        (valid(owner) && valid(name)).then(|| Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// The owner: a user or an organization.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The repository name without the owner.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl PartialEq for RepoName {
    fn eq(&self, other: &Self) -> bool {
        self.owner.eq_ignore_ascii_case(&other.owner) && self.name.eq_ignore_ascii_case(&other.name)
    }
}

impl fmt::Display for RepoName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.owner, self.name)
    }
}

/// An `owner/name` pattern. `*` matches any run of characters inside one part, and `?` matches
/// one character. A pattern never matches across the `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoGlob {
    owner: String,
    name: String,
}

impl RepoGlob {
    /// Reads a pattern with exactly one `/` and no empty part.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (owner, name) = text.split_once('/')?;
        let valid = |part: &str| {
            !part.is_empty()
                && part.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'*' | b'?')
                })
        };
        (valid(owner) && valid(name)).then(|| Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// Every repository of one owner: `owner/*`.
    #[must_use]
    pub fn owner_wide(owner: &str) -> Self {
        Self {
            owner: owner.to_owned(),
            name: "*".to_owned(),
        }
    }

    /// Every repository.
    #[must_use]
    pub fn everything() -> Self {
        Self {
            owner: "*".to_owned(),
            name: "*".to_owned(),
        }
    }

    /// Whether the pattern matches `repo`.
    #[must_use]
    pub fn matches(&self, repo: &RepoName) -> bool {
        matches_part(&self.owner, &repo.owner) && matches_part(&self.name, &repo.name)
    }
}

impl fmt::Display for RepoGlob {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.owner, self.name)
    }
}

/// Linear-time wildcard match, ignoring ASCII case.
fn matches_part(pattern: &str, text: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase().into_bytes();
    let text = text.to_ascii_lowercase().into_bytes();
    let (mut p, mut t) = (0, 0);
    let mut restart: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                restart = Some((p, t));
                p += 1;
            }
            Some(&byte) if byte == b'?' || byte == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match restart {
                Some((star, matched)) => {
                    p = star + 1;
                    t = matched + 1;
                    restart = Some((star, matched + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(text: &str) -> RepoName {
        RepoName::parse(text).expect("valid repository name")
    }

    fn glob(text: &str) -> RepoGlob {
        RepoGlob::parse(text).expect("valid glob")
    }

    #[test]
    fn names_need_an_owner_and_a_name() {
        for bad in ["acme", "acme/", "/web", "a/b/c", "acme/we b", ""] {
            assert!(RepoName::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(repo("Acme/Web"), repo("acme/web"));
    }

    #[test]
    fn a_glob_matches_inside_one_part() {
        assert!(glob("acme/*").matches(&repo("acme/web")));
        assert!(glob("acme/sandbox-*").matches(&repo("acme/sandbox-1")));
        assert!(!glob("acme/sandbox-*").matches(&repo("acme/web")));
        assert!(!glob("acme/*").matches(&repo("other/web")));
        assert!(glob("ACME/w?b").matches(&repo("acme/web")));
        assert!(glob("*/*").matches(&repo("a/b")));
        assert!(glob("acme/a*b*c").matches(&repo("acme/aXXbYYc")));
        assert!(!glob("acme/a*b*c").matches(&repo("acme/aXXbYY")));
    }

    #[test]
    fn globs_with_other_characters_are_rejected() {
        for bad in ["acme", "acme/**/x", "acme/[ab]", "acme/{a,b}", "/x"] {
            assert!(RepoGlob::parse(bad).is_none(), "{bad}");
        }
    }
}
