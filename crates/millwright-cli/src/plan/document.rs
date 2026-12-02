//! The plan as data: what `--format json` prints and `--out` saves (`mw.plan/v1`, spec 0003).
//! The human and Markdown renderers read the same [`Model`].

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use millwright_adapters::plan::{Action, Change, FieldChange, Plan, Reason, digest};
use millwright_config::graph::Graph;
use millwright_config::plan::{AuthorityChange, FactoryShape, Location};
use millwright_diag::{Diagnostic, json};
use serde::Serialize;

pub(crate) const SCHEMA: &str = "mw.plan/v1";

/// What the files on the default branch say, to compare authority with.
pub(crate) enum Baseline {
    /// The default branch has no factory files.
    New,
    /// The default branch has valid factory files.
    Known(Box<FactoryShape>),
    /// The default branch has factory files that do not validate.
    Unknown { branch: String, errors: usize },
    /// The files were not read: `--refresh-only` compares only what exists on GitHub.
    Skipped,
}

impl Baseline {
    fn name(&self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Known(_) => "default_branch",
            Self::Unknown { .. } => "unknown",
            Self::Skipped => "not_read",
        }
    }
}

/// A change to what the finish job of one agent may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PermissionChange {
    pub(crate) agent: String,
    pub(crate) gains: Vec<&'static str>,
    pub(crate) loses: Vec<&'static str>,
}

/// Everything the renderers need.
pub(crate) struct Model<'a> {
    pub(crate) repository: &'a str,
    pub(crate) shape: &'a FactoryShape,
    pub(crate) baseline: &'a Baseline,
    pub(crate) authority: Vec<AuthorityChange>,
    pub(crate) permissions: Vec<PermissionChange>,
    pub(crate) plan: &'a Plan,
    pub(crate) refresh_only: bool,
    pub(crate) verbose: u8,
}

impl Model<'_> {
    /// True when the flow differs from the default branch, or there is nothing to compare.
    pub(crate) fn graph_changed(&self) -> bool {
        match self.baseline {
            Baseline::Known(before) => before.flow != self.shape.flow,
            Baseline::New | Baseline::Unknown { .. } => true,
            Baseline::Skipped => false,
        }
    }
}

/// The permission changes of each agent, from the baseline to the files.
pub(crate) fn permission_changes(
    before: Option<&FactoryShape>,
    after: &FactoryShape,
) -> Vec<PermissionChange> {
    let mut changes = Vec::new();
    for agent in &after.agents {
        let old: BTreeSet<&'static str> = before
            .and_then(|shape| shape.agent(&agent.id))
            .map(millwright_config::plan::AgentShape::permissions)
            .unwrap_or_default();
        let new = agent.permissions();
        let gains: Vec<&'static str> = new.difference(&old).copied().collect();
        let loses: Vec<&'static str> = old.difference(&new).copied().collect();
        if !gains.is_empty() || !loses.is_empty() {
            changes.push(PermissionChange {
                agent: agent.id.clone(),
                gains,
                loses,
            });
        }
    }
    changes
}

/// The digest of the inferred graph: its edges, in order, with their bounds and validity.
pub(crate) fn graph_digest(graph: &Graph) -> String {
    let mut fields = BTreeMap::new();
    for vertex in &graph.vertices {
        fields.insert(format!("stage.{}", vertex.id), String::new());
    }
    for (index, edge) in graph.edges.iter().enumerate() {
        fields.insert(
            format!("edge.{index:04}"),
            format!(
                "{}.{}>{}:{}:{:?}",
                edge.from,
                edge.outcome,
                edge.to,
                edge.max_loops.map_or_else(String::new, |n| n.to_string()),
                edge.state
            ),
        );
    }
    digest(&fields)
}

/// The time as `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn rfc3339(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let rest = seconds % 86_400;
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[derive(Debug, Serialize)]
pub(crate) struct PlanDocument {
    schema: &'static str,
    mw_version: &'static str,
    repository: String,
    graph_digest: String,
    observed_at: String,
    graph_changed: bool,
    authority_baseline: &'static str,
    flow: String,
    authority_changes: Vec<AuthorityJson>,
    permission_changes: Vec<PermissionJson>,
    changes: Vec<ChangeJson>,
    summary: Summary,
    not_managed: Vec<String>,
    observed: BTreeMap<String, String>,
    diagnostics: Vec<millwright_diag::render::JsonDiagnostic>,
}

#[derive(Debug, Serialize)]
struct AuthorityJson {
    agent: String,
    path: String,
    before: Option<String>,
    after: Option<String>,
    location: Option<LocationJson>,
}

#[derive(Debug, Serialize)]
struct LocationJson {
    path: String,
    line: u64,
    column: u64,
}

#[derive(Debug, Serialize)]
struct PermissionJson {
    agent: String,
    gains: Vec<&'static str>,
    loses: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
struct ChangeJson {
    address: String,
    action: Action,
    reason: Reason,
    fields: Vec<FieldChange>,
    why: Vec<String>,
    help: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
struct Summary {
    create: usize,
    update: usize,
    delete: usize,
    adopt: usize,
    release: usize,
    reclaim: usize,
    blocked: usize,
    manual: usize,
}

impl From<&Location> for LocationJson {
    fn from(location: &Location) -> Self {
        Self {
            path: location.path.clone(),
            line: location.line,
            column: location.column,
        }
    }
}

impl From<&Change> for ChangeJson {
    fn from(change: &Change) -> Self {
        Self {
            address: change.address.to_string(),
            action: change.action,
            reason: change.reason,
            fields: change.fields.clone(),
            why: change.why.clone(),
            help: change.help.clone(),
        }
    }
}

impl PlanDocument {
    pub(crate) fn new(
        model: &Model<'_>,
        graph: &Graph,
        observed_at: SystemTime,
        diagnostics: &[Diagnostic],
    ) -> Self {
        let plan = model.plan;
        Self {
            schema: SCHEMA,
            mw_version: env!("CARGO_PKG_VERSION"),
            repository: model.repository.to_owned(),
            graph_digest: graph_digest(graph),
            observed_at: rfc3339(observed_at),
            graph_changed: model.graph_changed(),
            authority_baseline: model.baseline.name(),
            flow: model.shape.flow.clone(),
            authority_changes: model
                .authority
                .iter()
                .map(|change| AuthorityJson {
                    agent: change.agent.clone(),
                    path: change.key.clone(),
                    before: change.before.clone(),
                    after: change.after.clone(),
                    location: change.at.as_ref().map(LocationJson::from),
                })
                .collect(),
            permission_changes: model
                .permissions
                .iter()
                .map(|change| PermissionJson {
                    agent: change.agent.clone(),
                    gains: change.gains.clone(),
                    loses: change.loses.clone(),
                })
                .collect(),
            changes: plan.changes.iter().map(ChangeJson::from).collect(),
            summary: Summary {
                create: plan.count(Action::Create),
                update: plan.count(Action::Update),
                delete: plan.count(Action::Delete),
                adopt: plan.count(Action::Adopt),
                release: plan.count(Action::Release),
                reclaim: plan.count(Action::Reclaim),
                blocked: plan.count(Action::Blocked),
                manual: plan.count(Action::Manual),
            },
            not_managed: plan.not_managed.iter().map(ToString::to_string).collect(),
            observed: plan.observed.clone(),
            diagnostics: diagnostics.iter().map(json).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_epoch_and_a_known_day_print_as_utc() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let time = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        assert_eq!(rfc3339(time), "2027-01-15T08:00:00Z");
        let leap = UNIX_EPOCH + Duration::from_secs(1_709_251_199);
        assert_eq!(rfc3339(leap), "2024-02-29T23:59:59Z");
    }
}
