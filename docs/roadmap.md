# Roadmap

Status: pre-alpha. Nothing below is built yet except slice 0.

v0.1 is built in small slices. Each slice is one or a few pull requests, leaves `main` green, and has a check that proves it works. A slice is done when its check passes in CI (or, for slices that need live GitHub or vendor access, when the manual check is recorded in the PR).

## v0.1 goal

A small team can run `mw init`, `mw plan`, `mw apply` on a real repository, merge the generated workflows, label an issue `factory`, and watch it go plan (Claude) → code (Cursor) → review (Claude) → human merge, with `mw status` showing each step. No millwright server anywhere.

## Slices

### Foundation

| # | Slice | Done when |
| --- | --- | --- |
| 0 | Founding docs, empty Cargo workspace, CI (fmt, clippy, test, MSRV). | This PR is green. |
| 1 | CLI skeleton: clap command tree with every v0.1 command stubbed (`not yet implemented`, exit `1`), global flags, `--version`, color and `NO_COLOR` handling, stdout/stderr split. | trycmd transcripts for `mw --help`, `mw <cmd> --help`, `NO_COLOR=1 mw --help`, `mw stauts` (did-you-mean). |
| 2 | Diagnostics crate: `Diagnostic` type, annotate-snippets renderer, JSON and GitHub workflow-command renderers, error code registry, `mw explain`. | insta snapshots for each renderer; `mw explain MW0001` prints. |
| 3 | Config types and parsing: serde-saphyr with `Spanned`, unknown-key errors with did-you-mean, duplicate keys rejected, budgets. `mw validate` layers 1–2. | Snapshot corpus of 20+ invalid files with expected diagnostics; valid examples from 0002 parse. |
| 4 | `mw schema`: JSON Schema from schemars; `schema/v1.json` committed; CI fails on mismatch. | CI check; the schema validates every example in `docs/specs/0002-config-schema.md` (extracted by a test). |
| 5 | Semantic validation: references, pipeline graph, bounded loops, prompt frontmatter, MiniJinja strict compile. | Snapshot corpus for each semantic error. |
| 6 | Security lint v0: `MW-S001`, `S002`, `S003`, `S006`, `S007`, `S008`, `S011`, `S013`, `S015`, `S016`, risk acceptances with expiry. | One failing and one passing fixture per rule; `mw explain` text for each. |

### Reading GitHub

| # | Slice | Done when |
| --- | --- | --- |
| 7 | GitHub client: auth resolution (`GH_TOKEN`/`GITHUB_TOKEN`, `gh auth token`), retries with backoff, rate-limit reporting, redaction, recorded-response test harness. Decide octocrab versus thin reqwest client. | Unit tests against recorded responses; redaction test with token-shaped strings in error bodies. |
| 8 | `mw doctor` (read-only subset): auth, repo access, Actions settings, branch protection, secrets existence. | Recorded-response snapshots; manual run against a scratch repo recorded in the PR. |

### Factory state

| # | Slice | Done when |
| --- | --- | --- |
| 9 | Plan engine: resource addresses, desired/observed/diff, plan renderer (human, JSON, Markdown), `--exit-code`, `--target`. Labels only. | insta snapshots for create/update/delete/adopt/drift/ignored cases. |
| 10 | Apply engine: confirmation, ordered idempotent steps, ownership markers, `MW_INVENTORY`, journal, resume, adoption prompts. Labels only. | Integration test against a scratch repo (gated by a CI secret): apply twice → second plan empty; kill mid-apply → rerun finishes. |
| 11 | Workflow rendering: per-stage, signal, reconcile; ownership headers; deterministic output; plan/apply of files against working tree and default branch; `apply --pr`. | Byte-identical snapshot of generated workflows for the 0002 example; `actionlint` passes on them in CI. |
| 12 | Secrets: reference checks in plan, `mw secrets set/list/check` with sealed-box encryption. | Unit test of encryption against GitHub's documented example; manual run recorded. |
| 13 | GitHub App: manifest flow with local redirect server, conversion, variable/secret storage, installation polling, existing-app mode, permission computation. | Permission computation snapshots per factory shape; manual end-to-end run recorded. |
| 14 | Lockfile: `millwright.lock` write/read, staleness in plan, action SHA resolution. | Snapshot tests; plan reports a stale lock after a config edit. |

### Run time

| # | Slice | Done when |
| --- | --- | --- |
| 15 | Item state: state comment format, read/write, author check, label projection, `mw run signal` intake path with labeler permission check, comment commands (`/mw retry`, `/mw pause`, `/mw resume`, `/mw cancel`). | Event-fixture tests: each GitHub event payload in, expected GitHub writes out (recorded effects). |
| 16 | Stage runner: transition protocol (intent first, label last), deterministic and human stages, scoped token minting, job summary, factory-path diff check on agent PRs (pause the item). | Event-fixture tests, including a PR that touches `.github/workflows/`; a deterministic + human factory runs end to end on a scratch repo. |
| 17 | Cursor adapter: prepare, branch creation, idempotent dispatch, completion from `pull_request.opened`, status polling, follow-up for review loops. Answer Q-VENDOR-WORKFLOWS for Cursor; `MW-S017` and the `doctor` push-ruleset check. | Unit tests against recorded API responses; one live run recorded; a recorded attempt by the agent to push a workflow change. |
| 18 | claude-code-action adapter: `--phase prepare/finish`, outputs, `allowed_bots`, structured output validation, PR opening. | Generated-step snapshots; one live run recorded. |
| 19 | `mw reconcile`: deadlines, provider polling, queue, drift issue, time budget. | Event-fixture tests with a fake clock. |
| 20 | `mw status` and `mw status <item>`, `--watch`, `--json`. | Snapshots from recorded state. |
| 21 | `mw retry`, `mw cancel`. | Event-fixture tests. |

### First-run experience and release

| # | Slice | Done when |
| --- | --- | --- |
| 22 | `mw init` wizard and templates; `--no-input` mode. Decide cliclack versus inquire. | trycmd for non-interactive mode; recorded terminal session for interactive mode. |
| 23 | Setup action that installs a pinned, checksum-verified `mw`. | Workflow test in this repository using the action. |
| 24 | Release with cargo-dist: GitHub Releases, shell/PowerShell installers, checksums, Homebrew tap; publish `millwright-cli` to crates.io. | Tagged pre-release installs on Linux, macOS, Windows in CI. |
| 25 | Dogfood: run a millwright factory on this repository. | The factory delivers at least one merged PR here. |

## After v0.1 (not ordered)

- `claude-cloud` adapter beyond experimental; Devin adapter; Copilot adapter (needs the identity decision).
- Linear coordination provider.
- `mw import`, `mw migrate`, `mw upgrade`.
- Guardrails ([0008](specs/0008-guardrails-open-question.md)): whichever option is chosen, plus `mw audit --org`.
- `mw plan` as a PR check and comment on factory changes.
- Merge stage behind explicit human approval.
- ratatui `status --watch`, if needed.

## Open questions

Every open question in the docs, in one place. Each links to where it is discussed.

| Id | Question | Where |
| --- | --- | --- |
| Q-GUARDRAILS | Platform guardrails: policy, blueprints, both, GitHub-native only, audit. Sub-questions Q-GR-1 to Q-GR-7. | [0008](specs/0008-guardrails-open-question.md) |
| Q-PROJECTS-USER | Can the factory app use user-owned Projects (v2)? v1 supports org projects only. | [0002](specs/0002-config-schema.md#coordination), [0004](specs/0004-providers.md#github-coordination-provider) |
| Q-INVENTORY-HOME | Actions variable versus an issue or a Git ref for `MW_INVENTORY`, given read permissions. | [0005](specs/0005-state-and-reconcile.md#mw_inventory) |
| Q-APPLY-LOCK | Is a compare-and-swap lock (Git ref) worth it for concurrent applies? | [0005](specs/0005-state-and-reconcile.md#apply-and-idempotency) |
| Q-PROMPTS | cliclack or inquire for the wizard. | [0003](specs/0003-cli-ux.md#interactivity-and-terminal-crates) |
| Q-PLUGINS | Third-party providers: none, WASM, or subprocess protocol. | [0004](specs/0004-providers.md#rust-traits-sketch) |
| Q-SETUP-ACTION | Where the setup action lives; `cargo binstall` support. | [0004](specs/0004-providers.md#github-actions-event-provider) |
| Q-CURSOR-AUTOMATIONS | Offer a mode where Cursor Automations own the trigger. | [0004](specs/0004-providers.md#cursor-cloud-agents) |
| Q-COPILOT-IDENTITY | Copilot assignment needs user tokens; how to fit the identity model. | [0004](specs/0004-providers.md#later-providers-notes-for-design-not-v1) |
| Q-LINEAR-EVENTS | Getting Linear events into Actions without a relay. | [0004](specs/0004-providers.md#later-providers-notes-for-design-not-v1) |
| Q-PR-AUTHOR | Should mw open every PR itself (one consistent author and body format), or let agents open them where they can (Cursor `autoCreatePR`)? v0.1 lets Cursor open PRs and has mw open them for claude-code-action. | [0004](specs/0004-providers.md) |
| Q-TOKEN-ONLY | A reduced mode without a GitHub App, chaining stages with `workflow_dispatch` (which `GITHUB_TOKEN` can trigger). Simpler setup, weaker identity and no label-driven triggers. | [0006](specs/0006-identity-and-secrets.md#why-the-factory-needs-its-own-github-app) |
| Q-HEADLESS-APP | App creation without a local browser redirect. | [0006](specs/0006-identity-and-secrets.md#creating-the-app-manifest-flow) |
| Q-SHARED-APP | One org-wide factory app for many repositories. | [0006](specs/0006-identity-and-secrets.md#creating-the-app-manifest-flow) |
| Q-DEVICE-FLOW-APP | Ship a millwright OAuth client id for `mw auth login`, or require `gh`. | [0006](specs/0006-identity-and-secrets.md#local-authentication-the-person-running-mw) |
| Q-VENDOR-WORKFLOWS | Can Cursor's in-VM token and the Claude GitHub App push changes to `.github/workflows/`? Decides whether `MW-S017` fires for each provider. | [0007](specs/0007-security.md#workflow-files-and-vendor-identities) |
| Q-SIGNING | Sigstore signing of releases and verification in the setup action. | [0007](specs/0007-security.md#supply-chain-of-mw-itself) |
| Q-LICENSE | No license is chosen yet. Choose one before the first release or any external contribution. | This file |
