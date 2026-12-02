# 0002: Agent file format

- Status: Draft
- Applies to: format `version: 1`

A factory is defined only by Markdown files in one directory: one file per agent, plus an optional `_factory.md` for shared settings. There is no other config file. Each agent file's YAML frontmatter holds everything about that agent: which provider runs it, the model, credentials (as references), what triggers it, what it produces, the human approvals around it, and deterministic hooks before and after it. The Markdown body is the prompt. mw reads all files and infers the factory's flow graph from the triggers.

This follows the Markdown-with-frontmatter pattern of GitHub Agentic Workflows and Claude Code subagents (see [prior art](../prior-art.md)). The Rust types in `millwright-config` are the source of truth; the JSON Schemas for the frontmatter are generated from them (see [Schema generation](#schema-generation)). If this document and the types disagree, the types win and this document has a bug.

## The factory directory

Default location: `.millwright/agents/`. Example:

```text
.millwright/agents/
├── _factory.md        # optional: tracker connection, identities, profiles, defaults, limits
├── planner.md         # agent: writes a spec on the task
├── coder.md           # agent: opens a pull request
├── reviewer.md        # agent: reviews the pull request; a human merges after it
└── millwright.lock    # written by mw only
```

| File | Required | Written by | Purpose |
| --- | --- | --- | --- |
| `<id>.md` | at least one | human (or `mw init`) | One agent. The file name without `.md` is the agent's id: `^[a-z][a-z0-9-]{0,23}$`. |
| `_factory.md` | no | human (or `mw init`) | Shared settings and defaults that agent files inherit. Its body is a human description of the factory, never sent to an agent. |
| `millwright.lock` | yes after first `apply` | `mw` only | Pins the `mw` version used at run time, adapter versions, and the format version. |
| `README.md` | no | human | Ignored by mw, so teams can document the directory. |

Rules:

- Every other `*.md` file in the directory is an agent file. Names that start with `_` are reserved; `_factory.md` is the only one in v1, and any other is an error (`MW0409`).
- Subdirectories are not read in v1.
- Two files whose names differ only by case are an error, because ids are lowercase and some file systems are not case-sensitive.

Discovery: mw looks for `.millwright/agents/` in the current directory, then walks up to the version-control root. `--dir <path>` (env `MW_DIR`) and `-C <dir>` override it. Paths in frontmatter are relative to the factory directory.

### Where the directory lives

The directory does not have to live in the repository the factory works on:

| Layout | Example | Notes |
| --- | --- | --- |
| In the target repository | `acme/web/.millwright/agents/` | Simplest. The first release is tested with this layout. |
| In a folder of a monorepo | `platform/factories/web/` | Use `--dir`. |
| In a separate factory repository | `acme/factories/web/`, with `repository` in `_factory.md` pointing at `acme/web` | Generated job files still go where the event adapter needs them (for GitHub Actions, the target repository). Those jobs fetch the directory at the commit recorded in `millwright.lock`. |

**OPEN (Q-DEF-LOCATION):** for the separate-repository layout, how generated jobs authenticate to read the directory (a read-only credential for the factory repository, or a copy rendered into the target repository at apply time), and how `mw plan` shows a change that has not reached the target. The first release documents the layout and tests only the in-repository case.

## An agent file

```markdown
---
description: Implement the approved spec and open a draft pull request.
profile: cursor                    # provider, model, and auth come from _factory.md
trigger:
  - planner.done
  - { on: reviewer.changes_requested, max_loops: 2 }
output: pull_request
branch: "mw/{item.key}-{item.slug}"
timeout: 2h
context: [handoffs, task]
approval:
  before:                          # a person approves the spec before coding starts
    approvers: ["@acme/web-maintainers"]
    wait_for: command              # a trusted reply "/mw approve" or "/mw reject" on the task
hooks:
  after:
    - if: done
      set_status: In Review        # move the task in the tracker (a Projects field on GitHub)
---
You are the coding stage of the {{ factory.name }} software factory for {{ repo.full_name }}.

Implement the spec below on branch `{{ stage.branch }}`. Keep the change small.
Run the tests before you finish. Do not edit files under `.github/` or `.millwright/`.

## Spec

{{ handoffs.planner | untrusted }}

## Task

{{ item | untrusted }}
```

### Stage lifecycle

Each agent file is one stage. When its trigger fires for a task, mw runs these phases in order. Every phase except the agent is optional.

| Phase | Defined by | What happens | Outcome if it stops the stage |
| --- | --- | --- | --- |
| 1. Approval before | `approval.before` | mw asks the approvers and marks the task waiting. | `rejected` |
| 2. Hooks before | `hooks.before` | Deterministic actions in order, as the factory identity. | `failed` (reason `hook`) |
| 3. Agent | the rest of the frontmatter and the body | mw renders the prompt and dispatches it. | `failed`, `needs_info`, or `changes_requested` (review agents) |
| 4. Hooks after | `hooks.after` | Deterministic actions, optionally conditional on the agent's outcome. | `failed` (reason `hook`); the agent's result is kept |
| 5. Approval after | `approval.after` | Only after a success-like agent result. mw asks the approvers and marks the task waiting. | `rejected` or `changes_requested` |

When all phases pass, the stage's outcome is `done`. mw then emits `<id>.<outcome>`, which triggers the next stage, if any.

## Frontmatter reference: agent files

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `description` | string | required | One line. Shown in `mw plan`, `mw graph`, and `mw status`. |
| `name` | string | id | Display name. |
| `profile` | string | — | A profile from `_factory.md`. Its keys apply before this file's keys. |
| `provider` | enum | from profile or defaults | Agent adapter: `cursor`, `claude-code-action`, `claude-cloud` (experimental). Reserved: `devin`, `copilot`, `codex`. |
| `model` | string | adapter default | Vendor model id. Passed through. `mw doctor` checks it when the vendor lists models. |
| `auth` | map of secret refs | from profile | Adapter-specific credential references. Never values. |
| `trigger` | trigger or list | required | What starts this stage. See [Triggers](#triggers). |
| `output` | enum or object | required | `task_comment`, `pull_request`, or `pr_review`. Object form adds `heading` and `schema`. See [Outputs](#outputs-and-outcomes). |
| `branch` | template | `mw/{item.key}-{item.slug}` | For `pull_request` output. Must start with `mw/`. |
| `draft` | bool | `true` | Open pull requests as drafts. |
| `context` | list | `[handoffs]` | Extra context: `handoffs`, `task`, `pr_diff`, `ci_logs`, `files: [glob]`. |
| `tools` | list | per output | Tool allowlist for the agent, for adapters with `tools.restrict`. |
| `mcp_servers` | list | `[]` | MCP servers, with secret refs in headers or env. |
| `permissions` | map | computed | Optional narrowing of the code host and tracker permissions this stage gets. Can only remove permissions mw computed, never add. |
| `timeout` | duration | `1h` | After this, reconcile marks the stage `failed` with reason `timeout`. Approval waits are not counted. |
| `retries` | integer | `0` | Automatic retries on `failed` from the agent phase. |
| `completion` | enum | `event` | `event` or `poll`. See [0004](0004-providers.md#completion). |
| `approval` | object | — | Human gates. See [Approvals](#approvals). |
| `hooks` | object | — | Deterministic actions. See [Hooks](#hooks). |
| `vars` | map | — | Static values available to the prompt as `vars.<key>`. |
| adapter keys | — | — | Keys only one adapter understands, for example `environment` (cursor) or `action_ref` (claude-code-action). See [Agent adapter keys](#agent-adapter-keys). |

Factory-level keys (`version`, `name`, `coordination`, `repository`, `events`, `identities`, `profiles`, `defaults`, `limits`, `security`, `extends`) are errors in an agent file (`MW0410`), with a hint to move them to `_factory.md`.

Unknown keys are errors, with a did-you-mean suggestion. Keys that start with `x-` are ignored, so teams can attach their own metadata. A typo in a security setting must not pass silently.

### Triggers

| Trigger | Meaning |
| --- | --- |
| `intake` | A task entered the factory through the coordination adapter's intake rule. Exactly one agent file must have it. |
| `<id>.<outcome>` | Another stage finished with that outcome, for example `planner.done` or `reviewer.changes_requested`. |
| `{ on: <id>.<outcome>, max_loops: <n> }` | The same, with a bound. Required on any edge that closes a cycle. |
| `{ command: "/mw <word>" }` | A trusted commenter posted the command on a task already in the pipeline. `/mw approve`, `/mw reject`, `/mw retry`, `/mw pause`, `/mw resume`, and `/mw cancel` are built in and reserved. |
| `{ event: <adapter-event> }` | Advanced. A raw event from the event or repository adapter for a task already in the pipeline. Each adapter lists the events it supports. |
| `{ schedule: "<cron>" }` | For every task currently waiting on this stage's other triggers, on a schedule. Rare. |

A list means "any of these".

### Outputs and outcomes

| `output` | Agent result | Possible stage outcomes |
| --- | --- | --- |
| `task_comment` | A handoff comment on the task. | `done`, `failed`, `needs_info` |
| `pull_request` | A pull request linked to the task. | `done`, `failed`, `needs_info` |
| `pr_review` | A review with a verdict: `approve` or `request_changes`. | `done` (approved), `changes_requested`, `failed` |

Gates add outcomes: `approval.before` or `approval.after` adds `rejected`; `approval.after` with `wait_for: pr_approval` adds `changes_requested`. `mw validate` computes each stage's outcome set and rejects triggers that name an outcome the stage cannot produce.

Object form:

```yaml
output:
  type: task_comment
  heading: "## Spec"
  schema:                    # optional structured output, validated by mw after every run
    type: object
    required: [summary, acceptance_criteria]
    properties:
      summary: { type: string }
      acceptance_criteria: { type: array, items: { type: string } }
      questions: { type: array, items: { type: string } }
```

What happens to an outcome that no stage is triggered by:

| Unhandled outcome | Result |
| --- | --- |
| `done` | The task is done. |
| `needs_info` | Built in: mw posts the agent's questions, marks the task waiting, and reruns the stage on a trusted reply. |
| `failed` | The task is marked failed. `/mw retry` restarts the stage. |
| `rejected` | The task is closed (status `closed`). |
| `changes_requested` | The task is marked failed with reason `unhandled_changes`, and `mw validate` warns (`MW0408`). |

### Approvals

`approval.before` and `approval.after` are human gates. mw never completes a gate itself.

```yaml
approval:
  after:
    wait_for: pr_merged                  # command | signal | pr_approval | pr_merged
    approvers: ["@acme/web-maintainers"] # people or teams who are asked; also who may approve
    min_role: write                      # minimum permission of whoever approves
    message: |                           # optional template posted with the request
      The review agent approved {{ pr.url }}. Merge it to finish, or close it to stop.
```

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `wait_for` | enum | `command` | What counts as approval. |
| `approvers` | list | — | People or teams to notify. If set, only they may approve. |
| `min_role` | enum | `write` | Minimum permission of the person who approves, checked by the coordination or repository adapter. |
| `message` | template | built in | Text of the request, rendered with the prompt context. |
| `signal` | map | — | For `wait_for: signal`: the tracker action that means approve or reject. Adapter settings (GitHub Issues: `{ approve_label: approved, reject_label: rejected }`; a Linear adapter would use workflow states). |

| `wait_for` | Approve | Reject or other | Needs |
| --- | --- | --- | --- |
| `command` | A trusted `/mw approve` reply on the task | `/mw reject` | Any coordination adapter. |
| `signal` | The tracker action in `approve` | The tracker action in `reject` | A coordination adapter with `approval.signal`. |
| `pr_approval` | An approving review by a permitted person | A changes-requested review: outcome `changes_requested` | A repository adapter with `pr.review`; only on pull-request stages or after them. |
| `pr_merged` | The pull request is merged | Closed without merge: `rejected` | A repository adapter; only after a stage with `output: pull_request` or later. |

mw posts one comment that says what the person must do, notifies the approvers (the adapter maps this to review requests, assignment, or mentions), and sets the task to waiting. An approval by someone without permission is ignored, with a reply that says why.

### Hooks

Hooks are deterministic actions that mw runs as the factory identity in the stage job. They replace separate "step" stages.

```yaml
hooks:
  before:
    - check: acceptance-criteria
    - run: ./scripts/factory-preflight.sh
      env:
        API_TOKEN: { secret: MW_PREFLIGHT_TOKEN }
  after:
    - if: done
      set_status: In Review
    - if: failed
      add_label: needs-human
    - comment: "Stage {{ stage.id }} finished with {{ stage.outcome }}."
```

| Action | Meaning | Needs |
| --- | --- | --- |
| `check: <name>` | A built-in check. Fails the hook on a negative result. v1: `acceptance-criteria` (the task description has a checklist or an "Acceptance criteria" heading), `linked-task` (the pull request references the task), `ci-green` (all required checks on the pull request head passed). | `ci-green` needs `checks.read` on the repository adapter. |
| `run: <command>` | A command in a checkout of the target repository, in the stage job. Exit `0` passes. Gets `MW_ITEM_ID`, `MW_ITEM_KIND`, `MW_STAGE`, `MW_REPO`, and only the secrets in its `env`. The last 50 lines of output, masked, go into the failure comment. | An event adapter that runs jobs with a checkout. |
| `add_label`, `remove_label` | Change a label on the task. | Coordination adapter `labels`. |
| `set_status: <name>` | Move the task to a tracker status or workflow state. | Coordination adapter `status.set` (GitHub Issues: a Projects single-select field; Linear and Jira: workflow states). |
| `assign: [people]` | Assign the task. | Coordination adapter `assign`. |
| `comment: <template>` | Post a comment on the task. | Any coordination adapter. |

Each action may have `if:` with one outcome or a list (`if: [done, needs_info]`), evaluated against the agent phase's outcome. `if` is only valid in `hooks.after`. A failing `before` hook stops the stage before the agent runs, which costs nothing. Labels and statuses that hooks reference are tracker resources: `mw plan` shows them, and `apply` creates the ones that are missing (owned) or asks to adopt the ones that exist.

## Frontmatter reference: `_factory.md`

```markdown
---
version: 1
name: acme-web

coordination:
  provider: github-issues
  intake:
    label: factory
    require_permission: triage
  stage_marker: label
  project: { owner: acme, number: 7 }   # for the set_status hook
  comments:
    include_from: collaborators

repository:
  provider: github
  repo: acme/web

events:
  provider: github-actions
  reconcile_every: 30m

identities:
  github:
    kind: github-app
    name: acme-web-factory

profiles:
  claude:
    provider: claude-code-action
    model: sonnet
    auth:
      anthropic_api_key: { secret: MW_ANTHROPIC_API_KEY }
  cursor:
    provider: cursor
    model: composer-2
    auth:
      api_key: { secret: MW_CURSOR_API_KEY }

defaults:
  profile: claude
  timeout: 1h
  draft: true

limits:
  max_items_in_flight: 3
---
The acme-web factory: Claude plans and reviews, Cursor codes, a maintainer merges.
```

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `version` | integer | `1` | Format major version. See [Versioning](#versioning). |
| `name` | string | target repository name | `^[a-z][a-z0-9-]{0,31}$`. Used in names mw creates (identity names, job names, concurrency groups). |
| `coordination` | provider block | see below | Where tasks live and how their stage is shown. |
| `repository` | provider block | see below | Where code, branches, and pull requests live. |
| `events` | provider block | see below | What runs `mw` when something happens. |
| `identities` | map | adapter defaults | Bot identities, keyed by system. |
| `profiles` | map | — | Named sets of agent keys (`provider`, `model`, `auth`, adapter keys, and any other agent key). Agent files select one with `profile:`. |
| `defaults` | map | — | Agent keys every agent file inherits. |
| `limits` | map | see below | Concurrency and budget limits. |
| `security` | map | — | Risk acceptances for lint rules. |
| `extends` | — | — | **Reserved** for guardrails ([0008](0008-guardrails-open-question.md)). Rejected by v1. |

Without `_factory.md`, mw uses the defaults for the current repository's remote. For a GitHub remote: `coordination: github-issues` with the default intake label, `repository: github` from the remote, `events: github-actions`, a new GitHub App named `<name>-factory`, and default limits. A factory on any other tracker needs `_factory.md`.

### Inheritance

Each agent file's effective settings are merged in this order, later wins:

1. Built-in defaults.
2. `defaults` in `_factory.md`.
3. The profile named by `profile` (from the agent file, or from `defaults.profile`).
4. The agent file's frontmatter.

Maps merge key by key. Lists and scalars replace. An explicit `null` removes an inherited value. `mw plan --explain <id>` and `mw graph --settings` show each effective value with the file and line it came from.

### Provider blocks

`coordination`, `repository`, and `events` are provider blocks. So is each agent's effective `provider` plus its adapter keys.

| Key | Description |
| --- | --- |
| `provider` | Selects the adapter. |
| `identity` | Key in `identities` this adapter acts as. Defaults to the adapter's declared identity (GitHub adapters: `github`). |
| other keys | Adapter settings, validated by the adapter's schema. See [Adapter settings](#adapter-settings). |

| Kind | First-release values | Reserved (rejected with "planned") |
| --- | --- | --- |
| `coordination` | `github-issues` | `linear`, `jira`, `vercel` |
| `repository` | `github` | `gitlab` |
| `events` | `github-actions` | `gitlab-ci`, `schedule` |
| agent `provider` | `cursor`, `claude-code-action`, `claude-cloud` | `devin`, `copilot`, `codex` |

Every coordination adapter provides the same core concepts, so agent files do not change when the tracker changes:

| Concept | Meaning | GitHub Issues adapter |
| --- | --- | --- |
| Task | The unit of work. Prompts call it `item`. | An issue. |
| Intake rule | What makes a task enter the factory, and who may do it. | A label, applied by someone with at least `require_permission`. |
| Stage marker | Where a person sees a task's stage and status. | Labels, or a Projects field. |
| Task record | The factory's machine-readable record for a task. | One factory-authored comment with a hidden block. |
| Handoff | A stage's output, visible to people and to the next stage. | A comment with a hidden marker. |
| Comment filter | Which comments are trusted enough to reach agents and to count as commands. | Author association. |

### `limits`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `max_items_in_flight` | integer | `5` | New intakes above this get a comment and wait (status `queued`). |
| `max_agent_runs_per_item` | integer | `10` | Hard stop across all stages and loops for one task. |
| `max_agent_runs_per_day` | integer | `50` | Factory-wide budget, counted from task records updated in the last 24 hours. |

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

## Secret references

A secret reference names where a value lives. It never contains the value. References can appear in `auth`, `mcp_servers`, hook `env`, and adapter keys, in any file.

```yaml
api_key: { secret: MW_CURSOR_API_KEY }               # a secret in the event adapter's store
api_key: { secret: MW_CURSOR_API_KEY, scope: org }   # explicit scope, if the store has scopes
app_id:  { variable: MW_APP_ID }                     # a non-secret variable in the same store
api_key: { env: CURSOR_API_KEY }                     # local runs only (`mw run --local`); rejected in jobs
```

`secret` and `variable` resolve in the secret store of the event adapter, because that is where stage jobs run (for GitHub Actions: Actions secrets and variables).

Rules:

- A plain string where a reference is expected is an error (`MW0201`), even if it looks like a name.
- `mw validate` scans every file in the directory, frontmatter and body, for known token shapes and fails with `MW0202` if it finds one. Each adapter contributes its vendor's shapes (for example `ghp_` and `github_pat_` for GitHub, `sk-ant-` for Anthropic, `lin_api_` for Linear) plus PEM headers.
- Secret names must match `^[A-Z_][A-Z0-9_]*$`. The event adapter may add rules (GitHub Actions rejects names that start with `GITHUB_`).

## The prompt body

The body of an agent file is a [MiniJinja](https://github.com/mitsuhiko/minijinja) template rendered in strict mode: an undefined variable is an error at `validate` time, not at run time. The body of an agent file must not be empty (`MW0407`). Prompts use only the neutral context below, so a prompt keeps working when the tracker or code host changes.

| Variable | Content |
| --- | --- |
| `factory.name`, `repo.full_name`, `repo.default_branch`, `repo.url` | Factory and code repository facts. |
| `stage.id`, `stage.attempt`, `stage.branch`, `stage.outcome` | Current stage. `stage.outcome` is only defined in `hooks.after` and `approval.after` templates. |
| `item.key`, `item.title`, `item.url`, `item.author`, `item.tracker` | Task facts from the tracker. Trusted metadata. |
| `item.body`, `item.comments` | Untrusted text. Comments are filtered by the coordination adapter's comment filter. |
| `handoffs.<id>` | The latest handoff from that agent. Written by an agent, so untrusted. Only agents upstream in the graph are defined. |
| `pr.number`, `pr.url`, `pr.head`, `pr.base` | For stages on or after a pull request. |
| `review.comments` | For loops back from review. Untrusted. |
| `vars.<key>` | From `vars` in frontmatter. |

The `untrusted` filter wraps text in a delimiter block that names its source and author trust level, and escapes any delimiter inside it. Rendering untrusted text without the filter is a lint error (`MW-S013`). See [0007](0007-security.md#prompt-injection).

## The inferred flow graph

No single file shows the whole flow, so mw builds it. Nodes are agent files. An edge `A -> B` labeled `outcome` exists when B's trigger includes `A.outcome`. `intake` is the entry. Unhandled outcomes go to the built-in endings in [Outputs and outcomes](#outputs-and-outcomes).

`mw graph` prints it (text by default; `--format mermaid|dot|json`), and `mw plan` prints a compact version at the top:

```text
$ mw graph
acme-web · 3 agents · .millwright/agents/

  intake ─▶ planner      claude · task_comment
              │ ↳ hooks before: check acceptance-criteria
              │ done
              ▼
            coder        cursor · pull_request
              │ ⏸ approval before: /mw approve by @acme/web-maintainers
              │ ↳ hooks after (done): set_status In Review
              │ done                      ▲
              ▼                           │ changes_requested (max 2 loops)
            reviewer     claude · pr_review
              │ ⏸ approval after: pull request merged
              │ done
              ▼
            (task done)
```

### Graph rules (`mw validate`)

| Code | Rule |
| --- | --- |
| `MW0401` | Exactly one agent file has `trigger: intake`. |
| `MW0402` | Every trigger names an existing agent id. Unknown ids get a did-you-mean (`planer.done`: did you mean `planner.done`?). |
| `MW0403` | Every trigger names an outcome the source stage can produce, given its `output` and gates. |
| `MW0404` | No two agent files are triggered by the same `<id>.<outcome>` (or both by `intake`). v1 has no parallel stages, so two stages would race on one task. |
| `MW0405` | Every agent file is reachable from `intake`, or has a `command`, `event`, or `schedule` trigger. An unreachable file is an orphan. |
| `MW0406` | Every cycle (including a file that triggers itself) has at least one edge with `max_loops`. |
| `MW0407` | Required fields are present after inheritance: `description`, `provider`, `trigger`, `output`, and a non-empty body. The error names the inheritance chain it checked. |
| `MW0408` | Warning: an outcome that leads to an unhelpful ending (an unhandled `changes_requested`; a `pr_merged` approval before any pull request exists). |
| `MW0409` | File names: valid ids, no reserved `_` names except `_factory.md`, no case collisions. |
| `MW0410` | Factory-level keys only in `_factory.md`; agent keys only in agent files, `profiles`, or `defaults`. |
| `MW0411` | Every capability a file needs (hook actions, `tools`, approval `wait_for`, completion mode) is not `unsupported` by its adapter. |

All graph errors point at the frontmatter line of the trigger that caused them, in the file that holds it.

## Adapter settings

Keys that only one adapter understands. The adapter's schema validates them; unknown keys are errors here too.

### GitHub adapters (first release)

#### Coordination: `provider: github-issues`

Tasks are GitHub issues in `repository.repo`.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `intake.label` | string | `factory` | Applying this label to an issue starts the pipeline. |
| `intake.require_permission` | enum | `triage` | Minimum repository role of the person who applied the intake label: `triage`, `write`, `maintain`, `admin`. `none` fails lint rule `MW-S002` unless accepted. |
| `stage_marker` | enum | `label` | `label` or `project_field`. |
| `project.owner`, `project.number`, `project.field`, `project.status_field` | — | fields `Stage` and `Status` | Required for `stage_marker: project_field` (uses `field`) and for the `set_status` hook (uses `status_field`). Organization projects only (**OPEN Q-PROJECTS-USER**). mw adds options it needs and never removes options it did not add. |
| `labels.prefix` | string | `mw:` | Prefix for every label mw creates for stage markers. |
| `comments.include_from` | enum | `collaborators` | Which comments agents see and which may give commands: `collaborators` (author association OWNER, MEMBER, or COLLABORATOR) or `anyone`. `anyone` fails lint rule `MW-S011` on public repositories unless accepted. Commands always require `collaborators`. |

Labels mw creates with the default prefix:

| Label | Meaning |
| --- | --- |
| `<intake.label>` | Start the pipeline. Created if missing; adopted with consent if it exists. |
| `mw:stage:<id>` | The task is at agent `<id>`. Exactly one at a time. |
| `mw:running` | A stage phase is executing. |
| `mw:waiting` | An approval gate or a `needs_info` question is waiting for a person. |
| `mw:failed` | The last stage failed. `/mw retry` restarts it. |
| `mw:done` | The pipeline finished. |
| `mw:paused` | A person paused the task. mw does nothing until the label is removed. |

#### Repository: `provider: github`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `repo` | string | from `git remote get-url origin` when the directory is in the target repository | `owner/name` of the repository the factory works on. |

#### Events: `provider: github-actions`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `runner` | string or list | `ubuntu-latest` | `runs-on` for generated jobs. A list is passed through as labels (self-hosted runners). |
| `reconcile_every` | duration | `30m` | Cron cadence for `mw-reconcile.yml`. `off` disables it. Minimum `5m`. |
| `setup` | list | — | Steps before `mw` runs, for `run` hooks that need a toolchain. Only `uses` pinned to a full commit SHA (lint `MW-S007`) and `with`. No `run`, no `env`, no `if`. |

Generated files: `.github/workflows/mw-signal.yml`, `.github/workflows/mw-stage-<id>.yml` (one per agent file), `.github/workflows/mw-reconcile.yml`. See [0004](0004-providers.md#github-actions-event-adapter).

#### Identity: `kind: github-app`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | string | `<name>-factory` | At most 34 characters, unique across GitHub. |
| `owner` | string | repository owner | Organization or user that owns the app. |
| `existing` | object | — | Use an existing app: `{ app_id: { variable: MW_APP_ID }, private_key: { secret: MW_APP_PRIVATE_KEY } }`. |
| `secrets_scope` | enum | `repo` | Where mw writes the secrets and variables it manages: `repo` or `org`. |

Details in [0006](0006-identity-and-secrets.md#github-adapter-the-factory-github-app).

### Agent adapter keys

| Adapter | Keys | Notes |
| --- | --- | --- |
| `cursor` | `auth.api_key`, `model_params`, `environment` (named Cursor cloud environment), `mcp_servers` | `tools` is unsupported: the Cloud Agents API does not expose a tool allowlist at the time of writing. See [0004](0004-providers.md#cursor-cloud-agents). |
| `claude-code-action` | `auth.anthropic_api_key` or `auth.claude_code_oauth_token`, `action_ref` (resolved to a SHA in the lock) | Needs `events: github-actions` and `repository: github`. `tools` maps to `--allowedTools`. See [0004](0004-providers.md#claude-code-action). |
| `claude-cloud` | `routine_id` (variable ref), `auth.routine_token`, `experimental: true` | The routine is created in the Claude web UI (`manual`). See [0004](0004-providers.md#claude-cloud-scheduled-tasks-experimental). |

## `millwright.lock`

Written only by `mw`, in the factory directory. Committed. TOML, so it diffs cleanly and is never mistaken for an agent file.

```toml
# This file is generated by mw. Do not edit.
lock_version = 1
format_version = 1

[mw]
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
```

`mw plan` reports when the lock is stale (a file digest changed, or the running `mw` is newer than `[mw].version`) and names the files. `mw apply` updates it.

Every change to the directory goes through `mw apply`, including a prompt-only edit, where apply only rewrites the lock. At run time, `mw run` compares the files at the job's commit with the lock. If a digest differs, it does not guess which generated resources are out of date: it marks the task `failed` with reason `lock_stale` and says to run `mw apply`. `mw validate --locked` makes the same check without network, so a pull request that edits an agent file without updating the lock fails review CI before it merges. Blueprint pins (`[blueprints]`) are reserved for the `extends` design in [0008](0008-guardrails-open-question.md).

## Durations

Strings like `90s`, `30m`, `2h`, `1d`. Fixed grammar `^\d+(s|m|h|d)$`, so `1h30m` is rejected with a hint.

## Validation layers

`mw validate` runs these in order and reports all findings from a layer before stopping:

1. **Files.** Directory discovery, file names (`MW0409`), frontmatter fences present and closed.
2. **Parse.** YAML syntax in each frontmatter, duplicate keys (rejected), budgets on depth and size.
3. **Shape.** Types, required keys per file kind, unknown keys, enums, adapter settings schemas, key placement (`MW0410`). Each error carries a span in the right file.
4. **Inheritance.** Merge `_factory.md` defaults and profiles into each agent file; then required fields (`MW0407`).
5. **Graph.** Build the flow graph and apply the [graph rules](#graph-rules-mw-validate).
6. **Semantics.** References resolve (profiles, identities, secret names), adapters are compatible, capabilities are supported (`MW0411`), prompt bodies and hook templates compile in strict mode against the context for that stage.
7. **Security lint.** Rules in [0007](0007-security.md), evaluated per agent file on its effective settings and its place in the graph.

## Schema generation

- The frontmatter types derive `serde::Deserialize` and `schemars::JsonSchema`. There are two schemas: one for agent files and one for `_factory.md`. Adapter settings are separate types, combined into tagged unions on `provider`.
- `mw schema [agent|factory]` prints them. CI checks that `schema/v1/agent.json` and `schema/v1/factory.json` match (golden files; see [0009](0009-testing-and-evals.md)).
- Doc comments on Rust fields become schema `description`s. Write them for users.
- The `jsonschema` crate validates `output.schema` blocks and agent structured output at run time.

**OPEN (Q-EDITOR):** editor completion inside Markdown frontmatter. yaml-language-server validates YAML files, not frontmatter blocks inside Markdown. Candidates: a small VS Code extension that maps `.millwright/agents/*.md` frontmatter to the schemas, `mw validate --watch`, or both.

## Parser choice

`serde_yaml` is deprecated and archived. mw uses [serde-saphyr](https://github.com/bourumir-wyngs/serde-saphyr) for each frontmatter block:

- It deserializes directly into typed structs, so shape errors come from the same pass as parsing.
- It has `Spanned<T>`, which keeps the line and column of a value. mw offsets spans by the frontmatter's start line, so diagnostics point at the exact line in the Markdown file.
- It rejects duplicate keys by default.
- It supports input budgets (depth, size, alias expansion), which bounds the "billion laughs" class of input.
- It does not construct objects from YAML tags.
- It is actively maintained (2.2.0, November 2026) and fuzz-tested.

The frontmatter split is mw's own small function: the file must start with a `---` line, and the block ends at the next line that is exactly `---`. No other fence style is accepted.

Alternatives considered: `serde_yml` is unmaintained and marked deprecated by its own author. `saphyr` and `yaml-rust2` produce an untyped tree; mw would need a second pass to map it to types and carry spans by hand. `marked-yaml` keeps spans well but is less active. The types use internally tagged enums (on `provider` and on trigger forms) because serde-saphyr's README notes that `Spanned<T>` inside untagged enums loses location.

## Versioning

- `version` in `_factory.md` is the format major version for the whole directory. A v1 `mw` reads only `version: 1`.
- Within a major version, changes are additive: new optional keys, new enum values, new adapters, new hook actions, new checks.
- A new value that an older `mw` does not know is an error in that older `mw` with the hint "this factory needs mw >= X; run `mw self update`". The lockfile's `[mw].version` gives the minimum.
- A breaking change bumps `version`. `mw migrate` rewrites the files in place, preserving comments where serde-saphyr's `Commented<T>` allows, and shows a diff first. The previous major version is supported for at least two minor releases after the new one ships.
- Jobs always run the exact `mw` version in the lockfile, with checksum verification, so a teammate's newer local `mw` cannot change production behaviour until someone runs `apply` and commits the result.
