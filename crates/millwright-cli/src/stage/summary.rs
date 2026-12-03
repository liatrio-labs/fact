//! Job summary Markdown rendered to `$GITHUB_STEP_SUMMARY`.

use std::fmt::Write as _;

use millwright_run::record::WriteRecord;

#[derive(Debug, Clone)]
pub(crate) struct SummaryInput<'a> {
    pub(crate) factory: &'a str,
    pub(crate) stage: &'a str,
    pub(crate) phase: &'a str,
    pub(crate) item: u64,
    pub(crate) attempt: u32,
    pub(crate) status: &'a str,
    pub(crate) outcome: Option<&'a str>,
    pub(crate) summary: Option<&'a str>,
    pub(crate) cost_usd: Option<f64>,
    pub(crate) writes: &'a [WriteRecord],
    pub(crate) note: Option<&'a str>,
}

/// Renders one deterministic Markdown summary block for `$GITHUB_STEP_SUMMARY`.
#[must_use]
pub(crate) fn render(input: &SummaryInput<'_>) -> String {
    let mut md = String::new();
    let _ = writeln!(
        md,
        "### mw · `{}` ({}) — #{}",
        input.stage, input.phase, input.item
    );
    let _ = writeln!(md);
    let _ = writeln!(md, "| Field | Value |");
    let _ = writeln!(md, "| --- | --- |");
    let _ = writeln!(md, "| Factory | `{}` |", input.factory);
    let _ = writeln!(md, "| Attempt | `{}` |", input.attempt);
    let _ = writeln!(md, "| Status | `{}` |", input.status);
    if let Some(outcome) = input.outcome {
        let _ = writeln!(md, "| Outcome | `{outcome}` |");
    }
    if let Some(cost) = input.cost_usd {
        let _ = writeln!(md, "| Cost | `${cost:.2}` |");
    }
    if let Some(summary) = input.summary.filter(|s| !s.trim().is_empty()) {
        let _ = writeln!(md);
        let _ = writeln!(md, "**Summary:** {}", summary.trim());
    }
    if let Some(note) = input.note.filter(|n| !n.trim().is_empty()) {
        let _ = writeln!(md);
        let _ = writeln!(md, "{note}");
    }
    if !input.writes.is_empty() {
        let _ = writeln!(md);
        let _ = writeln!(md, "#### Writes");
        for write in input.writes {
            let state = if let Some(reason) = &write.rejected {
                format!("rejected ({reason})")
            } else if write.staged {
                "staged".to_owned()
            } else if write.applied {
                "applied".to_owned()
            } else {
                "recorded".to_owned()
            };
            let id = write
                .id
                .as_deref()
                .map_or_else(String::new, |id| format!(" `{id}`"));
            let _ = writeln!(md, "- `{}`{id}: {state}", write.kind);
        }
    }
    md
}
