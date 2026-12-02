# 0001: Overview

- Status: Draft
- Applies to: v0.1

## Problem

Every team that wires coding agents into its delivery loop builds the same plumbing by hand: an issue label that starts work, a workflow that calls an agent, a token that lets the workflow trigger the next step, a prompt per step, a review gate, a way to see what is in flight. The plumbing is spread across repository settings, GitHub Actions YAML, vendor dashboards, and secrets. Nobody can review it as one change, and nobody can tell what is deployed versus what was intended.

## What millwright is

millwright lets a small app team define its software factory as code. The factory lives in the team's repository:

```text
millwright.yaml            # the factory: providers, identity, stages
millwright.lock            # pinned mw version, blueprint and adapter versions, schema version
.millwright/prompts/*.md   # one prompt per agent stage, Markdown with frontmatter
.github/workflows/mw-*.yml # generated, committed, thin: each step calls `mw`
```

The `mw` CLI validates the file, shows a plan (desired versus actual), and applies it: it creates the GitHub App the factory acts as, the labels that mark stages, the secret references the stages need, and the thin workflows. At run time the same binary runs inside GitHub Actions (`mw run stage <id>`) and does all the work: it reads state from GitHub, dispatches agents, posts handoffs, and moves the item to the next stage.

A factory is a pipeline of stages. Each stage has a type:

| Type | What it does | Example |
| --- | --- | --- |
| `deterministic` | Runs a command or a built-in check inside the Actions job. Exit code decides the outcome. | Check that the issue has acceptance criteria. Run the test suite. |
| `agent` | Renders a prompt and dispatches it to an agent provider. The provider's result decides the outcome. | Plan agent writes a spec. Code agent opens a PR. Review agent comments. |
| `human` | Asks a person to act and waits for a GitHub signal. mw never completes a human stage itself. | A maintainer merges the PR. |

## Primary user

An app developer on a small team (2 to 15 engineers). The factory lives in their repository. Teammates read and change it through ordinary pull requests. They see work in flight with `mw status` or directly in GitHub (labels, comments, PRs).

Secondary user: a platform team that wants guardrails across many repositories. The mechanism for guardrails is not decided; see [0008](0008-guardrails-open-question.md).

## Goals

1. One file describes the whole factory. A pull request that changes the factory shows the whole change.
2. `mw plan` shows exactly what `mw apply` will do, before it does it, and it is accurate.
3. `mw apply` is idempotent and resumable. Running it twice changes nothing the second time. Interrupting it and running it again finishes the job.
4. All factory state lives in GitHub. Anyone with read access can see what is in flight without mw installed.
5. mw never deletes or changes a resource it did not create.
6. Every stage runs with the least privilege it needs. The security lint flags unsafe stage designs before they deploy.
7. CLI UX matches the best current tools: fast, helpful errors with a fix, honest progress, machine-readable output on request, safe defaults, no surprises.
8. Vendor differences are explicit. Each provider declares what it supports natively, what mw emulates, what needs a manual step, and what is unsupported.

## Non-goals

1. **No control plane.** There is no millwright server, no hosted service, no daemon, no database. If a feature needs a long-running process, it runs as a GitHub Actions job in the user's repository, or it does not ship.
2. **No agent runtime.** mw does not run models or sandboxes. Vendor cloud agents (Cursor, Claude) and GitHub Actions runners do the work.
3. **No auto-merge in v0.1.** A human merges. A later version can add merge behind an explicit human-approved stage.
4. **Not a general workflow engine.** Stages, triggers, and outcomes are a small fixed vocabulary for software delivery, not arbitrary DAGs of arbitrary steps.
5. **Not a replacement for CI.** Deterministic stages can run checks, but the team's existing CI stays as it is.
6. **No hosted secret store.** Secret values live in GitHub secrets. The YAML holds references only.
7. **No multi-repo factories in v0.1.** One factory per repository. Multi-repo is a later design.

## Principles

1. **GitHub is the database.** Labels or Project fields say which stage an item is in. Comments and PRs carry handoffs. A hidden marker in one factory-owned comment per item carries machine detail. If GitHub and mw disagree, GitHub wins.
2. **Thin workflows, thick CLI.** Generated workflows contain triggers, permissions, concurrency, and a call to `mw`. They contain no business logic. Changing behaviour means upgrading `mw` or editing `millwright.yaml`, not hand-editing YAML in `.github/workflows/`.
3. **Plan before apply.** Every change to remote state is shown first. `validate` is offline and fast. `plan` is read-only. `apply` asks before it writes, unless told not to.
4. **Ownership is explicit.** Every resource mw creates carries a marker or an inventory entry. mw ignores everything else, and it says so.
5. **Capabilities are a contract.** A provider adapter declares, per capability: native, emulated, manual, or unsupported. The planner and the lint use those declarations. The docs and `mw doctor` show them.
6. **Humans can always intervene.** A teammate can move an item by changing a label, retry a stage with a comment command, or stop the factory by removing a label. mw treats a human change as authoritative and records it.
7. **Secure by default.** Least-privilege tokens per stage, no secrets in YAML, intake gated on the labeler's permission, untrusted text delimited and filtered, and no merge without a human.
8. **Boring technology.** Stable crates, stable GitHub APIs where they exist, explicit experimental flags where they do not.

## How a run flows (example)

```mermaid
sequenceDiagram
    participant Dev as Maintainer
    participant GH as GitHub (issues, labels, PRs)
    participant GA as GitHub Actions (mw)
    participant CA as Claude (claude-code-action)
    participant CU as Cursor cloud agent

    Dev->>GH: apply label "factory" to issue #42
    GH->>GA: issues.labeled -> mw-signal.yml
    GA->>GA: mw run signal: check labeler permission, start item
    GA->>GH: label mw:stage:plan (as factory app)
    GH->>GA: issues.labeled -> mw-stage-plan.yml
    GA->>CA: mw run stage plan (prepare -> claude-code-action -> finish)
    CA-->>GA: spec text (structured output)
    GA->>GH: post spec comment, label mw:stage:code
    GH->>GA: issues.labeled -> mw-stage-code.yml
    GA->>CU: POST /v1/agents (idempotent agentId, branch mw/42-...)
    GA->>GH: comment "code agent started", job ends
    CU->>GH: push branch, open PR #57
    GH->>GA: pull_request.opened -> mw-signal.yml
    GA->>GH: link PR to #42, label mw:stage:review
    GH->>GA: issues.labeled -> mw-stage-review.yml
    GA->>CA: review PR #57
    CA-->>GA: verdict approve
    GA->>GH: review comment, label mw:stage:merge, request reviewer
    Dev->>GH: merge PR #57
    GH->>GA: pull_request.closed (merged) -> mw-signal.yml
    GA->>GH: label mw:done
```

## Document map

| Spec | Topic |
| --- | --- |
| [0002](0002-config-schema.md) | `millwright.yaml` schema, prompts, lockfile, versioning |
| [0003](0003-cli-ux.md) | Commands, flags, output, errors, exit codes, `--json` |
| [0004](0004-providers.md) | Provider traits, capability contract, v1 adapters |
| [0005](0005-state-and-reconcile.md) | GitHub as state, ownership, plan and drift, run-time state machine |
| [0006](0006-identity-and-secrets.md) | GitHub App setup, secret references, local auth |
| [0007](0007-security.md) | Per-stage lint, least privilege, prompt injection |
| [0008](0008-guardrails-open-question.md) | Platform guardrails: options only (OPEN) |

## Open questions

Open questions are marked **OPEN** where they occur. The full list is in [docs/roadmap.md](../roadmap.md#open-questions).
