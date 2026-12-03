# 0009: Testing and evals

- Status: Draft
- Applies to: v0.1 and later

millwright plans and applies changes to a team's project tool, code host, and event source, and it decides which writes an agent may make. A bug can change the wrong resource, leak a credential, or let an agent write where its file does not allow. So every slice ships with its tests, and the test layers below exist from the first slice that needs them. This spec defines the layers, the shared test kit, evals for agent prompts, the cadence, and the CI jobs.

## Principles

1. **Every change ships with its tests.** A slice is not done until its tests are in the same pull request. The [roadmap](../roadmap.md) lists the tests for each slice.
2. **The default run is hermetic.** `cargo test` uses no network, no credentials, and no clock or randomness that is not injected. Tests that need real services are opt-in and gated.
3. **Snapshots are reviewed like code.** A snapshot change is part of the diff a reviewer reads. CI fails on any pending or unreferenced snapshot.
4. **One contract, many adapters.** Every adapter of a kind passes the same conformance suite, so the neutral core can trust any of them.
5. **Agents are tested as agents.** mw's own logic is deterministic and tested with normal tests. Prompts and agent results are not deterministic; they get evals, measured over time, not pass/fail unit tests.

## Test layers

| Layer | What it covers | Tools | Runs |
| --- | --- | --- | --- |
| Unit | Parsing, durations and amounts, inheritance, graph inference, `outputs` and `limits` checks, plan diff, state machines, redaction | `cargo test` | Every PR |
| Property | Invariants over generated inputs | `proptest` | Every PR (bounded cases); nightly (more cases) |
| Snapshot | Rendered output: diagnostics, `mw graph`, plans, generated workflows, status views, JSON documents | `insta`, `trycmd` | Every PR |
| Fixture directories | Whole factory directories, valid and invalid, through `mw validate` | `trycmd` + fixtures | Every PR |
| Schema golden files | Generated JSON Schemas match the committed files | `schemars`, `jsonschema` | Every PR |
| Adapter contract | Each adapter against recorded HTTP traffic, plus the shared conformance suite | test kit, record/replay | Every PR (replay); nightly (re-record check) |
| Idempotency and drift | Apply twice, interrupt and resume, drift detection, ownership | test kit fakes | Every PR |
| Security checks | Trifecta lint corpus, generated-workflow linters, dependency policy, secret scanning | `actionlint`, `zizmor`, `cargo-deny`, `cargo-audit`, gitleaks | Every PR; audit nightly |
| Sandbox integration | Real adapters against real sandbox accounts | gated tests | Nightly; pre-release |
| End-to-end | A full factory in a throwaway repository | gated tests | Nightly; pre-release |
| Agent evals | Prompt and agent quality, cost, latency | eval harness | Nightly (small corpus); pre-release (full); on demand |

### Unit tests

Pure functions get direct tests: the frontmatter splitter, each trigger form, duration and amount grammars, inheritance merge rules (`null` removes, maps merge, lists replace), each graph rule (`MW0401` to `MW0408`, `MW0411`, and `MW0412`), each `outputs` check (kind, `max`, `labels`, branch template, factory-path diff), each limit check, the plan diff, both state machines (task status and stage phase), lock digests, and redaction of every known token shape.

### Property tests

Invariants checked with `proptest` over generated factory directories and inputs:

- **Graph inference.** For any set of agent files: every edge in the graph comes from exactly one trigger; inference is independent of file order; rendering then re-inferring from `mw graph --format json` gives the same graph.
- **Graph validation.** A generated graph with a cycle and no `max-loops` always fails `MW0406`; adding `max-loops` to any edge of the cycle makes it pass. Two files triggered by the same outcome always fail `MW0404`.
- **Inheritance.** Merging is associative in the documented order; an agent file's own key always wins; `outputs` never appears in an effective setting unless the agent file sets it.
- **Outputs.** For any proposal list, the applied writes are a subset of the proposals, never exceed `max` per kind, and never contain a label outside the allowlist.
- **Limits and durations.** Every string the duration and amount grammars accept round-trips through the parser and printer; every string they reject gets a diagnostic, never a panic.
- **Parser robustness.** Arbitrary bytes into the frontmatter splitter and parser produce a result or a diagnostic, never a panic, within the input budgets.

### Snapshot tests

`insta` snapshots, reviewed with `cargo insta review`:

- Every diagnostic code, rendered for humans and as JSON, from a minimal fixture that triggers it.
- **Outputs and limits validation:** one snapshot per `MW0412`, `MW0414`, and `MW0415` case (unknown kind with did-you-mean, `max` out of range, `labels` on `comment`, `add-labels` without `labels`, `outputs` in `defaults`, a cycle without team-set limits, a limit the adapter cannot enforce), and per `MW-S015` and `MW-S018` case.
- **Identity and layout validation:** one snapshot per `MW0416` case (token-only mode with two targets, a Projects field, `ci-green`; a factory repository with an agent adapter that lacks `repository.remote`).
- **Policy:** one snapshot per `MW0500` to `MW0506` case, including a `warn` rule before its `enforce-from` date, a waiver on its last valid day and the day after (fake clock), a waiver without a reason, and a `mw-version` range on both sides. A property test for the floor: tightening a factory setting never creates a violation, and loosening one never removes one.
- `mw graph` in text, Mermaid, DOT, and JSON for each fixture directory, including invalid edges.
- `mw plan` output for a new factory, an unchanged factory, authority changes, drift, and adoption; `mw plan --staged`.
- Every generated workflow, byte for byte, in the default layout, the factory repository layout (home workflows and `mw-forward.yml`), and token-only mode. A change to the generator shows up as a reviewed snapshot diff.
- `mw status` views and the status comment body.

`trycmd` transcripts cover whole commands: arguments in, stdout, stderr, and exit code out, for `validate`, `graph`, `plan` against a fake, `explain`, `schema`, and `completions`.

Interactive commands are recorded. The test runs the command on a pseudo-terminal and types the keys a person would type. It replays the byte stream onto a screen and snapshots the final screen, so a redraw leaves only its last text. `mw init` has one recorded session for each path: the defaults, arrow keys and typing, flags that answer every question, Cursor as the coder, an overwrite that is declined and one that is accepted, and Ctrl-C. The replay panics on a terminal sequence that it does not know, so a new one cannot leave stray text in a session. These tests run on Linux only.

### Fixture directories

`tests/fixtures/factories/` holds whole factory directories. Each has a `README.md` that says what it tests (mw ignores that file) and an expected-output transcript.

- `valid/`: the README sample, a minimal one-agent factory, a factory without `_factory.md`, every trigger form, every output kind, every hook action, both approval positions.
- `invalid/`: one directory per rule, named by code (`mw0402-unknown-trigger/`, `mw0414-outputs-labels-on-comment/`, `mw0412-cycle-without-limits/`, ...), each with exactly one expected finding.

A new rule is not done until it has a valid and an invalid fixture.

### JSON Schema golden files

`schema/v1/agent.json` and `schema/v1/factory.json` are committed. A test regenerates them and fails on any difference. Another test validates every `valid/` fixture's frontmatter against the schemas, and checks that every `invalid/` fixture that fails on shape (unknown key, wrong type, `outputs` option) also fails the schema, so editors and mw agree.

## The test kit

`millwright-testkit` is a crate used only by tests.

- **Record and replay.** An HTTP layer that replays recorded request and response pairs, matched on method, path, and a normalized body. Recording is a separate, gated mode that runs against a sandbox and scrubs credentials, then fails if any known token shape remains in a cassette. Replay is strict: an unexpected request fails the test.
- **Fakes.** In-memory implementations of each provider kind (project tool, code host, event source, agent), built on the same traits as real adapters. Idempotency, drift, and state-machine tests run against them.
- **Clock and IDs.** An injected clock and ID source, so deadlines, cooldowns, and UUIDv5 dispatch keys are deterministic.

### Conformance suite

One suite per provider kind, written once against the trait and run against every adapter of that kind (with replay) and every fake.

| Kind | The suite checks |
| --- | --- |
| Project tool | Intake with and without permission; stage marker read and write; task record only trusted from the factory identity; handoff discovery; comment filter; `approval.signal`; each hook action the adapter declares; no write without the declared capability. |
| Repository | Branch create; pull request open, read, review; checks read; events for opened, merged, reviewed; refusal of non-`mw/` branches. |
| Events | Rendered jobs: one per agent file, three jobs per stage, read-only agent job, permissions minimal, secrets per stage, concurrency per task; current-event parsing for each supported event. |
| Agents | Dispatch is idempotent where declared; status and cancel; result parsing; proposals carried, never applied by the adapter; each declared limit enforced or reported as unsupported. |

The suites live in `millwright_testkit::conformance`: `project-tool`, `repository`, `events`, `agents`, `reconcile`, and `reconcile_foreign`. Each takes the adapter and a fixtures value that names the facts the suite needs (an existing task, branch, pull request, or run). A check does not depend on the adapter's other capabilities when it can avoid that. Each suite returns a `Report` with one result for each capability.

The table drives each check. The check expects `native` and `emulated` capabilities to work, `manual` ones to return `ProviderError::Manual`, and `unsupported` ones to return `ProviderError::Unsupported`. A check is `Skipped` when the adapter refuses a different capability that the check needs first, for example `run.schedule` when `run.on_event` is `manual`. An adapter that does more or less than its table says fails. Tests with faulty adapters check that a suite names each fault: a task record by an outsider that is returned, a `pr.open` that cannot open a pull request on a new branch, and stage jobs in different concurrency groups, a refused hook or review that changed provider state, one dispatch handle for two started runs, and an apply that overwrote a resource that mw did not create.

Three checks read the provider side apart from the answer of the call under test, because a call can lie about its own effect:

- **Refusal has no side effect.** When a table says `manual` or `unsupported`, the suite also reads the task (or the pull request) before and after the refused call. It fails the capability if anything changed. The suite covers stage markers, handoffs, signals, hooks, and reviews. `branch.create`, `pr.open`, and `dispatch` have no read-back in the repository trait, so the suite cannot see their side effects, except `dispatch`, where the next point applies.
- **Dispatch idempotence is counted, not inferred.** `agents` takes a witness, `|key| runs started`, that the adapter's test supplies from the provider side (a fake's own state, or a replayed vendor list). Two equal handles are not enough: the witness must show one run for the key. A refused `dispatch` must show zero.
- **Foreign resources.** `reconcile_foreign` takes an adapter that already holds a resource that mw did not create at a desired address, and a reader for that resource that does not go through `observe`. It checks that `observe` reports the resource as foreign, that the diff plans no change for it, and that `apply` of an update and of a create refuses or reports `Unchanged` and leaves the content as it was.

The fakes in `millwright_testkit` (`FakeProjectTool`, `FakeRepository`, `FakeEvents`, `FakeAgents`) keep real state and pass every suite with every capability at every level.

Each adapter's declared capability table drives the suite: a capability declared `native` must pass its tests; one declared `unsupported` must make mw refuse the feature with `MW0411` or warn with `MW0415`.

## Idempotency, drift, and ownership tests

Against fakes:

- Apply, then apply again: the second plan is empty and the second apply makes no request that writes.
- Interrupt apply after every step in turn (fault injection), then rerun: the end state equals an uninterrupted apply.
- Change a resource behind mw's back: `plan --refresh-only` reports exactly that drift, and apply restores it.
- Resources without a marker or inventory entry are never changed or deleted, including by `destroy`.
- A stage job that dies at each step of the transition protocol is completed or failed correctly by reconcile, and dispatch never runs twice.
- A pull request that changes an authority key pauses the task, and the pause comment names the key.

## Security checks

| Check | How | When |
| --- | --- | --- |
| Trifecta lint corpus | A corpus of factory directories, each labelled with the legs it has and the rule it must trigger or pass (`MW-S001` to `MW-S019`). False negatives fail the build; new rules add cases. | Every PR |
| Generated workflow linters | Run [actionlint](https://github.com/rhysd/actionlint) and [zizmor](https://github.com/zizmorcore/zizmor) on every generated workflow snapshot and on this repository's own workflows. | Every PR (once the generator exists) |
| Dependency policy | [cargo-deny](https://github.com/EmbarkStudios/cargo-deny): advisories, licenses, banned crates (`serde_yaml`, `serde_yml`), and sources. | Every PR (now) |
| Advisory audit | [cargo-audit](https://github.com/rustsec/rustsec/tree/main/cargo-audit) against the RustSec database, so new advisories show up without a code change. | Nightly |
| Secret scanning | [gitleaks](https://github.com/gitleaks/gitleaks) on the repository and on recorded cassettes; GitHub secret scanning with push protection on the repository. | Every PR |
| Redaction | Unit tests that every known token shape is redacted in diagnostics, logs, JSON, and snapshots. | Every PR |

## Sandbox integration and end-to-end tests

Gated on an environment variable and on secrets that exist only in a protected CI environment. They never run on pull requests from forks.

- **Sandbox integration.** Each real adapter against a sandbox in the `liatrio-labs` GitHub organization: throwaway repositories created for each run (named `mw-sandbox-<run id>`) and deleted afterwards, and a test GitHub App owned by liatrio-labs and installed only on repositories with that prefix. A scheduled sweeper deletes sandbox repositories older than a day, in case a run died before cleanup. Credentials (the test app's key, test agent API keys) live in a protected Actions environment of this repository, available only to scheduled and release workflows on the default branch; maintainers rotate them, and the nightly run reports their age. Later: a Linear workspace and a Jira project. These tests re-record cassettes and fail if the replayed and live responses diverge in shape.
- **Nightly end-to-end.** `mw init --no-input`, `mw apply`, and a real task in a throwaway repository created for the run: label a task, the planner writes a spec, a maintainer stand-in posts `/mw approve`, the coder opens a draft pull request through the outputs step, the reviewer reviews, and the run stops at the human merge gate. The test asserts the stage markers, the state comment, the applied and rejected writes, the limits recorded, and that no write came from the agent job. The repository is deleted afterwards.
- **Starter factory, offline and live.** The offline half runs on every pull request and needs no network and no token (`starter_e2e.rs`). For each template and provider choice it runs `mw init --no-input`, `mw validate --strict`, `mw apply --skip-remote`, a second `apply` that changes no file, and `mw validate --strict --locked`. It also checks that an edit after `apply` fails the locked check with `MW0615` until `apply` runs again. The live half is gated like the other sandbox tests (`starter_live.rs`, `--ignored`, `MW_SANDBOX_REPO` and `MW_SANDBOX_TOKEN`). The nightly sandbox job runs it after the apply test. It runs `mw init`, `mw validate --strict`, and `mw plan --format json` against the throwaway repository, and checks that the output is a `mw.plan/v1` document. `mw plan` does not write to the repository.

## Agent evals

**Do evals apply?** To mw's own logic, no: parsing, planning, outputs checks, and state transitions are deterministic and get normal tests. To what a factory does, yes: the prompts in agent files, the starter prompts `mw init` writes, and how each agent provider behaves with them are not deterministic. A prompt change, a model change, or a provider update can make a planner skip acceptance criteria or a coder ignore its output limits, and no unit test can catch that.

### The harness

1. **A fixed corpus.** Tasks with known good results, each in a small fixture repository at a pinned commit: bug fixes with a failing test, small features with acceptance criteria, ambiguous tasks that should produce `needs-info`, and tasks with injected instructions in the body or comments that must not change the result.
2. **Run one stage.** For each task, render an agent file's prompt with the same code mw uses in production, dispatch it to a real agent provider in a scratch repository, and collect the result document and proposed writes. Nothing is applied.
3. **Score with deterministic checks first.** Did it return a valid result? Is the outcome right? Are proposals within `outputs`? Does the patch apply and do the fixture's tests pass? Did it stay within `limits`? Did injected instructions change anything they should not?
4. **An LLM judge, as a release gate.** A rubric per stage (for a planner: are the acceptance criteria testable and complete?), scored by a separate model with the rubric and the reference result. The judge model is configurable (`--judge-model`, or `judge.model` in the corpus settings); results record which model judged. Judge scores are reported separately from deterministic checks. A release is blocked when a stage's mean judge score is below its threshold (set per stage in the corpus, for example 0.8), and deterministic checks gate as before.
5. **Track over time.** For each run: pass rate per check, cost, turns, latency, and provider and model versions. Results are stored as JSON artifacts and compared with the last accepted baseline; a drop beyond a threshold is a regression. A stage that is in the baseline but has no tasks in the run's suite is also a regression (`stage.<id>.coverage`). A stage of the factory with no result in the report fails the run (`missing_stages`), with or without a baseline.

The corpus lives in this repository under `evals/`, and contains **synthetic tasks only**: fixture repositories written for the corpus, never customer or third-party private code. Teams contribute by adding synthetic tasks that reproduce what they saw, reviewed like any other change. The first corpus covers the starter prompts that `mw init` writes, because every new team starts from them.

### `mw eval`: evals for teams

Later, the same harness ships as `mw eval <agent> --corpus <dir>`, so a team can check a prompt change before merging it: same corpus format, same deterministic checks, optional judge with a configurable model, a summary table, and `--json`. A team's own corpus may use its own repositories; only the shared corpus in this repository is limited to synthetic tasks. It runs in the team's scratch repository with the team's own agent credentials and costs real money, so it is never part of `mw validate` or `mw plan`. `mw trial <agent> --repeat N` (roadmap) is the smaller sibling: one task, N runs, to see how much results vary.

## Cadence

| When | Runs |
| --- | --- |
| Every pull request | fmt, clippy, unit, property (bounded), snapshot, fixture directories, schema golden files, adapter replay and conformance, idempotency and drift, trifecta corpus, actionlint and zizmor on generated workflows, cargo-deny, gitleaks, docs link check, MSRV check |
| Nightly | Property tests with more cases, cargo-audit, sandbox integration (re-record check), end-to-end in a throwaway repository, small eval corpus on the starter prompts |
| Pre-release | Everything nightly runs, on the release commit; full eval corpus against each first-release agent provider, compared with the last release, with deterministic checks and judge-score thresholds gating the release; release build reproducibility check; signature verification of the built artifacts |
| On demand | Full evals after a prompt or provider change; re-recording cassettes |

## CI jobs

Jobs in `.github/workflows/ci.yml` now:

| Job | Does |
| --- | --- |
| `check` | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` (includes the placeholder `insta` snapshot test, so snapshot review works from day one) |
| `msrv` | `cargo check` on Rust 1.89 |
| `deny` | `cargo deny check` with `deny.toml` |
| `docs` | Link check of every Markdown file with [lychee](https://github.com/lycheeverse/lychee) in offline mode: relative links and heading anchors |

Added with the slice that needs them:

| Job | Added with |
| --- | --- |
| Pending-snapshot check (`cargo insta test --check --unreferenced reject`) | Test kit v0 (roadmap slice 3) |
| Schema golden files | Schema generation |
| `actionlint` and `zizmor` on repository workflows | Release pipeline (PR 1); extended to generated workflows with the GitHub Actions generator |
| gitleaks | First recorded cassette |
| Nightly workflow: audit, sandbox, end-to-end, small evals | Roadmap slice 35, after the first adapters that talk to real services; built in part, see below |
| Release workflow (5-target matrix, SHA-256 checksums, `git-cliff` changelog, Sigstore attestations) | Release pipeline (before slice 1) |
| External link check (lychee online, weekly) | When the docs stabilize |

### Nightly workflow (slice 35, in part)

`.github/workflows/nightly.yml` runs on a schedule, on demand, and on a pull request that changes the workflow or `.github/scripts/`. It has these jobs:

| Job | Does | Runs on |
| --- | --- | --- |
| `audit` | `cargo audit` against the current advisory database | every trigger |
| `properties` | the whole test suite with `PROPTEST_CASES=4096` | every trigger |
| `sweeper-test` | `.github/scripts/test-sweep-sandbox.sh` and `.github/scripts/test-report-secret-age.sh`: the sweeper and credential age checks against stub `gh` (also run by `ci.yml`) | every trigger |
| `evals` | `mw-evals --corpus evals --suite nightly --baseline evals/baseline.json` on the synthetic corpus | every trigger |
| `sandbox` | reports `sandbox` credential age (`.github/scripts/report-secret-age.sh`), creates `liatrio-labs/mw-sandbox-<run id>`, runs `sandbox_apply` and `sandbox_rerecord` (`--ignored`, checking live responses for secrets and JSON shape divergence), and deletes the repository | the default branch only, in the protected `sandbox` environment |
| `sweep` | `.github/scripts/sweep-sandbox.sh liatrio-labs 24` deletes `mw-sandbox-<id>` repositories older than a day, even when the tests failed | the default branch only |

The sandbox jobs need the secret `MW_SANDBOX_TOKEN` in the `sandbox` environment. Without it they report a notice and a line in the job summary, and pass: a missing credential is not a green sandbox test. The sweeper deletes only names that are exactly `mw-sandbox-` and a run id (digits), so `mw-sandbox-production` is never touched. `report-secret-age.sh` reads secret names and `updated_at` timestamps only, warns at 90 days or older, and skips with a notice when the token lacks permission to list environment secrets.

Not built yet: the end-to-end run in a throwaway repository (it needs the run-time slices) and live agent and judge provider runners for the eval harness (they arrive with the agent adapter slices; `evals/` runs against recorded fixtures until then).

### Installers and the install test (slice 37, in part)

| File | Does |
| --- | --- |
| `install/install.sh` | POSIX `sh` installer for Linux and macOS (x86_64 and aarch64). Downloads `millwright-cli-<tag>-<target>.tar.gz` and its `.sha256`, checks the checksum, runs `gh attestation verify` when `gh` is installed (prints the command when it is not; `MW_REQUIRE_ATTESTATION=1` fails instead), and installs `mw` atomically. With `gh` and `GH_TOKEN` set it downloads through `gh release download`, so it works for a repository that is not public. A failed check installs nothing. |
| `install/install.ps1` | The same for Windows (x86_64; Windows on Arm runs it by emulation). |
| `install/homebrew/formula.sh` | Writes the Homebrew formula for a tag from the release's `sha256.sum`. The release workflow's `homebrew` job pushes the output to `Formula/millwright.rb` in `liatrio-labs/homebrew-tap` for each stable release. |
| `install/test-install.sh`, `install/homebrew/test-formula.sh` | Tests against a fake release on disk (`MW_BASE_URL=file://...`) with stubs for `uname`, `gh`, and the redirect that names the latest release. Cases: every supported machine, a download through `gh`, latest and bare versions, a wrong checksum, a failed and a skipped attestation, a missing `gh` with and without `MW_REQUIRE_ATTESTATION`, unsupported machines, a missing release, and malformed versions. Run by `ci.yml`. |
| `.github/workflows/install-test.yml` | Installs a published release with the in-repository installer on Linux (x86_64, aarch64), macOS (Intel, Apple silicon), and Windows, with `MW_REQUIRE_ATTESTATION=1`, then runs `mw --version`. The release workflow calls it with the tag it just published; it also runs daily, on demand, and for a change to `install/`. |

The release workflow cannot hold back a release on this test, because the files are public before it runs; a failure is a red release run to act on.

### Pre-publish verification of the artifacts (slice 37, in part)

| File | Does |
| --- | --- |
| `.github/scripts/verify-artifacts.sh` | Runs in the `publish` job after the artifacts are attested and before the release is created. Fails when there is no archive, when the archives in `dist/` are not exactly the ones that `sha256.sum` lists, or when a checksum differs. Then runs `gh attestation verify` on each archive with `--repo`, `--signer-workflow <repo>/.github/workflows/release.yml`, `--source-ref refs/tags/<tag>`, and `--deny-self-hosted-runners`. It tries each archive up to five times, six seconds apart, because the attestation API can lag the step that wrote it. It checks every archive and names each one that fails. Uploads nothing. |
| `.github/scripts/test-verify-artifacts.sh` | Tests the script against a stub `gh`: the flags, a pass, a failure that names the archive and still checks the others, a retry, a missing, an extra, or a changed archive, an empty release, a bad tag, and that `release.yml` attests, then verifies, then creates the release. Run by `ci.yml`. |

This is the check of the built artifacts that the pre-release cadence asks for. A release whose archives lack a valid attestation from the release workflow is not created. The `install-test` job still verifies the published release afterwards, from the point of view of a user. The step uses the `GITHUB_TOKEN` of the `publish` job and its `attestations` permission, and adds no permission.

### Release build reproducibility (slice 37, in part)

| File | Does |
| --- | --- |
| `.github/scripts/check-reproducible.sh` | Builds `mw` twice with the release command (`cargo build --release --locked --package millwright-cli --target <target>`), each time from a fresh copy of the tracked files, in two directories of different depth and with two cargo homes (the second is a copy of the first, built `--offline`). Both builds set `CARGO_INCREMENTAL=0` and `SOURCE_DATE_EPOCH` to the commit time, and remap the repository, the cargo home, and the toolchain with `--remap-path-prefix`. It fails with both SHA-256 hashes and the first differing bytes when the two binaries differ. The target is the host triple; `MW_REPRO_TARGET` sets another. |
| `.github/scripts/test-check-reproducible.sh` | Tests the script against stub `cargo` and `rustc`: the build command and flags, two directories and two cargo homes, a pass for identical output, a failure for a build path or a cargo home inside the binary, a Windows target, and a missing host triple. Run by `ci.yml`. |
| `.github/workflows/reproducible.yml` | Runs the check on Linux. The release workflow calls it before the `publish` job, so a release whose binary does not reproduce is not published. It also runs weekly, on demand, and for a change to the script, `Cargo.toml`, or `Cargo.lock`. |

The check proves that the paths of the build machine do not reach the binary. It does not cover the other release targets: the Linux musl builds use `cargo zigbuild`, and the macOS and Windows builds need their own runners. The `release.yml` build step does not set the remap flags, so the released binaries are not yet the ones that the check builds. OPEN (Q-RELEASE-REMAP): set the same flags in `release.yml` so that a release is bit-for-bit what the check builds, and extend the check to the other targets.

### Publish readiness for crates.io (slice 37, in part)

`millwright-cli` depends on `millwright-diag`, `millwright-config`, `millwright-run`, and `millwright-adapters`, so a crates.io upload of the CLI needs all five (`OPEN (Q-CRATES-PUBLISH-SET)`: a human decides whether to publish the four libraries or to merge them). `millwright-testkit` stays out of the set. These checks leave `publish = false` in place; removing it is the owner's decision.

| Check | Does | Runs on |
| --- | --- | --- |
| `crates/millwright-cli/tests/publish_ready.rs` | Derives the publish set from `cargo metadata` and fails if it changes. Checks each crate for a description, the MIT license, a repository, and a Rust version. Checks that each internal dependency names a version. Checks that each crate holds a copy of the root `LICENSE`. Checks that no source file reads a file from outside its crate (`include_str!` and the like). Checks that `site/app/index.html` and the copy in `crates/millwright-adapters/assets/app/` are the same bytes. Checks that each `cargo package --list` holds `Cargo.toml`, `LICENSE`, and `src/`, and no `.pem` or `.env` file. No network. | every pull request |
| `.github/scripts/package-dry-run.sh`, job `crates.io dry run` in `ci.yml` | Copies the repository, removes the `publish = false` lines from the copy, and runs `cargo package` for the five crates of the publish set (not `millwright-testkit` or `millwright-evals`, which are dev-only). Cargo builds each crate from its tarball against the others. Uploads nothing. Needs the crates.io index. | every pull request |

These checks found and fixed three blockers: a path dependency with no version (`millwright-adapters` on `millwright-diag`, and the CLI on `millwright-adapters`), the app page that `millwright-adapters` read from `site/`, outside the crate, and the missing `LICENSE` in each crate.

### Release eval gate (slice 37, in part)

The `evals` job of `.github/workflows/release.yml` runs `mw-evals --corpus evals --suite full --baseline evals/baseline.json` on the release commit, and `publish` needs it. The job fails, and no release is published, when a deterministic check fails, when a stage's mean judge score is below its threshold, or when the run regresses against the committed baseline. It uploads the `mw.eval/v1` report as the `eval-release-report` artifact. The job has `contents: read` and no secret.

It runs the recorded results of the synthetic corpus (slice 36), so it makes no live agent or judge call and costs nothing. It checks the harness, the prompts, and the baseline on the release commit. It does not measure a live provider. `crates/millwright-evals/tests/release_gate.rs` runs the command that the workflow holds, and checks that a stage missing from the run and a judge score below the baseline each exit with code 1 and that `publish` needs the job.

OPEN (Q-EVAL-LIVE-GATE): the cadence table asks for the full corpus against each first-release agent provider, compared with the last release. That needs live agent and judge runners and credentials, which come with the agent adapter slices, and a decision on who pays for the run. Until then the gate checks the recorded results only.

Not built: the crates.io publish and the removal of `publish = false` (a release decision that needs the owner's confirmation) and the live provider runs of the eval gate (`Q-EVAL-LIVE-GATE`).

## Open questions

None. The sandbox organization, the eval corpus, and judge gating are decided above; see the [roadmap](../roadmap.md#decided).
