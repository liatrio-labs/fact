//! The factory-change check (`docs/specs/0007-security.md`, "Runtime controls").
//!
//! A diff that touches a factory path, or changes an authority key of an agent file, stops the
//! task until a person with at least `maintain` access comments `/mw resume`. The check runs in
//! mw and does not depend on any agent's permissions. The functions here are pure: the caller
//! reads the paths and the two versions of the files.

use millwright_config::plan::AuthorityChange;

use crate::record::Pause;

/// Where GitHub Actions reads workflow files.
const WORKFLOWS: &str = ".github/workflows";

/// The longest value shown in a pause comment.
const SHOWN: usize = 160;

/// The most paths and keys a pause comment lists. The rest are counted.
const LISTED: usize = 30;

/// An authority key of an agent file that a diff changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyChange {
    pub agent: String,
    /// The dotted key, such as `outputs.open-pr.max`.
    pub key: String,
    /// The value before, or `None` when the key is new.
    pub before: Option<String>,
    /// The value after, or `None` when the key is gone.
    pub after: Option<String>,
}

impl From<&AuthorityChange> for KeyChange {
    fn from(change: &AuthorityChange) -> Self {
        KeyChange {
            agent: change.agent.clone(),
            key: change.key.clone(),
            before: change.before.clone(),
            after: change.after.clone(),
        }
    }
}

/// What a diff changes in the factory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touch {
    /// The factory paths the diff touches, in the order the diff lists them.
    pub paths: Vec<String>,
    pub keys: Vec<KeyChange>,
}

impl Touch {
    /// A diff that changes nothing the factory protects.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.keys.is_empty()
    }

    /// The pause that the diff causes. Only a person with `maintain` access may lift it.
    #[must_use]
    pub fn pause(&self) -> Pause {
        let reason = if self.keys.is_empty() {
            format!("the diff touches {} factory path(s)", self.paths.len())
        } else {
            format!(
                "the diff changes {} authority key(s) and touches {} factory path(s)",
                self.keys.len(),
                self.paths.len()
            )
        };
        Pause {
            reason,
            resume_role: "maintain".to_owned(),
        }
    }

    /// The comment for the task and for the pull request. Paths and values come from the diff,
    /// so they are shown as inert text: no markup, no mentions, no way to close the comment.
    #[must_use]
    pub fn message(&self) -> String {
        let mut lines = vec![
            "**millwright** paused this task: the change touches the factory itself.".to_owned(),
        ];
        if !self.paths.is_empty() {
            lines.push(String::new());
            lines.push("Factory paths:".to_owned());
            lines.extend(
                self.paths
                    .iter()
                    .take(LISTED)
                    .map(|path| format!("- `{}`", inert(path))),
            );
            lines.extend(more(self.paths.len()));
        }
        if !self.keys.is_empty() {
            lines.push(String::new());
            lines.push("Authority keys that change:".to_owned());
            lines.extend(self.keys.iter().take(LISTED).map(|change| {
                format!(
                    "- `{}` `{}`: {} -> {}",
                    inert(&change.agent),
                    inert(&change.key),
                    shown(change.before.as_deref()),
                    shown(change.after.as_deref()),
                )
            }));
            lines.extend(more(self.keys.len()));
        }
        lines.push(String::new());
        lines.push(
            "The task moves again after a person with at least `maintain` access reviews \
             the change and comments `/mw resume`."
                .to_owned(),
        );
        lines.join("\n")
    }
}

fn more(total: usize) -> Option<String> {
    (total > LISTED).then(|| format!("- and {} more", total - LISTED))
}

fn shown(value: Option<&str>) -> String {
    match value {
        Some(value) => format!("`{}`", inert(value)),
        None => "none".to_owned(),
    }
}

/// Text that is safe between backticks in a comment: one line, no backticks, no markup, and no
/// more than [`SHOWN`] characters.
fn inert(value: &str) -> String {
    let mut text = String::new();
    for (count, character) in value.chars().enumerate() {
        if count == SHOWN {
            text.push_str("...");
            break;
        }
        text.push(match character {
            '`' | '<' | '>' | '@' => '\'',
            other if other.is_control() => ' ',
            other => other,
        });
    }
    text
}

/// The paths of `changed` that belong to the factory: the generated workflows and everything
/// below the factory `directory`, which holds the agent files, `_factory.md`, and
/// `millwright.lock`. Names compare without regard to case, so a case-insensitive checkout
/// cannot slip a path past the check.
#[must_use]
pub fn factory_paths<'a>(
    changed: impl IntoIterator<Item = &'a str>,
    directory: &str,
) -> Vec<String> {
    let directory = trim(directory).to_ascii_lowercase();
    changed
        .into_iter()
        .filter(|path| {
            let path = trim(path).to_ascii_lowercase();
            is_below(&path, WORKFLOWS) || in_factory(&path, &directory)
        })
        .map(str::to_owned)
        .collect()
}

fn trim(path: &str) -> &str {
    path.trim_start_matches("./").trim_matches('/')
}

/// A factory kept at the top of the repository owns only the Markdown files and the lockfile
/// there, not everything below the top.
fn in_factory(path: &str, directory: &str) -> bool {
    if directory == "." {
        return !path.contains('/') && (is_markdown(path) || path == "millwright.lock");
    }
    is_below(path, directory)
}

fn is_markdown(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

fn is_below(path: &str, directory: &str) -> bool {
    !directory.is_empty()
        && path
            .strip_prefix(directory)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests;
