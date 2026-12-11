# 0004: Providers and adapters

- Status: Draft
- Applies to: v0.1

An adapter connects fact's neutral model (tasks, stages, handoffs, agents) to one vendor surface. Each adapter implements one provider kind:

| Kind | Question it answers | First release | Later |
| --- | --- | --- | --- |
| `project-tool` | Where do tasks live, and how is the stage shown? | GitHub Issues (+ Projects v2) | Linear, Jira, Vercel boards |
| `repository` | Where do code, branches, and pull requests live? | GitHub | GitLab |
| `events` | What runs `fact` when something happens? | GitHub Actions | Other CI systems; a scheduled-poll mode |
| `agents` | Who does the work in an agent stage? | Claude Managed Agents (the default), Cursor cloud agents, Claude (claude-code-action) | Claude cloud scheduled tasks (experimental, after v0.1), Devin, Copilot coding agent, Codex, others |

The first part of this spec is neutral: the capability contract, the traits, and the rules every adapter follows. The second part describes each first-release adapter. GitHub-specific behaviour appears only in sections whose heading names GitHub.

## Capability contract

Vendors expose very different surfaces. Some have a full API. Some have an API for running but not for creating. Some are UI-only. Rather than pretend they are equal, every adapter declares a level for every capability it is asked about:

| Level | Meaning | What fact does |
| --- | --- | --- |
| `native` | The vendor API does it directly. | Calls it. |
| `emulated` | No direct API, but fact gets the same effect from other primitives (events from another adapter, polling, prompt instructions, task records). | Uses the emulation. `plan` and `doctor` show it, with the known gap. |
| `manual` | Only a person can do it, usually in a vendor UI. fact can check the result. | Prints exact steps, waits or blocks, then verifies. Exit code `7` while unfinished. |
| `unsupported` | Not possible with this adapter. | `validate` fails if the config needs it, naming an adapter that supports it. |

This extends the native/emulated/unsupported contract from [OpenAgentPack](https://github.com/modelstudioai/OpenAgentPack/blob/main/docs/reference/providers.zh-CN.md) with a `manual` level, because several vendors put setup steps (creating a routine, generating a token, enabling an integration) behind a UI. A `manual` capability is still verifiable, which keeps `plan` honest.

Capabilities by kind (v1 list; adapters may add more):

| Kind | Capability | Meaning |
| --- | --- | --- |
| all | `provision` | Create or update the provider-side resources the factory needs. |
| all | `drift.read` | Read back provider-side configuration to compare with desired state. |
| all | `identity` | Act as a dedicated factory identity (see [0006](0006-identity-and-secrets.md)). |
| project tool | `intake` | Detect that a task entered the factory, and who caused it. |
| project tool | `intake.permission` | Check the permission of the person who caused intake. |
| project tool | `stage_marker` | Show and change a task's stage and status where people look. |
| project tool | `task_record` | Store a factory-owned, machine-readable record per task that only the factory identity can author. |
| project tool | `handoff` | Post a visible handoff that the next stage can find. |
| project tool | `comment_filter` | Tell trusted comments from untrusted ones. |
| project tool | `approval.signal` | Map an approval gate's `wait-for: signal` to a project tool action (label, workflow state). |
| project tool | `labels`, `status.set`, `assign` | Hook actions: change labels, move the task to a status or workflow state, assign people. |
| project tool | `events.push` | Deliver task events to the event adapter without polling. |
| repository | `branch.create`, `pr.open`, `pr.read`, `pr.review`, `checks.read` | Code host operations stages need. |
| repository | `events.push` | Deliver repository events (pull request opened, merged, reviewed) to the event adapter. |
| events | `run.on_event` | Run `fact` in a job when an event arrives. |
| events | `run.schedule` | Run `fact reconcile` on a schedule. |
| events | `serialize.per_task` | Guarantee that at most one `fact` job works on a task at a time. |
| events | `secrets.store` | Hold the secret references stage jobs read. |
| events | `scope.per_stage` | Give each stage only its own secrets and permissions. |
| events | `hooks.run` | Run a `run:` hook command in a checkout of the target repository. |
| agents | `dispatch` | Start a run with a prompt and repository context. |
| agents | `dispatch.idempotent` | Dispatching twice with the same key starts one run. |
| agents | `status` | Read whether a run is active, finished, or failed. |
| agents | `stream` | Follow a run's progress while it runs. |
| agents | `cancel` | Stop a run. |
| agents | `followup` | Send more instructions to the same run or agent (used by review loops). |
| agents | `branch.control` | Choose the branch the agent pushes to. |
| agents | `outputs.proposed` | Run the agent without write access, so it can only propose writes that fact's outputs step applies. |
| agents | `limits.timeout`, `limits.max-turns`, `limits.budget` | Stop a run at a wall-clock time, a number of turns, or a spend amount. |
| agents | `pr.open` | The agent opens the pull request. |
| agents | `structured_output` | The run returns data validated against a JSON Schema. |
| agents | `model.select` | Choose the model per stage. |
| agents | `secrets.inject` | Pass per-run environment variables or MCP credentials. |
| agents | `tools.restrict` | Limit the agent to the `tools` allowlist in its file. |
| agents | `repository.remote` | Work on a repository other than the one its job runs in. Needed for the [factory repository layout](0002-agent-files.md#factory-repository-layout). |
| repository | `targets.multiple` | Scope credentials per repository, so one factory can target several repositories. |

Some capabilities are required for a factory to work at all. `serialize.per_task` must be `native` or `emulated`; without it, two jobs could change one task at the same time. If a project tool adapter lacks `events.push`, the event adapter's `run.schedule` must be available, and task intake happens on the reconcile schedule.

## Adapter compatibility

Adapters declare what they need from each other. `fact validate` checks the combination.

| Adapter | Needs |
| --- | --- |
| `github-issues` | `repository: github` on the same host (issues and pull requests share one GitHub identity and one event stream). |
| `github-actions` | `repository: github`. Workflows live in the factory's home repository; in the factory repository layout, each target gets only a forwarding workflow. |
| `claude-managed` | `events: github-actions` (the agent job signs in with the job's OIDC token), `repository: github` (the session clones a GitHub repository). |
| `claude-code-action` | `events: github-actions`, `repository: github` (it is an Actions step). |
| `cursor` | Any event adapter that can run `fact`; a repository Cursor can clone and push to. Completion by `event` needs the repository adapter's `events.push`; otherwise `poll`. |
| `claude-cloud` | Any event adapter; completion needs the repository adapter's `events.push`. |

## Rust traits (sketch)

The exact signatures will change during implementation. The shape is fixed: adapters are pure planners plus effectful executors, every effect goes through a context that records it, and the core only sees neutral types (`Event`, `TaskId`, `StageMarker`), never vendor payloads.

```rust
/// Common to all adapters.
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn kind(&self) -> Kind;
    /// Static declaration. Shown by `fact doctor` and used by `fact validate`.
    fn capabilities(&self) -> &CapabilitySet;
    /// What this adapter needs from the other adapters in the factory.
    fn requires(&self) -> &[Requirement];
    /// Validate adapter settings. Offline. Returns diagnostics with spans.
    fn validate(&self, cfg: &AdapterConfig, factory: &Factory) -> Vec<Diagnostic>;
}

/// Deploy time: plan/apply of provider-side resources.
pub trait Reconcile: Provider {
    /// Resources this adapter wants, derived from the factory. Pure.
    fn desired(&self, factory: &Factory) -> Result<Vec<Resource>, ProviderError>;
    /// Read actual state for those resources and for anything in the inventory.
    async fn observe(&self, cx: &ObserveCx, want: &[Resource]) -> Result<Observed, ProviderError>;
    /// Pure diff. The default implementation compares normalized fields.
    fn diff(&self, want: &[Resource], have: &Observed, inv: &Inventory) -> Vec<Change> { /* ... */ }
    /// Apply one change. Must be idempotent: applying an already-applied change is a no-op.
    async fn apply(&self, cx: &ApplyCx, change: &Change) -> Result<Applied, ProviderError>;
}

/// Project tool: where tasks, stage markers, records, and handoffs live.
pub trait ProjectToolProvider: Provider {
    async fn task(&self, cx: &RunCx, id: &TaskId) -> Result<Task, ProviderError>;
    async fn set_stage(&self, cx: &RunCx, id: &TaskId, m: &StageMarker) -> Result<(), ProviderError>;
    async fn post_handoff(&self, cx: &RunCx, id: &TaskId, h: &Handoff) -> Result<HandoffRef, ProviderError>;
    async fn record(&self, cx: &RunCx, id: &TaskId) -> Result<Option<TaskRecord>, ProviderError>;
    async fn write_record(&self, cx: &RunCx, id: &TaskId, r: &TaskRecord) -> Result<(), ProviderError>;
    async fn in_flight(&self, cx: &RunCx) -> Result<Vec<TaskSummary>, ProviderError>;
    /// Map a raw event to a neutral one (intake, manual move, command, signal), if it is relevant.
    fn interpret(&self, raw: &RawEvent) -> Option<Event>;
}

/// Repository: code host operations.
pub trait RepositoryProvider: Provider {
    async fn create_branch(&self, cx: &RunCx, name: &str, from: &str) -> Result<(), ProviderError>;
    async fn open_pr(&self, cx: &RunCx, pr: &NewPullRequest) -> Result<PrRef, ProviderError>;
    async fn pr(&self, cx: &RunCx, pr: &PrRef) -> Result<PullRequest, ProviderError>;
    fn interpret(&self, raw: &RawEvent) -> Option<Event>;
}

/// Events: renders whatever makes the event source run `fact`.
pub trait EventProvider: Provider {
    /// Pure. Produces files with ownership headers. Same input, byte-identical output.
    fn render(&self, factory: &Factory, lock: &Lock) -> Result<Vec<GeneratedFile>, ProviderError>;
    /// Read the raw event that started this job, from the job environment.
    fn current_event(&self, env: &JobEnv) -> Result<RawEvent, ProviderError>;
}

/// Agents: run time of agent stages.
pub trait AgentProvider: Provider {
    /// Prepare everything that does not need the vendor: prompt, context, branch, idempotency key.
    fn prepare(&self, stage: &AgentStage, task: &TaskContext) -> Result<Dispatch, ProviderError>;
    async fn dispatch(&self, cx: &RunCx, d: &Dispatch) -> Result<RunRef, ProviderError>;
    async fn status(&self, cx: &RunCx, run: &RunRef) -> Result<RunStatus, ProviderError>;
    async fn cancel(&self, cx: &RunCx, run: &RunRef) -> Result<(), ProviderError>;
    async fn followup(&self, cx: &RunCx, run: &RunRef, msg: &Prompt) -> Result<RunRef, ProviderError>;
    /// Map a neutral event (for example "pull request opened on branch X") to a completion of a run this adapter started.
    fn completion_from_event(&self, ev: &Event, record: &TaskRecord) -> Option<Completion>;
}
```

### Traits in code

Slice 13 puts the neutral half of the traits in `crates/fact-adapters` (`capability`, `model`, and `provider` modules). The code differs from the sketch in these ways:

- `Provider` has `id`, `kind`, and `capabilities`, and a provided method `require(capability)`. `require` turns the declared level into `Ok`, `ProviderError::Manual`, or `ProviderError::Unsupported`. An adapter calls `require` before each operation that a capability covers. `requires` and `validate` come with the slices that need them.
- `Reconcile::desired` takes no factory yet, `observe` takes no context, and `diff` is a free function in `model`. `observe` returns each resource with an `Ownership` (`Mine` when a marker or the inventory proves that fact created it, else `Foreign`). `diff` returns creates and updates for resources that do not exist or that fact owns. It never returns a delete, and it never updates a `Foreign` resource: it lists the address as foreign, and plan shows a conflict. `apply` refuses to change a resource that fact did not create.
- `CapabilitySet` must hold a level for each capability of its kind, and no other level. `CapabilitySet::new` rejects a table that does not.
- `EventsPush` applies to repository adapters only.
- `RepositoryProvider::open_pr` returns the open pull request of a branch if one exists. `ProjectToolProvider::comment_trust` returns `Untrusted` for every comment when `intake.permission` is not available.
- `AgentProvider::completion_from_event` is not in code yet.
- `claude-code-action` is in code as `fact_adapters::claude`. `inputs` computes `claude_args` (`--model`, `--allowedTools`, `--max-turns`, `--max-budget-usd`, and `--json-schema` from `fact_run::outputs::result_schema`) and `allowed_bots`, which is the factory's login and nothing else. `ClaudeCodeAction` implements the agent traits over the workflow runs of the repository: a run is the workflow run of the stage job (`GITHUB_RUN_ID`), `status` reads `GET /actions/runs/{id}`, `cancel` posts to `/cancel` and treats a run that already ended as stopped, and `followup` keeps the message for the next attempt's prompt. `dispatch.idempotent` is the adapter's own ledger within one job; across jobs it is the task record and the per-task concurrency group, which the stage runner checks. `collect` writes the conclusion and the structured output for the finish job.
- `fact_adapters::bundle` carries an `open-pr` out of the agent job: `create` packs the commits of one `fact/` branch that the base lacks, and `unpack` refuses anything but exactly one such branch that grows from the base, then lists every path the commits change (a rename counts under both names) and the factory paths among them. `push` publishes the branch with the finish job's token.
- `cursor` is in code as `fact_adapters::cursor`. `CursorClient` calls the Cloud Agents API with the key as Basic credentials. `CursorAgents` implements the agent traits: `dispatch` creates the agent with `agentId` set to a version 5 UUID of the repository and the dispatch key, so a repeat is `409 agent_id_conflict` and returns the same agent; it sets `startingRef` to the `fact/` branch with `workOnCurrentBranch: true` and `autoCreatePR: false`. A `RunRef` is the agent id, and `status`, `cancel`, and `report` act on the agent's latest run. `followup` starts a new run on a finished agent and steers a working one. `report` returns the last message and the pushed branches, `extract_result` reads the fenced JSON at the end of the message, and `result_instructions` is the text that asks for it. `max-turns` and `budget` are refused as `unsupported`, and the timeout is the stage runner's deadline.
- The traits use `async fn` without a `Send` bound, because adapters are built in and run on one runtime. Tests run futures with `block_on`.

Rules for adapter code:

- `desired`, `diff`, `prepare`, `render`, `interpret`, and `completion_from_event` are pure and snapshot-tested.
- All HTTP goes through one client per vendor with retries (exponential backoff with jitter on 429/5xx, honouring `Retry-After`), timeouts, and redaction of credentials in logs and errors.
- Every effect is recorded in the context (`ApplyCx`, `RunCx`). `--dry-run` swaps the recorder for one that prints and does nothing.
- Every adapter passes the shared conformance suite for its kind before it ships, against recorded fakes. See [0009](0009-testing-and-evals.md#conformance-suite).
- Vendor payload types never leave the adapter crate.
- Adapters are built in. v0.1 has no plugin loading: no WASM components and no subprocess protocol. New adapters are contributed upstream. A plugin interface may come after the built-in adapters have shown what the traits must look like.
- Adapters are Rust code throughout, including `provision`. fact does not drive Terraform providers (for example `cursor/cursor` or the Devin provider): the run-time half (dispatch, status, completion) has no Terraform equivalent, and calling Terraform would add a runtime dependency. Where a vendor has no public API for a resource, the capability is `manual`.

## GitHub Issues project tool adapter

Adapter id `github-issues`. Tasks are GitHub issues. A pull request belongs to a task when its head branch matches the stage's `branch` template (default `fact/{item.key}-{item.slug}`) and its body contains the task marker `<!-- fact:item 42 -->`. fact adds the marker and a `Closes #42` line if the agent did not.

| Capability | Level | How |
| --- | --- | --- |
| `intake` | native | The intake label, from `issues.labeled`. |
| `intake.permission` | native | `GET /repos/{o}/{r}/collaborators/{user}/permission` for the `sender` of the `labeled` event. |
| `stage_marker` (labels) | native | Labels with the `fact:` prefix. |
| `stage_marker` (Projects v2 field) | native | GraphQL `updateProjectV2ItemFieldValue` on a single-select field. Organization-owned projects only in v0.1; a user-owned project fails `fact plan` with `MW1110`. |
| `handoff` | native | Issue comments with a hidden marker `<!-- fact:handoff stage=planner attempt=1 -->`. |
| `task_record` | native | One factory-authored comment per task with a hidden JSON block. See [0005](0005-state-and-reconcile.md#github-adapter-labels-the-state-comment-and-the-inventory). |
| `comment_filter` | native | `author_association` on each comment. |
| `approval.signal` | native | Labels named in the gate's `signal` settings. |
| `labels` | native | Issue labels. |
| `status.set` | native | A single-select field on an organization Project (`project.status-field`). |
| `assign` | native | Issue assignees. |
| `events.push` | native | Issue and comment events reach GitHub Actions directly. |
| `identity` | native | The factory GitHub App ([0006](0006-identity-and-secrets.md#github-adapter-the-factory-github-app)). |
| in-flight listing | native | Search API: `repo:acme/web is:open label:fact:running,fact:waiting,fact:failed` plus the stage labels. |

Built in slice 23. The adapter is `GitHubIssues` in `fact-adapters`; its table declares every capability `native`, except `status.set` in token-only mode, which is `unsupported` because the job's own token cannot reach Projects. `status.set` is a hook that moves the task to the option of the single-select field `project.status-field` (default `Status`) of the project `project-tool.project`; the option is matched in any case, a task that is not on the project is added to it first, and a repeat changes nothing. Without `project-tool.project` the hook is refused and the call does not reach GitHub; an option the field does not have is `not found`. The status is read back with the task. A task is the issue number (`7`). The marker is a status label and a stage label, and the stage label is written last because its `labeled` event starts the stage's job. A queued task has only `fact:stage:queued`. The permission comes from `role_name` of the collaborator permission answer, so `maintain` is told from `write`; a person who is not a collaborator has `none`. The comment filter asks for the permission of each author instead of reading `author_association`, which says "collaborator" for read-only collaborators. Only comments, records, and handoffs written by the factory login are read as the factory's; a record or handoff by anyone else is ignored, and the adapter refuses to write as any other identity. In-flight listing is the Search API with `label:"<status and queued labels, comma separated>"`, so it sees what the search index has; a done task is not listed, because it no longer holds a place under `max-items-in-flight` while its issue stays open. A forwarded `workflow_dispatch` for an issue resolves to its task by `number`; a forwarded pull request event carries no payload and no task number, so the signal job reads the pull request from the target repository's API (built in slice 33; see [0003](0003-cli-ux.md#fact-run-forward)). A pull request is never a task. The conformance suite and the fake issues API in the test kit cover each call, and the forged-record and forged-handoff cases are tests of their own.

Why the labeler check matters: GitHub sends a `labeled` event for labels attached when an issue is created, and issue templates can attach labels for anyone who opens an issue. Without the check, any stranger could start the factory by using a template. (The eve software factory template documents and handles the same case.)

## GitHub repository adapter

Adapter id `github`. Branches, pull requests, reviews, and checks through the GitHub REST API, as the factory app. Pull request, review, and check-suite events reach GitHub Actions directly (`events.push: native`).

| Capability | Level | How |
| --- | --- | --- |
| `branch.create` | native | `POST /repos/{o}/{r}/git/refs` from the sha of the `from` branch. Only `fact/` branches. A branch that exists is left as it is. |
| `pr.open` | native | `POST /repos/{o}/{r}/pulls`, then `POST /repos/{o}/{r}/issues/{n}/labels` for the labels that the pull request lacks. |
| `pr.read` | native | `GET /repos/{o}/{r}/pulls/{n}` and its reviews. |
| `pr.review` | native | `POST /repos/{o}/{r}/pulls/{n}/reviews` with the event `APPROVE`, `REQUEST_CHANGES`, or `COMMENT`. |
| `checks.read` | native | The check runs of the head commit of the pull request. Commit statuses are not read. |
| `events.push` | native | Pull request and pull request review events reach GitHub Actions directly. |
| `identity` | native | The factory GitHub App. |
| `provision`, `drift.read` | unsupported | This adapter owns no resource that `fact plan` shows. |

Built in slice 25. The adapter is `GitHubRepository` in `fact-adapters`. A pull request is `#<number>` (`PrRef`).

- `create_branch` refuses a name outside `fact/` before any request. A missing `from` branch is `NotFound`. A `422` on the create is read as "the branch exists" when the branch is there.
- `open_pr` needs the head branch to exist (`NotFound` if not), and a branch with an open pull request gets that pull request back with no write, except for labels it lacks. When another client opens a pull request for the branch between the list and the create, GitHub answers `422` and the adapter returns the pull request that exists. A pull request that was merged or closed does not count: the branch gets a new one. The text, the base, and the draft flag come from the request. The outputs step adds the task marker to the body.
- `pr` maps `merged` to `Merged`, a closed pull request to `Closed`, and any other to `Open`. It lists the reviews that stand: `APPROVED`, `CHANGES_REQUESTED`, and `COMMENTED`. A pending review is a draft and a dismissed review no longer counts, so neither is listed. The author of a review is the login that GitHub reports, not a name that the caller passes.
- `review` posts as the identity of the credential. GitHub answers `422` to a review that approves or asks for changes on a pull request that the same identity opened, and to a review that asks for changes or comments with no text. The adapter returns that answer as `Refused`, and the outputs step records the write as rejected with the reason. A factory whose app opens the pull request can therefore only comment on it. Whether the reviewer stage should use another identity is a decision for a human; it is not decided here.
- `checks` is `Pending` for a run that has not completed, `Passed` for `success`, `neutral`, and `skipped`, and `Failed` for any other conclusion.
- `interpret` reads the raw event by `name` and the fields `action`, `branch` (the head branch), and `merged`: `pull_request` with `opened` or `reopened` is `PrOpened`, `pull_request` with `closed` and `merged: true` is `PrMerged`, and `pull_request_review` with `submitted` is `PrReviewed`. Any other event, and an event with no branch, is not an event of the factory.
- The adapter does not edit a workflow, a secret, or a repository setting, and it has no method that merges a pull request.

The conformance suite for the repository kind and the fake pull request API in the test kit cover each call. The fake answers like GitHub on the points above: a pull request needs an existing head branch and base, a branch has one open pull request, and the rules for your own pull request and for an empty review body. The suite checks that a review keeps its verdict and text, and leaves the author to the code host.

## GitHub Actions event adapter

Adapter id `github-actions`. fact generates these workflows in the factory's home repository (the target repository, in the default layout). They are committed. Each starts with an ownership header.

| File | Triggers | Job does |
| --- | --- | --- |
| `fact-signal.yml` | `issues: [labeled, unlabeled, closed, reopened]`, `issue_comment: [created]`, `pull_request: [opened, reopened, edited, synchronize, ready_for_review, closed]`, `pull_request_review: [submitted]`, `check_suite: [completed]`, `workflow_dispatch` (events forwarded from targets) | Two jobs. `resolve` runs `fact run signal --resolve` and outputs the task number (or nothing, and the run ends). `handle` runs `fact run signal` under the task's concurrency group: intake, completions of async stages, human-stage signals, comment commands, manual label moves. |
| `fact-stage-<id>.yml` (one per agent file) | `issues: [labeled]` filtered to `fact:stage:<id>`, plus `workflow_dispatch` with an `item` input | Three jobs for the phases of that agent file: `prepare` (approval before, hooks before), `agent` (the agent, read-only), `finish` (outputs, hooks after, approval after). |
| `fact-reconcile.yml` | `schedule` (from `events.reconcile-every`), `workflow_dispatch` | `fact reconcile`. |
| `fact-forward.yml` (factory repository layout, in each target) | `pull_request`, `pull_request_review`, `check_suite`, and `issue_comment` on pull requests, filtered to `fact/` branches | Mints a token for the home repository with only `actions: write` and calls `workflow_dispatch` on `fact-signal.yml` there with the repository, pull request number, and event name. No checkout, no agent secrets. Generated only with `events.forward: true`. |

Built in slice 18: `fact-signal.yml`, `fact-stage-<id>.yml`, and `fact-reconcile.yml`. Built in slice 33: `fact-forward.yml`, written to a pull request in each target repository of a factory repository (`fact apply` opens it there; a human merges it, and it is never written directly), compared by `fact plan` in one section for each repository, and removed by a pull request when `events.forward` becomes `false`. A target that `fact plan` cannot read (no access, or the repository is archived) is blocked, and only its own steps stop. The job calls `fact run forward`, which dispatches `fact-signal.yml` ([0003](0003-cli-ux.md#fact-run-forward)). The forwarding token holds only `actions: write` on the home repository; per-repository token minting waits for slice 24, so the job reads `vars.FACT_APP_ID` and `secrets.FACT_APP_PRIVATE_KEY` of the target repository, as the home jobs do in the home repository. `events.reconcile-every` becomes a cron line; a cadence that cron cannot say (90m, 45m) is rounded up to the next interval that divides the hour or the day, so reconcile never runs more often than asked, and a comment on the schedule line says so. A secret that a stage names is the one that reaches it: the Claude action gets `auth.anthropic-api-key` (or `auth.claude-code-oauth-token`) by the name in the file, MCP secrets reach the agent job's `fact` step, and the secrets of `hooks.before` and `approval.before` reach only `prepare`, those of `hooks.after` and `approval.after` only `finish`. The generator writes the same bytes for the same files, and `fact plan` compares them with `.github/workflows/fact-*.yml` in the working tree. The signal job gets the task number in the `FACT_ITEM` environment variable and not in the command line. The setup step has no `sha256` input yet: the lock exists (slice 21) but does not record the checksums of the `fact` binaries, which need the release checksums. Every action is pinned to a full commit SHA with its tag in a comment. The `issue_comment` trigger carries a `zizmor: ignore[dangerous-triggers]` comment: the job holds no secret except the app credentials it needs to read and no job checks out or runs pull request code. Lint `MW-S012` compares each job's `permissions` with the stage's computed set (`attestations: read` and `contents: read`, plus what its hooks and outputs would need if they used the job's own token) and fails the generation if a job asks for more.

Stage labels live on the issue (the task), never on its pull request, even for pull-request-scoped stages. The stage reads the linked pull request from the task record. This keeps one place to look for a task's stage, and it lets every stage workflow key its concurrency group on the issue number straight from the event.

A stage can span several jobs: it may wait for an approval, or for an async agent to finish. The signal job never runs a stage's phases itself, because it does not hold that stage's secrets or toolchain. It records the event (approval given, pull request opened) in the task record and re-triggers the stage workflow by removing and re-adding the stage label. The stage job then reads the record and continues from the recorded phase. So every phase of an agent file, including `run:` hooks after an async agent, runs with that file's own permissions and secrets.

Events about a pull request (opened, review submitted, check suite) do not carry the issue number in a form an Actions expression can extract. So `fact-signal.yml` resolves the task first, then takes the lock with a job-level concurrency group that reads the first job's output:

```yaml
jobs:
  resolve:
    runs-on: ubuntu-latest
    environment: fact-agents
    permissions: { attestations: read, contents: read, id-token: write }
    outputs:
      item: ${{ steps.r.outputs.item }}
    steps:
      - uses: liatrio-labs/fact/setup@<sha> # v0.1.0
        with: { version: 0.1.0 }
      - name: Get fact token
        run: fact run token
        env:
          FACT_BROKER_URL: https://broker.fact.liatr.io
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
      - id: r
        run: fact run signal --resolve
        env:
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
  handle:
    needs: resolve
    if: needs.resolve.outputs.item != ''
    concurrency:
      group: fact-acme-web-item-${{ needs.resolve.outputs.item }}
      cancel-in-progress: false
    runs-on: ubuntu-latest
    environment: fact-agents
    permissions: { attestations: read, contents: read, id-token: write }
    steps:
      - uses: liatrio-labs/fact/setup@<sha> # v0.1.0
        with: { version: 0.1.0 }
      - name: Get fact token
        run: fact run token
        env:
          FACT_BROKER_URL: https://broker.fact.liatr.io
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
      - run: fact run signal --item "$FACT_ITEM"
        env:
          FACT_ITEM: ${{ needs.resolve.outputs.item }}
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
```

The `item` output is a number produced by `fact`, so passing it on the command line is safe.

In [token-only mode](0006-identity-and-secrets.md#token-only-mode) the same files are generated, but jobs use their own `GITHUB_TOKEN` with per-job `permissions:`, and each `finish` job starts the next stage with `workflow_dispatch` instead of a label change.

Why one workflow per agent file: each stage gets only its own permissions and secrets (`scope.per_stage: native`). The reviewer's jobs never see another stage's keys. The Actions UI also shows "fact · coder" runs separately, which makes failures easy to find. The job-level `if:` filters are generated by fact from the stage id; they only skip obvious non-matches to save runner minutes, and `fact run` re-checks everything.

Why three jobs per stage: the same split as GitHub Agentic Workflows' [safe outputs](https://github.github.com/gh-aw/reference/safe-outputs/). The `agent` job holds the agent's secrets but only a read-only token, so a steered agent cannot write to the repository or the project tool. The `finish` job holds a write token narrowed to the stage's output kinds and hooks, but none of the agent's secrets, and it never runs agent code: it reads the agent's result artifact, checks every proposed write against `outputs`, and applies the allowed ones.

| Job | Token permissions (factory app, this repository only) | Agent secrets | Runs |
| --- | --- | --- | --- |
| `prepare` | What `approval.before` and `hooks.before` need (often `issues: write`) | no | `fact run stage <id> --phase prepare` |
| `agent` | Read only: `contents: read`, `issues: read`, `pull_requests: read` | yes | `--phase agent`, the agent, `--phase collect` (writes the result artifact) |
| `finish` | Exactly what `outputs`, `hooks.after`, and `approval.after` need | no | `fact run stage <id> --phase finish` |

Generated stage workflow for the sample `coder` agent on claude-code-action (illustrative; exact output is snapshot-tested):

```yaml
# Generated by fact. Do not edit; change .fact/agents/coder.md and run `fact apply`.
# fact:owned factory=acme-web stage=coder source=.fact/agents/coder.md digest=sha256:5d1e...
name: "fact · coder"

on:
  issues:
    types: [labeled]
  workflow_dispatch:
    inputs:
      item: { description: "Issue number", required: true, type: number }

permissions: {}

concurrency:
  group: fact-acme-web-item-${{ github.event.issue.number || inputs.item }}
  cancel-in-progress: false

jobs:
  prepare:
    if: github.event_name == 'workflow_dispatch' || github.event.label.name == 'fact:stage:coder'
    runs-on: ubuntu-latest
    environment: fact-agents
    timeout-minutes: 5
    permissions: { attestations: read, contents: read, id-token: write }
    outputs:
      next: ${{ steps.fact.outputs.next }}
    steps:
      - uses: liatrio-labs/fact/setup@<sha> # v0.1.0
        with: { version: 0.1.0 }
      - name: Get fact token
        run: fact run token
        env:
          FACT_BROKER_URL: https://broker.fact.liatr.io
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
      - id: fact
        run: fact run stage coder --phase prepare
        env:
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token

  agent:
    needs: prepare
    if: needs.prepare.outputs.next == 'agent'
    runs-on: ubuntu-latest
    environment: fact-agents                   # the OIDC subject names it
    timeout-minutes: 50                      # limits.timeout + 5m
    permissions: { attestations: read, contents: read, id-token: write }
    steps:
      - uses: actions/checkout@<sha>
        with: { persist-credentials: false }
      - uses: liatrio-labs/fact/setup@<sha> # v0.1.0
        with: { version: 0.1.0 }
      - name: Get fact token
        run: fact run token --read-only
        env:
          FACT_BROKER_URL: https://broker.fact.liatr.io
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
      - id: fact
        run: fact run stage coder --phase agent
        env:
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
      - id: agent
        uses: anthropics/claude-code-action@<sha> # v1
        timeout-minutes: 45                  # limits.timeout
        with:
          prompt: ${{ steps.fact.outputs.prompt }}
          github_token: ${{ github.token }}   # this job's read-only token
          allowed_bots: ${{ steps.fact.outputs.allowed_bots }}
          claude_args: ${{ steps.fact.outputs.claude_args }}  # --model, --max-turns, --max-budget-usd, --allowedTools, --json-schema
          anthropic_api_key: ${{ secrets.FACT_ANTHROPIC_API_KEY }}
      - if: always()
        run: fact run stage coder --phase collect
        env:
          FACT_AGENT_CONCLUSION: ${{ steps.agent.outputs.conclusion }}
          FACT_AGENT_OUTPUT: ${{ steps.agent.outputs.structured_output }}
      - if: always()
        uses: actions/upload-artifact@<sha>
        with: { name: fact-result, path: .fact/result/ }

  finish:
    needs: [prepare, agent]
    if: always() && needs.prepare.outputs.next != ''
    runs-on: ubuntu-latest
    environment: fact-agents
    timeout-minutes: 10
    permissions: { attestations: read, contents: read, id-token: write }
    steps:
      - uses: liatrio-labs/fact/setup@<sha> # v0.1.0
        with: { version: 0.1.0 }
      - name: Get fact token
        run: fact run token
        env:
          FACT_BROKER_URL: https://broker.fact.liatr.io
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
      - uses: actions/download-artifact@<sha>
        with: { name: fact-result, path: .fact/result/ }
        continue-on-error: true
      - run: fact run stage coder --phase finish
        env:
          FACT_TOKEN_FILE: ${{ runner.temp }}/fact-token
```

Notes on that file:

- `permissions: {}` at the top and `attestations: read`, `contents: read`, `id-token: write` on jobs in `mode: liatrio`: the job's own `GITHUB_TOKEN` is not used for writes. `attestations: read` is there for the setup step, which verifies the release attestation (it is needed when the release repository is private and does nothing on a public one). `id-token: write` lets `fact run token` (in environment `fact-agents`, restricted to the default branch) exchange the GitHub Actions OIDC JWT with the token broker ([0010](0010-github-identity-broker.md)) for a short-lived installation token of the `fact` GitHub App scoped to this repository. Writes made with that token trigger the next workflow, which writes made with `GITHUB_TOKEN` would not.
- No credential passes through a step output. Step outputs are not masked, can show in logs, and outlive the step, so `fact` never writes a token to `$GITHUB_OUTPUT` (it refuses any token-shaped value there). `fact run token` masks the token with `::add-mask::` and writes it to a `0600` file (`FACT_TOKEN_FILE=${{ runner.temp }}/fact-token`); `agent` jobs call `fact run token --read-only`, and the `claude-code-action` step uses the job's own read-only `GITHUB_TOKEN`. With `kind: actions-token`, every step uses the job's own `GITHUB_TOKEN`.
- `concurrency` serializes all work on one task across all fact workflows, without cancelling (`serialize.per_task: native`). This is the lock that makes read-modify-write of task state safe. See [0005](0005-state-and-reconcile.md#concurrency).
- The `agent` job checks out the repository without persisted credentials, so the agent can commit locally but not push. `--phase collect` writes the result document and, for `open-pr`, the agent's commits as a git bundle. The `finish` job verifies the bundle (base commit, size, no factory paths), pushes it to the `fact/` branch, and opens the pull request.
- The setup action lives in the fact repository (`liatrio-labs/fact/setup`). It downloads the exact `fact` release in the lockfile, checks its SHA-256 against the lock, and verifies the release's Sigstore signature (a GitHub artifact attestation) with `gh attestation verify`, before `fact` runs. A failed check stops the job. See [0007](0007-security.md#supply-chain-of-fact-itself). For local installs, release artifacts carry `cargo binstall` metadata, so `cargo binstall fact-cli` fetches the same signed binaries.
- No `pull_request_target`. No checkout of untrusted pull request code in any job that has secrets. `run:` hooks that run repository code check out the pull request head only in jobs without secrets.

Supported raw events for `trigger: { event: ... }` in v1: `check_suite.completed`, `pull_request.synchronize`, `pull_request_review.submitted`, `issue_comment.created`. Others are rejected by `validate` until there is a reason to add them.

## Cursor cloud agents

Adapter id `cursor`. Uses the [Cloud Agents API v1](https://cursor.com/docs/cloud-agent/api/endpoints) (public beta at the time of writing) from inside the stage job. The adapter is independent of the project tool. It needs a repository that Cursor's GitHub integration can access, which today means a GitHub repository.

| Capability | Level | How |
| --- | --- | --- |
| `provision` | not needed | API dispatch creates agents on demand. |
| `dispatch` | native | `POST /v1/agents` with `prompt.text`, `repos[0].url`, `repos[0].startingRef`, `model`, optional `env`, `mcpServers`. |
| `dispatch.idempotent` | native | Client-supplied `agentId` (`bc-<uuid>`), derived as UUIDv5 of `(repository, task, stage, attempt)`. A repeat returns `409 agent_id_conflict`, which fact treats as "already dispatched". `agentId` cannot be combined with `envVars`, so fact does not use `envVars`. |
| `status` | native | `GET /v1/agents/{id}` and `GET` on the latest run: `CREATING`, `RUNNING`, `FINISHED`, `ERROR`, `CANCELLED`, `EXPIRED`. |
| `stream` | native | Run event stream (server-sent events). Used only with `adapter.completion: poll`. |
| `cancel` | native | Cancel run endpoint. |
| `followup` | native | Follow-up endpoint on the same agent. Review loops send the review comments to the agent that wrote the code, so it keeps its context. |
| `branch.control` | native | fact creates `fact/<key>-<slug>` from the default branch first (through the repository adapter), then dispatches with `startingRef` set to it and `workOnCurrentBranch: true`. |
| `pr.open` | not used | `autoCreatePR: false`. fact's outputs step opens the pull request from the pushed branch, so the `open-pr` labels, draft setting, and checks apply. |
| `outputs.proposed` | emulated | Cursor pushes commits to the `fact/` branch fact created, with Cursor's own GitHub identity; fact cannot stop that push. Every other write is proposed in the final JSON result and applied by fact. A Cursor agent must have an `open-pr` output (`MW0411`), because it always may push its branch. |
| `limits.timeout` | emulated | fact records a deadline; reconcile cancels the run past it. |
| `limits.max-turns` | unsupported | The API has no turn limit at the time of writing. `MW0415` warns. |
| `limits.budget` | unsupported | The API reports no per-run cost at the time of writing. `MW0415` warns; factory `max-runs-per-day` still applies. |
| `structured_output` | emulated | The final message ends with a fenced JSON result (outcome, summary, proposed writes); fact validates it against the result schema generated from `outputs`. |
| `model.select` | native | `model.id`, `model.params`. |
| `secrets.inject` | native | MCP server `headers`/`env`, filled from secret refs at dispatch time. |
| `tools.restrict` | unsupported | The Cloud Agents API does not expose a tool allowlist at the time of writing. |
| `identity` | manual | Cursor pushes through its own GitHub integration, which the organization installs. fact cannot check it through the API; a clone failure at first dispatch becomes a clear error that names the fix. |
| `drift.read` | not needed | No persistent provider-side resources in API mode. |

Wiring: `apply` checks that `FACT_CURSOR_API_KEY` exists and, during `doctor`, that the key works and the model exists.

Run flow:

1. `fact run stage coder` marks the stage running (after any `approval.before` and `hooks.before` have passed), creates the branch, renders the prompt with the plan handoff, dispatches, records `agent_id` and the agent URL in the task record, comments a link, and exits. The job takes seconds, not hours.
2. Cursor works and pushes to `fact/42-...`. It opens no pull request.
3. The run finishes. The signal job learns it from the branch push (repository event) or from reconcile's status poll, records it, and re-triggers the stage workflow. The `agent` job reads the run's final message and writes the result artifact; the `finish` job opens the pull request, applies any other allowed writes, records the outcome `done`, and routes to the next stage.
4. `ERROR`, `CANCELLED`, or `EXPIRED` becomes outcome `failed` with the provider's message. A run still `RUNNING` past `limits.timeout` is cancelled and marked `failed` with reason `timeout`.

### Cursor automation mode

With `adapter.mode: automation`, a [Cursor Automation](https://cursor.com/docs/cloud-agent/automations) owns the trigger for the stage: the automation is configured in Cursor, and Cursor starts the agent when the automation's trigger fires. fact still owns the graph, the gates, and the task state. It decides when the stage may start and makes the automation's trigger fire at that moment.

```markdown
---
description: Review the pull request against the spec.
provider: cursor
adapter: { mode: automation, experimental: true }
trigger: coder.done
outputs:
  review: { max: 1 }
  comment: { max: 2 }
---
```

How a stage runs in this mode:

1. The `prepare` job runs `approval.before` and `hooks.before` as usual.
2. fact sets the stage's **run marker** on the task. On GitHub Issues it is the label `fact:run:<id>`. The automation is configured with the trigger "Issue label changed" for that label, so Cursor starts the agent. Gates are respected because the run marker is set only after they pass, and removed when the stage ends.
3. The agent works with Cursor's own GitHub identity and the tools enabled on the automation. Its prompt asks it to end with the same fenced JSON result as API mode, posted as a comment on the task (the issue).
4. The signal job sees the result comment (authored by Cursor's GitHub integration, on a task whose run marker is set), records it, and re-triggers the stage workflow. The `finish` job checks every write the agent made against `outputs`, runs `hooks.after`, and routes to the next stage. The comment must come from `cursor[bot]` or `cursor` (the logins of the integration; the list is `AUTHOR_LOGINS` in the adapter, and a live run confirms it). In this mode `prepare` sets the marker once per attempt and starts no agent job, and `finish` reads the latest such comment since the stage started, checks the digest, finds the writes by that identity (its other comments, the pull requests it opened for the task, and the labels it added, from the first 100 of each), and pauses the task on any excess. The writes in the result document are not applied again, because the agent already made them. The signal job reads comments on the task only, not on its pull request.

| Capability | Level | How |
| --- | --- | --- |
| `provision` | manual | Automations are created in Cursor. fact does not use Cursor's Terraform provider. `fact apply` prints the automation's settings to enter: name, trigger (the run marker label), repository, "Run as" a service account, and the prompt text, which is the agent file's body rendered with only static values plus a line `fact:prompt sha256:<digest>`. |
| `drift.read` | emulated | Cursor has no public API to read an automation. The agent echoes the digest in its result, as the `prompt_digest` key of the JSON block or as the `fact:prompt sha256:<hex>` line of the comment; a digest that differs from the lock, or none, fails the stage with reason `automation-stale` and names the setting to update. |
| `dispatch` | emulated | The run marker fires the automation's trigger. |
| `dispatch.idempotent` | emulated | The task record notes each run marker it set; fact never sets it twice for one attempt. |
| `status` | emulated | Completion from the result comment; reconcile fails the stage past `limits.timeout`. If the result includes the agent id, fact reads status through the Cloud Agents API. |
| `cancel` | emulated | Only when the result or a comment gave the agent id; otherwise unsupported. |
| `outputs.proposed` | unsupported | The agent writes with Cursor's identity. fact checks its writes after the fact against `outputs` (kinds, counts, labels) and pauses the task on any excess. This is why the mode needs `experimental: true` (lint `MW-S019`). |
| `limits.timeout` | emulated | Reconcile fails the stage past the deadline. |
| `limits.max-turns`, `limits.budget` | unsupported | — |
| `model.select`, `tools.restrict`, `secrets.inject` | manual | Set on the automation in Cursor. |
| `repository.remote` | native | The automation names the target repository. |
| `identity` | manual | Cursor's GitHub integration; use "Run as: service account" so runs bill to the team pool. |

The prompt body in this mode may use only static template values (`factory.*`, `stage.*`), because Cursor renders nothing per task; `MW0411` rejects others. The agent reads the task, handoffs, and pull request itself through its GitHub access. Use API mode when the stage needs fact to enforce `outputs` before the write.

## Claude Managed Agents

Adapter id `claude-managed`, and the provider `fact init` writes by default. Each stage runs as a [Claude Managed Agents](https://platform.claude.com/docs/en/managed-agents/overview) session on Anthropic's platform. The agent job starts the session, follows it, and writes the result artifact; it never gives the agent a token that can write to GitHub. The `finish` job makes every write with the factory's token, as for the other adapters.

The API calls send `anthropic-version: 2026-10-21` and `anthropic-beta: managed-agents-2026-04-01`.

### Resources that `fact apply` owns

`fact plan` compares these with the files and `fact apply` makes them. The ids that Anthropic gives go in the inventory (`refs/fact/inventory`), never in the lock. Each resource carries `metadata.fact_factory`, so a resource that fact made but the inventory lost is reclaimed, not duplicated.

| Address | What it is |
| --- | --- |
| `claude-managed.agent.<stage>` | One agent for each `claude-managed` stage, named `fact-<factory>-<stage>`. It holds the model (`sonnet` and `opus` map to the current Claude models), a system prompt built from the stage's `description` and `intent`, and the prebuilt toolset `agent_toolset_20260401` with every tool off except the ones the stage may use. The enabled tools run with `always_allow`, so a session never waits for a confirmation that no one will give. |
| `claude-managed.environment.fact-<factory>` | One cloud environment for the factory's sessions, with limited networking that reaches the package registries and nothing else. No MCP servers. |
| `github.environment.fact-agents` | The GitHub deployment environment that the agent jobs run in. The OIDC subject names it, so a federation rule can trust only these jobs. The name is `identities.anthropic.environment`. |
| `github.variable.ANTHROPIC_FEDERATION_RULE_ID`, `github.variable.ANTHROPIC_ORGANIZATION_ID` | The Actions variables that the agent jobs read, set from `identities.anthropic` in `_factory.md` ([0006](0006-identity-and-secrets.md#claude-managed-agents)). `ANTHROPIC_WORKSPACE_ID` and `ANTHROPIC_SERVICE_ACCOUNT_ID` are added when the factory sets `workspace` or `service-account`. |

Tools: a stage without an `open-pr` output is read-only. It gets `read`, `glob`, and `grep`, and its `tools` may only narrow that list. A stage with `open-pr` may also get `bash`, `write`, `edit`, and `multiedit`. The web tools are never enabled. `validate` rejects a `tools` entry outside these sets.

A change that fact cannot read (no Anthropic credential on the laptop) is `blocked` in the plan, with the reason. A drifted agent is updated in place with its current `version`. A stage that leaves `claude-managed` has its agent archived while another stage still uses it.

### Authentication

In GitHub Actions the agent job authenticates with workload identity federation; there is no Anthropic API key in the repository or in CI. The job has `permissions: id-token: write` and `environment: fact-agents`. It asks GitHub for an OIDC token with the audience `https://api.anthropic.com`, writes it to `$RUNNER_TEMP/fact-anthropic-identity.jwt` with mode `0600`, and exchanges it at `POST /v1/oauth/token` (grant `urn:ietf:params:oauth:grant-type:jwt-bearer`) for a short-lived access token, using `ANTHROPIC_FEDERATION_RULE_ID` and `ANTHROPIC_ORGANIZATION_ID`. Neither token is printed or written to a step output.

The federation issuer and rule are created by a person in the Claude Console, which makes `identity` a `manual` capability. `fact plan` (when the variables are missing) and `fact doctor` print them:

```json
{ "name": "github-actions", "issuer_url": "https://token.actions.githubusercontent.com", "jwks": { "type": "discovery" } }
```

```json
{
  "name": "fact-<owner>-<repo>",
  "issuer_id": "fdis_...",
  "match": {
    "subject_prefix": "repo:<owner>/<repo>:environment:fact-agents",
    "audience": "https://api.anthropic.com",
    "claims": { "repository_owner": "<owner>" }
  },
  "target": { "type": "service_account", "service_account_id": "svac_..." },
  "workspace_id": "wrkspc_...",
  "oauth_scope": "workspace:developer",
  "token_lifetime_seconds": 3600
}
```

On a laptop, `fact plan`, `fact apply`, and `fact doctor` use the first of: `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, a federation rule with `ANTHROPIC_IDENTITY_TOKEN_FILE` or `ANTHROPIC_IDENTITY_TOKEN`, or the `ant` CLI login (`ant auth login`, read from the active profile). A local key stays on the laptop.

### Capabilities

| Capability | Level | How |
| --- | --- | --- |
| `provision` | native | `fact apply` creates, updates, and archives the agents and the environment. |
| `drift.read` | native | `fact plan` lists the factory's agents and environment and compares their fields. |
| `dispatch` | native | `POST /v1/sessions` with the stage's agent, the factory's environment, a `github_repository` resource, and the rendered prompt as the first `user.message`, so the session runs as soon as it exists. |
| `dispatch.idempotent` | unsupported | The API takes no idempotency key. The per-task concurrency group and the task record stop a second attempt; `metadata` carries the factory, stage, task, and attempt, so a stray session can be found in the Console. |
| `status` | native | The session's events: idle with `end_turn` is finished, `budget_reached` stops for the budget, `requires_action` and termination fail. |
| `stream` | native | fact lists the session's events every 5 seconds and prints each new one to the job log, with secrets removed. It lists instead of streaming because the stream delivers only events after it opens. |
| `cancel` | native | `user.interrupt` stops the turn; the session is archived when the run ends. |
| `followup` | emulated | A new session with the previous handoff and review comments in context. |
| `branch.control` | native | The resource checks out the stage's `fact/` branch when it exists, else the default branch. |
| `pr.open` | not used | The coder returns its changes as `files` in the result; fact's outputs step commits them and opens the pull request, so `draft` and the labels apply. |
| `outputs.proposed` | emulated | The session clones with a read-only installation token and has no way to push. Every write is proposed in the fenced JSON result and applied by fact. |
| `limits.timeout` | emulated | The job's `timeout-minutes`, and fact interrupts the session at the deadline. |
| `limits.max-turns` | unsupported | The API has no turn limit. `MW0415` warns. |
| `limits.budget` | native | The session's `budget.max_list_cost`, in US cents. A session that reaches it fails with reason `budget`. |
| `structured_output` | emulated | The last agent message ends with a fenced JSON result; fact validates it against the result schema generated from `outputs`. |
| `model.select` | native | The agent's `model`. |
| `secrets.inject` | unsupported | The sessions get no secrets beyond the read-only clone token. |
| `tools.restrict` | native | The toolset's per-tool `enabled`, from `tools`. |
| `identity` | manual | The federation issuer and rule in the Claude Console; see above. |

## Claude Code Action

Adapter id `claude-code-action`. Runs [`anthropics/claude-code-action`](https://github.com/anthropics/claude-code-action) as a step in the stage job. It is tied to the GitHub adapters: it needs `events: github-actions` and `repository: github`. The run is synchronous: when the step ends, the stage has its result.

| Capability | Level | How |
| --- | --- | --- |
| `provision` | not needed | The action is referenced by commit SHA in the generated workflow. |
| `dispatch` | native | An Actions step with inputs computed by `fact run stage <id> --phase prepare`. |
| `dispatch.idempotent` | emulated | Per-task concurrency group plus the task record: `prepare` refuses to start an attempt the record already shows as finished. |
| `status` | native | The step's own result and the action's `conclusion` output. |
| `stream` | native | The Actions log. |
| `cancel` | native | Cancelling the workflow run. |
| `followup` | emulated | A new attempt with the previous handoff and review comments in context. |
| `branch.control` | native | `branch_prefix` / `branch_name_template` and `base_branch` inputs. |
| `pr.open` | not used | fact's outputs step opens the pull request. |
| `outputs.proposed` | native | The action gets a read-only token and a checkout without push credentials. Writes are proposed in the structured output; commits travel as a git bundle. |
| `limits.timeout` | native | Step and job `timeout-minutes`. |
| `limits.max-turns` | native | `--max-turns` in `claude_args`. |
| `limits.budget` | native | `--max-budget-usd` in `claude_args`. Claude Code checks it against its own cost estimate, and spend can pass the cap a little, so fact also records the reported cost. |
| `structured_output` | native | `--json-schema` with the result schema generated from `outputs`; the action's `structured_output` output, validated again by fact. |
| `model.select` | native | `claude_args: --model <id>`. |
| `secrets.inject` | native | Step `env` from secret refs; only the secrets the stage lists. |
| `tools.restrict` | native | `tools` maps to `--allowedTools` in `claude_args`. |
| `identity` | native | Uses the token fact passes, so it acts as the factory app. |
| `drift.read` | not needed | — |

The generated steps are the `agent` job in the [GitHub Actions sample](#github-actions-event-adapter). It is still a thin workflow: every input value comes from `fact`; the YAML only connects outputs to inputs. `--phase agent` writes the minted token with `::add-mask::` before setting it as an output, and turns off the action's own progress comments, which the read-only token could not post anyway.

Bot actors: claude-code-action refuses to run when the triggering actor is a bot, unless the bot is listed in `allowed_bots`. Stage labels are applied by the factory app, so the actor is `<app-slug>[bot]`. `prepare` sets `allowed_bots` to exactly that one name. fact never generates `allowed_bots: "*"` (lint `MW-S003`), because on public repositories any external app could then start the action with a prompt it controls.

Token: fact passes its own read-only installation token as `github_token`, and the action uses no other GitHub identity. Writes appear as the factory app because the `finish` job applies them. The Claude GitHub App is not required.

## Claude cloud scheduled tasks (experimental)

Status: not in v0.1. This section is a design for a later, experimental adapter; no v0.1 slice builds it ([roadmap](../roadmap.md#next-after-v01)).

Adapter id `claude-cloud`. Fires a Claude Code [cloud scheduled task](https://code.claude.com/docs/en/routines) (earlier called a routine) through its [API trigger](https://platform.claude.com/docs/en/api/claude-code/routines-fire). Use it when a team wants Claude to run on Anthropic's infrastructure with its own repository connectors, not on the team's job runners.

| Capability | Level | How |
| --- | --- | --- |
| `provision` | manual | Routines and their API tokens can only be created in the Claude web UI. The token is shown once. `apply` prints the steps, then waits until `FACT_CLAUDE_ROUTINE_ID` (variable) and `FACT_CLAUDE_ROUTINE_TOKEN` (secret) exist. |
| `dispatch` | native | `POST https://api.anthropic.com/v1/claude_code/routines/{id}/fire` with the rendered prompt as `text`. Returns a session id and URL. The endpoint is experimental. |
| `dispatch.idempotent` | emulated | The task record is checked and updated before firing; a retried job does not fire twice for the same attempt. |
| `status` | emulated | The token has no read access. Completion comes from repository events (the pull request or comment the session creates). Reconcile marks a stage `failed` with reason `timeout` when nothing arrives. |
| `cancel` | unsupported | — |
| `followup` | emulated | A new fire with the review comments in context. |
| `branch.control` | emulated | Prompt instructions only. The branch prefix check in `completion_from_event` rejects pull requests from other branches. |
| `pr.open` | native | The session opens the pull request through the Claude GitHub App. |
| `outputs.proposed` | unsupported | The session writes directly with the Claude GitHub App. fact checks its writes after the fact against `outputs` (kinds, counts, labels) and pauses the task on any excess. This is why the adapter needs `experimental: true`. |
| `limits.timeout` | emulated | Reconcile marks the stage `failed` past the deadline; the session itself cannot be cancelled. |
| `limits.max-turns`, `limits.budget` | unsupported | — |
| `structured_output` | emulated | Fenced JSON in the session's comment, validated by fact. |
| `model.select` | manual | Set on the routine in the UI. |
| `secrets.inject` | manual | Routine connectors, configured in the UI. |
| `tools.restrict` | manual | Set on the routine in the UI. |
| `identity` | manual | The Claude GitHub App, installed by the organization. |
| `drift.read` | unsupported | — |

Limits to surface in `plan` and `doctor`: 30 fires per hour per routine (shared with manual runs), hourly caps on GitHub-triggered sessions, and the experimental API status. `validate` requires `experimental: true` on the agent to acknowledge them.

## Completion

How fact learns that an agent stage finished:

| `adapter.completion` | Behaviour | Cost |
| --- | --- | --- |
| `event` (default) | The stage job dispatches and exits. An event from the repository or project tool adapter (pull request opened, comment posted) completes the stage. Reconcile handles failures and timeouts. | Seconds of runner time per stage. Failure detection waits up to the reconcile interval. |
| `poll` | The stage job dispatches and follows the run (stream or poll) until it ends or the job's timeout. | Runner minutes for the whole run. Faster failure detection. Works without `events.push`. |

Synchronous adapters (claude-code-action) are always complete when the step ends; the setting does not apply.

## Later adapters

Notes for design, not v1.

- **Linear project tool.** Tasks are Linear issues; the stage marker is a workflow state or label; handoffs are comments; intake is a state or label change with a permission check on the actor. The task record needs a factory-only location (candidates: an attachment with metadata, or a factory-authored comment). **Deferred past v0.1 (Q-LINEAR-EVENTS, on the roadmap):** Linear sends webhooks, and fact has no server to receive them. Candidates: `events.push: emulated` through scheduled polling in `fact reconcile` (simple, adds intake latency), or a vendor-side automation that calls the event source's dispatch API (for GitHub Actions, `workflow_dispatch`).
- **Jira project tool.** Tasks are Jira issues; the stage marker is a status or label; handoffs are comments. Jira issue entity properties are a candidate for the task record (hidden JSON on the issue). Events have the same no-server question as Linear; Jira Automation rules that call a dispatch API are a candidate. **Deferred past v0.1 (Q-JIRA, on the roadmap):** needs an adapter spec.
- **GitLab repository and GitLab CI events.** Merge requests map to pull requests. GitLab CI pipelines triggered by pipeline triggers or schedules map to `run.on_event` and `run.schedule`. Needs its own identity design (project or group access tokens, or a GitLab application).
- **Devin.** [Devin Automations](https://docs.devin.ai/product-guides/automations) have triggers, conditions, and actions, an API (`POST /api/v3/organizations/automations`), and a Terraform provider. A Devin adapter could dispatch sessions from a stage job (like Cursor) or use a Devin automation as the trigger (like [Cursor automation mode](#cursor-automation-mode)).
- **Copilot coding agent.** Assign an issue to `copilot-swe-agent[bot]` with an optional `agent_assignment` (base branch, custom instructions, model). The [agent tasks API and assignment](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/cloud-agent/use-cloud-agent-via-the-api) accept only user-to-server tokens, not GitHub App installation tokens. The factory app cannot dispatch Copilot by itself; the adapter needs a user token stored as a secret (a weaker identity model) or a GitHub App user-to-server token. This needs its own design. **Deferred past v0.1 (Q-COPILOT-IDENTITY, on the roadmap).**
- **Vercel boards.** Placeholder until the surface is public and stable.
