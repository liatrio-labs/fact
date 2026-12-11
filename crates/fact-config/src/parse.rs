//! Layer 2: YAML syntax, duplicate keys, and input budgets, for one frontmatter block.

use serde_saphyr::{Budget, DuplicateKeyPolicy, Error as YamlError, Location, Options, Spanned};

use crate::node::{Entry, Node};

/// The largest frontmatter that fact reads. Settings are small; prompts belong in the body.
pub const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;

/// A 1-based line and character column, relative to the start of the frontmatter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    /// The line, starting at 1.
    pub line: u64,
    /// The column, in characters, starting at 1.
    pub column: u64,
}

/// Why a frontmatter block did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// A key is set twice.
    Duplicate {
        /// The repeated key.
        key: String,
        /// Where the second copy is.
        at: Option<Position>,
    },
    /// The block is over a size or nesting limit.
    TooLarge {
        /// Where the limit was hit, when the parser says.
        at: Option<Position>,
    },
    /// The block is not valid YAML.
    Syntax {
        /// The parser's message.
        message: String,
        /// Where the parser stopped.
        at: Option<Position>,
    },
    /// The block is valid YAML, but its top level is not a map.
    NotAMapping {
        /// Where the value starts.
        at: Option<Position>,
    },
}

/// Parses the settings of one file into entries, in file order.
pub fn parse_entries(frontmatter: &str) -> Result<Vec<Entry>, ParseError> {
    if frontmatter.len() > MAX_FRONTMATTER_BYTES {
        return Err(ParseError::TooLarge { at: None });
    }
    match serde_saphyr::from_str_with_options::<Spanned<Node>>(frontmatter, options()) {
        Ok(root) => match root.value {
            Node::Map(entries) => Ok(entries),
            Node::Other(serde_json::Value::Null) => Ok(Vec::new()),
            _ => Err(ParseError::NotAMapping {
                at: Some(position(&root.referenced)),
            }),
        },
        Err(error) => match innermost(error) {
            YamlError::Eof { .. } => Ok(Vec::new()),
            error => Err(classify(error)),
        },
    }
}

/// serde-saphyr wraps errors that have a source snippet. The wrapper hides the kind of the
/// error, so the check needs the error it wraps.
fn innermost(error: YamlError) -> YamlError {
    match error {
        YamlError::WithSnippet { error, .. } => innermost(*error),
        other => other,
    }
}

fn options() -> Options {
    let mut options = Options::default();
    options.duplicate_keys = DuplicateKeyPolicy::Error;
    let mut budget = Budget::default();
    budget.max_depth = 32;
    budget.max_nodes = 10_000;
    budget.max_documents = 1;
    options.budget = Some(budget);
    options
}

fn classify(error: YamlError) -> ParseError {
    match error {
        YamlError::DuplicateMappingKey { key, location } => ParseError::Duplicate {
            key: key.unwrap_or_default(),
            at: Some(position(&location)),
        },
        YamlError::Budget { location, .. } => ParseError::TooLarge {
            at: Some(position(&location)),
        },
        other => {
            let message = other.to_string();
            ParseError::Syntax {
                message,
                at: other.location().as_ref().map(position),
            }
        }
    }
}

/// The position of a parsed value or key.
#[must_use]
pub fn position(location: &Location) -> Position {
    Position {
        line: location.line(),
        column: location.column(),
    }
}
