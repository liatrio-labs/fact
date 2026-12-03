//! The human and Markdown forms of a plan, and of `--staged`.

use std::fmt::Write as _;

use millwright_adapters::actions;
use millwright_adapters::app;
use millwright_adapters::plan::{Action, Address, Change, FieldChange, Reason};
use millwright_adapters::secrets;
use millwright_config::plan::{AgentShape, AuthorityChange, FactoryShape, WHY_STATUS, Write};
use millwright_diag::Severity;
use serde::Serialize;

use super::document::{Baseline, Model, PermissionChange, PlanPolicy};
use crate::lockfile;
use crate::policy::Status;

/// Reasons that explain themselves, so the plan does not repeat them.
const PLAIN_WHY: &[&str] = &["intake label", "stage marker", "queued tasks", WHY_STATUS];
const FIELD_INDENT: usize = 15;

/// The plan for a person, one line each, without a trailing newline.
pub(crate) fn human(model: &Model<'_>) -> Vec<String> {
    let mut lines = Vec::new();
    if !model.refresh_only {
        lines.push(flow_line(model));
        lines.push(String::new());
        authority(model, &mut lines);
        if let Some(policy) = &model.policy {
            policy_section(policy, &mut lines);
        }
    }
    changes(model, &mut lines);
    lines.extend(footer(model));
    lines
}

fn policy_section(policy: &PlanPolicy, lines: &mut Vec<String>) {
    lines.push("Policy".to_owned());
    if policy.ignored {
        if let Some(source) = &policy.source {
            lines.push(format!("  source   {source}"));
        }
        lines
            .push("  ignored  --ignore-policy is set; the required check still applies".to_owned());
        lines.push(String::new());
        return;
    }
    if policy.status == Status::None {
        if let Some(source) = &policy.source {
            lines.push(format!(
                "  removed  {source} (no longer exists; lock will drop [policy])"
            ));
        } else {
            lines.push(
                "  removed  no org policy covers this factory (lock will drop [policy])".to_owned(),
            );
        }
        lines.push(String::new());
        return;
    }
    if let Some(name) = &policy.name {
        lines.push(format!("  name     {name}"));
    }
    if let Some(source) = &policy.source {
        let mut line = format!("  source   {source}");
        if let Some(commit) = &policy.commit {
            let short = commit.get(..7).unwrap_or(commit);
            let _ = write!(line, " ({short})");
        }
        lines.push(line);
    }
    if let Some(digest) = &policy.digest {
        lines.push(format!("  digest   {digest}"));
    }
    if policy.status == Status::NotCovered {
        lines.push("  status   not covered by this policy".to_owned());
    }
    if policy.previously_ignored {
        lines.push("  changed  previously applied with --ignore-policy".to_owned());
    } else if policy.changed_since_apply {
        lines.push("  changed  org policy changed since the last apply".to_owned());
    }
    for waiver in &policy.waivers {
        let scope = waiver
            .agent
            .as_deref()
            .map_or_else(String::new, |agent| format!(" ({agent})"));
        lines.push(format!(
            "  waiver   {} on {}{scope}: {} (expires {})",
            waiver.rule, waiver.repo, waiver.reason, waiver.expires
        ));
    }
    for finding in &policy.findings {
        let kind = match finding.severity {
            Severity::Error => "error  ",
            Severity::Warning => "warning",
        };
        lines.push(format!("  {kind}  {}: {}", finding.code, finding.summary));
    }
    lines.push(String::new());
}

fn flow_line(model: &Model<'_>) -> String {
    match model.baseline {
        Baseline::Known(_) if !model.graph_changed() => "Flow: unchanged".to_owned(),
        _ => format!("Flow:  {}", model.shape.flow),
    }
}

fn authority(model: &Model<'_>, lines: &mut Vec<String>) {
    match model.baseline {
        Baseline::New => {
            lines.push("Authority (new factory: what each agent may write and spend)".to_owned());
            agent_rows(model.shape, lines);
            lines.push(String::new());
        }
        Baseline::Unknown { branch, errors } => {
            lines.push(format!(
                "Authority (the files on {branch} have {errors} {}, so changes cannot be shown; \
                 this is what each agent may write and spend)",
                if *errors == 1 { "error" } else { "errors" },
            ));
            agent_rows(model.shape, lines);
            lines.push(String::new());
        }
        Baseline::Known(_) if !model.authority.is_empty() => {
            lines.push("Authority changes (review these first)".to_owned());
            authority_rows(&model.authority, &model.permissions, lines);
            lines.push(String::new());
        }
        Baseline::Known(_) | Baseline::Skipped => {}
    }
}

fn agent_rows(shape: &FactoryShape, lines: &mut Vec<String>) {
    let width = shape.agents.iter().map(|a| a.id.len()).max().unwrap_or(0);
    for agent in &shape.agents {
        let mut rows = vec![("writes", writes_text(agent))];
        if !agent.limits.is_empty() {
            rows.push(("limits", agent.limits.clone()));
        }
        for gate in &agent.gates {
            rows.push(("gates", gate.clone()));
        }
        for (index, (label, text)) in rows.into_iter().enumerate() {
            let name = if index == 0 { agent.id.as_str() } else { "" };
            lines.push(format!("  {name:<width$}  {label:<7} {text}"));
        }
    }
}

fn writes_text(agent: &AgentShape) -> String {
    if agent.writes.is_empty() {
        return "none".to_owned();
    }
    agent
        .writes
        .iter()
        .map(write_text)
        .collect::<Vec<_>>()
        .join(" · ")
}

fn write_text(write: &Write) -> String {
    let mut extra: Vec<String> = write.labels.clone();
    if write.draft {
        extra.push("draft".to_owned());
    }
    if write.staged {
        extra.push("staged".to_owned());
    }
    if extra.is_empty() {
        format!("{} ≤{}", write.kind, write.max)
    } else {
        format!("{} ≤{} [{}]", write.kind, write.max, extra.join(", "))
    }
}

fn authority_rows(
    changes: &[AuthorityChange],
    permissions: &[PermissionChange],
    lines: &mut Vec<String>,
) {
    let agent_width = changes.iter().map(|c| c.agent.len()).max().unwrap_or(0);
    let key_width = changes.iter().map(|c| c.key.len()).max().unwrap_or(0);
    for (index, change) in changes.iter().enumerate() {
        let (symbol, text) = match (&change.before, &change.after) {
            (Some(before), Some(after)) => ('~', format!("{before} → {after}")),
            (None, Some(after)) => ('+', after.clone()),
            (Some(before), None) => ('-', format!("{before} → (removed)")),
            (None, None) => ('~', String::new()),
        };
        lines.push(format!(
            "  {symbol} {:<agent_width$}  {:<key_width$}  {text}",
            change.agent, change.key
        ));
        let last = changes
            .get(index + 1)
            .is_none_or(|next| next.agent != change.agent);
        if last {
            for permission in permissions.iter().filter(|p| p.agent == change.agent) {
                permission_lines(permission, agent_width, lines);
            }
        }
    }
}

fn permission_lines(change: &PermissionChange, agent_width: usize, lines: &mut Vec<String>) {
    let indent = " ".repeat(agent_width + 4);
    if !change.gains.is_empty() {
        lines.push(format!(
            "{indent}finish job gains  {}",
            change.gains.join(" ")
        ));
    }
    if !change.loses.is_empty() {
        lines.push(format!(
            "{indent}finish job loses  {}",
            change.loses.join(" ")
        ));
    }
}

fn changes(model: &Model<'_>, lines: &mut Vec<String>) {
    let plan = model.plan;
    if !plan.has_changes() {
        lines.push(if model.refresh_only {
            format!(
                "No drift. {} matches what mw last applied.",
                model.repository
            )
        } else {
            format!(
                "No changes. {} already matches the factory files.",
                model.repository
            )
        });
        if !model.refresh_only && !model.plan.not_managed.is_empty() {
            lines.push(String::new());
            not_managed(model, lines);
        }
        return;
    }
    let (drift, other): (Vec<&Change>, Vec<&Change>) =
        plan.changes.iter().partition(|change| change.is_drift());
    if model.refresh_only {
        lines.push(format!(
            "Drift in {} (changed outside mw):",
            model.repository
        ));
    } else {
        lines.push(format!(
            "mw will make these changes to {}:",
            model.repository
        ));
    }
    lines.push(String::new());
    let (targets, other): (Vec<&Change>, Vec<&Change>) = other
        .into_iter()
        .partition(|change| change.address.repository().is_some());
    let (files, other): (Vec<&Change>, Vec<&Change>) = other
        .into_iter()
        .partition(|change| is_workflow(&change.address));
    let (locks, other): (Vec<&Change>, Vec<&Change>) = other
        .into_iter()
        .partition(|change| is_lock(&change.address));
    let (secrets, other): (Vec<&Change>, Vec<&Change>) = other
        .into_iter()
        .partition(|change| is_secret(&change.address) || is_app(&change.address));
    if !secrets.is_empty() {
        lines.push("  Variables and secrets".to_owned());
        rows(&secrets, false, lines);
        lines.push(String::new());
    }
    if !other.is_empty() {
        lines.push("  Labels".to_owned());
        rows(&other, false, lines);
        lines.push(String::new());
    }
    if !files.is_empty() {
        lines.push(
            "  Workflows (written to your working tree; commit and merge them to take effect)"
                .to_owned(),
        );
        rows(&files, false, lines);
        lines.push(String::new());
    }
    if !locks.is_empty() {
        lines.push(
            "  Files (written to your working tree; commit them with the workflows)".to_owned(),
        );
        rows(&locks, false, lines);
        lines.push(String::new());
    }
    target_sections(&targets, lines);
    if !drift.is_empty() {
        if !model.refresh_only {
            lines
                .push("  Drift (changed outside mw; apply restores the declared state)".to_owned());
        }
        rows(&drift, true, lines);
        lines.push(String::new());
    }
    if !model.refresh_only {
        not_managed(model, lines);
    }
}

/// One section for each target repository, in the order of first appearance.
fn target_sections(targets: &[&Change], lines: &mut Vec<String>) {
    let mut repositories: Vec<&str> = Vec::new();
    for change in targets {
        if let Some(repository) = change.address.repository()
            && !repositories.contains(&repository)
        {
            repositories.push(repository);
        }
    }
    for repository in repositories {
        let own: Vec<&Change> = targets
            .iter()
            .copied()
            .filter(|change| change.address.repository() == Some(repository))
            .collect();
        lines.push(format!(
            "  Repository {repository} (apply opens a pull request there; a human merges it)"
        ));
        rows(&own, false, lines);
        lines.push(String::new());
    }
}

fn is_workflow(address: &Address) -> bool {
    address.adapter() == actions::ADAPTER && address.kind() == actions::KIND
}

fn is_lock(address: &Address) -> bool {
    address.adapter() == lockfile::ADAPTER && address.kind() == lockfile::KIND
}

fn is_secret(address: &Address) -> bool {
    address.adapter() == secrets::ADAPTER && address.kind() == secrets::KIND
}

fn is_app(address: &Address) -> bool {
    address.adapter() == app::ADAPTER && address.kind() == app::KIND
}

fn not_managed(model: &Model<'_>, lines: &mut Vec<String>) {
    let names: Vec<&Address> = model
        .plan
        .not_managed
        .iter()
        .filter(|address| !is_workflow(address))
        .collect();
    let others: Vec<&Address> = model
        .plan
        .not_managed
        .iter()
        .filter(|address| is_workflow(address))
        .collect();
    if names.is_empty() && others.is_empty() {
        return;
    }
    lines.push("  Not managed (ignored)".to_owned());
    if !others.is_empty() {
        lines.push(format!(
            "    {} workflow {} in .github/workflows that mw did not write.",
            others.len(),
            if others.len() == 1 { "file" } else { "files" }
        ));
    }
    if names.is_empty() {
        lines.push(String::new());
        return;
    }
    let noun = if names.len() == 1 { "label" } else { "labels" };
    let verb = if names.len() == 1 { "exists" } else { "exist" };
    if model.verbose == 0 {
        lines.push(format!(
            "    {} {noun} {verb} that mw did not create. `--verbose` lists them.",
            names.len()
        ));
    } else {
        lines.push(format!(
            "    {} {noun} {verb} that mw did not create:",
            names.len()
        ));
        for address in names {
            lines.push(format!("      {}", address.short()));
        }
    }
    lines.push(String::new());
}

struct Row {
    symbol: char,
    verb: &'static str,
    name: String,
    detail: String,
    fields: Vec<FieldChange>,
    help: Vec<String>,
}

fn rows(changes: &[&Change], drift: bool, lines: &mut Vec<String>) {
    let rows = row_list(changes, drift);
    let width = rows
        .iter()
        .filter(|row| !row.detail.is_empty())
        .map(|row| row.name.len())
        .max()
        .unwrap_or(0);
    for row in rows {
        let head = format!("  {} {:<8} {}", row.symbol, row.verb, row.name);
        if row.detail.is_empty() {
            lines.push(head);
        } else {
            lines.push(format!("{head:<w$}   {}", row.detail, w = 13 + width));
        }
        for field in &row.fields {
            lines.push(format!(
                "{}{}  {}",
                " ".repeat(FIELD_INDENT),
                field.path,
                field_text(field)
            ));
        }
        for help in &row.help {
            lines.push(format!("{}{help}", " ".repeat(FIELD_INDENT)));
        }
    }
}

fn row_list(changes: &[&Change], drift: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut statuses: Vec<String> = Vec::new();
    let mut status_at = None;
    for change in changes {
        let folded = change.action == Action::Create
            && !drift
            && change.why.len() == 1
            && change.why.first().is_some_and(|why| why == WHY_STATUS);
        if folded {
            statuses.push(change.address.name().to_owned());
            status_at.get_or_insert(rows.len());
            if statuses.len() > 1 {
                continue;
            }
        }
        rows.push(row_of(change, drift));
    }
    if statuses.len() > 1
        && let Some(row) = status_at.and_then(|index| rows.get_mut(index))
    {
        row.name = format!("label {}", statuses.join(", "));
        row.detail = String::new();
    }
    rows
}

fn row_of(change: &Change, drift: bool) -> Row {
    let name = if is_lock(&change.address) {
        change.address.name().to_owned()
    } else {
        format!("{} {}", change.address.kind(), change.address.name())
    };
    if is_secret(&change.address) && change.action == Action::Blocked {
        return Row {
            symbol: '!',
            verb: "missing",
            name,
            detail: change.help.join("; "),
            fields: Vec::new(),
            help: Vec::new(),
        };
    }
    let (symbol, verb) = match (change.action, drift) {
        (Action::Create, false) => ('+', "create"),
        (Action::Create, true) => ('+', "recreate"),
        (Action::Update, false) => ('~', "update"),
        (Action::Update, true) => ('~', "restore"),
        (Action::Delete, _) => ('-', "delete"),
        (Action::Adopt, _) => ('?', "adopt"),
        (Action::Release, _) => ('-', "release"),
        (Action::Reclaim, _) => ('?', "reclaim"),
        (Action::Blocked, _) => ('!', "blocked"),
        (Action::Manual, _) => ('!', "manual"),
    };
    let mut detail = Vec::new();
    let mut fields = Vec::new();
    match change.action {
        Action::Create => {
            if let Some(color) = change
                .fields
                .iter()
                .find(|field| field.path == "color")
                .and_then(|field| field.after.as_deref())
            {
                detail.push(format!("#{}", color.to_uppercase()));
            }
        }
        Action::Update | Action::Adopt | Action::Reclaim => fields.clone_from(&change.fields),
        Action::Delete => detail.push("the files no longer want it".to_owned()),
        Action::Release => detail.push("stays on GitHub; mw stops managing it".to_owned()),
        Action::Blocked | Action::Manual => {}
    }
    match change.reason {
        Reason::Unowned => detail.push("exists, not created by mw".to_owned()),
        Reason::NotInInventory => detail.push("has mw's marker, not in the inventory".to_owned()),
        _ => {}
    }
    let why: Vec<&str> = change
        .why
        .iter()
        .map(String::as_str)
        .filter(|why| !PLAIN_WHY.contains(why))
        .collect();
    if !why.is_empty() {
        detail.push(format!("({})", why.join("; ")));
    }
    Row {
        symbol,
        verb,
        name,
        detail: detail.join("  "),
        fields,
        help: change.help.clone(),
    }
}

fn field_text(field: &FieldChange) -> String {
    match (&field.before, &field.after) {
        (Some(before), Some(after)) => format!("{} → {}", quote(before), quote(after)),
        (None, Some(after)) => format!("(none) → {}", quote(after)),
        (Some(before), None) => format!("{} → (removed)", quote(before)),
        (None, None) => String::new(),
    }
}

fn quote(text: &str) -> String {
    format!("\"{text}\"")
}

fn footer(model: &Model<'_>) -> Vec<String> {
    let plan = model.plan;
    let mut lines = Vec::new();
    let mut summary = format!(
        "Plan: {} to create, {} to change, {} to delete",
        plan.count(Action::Create),
        plan.count(Action::Update),
        plan.count(Action::Delete),
    );
    for (action, word) in [
        (Action::Adopt, "adopt"),
        (Action::Release, "release"),
        (Action::Reclaim, "reclaim"),
    ] {
        let count = plan.count(action);
        if count > 0 {
            let _ = write!(summary, ", {count} to {word}");
        }
    }
    summary.push('.');
    lines.push(summary);
    let missing: Vec<&str> = plan
        .changes
        .iter()
        .filter(|change| is_secret(&change.address) && change.action == Action::Blocked)
        .map(|change| change.address.name())
        .collect();
    if !missing.is_empty() {
        lines.push(format!(
            "Blocked: {} missing {}. `mw apply` stops before the steps that need {}.",
            missing.len(),
            if missing.len() == 1 {
                "secret"
            } else {
                "secrets"
            },
            if missing.len() == 1 { "it" } else { "them" },
        ));
    }
    let app_blocked = app_lines(plan, &mut lines);
    let blocked: Vec<&Change> = plan
        .changes
        .iter()
        .filter(|change| {
            matches!(change.action, Action::Blocked | Action::Manual)
                && !is_secret(&change.address)
                && !is_app(&change.address)
        })
        .collect();
    if !blocked.is_empty() {
        let first = blocked
            .iter()
            .find_map(|change| change.help.first().map(String::as_str))
            .unwrap_or("see the rows marked `!`");
        lines.push(format!(
            "Blocked: {} cannot be planned. {first}",
            blocked.len()
        ));
    }
    for change in plan
        .changes
        .iter()
        .filter(|change| change.action == Action::Adopt && is_workflow(&change.address))
    {
        lines.push(format!(
            "Needs a decision: {} exists and mw did not write it. Run `mw apply` to replace it, or move it.",
            change.address.name()
        ));
    }
    for change in plan
        .changes
        .iter()
        .filter(|change| change.action == Action::Adopt && !is_workflow(&change.address))
    {
        let name = change.address.name();
        let way = if name == model.shape.intake_label {
            "set project-tool.intake.label"
        } else {
            "stop asking for it in the agent files"
        };
        lines.push(format!(
            "Needs a decision: label \"{name}\" exists and mw did not create it. Run `mw apply` to adopt it, or {way}."
        ));
    }
    let policy_blocked = model.policy.as_ref().is_some_and(PlanPolicy::has_errors);
    if policy_blocked {
        lines.push("Blocked: org policy violations must be fixed before `mw apply`.".to_owned());
    }
    if plan.has_changes() {
        lines.push(String::new());
        lines.push(next(&missing, app_blocked, policy_blocked));
    }
    lines
}

/// The footer lines for the app rows. Returns whether the app is blocked.
fn app_lines(plan: &millwright_adapters::plan::Plan, lines: &mut Vec<String>) -> bool {
    let blocked = plan
        .changes
        .iter()
        .any(|change| is_app(&change.address) && change.action == Action::Blocked);
    if blocked {
        lines.push("Blocked: the factory GitHub App is not set up.".to_owned());
    }
    if let Some(change) = plan
        .changes
        .iter()
        .find(|change| is_app(&change.address) && change.action == Action::Manual)
    {
        lines.push(format!(
            "Needs a person: the GitHub App {}. See the row marked `!`.",
            change.address.name()
        ));
    }
    blocked
}

fn next(missing: &[&str], app: bool, policy: bool) -> String {
    if policy {
        return "Next: fix the org policy errors, then mw apply".to_owned();
    }
    let mut text = String::from("Next: ");
    if app {
        text.push_str("mw app create && ");
    }
    for name in missing {
        let _ = write!(text, "mw secrets set {name} && ");
    }
    text.push_str("mw apply");
    if text.chars().count() > 100 {
        return "Next: set up what is missing (mw app create, mw secrets set <name>), then mw apply"
            .to_owned();
    }
    text
}

/// The plan as `mw apply` prints it before asking: the same lines, without the hint to run apply.
pub(crate) fn human_before_apply(model: &Model<'_>) -> Vec<String> {
    let mut lines = human(model);
    if lines.last().is_some_and(|last| last.starts_with("Next: ")) {
        lines.truncate(lines.len().saturating_sub(2));
    }
    lines
}

/// The plan as Markdown, for a pull request comment.
pub(crate) fn markdown(model: &Model<'_>) -> Vec<String> {
    let mut lines = vec![
        format!("## mw plan for `{}`", model.repository),
        String::new(),
    ];
    if !model.refresh_only {
        lines.push(format!("**Flow:** `{}`", model.shape.flow));
        lines.push(String::new());
        match model.baseline {
            Baseline::Known(_) if model.authority.is_empty() => {
                lines.push("No authority changes.".to_owned());
                lines.push(String::new());
            }
            Baseline::Known(_) => {
                lines.push("### Authority changes (review these first)".to_owned());
                lines.push(String::new());
                lines.push("| Agent | Setting | Before | After |".to_owned());
                lines.push("| --- | --- | --- | --- |".to_owned());
                for change in &model.authority {
                    lines.push(format!(
                        "| {} | `{}` | {} | {} |",
                        change.agent,
                        change.key,
                        cell(change.before.as_deref()),
                        cell(change.after.as_deref()),
                    ));
                }
                for permission in &model.permissions {
                    lines.push(String::new());
                    if !permission.gains.is_empty() {
                        lines.push(format!(
                            "The finish job of `{}` gains {}.",
                            permission.agent,
                            permission.gains.join(", ")
                        ));
                    }
                    if !permission.loses.is_empty() {
                        lines.push(format!(
                            "The finish job of `{}` loses {}.",
                            permission.agent,
                            permission.loses.join(", ")
                        ));
                    }
                }
                lines.push(String::new());
            }
            Baseline::New | Baseline::Unknown { .. } => {
                lines.push("### Authority".to_owned());
                lines.push(String::new());
                lines.push("```text".to_owned());
                agent_rows(model.shape, &mut lines);
                lines.push("```".to_owned());
                lines.push(String::new());
            }
            Baseline::Skipped => {}
        }
        if let Some(policy) = &model.policy {
            lines.push("### Policy".to_owned());
            lines.push(String::new());
            lines.push("```text".to_owned());
            let mut body = Vec::new();
            policy_section(policy, &mut body);
            while body.last().is_some_and(String::is_empty) {
                body.pop();
            }
            if body.first().is_some_and(|first| first == "Policy") {
                body.remove(0);
            }
            lines.extend(body);
            lines.push("```".to_owned());
            lines.push(String::new());
        }
    }
    lines.push("### Changes".to_owned());
    lines.push(String::new());
    lines.push("```text".to_owned());
    let mut body = Vec::new();
    changes(model, &mut body);
    body.extend(footer(model));
    while body.last().is_some_and(String::is_empty) {
        body.pop();
    }
    lines.extend(body);
    lines.push("```".to_owned());
    lines
}

fn cell(value: Option<&str>) -> String {
    value.map_or_else(|| "none".to_owned(), |text| format!("`{text}`"))
}

#[derive(Debug, Serialize)]
pub(crate) struct StagedDocument {
    schema: &'static str,
    mw_version: &'static str,
    agents: Vec<StagedAgent>,
}

#[derive(Debug, Serialize)]
struct StagedAgent {
    id: String,
    writes: Vec<StagedWrite>,
}

#[derive(Debug, Serialize)]
struct StagedWrite {
    kind: String,
    max: String,
    labels: Vec<String>,
    draft: bool,
    staged: bool,
    finish_job_permissions: Vec<&'static str>,
}

impl StagedDocument {
    pub(crate) fn new(shape: &FactoryShape) -> Self {
        Self {
            schema: "mw.plan.staged/v1",
            mw_version: env!("CARGO_PKG_VERSION"),
            agents: shape
                .agents
                .iter()
                .map(|agent| StagedAgent {
                    id: agent.id.clone(),
                    writes: agent
                        .writes
                        .iter()
                        .map(|write| StagedWrite {
                            kind: write.kind.clone(),
                            max: write.max.clone(),
                            labels: write.labels.clone(),
                            draft: write.draft,
                            staged: write.staged,
                            finish_job_permissions: write.permissions().to_vec(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

struct StagedRow {
    agent: Option<String>,
    kind: String,
    detail: String,
    note: String,
}

fn staged_rows(shape: &FactoryShape) -> Vec<StagedRow> {
    let mut rows = Vec::new();
    for agent in &shape.agents {
        if agent.writes.is_empty() {
            rows.push(StagedRow {
                agent: Some(agent.id.clone()),
                kind: "none".to_owned(),
                detail: String::new(),
                note: "writes nothing".to_owned(),
            });
        }
        for (index, write) in agent.writes.iter().enumerate() {
            let mut detail = format!("≤{}", write.max);
            if !write.labels.is_empty() {
                let _ = write!(detail, " · labels {}", write.labels.join(", "));
            }
            if write.draft {
                detail.push_str(" · draft");
            }
            if write.staged {
                detail.push_str(" · STAGED");
            }
            let note = if write.staged {
                "recorded in the task record, not applied".to_owned()
            } else if write.permissions().is_empty() {
                "applied by the finish job".to_owned()
            } else {
                format!("finish job: {}", write.permissions().join(" "))
            };
            rows.push(StagedRow {
                agent: (index == 0).then(|| agent.id.clone()),
                kind: write.kind.clone(),
                detail,
                note,
            });
        }
    }
    rows
}

/// `mw plan --staged` for a person.
pub(crate) fn staged_human(shape: &FactoryShape) -> Vec<String> {
    let rows = staged_rows(shape);
    let agent = shape.agents.iter().map(|a| a.id.len()).max().unwrap_or(0);
    let kind = rows.iter().map(|row| row.kind.len()).max().unwrap_or(0);
    let detail = rows
        .iter()
        .filter(|row| !row.note.starts_with("recorded"))
        .map(|row| row.detail.chars().count())
        .max()
        .unwrap_or(0);
    let mut lines = vec![
        "Writes agents may propose, and how mw applies them (preview only; nothing runs):"
            .to_owned(),
        String::new(),
    ];
    for row in rows {
        let name = row.agent.as_deref().unwrap_or("");
        let pad = detail.saturating_sub(row.detail.chars().count());
        lines.push(format!(
            "  {name:<agent$}  {:<kind$}  {}{}  {}",
            row.kind,
            row.detail,
            " ".repeat(pad),
            row.note
        ));
    }
    lines.push(String::new());
    lines.push(
        "Not a sandbox: agents still run with real credentials and network access.".to_owned(),
    );
    lines.push(
        "With --item <id>: shows the writes recorded for that task, including staged and rejected ones."
            .to_owned(),
    );
    lines
}

/// `mw plan --staged` as Markdown.
pub(crate) fn staged_markdown(shape: &FactoryShape) -> Vec<String> {
    let mut lines = vec![
        "## Writes agents may propose".to_owned(),
        String::new(),
        "| Agent | Write | Limits | How mw applies it |".to_owned(),
        "| --- | --- | --- | --- |".to_owned(),
    ];
    for row in staged_rows(shape) {
        lines.push(format!(
            "| {} | `{}` | {} | {} |",
            row.agent.as_deref().unwrap_or(""),
            row.kind,
            row.detail,
            row.note
        ));
    }
    lines.push(String::new());
    lines.push(
        "Preview only. Not a sandbox: agents still run with real credentials and network access."
            .to_owned(),
    );
    lines
}
