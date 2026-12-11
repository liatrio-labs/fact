//! Resource addresses: `<adapter>.<kind>.<name>`, for example `github-issues.label.fact:running`
//! (`docs/specs/0005-state-and-reconcile.md`, "Resource addresses").

use std::fmt;

/// The address of one thing that fact manages.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address {
    adapter: String,
    repository: Option<String>,
    kind: String,
    name: String,
}

impl Address {
    /// An address from its three parts.
    #[must_use]
    pub fn new(
        adapter: impl Into<String>,
        kind: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            adapter: adapter.into(),
            repository: None,
            kind: kind.into(),
            name: name.into(),
        }
    }

    /// The same thing in a target repository of a factory repository: `github[acme/api].label.fact`.
    #[must_use]
    pub fn in_repository(mut self, repository: impl Into<String>) -> Self {
        self.repository = Some(repository.into());
        self
    }

    /// Reads `adapter.kind.name` or `adapter[owner/name].kind.name`. The name may hold dots and
    /// colons.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (head, repository, rest) = match (text.find('['), text.find('.')) {
            (Some(open), Some(dot)) if open < dot => {
                let close = text.find("].")?;
                (
                    &text[..open],
                    Some(&text[open + 1..close]),
                    &text[close + 2..],
                )
            }
            _ => {
                let (head, rest) = text.split_once('.')?;
                (head, None, rest)
            }
        };
        let (kind, name) = rest.split_once('.')?;
        if head.is_empty() || kind.is_empty() || name.is_empty() || repository == Some("") {
            return None;
        }
        let address = Self::new(head, kind, name);
        Some(match repository {
            Some(repository) => address.in_repository(repository),
            None => address,
        })
    }

    /// The target repository, as `owner/name`, or `None` for the home repository.
    #[must_use]
    pub fn repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }

    /// The adapter, for example `github-issues`.
    #[must_use]
    pub fn adapter(&self) -> &str {
        &self.adapter
    }

    /// The kind of resource, for example `label`.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The name of the resource.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The short form, without the adapter: `label.fact:running`. A target repository stays in it:
    /// `[acme/api].workflow.fact-forward`.
    #[must_use]
    pub fn short(&self) -> String {
        match &self.repository {
            Some(repository) => format!("[{repository}].{}.{}", self.kind, self.name),
            None => format!("{}.{}", self.kind, self.name),
        }
    }

    /// The key that says two addresses name the same thing. GitHub treats label names as
    /// equal when they differ only in case, so a label's key ignores case.
    #[must_use]
    pub fn key(&self) -> String {
        if self.kind == "label" {
            format!(
                "{}.{}.{}",
                self.adapter,
                self.kind,
                self.name.to_lowercase()
            )
        } else {
            self.to_string()
        }
    }

    /// True when `pattern` names this address. A pattern is the full address or the short form,
    /// and `*` stands for any text.
    #[must_use]
    pub fn matches(&self, pattern: &str) -> bool {
        glob(pattern, &self.to_string()) || glob(pattern, &self.short())
    }
}

impl fmt::Display for Address {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repository {
            Some(repository) => write!(
                formatter,
                "{}[{repository}].{}.{}",
                self.adapter, self.kind, self.name
            ),
            None => write!(formatter, "{}.{}.{}", self.adapter, self.kind, self.name),
        }
    }
}

/// True when `text` matches `pattern`, where `*` stands for any run of characters.
#[must_use]
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let Some((first, rest)) = parts.split_first() else {
        return text.is_empty();
    };
    let Some(mut remaining) = text.strip_prefix(first) else {
        return false;
    };
    let Some((last, middle)) = rest.split_last() else {
        return remaining.is_empty();
    };
    for part in middle {
        let Some(at) = remaining.find(part) else {
            return false;
        };
        remaining = &remaining[at + part.len()..];
    }
    remaining.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_has_three_parts_and_the_name_may_hold_dots_and_colons() {
        let address = Address::parse("github-issues.label.fact:stage:planner").expect("parses");
        assert_eq!(address.adapter(), "github-issues");
        assert_eq!(address.kind(), "label");
        assert_eq!(address.name(), "fact:stage:planner");
        assert_eq!(
            address.to_string(),
            "github-issues.label.fact:stage:planner"
        );
        assert_eq!(address.short(), "label.fact:stage:planner");
        let dotted = Address::parse("github.secret.A.B").expect("parses");
        assert_eq!(dotted.name(), "A.B");
    }

    #[test]
    fn an_address_in_a_target_repository_names_it_in_brackets() {
        let address =
            Address::new("github-actions", "workflow", "fact-forward").in_repository("acme/api.v2");
        assert_eq!(
            address.to_string(),
            "github-actions[acme/api.v2].workflow.fact-forward"
        );
        assert_eq!(address.short(), "[acme/api.v2].workflow.fact-forward");
        assert_eq!(address.repository(), Some("acme/api.v2"));
        assert_eq!(Address::parse(&address.to_string()), Some(address.clone()));
        assert_ne!(
            address,
            Address::new("github-actions", "workflow", "fact-forward")
        );
        assert!(!address.matches("workflow.fact-forward"));
        assert!(address.matches("*[acme/api.v2]*"));
        assert_eq!(Address::parse("github[].label.x"), None);
    }

    #[test]
    fn text_with_fewer_than_three_parts_is_not_an_address() {
        assert_eq!(Address::parse("label"), None);
        assert_eq!(Address::parse("label.x"), None);
        assert_eq!(Address::parse("a..b"), None);
    }

    #[test]
    fn globs_match_the_full_address_and_the_short_form() {
        let address = Address::new("github-issues", "label", "fact:stage:planner");
        assert!(address.matches("label.*"));
        assert!(address.matches("github-issues.label.*"));
        assert!(address.matches("label.fact:stage:*"));
        assert!(address.matches("*planner"));
        assert!(address.matches("label.fact:stage:planner"));
        assert!(!address.matches("secret.*"));
        assert!(!address.matches("label.fact:stage"));
    }

    #[test]
    fn glob_handles_stars_in_every_position() {
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXcYYb"));
        assert!(glob("a**c", "ac"));
        assert!(!glob("abc", "abcd"));
        assert!(glob("", ""));
    }

    #[test]
    fn label_keys_ignore_case_and_other_kinds_do_not() {
        let upper = Address::new("github-issues", "label", "Factory");
        let lower = Address::new("github-issues", "label", "factory");
        assert_eq!(upper.key(), lower.key());
        let a = Address::new("github", "secret", "FACT_A");
        let b = Address::new("github", "secret", "fact_a");
        assert_ne!(a.key(), b.key());
    }
}
