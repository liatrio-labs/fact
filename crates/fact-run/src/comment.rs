//! The state comment: the human-readable table and the hidden record in one project tool comment
//! (`docs/specs/0005-state-and-reconcile.md`, "State comment").
//!
//! Only text that fact wrote or that the team wrote in the agent files appears in the visible
//! part. The hidden block is JSON with `<`, `>`, and `--` escaped, so no record content can end
//! the block early or open another one.

use std::fmt::{self, Write as _};

use crate::record::{StageRecord, TaskRecord, VERSION};

const OPEN: &str = "<!-- fact:state ";
const CLOSE: &str = "\n-->";

/// One agent file as a row of the table, in flow order.
#[derive(Debug, Clone, Copy)]
pub struct Row<'a> {
    pub id: &'a str,
    pub description: &'a str,
}

/// What the visible part needs besides the record.
#[derive(Debug, Clone, Copy)]
pub struct View<'a> {
    pub rows: &'a [Row<'a>],
    /// The current stage's `description`.
    pub description: &'a str,
    /// The current stage's `intent`.
    pub intent: &'a str,
}

/// Why a comment's record could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The marker names a format this fact does not read.
    Version(String),
    /// The block is not a record.
    Malformed(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::Version(version) => {
                write!(
                    f,
                    "the task record is `{version}`, and this fact reads `{VERSION}`"
                )
            }
            ParseError::Malformed(why) => write!(f, "the task record is not valid: {why}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// The whole comment body for a record.
#[must_use]
pub fn render(record: &TaskRecord, view: &View<'_>) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "**fact** · factory `{}` · now at **{}**",
        text(&record.factory),
        text(&record.stage)
    );
    if !view.description.is_empty() {
        let _ = write!(out, ": {}", text(view.description));
    }
    out.push('\n');
    if !view.intent.is_empty() {
        for line in view.intent.lines() {
            let _ = writeln!(out, "> {}", text(line));
        }
    }
    if let Some(pause) = &record.pause {
        let _ = writeln!(out, "\n**Paused.** {}", text(&pause.reason));
    }
    out.push_str("\n| Stage | What it does | Status | Detail |\n| --- | --- | --- | --- |\n");
    for row in view.rows {
        let (status, detail) = status_and_detail(record, row.id);
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} |",
            cell(row.id),
            cell(row.description),
            status,
            detail
        );
    }
    let _ = write!(out, "\n{OPEN}{VERSION}\n{}{CLOSE}", hidden_json(record));
    out
}

fn hidden_json(record: &TaskRecord) -> String {
    let json = serde_json::to_string(record).unwrap_or_default();
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace("--", "-\\u002d")
}

fn status_and_detail(record: &TaskRecord, id: &str) -> (String, String) {
    let stage = record.stages.get(id);
    let status = if record.stage == id {
        record.status.to_string()
    } else {
        stage
            .and_then(|stage| stage.outcome.clone())
            .unwrap_or_else(|| "—".to_owned())
    };
    (
        cell(&status),
        stage.map_or_else(String::new, |stage| cell(&detail(stage))),
    )
}

/// The most rejected writes that one row of the status comment names.
const MAX_REJECTED_SHOWN: usize = 3;

fn detail(stage: &StageRecord) -> String {
    let mut parts = Vec::new();
    if let Some(approval) = &stage.approval_before {
        parts.push(format!("approved by @{}", approval.by));
    }
    if let Some(approval) = &stage.approval_after {
        parts.push(format!("approved after by @{}", approval.by));
    }
    if let Some(run) = &stage.run {
        parts.push(format!("run {run}"));
    }
    let applied = stage.writes.iter().filter(|write| write.applied).count();
    let staged = stage.writes.iter().filter(|write| write.staged).count();
    for (count, word) in [(applied, "applied"), (staged, "staged")] {
        if count > 0 {
            parts.push(format!("{count} {word}"));
        }
    }
    let rejected: Vec<&crate::record::WriteRecord> = stage
        .writes
        .iter()
        .filter(|write| write.rejected.is_some())
        .collect();
    for write in rejected.iter().take(MAX_REJECTED_SHOWN) {
        parts.push(format!(
            "rejected {}: {}",
            write.kind,
            write.rejected.as_deref().unwrap_or_default()
        ));
    }
    if rejected.len() > MAX_REJECTED_SHOWN {
        parts.push(format!(
            "{} more rejected",
            rejected.len() - MAX_REJECTED_SHOWN
        ));
    }
    if let Some(cost) = stage.cost_usd {
        parts.push(format!("${cost:.2}"));
    }
    parts.join(" · ")
}

/// One line of visible text: no HTML, so no comment marker can appear.
fn text(value: &str) -> String {
    value
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\n', " ")
}

/// A table cell: one line, no pipes, no HTML.
fn cell(value: &str) -> String {
    text(value).replace('|', "\\|")
}

/// The record in a comment body, or `None` when the body holds none.
pub fn parse(body: &str) -> Result<Option<TaskRecord>, ParseError> {
    let Some(start) = body.find(OPEN) else {
        return Ok(None);
    };
    let after = &body[start + OPEN.len()..];
    let (version, rest) = after
        .split_once('\n')
        .ok_or_else(|| ParseError::Malformed("no record".to_owned()))?;
    if version.trim() != VERSION {
        return Err(ParseError::Version(version.trim().to_owned()));
    }
    let (json, _) = rest
        .split_once(CLOSE)
        .ok_or_else(|| ParseError::Malformed("the block is not closed".to_owned()))?;
    serde_json::from_str(json)
        .map(Some)
        .map_err(|error| ParseError::Malformed(error.to_string()))
}

#[cfg(test)]
mod tests;
