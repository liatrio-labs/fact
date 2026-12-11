//! Neutral types that cross the adapter traits. No vendor payload type appears here.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::capability::Capability;

/// Who a call acts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// The dedicated factory identity.
    Factory,
    /// Anyone else, by name.
    Other(String),
}

/// The context of one adapter call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCx {
    /// The identity the call acts as.
    pub identity: Identity,
}

impl RunCx {
    /// A call as the factory identity.
    #[must_use]
    pub const fn factory() -> Self {
        Self {
            identity: Identity::Factory,
        }
    }

    /// A call as another identity.
    #[must_use]
    pub fn other(name: impl Into<String>) -> Self {
        Self {
            identity: Identity::Other(name.into()),
        }
    }
}

macro_rules! name_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            /// Wrap a name.
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The name as text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

name_type!(
    /// A task in the project tool.
    TaskId
);
name_type!(
    /// A stage of the factory, named by its agent file.
    Stage
);
name_type!(
    /// A person or bot, by login.
    Actor
);
name_type!(
    /// A pull request.
    PrRef
);
name_type!(
    /// A started agent run.
    RunRef
);
name_type!(
    /// A posted handoff.
    HandoffRef
);

/// Why a provider call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// The adapter declares the capability `unsupported`.
    #[error("{provider} does not support `{capability}`")]
    Unsupported {
        /// The adapter id.
        provider: String,
        /// The capability the call needs.
        capability: Capability,
    },
    /// The adapter declares the capability `manual`: a person does it.
    #[error("`{capability}` is a manual step for {provider}")]
    Manual {
        /// The adapter id.
        provider: String,
        /// The capability the call needs.
        capability: Capability,
    },
    /// The thing the call names does not exist.
    #[error("{what} does not exist")]
    NotFound {
        /// What was looked up.
        what: String,
    },
    /// The vendor failed or refused the call.
    #[error("{reason}")]
    Failed {
        /// What the vendor said, with secrets removed.
        reason: String,
    },
    /// The adapter refused the call on a factory rule.
    #[error("refused: {reason}")]
    Refused {
        /// The rule that applied.
        reason: String,
    },
}

/// A raw event as the vendor delivered it, before the adapter interprets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEvent {
    /// The vendor's event name.
    pub name: String,
    /// The vendor's fields for the event.
    pub fields: BTreeMap<String, String>,
}

/// An event in the factory's own terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A task entered the factory.
    Intake {
        /// The task.
        task: TaskId,
        /// Who caused it.
        by: Actor,
    },
    /// A pull request was opened.
    PrOpened {
        /// Its head branch.
        branch: String,
    },
    /// A pull request was merged.
    PrMerged {
        /// Its head branch.
        branch: String,
    },
    /// A pull request was reviewed.
    PrReviewed {
        /// Its head branch.
        branch: String,
    },
}

/// A resource the adapter wants to exist on the provider side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// A stable address, for example `label/fact:running`.
    pub address: String,
    /// The normalized desired content.
    pub body: String,
}

/// One step that brings a provider-side resource to its desired state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The resource does not exist.
    Create(Resource),
    /// The resource exists with other content.
    Update(Resource),
}

impl Change {
    /// The resource the change brings to its desired state.
    #[must_use]
    pub const fn resource(&self) -> &Resource {
        match self {
            Self::Create(resource) | Self::Update(resource) => resource,
        }
    }
}

/// What applying one change did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The provider side changed.
    Changed,
    /// The provider side already matched. Nothing was written.
    Unchanged,
}

/// Who made a resource that was found on the provider side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ownership {
    /// An ownership marker or the inventory proves that fact created it.
    Mine,
    /// No proof. A person or another tool made it. fact does not change it.
    Foreign,
}

/// A resource found on the provider side, with the proof of who made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// What was found.
    pub resource: Resource,
    /// Whether fact made it.
    pub ownership: Ownership,
}

/// The result of comparing the wanted resources with the found ones.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Diff {
    /// The steps that bring the resources that fact owns, or that do not exist, to their desired
    /// state.
    pub changes: Vec<Change>,
    /// Addresses where a resource exists that fact did not create. These get no change. Plan
    /// shows them as conflicts.
    pub foreign: Vec<String>,
}

/// Compare `want` with `have`. Pure. It never deletes: removing a resource needs the
/// inventory, which proves that fact created it. It never updates a resource that fact did not
/// create.
#[must_use]
pub fn diff(want: &[Resource], have: &[Observed]) -> Diff {
    let mut result = Diff::default();
    for wanted in want {
        match have
            .iter()
            .find(|found| found.resource.address == wanted.address)
        {
            None => result.changes.push(Change::Create(wanted.clone())),
            Some(found) if found.ownership == Ownership::Foreign => {
                result.foreign.push(wanted.address.clone());
            }
            Some(found) if found.resource.body != wanted.body => {
                result.changes.push(Change::Update(wanted.clone()));
            }
            Some(_) => {}
        }
    }
    result
}

/// How far a task has come in its stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageStatus {
    /// Waiting to start.
    Queued,
    /// An agent or a hook is working.
    Running,
    /// Waiting for a person or a signal.
    Waiting,
    /// The stage failed.
    Failed,
    /// The stage finished.
    Done,
    /// A person stopped the task, and it waits to be resumed.
    Paused,
    /// The task is over without finishing: rejected or cancelled. The project tool shows no marker.
    Closed,
}

/// A task's stage as shown where people look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageMarker {
    /// The stage.
    pub stage: Stage,
    /// Its status.
    pub status: StageStatus,
}

/// A task as the project tool shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// The task.
    pub id: TaskId,
    /// Its title.
    pub title: String,
    /// Its stage marker, once it has one.
    pub stage: Option<StageMarker>,
    /// Its labels.
    pub labels: BTreeSet<String>,
    /// Its project tool status, once set.
    pub status: Option<String>,
    /// Who it is assigned to.
    pub assignees: BTreeSet<Actor>,
}

/// A task with a stage, as `in_flight` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSummary {
    /// The task.
    pub id: TaskId,
    /// Its stage marker.
    pub stage: StageMarker,
}

/// A visible note from one stage to the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff {
    /// The stage that wrote it.
    pub stage: Stage,
    /// The attempt that wrote it.
    pub attempt: u32,
    /// The text.
    pub body: String,
}

/// The factory-owned record of a task. Only the factory identity can author it.
pub use fact_run::TaskRecord;

/// What a person may do in the project tool.
pub use fact_run::Permission;

/// A comment on a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    /// Who wrote it.
    pub author: Actor,
    /// The text.
    pub body: String,
}

/// Whether a comment may steer the factory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// From someone with write access.
    Trusted,
    /// From anyone else.
    Untrusted,
}

/// A hook action on a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookAction {
    /// Add labels.
    AddLabels(Vec<String>),
    /// Move the task to a project tool status.
    SetStatus(String),
    /// Assign people.
    Assign(Vec<Actor>),
}

impl HookAction {
    /// The capability the action needs.
    #[must_use]
    pub const fn capability(&self) -> Capability {
        match self {
            Self::AddLabels(_) => Capability::Labels,
            Self::SetStatus(_) => Capability::StatusSet,
            Self::Assign(_) => Capability::Assign,
        }
    }
}

/// A pull request to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPullRequest {
    /// The head branch.
    pub branch: String,
    /// The branch it merges into.
    pub base: String,
    /// The title.
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub draft: bool,
}

/// Where a pull request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    /// Open.
    Open,
    /// Merged by a person.
    Merged,
    /// Closed without a merge.
    Closed,
}

/// A reviewer's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Approve.
    Approve,
    /// Ask for changes.
    RequestChanges,
    /// Comment only.
    Comment,
}

/// A review of a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    /// Who reviewed.
    pub author: Actor,
    /// Their verdict.
    pub verdict: Verdict,
    pub body: String,
}

/// A pull request as the code host shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    /// The head branch.
    pub branch: String,
    /// Where it stands.
    pub state: PrState,
    /// Its reviews, oldest first.
    pub reviews: Vec<Review>,
}

/// A check on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// The check's name.
    pub name: String,
    /// Its state.
    pub state: CheckState,
}

/// The state of a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    /// Not finished.
    Pending,
    /// Passed.
    Passed,
    /// Failed.
    Failed,
}

/// What the event adapter needs to render for one agent stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageJobs {
    /// The stage.
    pub stage: Stage,
    /// The secrets the agent file references, by name.
    pub secrets: BTreeSet<String>,
}

/// What the event adapter renders from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderInput {
    /// One entry for each agent file.
    pub stages: Vec<StageJobs>,
    /// How often `fact reconcile` runs, if it runs on a schedule.
    pub reconcile_every: Option<Duration>,
}

/// The phase of a stage that a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRole {
    /// Approval before, hooks before.
    Prepare,
    /// The agent, read-only.
    Agent,
    /// Outputs, hooks after, approval after.
    Finish,
    /// Run `fact reconcile`.
    Reconcile,
}

/// One job of a generated file, described without a vendor syntax.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobPlan {
    /// The job's name.
    pub name: String,
    /// The phase it runs.
    pub role: JobRole,
    /// True when the job holds a token that can write.
    pub write_token: bool,
    /// The secrets the job can read.
    pub secrets: BTreeSet<String>,
    /// The concurrency group that serializes the job per task, if any.
    pub concurrency: Option<String>,
}

/// A file the event adapter generates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    /// Where it is committed.
    pub path: String,
    /// The jobs it defines.
    pub jobs: Vec<JobPlan>,
}

/// The environment of the job that runs `fact`.
pub type JobEnv = BTreeMap<String, String>;

/// Limits that bound one agent run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Limits {
    /// Wall-clock time.
    pub timeout: Option<Duration>,
    /// Number of turns.
    pub max_turns: Option<u32>,
    /// Spend, in cents.
    pub budget_cents: Option<u64>,
}

/// One agent stage to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStage {
    /// The stage.
    pub stage: Stage,
    /// The prompt.
    pub prompt: String,
    /// The limits of the run.
    pub limits: Limits,
}

/// The task an agent works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskContext {
    /// The task.
    pub task: TaskId,
    /// The attempt of the stage.
    pub attempt: u32,
}

/// What credentials the agent holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteAccess {
    /// No write token. The agent proposes writes and the outputs step applies them.
    ProposeOnly,
    /// A token that can write.
    Write,
}

/// Everything one agent run needs, prepared without the vendor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispatch {
    /// The key that makes dispatching the same run twice start one run.
    pub key: String,
    /// The prompt.
    pub prompt: String,
    /// The branch the agent works on.
    pub branch: String,
    /// The limits of the run.
    pub limits: Limits,
    /// What credentials the agent holds.
    pub write_access: WriteAccess,
}

/// Where an agent run stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunStatus {
    /// Still working.
    Active,
    /// Finished.
    Finished,
    /// Failed, with the vendor's reason.
    Failed(String),
    /// Stopped by `cancel`.
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(address: &str, body: &str) -> Resource {
        Resource {
            address: address.to_owned(),
            body: body.to_owned(),
        }
    }

    fn found(address: &str, body: &str, ownership: Ownership) -> Observed {
        Observed {
            resource: resource(address, body),
            ownership,
        }
    }

    #[test]
    fn diff_creates_missing_and_updates_changed_and_never_deletes() {
        let want = [resource("a", "1"), resource("b", "2"), resource("c", "3")];
        let have = [
            found("b", "old", Ownership::Mine),
            found("c", "3", Ownership::Mine),
            found("x", "9", Ownership::Mine),
        ];
        assert_eq!(
            diff(&want, &have),
            Diff {
                changes: vec![
                    Change::Create(resource("a", "1")),
                    Change::Update(resource("b", "2")),
                ],
                foreign: vec![],
            }
        );
        let same = [
            found("a", "1", Ownership::Mine),
            found("b", "2", Ownership::Mine),
            found("c", "3", Ownership::Mine),
        ];
        assert_eq!(diff(&want, &same), Diff::default());
    }

    #[test]
    fn diff_never_updates_a_resource_that_mw_did_not_create() {
        let want = [resource("a", "1"), resource("b", "2")];
        let have = [
            found("a", "other content", Ownership::Foreign),
            found("b", "2", Ownership::Foreign),
        ];
        assert_eq!(
            diff(&want, &have),
            Diff {
                changes: vec![],
                foreign: vec!["a".to_owned(), "b".to_owned()],
            }
        );
    }

    #[test]
    fn a_hook_action_names_its_capability() {
        assert_eq!(
            HookAction::SetStatus("Doing".to_owned()).capability(),
            Capability::StatusSet
        );
        assert_eq!(
            HookAction::AddLabels(vec![]).capability(),
            Capability::Labels
        );
        assert_eq!(HookAction::Assign(vec![]).capability(), Capability::Assign);
    }
}
