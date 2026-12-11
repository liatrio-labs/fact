//! In-memory fakes for each provider kind (`docs/specs/0004-providers.md`).
//!
//! A fake keeps real state, so idempotency and state-machine tests run against it. Each fake
//! honors its declared capability table: a call that needs a capability the table does not
//! provide returns the refusal the table promises. The conformance suites in
//! [`crate::conformance`] check that promise.

#![expect(
    clippy::unused_async_trait_impl,
    reason = "the fakes implement async traits and have nothing to await"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use fact_adapters::{
    Actor, AgentProvider, AgentStage, Applied, Capability, CapabilityLevel, CapabilitySet, Change,
    Check, CheckState, Comment, Dispatch, Event, EventProvider, GeneratedFile, Handoff, HandoffRef,
    HookAction, JobEnv, JobPlan, JobRole, NewPullRequest, Observed, Ownership, Permission, PrRef,
    PrState, ProjectToolProvider, Provider, ProviderError, ProviderKind, PullRequest, RawEvent,
    Reconcile, RenderInput, RepositoryProvider, Resource, Review, RunCx, RunRef, RunStatus, Stage,
    StageMarker, Task, TaskContext, TaskId, TaskRecord, TaskSummary, Trust, WriteAccess,
};
use fact_run::limits::enforce_adapter_limits;

use crate::conformance::{AgentFixtures, EventsFixtures, ProjectToolFixtures, RepositoryFixtures};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_found(what: impl Into<String>) -> ProviderError {
    ProviderError::NotFound { what: what.into() }
}

fn raw(name: &str, fields: &[(&str, &str)]) -> RawEvent {
    RawEvent {
        name: name.to_owned(),
        fields: fields
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect(),
    }
}

/// The provider-side resources of a fake, for the [`Reconcile`] suite.
#[derive(Debug)]
struct ResourceStore {
    desired: Vec<Resource>,
    actual: Mutex<BTreeMap<String, (String, Ownership)>>,
}

impl ResourceStore {
    fn new(addresses: &[&str]) -> Self {
        Self {
            desired: addresses
                .iter()
                .map(|address| Resource {
                    address: (*address).to_owned(),
                    body: format!("desired content of {address}"),
                })
                .collect(),
            actual: Mutex::new(BTreeMap::new()),
        }
    }

    fn body(&self, address: &str) -> Option<String> {
        locked(&self.actual)
            .get(address)
            .map(|(body, _)| body.clone())
    }

    fn seed_foreign(&self, address: &str, body: &str) {
        locked(&self.actual).insert(address.to_owned(), (body.to_owned(), Ownership::Foreign));
    }

    fn observe(&self, want: &[Resource]) -> Vec<Observed> {
        let actual = locked(&self.actual);
        want.iter()
            .filter_map(|wanted| {
                actual
                    .get(&wanted.address)
                    .map(|(body, ownership)| Observed {
                        resource: Resource {
                            address: wanted.address.clone(),
                            body: body.clone(),
                        },
                        ownership: *ownership,
                    })
            })
            .collect()
    }

    fn apply(&self, change: &Change) -> Result<Applied, ProviderError> {
        let resource = change.resource();
        let mut actual = locked(&self.actual);
        match actual.get(&resource.address) {
            Some((_, Ownership::Foreign)) => Err(ProviderError::Refused {
                reason: format!("`{}` was not created by fact", resource.address),
            }),
            Some((body, Ownership::Mine)) if *body == resource.body => Ok(Applied::Unchanged),
            _ => {
                actual.insert(
                    resource.address.clone(),
                    (resource.body.clone(), Ownership::Mine),
                );
                Ok(Applied::Changed)
            }
        }
    }
}

macro_rules! provider_impl {
    ($fake:ident, $kind:expr, $id:expr) => {
        impl $fake {
            /// A fake that declares every capability `native`.
            #[must_use]
            pub fn new() -> Self {
                Self::with_capabilities(CapabilitySet::uniform($kind, CapabilityLevel::Native))
            }

            /// Put a resource at `address` that fact did not create.
            #[must_use]
            pub fn with_foreign_resource(self, address: &str, body: &str) -> Self {
                self.resources.seed_foreign(address, body);
                self
            }

            /// The content that the provider side holds at `address`, if any. The [`Reconcile`]
            /// suite uses it as its own witness, apart from `observe`.
            #[must_use]
            pub fn resource_body(&self, address: &str) -> Option<String> {
                self.resources.body(address)
            }

            /// A fake that declares `level` for one capability and `native` for the rest.
            #[must_use]
            pub fn declaring(capability: Capability, level: CapabilityLevel) -> Self {
                let table = CapabilitySet::uniform($kind, CapabilityLevel::Native)
                    .with(capability, level)
                    .unwrap_or_else(|_| CapabilitySet::uniform($kind, CapabilityLevel::Native));
                Self::with_capabilities(table)
            }
        }

        impl Default for $fake {
            fn default() -> Self {
                Self::new()
            }
        }

        impl Provider for $fake {
            fn id(&self) -> &str {
                $id
            }

            fn kind(&self) -> ProviderKind {
                $kind
            }

            fn capabilities(&self) -> &CapabilitySet {
                &self.caps
            }
        }

        impl Reconcile for $fake {
            fn desired(&self) -> Result<Vec<Resource>, ProviderError> {
                Ok(self.resources.desired.clone())
            }

            async fn observe(&self, want: &[Resource]) -> Result<Vec<Observed>, ProviderError> {
                self.require(Capability::DriftRead)?;
                Ok(self.resources.observe(want))
            }

            async fn apply(&self, change: &Change) -> Result<Applied, ProviderError> {
                self.require(Capability::Provision)?;
                self.resources.apply(change)
            }
        }
    };
}

#[derive(Debug)]
struct TaskData {
    task: Task,
    handoffs: Vec<Handoff>,
    records: Vec<(fact_adapters::Identity, TaskRecord)>,
    signals: BTreeSet<String>,
}

/// A fake for the `project-tool` kind: a project tool with one task, `T-1`.
#[derive(Debug)]
pub struct FakeProjectTool {
    caps: CapabilitySet,
    resources: ResourceStore,
    tasks: Mutex<BTreeMap<TaskId, TaskData>>,
}

provider_impl!(
    FakeProjectTool,
    ProviderKind::ProjectTool,
    "fake-project tool"
);

impl FakeProjectTool {
    /// A fake that declares the capabilities in `caps`.
    #[must_use]
    pub fn with_capabilities(caps: CapabilitySet) -> Self {
        let id = TaskId::new("T-1");
        let task = Task {
            id: id.clone(),
            title: "first task".to_owned(),
            stage: None,
            labels: BTreeSet::new(),
            status: None,
            assignees: BTreeSet::new(),
        };
        let data = TaskData {
            task,
            handoffs: Vec::new(),
            records: Vec::new(),
            signals: BTreeSet::new(),
        };
        Self {
            caps,
            resources: ResourceStore::new(&["label/fact:running", "label/fact:waiting"]),
            tasks: Mutex::new(BTreeMap::from([(id, data)])),
        }
    }

    /// The facts the project tool suite needs about this fake.
    #[must_use]
    pub fn fixtures() -> ProjectToolFixtures {
        ProjectToolFixtures {
            task: TaskId::new("T-1"),
            writer: Actor::new("alice"),
            stranger: Actor::new("mallory"),
            intake: raw("fake.task.intake", &[("task", "T-1"), ("actor", "alice")]),
            unrelated: raw("fake.ping", &[]),
        }
    }

    fn with_task<T>(
        &self,
        id: &TaskId,
        action: impl FnOnce(&mut TaskData) -> T,
    ) -> Result<T, ProviderError> {
        let mut tasks = locked(&self.tasks);
        let data = tasks
            .get_mut(id)
            .ok_or_else(|| not_found(format!("task {}", id.as_str())))?;
        Ok(action(data))
    }
}

impl ProjectToolProvider for FakeProjectTool {
    async fn task(&self, _cx: &RunCx, id: &TaskId) -> Result<Task, ProviderError> {
        self.with_task(id, |data| data.task.clone())
    }

    async fn set_stage(
        &self,
        _cx: &RunCx,
        id: &TaskId,
        marker: &StageMarker,
    ) -> Result<(), ProviderError> {
        self.require(Capability::StageMarker)?;
        self.with_task(id, |data| data.task.stage = Some(marker.clone()))
    }

    async fn in_flight(&self, _cx: &RunCx) -> Result<Vec<TaskSummary>, ProviderError> {
        self.require(Capability::StageMarker)?;
        Ok(locked(&self.tasks)
            .values()
            .filter_map(|data| {
                data.task.stage.clone().map(|stage| TaskSummary {
                    id: data.task.id.clone(),
                    stage,
                })
            })
            .collect())
    }

    async fn post_handoff(
        &self,
        _cx: &RunCx,
        id: &TaskId,
        handoff: &Handoff,
    ) -> Result<HandoffRef, ProviderError> {
        self.require(Capability::Handoff)?;
        self.with_task(id, |data| {
            data.handoffs.push(handoff.clone());
            HandoffRef::new(format!(
                "{}/handoff-{}",
                data.task.id.as_str(),
                data.handoffs.len()
            ))
        })
    }

    async fn handoffs(&self, _cx: &RunCx, id: &TaskId) -> Result<Vec<Handoff>, ProviderError> {
        self.require(Capability::Handoff)?;
        self.with_task(id, |data| data.handoffs.clone())
    }

    async fn record(&self, _cx: &RunCx, id: &TaskId) -> Result<Option<TaskRecord>, ProviderError> {
        self.require(Capability::TaskRecord)?;
        self.with_task(id, |data| {
            data.records
                .iter()
                .rev()
                .find(|(author, _)| *author == fact_adapters::Identity::Factory)
                .map(|(_, record)| record.clone())
        })
    }

    async fn write_record(
        &self,
        cx: &RunCx,
        id: &TaskId,
        record: &TaskRecord,
    ) -> Result<(), ProviderError> {
        self.require(Capability::TaskRecord)?;
        self.with_task(id, |data| {
            data.records.push((cx.identity.clone(), record.clone()));
        })
    }

    async fn permission(&self, _cx: &RunCx, actor: &Actor) -> Result<Permission, ProviderError> {
        self.require(Capability::IntakePermission)?;
        Ok(if *actor == Self::fixtures().writer {
            Permission::Write
        } else {
            Permission::None
        })
    }

    async fn comment_trust(&self, cx: &RunCx, comment: &Comment) -> Result<Trust, ProviderError> {
        self.require(Capability::CommentFilter)?;
        let permission = self.permission(cx, &comment.author).await;
        Ok(match permission {
            Ok(permission) if permission >= Permission::Write => Trust::Trusted,
            _ => Trust::Untrusted,
        })
    }

    async fn signal(&self, _cx: &RunCx, id: &TaskId, name: &str) -> Result<(), ProviderError> {
        self.require(Capability::ApprovalSignal)?;
        self.with_task(id, |data| {
            data.signals.insert(name.to_owned());
        })
    }

    async fn signalled(&self, _cx: &RunCx, id: &TaskId, name: &str) -> Result<bool, ProviderError> {
        self.require(Capability::ApprovalSignal)?;
        self.with_task(id, |data| data.signals.contains(name))
    }

    async fn hook(
        &self,
        _cx: &RunCx,
        id: &TaskId,
        action: &HookAction,
    ) -> Result<(), ProviderError> {
        self.require(action.capability())?;
        self.with_task(id, |data| match action {
            HookAction::AddLabels(labels) => data.task.labels.extend(labels.iter().cloned()),
            HookAction::SetStatus(status) => data.task.status = Some(status.clone()),
            HookAction::Assign(people) => data.task.assignees.extend(people.iter().cloned()),
        })
    }

    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.require(Capability::Intake)?;
        let fields = (
            raw.name.as_str(),
            raw.fields.get("task"),
            raw.fields.get("actor"),
        );
        Ok(match fields {
            ("fake.task.intake", Some(task), Some(actor)) => Some(Event::Intake {
                task: TaskId::new(task),
                by: Actor::new(actor),
            }),
            _ => None,
        })
    }
}

#[derive(Debug, Default)]
struct RepositoryState {
    branches: BTreeSet<String>,
    pull_requests: BTreeMap<PrRef, PullRequest>,
    opened: Vec<NewPullRequest>,
}

/// A fake for the `repository` kind: a code host with the branches `main`, `fact/1-fix`, and `fact/2-new`, and the open pull request `pr-1` on `fact/1-fix`.
#[derive(Debug)]
pub struct FakeRepository {
    caps: CapabilitySet,
    resources: ResourceStore,
    state: Mutex<RepositoryState>,
}

provider_impl!(FakeRepository, ProviderKind::Repository, "fake-repository");

impl FakeRepository {
    /// A fake that declares the capabilities in `caps`.
    #[must_use]
    pub fn with_capabilities(caps: CapabilitySet) -> Self {
        let state = RepositoryState {
            branches: BTreeSet::from([
                "main".to_owned(),
                "fact/1-fix".to_owned(),
                "fact/2-new".to_owned(),
            ]),
            pull_requests: BTreeMap::from([(
                PrRef::new("pr-1"),
                PullRequest {
                    branch: "fact/1-fix".to_owned(),
                    state: PrState::Open,
                    reviews: Vec::new(),
                },
            )]),
            opened: Vec::new(),
        };
        Self {
            caps,
            resources: ResourceStore::new(&["ruleset/fact-branches"]),
            state: Mutex::new(state),
        }
    }

    /// The pull requests that `open_pr` opened, as it was asked, oldest first.
    #[must_use]
    pub fn opened(&self) -> Vec<NewPullRequest> {
        locked(&self.state).opened.clone()
    }

    /// The facts the repository suite needs about this fake.
    #[must_use]
    pub fn fixtures() -> RepositoryFixtures {
        RepositoryFixtures {
            base: "main".to_owned(),
            branch: "fact/1-fix".to_owned(),
            pr: PrRef::new("pr-1"),
            fresh_branch: "fact/2-new".to_owned(),
            opened: raw("fake.pr.opened", &[("branch", "fact/1-fix")]),
            merged: raw("fake.pr.merged", &[("branch", "fact/1-fix")]),
            reviewed: raw("fake.pr.reviewed", &[("branch", "fact/1-fix")]),
            unrelated: raw("fake.ping", &[]),
        }
    }

    fn with_pr<T>(
        &self,
        pr: &PrRef,
        action: impl FnOnce(&mut PullRequest) -> T,
    ) -> Result<T, ProviderError> {
        let mut state = locked(&self.state);
        let found = state
            .pull_requests
            .get_mut(pr)
            .ok_or_else(|| not_found(format!("pull request {}", pr.as_str())))?;
        Ok(action(found))
    }
}

impl RepositoryProvider for FakeRepository {
    async fn create_branch(
        &self,
        _cx: &RunCx,
        name: &str,
        from: &str,
    ) -> Result<(), ProviderError> {
        self.require(Capability::BranchCreate)?;
        if !name.starts_with("fact/") {
            return Err(ProviderError::Refused {
                reason: format!("`{name}` is not an `fact/` branch"),
            });
        }
        let mut state = locked(&self.state);
        if !state.branches.contains(from) {
            return Err(not_found(format!("branch {from}")));
        }
        state.branches.insert(name.to_owned());
        Ok(())
    }

    async fn open_pr(&self, _cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError> {
        self.require(Capability::PrOpen)?;
        let mut state = locked(&self.state);
        if !state.branches.contains(&pr.branch) {
            return Err(not_found(format!("branch {}", pr.branch)));
        }
        let open = state
            .pull_requests
            .iter()
            .find(|(_, found)| found.branch == pr.branch && found.state == PrState::Open);
        if let Some((existing, _)) = open {
            return Ok(existing.clone());
        }
        let reference = PrRef::new(format!("pr-{}", state.pull_requests.len() + 1));
        state.opened.push(pr.clone());
        state.pull_requests.insert(
            reference.clone(),
            PullRequest {
                branch: pr.branch.clone(),
                state: PrState::Open,
                reviews: Vec::new(),
            },
        );
        Ok(reference)
    }

    async fn pr(&self, _cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError> {
        self.require(Capability::PrRead)?;
        self.with_pr(pr, |found| found.clone())
    }

    async fn review(&self, _cx: &RunCx, pr: &PrRef, review: &Review) -> Result<(), ProviderError> {
        self.require(Capability::PrReview)?;
        self.with_pr(pr, |found| found.reviews.push(review.clone()))
    }

    async fn checks(&self, _cx: &RunCx, pr: &PrRef) -> Result<Vec<Check>, ProviderError> {
        self.require(Capability::ChecksRead)?;
        self.with_pr(pr, |_| {
            vec![Check {
                name: "ci".to_owned(),
                state: CheckState::Pending,
            }]
        })
    }

    fn interpret(&self, raw: &RawEvent) -> Result<Option<Event>, ProviderError> {
        self.require(Capability::EventsPush)?;
        let Some(branch) = raw.fields.get("branch").cloned() else {
            return Ok(None);
        };
        Ok(match raw.name.as_str() {
            "fake.pr.opened" => Some(Event::PrOpened { branch }),
            "fake.pr.merged" => Some(Event::PrMerged { branch }),
            "fake.pr.reviewed" => Some(Event::PrReviewed { branch }),
            _ => None,
        })
    }
}

/// A fake for the `events` kind: it renders a neutral job description.
#[derive(Debug)]
pub struct FakeEvents {
    caps: CapabilitySet,
    resources: ResourceStore,
}

provider_impl!(FakeEvents, ProviderKind::Events, "fake-events");

impl FakeEvents {
    /// A fake that declares the capabilities in `caps`.
    #[must_use]
    pub fn with_capabilities(caps: CapabilitySet) -> Self {
        Self {
            caps,
            resources: ResourceStore::new(&["workflow/fact-signal"]),
        }
    }

    /// The facts the events suite needs about this fake.
    #[must_use]
    pub fn fixtures() -> EventsFixtures {
        EventsFixtures {
            env: JobEnv::from([
                ("FAKE_EVENT_NAME".to_owned(), "issues.labeled".to_owned()),
                ("FAKE_EVENT_TASK".to_owned(), "T-1".to_owned()),
            ]),
            expected: raw("issues.labeled", &[("task", "T-1")]),
        }
    }
}

fn job(
    stage: &Stage,
    name: &str,
    role: JobRole,
    write_token: bool,
    secrets: BTreeSet<String>,
) -> JobPlan {
    JobPlan {
        name: format!("{}-{name}", stage.as_str()),
        role,
        write_token,
        secrets,
        concurrency: Some("fake-task".to_owned()),
    }
}

impl EventProvider for FakeEvents {
    fn render(&self, input: &RenderInput) -> Result<Vec<GeneratedFile>, ProviderError> {
        self.require(Capability::RunOnEvent)?;
        self.require(Capability::SerializePerTask)?;
        self.require(Capability::ScopePerStage)?;
        let mut files: Vec<GeneratedFile> = input
            .stages
            .iter()
            .map(|stage_jobs| {
                let stage = &stage_jobs.stage;
                GeneratedFile {
                    path: format!(".fake/stage-{}", stage.as_str()),
                    jobs: vec![
                        job(stage, "prepare", JobRole::Prepare, true, BTreeSet::new()),
                        job(
                            stage,
                            "agent",
                            JobRole::Agent,
                            false,
                            stage_jobs.secrets.clone(),
                        ),
                        job(stage, "finish", JobRole::Finish, true, BTreeSet::new()),
                    ],
                }
            })
            .collect();
        if input.reconcile_every.is_some() {
            self.require(Capability::RunSchedule)?;
            files.push(GeneratedFile {
                path: ".fake/reconcile".to_owned(),
                jobs: vec![JobPlan {
                    name: "reconcile".to_owned(),
                    role: JobRole::Reconcile,
                    write_token: true,
                    secrets: BTreeSet::new(),
                    concurrency: None,
                }],
            });
        }
        Ok(files)
    }

    fn current_event(&self, env: &JobEnv) -> Result<RawEvent, ProviderError> {
        self.require(Capability::RunOnEvent)?;
        let name = env
            .get("FAKE_EVENT_NAME")
            .ok_or_else(|| ProviderError::Refused {
                reason: "the job environment holds no event".to_owned(),
            })?;
        let fields = env
            .get("FAKE_EVENT_TASK")
            .map(|task| ("task".to_owned(), task.clone()))
            .into_iter()
            .collect();
        Ok(RawEvent {
            name: name.clone(),
            fields,
        })
    }
}

#[derive(Debug, Default)]
struct AgentState {
    runs: BTreeMap<RunRef, RunStatus>,
    keys: BTreeMap<String, RunRef>,
    started: BTreeMap<String, usize>,
    dispatched: BTreeMap<RunRef, Dispatch>,
}

/// A fake for the `agents` kind: a run starts active and stays active until cancelled. The run `run-1` exists from the start.
#[derive(Debug)]
pub struct FakeAgents {
    caps: CapabilitySet,
    resources: ResourceStore,
    state: Mutex<AgentState>,
}

provider_impl!(FakeAgents, ProviderKind::Agents, "fake-agents");

impl FakeAgents {
    /// A fake that declares the capabilities in `caps`.
    #[must_use]
    pub fn with_capabilities(caps: CapabilitySet) -> Self {
        Self {
            caps,
            resources: ResourceStore::new(&["agent/factory"]),
            state: Mutex::new(AgentState {
                runs: BTreeMap::from([(RunRef::new("run-1"), RunStatus::Active)]),
                keys: BTreeMap::new(),
                started: BTreeMap::new(),
                dispatched: BTreeMap::new(),
            }),
        }
    }

    /// How many provider-side runs `dispatch` started for `key`. The agents suite uses it as
    /// its witness, apart from the handle that `dispatch` returns.
    #[must_use]
    pub fn runs_started(&self, key: &str) -> usize {
        locked(&self.state).started.get(key).copied().unwrap_or(0)
    }

    /// The [`Dispatch`] recorded when `run` started, if any.
    #[must_use]
    pub fn dispatched(&self, run: &RunRef) -> Option<Dispatch> {
        locked(&self.state).dispatched.get(run).cloned()
    }

    /// Enforces `dispatch.limits` per this provider's declared capabilities: limits marked
    /// `Native` or `Emulated` terminate the run as `Failed(reason)` when breached, while
    /// unavailable limits are left unenforced.
    #[must_use]
    pub fn enforce_limits(
        &self,
        dispatch: &Dispatch,
        elapsed: Duration,
        turns: Option<u32>,
        cost_cents: Option<u64>,
    ) -> RunStatus {
        let timeout = self
            .caps
            .level(Capability::LimitsTimeout)
            .is_available()
            .then_some(dispatch.limits.timeout)
            .flatten();
        let max_turns = self
            .caps
            .level(Capability::LimitsMaxTurns)
            .is_available()
            .then_some(dispatch.limits.max_turns)
            .flatten();
        let budget_cents = self
            .caps
            .level(Capability::LimitsBudget)
            .is_available()
            .then_some(dispatch.limits.budget_cents)
            .flatten();
        match enforce_adapter_limits(timeout, max_turns, budget_cents, elapsed, turns, cost_cents) {
            Ok(()) => RunStatus::Finished,
            Err(breach) => RunStatus::Failed(breach.reason().to_owned()),
        }
    }

    /// Completes an active run with simulated elapsed time, turn count, and spend, enforcing
    /// declared native or emulated limits.
    pub fn finish_with_usage(
        &self,
        run: &RunRef,
        elapsed: Duration,
        turns: Option<u32>,
        cost_cents: Option<u64>,
    ) -> Result<RunStatus, ProviderError> {
        let mut state = locked(&self.state);
        let dispatch = state.dispatched.get(run).cloned();
        let status = state
            .runs
            .get_mut(run)
            .ok_or_else(|| not_found(format!("run {}", run.as_str())))?;
        if *status == RunStatus::Active {
            *status = match &dispatch {
                Some(found) => self.enforce_limits(found, elapsed, turns, cost_cents),
                None => RunStatus::Finished,
            };
        }
        Ok(status.clone())
    }

    /// The facts the agents suite needs about this fake.
    #[must_use]
    pub fn fixtures() -> AgentFixtures {
        AgentFixtures {
            task: TaskContext {
                task: TaskId::new("T-1"),
                attempt: 1,
            },
            run: RunRef::new("run-1"),
        }
    }
}

impl AgentProvider for FakeAgents {
    fn prepare(&self, stage: &AgentStage, task: &TaskContext) -> Result<Dispatch, ProviderError> {
        self.require(Capability::OutputsProposed)?;
        let limits = stage.limits;
        if limits.timeout.is_some() {
            self.require(Capability::LimitsTimeout)?;
        }
        if limits.max_turns.is_some() {
            self.require(Capability::LimitsMaxTurns)?;
        }
        if limits.budget_cents.is_some() {
            self.require(Capability::LimitsBudget)?;
        }
        Ok(Dispatch {
            key: format!(
                "{}:{}:{}",
                task.task.as_str(),
                stage.stage.as_str(),
                task.attempt
            ),
            prompt: stage.prompt.clone(),
            branch: format!("fact/{}-{}", task.task.as_str(), stage.stage.as_str()).to_lowercase(),
            limits,
            write_access: WriteAccess::ProposeOnly,
        })
    }

    async fn dispatch(&self, _cx: &RunCx, dispatch: &Dispatch) -> Result<RunRef, ProviderError> {
        self.require(Capability::Dispatch)?;
        let mut state = locked(&self.state);
        if let Some(existing) = state.keys.get(&dispatch.key) {
            self.require(Capability::DispatchIdempotent)?;
            return Ok(existing.clone());
        }
        let run = RunRef::new(format!("run-{}", state.runs.len() + 1));
        state.runs.insert(run.clone(), RunStatus::Active);
        state.keys.insert(dispatch.key.clone(), run.clone());
        state.dispatched.insert(run.clone(), dispatch.clone());
        *state.started.entry(dispatch.key.clone()).or_default() += 1;
        Ok(run)
    }

    async fn status(&self, _cx: &RunCx, run: &RunRef) -> Result<RunStatus, ProviderError> {
        self.require(Capability::Status)?;
        locked(&self.state)
            .runs
            .get(run)
            .cloned()
            .ok_or_else(|| not_found(format!("run {}", run.as_str())))
    }

    async fn cancel(&self, _cx: &RunCx, run: &RunRef) -> Result<(), ProviderError> {
        self.require(Capability::Cancel)?;
        let mut state = locked(&self.state);
        let status = state
            .runs
            .get_mut(run)
            .ok_or_else(|| not_found(format!("run {}", run.as_str())))?;
        if *status == RunStatus::Active {
            *status = RunStatus::Cancelled;
        }
        Ok(())
    }

    async fn followup(
        &self,
        _cx: &RunCx,
        run: &RunRef,
        _message: &str,
    ) -> Result<RunRef, ProviderError> {
        self.require(Capability::Followup)?;
        let mut state = locked(&self.state);
        let status = state
            .runs
            .get_mut(run)
            .ok_or_else(|| not_found(format!("run {}", run.as_str())))?;
        *status = RunStatus::Active;
        Ok(run.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_is_one_fake_for_each_kind() {
        let kinds = [
            FakeProjectTool::new().kind(),
            FakeRepository::new().kind(),
            FakeEvents::new().kind(),
            FakeAgents::new().kind(),
        ];
        assert_eq!(kinds, ProviderKind::ALL);
    }

    #[test]
    fn a_fake_refuses_what_its_table_does_not_provide() {
        let fake = FakeRepository::declaring(Capability::PrOpen, CapabilityLevel::Unsupported);
        assert_eq!(
            fake.require(Capability::PrOpen),
            Err(ProviderError::Unsupported {
                provider: "fake-repository".to_owned(),
                capability: Capability::PrOpen
            })
        );
        assert_eq!(fake.require(Capability::PrRead), Ok(()));

        let fake = FakeRepository::declaring(Capability::PrOpen, CapabilityLevel::Manual);
        assert!(matches!(
            fake.require(Capability::PrOpen),
            Err(ProviderError::Manual { .. })
        ));
    }
}
