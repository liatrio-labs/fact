# 0002: Configuration schema

- Status: Draft
- Applies to: schema `version: 1`

This spec defines `millwright.yaml`, the prompt files under `.millwright/`, and `millwright.lock`. The Rust types in `millwright-config` are the source of truth; the JSON Schema is generated from them (see [Schema generation](#schema-generation)). If this document and the types disagree, the types win and this document has a bug.

## Files

| Path | Required | Committed | Written by | Purpose |
| --- | --- | --- | --- | --- |
| `millwright.yaml` | yes | yes | human (or `mw init`) | The factory definition. |
| `.millwright/prompts/<name>.md` | for agent stages | yes | human (or `mw init`) | Stage prompts, Markdown with YAML frontmatter. |
| `millwright.lock` | yes after first `apply` | yes | `mw` only | Pins the `mw` version used by workflows, blueprint and adapter versions, and the schema version. |
| `.github/workflows/mw-*.yml` | yes after first `apply` | yes | `mw` only | Generated thin workflows. Never hand-edit. |

mw looks for `millwright.yaml` in the current directory, then walks up to the repository root. `-C <dir>` and `--config <path>` override discovery.

## Top-level shape

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/liatrio-labs/millwright/main/schema/v1.json
version: 1                      # required; schema major version
name: acme-web                  # required; [a-z0-9-], 1-32 chars; used in names mw creates

repository: acme/web            # optional; default: parsed from `git remote get-url origin`

coordination: { ... }           # required; where items and stage markers live
events: { ... }                 # required; what runs stages
identity: { ... }               # required; the GitHub App the factory acts as
agents: { ... }                 # required if any stage has type: agent
stages: [ ... ]                 # required; ordered list, at least one stage
limits: { ... }                 # optional; concurrency and loop limits
security: { ... }               # optional; risk acceptances for lint rules
extends: ...                    # RESERVED; see 0008. Rejected by v1 parsers.
```

Unknown keys are errors, with a did-you-mean suggestion. Keys that start with `x-` are ignored at any level, so teams can attach their own metadata. This is stricter than Symphony's `WORKFLOW.md` (which ignores unknown keys): a typo in a security setting must not pass silently.

## Full example

This is the default factory that `mw init` writes for "Claude plans and reviews, Cursor codes, a human merges".

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/liatrio-labs/millwright/main/schema/v1.json
version: 1
name: acme-web

coordination:
  provider: github
  intake:
    label: factory
    require_permission: triage
  stage_marker: label
  comments:
    include_from: collaborators

events:
  provider: github-actions
  runner: ubuntu-latest
  reconcile_every: 30m

identity:
  github_app:
    name: acme-web-factory
    owner: acme
  secrets_scope: repo

agents:
  claude:
    provider: claude-code-action
    auth:
      anthropic_api_key: { secret: MW_ANTHROPIC_API_KEY }
    model: sonnet
  cursor:
    provider: cursor
    auth:
      api_key: { secret: MW_CURSOR_API_KEY }
    model: composer-2

stages:
  - id: plan
    type: agent
    agent: claude
    prompt: .millwright/prompts/plan.md
    output: issue_comment

  - id: code
    type: agent
    agent: cursor
    prompt: .millwright/prompts/code.md
    output: pull_request
    timeout: 2h

  - id: review
    type: agent
    agent: claude
    prompt: .millwright/prompts/review.md
    output: pr_review
    on:
      approve: merge
      request_changes: { goto: code, max_loops: 2 }

  - id: merge
    type: human
    wait_for: pr_merged
    notify: ["@acme/web-maintainers"]

limits:
  max_items_in_flight: 3
```

## `version`

Integer, required. The only valid value in this release is `1`. See [Versioning](#versioning).

## `name`

String, required, `^[a-z][a-z0-9-]{0,31}$`. mw uses it to derive names it creates (the GitHub App default name, workflow names, concurrency groups). Changing it after `apply` is a rename: `mw plan` shows the affected resources.

## `repository`

String, optional, `owner/name`. Defaults to the GitHub remote of the current checkout. `mw validate` warns when the value and the remote disagree.

## `coordination`

Where work items live and how mw marks their stage.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `provider` | enum | required | `github` in v1. Reserved: `linear`, `vercel` (later). |
| `intake.label` | string | `factory` | Applying this label to an issue starts the pipeline. |
| `intake.require_permission` | enum | `triage` | Minimum repository role of the person who applied the intake label: `triage`, `write`, `maintain`, `admin`. `none` is allowed but fails lint rule `MW-S002` unless accepted. |
| `stage_marker` | enum | `label` | `label` or `project_field`. |
| `project.owner` | string | — | Required when `stage_marker: project_field`. Organization login. |
| `project.number` | integer | — | Required when `stage_marker: project_field`. Projects (v2) number. |
| `project.field` | string | `Stage` | Single-select field that holds the stage. mw adds options it needs and never removes options it did not add. |
| `labels.prefix` | string | `mw:` | Prefix for every label mw creates. |
| `comments.include_from` | enum | `collaborators` | Which comments agents see: `collaborators` (author association OWNER, MEMBER, or COLLABORATOR), `anyone`. `anyone` fails lint rule `MW-S011` on public repositories unless accepted. |

Labels mw creates with the default prefix:

| Label | Meaning |
| --- | --- |
| `<intake.label>` (for example `factory`) | Start the pipeline. Created if missing; adopted with consent if it exists (see [0005](0005-state-and-reconcile.md#adoption)). |
| `mw:stage:<id>` | The item is in stage `<id>`. Exactly one at a time. |
| `mw:running` | A stage is executing for this item. |
| `mw:waiting` | A human stage is waiting for a person. |
| `mw:failed` | The last stage failed. `mw retry` or `/mw retry` restarts it. |
| `mw:done` | The pipeline finished. |
| `mw:paused` | A human paused the item. mw does nothing until the label is removed. |

**OPEN (Q-PROJECTS-USER):** GitHub App installation tokens and user-owned Projects (v2). v1 supports organization-owned projects only until this is verified against the API.

## `events`

What executes stages.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `provider` | enum | required | `github-actions` in v1. |
| `runner` | string or list | `ubuntu-latest` | `runs-on` value for generated jobs. A list is passed through as labels (self-hosted runners). |
| `reconcile_every` | duration | `30m` | Cron cadence for `mw-reconcile.yml`. `off` disables it. Minimum `5m` (GitHub's schedule granularity). |
| `setup` | object | — | Optional steps before `mw` runs in deterministic stages, for example a toolchain. See below. |

```yaml
events:
  provider: github-actions
  runner: [self-hosted, linux, x64]
  reconcile_every: 15m
  setup:
    - uses: actions/setup-node@<sha>   # must be pinned to a full commit SHA (lint MW-S007)
      with: { node-version: 24 }
```

`setup` is the only place a user can add Actions steps. It is limited to `uses` with a pinned SHA and `with`. It exists because deterministic stages sometimes need a toolchain. It is not a general escape hatch: no `run`, no `env`, no `if`.

## `identity`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `github_app.name` | string | `<name>-factory` | Display name of the GitHub App. GitHub limits it to 34 characters and requires it to be unique across GitHub. |
| `github_app.owner` | string | repository owner | Organization or user that owns the app. |
| `github_app.existing` | object | — | Use an app that already exists: `{ app_id: { variable: MW_APP_ID }, private_key: { secret: MW_APP_PRIVATE_KEY } }`. mw then checks it instead of creating it. |
| `secrets_scope` | enum | `repo` | Where mw writes the secrets and variables it manages: `repo` or `org`. `org` needs an organization admin at apply time. |

Details in [0006](0006-identity-and-secrets.md).

## Secret references

A secret reference names where a value lives. It never contains the value.

```yaml
api_key: { secret: MW_CURSOR_API_KEY }               # GitHub Actions secret, scope from identity.secrets_scope
api_key: { secret: MW_CURSOR_API_KEY, scope: org }   # explicit scope
app_id:  { variable: MW_APP_ID }                     # GitHub Actions variable (not secret)
api_key: { env: CURSOR_API_KEY }                     # local runs only (`mw run --local`); rejected in workflows
```

Rules:

- A plain string where a reference is expected is an error (`MW0201`), even if it looks like a name. This prevents pasting a key into the file.
- `mw validate` scans every string value for known token shapes (`ghp_`, `github_pat_`, `sk-ant-`, `key_`, `crsr_`, PEM headers) and fails with `MW0202` if it finds one, anywhere in the file or in prompts.
- Secret names must match `^[A-Z_][A-Z0-9_]*$` and must not start with `GITHUB_` (GitHub reserves it).

## `agents`

A map from a local agent name to its provider configuration. Stages refer to agents by the local name. Two entries can use the same provider with different settings.

Common keys:

| Key | Type | Description |
| --- | --- | --- |
| `provider` | enum | `cursor`, `claude-code-action`, `claude-cloud` (experimental). Reserved: `devin`, `copilot`, `codex`. |
| `auth` | map of secret refs | Provider-specific. See below. |
| `model` | string | Provider model id. Passed through. `mw doctor` checks it against the provider's model list when the provider exposes one. |
| `timeout` | duration | Default timeout for stages that use this agent. |

### `provider: cursor`

Dispatches a Cursor cloud agent with the Cloud Agents API from inside the stage job. See [0004](0004-providers.md#cursor-cloud-agents).

```yaml
cursor:
  provider: cursor
  auth:
    api_key: { secret: MW_CURSOR_API_KEY }   # a service account key is recommended
  model: composer-2
  model_params: { fast: "true" }             # optional; passed as model.params
  environment: acme-web                      # optional; named Cursor cloud environment
  mcp_servers: []                            # optional; passed through, with secret refs in headers/env
```

### `provider: claude-code-action`

Runs `anthropics/claude-code-action` as a step in the stage job. See [0004](0004-providers.md#claude-code-action).

```yaml
claude:
  provider: claude-code-action
  auth:
    anthropic_api_key: { secret: MW_ANTHROPIC_API_KEY }  # or claude_code_oauth_token: { secret: ... }
  model: sonnet
  allowed_tools: ["Bash(gh pr diff:*)", "Read", "Grep", "Glob"]  # optional; default per stage output
  action_ref: v1                                     # resolved to a commit SHA in millwright.lock
```

### `provider: claude-cloud` (experimental)

Fires a Claude Code cloud scheduled task ("routine") through its API trigger. The routine itself can only be created in the Claude web UI, so this provider needs a manual step. See [0004](0004-providers.md#claude-cloud-scheduled-tasks-experimental).

```yaml
claude_cloud:
  provider: claude-cloud
  routine_id: { variable: MW_CLAUDE_ROUTINE_ID }
  auth:
    routine_token: { secret: MW_CLAUDE_ROUTINE_TOKEN }
  experimental: true      # required acknowledgement; the upstream API is experimental
```

## `stages`

An ordered list. Order defines the default next stage. Each stage has an `id` (`^[a-z][a-z0-9-]{0,23}$`, unique) and a `type`.

### Common stage keys

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `id` | string | required | Stable identifier. Used in labels, workflow file names, and handoff markers. Renaming is a breaking change for items in flight; `mw plan` warns. |
| `type` | enum | required | `deterministic`, `agent`, `human`. |
| `name` | string | `id` | Display name in `mw status` and comments. |
| `when` | trigger | see below | What starts the stage. |
| `on` | outcome map | see below | Where to go next for each outcome. |
| `timeout` | duration | `1h` (agent), `none` (human), `30m` (deterministic) | After this, reconcile marks the stage `failed` with reason `timeout`. |
| `retries` | integer | `0` | Automatic retries on `failure` before marking the item `failed`. |
| `scope` | enum | derived | `issue` or `pull_request`: which object the stage acts on. Derived from the previous stage's output. |

### Triggers (`when`)

If `when` is omitted, the first stage starts on intake and every other stage starts when the previous stage's outcome routes to it. That covers most factories. Explicit triggers:

| Trigger | Meaning |
| --- | --- |
| `{ intake: true }` | Start when the intake label is applied (only valid on one stage). |
| `{ after: <stage-id> }` | Start when `<stage-id>` finishes with an outcome that routes here. Implicit default. |
| `{ command: "/mw <word>" }` | Start when a collaborator comments the command on the item. `/mw retry`, `/mw pause`, `/mw resume`, and `/mw cancel` are built in and reserved. |
| `{ event: <github-event> }` | Advanced. Start on a raw GitHub event for an item already in the pipeline, for example `check_suite.completed` with `conclusion: failure`. Only events in the [supported event list](0004-providers.md#github-actions-event-provider) are allowed. |
| `{ schedule: "<cron>" }` | Start for every item currently waiting in the previous stage, on a schedule. Rare; for batch stages. |

### Outcomes (`on`)

Every stage finishes with exactly one outcome. The outcome vocabulary is fixed per stage type and output kind:

| Stage | Outcomes |
| --- | --- |
| deterministic | `success`, `failure` |
| agent, `output: issue_comment` | `success`, `failure`, `needs_info` |
| agent, `output: pull_request` | `success` (PR opened), `failure`, `needs_info` |
| agent, `output: pr_review` | `approve`, `request_changes`, `failure` |
| human, `wait_for: pr_merged` | `merged`, `closed` |
| human, `wait_for: label` | `approved` (label applied), `rejected` (rejection label applied) |
| human, `wait_for: approval` | `approved` (PR approved by a person with write), `changes_requested` |

Routing values:

```yaml
on:
  success: next                                  # default for success-like outcomes
  approve: merge                                 # a stage id
  request_changes: { goto: code, max_loops: 2 }  # loop back, bounded
  needs_info: wait                               # post the agent's questions, set mw:waiting, resume on a collaborator reply
  failure: fail                                  # default: set mw:failed and stop
  closed: done                                   # end the pipeline
```

Defaults: success-like outcomes go to `next`; `failure` goes to `fail`; `needs_info` goes to `wait`; `merged` goes to `done`; `closed` goes to `done`. A loop without `max_loops` is a validation error (`MW0311`). When a loop is exhausted, the item gets `mw:failed` with reason `loop_limit` and a comment that names the stage.

### `type: deterministic`

```yaml
- id: triage
  type: deterministic
  check: acceptance-criteria       # built-in check, or:
  run: ./scripts/factory-triage.sh # a command run in the checked-out repo
  comment_on_failure: true
```

Exactly one of `check` or `run`. Built-in checks in v1: `acceptance-criteria` (issue body has a checklist or an "Acceptance criteria" heading), `linked-issue` (PR closes an issue), `ci-green` (all required checks on the PR head passed). `run` gets the item context as environment variables (`MW_ITEM_NUMBER`, `MW_ITEM_KIND`, `MW_STAGE`, `MW_REPO`) and no secrets unless listed in `env` with secret refs. Exit code `0` is `success`; anything else is `failure`; the last 50 lines of output go into the failure comment, after secret masking.

### `type: agent`

```yaml
- id: code
  type: agent
  agent: cursor
  prompt: .millwright/prompts/code.md
  output: pull_request
  branch: "mw/{item.number}-{item.slug}"   # default shown; must start with "mw/"
  draft: true                              # default; open PRs as drafts
```

| Key | Type | Description |
| --- | --- | --- |
| `agent` | string | Key in `agents`. |
| `prompt` | path | Prompt file. Must be under `.millwright/`. |
| `output` | enum | `issue_comment`, `pull_request`, `pr_review`. Decides outcomes, the handoff format, and the default tool permissions. |
| `branch` | template | For `pull_request` output. Must start with `mw/`. Agents are told to push only there, and branch protection should enforce the rest (see 0007). |
| `draft` | bool | Open PRs as drafts. Default `true`. |
| `context` | list | Extra context: `handoffs` (all previous handoff comments, default), `issue`, `pr_diff`, `ci_logs`, `files: [glob]`. |
| `completion` | enum | `event` (default) or `poll`. See [0004](0004-providers.md#completion). |

### `type: human`

```yaml
- id: merge
  type: human
  wait_for: pr_merged      # pr_merged | approval | label
  notify: ["@acme/web-maintainers", "@alice"]
  label: approved          # for wait_for: label
  reject_label: rejected   # for wait_for: label
```

mw posts one comment that says what the person must do, requests review or assigns the people in `notify` (teams become review requests on PR-scoped stages), and sets `mw:waiting`. It never completes the stage itself.

## `limits`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `max_items_in_flight` | integer | `5` | New intakes above this get a comment and wait in a queue (`mw:stage:queued`). |
| `max_agent_runs_per_item` | integer | `10` | Hard stop across all stages and loops for one item. |
| `max_agent_runs_per_day` | integer | `50` | Factory-wide budget. Counted from state comments on items updated in the last 24 hours. |

## `security`

Risk acceptances for lint rules ([0007](0007-security.md)). Each acceptance needs a reason and an expiry date, so a risk does not stay accepted forever.

```yaml
security:
  accept:
    - rule: MW-S001
      stage: review
      reason: "Public OSS repo; review agent has no secrets and no network beyond GitHub."
      expires: 2027-03-31
```

## Prompt files

Prompts are Markdown with YAML frontmatter, in `.millwright/prompts/`. The body is a [MiniJinja](https://github.com/mitsuhiko/minijinja) template rendered in strict mode (an undefined variable is an error at `validate` time, not at run time).

```markdown
---
description: Turn an issue into an implementation spec a coding agent can follow.
output:
  heading: "## Spec"
  schema:                      # optional; structured output for agents that support it
    type: object
    required: [summary, acceptance_criteria, files]
    properties:
      summary: { type: string }
      acceptance_criteria: { type: array, items: { type: string } }
      files: { type: array, items: { type: string } }
      questions: { type: array, items: { type: string } }
---
You are the planning stage of the {{ factory.name }} software factory for {{ repo.full_name }}.

Write an implementation spec for the issue below. Do not write code.
If the issue is too vague to plan, return questions instead of a spec.

{{ item | untrusted }}
```

Frontmatter keys:

| Key | Type | Description |
| --- | --- | --- |
| `description` | string | Required. Shown in `mw status` and `mw plan`. |
| `output.heading` | string | Heading for the handoff comment. |
| `output.schema` | JSON Schema | Optional structured output. Used natively where the provider supports it (claude-code-action `structured_output`) and validated by mw after the run in all cases. |
| `vars` | map | Static values available as `vars.<key>`. |

Template context:

| Variable | Content |
| --- | --- |
| `factory.name`, `repo.full_name`, `repo.default_branch` | Factory and repository facts. |
| `stage.id`, `stage.attempt` | Current stage and attempt number (1-based). |
| `item.number`, `item.title`, `item.url`, `item.author`, `item.labels` | Issue facts. Trusted metadata. |
| `item.body`, `item.comments` | Untrusted text. Comments are filtered by `coordination.comments.include_from`. |
| `handoffs.<stage-id>` | Body of the latest handoff comment from that stage. Written by an agent, so treated as untrusted. |
| `pr.number`, `pr.url`, `pr.head`, `pr.base` | For PR-scoped stages. |
| `review.comments` | For loops back from review. Untrusted. |

The `untrusted` filter wraps text in a delimiter block that names its source and author association, and escapes any delimiter inside it. Rendering untrusted text without the filter is a lint error (`MW-S013`). See [0007](0007-security.md#prompt-injection).

## `millwright.lock`

Written only by `mw`. Committed. TOML, so it diffs cleanly and is never confused with the YAML.

```toml
# This file is generated by mw. Do not edit.
lock_version = 1
schema_version = 1

[mw]
version = "0.1.0"
# Release artifact checksums the generated workflows verify before running mw.
sha256.x86_64-unknown-linux-gnu = "9f2c..."
sha256.aarch64-unknown-linux-gnu = "41ab..."

[actions]
"anthropics/claude-code-action" = { ref = "v1", sha = "0123456789abcdef0123456789abcdef01234567" }

[adapters]
cursor = { api = "v1" }
claude-code-action = { inputs = "v1" }

[config]
# Hash of the normalized config and prompts this lock was produced from.
digest = "sha256:5d1e..."
```

`mw plan` reports when the lock is stale (config digest changed, or the running `mw` is newer than `[mw].version`). `mw apply` updates it. `mw upgrade` (later) bumps pinned versions deliberately, with a plan.

Blueprint pins (`[blueprints]`) are reserved for the `extends` design in [0008](0008-guardrails-open-question.md).

## Durations

Strings like `90s`, `30m`, `2h`, `1d`. Parsed with a fixed grammar (`^\d+(s|m|h|d)$`), not a general parser, so `1h30m` is rejected with a hint.

## Validation layers

`mw validate` runs these in order and reports all findings from a layer before stopping:

1. **Parse.** YAML syntax, duplicate keys (rejected), budgets on depth and size.
2. **Shape.** Types, required keys, unknown keys, enums. Each error carries a source span.
3. **Semantics.** References resolve (agents, prompts, stage ids, secret names), pipeline graph is well-formed (exactly one entry, every stage reachable, every loop bounded, every path ends in `done` or `fail`), prompt templates compile in strict mode against the context for that stage.
4. **Security lint.** Rules in [0007](0007-security.md).

## Schema generation

- The config types derive `serde::Deserialize` and `schemars::JsonSchema`. `mw schema` prints the JSON Schema; CI checks that `schema/v1.json` in the repository matches it.
- The schema is published at a stable URL and submitted to [SchemaStore](https://www.schemastore.org/) for `millwright.yaml`, so editors with [yaml-language-server](https://github.com/redhat-developer/yaml-language-server) get completion and hover docs without the modeline.
- Doc comments on Rust fields become schema `description`s. Write them for users.
- The `jsonschema` crate validates prompt `output.schema` blocks and agent structured output at run time.

## Parser choice

`serde_yaml` is deprecated and archived. mw uses [serde-saphyr](https://github.com/bourumir-wyngs/serde-saphyr):

- It deserializes directly into typed structs, so shape errors come from the same pass as parsing.
- It has `Spanned<T>`, which keeps the line and column of a value. mw needs spans to point diagnostics at the exact key, and to point semantic errors (for example "agent `cusor` not found") at the value that caused them.
- It rejects duplicate keys by default. A YAML file with two `require_permission:` keys must fail, not silently keep the last one.
- It supports input budgets (depth, size, alias expansion), which bounds the "billion laughs" class of input.
- It does not construct objects from YAML tags.
- It is actively maintained (2.2.0, November 2026) and fuzz-tested.

Alternatives considered: `serde_yml` is unmaintained and marked deprecated by its own author. `saphyr` and `yaml-rust2` are good parsers but produce an untyped tree; mw would need a second pass to map it to types and carry spans by hand. `marked-yaml` keeps spans well but is less active and has a smaller feature set. Revisit only if serde-saphyr's span coverage turns out to have gaps for untagged enums (its README notes that `Spanned<T>` inside untagged enums loses location); the config types avoid untagged enums for that reason.

## Versioning

- `version` is the schema major version. A v1 `mw` reads only `version: 1`.
- Within a major version, changes are additive: new optional keys, new enum values, new built-in checks. Old files keep working.
- A new enum value that an older `mw` does not know is an error in that older `mw` with the hint "this file needs mw >= X; run `mw self update`". The lockfile's `[mw].version` gives the minimum.
- A breaking change bumps `version`. `mw migrate` rewrites the file in place, preserving comments where serde-saphyr's `Commented<T>` allows, and shows a diff first. The previous major version is supported for at least two minor releases after the new one ships.
- Workflows always run the exact `mw` version in the lockfile, with checksum verification, so a teammate's newer local `mw` cannot change production behaviour until someone runs `apply` and commits the result.
