# Prior art

What exists, what millwright borrows, and where it differs. Links were checked on 2026-12-02. Product details change quickly; each entry says what was observed and where.

## The short version

Most tools in this space are either **a runtime** (a service or agent process that watches a project tool and runs agents: Foreman, Symphony, Cyrus, Open SWE/Robin) or **a single-vendor automation surface** (Cursor Automations, Devin Automations, Claude cloud tasks, Copilot coding agent, gh-aw). millwright is neither. It is a deploy tool: it takes one declarative definition and wires the team's existing project tool, event source, and agents together, keeps state in those systems, and has no runtime of its own. The first-release adapters target GitHub Issues, GitHub Actions, Cursor, and Claude. The closest relatives in spirit are Terraform-style "as code" tools for agents (OpenAgentPack, AgenTopology) and GitHub's own gh-aw.

## Comparison

| Project | Kind | State lives in | Runtime we would host | Multi-vendor agents | Plan/apply | Closest overlap |
| --- | --- | --- | --- | --- | --- | --- |
| eve Software Factory (Foreman) | Agent app on Vercel | GitHub + Vercel Blob + eve sessions | Yes (a Vercel deployment) | Models via AI Gateway; one runtime | No | Pipeline of stations, GitHub intake |
| GitHub Agentic Workflows (gh-aw) | Compiler: Markdown → Actions | GitHub | No | Copilot, Claude Code, Codex, Gemini, Pi | Compile step | Thin generated workflows, safety model |
| OpenAI Symphony | Spec + reference daemon | Project tool + local workspaces | Yes (a long-running service) | Codex (spec is agent-agnostic) | No | Repo-owned `WORKFLOW.md` |
| AgenTopology | Language + scaffolder | Generated files | No | Many (scaffolds per platform) | `plan` = execution brief | Declarative team definition |
| OpenAgentPack | IaC for agent platforms | Local state file + provider | No | Several agent platforms | Yes, with drift | Plan/apply, capability contract |
| Cursor Automations / Terraform provider | Vendor automation | Cursor | No (Cursor hosts) | Cursor only | Via Terraform | Triggers + prompts as code |
| Claude Code Action | Actions step | GitHub | No | Claude only | No | Agent inside Actions |
| Claude cloud scheduled tasks | Vendor automation | Anthropic | No (Anthropic hosts) | Claude only | No | Triggered cloud agent |
| Devin Automations | Vendor automation | Devin | No (Devin hosts) | Devin only | Via Terraform | Triggers, conditions, actions |
| Copilot coding agent | Vendor agent on GitHub | GitHub | No (GitHub hosts) | Copilot + third-party agents | No | Issue assignment → PR |
| Open SWE (now "Robin") | Agent app | LangGraph/Deep Agents | Yes | Models via LangChain | No | End-to-end factory |
| Cyrus | Agent service | Project tool + local worktrees | Yes (self-hosted or SaaS) | Claude Code, Codex, Cursor, Gemini, OpenCode | No | Project-tool-driven agent runs |
| safe-settings | GitHub App for settings as code | Admin repo | Yes (an app server) | n/a | Dry-run (`nop`) on PRs | Ownership, additive mode, PR dry-run |

## eve Software Factory template (Foreman)

- Repository: [vercel-labs/eve-software-factory-template](https://github.com/vercel-labs/eve-software-factory-template). Docs: [ask-foreman.dev/docs](https://ask-foreman.dev/docs). Framework: [eve](https://eve.dev/docs/introduction), Vercel's filesystem-first framework for durable agents.
- What it is: an eve agent named Foreman. Work arrives from a `factory` label, an @mention, Linear, or HTTP. An orchestrator triages it and runs stations (classifier, researcher, analyst, implementer, reviewer), each a subagent with its own instructions, sandbox, and tools. Output is a reviewed **draft** PR. A person marks it ready and merges.

Borrow (implementation inspiration, not naming):

- **Labeler permission check.** Its `.github/ARCHITECTURE.md` notes that GitHub fires `labeled` for labels attached at issue creation, which issue templates let anyone do, so the hook verifies the labeler holds at least triage. Adopted as `intake.require-permission` and lint `MW-S002`.
- **Stations with structured outputs.** Each station returns JSON validated against a schema; the orchestrator acts on fields, not prose. Adopted as the schema-validated agent result document and fixed outcome sets.
- **Draft PRs as the unattended ceiling; merge not available at all.** Adopted: drafts by default, no merge in v0.1.
- **Branch prefix for agent pushes**, refusing `main`/`master`, and the explicit statement that branch protection is still required because the prefix rule lives in the factory's own code. Adopted as the `mw/` prefix and `MW-S009`.
- **Per-command, narrowly scoped installation tokens** (`repo-read`, `repo-triage`, `repo-push`) that fail closed. Adopted in spirit as per-stage token narrowing.
- **No workflow-file writes by default** (`FACTORY_ALLOW_WORKFLOW_CHANGES` is off). Adopted: the factory app never gets `workflows`.
- **Bounded review loop** (at most two revision cycles) and CI-fix attempts counted from the thread. Adopted as `max-loops` and per-item budgets.
- **A "Residual risks" section** that states what the design does not close. Adopted in [0007](specs/0007-security.md#residual-risks).
- **Reviewer on a different vendor than the implementer.** Supported naturally: any stage can use any agent.
- **Handoff artifacts by id** instead of pasting long documents through the orchestrator. Adopted as handoff comments referenced from the state comment.

Contrast:

- Foreman is a running service (a Vercel deployment with webhooks, sandboxes, Blob memory). millwright deploys onto **the team's own event source (first: GitHub Actions) + vendor cloud agents** and runs nothing of its own.
- Foreman's agents run in sandboxes it controls, so it can broker credentials at a firewall. millwright delegates execution to vendors and can only bound credentials it issues (the app token) and GitHub-side settings.
- Foreman keeps a "factory brain" memory. millwright keeps state only in the team's project tool and code host; long-lived memory is out of scope for v0.1.
- Foreman's pipeline is code in the template. millwright's pipeline is data: a directory of agent files whose triggers define the flow.

## GitHub Agentic Workflows (gh-aw)

- Repository: [github/gh-aw](https://github.com/github/gh-aw). Docs: [github.github.com/gh-aw](https://github.github.com/gh-aw/), [security architecture](https://github.github.com/gh-aw/introduction/architecture/).
- What it is: a `gh` extension. Each workflow is Markdown with YAML frontmatter (triggers, permissions, tools, engine). `gh aw compile` validates it and generates a `.lock.yml` Actions workflow. Agent jobs are read-only and sandboxed by default; writes go through validated **safe outputs** applied by separate jobs with scoped permissions. Engines include Copilot, Claude Code, Codex, Gemini, and Pi.

Borrow:

- **Compile to committed Actions YAML.** Same decision as millwright's generated workflows.
- **Separate the agent from the write.** Adopted as `outputs:`; see [Agent files, safe outputs, and limits](#agent-files-safe-outputs-and-limits).
- **Markdown + frontmatter**, one file per workflow. Adopted as one file per agent.
- **Limits in frontmatter** (`timeout-minutes`, `max-turns`). Adopted as `limits:`.

Contrast:

- gh-aw is a set of independent agentic workflows. millwright is a **staged pipeline** with item state that spans many workflows and many vendors.
- gh-aw runs the agent engine inside the Actions job. millwright also dispatches to vendor cloud agents (Cursor, Claude cloud) that run elsewhere.
- gh-aw's lock file is the compiled workflow. millwright's lock pins the `mw` version and action SHAs; logic stays in the binary, so the generated YAML stays thin and stable across mw upgrades.
- Overlap risk: if gh-aw grows pipelines and cross-workflow item state, it covers more of what millwright's GitHub adapters do. millwright's differentiators would remain project tool choice (Linear, Jira, GitHub Issues), multi-vendor cloud agents, and plan/apply of the whole factory.

## Agent files, safe outputs, and limits

Three ideas in the agent file format ([0002](specs/0002-agent-files.md)) come straight from GitHub Agentic Workflows and Claude Code subagents.

**One Markdown file per agent, settings in frontmatter, prompt in the body.** gh-aw workflows ([frontmatter reference](https://github.github.com/gh-aw/reference/frontmatter/)) and [Claude Code subagents](https://code.claude.com/docs/en/sub-agents) both use this shape, and many developers already write it. millwright reuses the subagent keys that apply, with the same meaning: `name`, `description`, `model`, and `tools` (as a list or a comma-separated string). Two differences: a subagent's `name` need not match its file name, while millwright requires it to, so the file name is the one id; and Claude's `maxTurns` and `hooks` do not carry over (millwright has `limits.max-turns`, and its `hooks` are deterministic project tool actions, not tool-use hooks).

**Safe outputs.** gh-aw's [safe outputs](https://github.github.com/gh-aw/reference/safe-outputs/) give the agent no write permissions. The agent requests writes through structured output, and separate permission-controlled jobs apply permitted requests, with a `max` per output type (default 1), configured labels, and a `staged: true` preview mode that skips every write. millwright adopts the model as `outputs:` with the same `max`, `labels`, and `staged` options and a smaller set of kinds (`comment`, `open-pr`, `review`, `add-labels`). One deliberate difference: when gh-aw has no `safe-outputs:` section it enables `create-issue` with conservative defaults; millwright enables nothing, so a missing `outputs:` means no writes.

**Limits.** gh-aw puts `timeout-minutes` (default 20) and `max-turns` in frontmatter, and adds budget and per-user rate limits; Claude subagents have `maxTurns`. millwright groups them under `limits:` (`timeout`, `max-turns`, `budget`, `cooldown`), because a millwright stage is usually started by another stage's outcome, and those chains need bounds per run as well as per loop.

Not adopted yet, but next on the [roadmap](roadmap.md#next-after-v01): gh-aw's `network:` allowlist, `imports:`, and safe-output authorization gates.

## OpenAI Symphony

- Repository: [openai/symphony](https://github.com/openai/symphony). Spec: [SPEC.md](https://github.com/openai/symphony/blob/main/SPEC.md).
- What it is: a specification (and an Elixir reference implementation) for a long-running service that polls a project tool, creates an isolated workspace per issue, and runs a coding agent there. Runtime behaviour comes from a repository-owned `WORKFLOW.md` (YAML front matter for project tool, polling, workspace, hooks, agent settings; Markdown body as a Liquid-style prompt template).

Borrow:

- **Workflow policy in the repository**, versioned with the code. Same idea as the factory directory.
- **Front matter + prompt body** in one `WORKFLOW.md`. millwright splits it into one file per agent.
- **A run can end at a handoff state** (for example "Human Review"), not only "Done". Same as approval gates.
- **Restart recovery from project tool state without a database.** Same principle as millwright's state-in-the-project-tool rule.
- **Explicit trust posture**: the spec requires implementations to document theirs. millwright does this in 0007.

Contrast:

- Symphony is a daemon with an in-memory orchestrator, polling loop, and local workspaces. millwright has no daemon; project tool and code host events and the team's own jobs drive everything.
- Symphony ignores unknown front matter keys for forward compatibility. millwright rejects unknown keys (except `x-*`) because silent typos in security settings are worse than a version error.

## AgenTopology

- Repository: [agentopology/agentopology](https://github.com/agentopology/agentopology).
- What it is: a declarative language (`.at` files, its own grammar) for a team of agents: agents, flows with conditional loops (`reviewer -> writer [when verdict == revise, max 2]`), gates, memory, triggers. `scaffold` generates platform-native config (Claude Code, Cursor, Codex, Copilot, and others); `plan` produces an execution brief for an agent already in session.

Borrow:

- **Bounded loops in the flow definition** (`max 2`). Same as `max-loops`.
- **Validation as a first-class step** with many rules before generating anything.
- **One declaration, many platform targets** as an explicit goal.

Contrast:

- A custom language versus plain YAML with a JSON Schema. YAML gets editor support everywhere for free; a custom grammar needs its own tooling.
- AgenTopology describes agent teams inside a coding session. millwright deploys a delivery pipeline onto the team's project tool, code host, and vendor clouds, with state, identity, and secrets.

## OpenAgentPack

- Repository: [modelstudioai/OpenAgentPack](https://github.com/modelstudioai/OpenAgentPack). Docs: [state and drift](https://github.com/modelstudioai/OpenAgentPack/blob/main/docs/concepts/state-and-drift.md), [provider capability table](https://github.com/modelstudioai/OpenAgentPack/blob/main/docs/reference/providers.zh-CN.md).
- What it is: infrastructure as code for agent platforms. `agents.yaml` is desired state; `agents plan` refreshes remote state by default, detects drift (`in_sync`, `drifted`, `missing`, `unchecked`), and shows create/update/delete; `agents apply` reconciles. A local `agents.state.json` maps declared resources to remote ids with content hashes. Providers declare each resource type as `native`, `emulated`, or `unsupported`; emulated features produce warnings at plan time.

Borrow:

- **Capability contract** (native/emulated/unsupported). millwright adds `manual` for vendor setup that only exists in a UI but can be verified.
- **Refresh by default in plan**, `--refresh-only` for drift-only reports.
- **Content-hash comparison on normalized fields**, so read-only fields never cause false drift.
- **Adoption of existing remote resources** as an explicit operation.

Contrast:

- OpenAgentPack keeps a local state file. millwright keeps no local state: markers on resources and an inventory in the team's own systems, so teammates share the same view without passing a file around.
- OpenAgentPack manages agent definitions on agent platforms. millwright manages a delivery pipeline whose agents are dispatched per item at run time.

## Cursor Automations and the Cursor Terraform provider

- Docs: [Automations](https://cursor.com/docs/cloud-agent/automations), [Cloud Agents API](https://cursor.com/docs/cloud-agent/api/endpoints). Terraform: [cursor/terraform-provider-cursor](https://github.com/cursor/terraform-provider-cursor), resource [`cursor_platform_workflow`](https://registry.terraform.io/providers/cursor/cursor/latest/docs/resources/platform_workflow).
- What it is: Automations run Cursor cloud agents on schedules or events (GitHub PR and push events, issue and PR label changes, CI completed, comments, Slack, Linear, PagerDuty, Sentry, webhooks). The Terraform provider manages an automation as a prompt plus triggers plus actions, with scope (user, team, team-editable) and an optional cloud environment. The Cloud Agents API (public beta) creates agents with `POST /v1/agents`, supports a client-supplied `agentId` for idempotent creates, `autoCreatePR`, branch control, follow-ups, run status, and run event streams.

Borrow:

- **Client-supplied ids for idempotent dispatch** (`agentId` → `409` on repeat). Central to millwright's retry safety.
- **Team-scoped service accounts** for billing and identity. Recommended for `MW_CURSOR_API_KEY`.
- **Triggers + prompt as code** (the Terraform resource) validates that teams want this managed declaratively.

Contrast:

- An automation moves the trigger into Cursor. By default millwright keeps triggers in the team's own event source so the whole pipeline, across vendors, is visible and ordered in one place. For teams that want Cursor to own the trigger, [automation mode](specs/0004-providers.md#cursor-automation-mode) keeps the graph and gates in mw and lets the automation fire on a marker mw sets. mw configures nothing through the Terraform provider; the automation is a `manual` step.

## Claude Code Action and Claude cloud scheduled tasks

- [anthropics/claude-code-action](https://github.com/anthropics/claude-code-action); docs at [code.claude.com/docs/en/github-actions](https://code.claude.com/docs/en/github-actions).
- What it is: a GitHub Action that runs Claude Code in a workflow job, triggered by mentions, labels, assignment, or an explicit `prompt`. Inputs include `allowed_bots`, `allowed_non_write_users`, `branch_prefix`, `github_token`, `claude_args`; outputs include `conclusion` and `structured_output`. It ships a GitHub App manifest for teams that want their own app. Its FAQ notes that the `github-actions` user cannot trigger subsequent workflows and recommends an app token.
- [Cloud scheduled tasks](https://code.claude.com/docs/en/routines) (formerly routines): saved Claude Code configurations run on Anthropic's infrastructure, triggered by schedule, GitHub events, or an [experimental API](https://platform.claude.com/docs/en/api/claude-code/routines-fire) (`POST /v1/claude_code/routines/{id}/fire`) with a per-routine token created in the web UI and shown once.

Borrow:

- **Bot allow-listing by exact name** rather than allowing all bots; the action's docs warn that `*` on public repositories lets external apps run it with prompts they control. mw sets exactly the factory app.
- **A custom app token as `github_token`** so the agent acts as the factory identity.
- **Structured output** for decisions.

Contrast:

- Claude cloud tasks are created only in a UI, which is the motivating case for the `manual` capability level.

## Devin Automations

- Docs: [Automations](https://docs.devin.ai/product-guides/automations), [create automation API](https://docs.devin.ai/api-reference/v3/automations/post-organizations-automations).
- What it is: event-driven workflows that start Devin sessions. An automation has a trigger (Slack, Teams, GitHub, GitLab, Linear, Jira, PagerDuty, schedule, webhook, and more), optional conditions, an optional preflight check (an LLM filter or a script), and actions (start a session, message a session, triage). Rate and spend limits. Manageable through an API and a Terraform provider.

Borrow:

- **Preflight checks** before spending an agent run. millwright's equivalent is a deterministic stage before an agent stage.
- **Spend limits** as a first-class setting. Same as `limits`.

Contrast: single vendor; triggers live in Devin.

## GitHub Copilot coding agent

- Docs: [kick off a task](https://docs.github.com/en/copilot/how-tos/copilot-on-github/use-copilot-agents/kick-off-a-task), [use via the API](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/cloud-agent/use-cloud-agent-via-the-api).
- What it is: assign an issue to Copilot (or a third-party coding agent on GitHub) and it opens a draft PR. The REST and GraphQL assignment APIs accept an `agent_assignment` (target repo, base branch, custom instructions, custom agent, model).

Relevant constraint: the agent tasks API and assignment need **user-to-server** tokens; GitHub App installation tokens are not supported. A millwright Copilot adapter cannot dispatch as the factory app. Deferred past v0.1 (Q-COPILOT-IDENTITY); see [0004](specs/0004-providers.md#later-adapters).

## Open SWE (now "Robin")

- Repository: [langchain-ai/open-swe](https://github.com/langchain-ai/open-swe). The README now presents the project as **Robin**, "an open-source software factory built on Deep Agents by LangChain".
- What it is: an agent application that investigates, implements in an isolated sandbox, validates, opens a PR, and then reviews PRs, monitors CI, and responds to feedback. Deploying it as is requires LangChain's managed Deep Agents runtime.

Borrow: the loop shape (plan, implement, validate, deliver, review, follow-up) matches millwright's default pipeline. Contrast: it is a runtime; millwright is not.

## Cyrus

- Repository: [ceedaragents/cyrus](https://github.com/ceedaragents/cyrus).
- What it is: an agent service that watches issues assigned to it (Linear, GitHub, GitLab, Slack), creates a Git worktree per issue, and runs Claude Code, Codex, Cursor, Gemini, or OpenCode sessions. Self-hosted or a hosted dashboard. Bring your own keys.

Borrow: multi-vendor agents behind one project-tool-driven flow; assignment as a trigger. Contrast: a host process with worktrees; millwright delegates execution to vendor clouds and Actions.

## safe-settings

- Repository: [github/safe-settings](https://github.com/github/safe-settings).
- What it is: a GitHub App that applies repository and org settings from YAML in a central admin repository, with org, suborg, and repo levels.

Borrow:

- **Dry-run on PRs** (`nop` mode posts what would change). millwright: `mw plan --format markdown` for a PR comment, and a future required check.
- **Additive mode**: `additive_plugins` keeps labels, collaborators, and similar resources that are not declared, instead of deleting them. millwright goes further with explicit ownership markers per resource.
- **Override validators** that check a lower level does not weaken a higher level (for example required approvals). The model for org policy in [0008](specs/0008-guardrails.md).

Contrast: safe-settings needs a running app server; millwright does not.

## Patterns and where they come from

| Pattern | Sources | millwright |
| --- | --- | --- |
| validate → plan → apply | Terraform, Pulumi, OpenAgentPack | [0003](specs/0003-cli-ux.md), [0005](specs/0005-state-and-reconcile.md) |
| Capability contract | OpenAgentPack | native/emulated/manual/unsupported, [0004](specs/0004-providers.md) |
| Reconcile and drift detection | Terraform refresh, OpenAgentPack, Kubernetes controllers | `plan` refresh, `reconcile` drift issue |
| Ownership markers, never delete the unknown | safe-settings additive mode | markers + an inventory in a hidden Git ref |
| One Markdown file with frontmatter per agent | gh-aw, Claude Code subagents, Symphony | `.millwright/agents/*.md`, [0002](specs/0002-agent-files.md) |
| Safe outputs: agent proposes, separate job writes | gh-aw | `outputs:` with `max`, `labels`, `staged` |
| Per-run limits in frontmatter | gh-aw (`timeout-minutes`, `max-turns`), Claude Code subagents (`maxTurns`) | `limits:` |
| JSON Schema from Rust types | schemars ecosystem; SchemaStore | `mw schema`, SchemaStore entry |
| Lockfile | Cargo, Terraform | `millwright.lock` |
| Org policy evaluated by a required check | Conftest/OPA, safe-settings override validators | Org policy file ([0008](specs/0008-guardrails.md)) |
| Per-stage security lint (lethal trifecta) | [Simon Willison](https://simonwillison.net/2025/Jun/16/the-lethal-trifecta/) | `MW-S001` |
| Labeler permission check, draft-PR ceiling, branch prefix | eve Software Factory | intake gate, drafts, `mw/` |
| Thin generated workflows | gh-aw lock files | `mw-*.yml` call `mw` |
| `import` existing setup | Terraform import, OpenAgentPack `sync`/`migrate` | `mw import`, later |
| CLI design | [clig.dev](https://clig.dev/), uv, jj, gh, Railway CLI | [0003](specs/0003-cli-ux.md) |

## Rust crates evaluated

Versions and dates from crates.io on 2026-12-02.

| Need | Crate | Version (date) | Decision |
| --- | --- | --- | --- |
| Args, help | [clap](https://github.com/clap-rs/clap) + clap_complete | 4.6.10 / 4.6.12 | Use. |
| Wizard prompts | [cliclack](https://github.com/fadeevab/cliclack) / [inquire](https://github.com/mikaelmello/inquire) | 0.5.7 / 0.9.5 | cliclack chosen: it fits the guided look of `init`. inquire is more widely used and has more prompt types, which the wizard does not need. |
| Progress | [indicatif](https://github.com/console-rs/indicatif) | 0.18.6 | Use. |
| TUI | [ratatui](https://github.com/ratatui/ratatui) | 0.30.2 | Not in v0.1. Maybe for `status --watch`. |
| Diffs | [similar](https://github.com/mitsuhiko/similar) | 3.2.1 | Use. |
| JSON Schema generation | [schemars](https://github.com/GREsau/schemars) | 1.2.3 | Use. |
| JSON Schema validation | [jsonschema](https://github.com/Stranger6667/jsonschema) | 0.64.0 | Use to validate agent result documents and proposed writes. |
| GitHub API | [octocrab](https://github.com/XAMPPRocky/octocrab) / [reqwest](https://github.com/seanmonstar/reqwest) | 0.54.9 / 0.13.5 | Chose a thin `reqwest` client behind an `HttpTransport` trait over `octocrab`. mw needs direct control over strict record-and-replay matching, exponential backoff and jitter with `Retry-After` honoring, rate-limit header tracking, credential redaction before errors leave the client, GitHub App JWT/installation tokens with narrowed permissions, OAuth device flow on `github.com`, and Projects v2 GraphQL; `octocrab`'s `tower` middleware and error types hide retry/redaction boundaries and pull duplicate TLS/JWT crypto stacks. |
| Snapshot tests | [insta](https://github.com/mitsuhiko/insta), [trycmd](https://github.com/assert-rs/trycmd), [assert_cmd](https://github.com/assert-rs/assert_cmd) | 1.49.0 / 1.2.1 / 2.2.2 | insta for rendered plans, workflows, diagnostics; trycmd for end-to-end CLI transcripts in Markdown; assert_cmd for exit codes and env behaviour. |
| Release | [cargo-dist](https://github.com/axodotdev/cargo-dist) / GitHub Actions matrix | 0.34.0 | Evaluated `cargo-dist` 0.34.0; chose a hand-written SHA-pinned GitHub Actions matrix with `cargo-zigbuild` (`musl`), `git-cliff`, and `actions/attest-build-provenance` so the workflow passes `zizmor`, honors `permissions: {}`, avoids ARM Linux runner limits on private repos, and supports pre-1.0 `publish = false` releases. |
| Keychain | [keyring](https://github.com/open-source-cooperative/keyring-rs) | 4.2.0 | Use for `mw auth login` tokens only. |
| YAML | [serde-saphyr](https://github.com/bourumir-wyngs/serde-saphyr) | 2.2.0 (2026-11) | Use. `serde_yaml` (0.9.34+deprecated) is archived; `serde_yml` is deprecated by its author. Rationale in [0002](specs/0002-agent-files.md#parser-choice). |
| Diagnostics | [annotate-snippets](https://github.com/rust-lang/annotate-snippets-rs) | 0.12.18 (2026-11) | Use. [miette](https://github.com/zkat/miette) 7.6.0 was last released 2025-04-27; [ariadne](https://github.com/zesterer/ariadne) is 0.6.0. Rationale in [0003](specs/0003-cli-ux.md#errors). |
| Templates | [minijinja](https://github.com/mitsuhiko/minijinja) | — | Use for prompt bodies, strict undefined. |
| Errors | thiserror (libraries), anyhow only at the binary edge | 2.0.21 / 1.0.105 | Use. |
| Async, HTTP | tokio, reqwest | 1.54.1 / 0.13.5 | Use. |
| Secret encryption | `dryoc` (pure-Rust libsodium port) | — | Sealed boxes for GitHub secrets without C libsodium. `crypto_box` was dropped: its lock entry trips gitleaks and it pins a `curve25519-dalek` with an advisory. |
| JWT | jsonwebtoken | 12.0.0 | Use for GitHub App JWTs (RS256). |

Name availability: the crates `millwright` (an ML framework) and `mw` (a workspace manager) are taken. The package is `millwright-cli`; the binary is `mw`.
