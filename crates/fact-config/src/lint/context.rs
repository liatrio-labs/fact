//! What the security lint needs to know that the agent files do not say: who can see the
//! repository, and what day it is.

use std::fmt;

use crate::policy::Date;

/// Who can see the repository that holds the factory.
///
/// The files never say, so the caller supplies it. `fact validate --visibility` does today, and
/// the GitHub client will read it later. An unknown visibility is treated as private, because
/// a private repository is the common home of a factory and the lint must not pass a design on
/// a guess that the repository is public.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    /// Anyone can read the repository.
    Public,
    /// Only people it is shared with can read it.
    Private,
    /// Only members of the organization or enterprise can read it.
    Internal,
    /// Not given. Treated as private.
    #[default]
    Unknown,
}

impl Visibility {
    /// Reads `public`, `private`, or `internal`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "public" => Some(Self::Public),
            "private" => Some(Self::Private),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }

    /// Whether anyone can read the repository, so text that fact writes there is public.
    #[must_use]
    pub fn is_public(self) -> bool {
        self == Self::Public
    }
}

impl fmt::Display for Visibility {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Public => "public",
            Self::Private => "private",
            Self::Internal => "internal",
            Self::Unknown => "of unknown visibility",
        })
    }
}

/// The facts a caller supplies to the lint.
#[derive(Debug, Clone, Copy, Default)]
pub struct Context {
    /// Today in UTC. A risk acceptance is honored through its `expires` day. Without a date the
    /// lint cannot tell that one has expired, so none does. fact's commands always give one.
    pub today: Option<Date>,
    /// Who can see the repository.
    pub visibility: Visibility,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_three_words_parse() {
        assert_eq!(Visibility::parse("public"), Some(Visibility::Public));
        assert_eq!(Visibility::parse("internal"), Some(Visibility::Internal));
        assert_eq!(Visibility::parse("Public"), None);
        assert_eq!(Visibility::parse("unknown"), None);
    }

    #[test]
    fn only_public_is_public() {
        assert!(Visibility::Public.is_public());
        for other in [
            Visibility::Private,
            Visibility::Internal,
            Visibility::Unknown,
        ] {
            assert!(!other.is_public());
        }
    }
}
