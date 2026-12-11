//! How a stage marker looks as labels, and how labels read back as a marker
//! (`docs/specs/0005-state-and-reconcile.md`, "GitHub adapter: labels").

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::model::{Stage, StageMarker, StageStatus};

/// The stage label of a task that waits for room. The task has no stage yet.
const QUEUED: &str = "queued";

/// The names of the labels the adapter reads and writes, from one prefix such as `fact:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Names {
    prefix: String,
}

impl Names {
    pub(super) fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_owned(),
        }
    }

    fn stage_prefix(&self) -> String {
        format!("{}stage:", self.prefix)
    }

    fn status_name(&self, status: StageStatus) -> Option<String> {
        let word = match status {
            StageStatus::Queued | StageStatus::Closed => return None,
            StageStatus::Running => "running",
            StageStatus::Waiting => "waiting",
            StageStatus::Failed => "failed",
            StageStatus::Done => "done",
            StageStatus::Paused => "paused",
        };
        Some(format!("{}{word}", self.prefix))
    }

    /// Every status label, including `paused`, which no stage marker shows but a task can have.
    pub(super) fn status_labels(&self) -> Vec<String> {
        ["running", "waiting", "failed", "done", "paused"]
            .iter()
            .map(|word| format!("{}{word}", self.prefix))
            .collect()
    }

    /// The labels a marker shows, stage label last so that the job it starts finds the status.
    pub(super) fn wanted(&self, marker: &StageMarker) -> Vec<String> {
        let mut labels = Vec::new();
        if marker.status == StageStatus::Closed {
            return labels;
        }
        labels.extend(self.status_name(marker.status));
        let stage = if marker.status == StageStatus::Queued {
            QUEUED
        } else {
            marker.stage.as_str()
        };
        labels.push(format!("{}{stage}", self.stage_prefix()));
        labels
    }

    /// Whether a label is one that the marker owns.
    pub(super) fn owns(&self, label: &str) -> bool {
        label.starts_with(&self.stage_prefix()) || self.status_labels().iter().any(|s| s == label)
    }

    /// The target repository name that a `repo:` label names, for the factory repository layout.
    pub(super) fn target_of(&self, label: &str) -> Option<String> {
        label
            .strip_prefix(&format!("{}repo:", self.prefix))
            .map(str::to_owned)
    }

    /// The stage that a stage label names.
    pub(super) fn stage_of(&self, label: &str) -> Option<String> {
        label.strip_prefix(&self.stage_prefix()).map(str::to_owned)
    }

    /// The labels that search finds a task by. A done task is no longer in flight even while its
    /// issue stays open.
    pub(super) fn search_labels(&self) -> Vec<String> {
        let mut labels = self.status_labels();
        labels.retain(|label| !label.ends_with("done"));
        labels.push(format!("{}{QUEUED}", self.stage_prefix()));
        labels
    }

    /// The label of a done task.
    pub(super) fn done_label(&self) -> String {
        format!("{}done", self.prefix)
    }

    /// The marker the labels show, if they show one.
    pub(super) fn marker(&self, labels: &BTreeSet<String>) -> Option<StageMarker> {
        let stage_prefix = self.stage_prefix();
        let stage = labels
            .iter()
            .find_map(|label| label.strip_prefix(&stage_prefix))?;
        if stage == QUEUED {
            return Some(StageMarker {
                stage: Stage::new(QUEUED),
                status: StageStatus::Queued,
            });
        }
        let status = [
            ("running", StageStatus::Running),
            ("waiting", StageStatus::Waiting),
            ("failed", StageStatus::Failed),
            ("done", StageStatus::Done),
            ("paused", StageStatus::Paused),
        ]
        .into_iter()
        .find(|(word, _)| labels.contains(&format!("{}{word}", self.prefix)))
        .map_or(StageStatus::Queued, |(_, status)| status);
        Some(StageMarker {
            stage: Stage::new(stage),
            status,
        })
    }
}

/// Percent-encodes everything but the characters that a URL path or query value keeps.
pub(super) fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn marker(stage: &str, status: StageStatus) -> StageMarker {
        StageMarker {
            stage: Stage::new(stage),
            status,
        }
    }

    #[test]
    fn a_marker_is_a_status_label_and_a_stage_label() {
        let names = Names::new("fact:");
        assert_eq!(
            names.wanted(&marker("coder", StageStatus::Waiting)),
            ["fact:waiting", "fact:stage:coder"]
        );
    }

    #[test]
    fn a_queued_task_has_only_the_queued_stage_label() {
        let names = Names::new("fact:");
        assert_eq!(
            names.wanted(&marker("coder", StageStatus::Queued)),
            ["fact:stage:queued"]
        );
        assert_eq!(
            names.marker(&labels(&["fact:stage:queued"])),
            Some(marker("queued", StageStatus::Queued))
        );
    }

    #[test]
    fn labels_read_back_as_the_marker() {
        let names = Names::new("fact:");
        for status in [
            StageStatus::Running,
            StageStatus::Waiting,
            StageStatus::Failed,
            StageStatus::Done,
        ] {
            let shown = marker("reviewer", status);
            let set: BTreeSet<String> = names.wanted(&shown).into_iter().collect();
            assert_eq!(names.marker(&set), Some(shown));
        }
    }

    #[test]
    fn a_closed_task_shows_no_marker() {
        let names = Names::new("fact:");
        assert_eq!(names.wanted(&marker("coder", StageStatus::Closed)).len(), 0);
    }

    #[test]
    fn labels_that_are_not_ours_show_nothing() {
        let names = Names::new("fact:");
        assert_eq!(names.marker(&labels(&["bug", "fact:running"])), None);
        assert!(names.owns("fact:stage:x") && names.owns("fact:paused") && !names.owns("bug"));
    }

    #[test]
    fn the_prefix_is_configurable() {
        let names = Names::new("factory:");
        assert_eq!(
            names.wanted(&marker("a", StageStatus::Done)),
            ["factory:done", "factory:stage:a"]
        );
    }

    #[test]
    fn a_stage_label_without_a_status_label_is_queued() {
        let names = Names::new("fact:");
        assert_eq!(
            names.marker(&labels(&["fact:stage:coder"])),
            Some(marker("coder", StageStatus::Queued))
        );
    }

    #[test]
    fn encoding_keeps_unreserved_characters_only() {
        assert_eq!(encode("fact:stage:a b"), "fact%3Astage%3Aa%20b");
        assert_eq!(encode("repo:a/b"), "repo%3Aa%2Fb");
        assert_eq!(encode("a-b_c.d~e"), "a-b_c.d~e");
    }
}
