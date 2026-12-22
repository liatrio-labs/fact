# 0002: Agent file format

- Status: Draft
- Applies to: format `version: 1`

A factory is defined only by Markdown files in one directory: one file per agent, plus an optional `_factory.md` for shared settings. There is no other config file. Each agent file's YAML frontmatter holds everything about that agent: what it is for, which provider and model run it, credentials (as references), what triggers it, the writes it may cause, its limits, the human approvals around it, and deterministic hooks before and after it. The Markdown body is the prompt. fact reads all files and infers the factory's flow graph from the triggers.

The format follows the Markdown-with-frontmatter pattern of GitHub Agentic Workflows and Claude Code subagents, and reuses their ideas for safe outputs and limits (see [prior art](../prior-art.md#agent-files-safe-outputs-and-limits)). The schema is kept small: an unknown key is always an error. The Rust types in `fact-config` are the source of truth; the JSON Schemas are generated from them (see [Schema generation](#schema-generation)). If this document and the types disagree, the types win and this document has a bug.

## The factory directory

Default location: `.fact/agents/`. Example:

```text
.fact/agents/
├── _factory.md        # optional: project tool connection, identities, profiles, defaults, factory limits
├── planner.md         # agent: writes a spec on the task
├── coder.md           # agent: opens a pull request
├── reviewer.md        # agent: reviews the pull request; a human merges after it
└── fact.lock    # written by fact only
```

| File | Required | Written by | Purpose |
| --- | --- | --- | --- |
| `<id>.md` | at least one | human (or `fact init`) | One agent. The file name without `.md` is the agent's id: `^[a-z][a-z0-9-]{0,23}$`. |
| `_factory.md` | no | human (or `fact init`) | Shared settings and defaults that agent files inherit. Its body is a human description of the factory, never sent to an agent. |
| `fact.lock` | yes after first `apply` | `fact` only | Pins the `fact` version used at run time, adapter versions, the format version, and a digest of every file. |
| `README.md` | no | human | Ignored by fact, so teams can document the directory. |

Rules:

- Every other `*.md` file in the directory is an agent file. Names that start with `_` are reserved; `_factory.md` is the only one in v1, and any other is an error (`MW0409`).
- Subdirectories are not read in v1.
- Two files whose names differ only by case are an error, because ids are lowercase and some file systems are not case-sensitive.

Discovery: fact looks for `.fact/agents/` in the current directory, then walks up to the version-control root. `--dir <path>` (env `FACT_DIR`) and `-C <dir>` override it. Paths in frontmatter are relative to the factory directory.

### Where the directory lives

By default the factory lives in the app repository it works on. A factory can also target other repositories, so a **factory repository** that holds no product code can drive several repositories as one factory.

| Layout | Example | `repository` in `_factory.md` |
| --- | --- | --- |
| In the app repository (default) | `acme/web/.fact/agents/` | Omitted, or `repo: acme/web`. The factory works on the repository that holds it. |
| In a folder of a monorepo | `acme/mono/platform/factories/web/` | Same as above; use `--dir`. |
| Factory repository | `acme/factory/.fact/agents/`, driving `acme/web` and `acme/api` | `repos: [acme/web, acme/api]`. The repository that holds the directory is the factory's home; the listed repositories are its targets. |

#### Factory repository layout

In this layout the factory's home repository holds the agent files, the tasks, the generated jobs, and every secret. Target repositories hold code and pull requests, plus at most one small generated forwarding job.

```markdown
---
# acme/factory/.fact/agents/_factory.md
version: 1
name: acme-apps
repository:
  provider: github
  repos: [acme/web, acme/api]       # targets; acme/factory itself holds no product code
project-tool:
  provider: github-issues           # tasks are issues in acme/factory (the home repository)
  intake: { label: factory, require-permission: triage }
events:
  provider: github-actions          # jobs run in acme/factory
  forward: true                     # a forwarding job in each target sends pull request events home
---
```

How it works:

- **One task, one target.** Each task targets exactly one repository. The project tool adapter records the target at intake. On GitHub Issues, the task carries a `fact:repo:<name>` label, which fact creates for each target; with a single target it is implied. A task without a target at intake gets a comment asking for one and status `waiting`. A task that spans several repositories is not supported in v1. Built in slice 33: with more than one target, fact creates the labels `fact:repo:<name>` (owned, role `target`), intake reads the one that the issue has, and the task record holds the choice in its `target` field (`owner/name`; absent in the default layout). An issue with none, or with several, gets the reply and status `waiting`; a person with write access who adds a `fact:repo:<name>` label later starts the task. A `fact:repo:` label on a task that already has a target changes nothing.
- **Jobs run at home.** Every stage job runs in the home repository and reads the agent files there, at the commit the job runs. Agents work on a checkout or clone of the task's target. No target repository holds agent files, prompts, or agent secrets.
- **Credentials are scoped per repository.** Each job obtains credentials for the one repository it is acting on: the home repository for task records and handoffs, the target for branches and pull requests. A job that writes to both gets two credentials.
- **Events from targets.** Pull request events happen in the target repository. With `events.forward: true` (default), fact generates one forwarding job per target that sends the event's identifiers (repository, pull request number, event name) to the home repository's signal job. The signal job re-reads everything from the API and never trusts the forwarded payload, so a forged forward can only cause a re-read. With `forward: false`, reconcile polls the targets on its schedule instead: no generated files and no secrets in the targets, but completion waits up to `reconcile-every`.
- **Plan and apply cover every repository.** Built in slice 33: `fact plan` reads each target's `.github/workflows/fact-forward.yml` and `fact apply` opens one pull request in each target that needs a change; it never writes a target directly. `--skip-local` skips the targets, and `--repo` does not limit to one target yet. Resource addresses include the repository when the factory has more than one (`github[acme/api].label.fact`). `fact plan` reads every target and shows changes grouped by repository. The person running `fact apply` needs admin on the home repository and the rights to write labels, secrets, and the forwarding job in each target.
- **Factory changes cannot arrive through a task.** Agents work only in target repositories, which hold no agent files. A pull request in a target can still change that target's own `.github/workflows/`, which pauses the task as usual ([0007](0007-security.md#runtime-controls)).
- **Adapters declare support.** A repository adapter supports multiple targets only if it can scope credentials per repository. An agent adapter must be able to work on a repository other than the one its job runs in (`repository.remote`). The GitHub adapters, Cursor, and claude-code-action support it (the action runs on a checkout of the target and gets all task context from fact). Token-only mode ([0006](0006-identity-and-secrets.md#token-only-mode)) does not, because a job's own token cannot write to another repository.

Limiting an agent to some targets, or routing tasks to agents by target, is a job for trigger admission filters (roadmap).

## An agent file

`.fact/agents/coder.md`:

```markdown
---
name: coder                        # optional; must equal the file name
description: Implement the approved spec and open a draft pull request.
intent: >
  Turn an approved spec into the smallest change that meets its acceptance
  criteria, with tests, so a maintainer reviews one focused pull request.
profile: claude                    # provider, model, and auth come from _factory.md
tools: [Read, Edit, Write, Grep, Glob, Bash]
trigger:
  - planner.done
  - { on: reviewer.changes-requested, max-loops: 2 }
context: [handoffs, task]
outputs:                           # the only writes this agent can cause; fact applies them
  open-pr: { max: 1, labels: [fact], draft: true }
  comment: { max: 1 }
limits: { timeout: 45m, max-turns: 60, budget: 8usd, cooldown: 5m }
approval:
  before:                          # a person approves the spec before coding starts
    approvers: ["@acme/web-maintainers"]
    wait-for: command              # a trusted "/fact approve" or "/fact reject" reply on the task
hooks:
  after:
    - if: done
      set-status: In Review        # move the task in the project tool (GitHub adapter: a Projects field)
---
You are the coding stage of the {{ factory.name }} software factory for {{ repo.full_name }}.

Implement the spec below. Keep the change small. Add or update tests and run them.
Do not edit files under `.github/` or `.fact/`.
When you finish, propose one pull request and one short comment for the task.

## Spec

{{ handoffs.planner | untrusted }}

## Task

{{ item | untrusted }}
```

To run the same agent on Cursor, change `profile: claude` to `profile: cursor`. Cursor does not enforce `max-turns` or `budget`, so `fact validate` warns (`MW0415`); see [0004](0004-providers.md#cursor-cloud-agents).

### Stage lifecycle

Each agent file is one stage. When its trigger fires for a task, fact runs these phases in order. Approvals and hooks are optional.

| Phase | Defined by | What happens | Outcome if it stops the stage |
| --- | --- | --- | --- |
| 1. Approval before | `approval.before` | fact asks the approvers and marks the task waiting. | `rejected` |
| 2. Hooks before | `hooks.before` | Deterministic actions in order, as the factory identity. | `failed` (reason `hook`) |
| 3. Agent | the prompt body, `provider`, `model`, `tools`, `limits` | fact renders the prompt and dispatches it. The agent has no write access; it returns an outcome and proposed writes. | `failed`, `needs-info`, or `changes-requested` |
| 4. Outputs | `outputs` | A separate fact step with a narrow token checks each proposed write against the allowlist and applies the allowed ones. | `failed` (reason `outputs`) if a required write fails |
| 5. Hooks after | `hooks.after` | Deterministic actions, optionally conditional on the agent's outcome. | `failed` (reason `hook`); the agent's result is kept |
| 6. Approval after | `approval.after` | Only after a success-like result. fact asks the approvers and marks the task waiting. | `rejected` or `changes-requested` |

When all phases pass, the stage's outcome is `done`. fact then emits `<id>.<outcome>`, which triggers the next stage, if any.

## Frontmatter reference: agent files

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | string | file name | Optional. If present, it must equal the file name without `.md` (`MW0409`). |
| `description` | string | required | What the agent does, in one line of at most 120 characters (`MW0413`). Shown in `fact graph`, `fact status`, `fact plan`, and status comments. |
| `intent` | string | — | Why the agent exists and what a good result looks like, in at most 500 characters. Shown in `fact graph --intent`, `fact status <item>`, and status comments. Available to the prompt as `stage.intent`. |
| `model` | string | from profile | Vendor model id, passed through. `inherit` means "use the profile or default". `fact doctor` checks it when the vendor lists models. |
| `tools` | list or comma-separated string | adapter default | Tool allowlist for the agent, for adapters with `tools.restrict`. |
| `profile` | string | `defaults.profile` | A profile from `_factory.md`. Its keys apply before this file's keys. |
| `provider` | enum | from profile | Agent adapter: `claude-managed`, `cursor`, `claude-code-action`. Later: `claude-cloud` (experimental, after v0.1). Reserved: `devin`, `copilot`, `codex`. |
| `auth` | map of secret refs | from profile | Adapter-specific credential references. Never values. |
| `trigger` | trigger or list | required | What starts this stage. See [Triggers](#triggers). |
| `context` | list | `[handoffs]` | What the prompt may read beyond the task facts: `handoffs`, `task`, `pr-diff`, `ci-logs`, `files: [glob]`. |
| `outputs` | map | none | The writes this agent may cause. Missing means none. Not inheritable. See [Outputs](#outputs-safe-outputs). |
| `limits` | map | from defaults | `timeout`, `max-turns`, `budget`, `cooldown`. See [Limits](#limits). |
| `approval` | map | — | Human gates. See [Approvals](#approvals). |
| `hooks` | map | — | Deterministic actions. See [Hooks](#hooks). |
| `mcp-servers` | list | `[]` | MCP servers, with secret refs in headers or env. |
| `adapter` | map | — | Settings only the agent's adapter understands, validated by that adapter's schema. See [Agent adapter settings](#agent-adapter-settings). |

That is the whole list. Any other key is an error with a did-you-mean suggestion (`MW0410`), including factory-level keys, which get a hint to move them to `_factory.md`. Keys that start with `x-` are ignored, so teams can attach their own metadata. A typo in a security setting must not pass silently.

### Claude-compatible keys

`name`, `description`, `model`, and `tools` mean what they mean in a [Claude Code subagent](https://code.claude.com/docs/en/sub-agents) file, including `tools` as a comma-separated string or a list and `model: inherit`. So a subagent file needs only `trigger` and `outputs` added to become an agent file. Other subagent keys are errors with a hint: `maxTurns` becomes `limits.max-turns`, `mcpServers` becomes `mcp-servers`. Claude Code's own `hooks` key has a different shape from fact's `hooks`; a subagent file that uses it fails validation instead of being misread.

### Triggers

| Trigger | Meaning |
| --- | --- |
| `intake` | A task entered the factory through the project tool adapter's intake rule. Exactly one agent file must have it. |
| `<id>.<outcome>` | Another stage finished with that outcome, for example `planner.done` or `reviewer.changes-requested`. |
| `{ on: <id>.<outcome>, max-loops: <n> }` | The same, with a bound on how many times this edge fires for one task. Required on any edge that closes a cycle. |
| `{ command: "/fact <word>" }` | A trusted commenter posted the command on a task already in the pipeline. `/fact approve`, `/fact reject`, `/fact retry`, `/fact pause`, `/fact resume`, and `/fact cancel` are built in and reserved. Any other `/fact <word>` that a stage names starts that stage when the task waits at an `approval.after` gate with `wait-for: command` (the gate's approvers apply, and the comment counts as the approval of the stage the task leaves); at any other point the command is only reported. |
| `{ event: <adapter-event> }` | Advanced. A raw event from the event or repository adapter for a task already in the pipeline. Each adapter lists the events it supports. |
| `{ schedule: "<cron>" }` | For every task currently waiting on this stage's other triggers, on a schedule. Rare. |

A list means "any of these".

### Outcomes

| Outcome | Produced when |
| --- | --- |
| `done` | Every phase passed. |
| `failed` | The agent failed, a limit was hit, a hook failed, or a write failed. The reason is recorded. |
| `needs-info` | The agent asked questions instead of finishing. |
| `changes-requested` | The agent's proposed review requested changes (needs the `review` output), or `approval.after` with `wait-for: pr-approval` got a changes-requested review. |
| `rejected` | An approver rejected at an approval gate. |

`fact validate` computes each stage's possible outcomes from its outputs and gates, and rejects triggers that name an outcome the stage cannot produce (`MW0403`).

What happens to an outcome that no stage is triggered by:

| Unhandled outcome | Result |
| --- | --- |
| `done` | The task is done. |
| `needs-info` | Built in: fact posts the agent's questions, marks the task waiting, and reruns the stage on a trusted reply. |
| `failed` | The task is marked failed. `/fact retry` restarts the stage. |
| `rejected` | The task is closed (status `closed`). |
| `changes-requested` | The task is marked failed with reason `unhandled-changes`, and `fact validate` warns (`MW0408`). |

### Outputs (safe outputs)

The agent never writes to the project tool or the code host itself. It returns proposed writes with its result. A separate fact step, holding a token narrowed to exactly the declared output kinds and none of the agent's secrets, checks each proposal and applies the allowed ones. This is the [safe outputs](https://github.github.com/gh-aw/reference/safe-outputs/) model of GitHub Agentic Workflows.

```yaml
outputs:
  open-pr: { max: 1, labels: [fact], draft: true }
  comment: { max: 3 }
  add-labels: { max: 2, labels: [needs-design, needs-tests], staged: true }
```

Missing `outputs:` means the agent can write nothing. Its outcome and a short summary still go into the factory's task record, which fact writes, so the next stage can read them as a handoff. `outputs` is not inheritable: it is an error in `defaults` or a profile (`MW0414`), so every agent's writes are visible in its own file.

| Kind | Applies | Options |
| --- | --- | --- |
| `comment` | Comments on the task. | `max`, `staged` |
| `open-pr` | Pushes the agent's changes to a new `fact/` branch and opens a pull request linked to the task. | `max` (1 in v1), `labels` (put on the pull request), `draft` (default `true`), `branch` (template, default `fact/{item.key}-{item.slug}`, must start with `fact/`), `staged` |
| `review` | A review on the task's pull request, with the verdict `approve`, `comment`, or `request-changes`. `request-changes` gives the outcome `changes-requested`. | `max`, `staged` |
| `add-labels` | Labels on the task. | `max`, `labels` (required: the only labels the agent may choose), `staged` |

Common options:

| Option | Default | Meaning |
| --- | --- | --- |
| `max` | `1` | Most writes of this kind per run, from 1 to 10. Proposals beyond `max` are not applied; fact records them as rejected. |
| `labels` | — | For `open-pr`, labels fact adds to the pull request. For `add-labels`, the allowlist. Not valid on other kinds. |
| `staged` | `false` | Preview only: fact records the proposed write in the task record and shows it in the status comment and `fact status`, but does not apply it. |

What the outputs step checks before it applies a write: the kind is declared; the count is within `max`; labels are in the allowlist; the branch matches the template; the diff of an `open-pr` does not touch a factory path, which pauses the task instead (see [0007](0007-security.md#runtime-controls)); text is size-limited, and known token shapes are redacted. A branch must also start with `fact/`, and a write that needs a permission outside what the step's token holds is recorded as rejected and not attempted. A `review` that requests changes sets the stage outcome to `changes-requested`, and a verdict that is not `approve`, `comment`, or `request-changes` fails the stage. Each adapter maps the kinds to its system and to the narrowest permissions it can mint (GitHub: `issues: write` for `comment` and `add-labels`; `contents: write` and `pull_requests: write` for `open-pr`; `pull_requests: write` for `review`).

`fact plan --staged` previews the writes the factory may make: for each agent, its output kinds, `max`, labels, which are staged, and the permissions of its outputs step. With `--item <id>` it also shows the staged writes recorded for that task. It is a preview, not a sandbox: it runs no agent, and a stage with `staged: true` still runs its agent with real credentials and network access. Only the writes are held back.

### Limits

```yaml
limits: { timeout: 20m, max-turns: 40, budget: 5usd, cooldown: 5m }
```

| Key | Built-in default | Meaning |
| --- | --- | --- |
| `timeout` | `30m` | Wall-clock time for the agent phase. Approval waits do not count. After it, the run is cancelled where the adapter can cancel, and the stage fails with reason `timeout`. |
| `max-turns` | `50` | Most agent turns (model calls with tool use) in one run. |
| `budget` | `5usd` | Most spend for one run, as `<amount>usd`. |
| `cooldown` | `1m` | Least time between the end of one run of this agent and the start of the next run of it on the same task. A trigger that arrives during cooldown leaves the task `queued`; the next event or reconcile run starts it. |

The checks are pure functions in `fact_run::limits` (a limit is breached by a run that has used the whole `timeout`, or gone past `max-turns` or `budget`; usage that the adapter does not report cannot breach a limit; the factory `limits` decide intake, `queued`, and a stop with the reason `max-runs-per-item`, `max-runs-per-day`, or `budget-per-day`).

Each limit can be `none`, which lint flags (`MW-S015`). An adapter enforces a limit `native`ly (the vendor stops the run), `emulated` (fact stops it, or checks reported usage after the run and blocks further runs), or not at all. A limit the agent's adapter cannot enforce is a warning (`MW0415`), not an error, so built-in defaults do not break providers that lack them. `fact init` writes safe defaults into `_factory.md` under `defaults.limits`, so they are visible and reviewed.

Why limits matter for chained triggers: each stage is started by another stage's outcome, so the factory is a chain of automatic runs with no person in between unless a gate says so. A bad prompt, a flaky test, or a steered agent can turn that chain into a loop: the reviewer requests changes, the coder "fixes" them, the reviewer requests changes again. Four layers stop it:

1. `max-loops` bounds each edge that closes a cycle (required, `MW0406`).
2. Per-run `limits` bound the cost of each run in the loop.
3. `cooldown` spaces reruns, so a loop cannot burn its whole budget in minutes and a person has time to notice and `/fact pause`.
4. Factory limits in `_factory.md` (`max-runs-per-item`, `max-runs-per-day`, `budget-per-day`) bound the total across all stages and tasks. At run time, `max-items-in-flight` is checked at intake, `max-runs-per-item` is checked before each agent run, and a run that reports more spend than its `budget` fails with the reason `budget`. `max-runs-per-day` and `budget-per-day` are checked before each agent run too. `fact run stage` reads the task records that were updated in the last 24 hours: the tasks in flight and the tasks done in that time. It counts the runs and the reported spend in them and adds the current task. A run that would pass a limit stops with the reason `max-runs-per-day` or `budget-per-day`. If the records cannot be read, the run stops: the check fails closed. `fact run stage` does not read the records when neither limit is set.

`fact validate` warns on a trigger cycle where an agent has no limits set by the team, in its file or in `_factory.md` `defaults.limits`, or has any limit set to `none` (`MW0412`).

### Approvals

`approval.before` and `approval.after` are human gates. fact never completes a gate itself.

```yaml
approval:
  after:
    wait-for: pr-merged                  # command | signal | pr-approval | pr-merged
    approvers: ["@acme/web-maintainers"] # people or teams who are asked; also who may approve
    min-role: write                      # minimum permission of whoever approves
    message: |                           # optional template posted with the request
      The review agent approved {{ pr.url }}. Merge it to finish, or close it to stop.
```

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `wait-for` | enum | `command` | What counts as approval. |
| `approvers` | list | — | People or teams to notify. If set, only they may approve. |
| `min-role` | enum | `write` | Minimum permission of the person who approves, checked by the project tool or repository adapter. |
| `message` | template | built in | Text of the request, rendered with the prompt context. |
| `signal` | map | — | For `wait-for: signal`: the project tool action that means approve or reject. Adapter settings (GitHub Issues: `{ approve-label: approved, reject-label: rejected }`; a Linear adapter would use workflow states). |

| `wait-for` | Approve | Reject or other | Needs |
| --- | --- | --- | --- |
| `command` | A trusted `/fact approve` reply on the task | `/fact reject` | Any project tool adapter. |
| `signal` | The project tool action in `approve` | The project tool action in `reject` | A project tool adapter with `approval.signal`. |
| `pr-approval` | An approving review by a permitted person | A changes-requested review: outcome `changes-requested` | A repository adapter with `pr.review`; only on pull-request stages or after them. |
| `pr-merged` | The pull request is merged | Closed without merge: `rejected` | A repository adapter; only after a stage with an `open-pr` output, or later. |

fact posts one comment that says what the person must do, notifies the approvers (the adapter maps this to review requests, assignment, or mentions), and sets the task to waiting. An approval by someone without permission is ignored, with a reply that says why.

### Hooks

Hooks are deterministic actions that fact runs as the factory identity in the stage job. They are written by the team, not proposed by an agent, so they are not subject to `outputs`.

```yaml
hooks:
  before:
    - check: acceptance-criteria
    - run: ./scripts/factory-preflight.sh
      env:
        API_TOKEN: { secret: FACT_PREFLIGHT_TOKEN }
  after:
    - if: done
      set-status: In Review
    - if: failed
      add-label: needs-human
    - comment: "{{ stage.description }}: {{ stage.outcome }}."
```

| Action | Meaning | Needs |
| --- | --- | --- |
| `check: <name>` | A built-in check. Fails the hook on a negative result. v1: `acceptance-criteria` (the task description has a checklist or an "Acceptance criteria" heading), `linked-task` (the pull request references the task), `ci-green` (all required checks on the pull request head passed). | `ci-green` needs `checks.read` on the repository adapter. |
| `run: <command>` | A command in a checkout of the target repository, in the stage job. Exit `0` passes. Gets `FACT_ITEM_ID`, `FACT_ITEM_KIND`, `FACT_STAGE`, `FACT_REPO`, and only the secrets in its `env`. The last 50 lines of output, masked, go into the failure comment. | An event adapter with `hooks.run`. |
| `add-label`, `remove-label` | Change a label on the task. | Project tool adapter `labels`. |
| `set-status: <name>` | Move the task to a project tool status or workflow state. | Project tool adapter `status.set` (GitHub Issues: a Projects single-select field; Linear and Jira: workflow states). |
| `assign: [people]` | Assign the task. | Project tool adapter `assign`. |
| `comment: <template>` | Post a comment on the task. | Any project tool adapter. |

Each action may have `if:` with one outcome or a list (`if: [done, needs-info]`), evaluated against the agent phase's outcome. `if` is only valid in `hooks.after`. A failing `before` hook stops the stage before the agent runs, which costs nothing. Labels and statuses that hooks reference are project tool resources: `fact plan` shows them, and `apply` creates the ones that are missing (owned) or asks to adopt the ones that exist.

### Authority keys

`outputs`, `limits`, `approval`, `auth`, and `hooks` decide what a stage can change, spend, and use, and who must agree. fact treats a change to any of them as a change in authority:

- `fact plan` lists authority changes in their own section, before other changes, with the old and new values.
- A pull request linked to a task in the factory (for example, one an agent opened) that changes an authority key in any agent file or in `_factory.md` pauses the task until a person with at least the `maintain` role (GitHub adapter; other adapters use their closest role) posts `/fact resume`. This is the same pause as for workflow files ([0007](0007-security.md#runtime-controls)); the pause comment names each changed key.

## Frontmatter reference: `_factory.md`

```markdown
---
version: 1
name: acme-web

project-tool:
  provider: github-issues
  intake:
    label: factory
    require-permission: triage
  stage-marker: label
  project: { owner: acme, number: 7 }   # for the set-status hook
  comments:
    include-from: collaborators

repository:
  provider: github
  repo: acme/web

events:
  provider: github-actions
  reconcile-every: 30m

identities:
  github:
    mode: liatrio
    app: fact

profiles:
  claude:
    provider: claude-code-action
    model: sonnet
    auth:
      anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
  cursor:
    provider: cursor
    model: composer-2
    auth:
      api-key: { secret: FACT_CURSOR_API_KEY }

defaults:
  profile: claude
  limits: { timeout: 30m, max-turns: 50, budget: 5usd, cooldown: 1m }

limits:
  max-items-in-flight: 3
  max-runs-per-item: 10
  max-runs-per-day: 50
  budget-per-day: 100usd
---
The acme-web factory: Claude plans, codes, and reviews; a maintainer approves the spec and merges.
```

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `version` | integer | `1` | Format major version. See [Versioning](#versioning). |
| `name` | string | target repository name | `^[a-z][a-z0-9-]{0,31}$`. Used in names fact creates (identity names, job names, concurrency groups). |
| `project-tool` | provider block | see below | Where tasks live and how their stage is shown. |
| `repository` | provider block | see below | Where code, branches, and pull requests live. |
| `events` | provider block | see below | What runs `fact` when something happens. |
| `identities` | map | adapter defaults | Bot identities, keyed by system. |
| `profiles` | map | — | Named sets of agent keys (`provider`, `model`, `auth`, `tools`, `limits`, `adapter`, ...). Agent files select one with `profile:`. Not `outputs`. |
| `defaults` | map | — | Agent keys every agent file inherits. Not `outputs`, `name`, `description`, `intent`, or `trigger`. |
| `limits` | map | see below | Factory-wide limits across all agents and tasks. |
| `security` | map | — | Risk acceptances for lint rules. |

Platform guardrails are not a key in `_factory.md`. An org policy applies to the factory from outside it ([0008](0008-guardrails.md)).

Without `_factory.md`, fact uses the defaults for the current repository's remote. For a GitHub remote: `project-tool: github-issues` with the default intake label, `repository: github` from the remote, `events: github-actions`, a new GitHub App named `<name>-factory`, and the built-in limits. A factory on any other project tool needs `_factory.md`.

### Inheritance

Each agent file's effective settings are merged in this order, later wins:

1. Built-in defaults.
2. `defaults` in `_factory.md`.
3. The profile named by `profile` (from the agent file, or from `defaults.profile`).
4. The agent file's frontmatter.

Maps merge key by key. Lists and scalars replace. An explicit `null` removes an inherited value. `fact plan --explain <id>` and `fact graph --settings` show each effective value with the file and line it came from.

### Provider blocks

`project-tool`, `repository`, and `events` are provider blocks. So is each agent's effective `provider` plus its `adapter` settings.

| Key | Description |
| --- | --- |
| `provider` | Selects the adapter. |
| `identity` | Key in `identities` this adapter acts as. Defaults to the adapter's declared identity (GitHub adapters: `github`). |
| other keys | Adapter settings, validated by the adapter's schema. See [Adapter settings](#adapter-settings). |

| Kind | First-release values | Reserved (rejected with "planned") |
| --- | --- | --- |
| `project-tool` | `github-issues` | `linear`, `jira`, `vercel` |
| `repository` | `github` | `gitlab` |
| `events` | `github-actions` | `gitlab-ci`, `schedule` |
| agent `provider` | `claude-managed`, `cursor`, `claude-code-action` | `claude-cloud` (experimental, after v0.1), `devin`, `copilot`, `codex` |

Every project tool adapter provides the same core concepts, so agent files do not change when the project tool changes:

| Concept | Meaning | GitHub Issues adapter |
| --- | --- | --- |
| Task | The unit of work. Prompts call it `item`. | An issue. |
| Intake rule | What makes a task enter the factory, and who may do it. | A label, applied by someone with at least `require-permission`. |
| Stage marker | Where a person sees a task's stage and status. | Labels, or a Projects field. |
| Task record | The factory's machine-readable record for a task. | One factory-authored comment with a hidden block. |
| Handoff | A stage's result, readable by the next stage. | The summary in the task record, plus any applied `comment` or pull request. |
| Comment filter | Which comments are trusted enough to reach agents and to count as commands. | Author association. |

### `limits` (factory-wide)

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `max-items-in-flight` | integer | `5` | New intakes above this get a comment and wait (status `queued`). |
| `max-runs-per-item` | integer | `10` | Hard stop across all stages and loops for one task. |
| `max-runs-per-day` | integer | `50` | Agent runs per day across the factory, counted from task records updated in the last 24 hours. |
| `budget-per-day` | amount | `none` | Count reported charges in the last 24 hours, including both endpoints. A comment cannot renew an old charge. Missing charge history blocks admission when a budget is set. |

Per-agent limits are set in agent files or in `defaults.limits`, not here.

### `security`

Risk acceptances for lint rules ([0007](0007-security.md)). Each needs a reason and an expiry date.

```yaml
security:
  accept:
    - rule: MW-S001
      agent: reviewer
      reason: "Public OSS repo; review agent has no secrets and no network beyond the code host."
      expires: 2027-03-31
```

`rule` is a security rule id (`MW-S016` cannot be accepted). `agent` is optional: without it the acceptance covers the finding in every agent file and the factory-wide findings; with it, only that agent's. `expires` is `YYYY-MM-DD` and the acceptance holds through that day. An acceptance with no reason, no expiry, or an expired one is `MW-S016`, and it does not hide the finding it names. `fact validate` lists the acceptances it honored as `accepted risk` lines. An unknown key is `MW0410`, a malformed entry or an unknown rule is `MW0424`, and an `agent` that does not exist is `MW0204`.

## Secret references

A secret reference names where a value lives. It never contains the value. References can appear in `auth`, `mcp-servers`, hook `env`, and `adapter` settings, in any file.

```yaml
api-key: { secret: FACT_CURSOR_API_KEY }               # a secret in the event adapter's store
api-key: { secret: FACT_CURSOR_API_KEY, scope: org }   # explicit scope, if the store has scopes
api-key: { secret: FACT_CURSOR_API_KEY, scope: org-all } # org secret shared with every repository; fails lint MW-S014
app-id:  { variable: FACT_APP_ID }                     # a non-secret variable in the same store
api-key: { env: CURSOR_API_KEY }                     # local runs only (`fact run --local`); rejected in jobs
```

`secret` and `variable` resolve in the secret store of the event adapter, because that is where stage jobs run (for GitHub Actions: Actions secrets and variables). fact collects the references of each agent file after inheritance, so each stage's job gets only its own secrets.

Rules:

- A plain string where a reference is expected is an error (`MW0201`), even if it looks like a name. A reference with a bad form or name is `MW0203`.
- `fact validate` scans every file in the directory, frontmatter and body, for known token shapes and fails with `MW0202` if it finds one. Each adapter contributes its vendor's shapes (for example `ghp_` and `github_pat_` for GitHub, `sk-ant-` for Anthropic, `lin_api_` for Linear) plus PEM headers.
- Secret names must match `^[A-Z_][A-Z0-9_]*$`. The event adapter may add rules (GitHub Actions rejects names that start with `GITHUB_`).

## The prompt body

The body of an agent file is a [MiniJinja](https://github.com/mitsuhiko/minijinja) template rendered in strict mode: an undefined variable is an error at `validate` time, not at run time. The body must not be empty (`MW0407`). Prompts use only the neutral context below, so a prompt keeps working when the project tool or code host changes. fact adds a short preamble after the body that lists the agent's output kinds and limits, and the result format its adapter expects.

| Variable | Content |
| --- | --- |
| `factory.name`, `repo.full_name`, `repo.default_branch`, `repo.url` | Factory and code repository facts. |
| `stage.id`, `stage.description`, `stage.intent`, `stage.attempt`, `stage.branch`, `stage.outcome` | Current stage. `stage.outcome` is only defined in `hooks.after` and `approval.after` templates. |
| `item.key`, `item.slug`, `item.title`, `item.url`, `item.author`, `item.project_tool` | Task facts from the project tool. Trusted metadata. |
| `item.body`, `item.comments` | Untrusted text. Comments are filtered by the project tool adapter's comment filter. |
| `handoffs.<id>` | The latest handoff from that agent. Written by an agent, so untrusted. Only agents upstream in the graph are defined. |
| `pr.number`, `pr.url`, `pr.head`, `pr.base` | For stages on or after a pull request. |
| `review.comments` | For loops back from review. Untrusted. |

`fact validate` checks every template against the variables that its stage can use (`MW0205`). `handoffs.<id>` is defined for the agents upstream of the stage in the flow graph. `pr` is defined for a stage with an `open-pr` output, a stage that a pull request event starts, and the stages downstream of either. `review` is defined for a stage that a `changes-requested` outcome triggers. Hook templates in `defaults` and in profiles apply to many stages, so they may read any `handoffs.<id>`, `pr`, and `review`. The checked templates are the body, each `hooks.*[].comment`, and each `approval.*.message`. A template must also not use a filter, function, or test that does not exist: `untrusted` and the MiniJinja built-ins are available. Rendering is bounded by a fuel limit, so a runaway loop in a template cannot hang `fact validate`.

The `untrusted` filter wraps text in a delimiter block that names its source and author trust level, and escapes any delimiter inside it. Rendering untrusted text without the filter is a lint error (`MW-S013`). See [0007](0007-security.md#prompt-injection).

## The inferred flow graph

No single file shows the whole flow, so fact builds it. Nodes are agent files. An edge `A -> B` labeled `outcome` exists when B's trigger includes `A.outcome`. `intake` is the entry. Unhandled outcomes go to the built-in endings in [Outcomes](#outcomes).

`fact graph` prints it (text by default; `--format mermaid|dot|json`; `--intent` adds each agent's intent), and `fact plan` prints a compact version at the top. Each node shows the agent's `description`, provider, outputs, and limits:

```text
$ fact graph
acme-web · 3 agents · .fact/agents/

  intake ─▶ planner   Write a spec with acceptance criteria on the task.
              │       claude · comment ≤1 · 30m 50 turns $5
              │ ↳ hooks before: check acceptance-criteria
              │ done
              ▼
            coder     Implement the approved spec and open a draft pull request.
              │       claude · open-pr ≤1, comment ≤1 · 45m 60 turns $8 · cooldown 5m
              │ ⏸ approval before: /fact approve by @acme/web-maintainers
              │ ↳ hooks after (done): set-status In Review
              │ done                       ▲
              ▼                            │ changes-requested (max 2 loops)
            reviewer  Review the pull request against the spec.
              │       claude · review ≤1, comment ≤2 · 20m 40 turns $5
              │ ⏸ approval after: pull request merged
              │ done
              ▼
            (task done)
```

### Graph rules (`fact validate`)

| Code | Rule |
| --- | --- |
| `MW0401` | Exactly one agent file has `trigger: intake`. |
| `MW0402` | Every trigger names an existing agent id. Unknown ids get a did-you-mean (`planer.done`: did you mean `planner.done`?). |
| `MW0403` | Every trigger names an outcome the source stage can produce, given its outputs and gates. |
| `MW0404` | No two agent files are triggered by the same `<id>.<outcome>`. v1 has no parallel stages, so two stages would race on one task. A second `intake` is reported once, as `MW0401`. |
| `MW0405` | Every agent file is reachable by triggers from a stage that starts on its own (`intake`, or a `command`, `event`, or `schedule` trigger), or starts on its own. An unreachable file is an orphan. A trigger already reported as `MW0402` or `MW0403` is not reported again. |
| `MW0406` | Every cycle (including a file that triggers itself) has at least one edge with `max-loops`. |
| `MW0407` | Required fields are present after inheritance: `description`, `provider`, `trigger`, and a non-empty body. The error names the inheritance chain it checked. |
| `MW0408` | Warning: an outcome that leads to an unhelpful ending (an unhandled `changes-requested`; a `pr-merged` approval with no `open-pr` output upstream). |
| `MW0409` | File names: valid ids, no reserved `_` names except `_factory.md`, no case collisions; `name`, if present, equals the file name. |
| `MW0410` | Unknown keys, and keys in the wrong file (factory keys in an agent file, agent keys at the top level of `_factory.md`). |
| `MW0411` | Every capability a file needs (hook actions, `tools`, approval `wait-for`, output kinds, completion mode) is not `unsupported` by its adapter. In this version: a Cursor agent needs an `open-pr` output, and `tools` set in an agent file or a profile is rejected on Cursor. The other capabilities arrive with the slices that validate them. |
| `MW0412` | Warning: a trigger cycle where an agent has no team-set limits, or a limit set to `none`. |
| `MW0413` | `description` is missing, longer than one line, or longer than 120 characters; `intent` is longer than 500 characters. |
| `MW0414` | `outputs` is invalid: unknown kind or option (with did-you-mean), `max` outside 1 to 10 or above 1 on `open-pr`, an option the kind does not take (`labels` on `comment`, `draft` or `branch` off `open-pr`), `add-labels` without a `labels` allowlist, a `branch` that does not start with `fact/`, or `outputs` in `defaults` or a profile. |
| `MW0415` | Warning: a limit the team set (in the agent file, a profile, or `defaults`) that the agent's provider cannot enforce. Built-in defaults are not reported. |
| `MW0416` | The factory needs something its identity kind or layout cannot provide: token-only mode (`kind: actions-token`) with more than one target, a Projects field or `set-status` hook, a `ci-green` check or `ci-logs` context, or a factory repository whose agent adapter lacks `repository.remote`. Every case is built, except the `repository.remote` case: both built-in agent adapters support `repository.remote`, so no adapter can trigger it yet. |
| `MW0417` | An agent file has no frontmatter, or its frontmatter is not closed by a line that is exactly `---`. |
| `MW0418` | The frontmatter is not valid YAML. The message names where the parser stopped. |
| `MW0419` | A key is set twice in the same frontmatter. |
| `MW0420` | The frontmatter is over 64 KiB, or nested deeper than the parser budget allows. |
| `MW0421` | A setting has the wrong type, such as a number where text is expected, or a frontmatter that is not a map of settings. |
| `MW0422` | A duration or an amount does not match its grammar. Durations take one unit (`90m`, not `1h30m`); amounts take `usd` (`5usd`, `0.50usd`). |
| `MW0423` | No factory directory was found from the working directory up to the repository root, or the directory cannot be read. |
| `MW0424` | A setting has a value fact does not accept: `_factory.md` `version` is not `1`, `name` is not a valid factory name, `provider` is not an adapter in this fact, or a `trigger` is malformed (not `intake` or `<agent>.<outcome>`, `max-loops` below 1, a built-in `command`, an `event` v1 does not accept, a `schedule` without five fields), or `repository.repos` is wrong (both `repo` and `repos`, empty, over 20, not `owner/name`, listed twice, two repositories with one name, a target label `<prefix>repo:<name>` over GitHub's 50 characters, or the intake label equal to a target label). |

| `MW0201` | A plain string where a secret reference is expected (an `auth` value, a hook action `env` value, an MCP server `env` or `headers` value, `adapter.routine-id`, an identity's `existing.app-id` or `existing.private-key`). A `null` removes an inherited reference and is allowed. |
| `MW0202` | A file in the factory directory holds text with the shape of a known credential. Every file that fact reads is scanned, frontmatter and body, before any other check, so the finding appears even when the file has another error. The message names the kind of token and never prints it. |
| `MW0203` | A secret reference is malformed: not exactly one of `secret`, `variable`, or `env`; a name outside `^[A-Z_][A-Z0-9_]*$` or one that starts with `GITHUB_`; a `scope` on a form other than `secret`; or a `scope` other than `repo`, `org`, or `org-all`. |
| `MW0204` | A `profile` (set in the agent file or by `defaults.profile`) names a profile that `_factory.md` does not define. The message suggests the closest name. It is reported with the layer 4 findings. |
| `MW0205` | A prompt body, a hook `comment`, or an approval `message` does not compile as a strict MiniJinja template: a syntax error, a variable that the stage does not define, or a filter, function, or test that does not exist. See [The prompt body](#the-prompt-body). |

The codes `MW0417` to `MW0424` cover the file and parse checks of layers 1 and 2, and the value checks of layer 3, which the frontmatter splitter, the YAML parser, and the grammars need before the rules above can run.

## Adapter settings

Settings inside provider blocks belong to the adapter named by `provider`. Each adapter publishes a schema; `fact schema` includes them.

### GitHub adapters (first release)

#### Project tool: `provider: github-issues`

Tasks are GitHub issues in the factory's home repository: the one that holds the factory directory. In the default layout that is also the target repository.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `intake.label` | string | `factory` | Applying this label to an issue starts the pipeline. |
| `intake.require-permission` | enum | `triage` | Minimum repository role of the person who applied the intake label: `triage`, `write`, `maintain`, `admin`. `none` fails lint rule `MW-S002` unless accepted. |
| `stage-marker` | enum | `label` | `label` or `project-field`. |
| `project.owner`, `project.number`, `project.field`, `project.status-field` | — | fields `Stage` and `Status` | Required for `stage-marker: project-field` (uses `field`) and for the `set-status` hook (uses `status-field`). Organization-owned projects only in v0.1; `fact plan` fails with `MW1110` if `project.owner` is a user account. fact adds options it needs and never removes options it did not add. |
| `labels.prefix` | string | `fact:` | Prefix for every label fact creates for stage markers. |
| `comments.include-from` | enum | `collaborators` | Which comments agents see and which may give commands: `collaborators` (author association OWNER, MEMBER, or COLLABORATOR) or `anyone`. `anyone` fails lint rule `MW-S011` on public repositories unless accepted. Commands always require `collaborators`. |

Labels fact creates with the default prefix:

| Label | Meaning |
| --- | --- |
| `<intake.label>` | Start the pipeline. Created if missing; adopted with consent if it exists. |
| `fact:stage:<id>` | The task is at agent `<id>`. Exactly one at a time. |
| `fact:running` | A stage phase is executing. |
| `fact:waiting` | An approval gate or a `needs-info` question is waiting for a person. |
| `fact:failed` | The last stage failed. `/fact retry` restarts it. |
| `fact:done` | The pipeline finished. |
| `fact:paused` | A person paused the task, or fact paused it for review. fact does nothing until `/fact resume`. |
| `fact:run:<id>` | Cursor automation mode only: the run marker for agent `<id>`. fact sets it after the stage's gates pass, and the Cursor Automation fires on it ([0004](0004-providers.md#cursor-automation-mode)). |

#### Repository: `provider: github`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `repo` | string | from `git remote get-url origin` | `owner/name` of the one repository the factory works on. |
| `repos` | list | — | Target repositories for a [factory repository](#factory-repository-layout). Mutually exclusive with `repo`. At most 20 in v1. |

#### Events: `provider: github-actions`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `runner` | string or list | `ubuntu-latest` | `runs-on` for generated jobs. A list is passed through as labels (self-hosted runners). |
| `reconcile-every` | duration | `30m` | Cron cadence for `fact-reconcile.yml`. `off` disables it. Minimum `5m`. |
| `setup` | list | — | Steps before `fact` runs, for `run` hooks that need a toolchain. Only `uses` pinned to a full commit SHA (lint `MW-S007`) and `with`. No `run`, no `env`, no `if`. |
| `forward` | boolean | `true` | Factory repository layout only: generate `fact-forward.yml` in each target so pull request events reach the home repository. `false`: reconcile polls the targets instead. |

Generated files, in the home repository: `.github/workflows/fact-signal.yml`, `.github/workflows/fact-stage-<id>.yml` (one per agent file), `.github/workflows/fact-reconcile.yml`. In each target of a factory repository, with `forward: true`: `.github/workflows/fact-forward.yml`. See [0004](0004-providers.md#github-actions-event-adapter).

#### Identity: Anthropic workload identity

`identities.anthropic` says how `claude-managed` agent jobs sign in to the Claude API. Every key is optional, and none is a secret; `fact apply` stores them as Actions variables. See [0006](0006-identity-and-secrets.md#claude-managed-agents).

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `environment` | string | `fact-agents` | The GitHub environment the agent jobs run in. The OIDC subject names it, and `fact apply` creates it. |
| `federation-rule` | string | — | The federation rule id (`fdrl_...`). Sets `ANTHROPIC_FEDERATION_RULE_ID`. |
| `organization` | string | — | The organization UUID. Sets `ANTHROPIC_ORGANIZATION_ID`. |
| `workspace` | string | — | `wrkspc_...`, only for a rule that spans several workspaces. Sets `ANTHROPIC_WORKSPACE_ID`. |
| `service-account` | string | — | `svac_...`, only for a rule that targets several service accounts. Sets `ANTHROPIC_SERVICE_ACCOUNT_ID`. |

#### Identity: `mode: liatrio` or `kind: actions-token`

`identities.github` defaults to the Liatrio-hosted `fact` GitHub App authenticated through GitHub Actions OIDC (`mode: liatrio`, zero GitHub secrets). See [0006](0006-identity-and-secrets.md#github-adapter-the-factory-github-app) and [0010](0010-github-identity-broker.md).

`mode: liatrio` (default):

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `mode` | enum | `liatrio` | `liatrio` (default) uses the hosted OIDC token broker (`https://broker.fact.liatr.io`). |
| `app` | string | `fact` | Slug of the GitHub App installed on the repository. |
| `broker-url` | string | `https://broker.fact.liatr.io` | Token broker base URL. Point to your own deployment to self-host the broker ([0010](0010-github-identity-broker.md#deployment-and-self-hosted-setup)). |
| `audience` | string | same as `broker-url` | OIDC token audience requested from GitHub Actions. |
| `environment` | string | `fact-agents` | GitHub deployment environment used by generated jobs. `fact apply` configures it with a deployment branch policy allowing the default branch only. |

`kind: actions-token` is the reduced token-only mode: no app, the workflow's own `GITHUB_TOKEN`, and stages chained with `workflow_dispatch`. It has no other keys. It supports a single target repository, no Projects, and no CI on factory pull requests; `fact validate` rejects factories that need those (`MW0416`).

Details in [0006](0006-identity-and-secrets.md#github-adapter-the-factory-github-app) and [0010](0010-github-identity-broker.md).

### Agent adapter settings

Under `auth` (credentials) and `adapter` (everything else) in an agent file or profile:

| Adapter | `auth` | `adapter` | Notes |
| --- | --- | --- | --- |
| `cursor` | `api-key` | `mode` (`api`, default, or `automation`), `environment` (named Cursor cloud environment), `model-params`, `completion` (`event` or `poll`); with `mode: automation`, `experimental: true` | `tools`, `max-turns`, and `budget` are not enforced. In `automation` mode a Cursor Automation owns the trigger and fact cannot enforce `outputs` before the write. See [0004](0004-providers.md#cursor-cloud-agents) and [automation mode](0004-providers.md#cursor-automation-mode). |
| `claude-managed` | none | none | Signs in with workload identity federation ([`identities.anthropic`](#identity-anthropic-workload-identity)). `tools` narrows the stage's toolset; `budget` is native, `timeout` emulated, `max-turns` not enforced. Needs `events: github-actions` and `repository: github`. See [0004](0004-providers.md#claude-managed-agents). |
| `claude-code-action` | `anthropic-api-key` or `claude-code-oauth-token` | `action-ref` (resolved to a SHA in the lock) | Needs `events: github-actions` and `repository: github`. See [0004](0004-providers.md#claude-code-action). |
| `claude-cloud` | `routine-token` | `routine-id` (variable ref), `experimental: true` | The routine is created in the Claude web UI (`manual`). See [0004](0004-providers.md#claude-cloud-scheduled-tasks-experimental). |

## `fact.lock`

Written only by `fact`, in the factory directory. Committed. TOML, so it diffs cleanly and is never mistaken for an agent file.

```toml
# This file is generated by fact. Do not edit.
lock_version = 1
format_version = 1

[fact]
version = "0.1.0"
sha256.x86_64-unknown-linux-gnu = "9f2c..."
sha256.aarch64-unknown-linux-gnu = "41ab..."

[adapters]
github-issues = { api = "rest-2022-11-28" }
github-actions = { generator = 1 }
cursor = { api = "v1" }
claude-code-action = { inputs = "v1" }

[adapters.github-actions.actions]
"anthropics/claude-code-action" = { ref = "v1", sha = "0123456789abcdef0123456789abcdef01234567" }

[files]
# Digest of each file's normalized frontmatter and body.
"_factory.md" = "sha256:1a0c..."
"planner.md" = "sha256:77de..."
"coder.md" = "sha256:5d1e..."
"reviewer.md" = "sha256:c903..."

[graph]
# Digest of the inferred graph, so a trigger change shows up as a flow change in review.
digest = "sha256:e41b..."

[policy]
# Present only when an org policy covers the factory. See 0008.
source = "acme/.github//fact/policy.md"
commit = "3f2a91c0d4e5b6a7980123456789abcdef012345"
digest = "sha256:b7d2..."
# ignored = true   # written only when `fact apply --ignore-policy` was used
```

`fact plan` reports when the lock is stale (a file digest changed, or the running `fact` is newer than `[fact].version`) and names the files. It also reports when the policy at `[policy].source` has a different digest. `fact apply` updates it.

Every change to the directory goes through `fact apply`, including a prompt-only edit, where apply only rewrites the lock. At run time, `fact run` compares the files at the job's commit with the lock. If a digest differs, it does not guess which generated resources are out of date: it marks the task `failed` with reason `lock-stale` and says to run `fact apply`. `fact validate --locked` makes the same check without network (it needs no policy fetch), so a pull request that edits an agent file without updating the lock fails review CI before it merges. A `[policy]` table records the org policy's location, commit, and digest, and whether `apply` ignored it ([0008](0008-guardrails.md#evaluation)).

Built in slice 21, except the parts that need later slices:

- `fact apply` writes the lock beside the agent files, after the workflows, and `fact plan` shows it as a file to write. The plan names the reason on its own lines: `digests: coder.md`, `new files: x.md`, `removed files: y.md`, `the flow graph changed`, `fact 0.1.0 → 0.1.1`, `adapter settings changed`, `actions: actions/checkout`. A lock that cannot be read is replaced, and the plan says why.
- A file digest is `sha256:` and the SHA-256 of the file's bytes as written, so any change to a file changes it, including a change of spacing. The graph digest is taken over the stages and edges without their positions, so it changes with a trigger and not with a prompt.
- `[adapters.github-actions.actions]` lists each action that a generated job uses, with the tag and the commit SHA that the job is pinned to. These are the pins that ship with `fact`. `fact plan` and `fact apply` ask GitHub which commit each tag names now and warn with `MW0617` when it is not the pinned one. The jobs keep the pin. The warning is a check: a tag that cannot be resolved says nothing. `action-ref` is not a setting yet, so there is no user choice to resolve.
- `fact validate --locked` exits `3` with `MW0614` (no lock), `MW0616` (unreadable), or `MW0615` (a file or the graph differs). It compares files and the graph only, and it makes no request. A newer `fact` than the one in `[fact].version` is the business of `fact plan`, because it says nothing about the files.
- Not built: `sha256` of the `fact` binaries under `[fact]` (they need the release checksums), the `cursor` and `claude-code-action` adapter tables (no run-time adapter reads them yet).
- The prepare job of `fact run stage` compares each file's digest with the lock before any hook runs. A file with other text than the lock records, or that the lock lists and the commit lacks, fails the stage with reason `lock-stale` and the summary "lock-stale: fact.lock does not match the files (coder.md); run `fact apply`". A factory with no lock, a lock that cannot be read, and a new file that the lock does not list all pass: a new file has no generated job that could be out of date.

## Durations and amounts

Durations are strings like `90s`, `30m`, `2h`, `1d`. Fixed grammar `^\d+(s|m|h|d)$`, so `1h30m` is rejected with a hint. Amounts are `^\d+(\.\d{1,2})?usd$`, for example `5usd` or `0.50usd`. Other currencies are rejected in v1.

## Validation layers

`fact validate` runs these in order and reports all findings from a layer before stopping:

1. **Files.** Directory discovery, file names (`MW0409`), frontmatter fences present and closed. The token-shape scan (`MW0202`) runs here, over every file, and its findings come first; it does not stop the later layers from reporting.
2. **Parse.** YAML syntax in each frontmatter, duplicate keys (rejected), budgets on depth and size.
3. **Shape.** Types, unknown keys and key placement (`MW0410`), enums, `description` and `intent` (`MW0413`), `outputs` (`MW0414`), durations and amounts, adapter settings schemas. Each error carries a span in the right file.
4. **Inheritance.** Merge `_factory.md` defaults and profiles into each agent file; then required fields (`MW0407`).
5. **Graph.** Build the flow graph and apply the [graph rules](#graph-rules-fact-validate).
6. **Semantics.** References resolve (profiles, `MW0204`; identities, secret names, `MW0201`, `MW0203`), adapters are compatible, capabilities are supported (`MW0411`, `MW0415`), prompt bodies and hook templates compile in strict mode against the context for that stage (`MW0205`). Layer 6 runs when the layers before it find no errors.
7. **Security lint.** Rules in [0007](0007-security.md), evaluated per agent file on its effective settings and its place in the graph. Layer 7 runs when the graph and the facts exist, which means layers 1 to 6 found no errors; its findings never stop layer 8, so the policy still sees a factory with lint errors.
8. **Policy.** The org policy, if one applies ([0008](0008-guardrails.md#evaluation)).

## Schema generation

- The frontmatter types derive `serde::Deserialize` and `schemars::JsonSchema`. There are two schemas: `schema/v1/agent.json` and `schema/v1/factory.json`. Adapter settings are separate types, combined into tagged unions on `provider`.
- Every object type uses `#[serde(deny_unknown_fields)]`, so the schemas have `additionalProperties: false`, with a `patternProperties` entry for `^x-` keys.
- `outputs` is an object whose property names are the output kinds; each kind has its own options type, so `labels` on `comment` fails in the schema as well as in fact.
- `limits` values are typed: durations and amounts by pattern, `max-turns` as an integer from 1 to 1000, each also accepting `none`.
- `description` has `maxLength: 120` and a pattern without line breaks; `intent` has `maxLength: 500`.
- `fact schema [agent|factory]` prints them. CI checks that the committed files match the generated ones (golden files; see [0009](0009-testing-and-evals.md)).
- Doc comments on Rust fields become schema `description`s. Write them for users.

### Editor setup

v0.1 ships no editor extension. It publishes the schemas and documents editor setup:

- **Published schemas.** Each release attaches `agent.json`, `factory.json`, and `policy.json` to its release, and the files are committed under `schema/v1/` so they have stable raw URLs per tag. `fact schema --out <dir>` writes the schemas matching the local `fact` version.
- **Frontmatter is not a YAML file**, so yaml-language-server does not validate it in place. The documented setup uses `fact` itself: `fact validate --watch` re-checks the directory on save, and its diagnostics feed the editor's problem list. The setup guide has a VS Code task with a problem matcher for the `--> file:line:col` lines in fact's output, and the equivalents for Neovim (`makeprg` and `errorformat`) and JetBrains (a file watcher).
- **Completion while drafting.** The guide shows how to draft frontmatter in a scratch `.yaml` file with a `# yaml-language-server: $schema=<url>` first line, for completion and hover docs from the published schema, then paste it into the agent file.

## Parser choice

`serde_yaml` is deprecated and archived. fact uses [serde-saphyr](https://github.com/bourumir-wyngs/serde-saphyr) for each frontmatter block:

- It deserializes directly into typed structs, so shape errors come from the same pass as parsing.
- It has `Spanned<T>`, which keeps the line and column of a value. fact offsets spans by the frontmatter's start line, so diagnostics point at the exact line in the Markdown file.
- It rejects duplicate keys by default.
- It supports input budgets (depth, size, alias expansion), which bounds the "billion laughs" class of input.
- It does not construct objects from YAML tags.
- It is actively maintained (2.2.0, November 2026) and fuzz-tested.

The frontmatter split is fact's own small function: the file must start with a `---` line, and the block ends at the next line that is exactly `---`. No other fence style is accepted.

Alternatives considered: `serde_yml` is unmaintained and marked deprecated by its own author. `saphyr` and `yaml-rust2` produce an untyped tree; fact would need a second pass to map it to types and carry spans by hand. `marked-yaml` keeps spans well but is less active. The types use internally tagged enums (on `provider` and on trigger forms) because serde-saphyr's README notes that `Spanned<T>` inside untagged enums loses location.

## Versioning

- `version` in `_factory.md` is the format major version for the whole directory. A v1 `fact` reads only `version: 1`.
- Within a major version, changes are additive: new optional keys, new enum values, new adapters, new output kinds, new hook actions, new checks.
- A new value that an older `fact` does not know is an error in that older `fact` with the hint "this factory needs fact >= X; run `fact self update`". The lockfile's `[fact].version` gives the minimum.
- A breaking change bumps `version`. `fact migrate` rewrites the files in place, preserving comments where serde-saphyr's `Commented<T>` allows, and shows a diff first. The previous major version is supported for at least two minor releases after the new one ships.
- Jobs always run the exact `fact` version in the lockfile, with checksum verification, so a teammate's newer local `fact` cannot change production behaviour until someone runs `apply` and commits the result.
