# Roadmap

Status: pre-alpha. Slices 0 to 23, 26, 30, 33, and 34 are built, slice 35 is built except the parts that need the run-time slices and the eval harness (the nightly audit, property tests, credential age reporting, sandbox apply and cassette re-record shape checks, and sweeper run), slice 29 is built in part (`mw reconcile` for deadlines, cooldowns, lost stage jobs, the queue, the time budget, polling of providers for runs that failed, stopped, or ran past the deadline, the wiring of each stage's provider into the polling (the workflow run of a Claude stage, and the agent of a Cursor stage when the reconcile job has its key), and the drift task; not polled intake, polling of targets with `forward: false`, approvals that arrived while the event source was down, or the repair of a stale marker), slice 32 is built (token-only mode with `workflow_dispatch` chaining and `MW0416`), slice 36 is built in part (the eval harness, a synthetic corpus, the baseline, and the nightly job; not the gated live runs), slice 37 is built in part (the shell and PowerShell installers, the Homebrew formula generator, and the install test on Linux, macOS, and Windows, the check that a release build is reproducible, the crates.io readiness checks and the dry run of `cargo package`, the check of the artifact attestations before the release is published, and the eval gate on the recorded corpus; the Homebrew formula job of the release workflow, which pushes `Formula/millwright.rb` to `liatrio-labs/homebrew-tap` after the release installs when `HOMEBREW_TAP_TOKEN` is set and skips otherwise, with the tap itself existing; not the crates.io publish, the first push to the tap (no token is set, and Q-TAP-VISIBILITY is open), or the live provider runs of the eval gate), slice 24 is built in part (the task status machine and the stage phase machine, as pure functions in `millwright-run`, checked against the diagrams in 0005, and `mw run stage` with its prepare, agent, collect, and finish phases, hooks, narrowed token minting, the job summary, and the Cursor adapter in API mode; not the live run), slice 26 is built (the timeout, turns, budget, and cooldown checks and the factory limits as pure functions of a passed-in clock and usage, the enforcement of emulated and adapter limits, budget stops in `mw status`, the run-time check of runs per item and the budget per run, and a conformance test that each declared limit of each adapter is enforced or reported), slice 27 is built in part (the adapter against the workflow runs of a repository, the result schema generated from `outputs`, the `claude_args` and `allowed_bots` the step needs, `collect`, and the git bundle for `open-pr`, called from the phases of `mw run stage`; not the live run), slice 31 is built in part (the pure decisions of Cursor automation mode in `millwright-run`: the run marker set once per attempt and only after the gates, excess observed writes that pause the task, and the stale prompt that fails the stage; and in the adapters the printed automation settings with the prompt digest, the result comment reader, the digest check, and the capability table; and the wiring into `mw apply`, the stage runner, and the signal job; not the live run), slice 28 is built in part (the Cursor API client, the agent traits over cloud agents with a client-chosen agent id for idempotent dispatch, the reader of the fenced result in the last message, and the stateful fake of the API, and the stage runner calling it in API mode (the prepare job creates the branch, the agent job dispatches once and turns the last message into the result, polling inside the job); not the signal re-trigger instead of polling in the job, the key and model check in `mw doctor`, the live run, or the answer to Q-VENDOR-WORKFLOWS, which needs one), slice 25 is built in part (the checks of the result document as a pure function, the apply step against a granted permission set, rejected writes in the status comment, and the pause for a pull request that touches the factory, with the authority keys named, the GitHub code host adapter that opens pull requests and posts reviews, and the narrowed token for the outputs step; not the live check with a real GitHub App), slices 22 and 23 are built (the run-time re-check of the org policy in `mw run stage` fails the stage with the reason `policy` before any agent starts, and passes when it cannot read the policy; `status.set` writes the single-select field of a Projects v2 project and is read back with the task; a stage that names a `/mw` command starts from an `approval.after` command gate). The command tree exists, `mw explain` works, `mw validate` checks the agent files and `_factory.md` (layers 1 to 7, with inheritance, required fields, `outputs`, provider limits, the flow graph rules, secret references, the token-shape scan, strict template checks, and the security lint with risk acceptances) and the org policy (layer 8), `mw graph` draws the flow graph (text, Mermaid, DOT, JSON), `mw schema` prints the JSON Schemas for agent and factory frontmatter (`schema/v1`), `mw init` writes the starter factory, `mw auth` signs in to GitHub, `mw doctor` reads the repository and reports what blocks a factory, `mw plan` computes the plan for labels (create, update, delete, adopt, drift, authority changes, and `--staged`; it only reads), `mw apply` applies it for labels (ordered idempotent steps, ownership markers, the inventory ref, a journal, resume, and adoption prompts), the generator for the GitHub Actions workflows (signal, one per stage, and reconcile; written by `mw apply` or opened as a pull request by `mw apply --pr`, compared by `mw plan`, with lint `MW-S012`), `mw secrets` (list, set with a sealed box, check; missing secrets show in the plan and block apply; lint `MW-S014`), `mw app` (create by manifest flow with a local server or the headless page, show; the plan blocks on a missing app and shows `manual` steps for an existing or shared app; `rotate-key` is a stub), `millwright.lock` (written by `mw apply` beside the agent files; `mw plan` shows a stale lock and names the files; `mw validate --locked` checks it offline), and the test kit exists with a stateful fake of GitHub; `mw run signal` routes the events of a task (intake with the permission check, `/mw` commands, approval gates by command, label, review, or merge, manual label moves, and pull request events and the factory-change pause; `--resolve` names the task), `mw status` (the list, one task, `--all`, `--stage`, `--watch`, `--json`), `mw retry`, and `mw cancel` (the comment commands of the task state machine from the command line, for a failed task), and the other commands are stubs. Nothing else below is built yet.

v0.1 is built in small slices. Each slice is one or a few pull requests, leaves `main` green, and **ships with its tests**: the "Tests and checks" column is part of the slice, not a follow-up. A slice is done when those tests pass in CI, or, for checks that need live vendor access, when the gated run is recorded in the PR. Test layers and cadence are defined in [0009](specs/0009-testing-and-evals.md).

## v0.1 goal

A small team can run `mw init`, `mw plan`, and `mw apply` on a real repository, merge the generated jobs, start a task in its tracker, and watch it go planner → coder → reviewer → human merge, with each agent running on the provider its file names (Claude or Cursor), each agent writing only what its `outputs` allow, every run bounded by its `limits`, and `mw status` showing each step. No millwright server anywhere. The first release ships GitHub adapters for the tracker, code host, and event source; the core and the agent file format are adapter-neutral.

## Slices

### Foundation

| # | Slice | Tests and checks |
| --- | --- | --- |
| 0 | Founding docs, empty Cargo workspace, CI: fmt, clippy, test, MSRV, cargo-deny, docs link check. | CI green. A placeholder `insta` snapshot test, so snapshot review works from the first PR. lychee checks every relative link and anchor. |
| 1 | CLI skeleton: clap command tree with every v0.1 command stubbed (`not yet implemented`, exit `1`), global flags (`--dir`, `--json`, `--color`), `--version`, stdout/stderr split. | trycmd transcripts for `mw --help`, `mw <cmd> --help`, `NO_COLOR=1 mw --help`, `mw stauts` (did-you-mean). |
| 2 | Diagnostics crate: `Diagnostic` type, annotate-snippets renderer, JSON and GitHub workflow-command renderers, error code registry, `mw explain`. | insta snapshots for each renderer; `mw explain MW0402` prints; every registered code has explain text (unit test). |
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
| 11 | Security lint v0: `MW-S001`, `S002`, `S003`, `S004`, `S005`, `S006`, `S007`, `S008`, `S011`, `S013`, `S015`, `S016`, `S018`, `S019`; risk acceptances with expiry. | Trifecta lint corpus (labelled legs per factory). One passing and one failing fixture per rule; snapshot per finding; `mw explain` text per rule. |

### Reading the team's systems

| # | Slice | Tests and checks |
| --- | --- | --- |
| 12 | GitHub client: auth resolution (`GH_TOKEN`/`GITHUB_TOKEN`, keychain, optional `gh auth token`), `mw auth login github` with millwright's OAuth client id (device flow), retries with backoff, rate-limit reporting, redaction. Record and replay in the test kit. Decide octocrab versus a thin reqwest client. | Replay tests, including the device flow's pending, slow-down, and expired responses; redaction tests with token-shaped strings in error bodies. CI adds gitleaks, including on cassettes. |
| 13 | Conformance suite per provider kind, run against the fakes. | The fakes pass every suite. Capability tables drive which tests run. |
| 14 | `mw doctor` (read-only subset): auth, repository access, Actions settings, branch protection, secrets existence, enforced limits per agent; the repository-state lint rules `MW-S009` (branch protection) and `MW-S010` (CODEOWNERS) and the push-ruleset check behind `MW-S017`. | Replay snapshots, including one finding each for `MW-S009`, `MW-S010`, and `MW-S017`; gated run against a sandbox repository recorded in the PR. Built from synthetic cassettes (`acme/web`); the gated sandbox run is an unchecked TODO in the PR and does not block the merge. |

### Factory state

| # | Slice | Tests and checks |
| --- | --- | --- |
| 15 | Plan engine: resource addresses, desired/observed/diff, compact flow, authority changes section, renderers (human, JSON, Markdown), `--exit-code`, `--target`, `--staged`. Labels only. | insta snapshots for create, update, delete, adopt, drift, ignored, authority changes, and `--staged`. |
| 16 | Apply engine: confirmation, ordered idempotent steps, ownership markers, the inventory ref (`refs/mw/inventory`, fast-forward-only writes), journal, resume, adoption prompts. No apply lock. Labels only. | Against fakes: apply twice gives an empty second plan; interrupt after each step, rerun, same end state; two concurrent applies both finish and the inventory keeps both sets of entries. Gated sandbox test of the same. |
| 17 | Setup action (`liatrio-labs/millwright/setup`) that installs a pinned `mw` and verifies its checksum and Sigstore attestation; `cargo binstall` metadata. | Workflow tests in this repository against a build made and attested in CI: it installs; a wrong checksum and a missing attestation both fail the job. The same checks run on the first real release (slice 37). Placed before the generator because generated workflows call this action. |
| 18 | GitHub Actions generator: one workflow per agent file with `prepare`, `agent` (read-only), and `finish` jobs; signal and reconcile workflows; ownership headers; `apply --pr`; lint `MW-S012` (a generated job never has broader permissions than the stage's computed set). | Byte-identical snapshots for every valid fixture. CI adds actionlint and zizmor on generated workflows. Events conformance suite. A permission test per fixture for `MW-S012`. |
| 19 | Secrets: reference checks in plan, `mw secrets set/list/check` with sealed-box encryption; lint `MW-S014` (org secret shared with all repositories). | Unit test against GitHub's documented encryption example; replay tests; one passing and one failing fixture for `MW-S014`. |
| 20 | GitHub App: manifest flow, headless flow (printed URL to a static page, code pasted back; `--html`), conversion, variable and secret storage, installation polling, existing-app mode, shared org-wide app (`shared: true`), permissions computed from outputs and hooks. | Permission snapshots per factory shape (for example: no `add-labels`, no `set-status`, means no project permission). Unit tests for `state` checks on pasted codes and URLs. Snapshot of the plan's `manual` steps for a shared app missing a permission. Manual end-to-end run recorded for both flows. |
| 21 | Lockfile: per-file and graph digests, staleness in plan, action SHA resolution, `mw validate --locked`. | Snapshots; proptest: any change to a file changes its digest; plan reports a stale lock after an edit. |

### Run time

| # | Slice | Tests and checks |
| --- | --- | --- |
| 22 | Org policy: `schema/v1/policy.json`; policy file parser and `MW0500` to `MW0506`; rules for allowed providers and models, required human merge (`graph.approval-after-open-pr`), and budget caps; `mw-version` range; `mode` and `enforce-from`; waivers with reason and expiry; floor semantics; validation layer 8; `--policy` and `--ignore-policy`; `[policy]` in the lock; policy section in `mw plan`; run-time re-check. | Snapshot per `MW0500` to `MW0506` case. Fake-clock tests for waiver expiry and `enforce-from`. Property test: tightening a factory setting never creates a violation, loosening never removes one. A reasonless waiver fails every reader. Schema golden file. |
| 23 | Task record and signals: state comment with description and intent, author check, label projection, intake with permission check, comment commands, approval gates (`command`, `signal`, `pr-approval`, `pr-merged`). | Event-fixture tests: each event payload in, expected writes out. Coordination conformance for GitHub Issues (replay). |
| 24 | Stage runner: phases and transition protocol, hooks (`check`, `run`, labels, `set-status`, `assign`, `comment`), per-job token minting, job summary. | Unit and proptest for the stage phase state machine. Fault injection at each protocol step; reconcile completes or fails each one correctly. |
| 25 | Outputs step: result document, proposal checks, apply with a narrowed token, `staged` recording, rejected writes, factory-path pause, authority-key pause. | Unit test per check. Snapshot of the status comment with applied, staged, and rejected writes. Event fixture: a PR that changes `outputs` in an agent file pauses the task and names the key. |
| 26 | Limits at run time: timeout, max-turns, budget (native or emulated), cooldown queueing, factory limits. | Fake-clock tests for timeout and cooldown. Agent conformance: each declared limit enforced or reported. Snapshot of `mw status` for a budget stop. |
| 27 | claude-code-action adapter: read-only agent job, structured result, git bundle for `open-pr`, `claude_args` from model, tools, and limits. | Generated-step snapshots; agent conformance (replay); one gated live run recorded. |
| 28 | Cursor adapter: branch creation, idempotent dispatch, completion, result from the final message, follow-up for review loops. Answer Q-VENDOR-WORKFLOWS for Cursor; `MW-S017` and the `doctor` push-ruleset check. | Replay tests; agent conformance; one gated live run recorded, including an attempt by the agent to push a workflow change. |
| 29 | `mw reconcile`: deadlines, cooldowns, provider polling, queue, drift issue, time budget. | Fake-clock event-fixture tests. |
| 30 | `mw status` and `mw status <item>`, `--watch`, `--json`; `mw retry`, `mw cancel`. | Snapshots from recorded state; event-fixture tests. |
| 31 | Cursor automation mode: run marker, printed automation settings with the prompt digest, result comment as completion, after-the-fact `outputs` check, `automation-stale`. | Event-fixture tests: run marker set only after gates; excess writes pause the task; a stale digest fails the stage. Snapshot of the printed settings. One gated live run recorded. |
| 32 | Token-only mode (`kind: actions-token`): `workflow_dispatch` chaining, per-job `permissions:`, run-id check on task records, `MW0416`, `doctor` check for the pull request setting. | Generated-workflow snapshots; one fixture per `MW0416` case; event fixtures for a record written by a non-mw run (ignored). Gated sandbox run end to end. |
| 33 | Factory repository layout: `repos`, target selection at intake (`mw:repo:<name>`), per-repository credentials, `mw-forward.yml`, polling with `forward: false`, plan grouped by repository. | Snapshots of plans and generated files for a two-target fixture. Event fixtures: a forged forward only causes a re-read. Gated sandbox run with two throwaway target repositories. |

### First run, quality, and release

| # | Slice | Tests and checks |
| --- | --- | --- |
| 34 | `mw init` wizard (cliclack) and starter agent files; `--no-input` mode. | trycmd for non-interactive mode; every template passes `mw validate --strict` with zero findings; recorded terminal session for interactive mode. |
| 35 | Nightly workflow: cargo-audit, property tests with more cases, sandbox integration with re-record check, end-to-end in a throwaway repository, all in the `liatrio-labs` sandbox; sweeper for stale sandbox repositories. | The first green nightly run, linked in the PR. |
| 36 | Eval harness v0: synthetic corpus in `evals/`, deterministic checks, judge with a configurable model and per-stage thresholds, baseline for the starter prompts; small corpus nightly. | Harness unit tests with a fake agent and a fake judge (threshold pass and fail); the first baseline recorded as an artifact. |
| 37 | Release hardening and crates.io publish: shell and PowerShell installers, Homebrew formula to `liatrio-labs/homebrew-tap` (gated on `HOMEBREW_TAP_TOKEN`); remove `publish = false` and publish `millwright-cli` (MIT) to crates.io. Pre-release checks from [0009](specs/0009-testing-and-evals.md#cadence). | A tagged pre-release installs on Linux, macOS, and Windows in CI and passes `gh attestation verify`; full eval corpus meets the baseline and judge thresholds. |
| 38 | Dogfood: run a millwright factory on this repository. | The factory delivers at least one merged PR here. |

## Next (after v0.1)

These are roadmap items, **not v0.1**. Each needs its own design note before it is built. Several come from GitHub Agentic Workflows and Claude Code subagents ([prior art](prior-art.md#agent-files-safe-outputs-and-limits)).

| Item | What it adds |
| --- | --- |
| `mw audit` | Read-only audit of factories across an organization against the org policy ([0008](specs/0008-guardrails.md#audit)). Policy evaluation itself is in v0.1 (slice 22). |
| More policy rules | Candidates beyond the v0.1 set (allowed providers and models, required human merge, budget caps): minimum intake permission, allowed output kinds and counts, banned `run` hooks, `lint.as-errors` and `lint.no-accept`, further factory limits, requiring the shared org-wide app and checking its permissions, identity kind, allowed target repositories. Each needs a design note ([0008](specs/0008-guardrails.md#fields)). |
| `network:` | Per-agent network egress allowlist, for adapters that can enforce it (new capability `network.restrict`). Narrows the external-communication leg of the trifecta. Prior art: gh-aw's `network:` permissions. |
| `imports:` | Shared frontmatter layers (for example an org baseline) that an agent file or `_factory.md` imports. A layer may only tighten `outputs`, `limits`, `approval`, and `network`, never loosen them. The reuse mechanism, now that blueprints are not planned. |
| `allow:` waivers | Per-agent-file waivers for lint rules, each with a `reason` and an `expires` date, next to the setting they excuse. Complements `security.accept` in `_factory.md`. Not the same as org policy waivers, which live in the policy file ([0008](specs/0008-guardrails.md#waivers)). |
| Trigger admission filters | Conditions checked before a trigger starts a stage: author role, task labels or fields, changed paths. A trigger that fails its filter does not start the stage and is recorded. |
| Prompt variable allowlist | An agent file declares which context variables its prompt may use; any other is an error. Limits which untrusted text reaches each agent. |
| `mw trial <agent> --repeat N` | Run one agent N times on one task in a scratch repository and compare outcomes, proposed writes, cost, and turns, to see how much results vary before a prompt change merges. |

Later, not ordered:

- Adapters: Linear coordination (Q-LINEAR-EVENTS) and Jira coordination (Q-JIRA), Vercel boards, GitLab and GitLab CI, Devin, Copilot coding agent (Q-COPILOT-IDENTITY), Codex; `claude-cloud` (experimental first, after v0.1). Each deferred question is answered in its adapter's design note.
- A plugin interface for third-party adapters, after the built-in adapters settle the traits.
- `mw eval` for teams ([0009](specs/0009-testing-and-evals.md#mw-eval-evals-for-teams)).
- `mw import`, `mw migrate`, `mw upgrade`.
- `mw plan` as a PR check and comment on factory changes.
- Merge behind an explicit human approval.
- ratatui `status --watch`, if needed.

## Open questions

Every open question in the docs, in one place. Each links to where it is discussed.

| Id | Question | Where |
| --- | --- | --- |
| Q-VENDOR-WORKFLOWS | Can Cursor's in-VM token and the Claude GitHub App push changes to `.github/workflows/`? A research question, answered by test in the Cursor adapter slice (28) for Cursor, and, for the Claude GitHub App, in the `claude-cloud` adapter's design note after v0.1. Decides whether `MW-S017` fires for each provider. | [0007](specs/0007-security.md#workflow-files-and-vendor-identities) |
| Q-CRATES-PUBLISH-SET | `millwright-cli` depends on four libraries, so a crates.io upload of the CLI needs all five. Publish the four libraries, or merge them into the CLI? `millwright-testkit` stays out of the set. A human decides. | [0009](specs/0009-testing-and-evals.md#publish-readiness-for-cratesio-slice-37-in-part) |
| Q-TAP-VISIBILITY | `liatrio-labs/homebrew-tap` is public, but its formula points at download URLs in this private repository, so people outside the organization cannot install from it. Casey decides: make this repository public (or publish the binaries somewhere public), keep the tap for members only, or leave the tap job gated. The job stays gated until then; no token is set. | [0009](specs/0009-testing-and-evals.md#publish-readiness-for-cratesio-slice-37-in-part) |
| Q-EVAL-LIVE-GATE | The release gate checks the recorded corpus only. Run the full corpus live against each first-release agent provider, and who pays for the run? Needs live agent and judge runners and credentials. | [0009](specs/0009-testing-and-evals.md#release-eval-gate-slice-37-in-part) |
| Q-REVIEWER-IDENTITY | GitHub refuses an approval or a change request on a pull request that the same identity opened. The factory app opens pull requests in the outputs step, so a reviewer stage on the same app can only comment. Should the reviewer stage use a second identity, or should the verdict be limited to `comment`? Today the refusal is recorded as a rejected write. Casey decides. Source: [#63](https://github.com/liatrio-labs/millwright/pull/63). | [0004](specs/0004-providers.md#github-repository-adapter) |
| Q-RECONCILE-CURSOR-KEY | `mw reconcile` can read the run of a Cursor stage only if its job holds the Cursor API key, and the generated `mw-reconcile.yml` passes no secret. Give the scheduled reconcile job the key (it then holds a vendor credential that can start agents), or leave Cursor runs to the deadline and the events? Casey decides. | [0005](specs/0005-state-and-reconcile.md#reconcile) |

## Decided

Questions that were open and are now decided. The linked spec has the design.

| Id | Decision | Where |
| --- | --- | --- |
| Q-GUARDRAILS | Option A, policy as code: an org policy file that mw evaluates and a platform-owned required check enforces. `mw audit` complements it. No blueprints. | [0008](specs/0008-guardrails.md) |
| Q-GR-1 | The v0.1 policy supports allowed providers and models, required human merge, and budget caps. Other candidate rules are roadmap items. | [0008](specs/0008-guardrails.md#fields) |
| Q-GR-5 | Yes: a policy can require an `mw` version range (`mw-version`), checked against the running `mw` and the lock. | [0008](specs/0008-guardrails.md#required-mw-version) |
| Q-GR-6 | The platform team approves exceptions. A waiver lives in the org policy file with a reason and an expiry. Validation fails on an expired or reasonless waiver. | [0008](specs/0008-guardrails.md#waivers) |
| Q-GR-7 | With a shared org-wide app, the org policy is the floor. A factory can only tighten it, never loosen it. | [0008](specs/0008-guardrails.md#the-policy-is-a-floor) |
| Q-LICENSE | MIT. `LICENSE` added; `license = "MIT"` in `Cargo.toml`. Crates stay `publish = false` until the first release. | [LICENSE](../LICENSE) |
| Q-DEF-LOCATION | The factory lives in the app repository by default. A factory can also target other repositories, so a factory repository with no code drives several repositories as one factory: jobs, tasks, and secrets at home; a forwarding job in each target. | [0002](specs/0002-agent-files.md#where-the-directory-lives) |
| Q-PLUGINS | Built-in adapters only for v0.1. | [0004](specs/0004-providers.md#rust-traits-sketch) |
| Q-TF-PROVIDERS | Rust adapters only; no Terraform. | [0004](specs/0004-providers.md#rust-traits-sketch) |
| Q-CURSOR-AUTOMATIONS | Yes: Cursor automation mode, where a Cursor Automation owns the trigger and mw sets the marker it fires on. Experimental, because writes are checked after the fact. | [0004](specs/0004-providers.md#cursor-automation-mode) |
| Q-TOKEN-ONLY | Yes: a reduced token-only mode (`kind: actions-token`) with `workflow_dispatch` chaining. Its losses (CI on factory PRs, a distinct identity, Projects, multiple repositories) are documented. | [0006](specs/0006-identity-and-secrets.md#token-only-mode) |
| Q-SHARED-APP | Both: a per-factory app (default) or one shared org-wide app. | [0006](specs/0006-identity-and-secrets.md#shared-org-wide-app) |
| Q-DEVICE-FLOW-APP | Ship a millwright OAuth client id for `mw auth login github` (device flow). `gh` is not required. | [0006](specs/0006-identity-and-secrets.md#local-github-authentication) |
| Q-SIGNING | Sigstore-signed releases (GitHub artifact attestations), verified by the setup action, from v0.1. | [0007](specs/0007-security.md#supply-chain-of-mw-itself) |
| Q-SANDBOX-ORG | The `liatrio-labs` organization, with throwaway repositories per run. | [0009](specs/0009-testing-and-evals.md#sandbox-integration-and-end-to-end-tests) |
| Q-EVAL-JUDGE | Judge scores can gate a release above a per-stage threshold. The judge model is configurable. | [0009](specs/0009-testing-and-evals.md#the-harness) |
| Q-EVAL-CORPUS | In the millwright repository (`evals/`), synthetic tasks only, no customer code. | [0009](specs/0009-testing-and-evals.md#the-harness) |
| Q-INVENTORY-HOME | A hidden Git ref in the home repository, `refs/mw/inventory`. | [0005](specs/0005-state-and-reconcile.md#inventory-ref) |
| Q-APPLY-LOCK | No lock in v0.1. Inventory writes are fast-forward only, so concurrent applies never overwrite each other's entries. | [0005](specs/0005-state-and-reconcile.md#apply-and-idempotency) |
| Q-PROMPTS | cliclack. | [0003](specs/0003-cli-ux.md#interactivity-and-terminal-crates) |
| Q-SETUP-ACTION | The setup action lives in the millwright repository (`liatrio-labs/millwright/setup`); `cargo binstall` is supported. | [0004](specs/0004-providers.md#github-actions-event-adapter) |
| Q-PROJECTS-USER | Organization-owned Projects only for v0.1. | [0002](specs/0002-agent-files.md#coordination-provider-github-issues) |
| Q-EDITOR | Publish the JSON Schemas and document editor setup. No editor extension in v0.1. | [0002](specs/0002-agent-files.md#editor-setup) |
| Q-HEADLESS-APP | Print a URL to open on any machine, then paste the code back into mw. | [0006](specs/0006-identity-and-secrets.md#creating-the-app-manifest-flow) |
| Q-LINEAR-EVENTS | Deferred past v0.1; stays on the roadmap with the Linear adapter. | [0004](specs/0004-providers.md#later-adapters) |
| Q-JIRA | Deferred past v0.1; stays on the roadmap with the Jira adapter. | [0004](specs/0004-providers.md#later-adapters) |
| Q-COPILOT-IDENTITY | Deferred past v0.1; stays on the roadmap with the Copilot adapter. | [0004](specs/0004-providers.md#later-adapters) |
| Q-PR-AUTHOR | mw opens every pull request in the outputs step. Cursor runs with `autoCreatePR: false`. The exceptions are the experimental `claude-cloud` adapter and Cursor automation mode, whose agents open their own pull requests and are checked after the fact. | [0004](specs/0004-providers.md#claude-cloud-scheduled-tasks-experimental) |

### Not applicable under policy as code

These questions only made sense for blueprint factories, which policy as code replaced ([Q-GUARDRAILS](#decided)). They need no answer.

| Id | Why not applicable | Where |
| --- | --- | --- |
| Q-GR-2 | Asked whether to build onboarding or control first. Control (policy) was chosen; there are no blueprints. | [0008](specs/0008-guardrails.md#decision) |
| Q-GR-3 | Asked how `extends` overrides work. There is no `extends`. Reuse may come later through `imports:`, whose layers only tighten. | [0008](specs/0008-guardrails.md#decision) |
| Q-GR-4 | Asked about platform-owned prompts. A policy cannot ship prompts. | [0008](specs/0008-guardrails.md#decision) |
