# 0005: State and reconcile

- Status: Draft
- Applies to: v0.1

fact has no database and no server. All state lives in the systems the team already uses, through each adapter: the project tool holds each task's stage and record, the code host holds pull requests and the factory's inventory, and the event source's secret store holds the factory's credentials. This spec says what state exists, how fact knows what it owns, how `plan` computes a diff, how drift is handled, and how run-time stage transitions stay correct without a central coordinator. The first part is neutral. The [GitHub adapter section](#github-adapter-labels-the-state-comment-and-the-inventory) says where each piece lives with the first-release adapters.

There are two kinds of state:

| Kind | Examples | Changed by | Reconciled by |
| --- | --- | --- | --- |
| **Factory state** (deploy time) | Bot identities, stage markers (labels, workflow states, field options), secrets, variables, generated job files | `fact apply` | `fact plan` / `fact apply` |
| **Task state** (run time) | Which stage a task is in, attempts, provider run ids, handoffs | `fact run`, humans | `fact run signal`, `fact reconcile` |

## Where state lives

| State | Neutral location | Authoritative? |
| --- | --- | --- |
| Desired factory | The factory directory (`.fact/agents/`: agent files, `_factory.md`, `fact.lock`) at the revision you run fact from | Yes, for desired state. |
| Deployed jobs | Wherever the event adapter's system reads them, on the branch that runs | Yes, for what actually runs. |
| Managed resource inventory | One inventory per factory, kept by the repository adapter in the factory's home repository (see [Inventory](#inventory)) | Yes, for ownership of resources that cannot carry a marker. |
| Ownership markers | On each resource, where the adapter's system allows | Yes, for those resources. |
| Factory identities | The event adapter's secret store (identifiers as variables, keys as secrets) | Yes. |
| Task stage | The project tool's stage marker on the task | Yes. Humans may change it. |
| Task detail | The task record | Yes, for detail. Loses to the stage marker on stage. |
| Handoffs | Project tool comments and code host pull requests, with handoff markers | Yes. |

No state lives on a developer's machine. Two teammates running `fact plan` see the same result.

Every project tool adapter must say, for its system, where the stage marker, the task record, and handoffs live, and how it guarantees that only the factory identity can author a task record. A project tool adapter that cannot guarantee authorship cannot ship.

## Ownership markers

fact never changes or deletes a resource it did not create. It knows what it created from a marker on the resource or an entry in the inventory. This follows [safe-settings](https://github.com/github/safe-settings)' additive mode, where settings not declared in config are kept rather than deleted, but makes ownership explicit per resource.

Each adapter lists, per resource type, the marker it uses or states "inventory only" when the system has no place for one (secrets, for example, carry no metadata in most stores). Task records and handoffs always need both a marker in the body and authorship by the factory identity.

A resource with a marker but no inventory entry (for example, inventory lost) is shown by `plan` as `? reclaim`. `fact apply` re-adds it to the inventory after confirmation. A resource in the inventory whose marker is missing (someone edited it) is drift on an owned resource; `apply` restores the marker.

## Inventory

One JSON document per factory, holding an entry per managed resource across all adapters:

```json
{
  "inventory_version": 1,
  "factory": "acme-web",
  "updated_at": "2026-12-02T00:41:03Z",
  "updated_by": "alice",
  "fact_version": "0.1.0",
  "resources": [
    { "address": "github.app.acme-web-factory", "ownership": "owned", "id": "912345", "slug": "acme-web-factory" },
    { "address": "github.secret.FACT_APP_PRIVATE_KEY", "ownership": "owned", "scope": "repo" },
    { "address": "github-issues.label.fact:stage:planner", "ownership": "owned", "id": "LA_kwDO...", "digest": "sha256:..." },
    { "address": "github-issues.label.factory", "ownership": "adopted", "id": "LA_kwDO..." }
  ],
  "journal": null
}
```

Ownership values: `owned` (created by fact; fact may change and delete it), `adopted` (existed before, a person agreed fact may manage it; fact may change it but `destroy` only removes the marker and leaves the resource), `referenced` (used but never changed; for example an existing bot identity or a secret the user created).

The repository adapter stores the inventory in the factory's home repository, as a hidden version-control ref that is not a branch or a tag (on GitHub, `refs/fact/inventory`; see [the GitHub section](#inventory-ref)). Every factory has a code host, and everyone who can read the factory directory can read the ref, so two teammates' plans always agree. Each write is a commit, so the ref's history is an audit trail of applies. In the factory repository layout there is still one inventory, in the home repository; addresses name the repository each resource lives in.

## Resource addresses

Every managed thing has a stable address: `<adapter>.<kind>.<name>`, for example `github-issues.label.fact:stage:planner`, `github.secret.FACT_CURSOR_API_KEY`, `github-actions.workflow.fact-stage-coder`, `github.app.acme-web-factory`. `--target` takes addresses and `*` globs. In a factory repository layout, the address of a resource in a target repository carries it in square brackets after the adapter: `github-actions[acme/api].workflow.fact-forward`. The short form is `[acme/api].workflow.fact-forward`. `fact plan` groups changes in a target under one heading for each repository. Output and `--target` accept the short form without the adapter prefix (`label.fact:stage:plan`) when it is unambiguous.

## Plan

```text
desired  = render(agent files, _factory.md, inferred graph, lock, fact version)   # pure, per adapter
observed = read(each adapter's system) for every desired address
           + every inventory address + every marker found           # read-only
changes  = diff(desired, observed, inventory)                       # pure
```

Per address:

| Desired | Observed | Ownership | Action |
| --- | --- | --- | --- |
| yes | no | — | `create` |
| yes | yes, equal | owned/adopted | none |
| yes | yes, different | owned/adopted | `update` (reason `config` if config changed since the last apply, `drift` if the resource changed) |
| yes | yes | none (not created by fact) | `adopt` (needs confirmation; never automatic) |
| no | yes | owned | `delete` |
| no | yes | adopted | `release` (remove marker and inventory entry; keep resource) |
| no | yes | none | ignored; counted in "Not managed" |
| yes | — | adapter says `manual` | `manual` (steps shown; verified at apply) |
| yes | — | needs a missing secret | `blocked` |

Comparison is on normalized fields only, defined per resource type by the adapter (for a label: name, color lowercase, description; for a file: bytes). Read-only fields (ids, timestamps) never produce a diff. A field fact does not manage is never compared.

Generated job files are compared twice: against the working tree (what `apply` will write) and against the branch that runs (what actually runs). If the working tree is current but the running branch is behind, `plan` says "generated files are up to date locally but not merged; the factory still runs fact X with the old jobs".

`plan --out` writes the desired state, observed digests, and changes. `apply --plan` re-observes and refuses with exit `9` if any observed digest changed, so a saved plan is never applied to a world it was not computed against.

## Drift

Drift is any difference between an owned or adopted resource and its desired state that was not caused by a config change. Sources: someone edited a stage marker in the project tool's settings, deleted a secret, edited a generated job file, or changed a bot identity's permissions.

| Drift | Plan shows | Apply does |
| --- | --- | --- |
| Owned resource changed | `~ restore` with field diff, under "Drift" | Restores declared state. |
| Owned resource deleted | `+ recreate` under "Drift" | Recreates it. |
| Generated job file hand-edited | `~ restore` with a diff of the hand edit | Overwrites it, after an explicit warning that names the lines that will be lost. |
| Identity permissions differ | `~ update permissions` | Applies through the API where the system allows; otherwise a `manual` step with the needed changes listed. |
| Secret missing | `! missing` | Blocks the steps that need it; `fact secrets set` fixes it. |

`fact plan --refresh-only` reports drift without planning config changes. `fact reconcile` (the scheduled job) runs the same drift check in read-only mode and, when it finds drift, posts or updates one factory task titled "fact: drift detected" in the project tool, with the plan. It never fixes drift by itself, because fixing drift can mean writing with permissions the factory identity does not have (secrets, identity settings) and because a person should see the cause.

The drift task is an issue that fact owns: its author is the factory identity and its description starts with the hidden marker `<!-- fact:drift -->`. It has no intake label, so no signal takes it for a task. `fact reconcile` opens it when the refresh-only plan has changes, replaces the description when the plan differs from the one it shows, leaves it alone when the plan is the same, and comments and closes it when the drift is gone. A person who closes the task while the drift remains gets a new one on the next run. An issue with the same title that another author wrote, or that lacks the marker, is never read or changed. A check that cannot read the repository (for example, the token has no access to the inventory) prints a line on stderr and does not fail the run. `--dry-run` says what it would do and writes nothing. The JSON output has a `drift` object (`action`, `issue`, `changes`) when the check ran.

## Adoption

When a desired resource already exists without a marker (most commonly an intake label or a project tool state the team already uses), `plan` shows `? adopt` and explains. `apply` asks for each adoption separately. `--yes` does not adopt; `--adopt <address>` does. After adoption, fact adds the marker where possible and records `adopted` in the inventory.

## Apply and idempotency

Apply executes the plan's changes in dependency order. Each adapter places its changes into these phases:

1. Identities (may include `manual` browser steps).
2. Secrets and variables that come from identity creation.
3. Identity installation or authorization (may be `manual`; fact waits and polls).
4. Other adapters' `manual` steps (fact prints them and waits or blocks).
5. Project tool resources: stage markers, intake markers.
6. Generated job files in the working tree, and the lock.
7. Inventory update.

Every step is idempotent: it is written as "make this address match this desired value", never as "create". A create that finds the resource already present with the right value is a success. A create that finds it present with the wrong value becomes an update if owned, and stops with a clear error if not owned.

Resumability:

- Before the first remote write, apply writes a journal into the inventory (`journal: { apply_id, started_at, by, planned: [addresses], done: [] }`) and updates `done` after each step.
- Running `apply` again recomputes the plan from scratch. Because steps are idempotent, finished steps are no-ops and unfinished ones run. The journal is used only to tell the user what happened ("previous apply by alice stopped after 9 of 21 steps 3 hours ago") and to warn that another apply may be running.
- There is no rollback. A half-applied factory is safe because nothing runs until the generated jobs are merged, and stage jobs check that the identity and secrets exist before doing anything.

Concurrent applies: v0.1 has no lock. Two teammates applying the same files converge to the same result, because every step is idempotent and the desired state is identical. Two applies of different files can interleave; the second to finish wins, and the next `plan` shows any difference. A journal less than 15 minutes old makes `apply` print who else is applying and ask before it continues (`--yes` answers for the person, since automation has nobody to ask). When a later apply finds nothing to do, it removes a journal that is older than that. Inventory writes never silently overwrite each other: each is a fast-forward-only ref update, so an apply whose inventory changed underneath it re-reads the inventory, merges its own entries, and retries.

## Task state machine

Each task's stage is the agent file it is at, shown by the project tool's stage marker. Its status is one of `queued`, `running`, `waiting`, `failed`, `paused`, `done`, `closed`. The adapter maps these to its system (GitHub: status labels).

```mermaid
stateDiagram-v2
    [*] --> queued: intake (by someone permitted)\nand max-items-in-flight reached
    [*] --> running: intake (by someone permitted)
    queued --> running: capacity frees up (reconcile or signal)
    running --> queued: next stage's cooldown not over
    running --> running: outcome triggers the next agent file
    running --> waiting: approval gate reached,\nor agent returned needs-info
    waiting --> running: approved, or trusted reply to needs-info
    waiting --> closed: rejected, and no file is triggered by rejected
    running --> failed: failure, timeout, loop limit, budget, failed hook
    waiting --> failed: changes requested at approval.after, and no file is triggered by it
    failed --> running: /fact retry or fact retry
    running --> paused: a person pauses the task
    waiting --> paused: a person pauses the task
    paused --> running: a person resumes (current phase restarts)
    running --> done: outcome done, and no file is triggered by it
    waiting --> done: approval after given, and no file is triggered by done
    failed --> closed: /fact cancel
    done --> [*]
    closed --> [*]
```

The status machine is `fact_run::next_status` (crates/fact-run). Its tests read the diagram above and the one below from this file and fail when the code and the diagram disagree on an edge, so change both together.

### Stage phases

Within one stage, the task record tracks the phase, so a stage can span several jobs and survive restarts:

```mermaid
stateDiagram-v2
    [*] --> approval_before: approval.before set
    [*] --> hooks_before: no approval.before
    approval_before --> hooks_before: approved
    approval_before --> [*]: rejected -> outcome rejected
    hooks_before --> agent: all hooks passed, cooldown over
    hooks_before --> [*]: a hook failed -> outcome failed
    agent --> outputs: agent result recorded
    agent --> [*]: a limit was hit -> outcome failed
    outputs --> hooks_after: allowed writes applied, staged writes recorded
    hooks_after --> approval_after: success-like result and approval.after set
    hooks_after --> [*]: otherwise -> agent outcome
    approval_after --> [*]: approved -> done; rejected or changes requested
```

The record stores the phase as `approval.before`, `hooks.before`, `agent`, `outputs`, `hooks.after`, or `approval.after`. Phases that run code, write, or need stage secrets always run in that stage's own job, and the agent phase never runs in the same job as the outputs phase, so the agent never holds a write token. Waiting phases (`approval_before`, `approval_after`, an async agent in progress) hold no job. When the awaited event arrives, the signal job records it and re-triggers the stage's job, which continues from the recorded phase.

### Task record

One factory-authored record per task, created at intake and updated in place. It holds the machine detail: current stage, phase, and status, attempts, provider run ids, deadlines, each stage's outcome and summary (the handoff), applied, staged, and rejected writes, reported cost, cooldown timestamps, and an event log. Its schema is neutral and versioned (`fact:state v1`); only its storage differs per adapter. In a factory repository layout, it also holds the task's `target` repository (`owner/name`), recorded at intake; a pull request event from a repository other than the target is ignored.

```json
{"factory":"acme-web","item":"38","stage":"coder","phase":"agent","status":"running","attempt":1,
 "stages":{"planner":{"outcome":"done","attempts":1,"summary":"Spec with 4 acceptance criteria.",
                      "writes":[{"kind":"comment","id":"2291","applied":true}],"cost_usd":0.41},
           "coder":{"attempts":1,"approval_before":{"by":"alice","at":"2026-12-02T00:11:40Z"},
                    "provider":"claude-code-action","run":"13800291","branch":"fact/38-dark-mode-toggle",
                    "started_at":"2026-12-02T00:12:09Z","deadline":"2026-12-02T00:57:09Z",
                    "last_run_ended_at":null}},
 "agent_runs":2,"cost_usd_today":3.10,"graph_digest":"sha256:e41b...",
 "events":[["2026-12-02T00:10:01Z","intake","alice"]]}
```

fact trusts a record only if the factory identity authored it. A record from anyone else is ignored and reported.

In [token-only mode](0006-identity-and-secrets.md#token-only-mode) the author is `github-actions[bot]`, which every workflow in the repository shares. The record then carries `written_by_run`, the id of the Actions run that wrote it. fact trusts the record only if that run belongs to a workflow under `.github/workflows/fact-`. The field is absent in the other modes.

### Workflow and destination

Intake binds the task to the resolved graph, factory settings, effective agent settings and prompt bodies in `graph_digest`. Reordering a mapping leaves this identity unchanged. A missing identity or a different definition stops work before the next code effect. Running and waiting tasks pause, except that an intake awaiting its first repository label stays waiting and rejects selection under a different workflow. Reconcile skips mismatched queued work. Restore the saved definition before resuming or start a fresh task. A legacy record without an identity needs a fresh task.

In a multi-repository factory, intake waits for a single declared repository. The saved `target` determines the branch, pull request and review. Task state, issue comments and labels stay in the home repository. A missing or removed destination cannot redirect work home. Generated jobs load the definition from the home default branch. The Claude action works on target code under `.fact/code`. Regenerate workflows on upgrade. The standard broker and job token are scoped to the home repository. Reading a private target and writing its PR require access to that repository. Selecting a target grants no access.

### Route and spend history

The task keeps bounded route counts separately from its 200 most recent events. A short legacy log can supply the initial counts. A full legacy log without counts cannot establish a remaining allowance, so a bounded return stops for inspection.

Each stage records the first reported charge for an attempt with its finish time. Admission sums the reports from 86,400 seconds ago through now, excludes future reports and rounds the total up to cents once. `cost_usd_today` remains a cumulative display field. The task retains up to 512 receipts across stages and drops zero-cost receipts first. Losing a paid receipt blocks budgeted starts while it could still count. An unreadable record or undated positive total also blocks a budgeted start. Limits rely on the adapter returning all relevant tasks and all charges the provider reports.

### The stage marker wins on stage

If a person moves a task by changing its stage marker in the project tool, that is a valid instruction. `fact run signal` sees the change from a person with sufficient permission, records a `manual_move` event in the task record, and the new stage starts. If the marker and the record disagree for any other reason, the marker wins and fact rewrites the record to match, recording `repaired`. A marker change by someone without permission is reverted, with a comment.

### Concurrency

None of the target systems offers transactions across a task's marker and record. The event adapter must guarantee that at most one `fact` job works on a task at a time (`serialize.per_task`). Within that guarantee, read-modify-write of the marker and record is safe.

Every job re-reads the current state and acts on that, never on the event payload alone. So an event source that drops or merges queued jobs loses nothing: the next job, or `reconcile`, sees the current state and does what is needed.

Factory-wide limits (`max-items-in-flight`, `max-runs-per-item`, `max-runs-per-day`, `budget-per-day`) are checked by reading current state. Two tasks can race past a limit by one. This is acceptable and documented; the limits are budgets, not security controls.

### Run-time transition protocol

Every `fact run stage` and `fact run signal` invocation does:

1. Obtain credentials for this stage, narrowed where the systems allow.
2. Read the task: stage marker, task record, linked pull requests.
3. Decide from current state, not from the event: is this a legal transition for this stage? Is this attempt already recorded as finished? If not legal, log why, write nothing, exit `0`.
4. Write intent first: update the task record (`phase`, `status`, `attempt`, `deadline`) and set the status.
5. Do the work of the current phase (approval request, hook actions, agent dispatch).
6. Write the result: handoff, phase result in the task record; when the stage has an outcome, emit `<id>.<outcome>` and change the stage marker to the triggered agent file, last.

The stage checks the result against the item, workflow, destination, stage, attempt and owning run. Before applying outputs it saves the outcome, charge and owner. It saves the output receipts before starting after-hooks. For each matching hook it records the hook index before invoking it and the next index after success. A replacement can use the saved receipts without the agent artifact.

A failed output stops the transition. During finish a timeout or a server error cannot trigger an automatic repeat of a write. Inspect the remote destination before manually retrying an interrupted task. A hold cannot undo an external request already in progress. Reading back the record and marker detects intervening changes but cannot make a later write atomic. Per-task serialization remains required.

### Reconcile

`fact reconcile` runs on a schedule on the team's own event source. It is the only "background" process, and it holds no state of its own:

- Tasks `running` past their deadline: check provider status; complete, fail, or cancel.
- Tasks whose async provider run ended in error: mark the stage `failed`.
- Queued tasks whose agent's `cooldown` has passed: start the stage.
- Queued tasks: start them when capacity frees up.
- Tasks with a stage marker but no run recorded for the current attempt (a dropped job, or an outage): re-trigger the stage through the event adapter without giving the reconcile job any stage's secrets.
- Intake for project tools without `events.push`: find tasks that newly match the intake rule.
- `waiting` tasks: re-notify approvers after a configurable delay (later).
- Approvals that arrived while the event source was down: detect them (merged pull request, `/fact approve` reply) and continue the stage. Built for comments, labels, and merges; not for reviews.
- Factory drift: read-only check; update the drift task.
- Stale task records (markers changed while the event source was down): repair. Built: a stage label that a person put on the task after the last line of its log is handled as the signal job would handle it.

It processes tasks oldest first and stops at a time budget (default 5 minutes) so a large backlog does not create a long-running job.

Built in slice 29, in part. `fact_run::reconcile::decide` is a pure function of the record, the stage's limits, whether `max-items-in-flight` leaves room, and the clock. `fact reconcile` lists the tasks in flight, sorts them by number, reads each record, and applies the answer with the same writes as a signal. The CLI checks workflow identity, interrupted finishes and missed signals before ordinary deadline and capacity decisions.

| State of the task | What reconcile does |
| --- | --- |
| The workflow owning outputs or after-hooks is still live | Clear any period of uncertainty and leave the attempt running, even past the agent deadline. |
| The workflow status is unknown | Persist the first unknown observation across restarts. At the first poll after 30 continuous minutes, including the exact boundary, mark the task failed as interrupted and alert the operator. |
| The owner has stopped and the output receipt is durable | Request one continuation from the next hook or an interrupted read-only check. A replacement must take ownership within 30 minutes. |
| The stopped owner might have written an output or run a side-effecting hook, or ownership is missing | Mark the task failed as interrupted. Inspect the destination before any manual retry. |
| `running` in the agent phase, a provider and a run recorded for the stage, and the provider says the run failed | Fails the task with the reason `run_failed`, sets `last_run_ended_at`, and comments with the first line of the provider's reason and `/fact retry`. |
| The same, and the provider says the run was stopped | Fails the task with the reason `cancelled` and comments. |
| The same, and the provider says the run is still working past the stage deadline | Asks the provider to stop the run, then fails the task with the reason `timeout`. When the provider refuses to stop it, the task still fails, and the report names the task. |
| The same, and the provider says the run finished, past the stage deadline | Fails the task with the reason `interrupted`: the finish job never applied the result. Before the deadline the task is left alone, because the finish job applies the result. |
| `running` in the agent phase, the deadline of the stage record has passed, and no provider answered (none is wired, the provider cannot report status, or it does not know the run) | Fails the task with the reason `timeout`. fact cannot tell whether the agent finished. |
| `running`, the stage record has no `started_at`, and the last line of the event log is older than 15 minutes | Starts the stage job again (removes and adds the stage label) and logs `restarted`. |
| The same, after two `restarted` lines in a row | Fails the task with the reason `interrupted` and comments. |
| `queued`, `max-items-in-flight` leaves room, and the cooldown of its stage is over | Moves it to `running` and starts the stage job. Room counts the tasks that reconcile started in the same run. |

Reconcile does not hold the lock of a task, because its job runs under the factory's own group. So it reads the record and the stage marker again just before it writes. When the record changed, or the marker does not show the record (a person moved the label and the signal is lost or late), it skips the task with a line on stderr and leaves the move to a signal. A second run on the same state changes nothing: the grace period and the `restarted` lines in the log bound each step. Provider polling reads the run of a running task through a `Poll` trait that any agent provider answers (`AgentPoll`). `fact reconcile` serves the provider that the agent file of the task's stage names. For `claude-code-action`, the run is the workflow run of the stage: the prepare job records `GITHUB_RUN_ID` as the run of the stage when the agent starts, and reconcile reads that run with the job's own token (a failed or cancelled run fails the task, and a run past its deadline is cancelled). For `cursor`, the run is the agent id, and reconcile reads it only when its job has the API key that the agent file names; the generated `fact-reconcile.yml` passes no secret, so without the key a Cursor run gets no answer (Q-RECONCILE-CURSOR-KEY). A provider that fails to answer leaves its task for the next run, and a provider that cannot report status gives no answer. Reconcile does not complete a run that finished: the result comes through `collect` in the finish job. A task that waits at an approval gate also gets what people did to it read: reconcile takes what happened after the last line of the log, and the first thing that moves the task is handled by the same code as a signal job (the approver check, the role, the stage job started again), and the line says `caught-up`. For `wait-for: command` that is the first `/fact approve` or `/fact reject` comment; for `wait-for: signal`, the first approve or reject label that a person put on the task, read from the task's events; for `wait-for: pr-merged`, the merge of the pull request that the branch of the stage opened (in the target repository for a task that works there; a token that cannot read it leaves the task for a signal), so polling of target repositories with `forward: false` is the same read. For `wait-for: pr-approval`, the latest review of the stage's open pull request that was submitted after the last line of the log and approves or asks for changes, read the same way (a review by someone who may not decide the gate gets no reply). What moves nothing (a person who may not approve, a pull request still open or closed without a merge) gets no reply from reconcile, so a second run does not answer it again; other commands are left to the signal job. A stage label that a person put on the task is read the same way, so a marker that was moved while the signal was lost moves the task if the person may move it, and is otherwise left as it is. Not built yet: the removal of a stage label (the events show who removed it, but reconcile reads only labels that were added). Intake polling is for project tools without `events.push`, and the GitHub adapter has it.

## GitHub adapter: labels, the state comment, and the inventory

This section applies when `project-tool` is `github-issues`, `repository` is `github`, and `events` is `github-actions`.

### Where state lives (GitHub)

| State | Location |
| --- | --- |
| Deployed jobs | `.github/workflows/fact-*.yml` on the default branch |
| Inventory | Git ref `refs/fact/inventory` in the home repository: a commit whose tree holds `inventory.json` |
| Factory identity | Variable `FACT_APP_ID`, secret `FACT_APP_PRIVATE_KEY` |
| Task stage | The `fact:stage:<id>` label (one per agent file; or the Projects field value) on the issue |
| Task status | Status labels: `fact:running`, `fact:waiting`, `fact:failed`, `fact:done`, `fact:paused`; `queued` is the stage label `fact:stage:queued` |
| Task record | The state comment (below) |
| Handoffs | Issue and pull request comments with handoff markers; pull requests themselves |

### Ownership markers (GitHub)

| Resource | Marker |
| --- | --- |
| Label | Description ends with `(managed by fact)`. GitHub limits label descriptions to 100 characters, so fact keeps its descriptions short. Also in inventory. |
| Workflow file | First lines: `# Generated by fact...` and `# fact:owned factory=<name> stage=<id> source=<agent file> digest=<sha256>`. |
| `fact.lock` | Header line. |
| Secret | No metadata possible on secrets. Inventory only, plus the `FACT_` name prefix as a hint (never as proof). |
| Variable | Inventory only (`FACT_APP_ID`, adapter variables). |
| GitHub App | Inventory (app id, slug, owner, created by fact: yes/no). An app given through `existing` is recorded as `referenced`, never `owned`: fact checks it and never deletes it. |
| Project field option | Inventory (field id, option ids). Options fact did not add are never removed. |
| Labels and statuses referenced by hooks | Same as stage labels when fact creates them; `adopted` when they existed. |
| State comment, handoff comments | Hidden HTML marker in the body, and authored by the factory app. Both are required. |

### Inventory ref

The inventory lives at `refs/fact/inventory` in the factory's home repository. The ref points to a commit whose tree holds one file, `inventory.json`. It is not under `refs/heads/` or `refs/tags/`, so it does not show as a branch, is not fetched by a normal clone, and does not trigger workflows.

- **Read.** `GET /repos/{owner}/{repo}/git/ref/fact/inventory`, then the commit's tree and blob. Anyone with read access to the repository can read it, so `fact plan` works for a developer with read access only.
- **Write.** `fact apply`, with the credentials of the person applying: create a blob, a tree, and a commit whose parent is the current ref target, then update the ref with `force: false`. GitHub rejects the update if the ref moved, which gives the fast-forward-only rule above. Each commit message names the apply id, the person, and the `fact` version.
- **Size.** No practical limit for a factory's inventory.
- **Trust.** Anyone who can push to the repository can move the ref. fact treats the inventory as a record, not proof: `destroy` and deletes of inventory-only resources (secrets, variables) list every deletion for confirmation, and `plan` flags an inventory commit that `fact apply` did not write (wrong message format or tree shape) as `inventory changed outside fact`.
- **Token-only mode.** The same ref; run-time jobs never write it.

### State comment

The task record is one comment per issue, authored by the factory app, created at intake and edited in place. The visible part is for humans: the current stage's `description` and `intent`, then one row per agent with its `description`, status, and the writes it made or may make (staged and rejected writes are listed too). The hidden part is the record. Agent-written text never appears in this comment; only fact-written facts do.

```markdown
**fact** · factory `acme-web` · now at **coder**: Implement the approved spec and open a draft pull request.
> Turn an approved spec into the smallest change that meets its acceptance criteria, with tests, so a maintainer reviews one focused pull request.

| Stage | What it does | Status | Detail |
| --- | --- | --- | --- |
| planner | Write a spec with acceptance criteria on the task. | done | wrote [spec](#issuecomment-2291) · $0.41 |
| coder | Implement the approved spec and open a draft pull request. | running | approved by @bob · [run 13800104](https://github.com/acme/web/actions/runs/13800104) · may write: open-pr ≤1, comment ≤1 |
| reviewer | Review the pull request against the spec. | — | |

<!-- fact:state v1
{"factory":"acme-web","item":"38","stage":"coder","phase":"agent","status":"running","attempt":1, ...}
-->
```

A label change by a user with write access is a manual move. A label change by someone below write access, or by any bot other than the factory app, is reverted.

Built in slice 23. The record is `TaskRecord` in `fact-run` (`fact:state v1`); the comment is `comment::render` and `comment::parse`. The hidden JSON escapes `<`, `>`, and `--`, so no value in it can close the block or open another, and the visible part escapes `<`, `>`, `|`, and newlines in every cell. The visible part holds only text that fact wrote and the descriptions from the agent files; text an agent wrote reaches the record only as data inside the hidden block. A record with a version other than `v1` is an error that names both versions, and a comment without the marker is not a record. `signal::decide` is the whole decision for one event, as a pure function of the record, the event, and what the signal job read about who acted and what they may do. It handles intake, `/fact approve|reject|retry|cancel|pause|resume`, a trusted reply to a task that waits for information, the signal labels, reviews, merges and closes of the pull request, and changes of the marker. A pause by authority change needs `maintain` to resume; any other pause needs `write`. A manual move starts the new stage at attempt 1 and does not start its job again, because the person's label did. Any other command word is handed to the stage triggers, which the stage runner will match.

### Concurrency (GitHub)

fact serializes all work on one issue with an Actions concurrency group shared by every fact workflow:

```yaml
concurrency:
  group: fact-<factory>-item-<issue number>
  cancel-in-progress: false
```

Stage workflows take the group at workflow level from the issue number in the event. `fact-signal.yml` handles pull request events too, which do not expose the issue number to Actions expressions, so it resolves the task in a first job and takes the group at job level in a second job (see [0004](0004-providers.md#github-actions-event-adapter)). GitHub keeps at most one pending run per concurrency group and cancels older pending ones; the re-read rule above makes that safe.

### Re-triggering a stage (GitHub)

For a task with a stage label but no recorded run, reconcile removes and re-adds the stage label with the app token. That starts the stage workflow again, so the reconcile job never needs any stage's secrets.

### Apply phases (GitHub)

1. App create (manual browser step via manifest flow; see [0006](0006-identity-and-secrets.md#github-adapter-the-factory-github-app)).
2. `FACT_APP_ID` and `FACT_APP_PRIVATE_KEY`.
3. App installation (manual browser step; fact waits and polls).
4. Agent adapters' `manual` steps.
5. Labels and Project options.
6. Workflow files in the working tree, and the lock.
7. Inventory ref update (`refs/fact/inventory`).

App permission drift: GitHub requires app permission changes in the browser, and organization owners must approve them, so `~ update permissions` is a `manual` step that opens the app settings page with the needed changes listed.
