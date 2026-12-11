//! The adapter traits (`docs/specs/0004-providers.md#rust-traits-sketch`).
//!
//! A call that needs a capability the adapter does not provide returns
//! [`ProviderError::Unsupported`] or [`ProviderError::Manual`], so a declared table and the
//! behavior cannot drift apart without the conformance suite noticing.

use crate::capability::{Capability, CapabilityLevel, CapabilitySet, ProviderKind};
use crate::model::{
    Actor, AgentStage, Applied, Change, Check, Comment, Dispatch, Event, GeneratedFile, Handoff,
    HandoffRef, HookAction, JobEnv, NewPullRequest, Observed, Permission, PrRef, ProviderError,
    PullRequest, RawEvent, RenderInput, Resource, Review, RunCx, RunRef, RunStatus, StageMarker,
    Task, TaskContext, TaskId, TaskRecord, TaskSummary, Trust,
};

/// Common to all adapters.
pub trait Provider: Send + Sync {
    /// The adapter id, for example `github-issues`.
    fn id(&self) -> &str;

    /// The kind this adapter implements.
    fn kind(&self) -> ProviderKind;

    /// The declared capability table. Shown by `fact doctor`, used by `fact validate`.
    fn capabilities(&self) -> &CapabilitySet;

    /// Succeeds when the adapter can do `capability` itself. A call that needs the capability
    /// starts with this check.
    fn require(&self, capability: Capability) -> Result<(), ProviderError> {
        match self.capabilities().level(capability) {
            CapabilityLevel::Native | CapabilityLevel::Emulated => Ok(()),
            CapabilityLevel::Manual => Err(ProviderError::Manual {
                provider: self.id().to_owned(),
                capability,
            }),
            CapabilityLevel::Unsupported => Err(ProviderError::Unsupported {
                provider: self.id().to_owned(),
                capability,
            }),
        }
    }
}

/// Deploy time: plan and apply of provider-side resources.
#[expect(
    async_fn_in_trait,
    reason = "adapters are built in and called from one runtime; no caller needs a Send bound"
)]
pub trait Reconcile: Provider {
    /// The resources this adapter wants. Pure.
    fn desired(&self) -> Result<Vec<Resource>, ProviderError>;

    /// Read the current content at the addresses in `want`, with the proof of who made each
    /// resource: an ownership marker or an inventory entry makes it `Mine`, anything else is
    /// `Foreign`. Needs `drift.read`.
    async fn observe(&self, want: &[Resource]) -> Result<Vec<Observed>, ProviderError>;

    /// Apply one change. Applying an already-applied change is a no-op. Refuses to change a
    /// resource that fact did not create. Needs `provision`.
    async fn apply(&self, change: &Change) -> Result<Applied, ProviderError>;
}

/// Project tool: where tasks, stage markers, records, and handoffs live.
#[expect(
    async_fn_in_trait,
    reason = "adapters are built in and called from one runtime; no caller needs a Send bound"
)]
pub trait ProjectToolProvider: Provider {
    /// Read a task.
    async fn task(&self, cx: &RunCx, id: &TaskId) -> Result<Task, ProviderError>;

    /// Show a stage marker on a task. Needs `stage_marker`.
    async fn set_stage(
        &self,
        cx: &RunCx,
        id: &TaskId,
        marker: &StageMarker,
    ) -> Result<(), ProviderError>;

    /// List the tasks that have a stage marker. Needs `stage_marker`.
    async fn in_flight(&self, cx: &RunCx) -> Result<Vec<TaskSummary>, ProviderError>;

    /// Post a visible handoff. Needs `handoff`.
    async fn post_handoff(
        &self,
        cx: &RunCx,
        id: &TaskId,
        handoff: &Handoff,
    ) -> Result<HandoffRef, ProviderError>;

    /// Find the handoffs on a task, oldest first. Needs `handoff`.
    async fn handoffs(&self, cx: &RunCx, id: &TaskId) -> Result<Vec<Handoff>, ProviderError>;

    /// Read the task record that the factory identity wrote. A record by anyone else is never
    /// returned. Needs `task_record`.
    async fn record(&self, cx: &RunCx, id: &TaskId) -> Result<Option<TaskRecord>, ProviderError>;

    /// Write the task record as the identity in `cx`. Needs `task_record`.
    async fn write_record(
        &self,
        cx: &RunCx,
        id: &TaskId,
        record: &TaskRecord,
    ) -> Result<(), ProviderError>;

    /// The permission of the person who caused intake. Needs `intake.permission`.
    async fn permission(&self, cx: &RunCx, actor: &Actor) -> Result<Permission, ProviderError>;

    /// Tell a trusted comment from an untrusted one. Needs `comment_filter`. When the adapter
    /// cannot read permissions (`intake.permission` is not available), every comment is
    /// untrusted.
    async fn comment_trust(&self, cx: &RunCx, comment: &Comment) -> Result<Trust, ProviderError>;

    /// Give an approval signal on a task. Giving it twice changes nothing. Needs
    /// `approval.signal`.
    async fn signal(&self, cx: &RunCx, id: &TaskId, name: &str) -> Result<(), ProviderError>;

    /// True when the approval signal was given. Needs `approval.signal`.
    async fn signalled(&self, cx: &RunCx, id: &TaskId, name: &str) -> Result<bool, ProviderError>;

    /// Run a hook action. Needs the capability of the action.
    async fn hook(&self, cx: &RunCx, id: &TaskId, action: &HookAction)
    -> Result<(), ProviderError>;

    /// Map a raw event to an intake event, if it is one. Pure. Needs `intake`.
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError>;
}

/// Repository: code host operations.
#[expect(
    async_fn_in_trait,
    reason = "adapters are built in and called from one runtime; no caller needs a Send bound"
)]
pub trait RepositoryProvider: Provider {
    /// Create a branch from `from`. Creating it again changes nothing. Only `fact/` branches are
    /// allowed. Needs `branch.create`.
    async fn create_branch(&self, cx: &RunCx, name: &str, from: &str) -> Result<(), ProviderError>;

    /// Open a pull request for an existing branch. A branch with an open pull request gets
    /// that pull request back. Needs `pr.open`.
    async fn open_pr(&self, cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError>;

    /// Read a pull request. Needs `pr.read`.
    async fn pr(&self, cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError>;

    /// Review a pull request. Needs `pr.review`.
    async fn review(&self, cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError>;

    /// Read the checks of a pull request. Needs `checks.read`.
    async fn checks(&self, cx: &RunCx, pr: &PrRef) -> Result<Vec<Check>, ProviderError>;

    /// Map a raw event to a pull request event, if it is one. Pure. Needs `events.push`.
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError>;
}

/// Events: renders whatever makes the event source run `fact`.
pub trait EventProvider: Provider {
    /// The files that run `fact`. Pure. The same input gives the same output. Needs
    /// `run.on_event`, `serialize.per_task`, and `scope.per_stage`, and `run.schedule` when the
    /// input asks for a schedule.
    fn render(&self, input: &RenderInput) -> Result<Vec<GeneratedFile>, ProviderError>;

    /// Read the raw event that started this job, from the job environment. Needs
    /// `run.on_event`.
    fn current_event(&self, env: &JobEnv) -> Result<RawEvent, ProviderError>;
}

/// Agents: run time of agent stages.
#[expect(
    async_fn_in_trait,
    reason = "adapters are built in and called from one runtime; no caller needs a Send bound"
)]
pub trait AgentProvider: Provider {
    /// Prepare everything that does not need the vendor. Pure. Needs `outputs.proposed`, and the
    /// `limits.*` capability of each limit the stage sets.
    fn prepare(&self, stage: &AgentStage, task: &TaskContext) -> Result<Dispatch, ProviderError>;

    /// Start a run. Needs `dispatch`, and `dispatch.idempotent` when the key was used before.
    async fn dispatch(&self, cx: &RunCx, dispatch: &Dispatch) -> Result<RunRef, ProviderError>;

    /// Read where a run stands. Needs `status`.
    async fn status(&self, cx: &RunCx, run: &RunRef) -> Result<RunStatus, ProviderError>;

    /// Stop a run. Stopping a stopped run changes nothing. Needs `cancel`.
    async fn cancel(&self, cx: &RunCx, run: &RunRef) -> Result<(), ProviderError>;

    /// Send more instructions to a run. Needs `followup`.
    async fn followup(
        &self,
        cx: &RunCx,
        run: &RunRef,
        message: &str,
    ) -> Result<RunRef, ProviderError>;
}
