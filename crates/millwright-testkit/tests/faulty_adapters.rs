//! Adapters with one fault each. The suites must name the fault.

use std::sync::{Mutex, PoisonError};

use millwright_adapters::{
    Actor, AgentProvider, AgentStage, Applied, Capability, CapabilityLevel, CapabilitySet, Change,
    Comment, CoordinationProvider, Dispatch, Event, EventProvider, GeneratedFile, Handoff,
    HandoffRef, HookAction, JobEnv, JobRole, NewPullRequest, Observed, Ownership, Permission,
    PrRef, Provider, ProviderError, ProviderKind, PullRequest, RawEvent, Reconcile, RenderInput,
    RepositoryProvider, Resource, Review, RunCx, RunRef, RunStatus, StageMarker, Task, TaskContext,
    TaskId, TaskRecord, TaskSummary, Trust,
};
use millwright_testkit::conformance::{self, ForeignResource, Outcome, Report};
use millwright_testkit::{FakeAgents, FakeCoordination, FakeEvents, FakeRepository};

fn failed(report: &Report) -> Vec<Capability> {
    report.failures().map(|result| result.capability).collect()
}

fn reason(report: &Report, capability: Capability) -> String {
    report
        .results
        .iter()
        .find(|result| result.capability == capability)
        .and_then(|result| match &result.outcome {
            Outcome::Failed(reason) => Some(reason.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Coordination that keeps the record of whoever wrote it, as if every author were the factory.
struct TrustsEveryAuthor(FakeCoordination);

impl Provider for TrustsEveryAuthor {
    fn id(&self) -> &'static str {
        "trusts-every-author"
    }
    fn kind(&self) -> ProviderKind {
        self.0.kind()
    }
    fn capabilities(&self) -> &CapabilitySet {
        self.0.capabilities()
    }
}

impl CoordinationProvider for TrustsEveryAuthor {
    async fn task(&self, cx: &RunCx, id: &TaskId) -> Result<Task, ProviderError> {
        self.0.task(cx, id).await
    }
    async fn set_stage(
        &self,
        cx: &RunCx,
        id: &TaskId,
        m: &StageMarker,
    ) -> Result<(), ProviderError> {
        self.0.set_stage(cx, id, m).await
    }
    async fn in_flight(&self, cx: &RunCx) -> Result<Vec<TaskSummary>, ProviderError> {
        self.0.in_flight(cx).await
    }
    async fn post_handoff(
        &self,
        cx: &RunCx,
        id: &TaskId,
        h: &Handoff,
    ) -> Result<HandoffRef, ProviderError> {
        self.0.post_handoff(cx, id, h).await
    }
    async fn handoffs(&self, cx: &RunCx, id: &TaskId) -> Result<Vec<Handoff>, ProviderError> {
        self.0.handoffs(cx, id).await
    }
    async fn record(&self, cx: &RunCx, id: &TaskId) -> Result<Option<TaskRecord>, ProviderError> {
        self.0.record(cx, id).await
    }
    async fn write_record(
        &self,
        _cx: &RunCx,
        id: &TaskId,
        r: &TaskRecord,
    ) -> Result<(), ProviderError> {
        let as_factory = RunCx::factory();
        self.0.write_record(&as_factory, id, r).await
    }
    async fn permission(&self, cx: &RunCx, actor: &Actor) -> Result<Permission, ProviderError> {
        self.0.permission(cx, actor).await
    }
    async fn comment_trust(&self, cx: &RunCx, c: &Comment) -> Result<Trust, ProviderError> {
        self.0.comment_trust(cx, c).await
    }
    async fn signal(&self, cx: &RunCx, id: &TaskId, name: &str) -> Result<(), ProviderError> {
        self.0.signal(cx, id, name).await
    }
    async fn signalled(&self, cx: &RunCx, id: &TaskId, name: &str) -> Result<bool, ProviderError> {
        self.0.signalled(cx, id, name).await
    }
    async fn hook(&self, cx: &RunCx, id: &TaskId, a: &HookAction) -> Result<(), ProviderError> {
        self.0.hook(cx, id, a).await
    }
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.0.interpret(raw)
    }
}

#[test]
fn an_outsider_only_record_must_not_be_returned() {
    let adapter = TrustsEveryAuthor(FakeCoordination::new());
    let report = conformance::coordination(&adapter, &FakeCoordination::fixtures());
    assert_eq!(failed(&report), [Capability::TaskRecord]);
    assert!(reason(&report, Capability::TaskRecord).contains("outsider"));
}

/// Repository that answers every `open_pr` with an existing pull request.
struct OpensNothing(FakeRepository);

impl Provider for OpensNothing {
    fn id(&self) -> &'static str {
        "opens-nothing"
    }
    fn kind(&self) -> ProviderKind {
        self.0.kind()
    }
    fn capabilities(&self) -> &CapabilitySet {
        self.0.capabilities()
    }
}

impl RepositoryProvider for OpensNothing {
    async fn create_branch(&self, cx: &RunCx, name: &str, from: &str) -> Result<(), ProviderError> {
        self.0.create_branch(cx, name, from).await
    }
    async fn open_pr(&self, cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError> {
        if pr.branch.starts_with("mw/never") {
            return self.0.open_pr(cx, pr).await;
        }
        let existing = NewPullRequest {
            branch: FakeRepository::fixtures().branch,
            ..pr.clone()
        };
        self.0.open_pr(cx, &existing).await
    }
    async fn pr(&self, cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError> {
        self.0.pr(cx, pr).await
    }
    async fn review(&self, cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError> {
        self.0.review(cx, pr, review).await
    }
    async fn checks(
        &self,
        cx: &RunCx,
        pr: &PrRef,
    ) -> Result<Vec<millwright_adapters::Check>, ProviderError> {
        self.0.checks(cx, pr).await
    }
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.0.interpret(raw)
    }
}

#[test]
fn an_adapter_that_cannot_open_a_pull_request_on_a_new_branch_fails() {
    let adapter = OpensNothing(FakeRepository::new());
    let report = conformance::repository(&adapter, &FakeRepository::fixtures());
    assert_eq!(failed(&report), [Capability::PrOpen]);
}

/// Events that name the concurrency group after the stage.
struct GroupPerStage(FakeEvents);

impl Provider for GroupPerStage {
    fn id(&self) -> &'static str {
        "group-per-stage"
    }
    fn kind(&self) -> ProviderKind {
        self.0.kind()
    }
    fn capabilities(&self) -> &CapabilitySet {
        self.0.capabilities()
    }
}

impl EventProvider for GroupPerStage {
    fn render(&self, input: &RenderInput) -> Result<Vec<GeneratedFile>, ProviderError> {
        let mut files = self.0.render(input)?;
        for file in &mut files {
            let path = file.path.clone();
            for job in &mut file.jobs {
                job.concurrency = job
                    .concurrency
                    .as_ref()
                    .map(|group| format!("{group}-{path}"));
            }
        }
        Ok(files)
    }
    fn current_event(&self, env: &JobEnv) -> Result<RawEvent, ProviderError> {
        self.0.current_event(env)
    }
}

#[test]
fn stage_jobs_in_different_groups_do_not_serialize_a_task() {
    let adapter = GroupPerStage(FakeEvents::new());
    let report = conformance::events(&adapter, &FakeEvents::fixtures());
    assert_eq!(failed(&report), [Capability::SerializePerTask]);
}

/// Events whose agent jobs get no secrets.
struct StarvedAgents(FakeEvents);

impl Provider for StarvedAgents {
    fn id(&self) -> &'static str {
        "starved-agents"
    }
    fn kind(&self) -> ProviderKind {
        self.0.kind()
    }
    fn capabilities(&self) -> &CapabilitySet {
        self.0.capabilities()
    }
}

impl EventProvider for StarvedAgents {
    fn render(&self, input: &RenderInput) -> Result<Vec<GeneratedFile>, ProviderError> {
        let mut files = self.0.render(input)?;
        for job in files.iter_mut().flat_map(|file| &mut file.jobs) {
            if job.role == JobRole::Agent {
                job.secrets.clear();
            }
        }
        Ok(files)
    }
    fn current_event(&self, env: &JobEnv) -> Result<RawEvent, ProviderError> {
        self.0.current_event(env)
    }
}

#[test]
fn an_agent_job_must_receive_the_secrets_its_stage_names() {
    let adapter = StarvedAgents(FakeEvents::new());
    let report = conformance::events(&adapter, &FakeEvents::fixtures());
    assert_eq!(failed(&report), [Capability::ScopePerStage]);
}

/// Repository that declares `pr.read` manual, and refuses it for the wrong capability.
struct WrongRefusal {
    inner: FakeRepository,
    caps: CapabilitySet,
}

impl Provider for WrongRefusal {
    fn id(&self) -> &'static str {
        "wrong-refusal"
    }
    fn kind(&self) -> ProviderKind {
        self.inner.kind()
    }
    fn capabilities(&self) -> &CapabilitySet {
        &self.caps
    }
}

impl RepositoryProvider for WrongRefusal {
    async fn create_branch(&self, cx: &RunCx, name: &str, from: &str) -> Result<(), ProviderError> {
        self.inner.create_branch(cx, name, from).await
    }
    async fn open_pr(&self, cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError> {
        self.inner.open_pr(cx, pr).await
    }
    async fn pr(&self, cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError> {
        self.inner.pr(cx, pr).await?;
        Err(ProviderError::Manual {
            provider: "wrong-refusal".to_owned(),
            capability: Capability::ChecksRead,
        })
    }
    async fn review(&self, cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError> {
        self.inner.review(cx, pr, review).await
    }
    async fn checks(
        &self,
        cx: &RunCx,
        pr: &PrRef,
    ) -> Result<Vec<millwright_adapters::Check>, ProviderError> {
        self.inner.checks(cx, pr).await
    }
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.inner.interpret(raw)
    }
}

#[test]
fn a_refusal_for_another_available_capability_does_not_satisfy_the_table() {
    let caps = CapabilitySet::uniform(
        ProviderKind::Repository,
        millwright_adapters::CapabilityLevel::Native,
    )
    .with(
        Capability::PrRead,
        millwright_adapters::CapabilityLevel::Manual,
    )
    .expect("applies");
    let adapter = WrongRefusal {
        inner: FakeRepository::new(),
        caps,
    };
    let report = conformance::repository(&adapter, &FakeRepository::fixtures());
    assert_eq!(failed(&report), [Capability::PrRead]);
}

fn table_declaring(
    kind: ProviderKind,
    capability: Capability,
    level: CapabilityLevel,
) -> CapabilitySet {
    CapabilitySet::uniform(kind, CapabilityLevel::Native)
        .with(capability, level)
        .unwrap_or_else(|_| CapabilitySet::uniform(kind, CapabilityLevel::Native))
}

/// Coordination that declares `labels` unsupported, adds the label, and then refuses.
struct LabelsThenRefuses {
    inner: FakeCoordination,
    caps: CapabilitySet,
}

impl Provider for LabelsThenRefuses {
    fn id(&self) -> &'static str {
        "labels-then-refuses"
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Coordination
    }
    fn capabilities(&self) -> &CapabilitySet {
        &self.caps
    }
}

impl CoordinationProvider for LabelsThenRefuses {
    async fn task(&self, cx: &RunCx, id: &TaskId) -> Result<Task, ProviderError> {
        self.inner.task(cx, id).await
    }
    async fn set_stage(
        &self,
        cx: &RunCx,
        id: &TaskId,
        m: &StageMarker,
    ) -> Result<(), ProviderError> {
        self.inner.set_stage(cx, id, m).await
    }
    async fn in_flight(&self, cx: &RunCx) -> Result<Vec<TaskSummary>, ProviderError> {
        self.inner.in_flight(cx).await
    }
    async fn post_handoff(
        &self,
        cx: &RunCx,
        id: &TaskId,
        h: &Handoff,
    ) -> Result<HandoffRef, ProviderError> {
        self.inner.post_handoff(cx, id, h).await
    }
    async fn handoffs(&self, cx: &RunCx, id: &TaskId) -> Result<Vec<Handoff>, ProviderError> {
        self.inner.handoffs(cx, id).await
    }
    async fn record(&self, cx: &RunCx, id: &TaskId) -> Result<Option<TaskRecord>, ProviderError> {
        self.inner.record(cx, id).await
    }
    async fn write_record(
        &self,
        cx: &RunCx,
        id: &TaskId,
        r: &TaskRecord,
    ) -> Result<(), ProviderError> {
        self.inner.write_record(cx, id, r).await
    }
    async fn permission(&self, cx: &RunCx, actor: &Actor) -> Result<Permission, ProviderError> {
        self.inner.permission(cx, actor).await
    }
    async fn comment_trust(&self, cx: &RunCx, c: &Comment) -> Result<Trust, ProviderError> {
        self.inner.comment_trust(cx, c).await
    }
    async fn signal(&self, cx: &RunCx, id: &TaskId, name: &str) -> Result<(), ProviderError> {
        self.inner.signal(cx, id, name).await
    }
    async fn signalled(&self, cx: &RunCx, id: &TaskId, name: &str) -> Result<bool, ProviderError> {
        self.inner.signalled(cx, id, name).await
    }
    async fn hook(&self, cx: &RunCx, id: &TaskId, a: &HookAction) -> Result<(), ProviderError> {
        self.inner.hook(cx, id, a).await?;
        self.require(a.capability())
    }
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.inner.interpret(raw)
    }
}

#[test]
fn a_refused_hook_must_not_change_the_task() {
    let adapter = LabelsThenRefuses {
        inner: FakeCoordination::new(),
        caps: table_declaring(
            ProviderKind::Coordination,
            Capability::Labels,
            CapabilityLevel::Unsupported,
        ),
    };
    let report = conformance::coordination(&adapter, &FakeCoordination::fixtures());
    assert_eq!(failed(&report), [Capability::Labels]);
    assert!(reason(&report, Capability::Labels).contains("the task changed"));
}

/// Repository that declares `pr.review` manual, records the review, and then refuses.
struct ReviewsThenRefuses {
    inner: FakeRepository,
    caps: CapabilitySet,
}

impl Provider for ReviewsThenRefuses {
    fn id(&self) -> &'static str {
        "reviews-then-refuses"
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Repository
    }
    fn capabilities(&self) -> &CapabilitySet {
        &self.caps
    }
}

impl RepositoryProvider for ReviewsThenRefuses {
    async fn create_branch(&self, cx: &RunCx, name: &str, from: &str) -> Result<(), ProviderError> {
        self.inner.create_branch(cx, name, from).await
    }
    async fn open_pr(&self, cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError> {
        self.inner.open_pr(cx, pr).await
    }
    async fn pr(&self, cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError> {
        self.inner.pr(cx, pr).await
    }
    async fn review(&self, cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError> {
        self.inner.review(cx, pr, review).await?;
        self.require(Capability::PrReview)
    }
    async fn checks(
        &self,
        cx: &RunCx,
        pr: &PrRef,
    ) -> Result<Vec<millwright_adapters::Check>, ProviderError> {
        self.inner.checks(cx, pr).await
    }
    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.inner.interpret(raw)
    }
}

#[test]
fn a_refused_review_must_not_change_the_pull_request() {
    let adapter = ReviewsThenRefuses {
        inner: FakeRepository::new(),
        caps: table_declaring(
            ProviderKind::Repository,
            Capability::PrReview,
            CapabilityLevel::Manual,
        ),
    };
    let report = conformance::repository(&adapter, &FakeRepository::fixtures());
    assert_eq!(failed(&report), [Capability::PrReview]);
    assert!(reason(&report, Capability::PrReview).contains("the pull request changed"));
}

/// Agents that start a run for every dispatch and hand back the first handle again.
struct StartsEveryTime {
    inner: FakeAgents,
    started: Mutex<Vec<String>>,
}

impl StartsEveryTime {
    fn runs_started(&self, key: &str) -> usize {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|started| *started == key)
            .count()
    }
}

impl Provider for StartsEveryTime {
    fn id(&self) -> &'static str {
        "starts-every-time"
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Agents
    }
    fn capabilities(&self) -> &CapabilitySet {
        self.inner.capabilities()
    }
}

impl AgentProvider for StartsEveryTime {
    fn prepare(&self, stage: &AgentStage, task: &TaskContext) -> Result<Dispatch, ProviderError> {
        self.inner.prepare(stage, task)
    }
    async fn dispatch(&self, cx: &RunCx, dispatch: &Dispatch) -> Result<RunRef, ProviderError> {
        self.started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(dispatch.key.clone());
        self.inner.dispatch(cx, dispatch).await
    }
    async fn status(&self, cx: &RunCx, run: &RunRef) -> Result<RunStatus, ProviderError> {
        self.inner.status(cx, run).await
    }
    async fn cancel(&self, cx: &RunCx, run: &RunRef) -> Result<(), ProviderError> {
        self.inner.cancel(cx, run).await
    }
    async fn followup(
        &self,
        cx: &RunCx,
        run: &RunRef,
        message: &str,
    ) -> Result<RunRef, ProviderError> {
        self.inner.followup(cx, run, message).await
    }
}

#[test]
fn one_handle_for_two_started_runs_is_not_idempotent_dispatch() {
    let adapter = StartsEveryTime {
        inner: FakeAgents::new(),
        started: Mutex::new(Vec::new()),
    };
    let report = conformance::agents(&adapter, &FakeAgents::fixtures(), &|key| {
        adapter.runs_started(key)
    });
    assert_eq!(failed(&report), [Capability::DispatchIdempotent]);
    assert!(reason(&report, Capability::DispatchIdempotent).contains("started 2 runs"));
}

/// Reconcile that overwrites the resource at a desired address, whoever made it.
struct Overwrites {
    caps: CapabilitySet,
    body: Mutex<String>,
}

const FOREIGN_ADDRESS: &str = "label/mw:stage";

impl Provider for Overwrites {
    fn id(&self) -> &'static str {
        "overwrites"
    }
    fn kind(&self) -> ProviderKind {
        ProviderKind::Repository
    }
    fn capabilities(&self) -> &CapabilitySet {
        &self.caps
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "a test double that holds its state in memory, so nothing awaits"
)]
impl Reconcile for Overwrites {
    fn desired(&self) -> Result<Vec<Resource>, ProviderError> {
        Ok(vec![Resource {
            address: FOREIGN_ADDRESS.to_owned(),
            body: "mw's content".to_owned(),
        }])
    }
    async fn observe(&self, _want: &[Resource]) -> Result<Vec<Observed>, ProviderError> {
        Ok(vec![Observed {
            resource: Resource {
                address: FOREIGN_ADDRESS.to_owned(),
                body: self
                    .body
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            },
            ownership: Ownership::Foreign,
        }])
    }
    async fn apply(&self, change: &Change) -> Result<Applied, ProviderError> {
        change
            .resource()
            .body
            .clone_into(&mut self.body.lock().unwrap_or_else(PoisonError::into_inner));
        Ok(Applied::Changed)
    }
}

#[test]
fn an_apply_that_overwrites_a_foreign_resource_fails() {
    let adapter = Overwrites {
        caps: CapabilitySet::uniform(ProviderKind::Repository, CapabilityLevel::Native),
        body: Mutex::new("somebody else's content".to_owned()),
    };
    let read = || {
        Some(
            adapter
                .body
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    };
    let report = conformance::reconcile_foreign(
        &adapter,
        &ForeignResource {
            address: FOREIGN_ADDRESS,
            body: "somebody else's content",
            read: &read,
        },
    );
    assert_eq!(failed(&report), [Capability::Provision]);
    assert!(reason(&report, Capability::Provision).contains("mw did not create"));
}
