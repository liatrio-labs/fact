//! Labels on GitHub issues: what fact wants, what exists, and how the two are compared
//! (`docs/specs/0005-state-and-reconcile.md`, "Ownership markers (GitHub)").
//!
//! A label is compared on its name, its color in lowercase, and its description. fact owns a
//! label when the description ends with the marker or the inventory lists it. A label that
//! fact adopts, or that an agent file only names, keeps whatever color it has: fact sets a color
//! for the labels it creates for stages and statuses and for no others.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::address::Address;
use super::engine::{Blocked, Desired, Found};

/// The adapter that owns labels.
pub const ADAPTER: &str = "github-issues";
/// The kind of resource.
pub const KIND: &str = "label";
/// The end of the description of every label that fact manages.
pub const MARKER: &str = "(managed by fact)";
/// GitHub's limit for the length of a label name.
pub const MAX_NAME: usize = 50;
/// GitHub's limit for the length of a label description.
pub const MAX_DESCRIPTION: usize = 100;

const STAGE_COLORS: &[&str] = &[
    "5319e7", "1d76db", "fbca04", "0e8a16", "d93f0b", "006b75", "bfd4f2", "c2e0c6",
];
const QUEUED_COLOR: &str = "c5def5";

/// What a label is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// The label that starts the pipeline.
    Intake,
    /// The task is at this agent.
    Stage(String),
    /// The task waits for a free slot.
    Queued,
    /// A task status: `running`, `waiting`, `failed`, `done`, or `paused`.
    Status(String),
    /// A label that an agent file names.
    Referenced,
    /// The task targets this repository (factory repository layout).
    Target(String),
}

/// A label that the files want.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// The name.
    pub name: String,
    /// What it is for.
    pub purpose: Purpose,
    /// Where the files ask for it.
    pub why: Vec<String>,
}

/// A label as GitHub returns it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Label {
    /// The name.
    pub name: String,
    /// The color, six hex digits.
    #[serde(default)]
    pub color: String,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// GitHub's global id, when it returned one.
    #[serde(default)]
    pub node_id: Option<String>,
}

/// The address of a label.
#[must_use]
pub fn address(name: &str) -> Address {
    Address::new(ADAPTER, KIND, name)
}

/// The labels the files want, as things to compare. Stage labels take their colors in order.
#[must_use]
pub fn desired(wanted: &[Wanted]) -> Vec<Desired> {
    let mut stages = 0_usize;
    wanted
        .iter()
        .map(|label| {
            let mut fields = BTreeMap::new();
            fields.insert("name".to_owned(), label.name.clone());
            fields.insert("description".to_owned(), describe(&label.purpose));
            let color = match &label.purpose {
                Purpose::Stage(_) => {
                    let color = STAGE_COLORS[stages % STAGE_COLORS.len()];
                    stages += 1;
                    Some(color)
                }
                Purpose::Queued => Some(QUEUED_COLOR),
                Purpose::Status(status) => Some(status_color(status)),
                Purpose::Intake | Purpose::Referenced | Purpose::Target(_) => None,
            };
            if let Some(color) = color {
                fields.insert("color".to_owned(), color.to_owned());
            }
            Desired {
                address: address(&label.name),
                fields,
                why: label.why.clone(),
                blocked: too_long(&label.name),
            }
        })
        .collect()
}

/// The labels that exist, as things to compare.
#[must_use]
pub fn found(labels: &[Label]) -> Vec<Found> {
    labels
        .iter()
        .map(|label| {
            let description = label.description.clone().unwrap_or_default();
            let mut fields = BTreeMap::new();
            fields.insert("name".to_owned(), label.name.clone());
            fields.insert("color".to_owned(), label.color.to_lowercase());
            fields.insert("description".to_owned(), description.clone());
            Found {
                address: address(&label.name),
                fields,
                marked: description.trim_end().ends_with(MARKER),
            }
        })
        .collect()
}

fn too_long(name: &str) -> Option<Blocked> {
    let length = name.chars().count();
    (length > MAX_NAME).then(|| Blocked {
        reason: format!("the label name is {length} characters and GitHub allows {MAX_NAME}"),
        help: vec!["use a shorter agent id, or a shorter `project-tool.labels.prefix`".to_owned()],
    })
}

fn describe(purpose: &Purpose) -> String {
    let text = match purpose {
        Purpose::Intake => "Hands an issue to the factory".to_owned(),
        Purpose::Stage(id) => format!("Task is at agent {id}"),
        Purpose::Queued => "Task waits for a free slot".to_owned(),
        Purpose::Status(status) => match status.as_str() {
            "running" => "A stage is running".to_owned(),
            "waiting" => "Task waits for a person".to_owned(),
            "failed" => "The last stage failed".to_owned(),
            "done" => "The pipeline finished".to_owned(),
            "paused" => "Task is paused".to_owned(),
            other => format!("Task status {other}"),
        },
        Purpose::Referenced => "Used by the factory".to_owned(),
        Purpose::Target(repository) => format!("Task targets {repository}"),
    };
    let room = MAX_DESCRIPTION - MARKER.chars().count() - 1;
    let text = if text.chars().count() > room {
        let kept: String = text.chars().take(room.saturating_sub(1)).collect();
        format!("{kept}…")
    } else {
        text
    };
    format!("{text} {MARKER}")
}

fn status_color(status: &str) -> &'static str {
    match status {
        "running" => "0e8a16",
        "waiting" => "fbca04",
        "failed" => "d73a4a",
        "done" => "6f42c1",
        _ => "8b949e",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(name: &str, purpose: Purpose) -> Wanted {
        Wanted {
            name: name.to_owned(),
            purpose,
            why: vec!["test".to_owned()],
        }
    }

    fn field<'a>(item: &'a Desired, name: &str) -> Option<&'a str> {
        item.fields.get(name).map(String::as_str)
    }

    #[test]
    fn stage_labels_take_the_palette_in_order_and_say_which_agent() {
        let items = desired(&[
            wanted("fact:stage:planner", Purpose::Stage("planner".to_owned())),
            wanted("fact:stage:coder", Purpose::Stage("coder".to_owned())),
        ]);
        assert_eq!(field(&items[0], "color"), Some("5319e7"));
        assert_eq!(field(&items[1], "color"), Some("1d76db"));
        assert_eq!(
            field(&items[1], "description"),
            Some("Task is at agent coder (managed by fact)")
        );
    }

    #[test]
    fn intake_and_referenced_labels_have_no_managed_color() {
        let items = desired(&[
            wanted("factory", Purpose::Intake),
            wanted("needs-tests", Purpose::Referenced),
        ]);
        assert!(items.iter().all(|item| field(item, "color").is_none()));
        assert!(
            items.iter().all(|item| {
                field(item, "description").is_some_and(|text| text.ends_with(MARKER))
            })
        );
    }

    #[test]
    fn every_description_fits_and_ends_with_the_marker() {
        let long = "a".repeat(120);
        let items = desired(&[wanted("fact:stage:x", Purpose::Stage(long))]);
        let text = field(&items[0], "description").expect("a description");
        assert!(text.chars().count() <= MAX_DESCRIPTION);
        assert!(text.ends_with(MARKER));
    }

    #[test]
    fn a_name_over_the_limit_is_blocked() {
        let name = format!("fact:stage:{}", "a".repeat(50));
        let items = desired(&[wanted(&name, Purpose::Stage("a".to_owned()))]);
        assert!(items[0].blocked.is_some());
        let ok = desired(&[wanted("fact:stage:a", Purpose::Stage("a".to_owned()))]);
        assert!(ok[0].blocked.is_none());
    }

    #[test]
    fn found_labels_are_normalized_and_marked() {
        let labels = vec![
            Label {
                name: "fact:done".to_owned(),
                color: "6F42C1".to_owned(),
                description: Some("The pipeline finished (managed by fact)".to_owned()),
                node_id: None,
            },
            Label {
                name: "bug".to_owned(),
                color: "d73a4a".to_owned(),
                description: None,
                node_id: None,
            },
        ];
        let items = found(&labels);
        assert!(items[0].marked);
        assert_eq!(
            items[0].fields.get("color").map(String::as_str),
            Some("6f42c1")
        );
        assert!(!items[1].marked);
        assert_eq!(
            items[1].fields.get("description").map(String::as_str),
            Some("")
        );
    }
}
