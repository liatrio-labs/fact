<p align="center"><img src="assets/fact.svg" alt="fact logo" width="160"></p>

# fact
Factory As Code Tool — define your software factory as code.

> **Status: pre-alpha.** This repository holds the design. The `fact` binary has its full command tree (`fact --help`), `fact explain <code>`, and `fact validate` for the agent files, `_factory.md`, and the flow graph (layers 1 to 5). Every other command is a stub that exits `1` until its slice lands. See [docs/roadmap.md](docs/roadmap.md) and the [PR/FAQ](docs/prfaq.md).

Every team that puts coding agents into its delivery loop ends up hand-wiring the same parts: a project tool state or label that starts work, jobs that call agents, a bot identity so one step can trigger the next, a prompt per step, a review gate, and some way to see what is in flight. The wiring ends up spread across project tool settings, CI configuration, vendor dashboards, and secrets, and nobody can review it as one change.

fact defines the whole factory as a directory of Markdown files, one per agent, kept under version control wherever suits your team. Each file's frontmatter says what the agent is for, what triggers it, which provider and model run it, the writes it may make, its limits, and the human approvals around it. The body is the prompt. fact infers the flow from the triggers and shows it as a graph.

You keep the systems you already use: your project tool, your event source or CI, and your agents. `fact plan` shows what will change. `fact apply` wires those systems together: a bot identity for the factory, stage markers in your project tool, secret references, and, where your event source needs them, thin generated jobs. When the jobs run, they call the same `fact` binary, which reads state from your project tool and code host, dispatches agents, applies the writes each agent is allowed to make, and moves each task to its next stage. There is no fact server. State lives in your systems.

## Adapters

fact talks to each system through an adapter. The core model and the agent file format are the same whichever adapters you choose.

| Kind | First release | Planned |
| --- | --- | --- |
| Project tool (`project-tool`) | GitHub Issues and Projects | Linear, Jira, Vercel boards |
| Code host (`repository`) | GitHub | GitLab |
| Event source (`events`) | GitHub Actions | Other CI systems; scheduled polling |
| Agents (`provider`) | Claude Managed Agents (the default); Cursor cloud agents; Claude via claude-code-action | Claude cloud scheduled tasks (experimental), Devin, Copilot coding agent, Codex |

`fact init` uses Claude Managed Agents (`provider: claude-managed`) by default. Each stage runs as a session on Anthropic's platform. `fact apply` creates one agent per stage and the environment the sessions run in. The agent jobs sign in with GitHub OIDC through workload identity federation, so no Anthropic API key is stored in the repository or CI. `fact plan` prints the issuer and rule to add in the Claude Console ([0004](docs/specs/0004-providers.md#claude-managed-agents), [0006](docs/specs/0006-identity-and-secrets.md#claude-managed-agents)).

## A factory is a directory of agent files

```text
.fact/agents/
├── _factory.md        # optional: project tool, code host, event source, identity, profiles, default limits
├── planner.md         # trigger: intake        → writes a spec comment
├── coder.md           # trigger: planner.done  → opens a draft pull request
├── reviewer.md        # trigger: coder.done    → reviews; a maintainer merges
└── fact.lock    # written by fact
```

One agent file, `coder.md`:

```markdown
---
description: Implement the approved spec and open a draft pull request.
intent: >
  Turn an approved spec into the smallest change that meets its acceptance
  criteria, with tests, so a maintainer reviews one focused pull request.
profile: claude                    # provider, model, and auth (secret references) from _factory.md
tools: [Read, Edit, Write, Grep, Glob, Bash]
trigger:
  - planner.done
  - { on: reviewer.changes-requested, max-loops: 2 }
context: [handoffs, task]
outputs:                           # the agent only proposes; fact applies these writes, nothing else
  open-pr: { max: 1, labels: [fact], draft: true }
  comment: { max: 1 }
limits: { timeout: 45m, max-turns: 60, budget: 8usd, cooldown: 5m }
approval:
  before:                          # a maintainer approves the spec before coding starts
    approvers: ["@acme/web-maintainers"]
    wait-for: command              # "/fact approve" or "/fact reject" on the task
hooks:
  after:
    - if: done
      set-status: In Review        # move the task in the project tool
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

`name`, `description`, `model`, and `tools` mean what they mean in a Claude Code subagent file. A file with no `outputs:` can write nothing. Any unknown key is an error. Full format: [0002](docs/specs/0002-agent-files.md).

## See the flow and the change before it happens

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

With the GitHub adapters, the factory authenticates through the Liatrio-hosted `fact` GitHub App via GitHub Actions OIDC (no private key or GitHub secret required), stage markers are labels, and the event source runs generated workflows:

```text
$ fact plan
  Validated .fact/agents (3 agents, 4 files) in 11 ms
  Read acme/web in 1.4 s

Flow:  intake → planner → ⏸ coder ⇄ reviewer (max 2) → ⏸ merge → done

Authority (new factory: what each agent may write and spend)
  planner   writes  comment ≤1                          limits  30m · 50 turns · 5usd
  coder     writes  open-pr ≤1 [fact, draft] · comment ≤1  limits  45m · 60 turns · 8usd · cooldown 5m
  reviewer  writes  review ≤1 · comment ≤2              limits  20m · 40 turns · 5usd

fact will make these changes to acme/web:

  GitHub App
  - manual   install `fact` on acme/web           https://github.com/apps/fact/installations/new

  GitHub environment
  + create   environment fact-agents                      deploy from main only

  Variables and secrets
  ! missing  secret   FACT_ANTHROPIC_API_KEY               set it: fact secrets set FACT_ANTHROPIC_API_KEY

  Labels
  + create   label factory, fact
  + create   label fact:stage:planner, fact:stage:coder, fact:stage:reviewer
  + create   label fact:running, fact:waiting, fact:failed, fact:done, fact:paused

  Workflows (written to your working tree; commit and merge them to take effect)
  + write    .github/workflows/fact-signal.yml
  + write    .github/workflows/fact-stage-{planner,coder,reviewer}.yml
  + write    .github/workflows/fact-reconcile.yml
  + write    .fact/agents/fact.lock

  Checks (not changed by fact)
  !! main has no rule that requires pull requests. see: fact explain MW-S009

Plan: 18 to create, 0 to change, 0 to delete.
Blocked: 1 missing secret. `fact apply` stops before the steps that need it.

Next: fact secrets set FACT_ANTHROPIC_API_KEY && fact apply
```

The sample factory runs in the default mode. In Cursor automation mode, the plan also creates one `fact:run:<id>` label per agent that uses it.

Then, after the generated files are merged:

```text
$ fact status
acme/web · factory acme-web · fact 0.1.0

  STAGE     TASK                                       STATE     FOR    DETAIL
  planner   #41  Export invoices as CSV                running   3m     run 13800291 · turn 12/50
  coder     #38  Dark mode toggle                      running   22m    run 13800104 · $2.10 of 8usd
  reviewer  #33  Rate-limit webhooks        PR #49     waiting   2d     approval after: merge PR #49
```

## Principles

- **No control plane.** A CLI and the systems you already use. No server, no daemon, no hosted database.
- **Your systems are the state.** Your project tool shows each task's stage; comments and pull requests carry handoffs. Anyone can see what is in flight without installing anything.
- **One file per agent.** Settings in frontmatter, prompt in the body, flow inferred from triggers and checked by `fact validate`: no cycles without a bound, no orphans, no unknown triggers, no races.
- **Agents propose, fact writes.** Agents run without write access. A separate step with a narrow token applies only the writes each file's `outputs` allows.
- **Every run is bounded.** Timeouts, turns, budgets, and cooldowns per agent, plus loop bounds and factory-wide caps, because one agent's outcome starts the next.
- **Neutral core, explicit adapters.** The model and format do not depend on one vendor. Each adapter declares what its system supports natively, what fact emulates, and what needs a manual step.
- **Thin jobs.** Generated jobs hold triggers, permissions, and `fact run stage <id>`. All logic lives in the versioned `fact` binary.
- **Plan, then apply.** `apply` is idempotent and resumable. fact never changes or deletes anything it did not create.
- **Tested from day one.** Every behaviour ships with its tests; adapters pass a shared conformance suite. See [0009](docs/specs/0009-testing-and-evals.md).
- **A human merges.**

## Install

```bash
# macOS and Linux
brew install liatrio-labs/tap/fact
```

Without Homebrew:

```bash
# Linux and macOS: downloads the release, checks the checksum and the attestation, installs to ~/.local/bin
curl -LsSf https://raw.githubusercontent.com/liatrio-labs/fact/main/install/install.sh | sh
```

```powershell
# Windows (PowerShell): installs to %LOCALAPPDATA%\fact\bin
irm https://raw.githubusercontent.com/liatrio-labs/fact/main/install/install.ps1 | iex
```

Both scripts read `FACT_VERSION` (a release tag; the default is the latest), `FACT_INSTALL_DIR`, `FACT_REQUIRE_ATTESTATION=1` (fail instead of skipping the attestation check when `gh` is not installed), and `FACT_SKIP_ATTESTATION=1`. The checksum is always checked and nothing is installed when a check fails.

Planned: `cargo install fact-cli` and `cargo binstall fact-cli` once the crates are on crates.io. The binary is `fact`; the crate is `fact-cli` because `fact` and `fact` are taken.

Every release artifact has a SHA-256 checksum and a Sigstore signature (a GitHub artifact attestation). Verify a download with `gh attestation verify <file> --repo liatrio-labs/fact`. The installers and the setup action (`liatrio-labs/fact/setup`) check the checksum, and the setup action also verifies the attestation and fails if it cannot ([0007](docs/specs/0007-security.md#supply-chain-of-fact-itself)).

## Commands

| Command | What it does |
| --- | --- |
| `fact init` | Interactive wizard. Asks about your project tool, event source, and agents. Writes `.fact/agents/` with starter agent files. Touches nothing remote. |
| `fact validate` | Offline checks: frontmatter schema, inheritance, flow graph, references, adapter capabilities, security lint. The one network read is the org policy, which is cached. |
| `fact graph` | Print the flow inferred from triggers (text, Mermaid, DOT, or JSON). |
| `fact plan` | Read-only diff of desired versus actual, with authority changes first. `--staged` previews the writes agents may make. |
| `fact apply` | Make it so. Asks first. Safe to rerun. |
| `fact status` | Tasks in flight, read from your project tool and code host. |
| `fact doctor` | Check credentials, permissions, secrets, adapters, limits, and branch rules. |
| `fact auth login\|status\|logout <system>` | Local credentials. For GitHub, a device-flow login with fact's OAuth client id; `gh` is not required. |
| `fact secrets list\|set\|check` | Manage the secrets that agent files reference. Values never touch disk. |
| `fact explain <code>` | Long explanation of an error or lint code, for example `fact explain MW0402`. |
| `fact run stage\|signal\|forward\|token` | Run one phase of one stage, route an event, or exchange GitHub Actions OIDC for a broker token. Called by the generated jobs, not by hand. |
| `fact export ofs` | Export the factory directory to an Open Factory Spec (OFS) v0.1 tree (`factory.yaml`, `workers/`, `stages/`, `automations/`). |
| `fact reconcile` | Timeouts, cooldowns, stuck tasks, and provider polling. Called by the scheduled job. |
| `fact audit --org <owner>` | Later (after v0.1). Report factories across an organization that break the org policy. |

All commands support `--json`, honour `NO_COLOR`, and never prompt without a TTY. Full reference: [docs/specs/0003-cli-ux.md](docs/specs/0003-cli-ux.md).

## Documentation

| Document | Topic |
| --- | --- |
| [PR/FAQ](docs/prfaq.md) | The product narrative |
| [0001 Overview](docs/specs/0001-overview.md) | Provider kinds, stages, goals, non-goals, principles |
| [0002 Agent files](docs/specs/0002-agent-files.md) | Agent file format, outputs, limits, approvals, hooks, `_factory.md`, inferred graph, lockfile |
| [0003 CLI UX](docs/specs/0003-cli-ux.md) | Commands, output, errors, exit codes |
| [0004 Providers](docs/specs/0004-providers.md) | Capability contract, adapter traits; GitHub, Cursor, Claude adapters |
| [0005 State and reconcile](docs/specs/0005-state-and-reconcile.md) | State in your systems, ownership, drift, task and stage state machines |
| [0006 Identity and secrets](docs/specs/0006-identity-and-secrets.md) | Factory identities, secret references; the GitHub App and OIDC broker |
| [0007 Security](docs/specs/0007-security.md) | Per-agent lint, safe outputs, least privilege, prompt injection |
| [0008 Guardrails](docs/specs/0008-guardrails.md) | Org policy as code for platform teams, plus audit |
| [0009 Testing and evals](docs/specs/0009-testing-and-evals.md) | Test layers, conformance suite, evals, CI cadence |
| [0010 GitHub Identity Broker](docs/specs/0010-github-identity-broker.md) | OIDC token broker for the `fact` GitHub App, threat model, and Vercel Functions deployment |
| [0011 Open Factory Spec](docs/specs/0011-open-factory-spec.md) | Decision record for OFS v0.1 interoperability, field mapping, and `fact export ofs` |
| [Prior art](docs/prior-art.md) | What exists and what we borrow |
| [Roadmap](docs/roadmap.md) | v0.1 slices with their tests, what comes next, decided and open questions |

Contributing with a coding agent? Read [AGENTS.md](AGENTS.md).

## License

[MIT](LICENSE).
