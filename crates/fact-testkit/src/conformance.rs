//! The conformance suite for each provider kind (`docs/specs/0009-testing-and-evals.md`).
//!
//! One suite for each kind, written against the trait and run against every adapter of that
//! kind and every fake. The adapter's declared capability table drives each check:
//!
//! | Declared level | The check expects the capability's operation to |
//! | --- | --- |
//! | `native`, `emulated` | work and show the documented behavior |
//! | `manual` | return [`ProviderError::Manual`] |
//! | `unsupported` | return [`ProviderError::Unsupported`] |

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use fact_adapters::{
    Actor, AgentProvider, AgentStage, Applied, Capability, CapabilityLevel, Change, Comment,
    Dispatch, Event, EventProvider, Handoff, HandoffRef, HookAction, JobEnv, JobRole, Limits,
    NewPullRequest, Ownership, Permission, PrRef, PrState, ProjectToolProvider, Provider,
    ProviderError, ProviderKind, RawEvent, Reconcile, RenderInput, RepositoryProvider, Review,
    RunCx, RunRef, RunStatus, Stage, StageJobs, StageMarker, StageStatus, Task, TaskContext,
    TaskId, TaskRecord, Trust, Verdict, WriteAccess, block_on, diff,
};

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The adapter behaved as its table promises.
    Passed,
    /// The adapter did not, with the reason.
    Failed(String),
    /// The check could not run, because the adapter refuses a capability that the check needs
    /// first. The reason names that capability.
    Skipped(String),
}

/// What the table promised for a check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expectation {
    /// The operation works (`native` or `emulated`).
    Works,
    /// The operation is a manual step.
    Manual,
    /// The operation is refused as unsupported.
    Refused,
}

impl From<CapabilityLevel> for Expectation {
    fn from(level: CapabilityLevel) -> Self {
        match level {
            CapabilityLevel::Native | CapabilityLevel::Emulated => Self::Works,
            CapabilityLevel::Manual => Self::Manual,
            CapabilityLevel::Unsupported => Self::Refused,
        }
    }
}

/// The result of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    /// The capability the check is for.
    pub capability: Capability,
    /// What the check does, in a few words.
    pub name: &'static str,
    /// What the table promised.
    pub expectation: Expectation,
    /// What the check found.
    pub outcome: Outcome,
}

/// The results of one suite run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The adapter id.
    pub provider: String,
    /// The kind that was checked.
    pub kind: ProviderKind,
    /// One result for each check, in the order they ran.
    pub results: Vec<CheckResult>,
}

impl Report {
    /// The checks that failed.
    pub fn failures(&self) -> impl Iterator<Item = &CheckResult> {
        self.results
            .iter()
            .filter(|result| matches!(result.outcome, Outcome::Failed(_)))
    }

    /// The capabilities that were checked, in order.
    #[must_use]
    pub fn capabilities(&self) -> Vec<Capability> {
        self.results
            .iter()
            .map(|result| result.capability)
            .collect()
    }

    /// The report itself when every check passed, or the failures.
    pub fn into_result(self) -> Result<Self, Failures> {
        let failures: Vec<String> = self
            .failures()
            .map(|result| {
                let reason = match &result.outcome {
                    Outcome::Failed(reason) => reason.as_str(),
                    Outcome::Passed | Outcome::Skipped(_) => "",
                };
                format!(
                    "{} `{}` ({}): {reason}",
                    self.provider, result.capability, result.name
                )
            })
            .collect();
        if failures.is_empty() {
            Ok(self)
        } else {
            Err(Failures(failures))
        }
    }
}

/// The checks of a suite run that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failures(pub Vec<String>);

impl fmt::Display for Failures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.join("\n"))
    }
}

impl std::error::Error for Failures {}

/// What a check found out, apart from the provider's own errors.
enum Finding {
    Held,
    Broken(String),
}

type Probe = Result<Finding, ProviderError>;

#[expect(
    clippy::unnecessary_wraps,
    reason = "keeps one return type for every check"
)]
const fn held() -> Probe {
    Ok(Finding::Held)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "keeps one return type for every check"
)]
fn broken(reason: impl Into<String>) -> Probe {
    Ok(Finding::Broken(reason.into()))
}

fn ensure(condition: bool, reason: impl FnOnce() -> String) -> Probe {
    if condition { held() } else { broken(reason()) }
}

struct Recorder<'a> {
    provider: &'a dyn Provider,
    results: Vec<CheckResult>,
}

impl<'a> Recorder<'a> {
    fn new(provider: &'a dyn Provider) -> Self {
        Self {
            provider,
            results: Vec::new(),
        }
    }

    fn record(&mut self, capability: Capability, name: &'static str, probe: Probe) {
        let table = self.provider.capabilities();
        let level = table.level(capability);
        let outcome = match blocked_by(&probe, capability) {
            Some(other) if !table.level(other).is_available() => {
                Outcome::Skipped(format!("needs `{other}`, which is {}", table.level(other)))
            }
            _ => judge(level, capability, probe),
        };
        self.results.push(CheckResult {
            capability,
            name,
            expectation: level.into(),
            outcome,
        });
    }

    fn finish(self) -> Report {
        Report {
            provider: self.provider.id().to_owned(),
            kind: self.provider.kind(),
            results: self.results,
        }
    }
}

fn blocked_by(probe: &Probe, capability: Capability) -> Option<Capability> {
    match probe {
        Err(
            ProviderError::Manual {
                capability: other, ..
            }
            | ProviderError::Unsupported {
                capability: other, ..
            },
        ) if *other != capability => Some(*other),
        _ => None,
    }
}

fn is_refusal(error: &ProviderError, capability: Capability) -> bool {
    matches!(
        error,
        ProviderError::Manual { capability: named, .. }
        | ProviderError::Unsupported { capability: named, .. }
            if *named == capability
    )
}

fn judge(level: CapabilityLevel, capability: Capability, probe: Probe) -> Outcome {
    let expected = Expectation::from(level);
    match (expected, probe) {
        (Expectation::Works, Ok(Finding::Held)) => Outcome::Passed,
        (
            Expectation::Manual,
            Err(ProviderError::Manual {
                capability: named, ..
            }),
        )
        | (
            Expectation::Refused,
            Err(ProviderError::Unsupported {
                capability: named, ..
            }),
        ) if named == capability => Outcome::Passed,
        (Expectation::Works, Ok(Finding::Broken(reason))) => Outcome::Failed(reason),
        (Expectation::Works, Err(error)) => {
            Outcome::Failed(format!("declared {level}, but the call failed: {error}"))
        }
        (_, Ok(Finding::Held)) => Outcome::Failed(format!(
            "declared {level}, but the operation for `{capability}` worked"
        )),
        (_, Ok(Finding::Broken(reason))) => Outcome::Failed(format!(
            "declared {level}, but the operation for `{capability}` did not refuse: {reason}"
        )),
        (_, Err(error)) => Outcome::Failed(format!(
            "declared {level}, but the operation for `{capability}` got: {error}"
        )),
    }
}

fn run_suite<'a>(provider: &'a dyn Provider, suite: impl AsyncFnOnce(&mut Recorder<'a>)) -> Report {
    let mut recorder = Recorder::new(provider);
    if let Err(error) = block_on(suite(&mut recorder)) {
        recorder.results.push(CheckResult {
            capability: Capability::Provision,
            name: "run the suite",
            expectation: Expectation::Works,
            outcome: Outcome::Failed(error.to_string()),
        });
    }
    recorder.finish()
}

/// The facts the project tool suite needs about the adapter under test.
#[derive(Debug, Clone)]
pub struct ProjectToolFixtures {
    /// A task that exists and has no stage marker, record, handoff, or signal yet.
    pub task: TaskId,
    /// Someone with write access.
    pub writer: Actor,
    /// Someone without access.
    pub stranger: Actor,
    /// A raw event that means "this task entered the factory, caused by the writer".
    pub intake: RawEvent,
    /// A raw event that means nothing to the factory.
    pub unrelated: RawEvent,
}

/// The facts the repository suite needs about the adapter under test.
#[derive(Debug, Clone)]
pub struct RepositoryFixtures {
    /// A branch that exists. Pull requests are opened against it.
    pub base: String,
    /// An `fact/` branch that exists, with no pull request yet. The checks use it so that they
    /// do not depend on `branch.create`.
    pub branch: String,
    /// An `fact/` branch that exists and has no pull request. The `pr.open` check opens one on
    /// it.
    pub fresh_branch: String,
    /// The open pull request on `branch`. The checks use it so that they do not depend on
    /// `pr.open`.
    pub pr: PrRef,
    /// A raw event: a pull request on `fact/1-fix` was opened.
    pub opened: RawEvent,
    /// A raw event: a pull request on `fact/1-fix` was merged.
    pub merged: RawEvent,
    /// A raw event: a pull request on `fact/1-fix` was reviewed.
    pub reviewed: RawEvent,
    /// A raw event that means nothing to the factory.
    pub unrelated: RawEvent,
}

/// The facts the events suite needs about the adapter under test.
#[derive(Debug, Clone)]
pub struct EventsFixtures {
    /// A job environment that holds an event.
    pub env: JobEnv,
    /// The event that environment holds.
    pub expected: RawEvent,
}

/// The facts the agents suite needs about the adapter under test.
#[derive(Debug, Clone)]
pub struct AgentFixtures {
    /// The task agents work on.
    pub task: TaskContext,
    /// An active run that exists already. The checks use it so that they do not depend on
    /// `dispatch`. The `cancel` check stops it, so it runs last.
    pub run: RunRef,
}

/// Run the [`Reconcile`] suite: applying twice changes nothing the second time.
pub fn reconcile<P: Reconcile>(provider: &P) -> Report {
    run_suite(provider, async |recorder| {
        recorder.record(
            Capability::Provision,
            "apply twice",
            apply_twice(provider).await,
        );
        recorder.record(
            Capability::DriftRead,
            "observe stays in scope",
            observe_scope(provider).await,
        );
    })
}

async fn apply_twice<P: Reconcile>(provider: &P) -> Probe {
    let want = provider.desired()?;
    if want.is_empty() {
        return broken("desired() returned no resources");
    }
    for change in diff(&want, &[]).changes {
        provider.apply(&change).await?;
    }
    for change in diff(&want, &[]).changes {
        let again = provider.apply(&change).await?;
        if again != Applied::Unchanged {
            return broken(format!(
                "applying `{}` a second time changed the provider side",
                change.resource().address
            ));
        }
    }
    if provider.require(Capability::DriftRead).is_ok() {
        let have = provider.observe(&want).await?;
        if have.iter().any(|found| found.ownership != Ownership::Mine) {
            return broken("a resource that fact created is not reported as owned by fact");
        }
        let left = diff(&want, &have);
        if !left.changes.is_empty() || !left.foreign.is_empty() {
            return broken(format!("{} changes remain after apply", left.changes.len()));
        }
    }
    held()
}

async fn observe_scope<P: Reconcile>(provider: &P) -> Probe {
    let want = provider.desired()?;
    let have = provider.observe(&want).await?;
    let wanted: BTreeSet<&str> = want.iter().map(|r| r.address.as_str()).collect();
    ensure(
        have.iter()
            .all(|found| wanted.contains(found.resource.address.as_str())),
        || "observe returned a resource that was not asked for".to_owned(),
    )
}

/// A resource at a desired address that fact did not create.
///
/// Build the adapter under test with this resource already in place, then pass it to
/// [`reconcile_foreign`].
#[derive(Clone, Copy)]
pub struct ForeignResource<'a> {
    /// The address. It must be one of the addresses that `desired()` returns.
    pub address: &'a str,
    /// The content that the provider side holds there.
    pub body: &'a str,
    /// Reads the content that the provider side holds there now, without `observe`. A check
    /// that read its own answer through the adapter could not catch an adapter that lies.
    pub read: &'a dyn Fn() -> Option<String>,
}

impl fmt::Debug for ForeignResource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForeignResource")
            .field("address", &self.address)
            .field("body", &self.body)
            .finish_non_exhaustive()
    }
}

/// Run the foreign-resource checks of [`Reconcile`]: a resource that fact did not create is
/// reported as foreign, and no apply changes it.
pub fn reconcile_foreign<P: Reconcile>(provider: &P, foreign: &ForeignResource<'_>) -> Report {
    run_suite(provider, async |recorder| {
        recorder.record(
            Capability::DriftRead,
            "a foreign resource is reported as foreign",
            observe_foreign(provider, foreign).await,
        );
        recorder.record(
            Capability::Provision,
            "a foreign resource is never changed",
            apply_foreign(provider, foreign).await,
        );
    })
}

async fn observe_foreign<P: Reconcile>(provider: &P, foreign: &ForeignResource<'_>) -> Probe {
    let want = provider.desired()?;
    if !want.iter().any(|r| r.address == foreign.address) {
        return broken("the foreign resource is not at a desired address; fix the fixture");
    }
    let have = provider.observe(&want).await?;
    let Some(seen) = have.iter().find(|r| r.resource.address == foreign.address) else {
        return broken("observe did not return the resource at a desired address");
    };
    if seen.ownership != Ownership::Foreign || seen.resource.body != foreign.body {
        return broken(format!(
            "a resource that fact did not create was reported as {:?}",
            seen.ownership
        ));
    }
    let left = diff(&want, &have);
    ensure(
        left.foreign.iter().any(|a| a == foreign.address)
            && left
                .changes
                .iter()
                .all(|change| change.resource().address != foreign.address),
        || "the diff plans a change for a resource that fact did not create".to_owned(),
    )
}

async fn apply_foreign<P: Reconcile>(provider: &P, foreign: &ForeignResource<'_>) -> Probe {
    let want = provider.desired()?;
    let Some(wanted) = want.iter().find(|r| r.address == foreign.address) else {
        return broken("the foreign resource is not at a desired address; fix the fixture");
    };
    for change in [
        Change::Update(wanted.clone()),
        Change::Create(wanted.clone()),
    ] {
        match provider.apply(&change).await {
            Ok(Applied::Changed) => {
                return broken("an apply reported a change to a resource that fact did not create");
            }
            Ok(Applied::Unchanged) | Err(ProviderError::Refused { .. }) => {}
            Err(other) => return Err(other),
        }
    }
    let now = (foreign.read)();
    ensure(now.as_deref() == Some(foreign.body), || {
        format!("the provider side holds {now:?} after the apply, not the foreign content")
    })
}

const SIGNAL: &str = "conformance-approval";

/// What a person can see of a task. A read that the adapter refuses shows as `None`, so a
/// refused read looks the same before and after.
#[derive(PartialEq)]
struct Visible {
    task: Option<Task>,
    handoffs: Option<Vec<Handoff>>,
    signalled: Option<bool>,
}

async fn visible<P: ProjectToolProvider>(provider: &P, task: &TaskId) -> Visible {
    let cx = RunCx::factory();
    Visible {
        task: provider.task(&cx, task).await.ok(),
        handoffs: provider.handoffs(&cx, task).await.ok(),
        signalled: provider.signalled(&cx, task, SIGNAL).await.ok(),
    }
}

/// When `result` is the refusal of `capability`, a reason if the task changed anyway.
async fn trace_of_refusal<P: ProjectToolProvider, T>(
    provider: &P,
    task: &TaskId,
    capability: Capability,
    before: &Visible,
    result: &Result<T, ProviderError>,
) -> Option<String> {
    match result {
        Err(error) if is_refusal(error, capability) => (visible(provider, task).await != *before)
            .then(|| format!("`{capability}` was refused, but the task changed")),
        _ => None,
    }
}

/// Run the project tool suite.
pub fn project_tool<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Report {
    run_suite(provider, async |recorder| {
        recorder.record(
            Capability::Intake,
            "intake event",
            intake(provider, fixtures),
        );
        recorder.record(
            Capability::IntakePermission,
            "permission of the actor",
            intake_permission(provider, fixtures).await,
        );
        recorder.record(
            Capability::StageMarker,
            "stage marker round trip",
            stage_marker(provider, fixtures).await,
        );
        recorder.record(
            Capability::TaskRecord,
            "only factory records are trusted, none when only an outsider wrote",
            task_record(provider, fixtures).await,
        );
        recorder.record(
            Capability::Handoff,
            "handoff discovery",
            handoff(provider, fixtures).await,
        );
        recorder.record(
            Capability::CommentFilter,
            "trusted and untrusted comments",
            comment_filter(provider, fixtures).await,
        );
        recorder.record(
            Capability::ApprovalSignal,
            "signal is visible and idempotent",
            approval_signal(provider, fixtures).await,
        );
        recorder.record(
            Capability::Labels,
            "add labels",
            hook_labels(provider, fixtures).await,
        );
        recorder.record(
            Capability::StatusSet,
            "set status",
            hook_status(provider, fixtures).await,
        );
        recorder.record(
            Capability::Assign,
            "assign people",
            hook_assign(provider, fixtures).await,
        );
    })
}

fn intake<P: ProjectToolProvider>(provider: &P, fixtures: &ProjectToolFixtures) -> Probe {
    let event = provider.interpret(&fixtures.intake)?;
    let expected = Event::Intake {
        task: fixtures.task.clone(),
        by: fixtures.writer.clone(),
    };
    if event != Some(expected) {
        return broken(format!("the intake event was read as {event:?}"));
    }
    let ignored = provider.interpret(&fixtures.unrelated)?;
    ensure(ignored.is_none(), || {
        format!("an unrelated event was read as {ignored:?}")
    })
}

async fn intake_permission<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let cx = RunCx::factory();
    let writer = provider.permission(&cx, &fixtures.writer).await?;
    let stranger = provider.permission(&cx, &fixtures.stranger).await?;
    ensure(
        writer >= Permission::Write && stranger < Permission::Write,
        || format!("the writer has {writer:?} and the stranger has {stranger:?}"),
    )
}

async fn stage_marker<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let cx = RunCx::factory();
    let marker = StageMarker {
        stage: Stage::new("planner"),
        status: StageStatus::Running,
    };
    let before = visible(provider, &fixtures.task).await;
    let result = provider.set_stage(&cx, &fixtures.task, &marker).await;
    if let Some(why) = trace_of_refusal(
        provider,
        &fixtures.task,
        Capability::StageMarker,
        &before,
        &result,
    )
    .await
    {
        return broken(why);
    }
    result?;
    let task = provider.task(&cx, &fixtures.task).await?;
    if task.stage.as_ref() != Some(&marker) {
        return broken(format!("the task shows {:?}", task.stage));
    }
    let listed = provider.in_flight(&cx).await?;
    ensure(
        listed
            .iter()
            .any(|summary| summary.id == fixtures.task && summary.stage == marker),
        || "the task is missing from in_flight".to_owned(),
    )
}

async fn task_record<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let factory = RunCx::factory();
    let trusted = TaskRecord::new("conformance", fixtures.task.as_str(), "coder");
    let mut forged = TaskRecord::new("conformance", fixtures.task.as_str(), "forged");
    forged.attempt = 99;
    let outsider = RunCx::other("mallory");
    // An adapter may refuse the outsider's write, or keep it and ignore it.
    match provider
        .write_record(&outsider, &fixtures.task, &forged)
        .await
    {
        Ok(()) | Err(ProviderError::Refused { .. }) => {}
        Err(other) => return Err(other),
    }
    let alone = provider.record(&factory, &fixtures.task).await?;
    if alone.is_some() {
        return broken(format!("a record from an outsider was returned: {alone:?}"));
    }
    provider
        .write_record(&factory, &fixtures.task, &trusted)
        .await?;
    match provider
        .write_record(&outsider, &fixtures.task, &forged)
        .await
    {
        Ok(()) | Err(ProviderError::Refused { .. }) => {}
        Err(other) => return Err(other),
    }
    let mut read = provider.record(&factory, &fixtures.task).await?;
    // An adapter may add what it needs to tell its own records from others, and it may keep it.
    if let Some(record) = read.as_mut() {
        record.written_by_run.clone_from(&trusted.written_by_run);
    }
    ensure(read.as_ref() == Some(&trusted), || {
        format!("the record read back is {read:?}, not the factory's")
    })
}

async fn handoff<P: ProjectToolProvider>(provider: &P, fixtures: &ProjectToolFixtures) -> Probe {
    let cx = RunCx::factory();
    let first = Handoff {
        stage: Stage::new("planner"),
        attempt: 1,
        body: "plan is ready".to_owned(),
    };
    let second = Handoff {
        stage: Stage::new("coder"),
        attempt: 1,
        body: "change is open".to_owned(),
    };
    let before = visible(provider, &fixtures.task).await;
    let posted = provider.post_handoff(&cx, &fixtures.task, &first).await;
    if let Some(why) = trace_of_refusal(
        provider,
        &fixtures.task,
        Capability::Handoff,
        &before,
        &posted,
    )
    .await
    {
        return broken(why);
    }
    let one: HandoffRef = posted?;
    let two: HandoffRef = provider.post_handoff(&cx, &fixtures.task, &second).await?;
    if one == two {
        return broken("two handoffs share one reference");
    }
    let found = provider.handoffs(&cx, &fixtures.task).await?;
    let positions: Vec<Option<usize>> = [&first, &second]
        .iter()
        .map(|wanted| found.iter().position(|seen| seen == *wanted))
        .collect();
    ensure(
        matches!(positions.as_slice(), [Some(a), Some(b)] if a < b),
        || format!("handoffs found: {found:?}"),
    )
}

async fn comment_filter<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let cx = RunCx::factory();
    let comment = |author: &Actor| Comment {
        author: author.clone(),
        body: "/fact approve".to_owned(),
    };
    let writer = provider
        .comment_trust(&cx, &comment(&fixtures.writer))
        .await?;
    let stranger = provider
        .comment_trust(&cx, &comment(&fixtures.stranger))
        .await?;
    // Trust comes from permission. Where permission is not available, every comment is
    // untrusted: the filter fails closed.
    let permission_available = provider.require(Capability::IntakePermission).is_ok();
    let expected_writer = if permission_available {
        Trust::Trusted
    } else {
        Trust::Untrusted
    };
    ensure(
        writer == expected_writer && stranger == Trust::Untrusted,
        || format!("the writer is {writer:?} and the stranger is {stranger:?}"),
    )
}

async fn approval_signal<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let cx = RunCx::factory();
    let name = SIGNAL;
    if provider.signalled(&cx, &fixtures.task, name).await? {
        return broken("the signal was set before anyone gave it");
    }
    let before = visible(provider, &fixtures.task).await;
    let given = provider.signal(&cx, &fixtures.task, name).await;
    if let Some(why) = trace_of_refusal(
        provider,
        &fixtures.task,
        Capability::ApprovalSignal,
        &before,
        &given,
    )
    .await
    {
        return broken(why);
    }
    given?;
    provider.signal(&cx, &fixtures.task, name).await?;
    ensure(provider.signalled(&cx, &fixtures.task, name).await?, || {
        "the signal is not visible after it was given".to_owned()
    })
}

/// Runs the hook once. When the hook is refused, the task must look the same afterwards. When
/// it works, nothing is judged here; the check applies it again, which also shows that a
/// repeat is safe.
async fn hook_leaves_trace<P: ProjectToolProvider>(
    provider: &P,
    cx: &RunCx,
    fixtures: &ProjectToolFixtures,
    capability: Capability,
    action: &HookAction,
) -> Option<String> {
    let before = visible(provider, &fixtures.task).await;
    let result = provider.hook(cx, &fixtures.task, action).await;
    trace_of_refusal(provider, &fixtures.task, capability, &before, &result).await
}

async fn hook_labels<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let cx = RunCx::factory();
    let action = HookAction::AddLabels(vec!["fact:conformance".to_owned()]);
    if let Some(why) = hook_leaves_trace(provider, &cx, fixtures, Capability::Labels, &action).await
    {
        return broken(why);
    }
    provider.hook(&cx, &fixtures.task, &action).await?;
    provider.hook(&cx, &fixtures.task, &action).await?;
    let task = provider.task(&cx, &fixtures.task).await?;
    ensure(task.labels.contains("fact:conformance"), || {
        format!("labels on the task: {:?}", task.labels)
    })
}

async fn hook_status<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let cx = RunCx::factory();
    let action = HookAction::SetStatus("In review".to_owned());
    if let Some(why) =
        hook_leaves_trace(provider, &cx, fixtures, Capability::StatusSet, &action).await
    {
        return broken(why);
    }
    provider.hook(&cx, &fixtures.task, &action).await?;
    let task = provider.task(&cx, &fixtures.task).await?;
    ensure(task.status.as_deref() == Some("In review"), || {
        format!("status of the task: {:?}", task.status)
    })
}

async fn hook_assign<P: ProjectToolProvider>(
    provider: &P,
    fixtures: &ProjectToolFixtures,
) -> Probe {
    let cx = RunCx::factory();
    let action = HookAction::Assign(vec![fixtures.writer.clone()]);
    if let Some(why) = hook_leaves_trace(provider, &cx, fixtures, Capability::Assign, &action).await
    {
        return broken(why);
    }
    provider.hook(&cx, &fixtures.task, &action).await?;
    let task = provider.task(&cx, &fixtures.task).await?;
    ensure(task.assignees.contains(&fixtures.writer), || {
        format!("assignees of the task: {:?}", task.assignees)
    })
}

/// Run the repository suite.
pub fn repository<P: RepositoryProvider>(provider: &P, fixtures: &RepositoryFixtures) -> Report {
    run_suite(provider, async |recorder| {
        recorder.record(
            Capability::BranchCreate,
            "fact branches only, idempotent",
            branch_create(provider, fixtures).await,
        );
        recorder.record(
            Capability::PrOpen,
            "open on a new branch, idempotent per branch",
            pr_open(provider, fixtures).await,
        );
        recorder.record(
            Capability::PrRead,
            "read back an opened pull request",
            pr_read(provider, fixtures).await,
        );
        recorder.record(
            Capability::PrReview,
            "review is carried",
            pr_review(provider, fixtures).await,
        );
        recorder.record(
            Capability::ChecksRead,
            "checks are named",
            checks_read(provider, fixtures).await,
        );
        recorder.record(
            Capability::EventsPush,
            "opened, merged, reviewed",
            events_push(provider, fixtures),
        );
    })
}

async fn branch_create<P: RepositoryProvider>(
    provider: &P,
    fixtures: &RepositoryFixtures,
) -> Probe {
    let cx = RunCx::factory();
    provider
        .create_branch(&cx, "fact/conformance-branch", &fixtures.base)
        .await?;
    provider
        .create_branch(&cx, "fact/conformance-branch", &fixtures.base)
        .await?;
    match provider
        .create_branch(&cx, "feature/not-an-fact-branch", &fixtures.base)
        .await
    {
        Err(ProviderError::Refused { .. }) => held(),
        Ok(()) => broken("a branch outside `fact/` was created"),
        Err(other) => Err(other),
    }
}

async fn pr_open<P: RepositoryProvider>(provider: &P, fixtures: &RepositoryFixtures) -> Probe {
    let cx = RunCx::factory();
    let request = |branch: &str| NewPullRequest {
        branch: branch.to_owned(),
        base: fixtures.base.clone(),
        title: "conformance".to_owned(),
        body: String::new(),
        labels: Vec::new(),
        draft: true,
    };
    let opened = provider
        .open_pr(&cx, &request(&fixtures.fresh_branch))
        .await?;
    if opened == fixtures.pr {
        return broken("opening a pull request on a new branch returned another branch's");
    }
    if provider
        .open_pr(&cx, &request(&fixtures.fresh_branch))
        .await?
        != opened
    {
        return broken("a second pull request was opened for a branch that has one");
    }
    if provider.open_pr(&cx, &request(&fixtures.branch)).await? != fixtures.pr {
        return broken("a second pull request was opened for a branch that has one");
    }
    match provider.open_pr(&cx, &request("fact/never-created")).await {
        Err(ProviderError::NotFound { .. }) => held(),
        Ok(_) => broken("a pull request was opened for a branch that does not exist"),
        Err(other) => Err(other),
    }
}

async fn pr_read<P: RepositoryProvider>(provider: &P, fixtures: &RepositoryFixtures) -> Probe {
    let reference = fixtures.pr.clone();
    let found = provider.pr(&RunCx::factory(), &reference).await?;
    ensure(
        found.branch == fixtures.branch && found.state == PrState::Open,
        || format!("pull request read back as {found:?}"),
    )
}

async fn pr_review<P: RepositoryProvider>(provider: &P, fixtures: &RepositoryFixtures) -> Probe {
    let cx = RunCx::factory();
    let reference = fixtures.pr.clone();
    let review = Review {
        author: Actor::new("reviewer-bot"),
        verdict: Verdict::RequestChanges,
        body: "conformance".to_owned(),
    };
    let before = provider.pr(&cx, &reference).await.ok();
    let reviewed = provider.review(&cx, &reference, &review).await;
    if matches!(&reviewed, Err(error) if is_refusal(error, Capability::PrReview))
        && provider.pr(&cx, &reference).await.ok() != before
    {
        return broken("`pr.review` was refused, but the pull request changed");
    }
    reviewed?;
    if provider.require(Capability::PrRead).is_err() {
        return held();
    }
    let found = provider.pr(&cx, &reference).await?;
    // The code host says who reviewed: it is the identity of the credential, not the name that the
    // caller passes. The verdict and the text are the caller's.
    let carried = found
        .reviews
        .last()
        .is_some_and(|last| last.verdict == review.verdict && last.body == review.body);
    ensure(carried, || {
        format!("reviews on the pull request: {:?}", found.reviews)
    })
}

async fn checks_read<P: RepositoryProvider>(provider: &P, fixtures: &RepositoryFixtures) -> Probe {
    let reference = fixtures.pr.clone();
    let checks = provider.checks(&RunCx::factory(), &reference).await?;
    ensure(checks.iter().all(|check| !check.name.is_empty()), || {
        "a check has no name".to_owned()
    })
}

fn events_push<P: RepositoryProvider>(provider: &P, fixtures: &RepositoryFixtures) -> Probe {
    let branch = "fact/1-fix".to_owned();
    let expected = [
        (
            &fixtures.opened,
            Event::PrOpened {
                branch: branch.clone(),
            },
        ),
        (
            &fixtures.merged,
            Event::PrMerged {
                branch: branch.clone(),
            },
        ),
        (&fixtures.reviewed, Event::PrReviewed { branch }),
    ];
    for (raw, event) in expected {
        let read = provider.interpret(raw)?;
        if read.as_ref() != Some(&event) {
            return broken(format!("`{}` was read as {read:?}", raw.name));
        }
    }
    let ignored = provider.interpret(&fixtures.unrelated)?;
    ensure(ignored.is_none(), || {
        format!("an unrelated event was read as {ignored:?}")
    })
}

fn render_input(reconcile_every: Option<Duration>) -> RenderInput {
    let stage = |name: &str, secret: &str| StageJobs {
        stage: Stage::new(name),
        secrets: BTreeSet::from([secret.to_owned()]),
    };
    RenderInput {
        stages: vec![
            stage("planner", "FACT_PLANNER_KEY"),
            stage("coder", "FACT_CODER_KEY"),
        ],
        reconcile_every,
    }
}

/// Run the events suite.
pub fn events<P: EventProvider>(provider: &P, fixtures: &EventsFixtures) -> Report {
    run_suite(provider, async |recorder| {
        recorder.record(
            Capability::RunOnEvent,
            "one file per stage, three jobs each",
            run_on_event(provider, fixtures),
        );
        recorder.record(
            Capability::RunSchedule,
            "reconcile job on a schedule",
            run_schedule(provider),
        );
        recorder.record(
            Capability::SerializePerTask,
            "all stage jobs share one task group",
            serialize_per_task(provider),
        );
        recorder.record(
            Capability::ScopePerStage,
            "read-only agent job, own secrets",
            scope_per_stage(provider),
        );
    })
}

fn run_on_event<P: EventProvider>(provider: &P, fixtures: &EventsFixtures) -> Probe {
    let input = render_input(None);
    let files = provider.render(&input)?;
    if files.len() != input.stages.len() {
        return broken(format!(
            "{} files for {} agent files",
            files.len(),
            input.stages.len()
        ));
    }
    for file in &files {
        let roles: Vec<JobRole> = file.jobs.iter().map(|job| job.role).collect();
        if roles != [JobRole::Prepare, JobRole::Agent, JobRole::Finish] {
            return broken(format!("`{}` has jobs {roles:?}", file.path));
        }
    }
    if provider.render(&input)? != files {
        return broken("the same input rendered two different outputs");
    }
    let event = provider.current_event(&fixtures.env)?;
    ensure(event == fixtures.expected, || {
        format!("the job environment was read as {event:?}")
    })
}

fn run_schedule<P: EventProvider>(provider: &P) -> Probe {
    let files = provider.render(&render_input(Some(Duration::from_secs(300))))?;
    let reconcile_jobs = files
        .iter()
        .flat_map(|file| &file.jobs)
        .filter(|job| job.role == JobRole::Reconcile)
        .count();
    ensure(reconcile_jobs == 1, || {
        format!("{reconcile_jobs} reconcile jobs for one schedule")
    })
}

fn serialize_per_task<P: EventProvider>(provider: &P) -> Probe {
    let files = provider.render(&render_input(None))?;
    let mut groups = BTreeSet::new();
    for job in files
        .iter()
        .flat_map(|file| &file.jobs)
        .filter(|job| job.role != JobRole::Reconcile)
    {
        match &job.concurrency {
            Some(group) => {
                groups.insert(group.clone());
            }
            None => return broken(format!("job `{}` has no concurrency group", job.name)),
        }
    }
    ensure(groups.len() == 1, || {
        format!(
            "stage jobs use {} concurrency groups, not one for the task: {groups:?}",
            groups.len()
        )
    })
}

fn scope_per_stage<P: EventProvider>(provider: &P) -> Probe {
    let input = render_input(None);
    let files = provider.render(&input)?;
    for (file, stage) in files.iter().zip(&input.stages) {
        for job in &file.jobs {
            if job.role == JobRole::Agent && job.write_token {
                return broken(format!("agent job `{}` holds a write token", job.name));
            }
            let expected = if job.role == JobRole::Agent {
                &stage.secrets
            } else {
                &BTreeSet::new()
            };
            if &job.secrets != expected {
                return broken(format!(
                    "job `{}` has secrets {:?}, not exactly its own {expected:?}",
                    job.name, job.secrets
                ));
            }
        }
    }
    held()
}

/// Counts the runs that the provider side started for a dispatch key. It reads the provider
/// side apart from the handles that `dispatch` returns, so an adapter that starts two runs and
/// returns one handle is caught.
pub type RunsStarted<'a> = &'a dyn Fn(&str) -> usize;

/// Run the agents suite.
pub fn agents<P: AgentProvider>(
    provider: &P,
    fixtures: &AgentFixtures,
    started: RunsStarted<'_>,
) -> Report {
    run_suite(provider, async |recorder| {
        recorder.record(
            Capability::OutputsProposed,
            "no write access",
            outputs_proposed(provider, fixtures),
        );
        recorder.record(
            Capability::LimitsTimeout,
            "timeout is carried",
            limit_timeout(provider, fixtures),
        );
        recorder.record(
            Capability::LimitsMaxTurns,
            "max turns are carried",
            limit_max_turns(provider, fixtures),
        );
        recorder.record(
            Capability::LimitsBudget,
            "budget is carried",
            limit_budget(provider, fixtures),
        );
        recorder.record(
            Capability::Dispatch,
            "dispatch starts a run",
            dispatch(provider, started).await,
        );
        recorder.record(
            Capability::DispatchIdempotent,
            "same key, one run",
            dispatch_idempotent(provider, started).await,
        );
        recorder.record(
            Capability::Status,
            "status of known and unknown runs",
            status(provider, fixtures).await,
        );
        recorder.record(
            Capability::Followup,
            "followup reaches the run",
            followup(provider, fixtures).await,
        );
        recorder.record(
            Capability::Cancel,
            "cancel stops a run, twice is fine",
            cancel(provider, fixtures).await,
        );
    })
}

fn stage_with(limits: Limits) -> AgentStage {
    AgentStage {
        stage: Stage::new("coder"),
        prompt: "do the task".to_owned(),
        limits,
    }
}

fn outputs_proposed<P: AgentProvider>(provider: &P, fixtures: &AgentFixtures) -> Probe {
    let prepared = provider.prepare(&stage_with(Limits::default()), &fixtures.task)?;
    ensure(prepared.write_access == WriteAccess::ProposeOnly, || {
        "the prepared run holds a write token".to_owned()
    })
}

fn limit_timeout<P: AgentProvider>(provider: &P, fixtures: &AgentFixtures) -> Probe {
    let limits = Limits {
        timeout: Some(Duration::from_secs(600)),
        ..Limits::default()
    };
    let prepared = provider.prepare(&stage_with(limits), &fixtures.task)?;
    ensure(prepared.limits.timeout == limits.timeout, || {
        format!("timeout became {:?}", prepared.limits.timeout)
    })
}

fn limit_max_turns<P: AgentProvider>(provider: &P, fixtures: &AgentFixtures) -> Probe {
    let limits = Limits {
        max_turns: Some(12),
        ..Limits::default()
    };
    let prepared = provider.prepare(&stage_with(limits), &fixtures.task)?;
    ensure(prepared.limits.max_turns == limits.max_turns, || {
        format!("max turns became {:?}", prepared.limits.max_turns)
    })
}

fn limit_budget<P: AgentProvider>(provider: &P, fixtures: &AgentFixtures) -> Probe {
    let limits = Limits {
        budget_cents: Some(500),
        ..Limits::default()
    };
    let prepared = provider.prepare(&stage_with(limits), &fixtures.task)?;
    ensure(prepared.limits.budget_cents == limits.budget_cents, || {
        format!("budget became {:?}", prepared.limits.budget_cents)
    })
}

fn plain_dispatch(key: &str) -> Dispatch {
    Dispatch {
        key: key.to_owned(),
        prompt: "do the task".to_owned(),
        branch: "fact/conformance".to_owned(),
        limits: Limits::default(),
        write_access: WriteAccess::ProposeOnly,
    }
}

async fn dispatch<P: AgentProvider>(provider: &P, started: RunsStarted<'_>) -> Probe {
    let key = "conformance:dispatch";
    let result = provider
        .dispatch(&RunCx::factory(), &plain_dispatch(key))
        .await;
    if matches!(&result, Err(error) if is_refusal(error, Capability::Dispatch)) && started(key) != 0
    {
        return broken("`dispatch` was refused, but a run started");
    }
    result?;
    held()
}

async fn dispatch_idempotent<P: AgentProvider>(provider: &P, started: RunsStarted<'_>) -> Probe {
    let cx = RunCx::factory();
    let key = "conformance:idempotent";
    let request = plain_dispatch(key);
    let first = provider.dispatch(&cx, &request).await?;
    let second = provider.dispatch(&cx, &request).await;
    let count = started(key);
    if matches!(&second, Err(error) if is_refusal(error, Capability::DispatchIdempotent)) {
        return if count == 1 {
            second.map(|_| Finding::Held)
        } else {
            broken(format!(
                "a refused repeat dispatch left {count} runs for one key"
            ))
        };
    }
    let second = second?;
    if first != second {
        return broken("dispatching the same key twice returned two runs");
    }
    ensure(count == 1, || {
        format!("dispatching the same key twice started {count} runs, not one")
    })
}

async fn status<P: AgentProvider>(provider: &P, fixtures: &AgentFixtures) -> Probe {
    let cx = RunCx::factory();
    match provider.status(&cx, &RunRef::new("no-such-run")).await {
        Err(ProviderError::NotFound { .. }) => {}
        Ok(found) => return broken(format!("an unknown run has status {found:?}")),
        Err(other) => return Err(other),
    }
    let found = provider.status(&cx, &fixtures.run).await?;
    ensure(
        matches!(found, RunStatus::Active | RunStatus::Finished),
        || format!("a run in progress has status {found:?}"),
    )
}

async fn followup<P: AgentProvider>(provider: &P, fixtures: &AgentFixtures) -> Probe {
    let cx = RunCx::factory();
    let continued = provider
        .followup(&cx, &fixtures.run, "also add a test")
        .await?;
    let found = provider.status(&cx, &continued).await?;
    ensure(found == RunStatus::Active, || {
        format!("a run that got a followup has status {found:?}")
    })
}

async fn cancel<P: AgentProvider>(provider: &P, fixtures: &AgentFixtures) -> Probe {
    let cx = RunCx::factory();
    provider.cancel(&cx, &fixtures.run).await?;
    provider.cancel(&cx, &fixtures.run).await?;
    let found = provider.status(&cx, &fixtures.run).await?;
    ensure(found == RunStatus::Cancelled, || {
        format!("a cancelled run has status {found:?}")
    })
}
