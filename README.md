<p align="center"><img src="assets/millwright.svg" alt="millwright logo" width="160"></p>

# millwright
Define your software factory as code.

> **Status: pre-alpha.** This repository holds the design. There is no working binary yet. See [docs/roadmap.md](docs/roadmap.md).

Every team that puts coding agents into its delivery loop ends up hand-wiring the same parts: a label that starts work, workflows that call agents, a bot identity so one step can trigger the next, a prompt per step, a review gate, and some way to see what is in flight. The wiring ends up spread across repository settings, Actions YAML, vendor dashboards, and secrets, and nobody can review it as one change.

millwright puts the whole factory in one file in your repository. `mw plan` shows what will change. `mw apply` sets it up on GitHub: a GitHub App for the factory, labels for each stage, secret references, and thin generated workflows. When the workflows run, they call the same `mw` binary, which reads state from GitHub, dispatches agents (Cursor cloud agents, Claude), posts handoffs, and moves each issue to its next stage. There is no millwright server. State lives in GitHub: labels, comments, and PRs.

## A factory in one file

```yaml
# millwright.yaml
version: 1
name: acme-web

coordination:
  provider: github
  intake:
    label: factory               # a maintainer applies this to an issue to start
    require_permission: triage   # ignored if the labeler has less

events:
  provider: github-actions

identity:
  github_app:
    name: acme-web-factory       # mw creates it during `apply`

agents:
  claude:
    provider: claude-code-action
    auth:
      anthropic_api_key: { secret: MW_ANTHROPIC_API_KEY }   # a reference, never a value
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
    output: issue_comment        # the spec is posted on the issue

  - id: code
    type: agent
    agent: cursor
    prompt: .millwright/prompts/code.md
    output: pull_request         # Cursor opens a draft PR on mw/<issue>-<slug>

  - id: review
    type: agent
    agent: claude
    prompt: .millwright/prompts/review.md
    output: pr_review
    on:
      request_changes: { goto: code, max_loops: 2 }

  - id: merge
    type: human
    wait_for: pr_merged          # mw never merges
```

## See the change before it happens

```text
$ mw plan
  Validated millwright.yaml (4 stages, 2 agents) in 11 ms
  Read acme/web in 1.4 s

mw will make these changes to acme/web:

  GitHub App
  + create   app acme-web-factory
               permissions  contents:write  issues:write  pull_requests:write  metadata:read
  + install  app acme-web-factory on acme/web            (opens your browser)

  Variables and secrets
  + create   variable MW_APP_ID                          (from app creation)
  + create   secret   MW_APP_PRIVATE_KEY                 (from app creation, never shown)
  = exists   secret   MW_CURSOR_API_KEY
  ! missing  secret   MW_ANTHROPIC_API_KEY               set it: mw secrets set MW_ANTHROPIC_API_KEY

  Labels
  + create   label factory
  + create   label mw:stage:plan, mw:stage:code, mw:stage:review, mw:stage:merge
  + create   label mw:running, mw:waiting, mw:failed, mw:done, mw:paused

  Workflows (written to your working tree; commit and merge them to take effect)
  + write    .github/workflows/mw-signal.yml
  + write    .github/workflows/mw-stage-{plan,code,review,merge}.yml
  + write    .github/workflows/mw-reconcile.yml
  + write    millwright.lock

  Checks (not changed by mw)
  !! main has no rule that requires pull requests. see: mw explain MW-S009

Plan: 21 to create, 0 to change, 0 to delete.
Blocked: 1 missing secret. `mw apply` stops before the steps that need it.

Next: mw secrets set MW_ANTHROPIC_API_KEY && mw apply
```

Then, after the generated files are merged:

```text
$ mw status
acme/web · factory acme-web · mw 0.1.0

  STAGE    ITEM                                       STATE     FOR    DETAIL
  plan     #41  Export invoices as CSV                running   3m     claude · run 13800291
  code     #38  Dark mode toggle                      running   22m    cursor · agent bc-7f3e…a1
  merge    #33  Rate-limit webhooks        PR #49     waiting   2d     @acme/web-maintainers
```

## Principles

- **No control plane.** A CLI and your GitHub repository. No server, no daemon, no hosted database.
- **GitHub is the state.** Labels mark the stage, comments and PRs carry handoffs. Anyone can see what is in flight without installing anything.
- **Thin workflows.** Generated workflows hold triggers, permissions, and `mw run stage <id>`. All logic lives in the versioned `mw` binary.
- **Plan, then apply.** `apply` is idempotent and resumable. mw never changes or deletes anything it did not create.
- **Least privilege per stage.** Each stage gets its own job, its own secrets, and a token narrowed to what it needs. A security lint flags stage designs that mix private data, untrusted input, and a way out.
- **A human merges.**

## Install (planned)

None of these work yet.

```bash
# Standalone installer (cargo-dist)
curl -LsSf https://github.com/liatrio-labs/millwright/releases/latest/download/millwright-cli-installer.sh | sh

# Homebrew
brew install liatrio-labs/tap/millwright

# From crates.io (the binary is `mw`; the crate is millwright-cli because `millwright` and `mw` are taken)
cargo install millwright-cli
```

## Commands

| Command | What it does |
| --- | --- |
| `mw init` | Interactive wizard. Writes `millwright.yaml` and starter prompts. Touches nothing remote. |
| `mw validate` | Offline checks: schema, references, pipeline graph, security lint. |
| `mw plan` | Read-only diff of desired versus actual. |
| `mw apply` | Make it so. Asks first. Safe to rerun. |
| `mw status` | Items in flight, read from GitHub. |
| `mw doctor` | Check auth, permissions, secrets, providers, branch protection. |

All commands support `--json`, honour `NO_COLOR`, and never prompt without a TTY. Full reference: [docs/specs/0003-cli-ux.md](docs/specs/0003-cli-ux.md).

## Documentation

| Document | Topic |
| --- | --- |
| [0001 Overview](docs/specs/0001-overview.md) | Goals, non-goals, principles |
| [0002 Config schema](docs/specs/0002-config-schema.md) | `millwright.yaml`, prompts, lockfile, versioning |
| [0003 CLI UX](docs/specs/0003-cli-ux.md) | Commands, output, errors, exit codes |
| [0004 Providers](docs/specs/0004-providers.md) | Capability contract; GitHub, Actions, Cursor, Claude adapters |
| [0005 State and reconcile](docs/specs/0005-state-and-reconcile.md) | GitHub as state, ownership, drift, item state machine |
| [0006 Identity and secrets](docs/specs/0006-identity-and-secrets.md) | GitHub App setup, secret references |
| [0007 Security](docs/specs/0007-security.md) | Per-stage lint, least privilege, prompt injection |
| [0008 Guardrails (OPEN)](docs/specs/0008-guardrails-open-question.md) | Options for platform teams |
| [Prior art](docs/prior-art.md) | What exists and what we borrow |
| [Roadmap](docs/roadmap.md) | v0.1 slices and open questions |

Contributing with a coding agent? Read [AGENTS.md](AGENTS.md).
