# 0001: Overview

- Status: Draft
- Applies to: v0.1

## Problem

Every team that wires coding agents into its delivery loop builds the same plumbing by hand: a project tool state or label that starts work, a job that calls an agent, a bot identity that lets one step trigger the next, a prompt per step, a review gate, a way to see what is in flight. The plumbing is spread across project tool settings, CI configuration, vendor dashboards, and secrets. Nobody can review it as one change, and nobody can tell what is deployed versus what was intended.

## What fact is

fact lets a small app team define its software factory as code and wire it into the systems the team already uses. The team keeps its project tool (for example Linear, Jira, or GitHub Issues), its event source or CI, and its agents (for example Cursor or Claude). fact adds no new control plane: it connects those systems and keeps factory state in them.

The factory is a directory of Markdown files under version control, one file per agent. There is no other config file:

```text
.fact/agents/
├── _factory.md        # optional: project tool connection, identities, profiles, shared defaults
├── planner.md         # one agent: frontmatter (description, provider, model, trigger, outputs, limits, approvals, hooks) + prompt body
├── coder.md
├── reviewer.md
└── fact.lock    # written by fact: pinned fact version, adapter versions, file digests
```

Each agent file's frontmatter says what triggers it (for example `trigger: planner.done`). fact infers the factory's flow graph from those triggers and shows it in `fact plan` and `fact graph`, because no single file shows the whole flow. By default the directory lives in the application repository. A factory can also live in a factory repository that holds no product code and drives several repositories as one factory. See [0002](0002-agent-files.md#where-the-directory-lives).

The `fact` CLI validates the directory, shows a plan (desired versus actual), and applies it. Apply sets up whatever each adapter needs in the team's systems: a bot identity for the factory, the markers that show each task's stage, the secret references the stages need, and, where the event source runs job files, thin generated jobs. At run time the same binary runs inside the team's own jobs (`fact run stage <id>`) and does all the work: it reads state from the project tool and code host, dispatches agents, posts handoffs, and moves the task to the next stage.

### Provider kinds

fact talks to the outside world only through adapters. Each adapter implements one provider kind:

| Kind | Question it answers | First-release adapter | Later |
| --- | --- | --- | --- |
| `project-tool` | Where do tasks live, and how is each task's stage shown? | GitHub Issues (and Projects) | Linear, Jira, Vercel boards |
| `repository` | Where do code, branches, and pull requests live? | GitHub | GitLab |
| `events` | What runs `fact` when something happens? | GitHub Actions | Other CI systems; scheduled polling |
| `agents` | Who does the work in an agent stage? | Cursor cloud agents; Claude through claude-code-action | Claude cloud scheduled tasks (experimental, after v0.1), Devin, Copilot coding agent, Codex, others |

The core model (tasks, stages, outcomes, handoffs, ownership, plans) knows nothing about any one vendor. Vendor details live in the adapters and in the adapter sections of each spec. The first release ships GitHub adapters for project tool, repository, and events; the PR/FAQ names Linear and Jira as project tools customers use, and those adapters come later ([roadmap](../roadmap.md)).

### Stages

Each agent file is one stage. A stage always has an agent, and can have human gates and deterministic hooks around it, all declared in the same frontmatter:

| Part | Frontmatter | What it does | Example |
| --- | --- | --- | --- |
| Approval before | `approval.before` | A person must approve before the agent starts. fact never approves for them. | A maintainer approves the spec before coding starts. |
| Hooks before | `hooks.before` | Deterministic actions as the factory identity: checks, commands, project tool changes. | Check that the task has acceptance criteria. |
| Agent | provider, model, tools, limits, and the prompt body | fact renders the prompt and dispatches it to an agent adapter. The agent has no write access; it returns proposed writes. | Plan agent writes a spec. Code agent opens a pull request. Review agent reviews. |
| Outputs | `outputs` | A separate fact step, with a narrow token, applies the writes the agent proposed, if the file's `outputs` allowlist permits them. No `outputs` means no writes. | Open one draft pull request; post one comment. |
| Hooks after | `hooks.after` | Deterministic actions, optionally only for some outcomes. | Move the task to "In Review". |
| Approval after | `approval.after` | A person must approve the result before the next stage. | A maintainer merges the pull request. |

## Primary user

An app developer on a small team (2 to 15 engineers). The factory definition lives under version control where the team chooses. Teammates read and change it through ordinary code review. They see work in flight with `fact status`, or directly in their project tool and code host (stage markers, comments, pull requests).

Secondary user: a platform team that wants guardrails across many teams. It writes an org policy file that fact evaluates and the code host requires as a check; see [0008](0008-guardrails.md).

## Goals

1. One directory describes the whole factory. A change to the factory is one reviewable diff, and `fact plan` shows the flow graph that results.
2. `fact plan` shows exactly what `fact apply` will do, before it does it, and it is accurate.
3. `fact apply` is idempotent and resumable. Running it twice changes nothing the second time. Interrupting it and running it again finishes the job.
4. All factory state lives in the team's existing systems, through each adapter. Anyone with access to the project tool can see what is in flight without fact installed.
5. fact never deletes or changes a resource it did not create.
6. Every stage runs with the least privilege it needs. Agents propose writes; fact applies only what each file's `outputs` allows, within its `limits`. The security lint flags unsafe designs before they deploy.
7. CLI UX matches the best current tools: fast, helpful errors with a fix, honest progress, machine-readable output on request, safe defaults, no surprises.
8. Vendor differences are explicit. Each adapter declares what it supports natively, what fact emulates, what needs a manual step, and what is unsupported.
9. Every behaviour ships with its tests. See [0009](0009-testing-and-evals.md).

## Non-goals

1. **No control plane.** There is no fact server, no hosted service, no daemon, no database. If a feature needs a long-running process, it runs as a job on the team's own event source, or it does not ship.
2. **No agent runtime.** fact does not run models or sandboxes. Vendor cloud agents and the team's own job runners do the work.
3. **Not a project tool.** fact reads and writes the project tool the team already uses. It never becomes the place where tasks live.
4. **No auto-merge in v0.1.** A human merges. A later version can add merge behind an explicit human-approved stage.
5. **Not a general workflow engine.** Stages, triggers, and outcomes are a small fixed vocabulary for software delivery, not arbitrary DAGs of arbitrary steps.
6. **Not a replacement for CI.** Hooks can run checks, but the team's existing CI stays as it is.
7. **No hosted secret store.** Secret values live in the secret store of the team's systems. Agent files hold references only.
8. **No task spans repositories.** One task targets one repository. A factory can drive several repositories (a [factory repository](0002-agent-files.md#factory-repository-layout)), but each task works on exactly one of them.

## Principles

1. **The team's systems are the database.** The project tool shows which stage a task is in. Comments and pull requests carry handoffs. A factory-owned record per task carries machine detail. If those systems and fact disagree, the systems win. Each adapter decides where these live in its system ([0005](0005-state-and-reconcile.md)).
2. **Thin jobs, thick CLI.** Where an event adapter generates job files, they contain triggers, permissions, concurrency, and a call to `fact`. They contain no business logic. Changing behaviour means upgrading `fact` or editing an agent file, not hand-editing generated files.
3. **One file per agent.** Everything about an agent is in its file: settings in frontmatter, prompt in the body. Shared settings live in `_factory.md`. The flow is inferred, validated, and rendered by fact.
4. **Neutral core, explicit adapters.** The model, schema, planner, and state machine are vendor-neutral. Vendor-specific behaviour lives only in adapters.
5. **Plan before apply.** Every change to remote state is shown first. `validate` is offline and fast; its one network read is the org policy, which is cached. `plan` is read-only. `apply` asks before it writes, unless told not to.
6. **Ownership is explicit.** Every resource fact creates carries a marker or an inventory entry. fact ignores everything else, and it says so.
7. **Capabilities are a contract.** An adapter declares, per capability: native, emulated, manual, or unsupported. The planner and the lint use those declarations. The docs and `fact doctor` show them.
8. **Humans can always intervene.** A teammate can move a task by changing its stage in the project tool, retry a stage with a comment command, or stop the factory by pausing the task. fact treats a human change as authoritative and records it.
9. **Secure by default.** Least-privilege credentials per job, agents that can only propose writes, limits on every run, no secrets in agent files, intake gated on the permission of the person who starts it, untrusted text delimited and filtered, and no merge without a human.
10. **Boring technology.** Stable crates, stable vendor APIs where they exist, explicit experimental flags where they do not.

## How a run flows

In neutral terms:

```mermaid
sequenceDiagram
    participant Dev as Maintainer
    participant TR as Project tool (adapter)
    participant EV as Event source (runs fact)
    participant AG as Agent (agent adapter)
    participant CH as Code host (repository adapter)

    Dev->>TR: mark task ready for the factory
    TR->>EV: event (or scheduled poll) -> fact run signal
    EV->>TR: check permission, set stage marker "planner", write task record
    EV->>AG: fact run stage planner -> dispatch planner
    AG-->>EV: spec
    EV->>TR: post spec as handoff, emit planner.done, set stage marker "coder"
    EV->>AG: fact run stage coder -> dispatch coder
    AG-->>EV: commits (a pushed branch or a bundle) and proposal: open-pr
    EV->>CH: outputs step pushes the branch if needed and opens the pull request
    CH->>EV: pull request opened -> fact run signal
    EV->>TR: link pull request, emit coder.done, set stage marker "reviewer"
    EV->>AG: fact run stage reviewer -> dispatch reviewer
    AG-->>EV: proposal: review comment, verdict approve
    EV->>CH: outputs step posts the review
    EV->>TR: reviewer approval.after: mark waiting, notify approvers
    Dev->>CH: merge pull request
    CH->>EV: pull request merged -> fact run signal
    EV->>TR: reviewer.done has no listener: mark task done
```

### GitHub adapter example

With the first-release adapters (GitHub Issues, GitHub, GitHub Actions, Cursor, claude-code-action), the same run looks like this. Labels mark the stage, a GitHub App is the factory identity, and generated workflows call `fact`. Details are in the GitHub adapter sections of [0004](0004-providers.md), [0005](0005-state-and-reconcile.md), and [0006](0006-identity-and-secrets.md).

```mermaid
sequenceDiagram
    participant Dev as Maintainer
    participant GH as GitHub (issues, labels, PRs)
    participant GA as GitHub Actions (fact)
    participant CA as Claude (claude-code-action)
    participant CU as Cursor cloud agent

    Dev->>GH: apply label "factory" to issue #42
    GH->>GA: issues.labeled -> fact-signal.yml
    GA->>GA: fact run signal: check labeler permission, start item
    GA->>GH: label fact:stage:planner (as factory app)
    GH->>GA: issues.labeled -> fact-stage-planner.yml
    GA->>CA: fact run stage planner (prepare -> claude-code-action -> finish)
    CA-->>GA: spec text (structured output)
    GA->>GH: post spec comment, label fact:stage:coder
    GH->>GA: issues.labeled -> fact-stage-coder.yml
    GA->>CU: POST /v1/agents (idempotent agentId, branch fact/42-...)
    GA->>GH: comment "code agent started", job ends
    CU->>GH: push branch fact/42-...
    CU-->>GA: result: proposal open-pr (final message)
    GA->>GH: outputs step opens PR #57
    GH->>GA: pull_request.opened -> fact-signal.yml
    GA->>GH: link PR to #42, label fact:stage:reviewer
    GH->>GA: issues.labeled -> fact-stage-reviewer.yml
    GA->>CA: review PR #57
    CA-->>GA: proposal: review comment, verdict approve
    GA->>GH: outputs step posts the review, label fact:waiting, request review from maintainers
    Dev->>GH: merge PR #57
    GH->>GA: pull_request.closed (merged) -> fact-signal.yml
    GA->>GH: label fact:done
```

With Linear as the project tool (later), the stage marker is a Linear workflow state or label and the handoffs are Linear comments, while the code agent still pushes a branch to the code host and fact opens the pull request. How Linear events reach the event source without a server is deferred past v0.1 with the Linear adapter (Q-LINEAR-EVENTS in [0004](0004-providers.md#later-adapters)).

## Document map

| Spec | Topic |
| --- | --- |
| [0002](0002-agent-files.md) | Agent file format, `_factory.md`, inferred graph, lockfile, versioning; adapter settings |
| [0003](0003-cli-ux.md) | Commands, flags, output, errors, exit codes, `--json` |
| [0004](0004-providers.md) | Provider kinds, capability contract, adapter traits, first-release adapters |
| [0005](0005-state-and-reconcile.md) | State in the team's systems, ownership, plan and drift, run-time state machine |
| [0006](0006-identity-and-secrets.md) | Factory identities, secret references, local auth; the GitHub App |
| [0007](0007-security.md) | Per-stage lint, least privilege, prompt injection |
| [0008](0008-guardrails.md) | Platform guardrails: org policy as code, plus audit |
| [0009](0009-testing-and-evals.md) | Test layers, conformance suite, evals, CI cadence |
| [PR/FAQ](../prfaq.md) | The product narrative these specs implement |

## Open questions

Open questions are marked **OPEN** where they occur. The full list is in [docs/roadmap.md](../roadmap.md#open-questions).
