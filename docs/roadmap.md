# Roadmap

Status: pre-alpha. Nothing below is built yet except slice 0.

v0.1 is built in small slices. Each slice is one or a few pull requests, leaves `main` green, and **ships with its tests**: the "Tests and checks" column is part of the slice, not a follow-up. A slice is done when those tests pass in CI, or, for checks that need live vendor access, when the gated run is recorded in the PR. Test layers and cadence are defined in [0009](specs/0009-testing-and-evals.md).

## v0.1 goal

A small team can run `mw init`, `mw plan`, and `mw apply` on a real repository, merge the generated jobs, start a task in its tracker, and watch it go planner → coder → reviewer → human merge, with each agent running on the provider its file names (Claude or Cursor), each agent writing only what its `outputs` allow, every run bounded by its `limits`, and `mw status` showing each step. No millwright server anywhere. The first release ships GitHub adapters for the tracker, code host, and event source; the core and the agent file format are adapter-neutral.

## Slices

### Foundation

| # | Slice | Tests and checks |
| --- | --- | --- |
| 0 | Founding docs, empty Cargo workspace, CI: fmt, clippy, test, MSRV, cargo-deny, docs link check. | CI green. A placeholder `insta` snapshot test, so snapshot review works from the first PR. lychee checks every relative link and anchor. |
| 1 | CLI skeleton: clap command tree with every v0.1 command stubbed (`not yet implemented`, exit `1`), global flags (`--dir`, `--json`, `--color`), `--version`, stdout/stderr split. | trycmd transcripts for `mw --help`, `mw <cmd> --help`, `NO_COLOR=1 mw --help`, `mw stauts` (did-you-mean). |
| 2 | Diagnostics crate: `Diagnostic` type, annotate-snippets renderer, JSON and GitHub workflow-command renderers, error code registry, `mw explain`. | insta snapshots for each renderer; `mw explain MW0001` prints; every registered code has explain text (unit test). |
| 3 | Test kit v0: fixture-directory runner, injected clock and IDs, fakes for each provider kind (empty). | The kit's own unit tests. CI adds the pending-snapshot check (`cargo insta test --check --unreferenced reject`). |

### Agent files

| # | Slice | Tests and checks |
| --- | --- | --- |
| 4 | Agent file parser: directory discovery, frontmatter splitter, serde-saphyr with `Spanned`, unknown keys and placement (`MW0410`), file names and `name` (`MW0409`), `description` and `intent` (`MW0413`), durations and amounts. `mw validate` layers 1 to 3. | Unit tests per key and grammar. proptest: the splitter and grammars never panic; durations and amounts round-trip. One valid and one invalid fixture directory per rule; a snapshot per diagnostic. |
| 5 | `_factory.md` and inheritance: defaults, profiles, `null` removal; `outputs` not inheritable. | proptest: merge order laws; the agent file's key always wins; `outputs` never inherited. Snapshot of effective settings with source locations. |
| 6 | `outputs` and `limits` validation: kinds and options (`MW0414`), limits types, capability checks against adapter tables (`MW0415`). | A snapshot test per `MW0414` and `MW0415` case. proptest: applied writes are always a subset of proposals, within `max`, labels within the allowlist (pure check function, reused at run time). |
| 7 | Graph inference and validation: triggers to edges, `MW0401` to `MW0408`, `MW0411`, `MW0412`. | Unit test per rule. proptest: inference independent of file order; cycles without `max-loops` always fail; duplicate triggers always race. Fixture directory per rule, including `MW0412` cycles without limits. |
| 8 | `mw graph`: text, Mermaid, DOT, JSON; `--intent`, `--settings`. | insta snapshots for every fixture in every format, including invalid edges. proptest: JSON output re-infers to the same graph. |
| 9 | `mw schema`: `schema/v1/agent.json` and `schema/v1/factory.json` from schemars, `additionalProperties: false`. | Golden-file CI check. Every valid fixture's frontmatter passes the schemas; every shape-invalid fixture fails them. |
| 10 | Semantics: references, secret references (`MW0201`), token-shape scan (`MW0202`), MiniJinja strict compile of prompt bodies and hook templates. | Fixture per error. Redaction tests for every known token shape. |
| 11 | Security lint v0: `MW-S001`, `S002`, `S003`, `S005`, `S006`, `S007`, `S008`, `S011`, `S013`, `S015`, `S016`, `S018`, `S019`; risk acceptances with expiry. | Trifecta lint corpus (labelled legs per factory). One passing and one failing fixture per rule; snapshot per finding; `mw explain` text per rule. |

### Reading the team's systems

| # | Slice | Tests and checks |
| --- | --- | --- |
| 12 | GitHub client: auth resolution (`GH_TOKEN`/`GITHUB_TOKEN`, `gh auth token`), retries with backoff, rate-limit reporting, redaction. Record and replay in the test kit. Decide octocrab versus a thin reqwest client. | Replay tests; redaction tests with token-shaped strings in error bodies. CI adds gitleaks, including on cassettes. |
| 13 | Conformance suite per provider kind, run against the fakes. | The fakes pass every suite. Capability tables drive which tests run. |
| 14 | `mw doctor` (read-only subset): auth, repository access, Actions settings, branch protection, secrets existence, enforced limits per agent. | Replay snapshots; gated run against a sandbox repository recorded in the PR. |

### Factory state

| # | Slice | Tests and checks |
| --- | --- | --- |
| 15 | Plan engine: resource addresses, desired/observed/diff, compact flow, authority changes section, renderers (human, JSON, Markdown), `--exit-code`, `--target`, `--staged`. Labels only. | insta snapshots for create, update, delete, adopt, drift, ignored, authority changes, and `--staged`. |
| 16 | Apply engine: confirmation, ordered idempotent steps, ownership markers, `MW_INVENTORY`, journal, resume, adoption prompts. Labels only. | Against fakes: apply twice gives an empty second plan; interrupt after each step, rerun, same end state. Gated sandbox test of the same. |
| 17 | GitHub Actions generator: one workflow per agent file with `prepare`, `agent` (read-only), and `finish` jobs; signal and reconcile workflows; ownership headers; `apply --pr`. | Byte-identical snapshots for every valid fixture. CI adds actionlint and zizmor on generated workflows. Events conformance suite. |
| 18 | Secrets: reference checks in plan, `mw secrets set/list/check` with sealed-box encryption. | Unit test against GitHub's documented encryption example; replay tests. |
| 19 | GitHub App: manifest flow, conversion, variable and secret storage, installation polling, existing-app mode, permissions computed from outputs and hooks. | Permission snapshots per factory shape (for example: no `add-labels`, no `set-status`, means no project permission). Manual end-to-end run recorded. |
| 20 | Lockfile: per-file and graph digests, staleness in plan, action SHA resolution, `mw validate --locked`. | Snapshots; proptest: any change to a file changes its digest; plan reports a stale lock after an edit. |

### Run time

| # | Slice | Tests and checks |
| --- | --- | --- |
| 21 | Task record and signals: state comment with description and intent, author check, label projection, intake with permission check, comment commands, approval gates (`command`, `signal`, `pr-approval`, `pr-merged`). | Event-fixture tests: each event payload in, expected writes out. Coordination conformance for GitHub Issues (replay). |
| 22 | Stage runner: phases and transition protocol, hooks (`check`, `run`, labels, `set-status`, `assign`, `comment`), per-job token minting, job summary. | Unit and proptest for the stage phase state machine. Fault injection at each protocol step; reconcile completes or fails each one correctly. |
| 23 | Outputs step: result document, proposal checks, apply with a narrowed token, `staged` recording, rejected writes, factory-path pause, authority-key pause. | Unit test per check. Snapshot of the status comment with applied, staged, and rejected writes. Event fixture: a PR that changes `outputs` in an agent file pauses the task and names the key. |
| 24 | Limits at run time: timeout, max-turns, budget (native or emulated), cooldown queueing, factory limits. | Fake-clock tests for timeout and cooldown. Agent conformance: each declared limit enforced or reported. Snapshot of `mw status` for a budget stop. |
| 25 | claude-code-action adapter: read-only agent job, structured result, git bundle for `open-pr`, `claude_args` from model, tools, and limits. | Generated-step snapshots; agent conformance (replay); one gated live run recorded. |
| 26 | Cursor adapter: branch creation, idempotent dispatch, completion, result from the final message, follow-up for review loops. Answer Q-VENDOR-WORKFLOWS for Cursor; `MW-S017` and the `doctor` push-ruleset check. | Replay tests; agent conformance; one gated live run recorded, including an attempt by the agent to push a workflow change. |
| 27 | `mw reconcile`: deadlines, cooldowns, provider polling, queue, drift issue, time budget. | Fake-clock event-fixture tests. |
| 28 | `mw status` and `mw status <item>`, `--watch`, `--json`; `mw retry`, `mw cancel`. | Snapshots from recorded state; event-fixture tests. |

### First run, quality, and release

| # | Slice | Tests and checks |
| --- | --- | --- |
| 29 | `mw init` wizard and starter agent files; `--no-input` mode. Decide cliclack versus inquire. | trycmd for non-interactive mode; every template passes `mw validate --strict` with zero findings; recorded terminal session for interactive mode. |
| 30 | Nightly workflow: cargo-audit, property tests with more cases, sandbox integration with re-record check, end-to-end in a throwaway repository. | The first green nightly run, linked in the PR. |
| 31 | Eval harness v0: corpus format, deterministic checks, optional judge, baseline for the starter prompts; small corpus nightly. | Harness unit tests with a fake agent; the first baseline recorded as an artifact. |
| 32 | Setup action that installs a pinned, checksum-verified `mw`. | Workflow test in this repository using the action. |
| 33 | Release with cargo-dist: GitHub Releases, shell and PowerShell installers, checksums, Homebrew tap; publish `millwright-cli` to crates.io. Pre-release checks from [0009](specs/0009-testing-and-evals.md#cadence). | A tagged pre-release installs on Linux, macOS, and Windows in CI; full eval corpus compared with the baseline. |
| 34 | Dogfood: run a millwright factory on this repository. | The factory delivers at least one merged PR here. |

## Next (after v0.1)

These are roadmap items, **not v0.1**. Each needs its own design note before it is built. Several come from GitHub Agentic Workflows and Claude Code subagents ([prior art](prior-art.md#agent-files-safe-outputs-and-limits)).

| Item | What it adds |
| --- | --- |
| `network:` | Per-agent network egress allowlist, for adapters that can enforce it (new capability `network.restrict`). Narrows the external-communication leg of the trifecta. Prior art: gh-aw's `network:` permissions. |
| `imports:` | Shared frontmatter layers (for example an org baseline) that an agent file or `_factory.md` imports. A layer may only tighten `outputs`, `limits`, `approval`, and `network`, never loosen them. One possible answer to Q-GR-3. |
| `allow:` waivers | Per-agent-file waivers for lint rules, each with a `reason` and an `expires` date, next to the setting they excuse. Complements `security.accept` in `_factory.md`. |
| Trigger admission filters | Conditions checked before a trigger starts a stage: author role, task labels or fields, changed paths. A trigger that fails its filter does not start the stage and is recorded. |
| Prompt variable allowlist | An agent file declares which context variables its prompt may use; any other is an error. Limits which untrusted text reaches each agent. |
| `mw trial <agent> --repeat N` | Run one agent N times on one task in a scratch repository and compare outcomes, proposed writes, cost, and turns, to see how much results vary before a prompt change merges. |

Later, not ordered:

- Adapters: Linear and Jira coordination, Vercel boards, GitLab and GitLab CI, Devin, Copilot coding agent (needs the identity decision), Codex; `claude-cloud` beyond experimental.
- `mw eval` for teams ([0009](specs/0009-testing-and-evals.md#mw-eval-evals-for-teams)).
- `mw import`, `mw migrate`, `mw upgrade`.
- Guardrails ([0008](specs/0008-guardrails-open-question.md)): whichever option is chosen, plus `mw audit --org`.
- `mw plan` as a PR check and comment on factory changes.
- Merge behind an explicit human approval.
- ratatui `status --watch`, if needed.

## Open questions

Every open question in the docs, in one place. Each links to where it is discussed.

| Id | Question | Where |
| --- | --- | --- |
| Q-DEF-LOCATION | Separate factory repository: how generated jobs read the directory, and how `plan` shows changes that have not reached the target. | [0002](specs/0002-agent-files.md#where-the-directory-lives) |
| Q-EDITOR | Editor completion inside Markdown frontmatter. | [0002](specs/0002-agent-files.md#schema-generation) |
| Q-PROJECTS-USER | Can the factory app use user-owned Projects? v1 supports organization projects only. | [0002](specs/0002-agent-files.md#coordination-provider-github-issues), [0004](specs/0004-providers.md#github-issues-coordination-adapter) |
| Q-PROMPTS | cliclack or inquire for the wizard. | [0003](specs/0003-cli-ux.md#interactivity-and-terminal-crates) |
| Q-PLUGINS | Third-party adapters: none, WASM, or a subprocess protocol. | [0004](specs/0004-providers.md#rust-traits-sketch) |
| Q-TF-PROVIDERS | Drive existing Terraform providers for `provision`, or use Rust adapters only. | [0004](specs/0004-providers.md#rust-traits-sketch) |
| Q-SETUP-ACTION | Where the setup action lives; `cargo binstall` support. | [0004](specs/0004-providers.md#github-actions-event-adapter) |
| Q-CURSOR-AUTOMATIONS | Offer a mode where Cursor Automations own the trigger. | [0004](specs/0004-providers.md#cursor-cloud-agents) |
| Q-LINEAR-EVENTS | Getting Linear events to the event source without a relay. | [0004](specs/0004-providers.md#later-adapters) |
| Q-JIRA | Jira task record storage and event delivery. | [0004](specs/0004-providers.md#later-adapters) |
| Q-COPILOT-IDENTITY | Copilot assignment needs user tokens; how to fit the identity model. | [0004](specs/0004-providers.md#later-adapters) |
| Q-INVENTORY-HOME | Actions variable versus an issue or a Git ref for `MW_INVENTORY`. | [0005](specs/0005-state-and-reconcile.md#mw_inventory) |
| Q-APPLY-LOCK | Is a compare-and-swap lock worth it for concurrent applies? | [0005](specs/0005-state-and-reconcile.md#apply-and-idempotency) |
| Q-TOKEN-ONLY | A reduced GitHub mode without an app, chaining stages with `workflow_dispatch`. | [0006](specs/0006-identity-and-secrets.md#why-a-github-app) |
| Q-HEADLESS-APP | App creation without a local browser redirect. | [0006](specs/0006-identity-and-secrets.md#creating-the-app-manifest-flow) |
| Q-SHARED-APP | One org-wide factory app for many repositories. | [0006](specs/0006-identity-and-secrets.md#creating-the-app-manifest-flow) |
| Q-DEVICE-FLOW-APP | Ship a millwright OAuth client id for `mw auth login`, or require `gh`. | [0006](specs/0006-identity-and-secrets.md#local-github-authentication) |
| Q-VENDOR-WORKFLOWS | Can Cursor's in-VM token and the Claude GitHub App push changes to `.github/workflows/`? Decides whether `MW-S017` fires for each provider. | [0007](specs/0007-security.md#workflow-files-and-vendor-identities) |
| Q-SIGNING | Sigstore signing of releases and verification in the setup action. | [0007](specs/0007-security.md#supply-chain-of-mw-itself) |
| Q-GUARDRAILS | Platform guardrails: policy, blueprints, both, platform-native only, audit. Sub-questions Q-GR-1 to Q-GR-7. | [0008](specs/0008-guardrails-open-question.md) |
| Q-EVAL-CORPUS | Where the shared eval corpus lives and how teams contribute without leaking code. | [0009](specs/0009-testing-and-evals.md#mw-eval-evals-for-teams) |
| Q-EVAL-JUDGE | Which judge model, and whether judge scores ever gate a release. | [0009](specs/0009-testing-and-evals.md#mw-eval-evals-for-teams) |
| Q-SANDBOX-ORG | Who owns the sandbox GitHub organization and test app, and how credentials rotate. | [0009](specs/0009-testing-and-evals.md#open-questions) |
| Q-LICENSE | No license is chosen yet. Choose one before the first release or any external contribution. Until then, crates set `publish = false` or are not published. | This file |

Decided in this design (were open earlier):

| Id | Decision |
| --- | --- |
| Q-PR-AUTHOR | mw opens every pull request in the outputs step. Cursor runs with `autoCreatePR: false`. The one exception is the experimental `claude-cloud` adapter, whose session opens its own pull request and is checked after the fact ([0004](specs/0004-providers.md#claude-cloud-scheduled-tasks-experimental)). |
