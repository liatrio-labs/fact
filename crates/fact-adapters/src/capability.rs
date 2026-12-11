//! The capability contract (`docs/specs/0004-providers.md#capability-contract`).
//!
//! Every adapter declares a level for every capability that applies to its kind. A
//! [`CapabilitySet`] cannot be built with a missing, duplicate, or foreign capability, so a
//! declared table is always complete.

use std::collections::BTreeMap;
use std::fmt;

/// One of the four provider kinds an adapter implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderKind {
    /// Where tasks live and how their stage is shown.
    ProjectTool,
    /// Where code, branches, and pull requests live.
    Repository,
    /// What runs `fact` when something happens.
    Events,
    /// Who does the work in an agent stage.
    Agents,
}

impl ProviderKind {
    /// Every provider kind, once each.
    pub const ALL: [Self; 4] = [
        Self::ProjectTool,
        Self::Repository,
        Self::Events,
        Self::Agents,
    ];

    /// The name used in the agent files and in `fact doctor`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ProjectTool => "project-tool",
            Self::Repository => "repository",
            Self::Events => "events",
            Self::Agents => "agents",
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// How an adapter provides a capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CapabilityLevel {
    /// The vendor API does it directly.
    Native,
    /// fact gets the same effect from other primitives.
    Emulated,
    /// Only a person can do it. fact prints the steps and verifies the result.
    Manual,
    /// Not possible with this adapter.
    Unsupported,
}

impl CapabilityLevel {
    /// The name shown in `fact doctor` and `fact plan`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Emulated => "emulated",
            Self::Manual => "manual",
            Self::Unsupported => "unsupported",
        }
    }

    /// True when fact can call the capability itself (`native` or `emulated`).
    #[must_use]
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Native | Self::Emulated)
    }
}

impl fmt::Display for CapabilityLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A thing an adapter can do. Capabilities that no trait method uses yet are added with the
/// slice that adds the method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    /// Create or update the provider-side resources the factory needs.
    Provision,
    /// Read provider-side configuration back to compare with desired state.
    DriftRead,
    /// Detect that a task entered the factory, and who caused it.
    Intake,
    /// Check the permission of the person who caused intake.
    IntakePermission,
    /// Show and change a task's stage where people look.
    StageMarker,
    /// Store a factory-owned record per task that only the factory identity can author.
    TaskRecord,
    /// Post a visible handoff that the next stage can find.
    Handoff,
    /// Tell trusted comments from untrusted ones.
    CommentFilter,
    /// Map an approval gate's `signal` to a project tool action.
    ApprovalSignal,
    /// Hook action: change labels.
    Labels,
    /// Hook action: move the task to a status.
    StatusSet,
    /// Hook action: assign people.
    Assign,
    /// Create a branch.
    BranchCreate,
    /// Open a pull request.
    PrOpen,
    /// Read a pull request.
    PrRead,
    /// Review a pull request.
    PrReview,
    /// Read the checks of a pull request.
    ChecksRead,
    /// Deliver repository events (opened, merged, reviewed) to the event adapter.
    EventsPush,
    /// Run `fact` in a job when an event arrives.
    RunOnEvent,
    /// Run `fact reconcile` on a schedule.
    RunSchedule,
    /// At most one `fact` job works on a task at a time.
    SerializePerTask,
    /// Give each stage only its own secrets and permissions.
    ScopePerStage,
    /// Start a run with a prompt and repository context.
    Dispatch,
    /// Dispatching twice with the same key starts one run.
    DispatchIdempotent,
    /// Read whether a run is active, finished, or failed.
    Status,
    /// Stop a run.
    Cancel,
    /// Send more instructions to the same run.
    Followup,
    /// Run the agent without write access, so it can only propose writes.
    OutputsProposed,
    /// Stop a run at a wall-clock time.
    LimitsTimeout,
    /// Stop a run after a number of turns.
    LimitsMaxTurns,
    /// Stop a run at a spend amount.
    LimitsBudget,
}

enum Scope {
    Every,
    Only(ProviderKind),
}

impl Capability {
    /// Every capability, once each.
    pub const ALL: [Self; 31] = [
        Self::Provision,
        Self::DriftRead,
        Self::Intake,
        Self::IntakePermission,
        Self::StageMarker,
        Self::TaskRecord,
        Self::Handoff,
        Self::CommentFilter,
        Self::ApprovalSignal,
        Self::Labels,
        Self::StatusSet,
        Self::Assign,
        Self::BranchCreate,
        Self::PrOpen,
        Self::PrRead,
        Self::PrReview,
        Self::ChecksRead,
        Self::EventsPush,
        Self::RunOnEvent,
        Self::RunSchedule,
        Self::SerializePerTask,
        Self::ScopePerStage,
        Self::Dispatch,
        Self::DispatchIdempotent,
        Self::Status,
        Self::Cancel,
        Self::Followup,
        Self::OutputsProposed,
        Self::LimitsTimeout,
        Self::LimitsMaxTurns,
        Self::LimitsBudget,
    ];

    /// The id used in the spec and in `fact doctor` (`drift.read`, `pr.open`, ...).
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Provision => "provision",
            Self::DriftRead => "drift.read",
            Self::Intake => "intake",
            Self::IntakePermission => "intake.permission",
            Self::StageMarker => "stage_marker",
            Self::TaskRecord => "task_record",
            Self::Handoff => "handoff",
            Self::CommentFilter => "comment_filter",
            Self::ApprovalSignal => "approval.signal",
            Self::Labels => "labels",
            Self::StatusSet => "status.set",
            Self::Assign => "assign",
            Self::BranchCreate => "branch.create",
            Self::PrOpen => "pr.open",
            Self::PrRead => "pr.read",
            Self::PrReview => "pr.review",
            Self::ChecksRead => "checks.read",
            Self::EventsPush => "events.push",
            Self::RunOnEvent => "run.on_event",
            Self::RunSchedule => "run.schedule",
            Self::SerializePerTask => "serialize.per_task",
            Self::ScopePerStage => "scope.per_stage",
            Self::Dispatch => "dispatch",
            Self::DispatchIdempotent => "dispatch.idempotent",
            Self::Status => "status",
            Self::Cancel => "cancel",
            Self::Followup => "followup",
            Self::OutputsProposed => "outputs.proposed",
            Self::LimitsTimeout => "limits.timeout",
            Self::LimitsMaxTurns => "limits.max-turns",
            Self::LimitsBudget => "limits.budget",
        }
    }

    const fn scope(self) -> Scope {
        match self {
            Self::Provision | Self::DriftRead => Scope::Every,
            Self::Intake
            | Self::IntakePermission
            | Self::StageMarker
            | Self::TaskRecord
            | Self::Handoff
            | Self::CommentFilter
            | Self::ApprovalSignal
            | Self::Labels
            | Self::StatusSet
            | Self::Assign => Scope::Only(ProviderKind::ProjectTool),
            Self::BranchCreate
            | Self::PrOpen
            | Self::PrRead
            | Self::PrReview
            | Self::ChecksRead
            | Self::EventsPush => Scope::Only(ProviderKind::Repository),
            Self::RunOnEvent | Self::RunSchedule | Self::SerializePerTask | Self::ScopePerStage => {
                Scope::Only(ProviderKind::Events)
            }
            Self::Dispatch
            | Self::DispatchIdempotent
            | Self::Status
            | Self::Cancel
            | Self::Followup
            | Self::OutputsProposed
            | Self::LimitsTimeout
            | Self::LimitsMaxTurns
            | Self::LimitsBudget => Scope::Only(ProviderKind::Agents),
        }
    }

    /// True when an adapter of `kind` declares a level for this capability.
    #[must_use]
    pub const fn applies_to(self, kind: ProviderKind) -> bool {
        match self.scope() {
            Scope::Every => true,
            Scope::Only(only) => only as u8 == kind as u8,
        }
    }

    /// Every capability that applies to `kind`.
    pub fn for_kind(kind: ProviderKind) -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(move |capability| capability.applies_to(kind))
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// A capability table that is not valid for its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CapabilityError {
    /// The capability belongs to another provider kind.
    #[error("capability `{capability}` does not apply to {kind} adapters")]
    DoesNotApply {
        /// The offending capability.
        capability: Capability,
        /// The kind of the table.
        kind: ProviderKind,
    },
    /// The capability has two levels.
    #[error("capability `{capability}` is declared twice")]
    Duplicate {
        /// The offending capability.
        capability: Capability,
    },
    /// The capability has no level.
    #[error("capability `{capability}` has no declared level")]
    Missing {
        /// The offending capability.
        capability: Capability,
    },
}

/// The complete capability table of one adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilitySet {
    kind: ProviderKind,
    levels: BTreeMap<Capability, CapabilityLevel>,
}

impl CapabilitySet {
    /// Build a table from declared levels. Every capability of `kind` needs exactly one level.
    pub fn new(
        kind: ProviderKind,
        declared: impl IntoIterator<Item = (Capability, CapabilityLevel)>,
    ) -> Result<Self, CapabilityError> {
        let mut levels = BTreeMap::new();
        for (capability, level) in declared {
            if !capability.applies_to(kind) {
                return Err(CapabilityError::DoesNotApply { capability, kind });
            }
            if levels.insert(capability, level).is_some() {
                return Err(CapabilityError::Duplicate { capability });
            }
        }
        if let Some(capability) = Capability::for_kind(kind).find(|c| !levels.contains_key(c)) {
            return Err(CapabilityError::Missing { capability });
        }
        Ok(Self { kind, levels })
    }

    /// A table that declares every capability of `kind` at one level.
    #[must_use]
    pub fn uniform(kind: ProviderKind, level: CapabilityLevel) -> Self {
        Self {
            kind,
            levels: Capability::for_kind(kind)
                .map(|capability| (capability, level))
                .collect(),
        }
    }

    /// The same table with one level replaced.
    pub fn with(
        mut self,
        capability: Capability,
        level: CapabilityLevel,
    ) -> Result<Self, CapabilityError> {
        if !capability.applies_to(self.kind) {
            return Err(CapabilityError::DoesNotApply {
                capability,
                kind: self.kind,
            });
        }
        self.levels.insert(capability, level);
        Ok(self)
    }

    /// The kind this table is for.
    #[must_use]
    pub const fn kind(&self) -> ProviderKind {
        self.kind
    }

    /// The declared level. A capability of another kind is `unsupported`.
    #[must_use]
    pub fn level(&self, capability: Capability) -> CapabilityLevel {
        self.levels
            .get(&capability)
            .copied()
            .unwrap_or(CapabilityLevel::Unsupported)
    }

    /// Every declared capability with its level, in a stable order.
    pub fn iter(&self) -> impl Iterator<Item = (Capability, CapabilityLevel)> + '_ {
        self.levels
            .iter()
            .map(|(capability, level)| (*capability, *level))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_capability_has_a_unique_id_and_belongs_to_a_kind() {
        let mut ids: Vec<&str> = Capability::ALL.iter().map(|c| c.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), Capability::ALL.len());
        for kind in ProviderKind::ALL {
            assert!(Capability::for_kind(kind).count() >= 3, "{kind}");
        }
    }

    #[test]
    fn a_table_needs_every_capability_of_its_kind_exactly_once() {
        let all = || {
            Capability::for_kind(ProviderKind::Repository)
                .map(|capability| (capability, CapabilityLevel::Native))
        };
        assert!(CapabilitySet::new(ProviderKind::Repository, all()).is_ok());

        let missing = all().skip(1);
        assert!(matches!(
            CapabilitySet::new(ProviderKind::Repository, missing),
            Err(CapabilityError::Missing { .. })
        ));

        let duplicate = all().chain([(Capability::PrOpen, CapabilityLevel::Manual)]);
        assert_eq!(
            CapabilitySet::new(ProviderKind::Repository, duplicate),
            Err(CapabilityError::Duplicate {
                capability: Capability::PrOpen
            })
        );

        let foreign = all().chain([(Capability::Dispatch, CapabilityLevel::Native)]);
        assert_eq!(
            CapabilitySet::new(ProviderKind::Repository, foreign),
            Err(CapabilityError::DoesNotApply {
                capability: Capability::Dispatch,
                kind: ProviderKind::Repository
            })
        );
    }

    #[test]
    fn with_replaces_one_level_and_rejects_a_foreign_capability() {
        let set = CapabilitySet::uniform(ProviderKind::Agents, CapabilityLevel::Native)
            .with(Capability::LimitsBudget, CapabilityLevel::Emulated)
            .unwrap();
        assert_eq!(
            set.level(Capability::LimitsBudget),
            CapabilityLevel::Emulated
        );
        assert_eq!(set.level(Capability::Dispatch), CapabilityLevel::Native);
        assert_eq!(set.level(Capability::PrOpen), CapabilityLevel::Unsupported);
        assert!(
            set.with(Capability::PrOpen, CapabilityLevel::Native)
                .is_err()
        );
    }

    #[test]
    fn only_native_and_emulated_are_available() {
        let available: Vec<_> = [
            CapabilityLevel::Native,
            CapabilityLevel::Emulated,
            CapabilityLevel::Manual,
            CapabilityLevel::Unsupported,
        ]
        .into_iter()
        .map(CapabilityLevel::is_available)
        .collect();
        assert_eq!(available, [true, true, false, false]);
    }
}
