# 0004: Providers

- Status: Draft
- Applies to: v0.1

A provider is an adapter between millwright's model (items, stages, handoffs, agents) and one vendor surface. There are three roles:

| Role | Question it answers | v1 | Later |
| --- | --- | --- | --- |
| Coordination | Where do items live, and how is the stage marked? | GitHub Issues (+ Projects v2) | Linear, Vercel boards |
| Event | What runs a stage when something happens? | GitHub Actions | — |
| Agent | Who does the work in an agent stage? | Cursor cloud agents, Claude (claude-code-action), Claude cloud scheduled tasks (experimental) | Devin, Copilot coding agent, Codex, others |

## Capability contract

Vendors expose very different surfaces. Some have a full API. Some have an API for running but not for creating. Some are UI-only. Rather than pretend they are equal, every adapter declares a level for every capability it is asked about:

| Level | Meaning | What mw does |
| --- | --- | --- |
| `native` | The vendor API does it directly. | Calls it. |
| `emulated` | No direct API, but mw gets the same effect from other primitives (GitHub events, polling, prompt instructions, state comments). | Uses the emulation. `plan` and `doctor` show it, with the known gap. |
| `manual` | Only a person can do it, usually in a vendor UI. mw can check the result. | Prints exact steps, waits or blocks, then verifies. Exit code `7` while unfinished. |
| `unsupported` | Not possible with this provider. | `validate` fails if the config needs it, naming a provider that supports it. |

This extends the native/emulated/unsupported contract from [OpenAgentPack](https://github.com/modelstudioai/OpenAgentPack/blob/main/docs/reference/providers.zh-CN.md) with a `manual` level, because several agent vendors put setup steps (creating a routine, generating a token, enabling an integration) behind a UI. A `manual` capability is still verifiable, which keeps `plan` honest.

Capabilities (v1 list; adapters may add more):

| Capability | Meaning |
| --- | --- |
| `provision` | Create or update the provider-side resource the stage needs (for example, a saved routine). Many providers need none. |
| `dispatch` | Start a run with a prompt and repository context. |
| `dispatch.idempotent` | Dispatching twice with the same key starts one run. |
| `status` | Read whether a run is active, finished, or failed. |
| `stream` | Follow a run's progress while it runs. |
| `cancel` | Stop a run. |
| `followup` | Send more instructions to the same run or agent (used by review loops). |
| `branch.control` | Choose the branch the agent pushes to. |
| `pr.open` | The provider opens the pull request. |
| `structured_output` | The run returns data validated against a JSON Schema. |
| `model.select` | Choose the model per stage. |
| `secrets.inject` | Pass per-run environment variables or MCP credentials. |
| `drift.read` | Read back provider-side configuration to compare with desired state. |

## Rust traits (sketch)

The exact signatures will change during implementation. The shape is fixed: providers are pure planners plus effectful executors, and every effect goes through a context that records it.

```rust
/// Common to all providers.
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn role(&self) -> Role;
    /// Static declaration. Shown by `mw doctor` and used by `mw validate`.
    fn capabilities(&self) -> &CapabilitySet;
    /// Validate provider-specific config. Offline. Returns diagnostics with spans.
    fn validate(&self, cfg: &ProviderConfig, factory: &Factory) -> Vec<Diagnostic>;
}

/// Deploy time: plan/apply of provider-side resources.
pub trait Reconcile: Provider {
    /// Resources this provider wants, derived from the factory. Pure.
    fn desired(&self, factory: &Factory) -> Result<Vec<Resource>, ProviderError>;
    /// Read actual state for those resources and for anything in the inventory.
    async fn observe(&self, cx: &ObserveCx, want: &[Resource]) -> Result<Observed, ProviderError>;
    /// Pure diff. The default implementation compares normalized fields.
    fn diff(&self, want: &[Resource], have: &Observed, inv: &Inventory) -> Vec<Change> { /* ... */ }
    /// Apply one change. Must be idempotent: applying an already-applied change is a no-op.
    async fn apply(&self, cx: &ApplyCx, change: &Change) -> Result<Applied, ProviderError>;
}

/// Run time: agent stages.
pub trait AgentProvider: Provider {
    /// Prepare everything that does not need the vendor: prompt, context, branch, idempotency key.
    fn prepare(&self, stage: &AgentStage, item: &ItemContext) -> Result<Dispatch, ProviderError>;
    async fn dispatch(&self, cx: &RunCx, d: &Dispatch) -> Result<RunRef, ProviderError>;
    async fn status(&self, cx: &RunCx, run: &RunRef) -> Result<RunStatus, ProviderError>;
    async fn cancel(&self, cx: &RunCx, run: &RunRef) -> Result<(), ProviderError>;
    async fn followup(&self, cx: &RunCx, run: &RunRef, msg: &Prompt) -> Result<RunRef, ProviderError>;
    /// Map a GitHub event to a completion of a run this provider started, if it is one.
    fn completion_from_event(&self, ev: &GithubEvent, state: &ItemState) -> Option<Completion>;
}

/// Coordination: where items and markers live.
pub trait CoordinationProvider: Provider {
    async fn item(&self, cx: &RunCx, id: ItemId) -> Result<Item, ProviderError>;
    async fn set_stage(&self, cx: &RunCx, id: ItemId, stage: StageMarker) -> Result<(), ProviderError>;
    async fn post_handoff(&self, cx: &RunCx, id: ItemId, h: &Handoff) -> Result<CommentRef, ProviderError>;
    async fn state(&self, cx: &RunCx, id: ItemId) -> Result<ItemState, ProviderError>;
    async fn write_state(&self, cx: &RunCx, id: ItemId, s: &ItemState) -> Result<(), ProviderError>;
    async fn in_flight(&self, cx: &RunCx) -> Result<Vec<ItemSummary>, ProviderError>;
}

/// Event: renders the triggers that run stages.
pub trait EventProvider: Provider {
    /// Pure. Produces files with ownership headers. Same input, byte-identical output.
    fn render(&self, factory: &Factory, lock: &Lock) -> Result<Vec<GeneratedFile>, ProviderError>;
}
```

Rules for adapter code:

- `desired`, `diff`, `prepare`, `render`, and `completion_from_event` are pure and snapshot-tested.
- All HTTP goes through one client per vendor with retries (exponential backoff with jitter on 429/5xx, honouring `Retry-After`), timeouts, and redaction of credentials in logs and errors.
- Every effect is recorded in the context (`ApplyCx`, `RunCx`). `--dry-run` swaps the recorder for one that prints and does nothing.
- Adapters are compiled in. There is no plugin loading in v0.1. **OPEN (Q-PLUGINS):** whether third parties can add providers (WASM component, subprocess protocol, or only upstream contributions).

## GitHub coordination provider

Items are GitHub issues. A PR belongs to an item when its head branch matches the stage's `branch` template (default `mw/<number>-<slug>`) and its body contains the item marker `<!-- mw:item 42 -->`. mw adds the marker and a `Closes #42` line if the agent did not.

| Capability | Level | How |
| --- | --- | --- |
| Stage marker (labels) | native | Labels with the `mw:` prefix. |
| Stage marker (Projects v2 field) | native | GraphQL `updateProjectV2ItemFieldValue` on a single-select field. Organization projects only in v1 (**OPEN Q-PROJECTS-USER**). |
| Handoffs | native | Issue comments with a hidden marker `<!-- mw:handoff stage=plan attempt=1 -->`. |
| Item state | native | One factory-authored comment per item with a hidden JSON block. See [0005](0005-state-and-reconcile.md#item-state-comment). |
| In-flight listing | native | Search API: `repo:acme/web is:open label:mw:running,mw:waiting,mw:failed` plus the stage labels. |
| Comment filtering | native | `author_association` on each comment. |
| Labeler permission check | native | `GET /repos/{o}/{r}/collaborators/{user}/permission` for the `sender` of a `labeled` event. |

Why the labeler check matters: GitHub sends a `labeled` event for labels attached when an issue is created, and issue templates can attach labels for anyone who opens an issue. Without the check, any stranger could start the factory by using a template. (The eve software factory template documents and handles the same case.)

## GitHub Actions event provider

mw generates these workflows. They are committed. Each starts with an ownership header.

| File | Triggers | Job does |
| --- | --- | --- |
| `mw-signal.yml` | `issues: [labeled, unlabeled, closed, reopened]`, `issue_comment: [created]`, `pull_request: [opened, reopened, synchronize, ready_for_review, closed]`, `pull_request_review: [submitted]`, `check_suite: [completed]` | Two jobs. `resolve` runs `mw run signal --resolve` and outputs the item number (or nothing, and the run ends). `handle` runs `mw run signal` under the item's concurrency group: intake, completions of async stages, human-stage signals, comment commands, manual label moves. |
| `mw-stage-<id>.yml` (one per stage) | `issues: [labeled]` filtered to `mw:stage:<id>`, plus `workflow_dispatch` with an `item` input | `mw run stage <id>`. |
| `mw-reconcile.yml` | `schedule` (from `events.reconcile_every`), `workflow_dispatch` | `mw reconcile`. |

Stage labels live on the issue (the item), never on its PR, even for PR-scoped stages. The stage reads the linked PR from the item state. This keeps one place to look for an item's stage, and it lets every stage workflow key its concurrency group on the issue number straight from the event.

Events about a PR (opened, review submitted, check suite) do not carry the issue number in a form an Actions expression can extract. So `mw-signal.yml` resolves the item first, then takes the lock with a job-level concurrency group that reads the first job's output:

```yaml
jobs:
  resolve:
    runs-on: ubuntu-latest
    permissions: { contents: read }
    outputs:
      item: ${{ steps.r.outputs.item }}
    steps:
      - uses: liatrio-labs/millwright/setup@<sha> # v0.1.0
        with: { version: 0.1.0, sha256: 9f2c... }
      - id: r
        run: mw run signal --resolve
        env:
          MW_APP_ID: ${{ vars.MW_APP_ID }}
          MW_APP_PRIVATE_KEY: ${{ secrets.MW_APP_PRIVATE_KEY }}
  handle:
    needs: resolve
    if: needs.resolve.outputs.item != ''
    concurrency:
      group: mw-acme-web-item-${{ needs.resolve.outputs.item }}
      cancel-in-progress: false
    runs-on: ubuntu-latest
    permissions: { contents: read }
    steps:
      - uses: liatrio-labs/millwright/setup@<sha> # v0.1.0
        with: { version: 0.1.0, sha256: 9f2c... }
      - run: mw run signal --item ${{ needs.resolve.outputs.item }}
        env:
          MW_APP_ID: ${{ vars.MW_APP_ID }}
          MW_APP_PRIVATE_KEY: ${{ secrets.MW_APP_PRIVATE_KEY }}
```

The `item` output is a number produced by `mw`, so passing it on the command line is safe.

Why one workflow per stage: each stage gets only its own permissions and secrets. The review job never sees the Cursor key; the plan job never gets `contents: write`. The Actions UI also shows "mw · code" runs separately, which makes failures easy to find. The job-level `if:` filters are generated by mw from the stage id; they only skip obvious non-matches to save runner minutes, and `mw run` re-checks everything.

Generated stage workflow for a Cursor stage (illustrative; exact output is snapshot-tested):

```yaml
# Generated by millwright. Do not edit; change millwright.yaml and run `mw apply`.
# mw:owned factory=acme-web stage=code digest=sha256:5d1e...
name: "mw · code"

on:
  issues:
    types: [labeled]
  workflow_dispatch:
    inputs:
      item: { description: "Issue number", required: true, type: number }

permissions: {}

concurrency:
  group: mw-acme-web-item-${{ github.event.issue.number || inputs.item }}
  cancel-in-progress: false

jobs:
  run:
    if: github.event_name == 'workflow_dispatch' || github.event.label.name == 'mw:stage:code'
    runs-on: ubuntu-latest
    timeout-minutes: 15
    permissions:
      contents: read
    steps:
      - uses: liatrio-labs/millwright/setup@<sha> # v0.1.0
        with:
          version: 0.1.0
          sha256: 9f2c...
      - run: mw run stage code
        env:
          MW_APP_ID: ${{ vars.MW_APP_ID }}
          MW_APP_PRIVATE_KEY: ${{ secrets.MW_APP_PRIVATE_KEY }}
          MW_CURSOR_API_KEY: ${{ secrets.MW_CURSOR_API_KEY }}
```

Notes on that file:

- `permissions: {}` at the top and minimal job permissions: the job's own `GITHUB_TOKEN` is not used for writes. mw mints a short-lived installation token for the factory app, scoped to this repository and to the permissions this stage needs (installation tokens accept a `permissions` subset and a `repositories` list). Writes made with that token trigger the next workflow, which writes made with `GITHUB_TOKEN` would not.
- `concurrency` serializes all work on one item across all mw workflows, without cancelling. This is the lock that makes read-modify-write of item state safe. See [0005](0005-state-and-reconcile.md#concurrency).
- The `setup` action downloads the exact `mw` release in the lockfile and verifies its checksum. **OPEN (Q-SETUP-ACTION):** ship it from this repository (`liatrio-labs/millwright/setup`) or a separate `setup-mw` repository; and whether to also support `cargo binstall`.
- No `pull_request_target`. No checkout of untrusted PR code in any job that has secrets. Deterministic stages that run repository code check out the PR head only in jobs without secrets.

Supported raw events for `when: { event: ... }` in v1: `check_suite.completed`, `pull_request.synchronize`, `pull_request_review.submitted`, `issue_comment.created`. Others are rejected by `validate` until there is a reason to add them.

## Cursor cloud agents

Adapter id `cursor`. Uses the [Cloud Agents API v1](https://cursor.com/docs/cloud-agent/api/endpoints) (public beta at the time of writing) from inside the stage job.

| Capability | Level | How |
| --- | --- | --- |
| `provision` | not needed | API dispatch creates agents on demand. |
| `dispatch` | native | `POST /v1/agents` with `prompt.text`, `repos[0].url`, `repos[0].startingRef`, `model`, optional `env`, `mcpServers`. |
| `dispatch.idempotent` | native | Client-supplied `agentId` (`bc-<uuid>`), derived as UUIDv5 of `(repository, item, stage, attempt)`. A repeat returns `409 agent_id_conflict`, which mw treats as "already dispatched". `agentId` cannot be combined with `envVars`, so mw does not use `envVars`. |
| `status` | native | `GET /v1/agents/{id}` and `GET` on the latest run: `CREATING`, `RUNNING`, `FINISHED`, `ERROR`, `CANCELLED`, `EXPIRED`. |
| `stream` | native | Run event stream (server-sent events). Used only with `completion: poll`. |
| `cancel` | native | Cancel run endpoint. |
| `followup` | native | Follow-up endpoint on the same agent. Review loops send the review comments to the agent that wrote the code, so it keeps its context. |
| `branch.control` | native | mw creates `mw/<n>-<slug>` from the default branch first, then dispatches with `startingRef` set to it and `workOnCurrentBranch: true`. |
| `pr.open` | native | `autoCreatePR: true`. Cursor opens the PR when the run finishes. Verify in the Cursor slice that the PR base is the default branch when `workOnCurrentBranch` is set; if not, mw opens the PR itself (see Q-PR-AUTHOR). |
| `structured_output` | emulated | Prompt asks for a fenced JSON block; mw validates it against the prompt's `output.schema`. |
| `model.select` | native | `model.id`, `model.params`. |
| `secrets.inject` | native | MCP server `headers`/`env`, filled from secret refs at dispatch time. |
| `drift.read` | not needed | No persistent provider-side resources in API mode. |

Wiring: `apply` checks that `MW_CURSOR_API_KEY` exists and, during `doctor`, that the key works and the model exists. The Cursor GitHub integration must have access to the repository so the agent can clone and push; mw cannot check that through the API, so it is `manual` with a verification at first dispatch (a clone failure becomes a clear error that names the fix).

Run flow:

1. `mw run stage code` marks the stage running, creates the branch, renders the prompt with the plan handoff, dispatches, records `agent_id` and the agent URL in the item state, comments a link, and exits. The job takes seconds, not hours.
2. Cursor works, pushes to `mw/42-...`, and opens the PR.
3. `pull_request.opened` runs `mw-signal.yml`. `completion_from_event` matches the branch to the item and the stage. mw links the PR, records the outcome `success`, and routes to the next stage.
4. If no PR appears, `mw reconcile` polls the run status. `ERROR`, `CANCELLED`, or `EXPIRED` becomes outcome `failure` with the provider's message. A run still `RUNNING` past `timeout` is cancelled and marked `failure` with reason `timeout`.

Alternative considered: manage a Cursor Automation per stage (the [Cursor Terraform provider](https://registry.terraform.io/providers/cursor/cursor/latest/docs/resources/platform_workflow) shows the shape: prompt, triggers such as `git_label`, actions, scope). That moves triggering into Cursor and out of GitHub Actions, which splits the pipeline across two systems and breaks "thin workflows, all logic in mw". It also uses a Connect RPC API that is not documented as public REST. **OPEN (Q-CURSOR-AUTOMATIONS):** offer an "automation mode" later for teams that want Cursor to own the trigger.

## Claude Code Action

Adapter id `claude-code-action`. Runs [`anthropics/claude-code-action`](https://github.com/anthropics/claude-code-action) as a step in the stage job. The run is synchronous: when the step ends, the stage has its result.

| Capability | Level | How |
| --- | --- | --- |
| `provision` | not needed | The action is referenced by commit SHA in the generated workflow. |
| `dispatch` | native | An Actions step with inputs computed by `mw run stage <id> --phase prepare`. |
| `dispatch.idempotent` | emulated | Per-item concurrency group plus the item state: `prepare` refuses to start an attempt the state already records as finished. |
| `status` | native | The step's own result and the action's `conclusion` output. |
| `stream` | native | The Actions log. |
| `cancel` | native | Cancelling the workflow run. |
| `followup` | emulated | A new attempt with the previous handoff and review comments in context. |
| `branch.control` | native | `branch_prefix` / `branch_name_template` and `base_branch` inputs. |
| `pr.open` | emulated | mw opens the PR from the pushed branch in `--phase finish`, with the item marker. |
| `structured_output` | native | `structured_output` output, validated again by mw. |
| `model.select` | native | `claude_args: --model <id>`. |
| `secrets.inject` | native | Step `env` from secret refs; only the secrets the stage lists. |
| `drift.read` | not needed | — |

Generated steps for an agent stage using this adapter:

```yaml
    steps:
      - uses: liatrio-labs/millwright/setup@<sha> # v0.1.0
        with: { version: 0.1.0, sha256: 9f2c... }
      - id: mw
        run: mw run stage review --phase prepare
        env:
          MW_APP_ID: ${{ vars.MW_APP_ID }}
          MW_APP_PRIVATE_KEY: ${{ secrets.MW_APP_PRIVATE_KEY }}
      - id: agent
        uses: anthropics/claude-code-action@<sha> # v1
        with:
          prompt: ${{ steps.mw.outputs.prompt }}
          github_token: ${{ steps.mw.outputs.token }}
          allowed_bots: ${{ steps.mw.outputs.allowed_bots }}
          claude_args: ${{ steps.mw.outputs.claude_args }}
          anthropic_api_key: ${{ secrets.MW_ANTHROPIC_API_KEY }}
      - if: always()
        run: mw run stage review --phase finish
        env:
          MW_APP_ID: ${{ vars.MW_APP_ID }}
          MW_APP_PRIVATE_KEY: ${{ secrets.MW_APP_PRIVATE_KEY }}
          MW_AGENT_CONCLUSION: ${{ steps.agent.outputs.conclusion }}
          MW_AGENT_OUTPUT: ${{ steps.agent.outputs.structured_output }}
```

This is still a thin workflow: every input value comes from `mw`; the YAML only connects outputs to inputs. `prepare` writes the minted token with `::add-mask::` before setting it as an output.

Bot actors: claude-code-action refuses to run when the triggering actor is a bot, unless the bot is listed in `allowed_bots`. Stage labels are applied by the factory app, so the actor is `<app-slug>[bot]`. `prepare` sets `allowed_bots` to exactly that one name. mw never generates `allowed_bots: "*"` (lint `MW-S003`), because on public repositories any external app could then start the action with a prompt it controls.

Token: mw passes its own scoped installation token as `github_token`, so comments appear as the factory app, and the action uses no other GitHub identity. The Claude GitHub App is not required.

## Claude cloud scheduled tasks (experimental)

Adapter id `claude-cloud`. Fires a Claude Code [cloud scheduled task](https://code.claude.com/docs/en/routines) (earlier called a routine) through its [API trigger](https://platform.claude.com/docs/en/api/claude-code/routines-fire). Use it when a team wants Claude to run on Anthropic's infrastructure with its own repository connectors, not on an Actions runner.

| Capability | Level | How |
| --- | --- | --- |
| `provision` | manual | Routines and their API tokens can only be created in the Claude web UI. The token is shown once. `apply` prints the steps, then waits until `MW_CLAUDE_ROUTINE_ID` (variable) and `MW_CLAUDE_ROUTINE_TOKEN` (secret) exist. |
| `dispatch` | native | `POST https://api.anthropic.com/v1/claude_code/routines/{id}/fire` with the rendered prompt as `text`. Returns a session id and URL. The endpoint is experimental. |
| `dispatch.idempotent` | emulated | Item state is checked and updated before firing; a retried job does not fire twice for the same attempt. |
| `status` | emulated | The token has no read access. Completion comes from GitHub events (the PR or comment the session creates). Reconcile marks a stage `failure` with reason `timeout` when nothing arrives. |
| `cancel` | unsupported | — |
| `followup` | emulated | A new fire with the review comments in context. |
| `branch.control` | emulated | Prompt instructions only. The branch prefix check in `completion_from_event` rejects PRs from other branches. |
| `pr.open` | native | The session opens the PR through the Claude GitHub App. |
| `structured_output` | emulated | Fenced JSON in the session's comment, validated by mw. |
| `model.select` | manual | Set on the routine in the UI. |
| `secrets.inject` | manual | Routine connectors, configured in the UI. |
| `drift.read` | unsupported | — |

Limits to surface in `plan` and `doctor`: 30 fires per hour per routine (shared with manual runs), hourly caps on GitHub-triggered sessions, and the experimental API status. `validate` requires `experimental: true` on the agent to acknowledge them.

## Completion

How mw learns that an agent stage finished:

| `completion` | Behaviour | Cost |
| --- | --- | --- |
| `event` (default) | The stage job dispatches and exits. A GitHub event (PR opened, comment posted) completes the stage. Reconcile handles failures and timeouts. | Seconds of runner time per stage. Failure detection waits up to `reconcile_every`. |
| `poll` | The stage job dispatches and follows the run (stream or poll) until it ends or the job's timeout. | Runner minutes for the whole run. Faster failure detection. |

Synchronous providers (claude-code-action) are always complete when the step ends; the setting does not apply.

## Later providers (notes for design, not v1)

- **Devin.** [Devin Automations](https://docs.devin.ai/product-guides/automations) have triggers, conditions, and actions, an API (`POST /api/v3/organizations/automations`), and a Terraform provider. A Devin adapter could dispatch sessions from Actions (like Cursor) or provision an automation (like the Cursor automation mode question).
- **Copilot coding agent.** Assign an issue to `copilot-swe-agent[bot]` with an optional `agent_assignment` (base branch, custom instructions, model). The [agent tasks API and assignment](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/cloud-agent/use-cloud-agent-via-the-api) accept only user-to-server tokens, not GitHub App installation tokens. The factory app cannot dispatch Copilot by itself; the adapter needs a user token stored as a secret (a weaker identity model) or a GitHub App user-to-server token. This needs its own design. **OPEN (Q-COPILOT-IDENTITY)**
- **Linear coordination.** Items are Linear issues; stage is a workflow state or label; handoffs are comments. The event provider stays GitHub Actions, so Linear webhooks need a path into Actions without a server. **OPEN (Q-LINEAR-EVENTS):** `repository_dispatch` from a Linear integration we do not host is not possible without a relay; candidates are a scheduled poll in `mw reconcile` or a vendor-side automation that calls `workflow_dispatch`.
- **Vercel boards.** Placeholder until the surface is public and stable.
