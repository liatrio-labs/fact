//! Adapters with one fault each. The suites must name the fault.

use millwright_adapters::{
    Actor, Capability, CapabilitySet, Comment, CoordinationProvider, Event, EventProvider,
    GeneratedFile, Handoff, HandoffRef, HookAction, JobEnv, JobRole, NewPullRequest, Permission,
    PrRef, Provider, ProviderError, ProviderKind, PullRequest, RawEvent, RenderInput,
    RepositoryProvider, Review, RunCx, StageMarker, Task, TaskId, TaskRecord, TaskSummary, Trust,
};
use millwright_testkit::conformance::{self, Outcome, Report};
use millwright_testkit::{FakeCoordination, FakeEvents, FakeRepository};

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
