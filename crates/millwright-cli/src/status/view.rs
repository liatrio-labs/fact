//! What `mw status` prints, as pure functions of the tasks that were read, the factory's shape,
//! and the time. Nothing here reads a project tool or a clock, so the snapshots never change by
//! themselves.

use millwright_config::plan::{AgentShape, FactoryShape};
use millwright_diag::wrap;
use millwright_run::phase::Phase;
use millwright_run::time::parse_utc;
use millwright_run::{Status, TaskRecord, WaitFor};
use std::fmt::Write as _;

use crate::task::gate_of;

const SEP: &str = " · ";
const TITLE_WIDTH: usize = 40;

/// A task as `mw status` shows it.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) stage: String,
    pub(super) status: Status,
    pub(super) record: Option<TaskRecord>,
    /// Why there is no record to show, when there is none.
    pub(super) note: Option<String>,
}

impl Entry {
    /// The last time the record logged anything.
    fn last_seen(&self) -> Option<u64> {
        let record = self.record.as_ref()?;
        record.events.last().and_then(|entry| parse_utc(&entry.0))
    }

    /// How long the task has been in its state, as `3m`, or `-` when the record has no time.
    pub(super) fn age(&self, now: u64) -> String {
        self.last_seen()
            .map_or_else(|| "-".to_owned(), |then| span(now.saturating_sub(then)))
    }
}

/// A length of time in its largest whole unit: `45s`, `3m`, `2h`, `4d`.
pub(super) fn span(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86_399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// The one-line detail of a task: the run, the cost, the deadline, what it waits for, or why it
/// failed.
pub(super) fn detail(entry: &Entry, shape: &FactoryShape, now: u64) -> String {
    if let Some(note) = &entry.note {
        return note.clone();
    }
    let Some(record) = &entry.record else {
        return String::new();
    };
    let current = record.stages.get(&record.stage);
    let mut parts: Vec<String> = Vec::new();
    match entry.status {
        Status::Running => {
            if let Some(run) = current.and_then(|stage| stage.run.as_ref()) {
                parts.push(format!("run {run}"));
            }
            if let Some(cost) = current.and_then(|stage| stage.cost_usd) {
                parts.push(format!("${cost:.2}"));
            }
            if record.attempt > 1 {
                parts.push(format!("attempt {}", record.attempt));
            }
            if let Some(deadline) = current
                .and_then(|stage| stage.deadline.as_deref())
                .and_then(parse_utc)
            {
                parts.push(if deadline >= now {
                    format!("due in {}", span(deadline - now))
                } else {
                    format!("overdue by {}", span(now - deadline))
                });
            }
        }
        Status::Waiting => parts.push(waiting(record, shape)),
        Status::Failed => {
            parts.push(format!("{}: {}", record.stage, failure(record)));
            if let Some(cost) = current
                .and_then(|stage| stage.cost_usd)
                .filter(|cost| cost.is_finite())
                .or_else(|| {
                    (record.cost_usd_today.is_finite() && record.cost_usd_today > 0.0)
                        .then_some(record.cost_usd_today)
                })
            {
                parts.push(format!("${cost:.2}"));
            }
        }
        Status::Queued => parts.push("waits for room or the cooldown".to_owned()),
        Status::Paused => parts.push(
            record
                .pause
                .as_ref()
                .map_or_else(|| "paused".to_owned(), |pause| pause.reason.clone()),
        ),
        Status::Done | Status::Closed => {
            if let Some(summary) = current.and_then(|stage| stage.summary.as_deref()) {
                parts.push(summary.to_owned());
            }
        }
    }
    parts.join(SEP)
}

fn failure(record: &TaskRecord) -> String {
    let current = record.stages.get(&record.stage);
    if let Some(summary) = current.and_then(|stage| stage.summary.as_deref()) {
        return summary.to_owned();
    }
    if let Some(outcome) = current.and_then(|stage| stage.outcome.as_deref()) {
        return outcome.to_owned();
    }
    record
        .events
        .last()
        .map_or_else(|| "failed".to_owned(), |entry| entry.1.clone())
}

fn waiting(record: &TaskRecord, shape: &FactoryShape) -> String {
    let when = match record.phase {
        Some(Phase::ApprovalBefore) => "approval before",
        Some(Phase::ApprovalAfter) => "approval after",
        Some(Phase::Agent) => return "the agent needs information: reply on the task".to_owned(),
        _ => return "waiting".to_owned(),
    };
    let how = match gate_of(shape, Some(record)).map(|(gate, _)| gate.wait_for) {
        Some(WaitFor::Command) | None => "/mw approve".to_owned(),
        Some(WaitFor::Signal { approve, .. }) => format!("label `{approve}`"),
        Some(WaitFor::PrApproval) => "approve the pull request".to_owned(),
        Some(WaitFor::PrMerged) => "merge the pull request".to_owned(),
    };
    format!("{when}: {how}")
}

/// The counts line under the table: `7 items · 1 failed (mw retry 30) · 1 queued`.
pub(super) fn summary(entries: &[Entry]) -> String {
    let count = |status: Status| entries.iter().filter(|e| e.status == status).count();
    let mut line = format!(
        "{} {}",
        entries.len(),
        if entries.len() == 1 { "item" } else { "items" }
    );
    let failed: Vec<&Entry> = entries
        .iter()
        .filter(|entry| entry.status == Status::Failed)
        .collect();
    if let [only] = failed.as_slice() {
        let _ = write!(line, "{SEP}1 failed (mw retry {})", only.id);
    } else if !failed.is_empty() {
        let _ = write!(line, "{SEP}{} failed (mw retry <item>)", failed.len());
    }
    for (status, word) in [
        (Status::Queued, "queued"),
        (Status::Paused, "paused"),
        (Status::Waiting, "waiting"),
    ] {
        let n = count(status);
        if n > 0 {
            let _ = write!(line, "{SEP}{n} {word}");
        }
    }
    line
}

/// The table of `mw status`, one line per task, no wider than `width`.
pub(super) fn render_list(
    entries: &[Entry],
    shape: &FactoryShape,
    now: u64,
    width: usize,
) -> Vec<String> {
    let cells: Vec<String> = entries.iter().map(item_cell).collect();
    let stage_cols = column(entries.iter().map(|e| e.stage.as_str()), "STAGE");
    let item_w = column(cells.iter().map(String::as_str), "ITEM");
    let state_w = column(entries.iter().map(|e| e.status.as_str()), "STATE");
    let ages: Vec<String> = entries.iter().map(|e| e.age(now)).collect();
    let age_w = column(ages.iter().map(String::as_str), "FOR");
    let used = 2 + stage_cols + 2 + item_w + 2 + state_w + 2 + age_w + 2;
    let room = width.saturating_sub(used).max(10);
    let mut lines = vec![format!(
        "  {:<stage_cols$}  {:<item_w$}  {:<state_w$}  {:<age_w$}  DETAIL",
        "STAGE", "ITEM", "STATE", "FOR"
    )];
    for (n, entry) in entries.iter().enumerate() {
        let line = format!(
            "  {:<stage_cols$}  {:<item_w$}  {:<state_w$}  {:<age_w$}  {}",
            entry.stage,
            cells[n],
            entry.status.as_str(),
            ages[n],
            clip(&detail(entry, shape, now), room)
        );
        lines.push(line.trim_end().to_owned());
    }
    lines
}

fn item_cell(entry: &Entry) -> String {
    format!("#{}  {}", entry.id, clip(&entry.title, TITLE_WIDTH))
}

fn column<'a>(cells: impl Iterator<Item = &'a str>, head: &str) -> usize {
    cells
        .map(|cell| cell.chars().count())
        .chain(std::iter::once(head.chars().count()))
        .max()
        .unwrap_or(0)
}

/// `text` cut to `width` characters, ending in `…` when it was cut.
fn clip(text: &str, width: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= width {
        return text;
    }
    let mut cut: String = text.chars().take(width.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// The detailed view of one task: who started it, then each stage with what it does and, for
/// the stage the task is at, what it may write and what it has done so far.
pub(super) fn render_item(
    entry: &Entry,
    shape: &FactoryShape,
    now: u64,
    link: &str,
    width: usize,
) -> Vec<String> {
    let mut lines = vec![
        format!("#{} {}", entry.id, clip(&entry.title, width)),
        format!("  {link}"),
    ];
    let Some(record) = &entry.record else {
        lines.push(format!(
            "  {}",
            entry.note.as_deref().unwrap_or("no task record")
        ));
        return lines;
    };
    if let Some(start) = record.events.iter().find(|e| e.1 == "intake") {
        let who = if start.2.is_empty() {
            String::new()
        } else {
            format!(" by @{}", start.2)
        };
        let ago = parse_utc(&start.0)
            .map(|then| format!("{SEP}{} ago", span(now.saturating_sub(then))))
            .unwrap_or_default();
        lines.push(format!("  intake{who}{ago}"));
    }
    let id_w = shape
        .agents
        .iter()
        .map(|a| a.id.chars().count())
        .max()
        .unwrap_or(0);
    let indent = 2 + 2 + id_w + 2;
    let room = width.saturating_sub(indent).max(20);
    for agent in &shape.agents {
        let here = agent.id == record.stage;
        let stage = record.stages.get(&agent.id);
        let reached = here || stage.is_some_and(|s| s.outcome.is_some());
        let mark = match (here, entry.status, reached) {
            (true, Status::Failed, _) => "✗",
            (true, Status::Done, _) | (false, _, true) => "✓",
            (true, _, _) => "◐",
            _ => "·",
        };
        lines.push(format!(
            "  {mark} {:<id_w$}  {}",
            agent.id,
            clip(&agent.description, room)
        ));
        let pad = " ".repeat(indent);
        if here {
            if !agent.intent.is_empty() {
                let text = format!(
                    "intent: {}",
                    agent
                        .intent
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                );
                for line in wrap(&text, room).split('\n') {
                    lines.push(format!("{pad}{line}"));
                }
            }
            let facts = current_facts(entry, record, shape, now);
            if !facts.is_empty() {
                lines.push(format!("{pad}{}", clip(&facts, room)));
            }
            lines.push(format!("{pad}{}", clip(&may_write(agent), room)));
            if entry.status == Status::Failed {
                lines.push(format!("{pad}retry: mw retry {}", entry.id));
            }
        } else if reached {
            let facts = past_facts(record, &agent.id);
            if !facts.is_empty() {
                lines.push(format!("{pad}{}", clip(&facts, room)));
            }
        }
    }
    lines
}

fn current_facts(entry: &Entry, record: &TaskRecord, shape: &FactoryShape, now: u64) -> String {
    let mut parts = vec![entry.status.as_str().to_owned()];
    if let Some(stage) = record.stages.get(&record.stage) {
        for approval in [&stage.approval_before, &stage.approval_after]
            .into_iter()
            .flatten()
        {
            parts.push(format!("approved by @{}", approval.by));
        }
        if entry.status == Status::Failed {
            if let Some(run) = &stage.run {
                parts.push(format!("run {run}"));
            }
            if record.attempt > 1 {
                parts.push(format!("attempt {}", record.attempt));
            }
        }
    }
    let rest = detail(entry, shape, now);
    if !rest.is_empty() {
        parts.push(rest);
    }
    parts.join(SEP)
}

fn past_facts(record: &TaskRecord, id: &str) -> String {
    let Some(stage) = record.stages.get(id) else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let (Some(start), Some(end)) = (
        stage.started_at.as_deref().and_then(parse_utc),
        stage.last_run_ended_at.as_deref().and_then(parse_utc),
    ) {
        parts.push(span(end.saturating_sub(start)));
    }
    if let Some(cost) = stage.cost_usd {
        parts.push(format!("${cost:.2}"));
    }
    for write in &stage.writes {
        parts.push(if let Some(why) = &write.rejected {
            format!("rejected {} ({why})", write.kind)
        } else if write.staged {
            format!("staged {}", write.kind)
        } else if write.applied {
            format!("wrote {}", write.kind)
        } else {
            format!("proposed {}", write.kind)
        });
    }
    parts.join(SEP)
}

fn may_write(agent: &AgentShape) -> String {
    if agent.writes.is_empty() {
        return "may write: nothing".to_owned();
    }
    let kinds: Vec<String> = agent
        .writes
        .iter()
        .map(|write| format!("{} ≤{}", write.kind, write.max))
        .collect();
    format!("may write: {}", kinds.join(", "))
}
