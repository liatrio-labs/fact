//! The task record: the factory's machine-readable account of one task (`fact:state v1`,
//! `docs/specs/0005-state-and-reconcile.md`, "Task record").
//!
//! The record's schema is neutral. Each adapter decides where it is stored (GitHub: a hidden
//! block in one comment the factory app wrote). Times are `2026-12-02T00:11:40Z` strings.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::phase::Phase;
use crate::status::Status;

/// The format version this fact reads and writes.
pub const VERSION: &str = "v1";

/// A person's approval at a gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub by: String,
    pub at: String,
}

/// A write that a stage made, staged, or had rejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteRecord {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub applied: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub staged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected: Option<String>,
}

/// Why a task is paused, and who may resume it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pause {
    pub reason: String,
    /// The least permission that may resume the task: `write`, or `maintain` for a pause caused
    /// by a change in authority.
    pub resume_role: String,
}

/// What the record keeps for one stage of the task.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StageRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<WriteRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_before: Option<Approval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_after: Option<Approval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_ended_at: Option<String>,
}

/// One line of the event log: when, what, and who. `by` is empty for the factory itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry(pub String, pub String, pub String);

/// The most events a record keeps. Older ones are dropped so a long-lived task cannot grow the
/// comment past the project tool's size limit.
pub const MAX_EVENTS: usize = 200;

/// The factory's record of one task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub factory: String,
    pub item: String,
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<Phase>,
    pub status: Status,
    pub attempt: u32,
    #[serde(default)]
    pub stages: BTreeMap<String, StageRecord>,
    #[serde(default)]
    pub agent_runs: u32,
    #[serde(default)]
    pub cost_usd_today: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<Pause>,
    /// The repository the task works on, as `owner/name`, in the factory repository layout.
    /// Absent when the factory works on its home repository alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default)]
    pub events: Vec<LogEntry>,
    /// The id of the workflow run that wrote the record, in token-only mode, where the author of
    /// the comment cannot tell the factory from any other workflow of the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_by_run: Option<String>,
}

impl TaskRecord {
    /// A new record for a task at its first stage, running, on its first attempt.
    #[must_use]
    pub fn new(factory: &str, item: &str, stage: &str) -> Self {
        TaskRecord {
            factory: factory.to_owned(),
            item: item.to_owned(),
            stage: stage.to_owned(),
            phase: None,
            status: Status::Running,
            attempt: 1,
            stages: BTreeMap::new(),
            agent_runs: 0,
            cost_usd_today: 0.0,
            graph_digest: None,
            pause: None,
            target: None,
            events: Vec::new(),
            written_by_run: None,
        }
    }

    /// Adds a line to the event log, dropping the oldest when the log is full.
    pub fn log(&mut self, at: &str, what: &str, by: &str) {
        self.events
            .push(LogEntry(at.to_owned(), what.to_owned(), by.to_owned()));
        if self.events.len() > MAX_EVENTS {
            let extra = self.events.len() - MAX_EVENTS;
            self.events.drain(..extra);
        }
    }

    /// The record of the stage the task is at, created when it has none yet.
    pub fn current_mut(&mut self) -> &mut StageRecord {
        self.stages.entry(self.stage.clone()).or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"{"factory":"acme-web","item":"38","stage":"coder","phase":"agent","status":"running","attempt":1,
 "stages":{"planner":{"outcome":"done","attempts":1,"summary":"Spec with 4 acceptance criteria.",
                      "writes":[{"kind":"comment","id":"2291","applied":true}],"cost_usd":0.41},
           "coder":{"attempts":1,"approval_before":{"by":"alice","at":"2026-12-02T00:11:40Z"},
                    "provider":"claude-code-action","run":"13800291","branch":"fact/38-dark-mode-toggle",
                    "started_at":"2026-12-02T00:12:09Z","deadline":"2026-12-02T00:57:09Z",
                    "last_run_ended_at":null}},
 "agent_runs":2,"cost_usd_today":3.10,"graph_digest":"sha256:e41b...",
 "events":[["2026-12-02T00:10:01Z","intake","alice"]]}"#;

    #[test]
    fn the_example_in_the_spec_parses() {
        let record: TaskRecord = serde_json::from_str(EXAMPLE).expect("the spec example parses");
        assert_eq!(record.phase, Some(Phase::Agent));
        assert_eq!(record.status, Status::Running);
        assert_eq!(record.stages["planner"].outcome.as_deref(), Some("done"));
        assert_eq!(
            record.stages["coder"]
                .approval_before
                .as_ref()
                .map(|a| a.by.as_str()),
            Some("alice")
        );
        assert_eq!(record.events.len(), 1);
    }

    #[test]
    fn a_record_survives_a_round_trip() {
        let mut record = TaskRecord::new("acme-web", "38", "coder");
        record.phase = Some(Phase::HooksAfter);
        record.current_mut().attempts = 2;
        record.log("2026-12-02T00:10:01Z", "intake", "alice");
        let text = serde_json::to_string(&record).unwrap_or_default();
        assert_eq!(serde_json::from_str::<TaskRecord>(&text).ok(), Some(record));
    }

    #[test]
    fn an_unknown_status_or_phase_is_refused() {
        let bad_status =
            r#"{"factory":"f","item":"1","stage":"s","status":"sleeping","attempt":1}"#;
        let bad_phase = r#"{"factory":"f","item":"1","stage":"s","phase":"later","status":"running","attempt":1}"#;
        assert!(serde_json::from_str::<TaskRecord>(bad_status).is_err());
        assert!(serde_json::from_str::<TaskRecord>(bad_phase).is_err());
    }

    #[test]
    fn the_event_log_keeps_the_newest_entries() {
        let mut record = TaskRecord::new("f", "1", "s");
        for number in 0..MAX_EVENTS + 25 {
            record.log("t", &number.to_string(), "");
        }
        assert_eq!(record.events.len(), MAX_EVENTS);
        assert_eq!(
            record.events.first().map(|entry| entry.1.as_str()),
            Some("25")
        );
    }
}
