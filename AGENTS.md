# AGENTS.md

This file gives instructions to coding agents that work on this repository. Humans can use it too.

This file uses ASD-STE100 Simplified Technical English. Each sentence is short. Each instruction is one sentence. Instructions use the imperative.

## 1. Know the product

millwright is a Rust CLI. The binary name is `mw`. The crate name is `millwright-cli`.

A team defines its software factory as a directory of Markdown files. The default directory is `.millwright/agents/`. Each file is one agent. The frontmatter holds the settings of the agent. The body is the prompt. An optional `_factory.md` file holds shared settings. There is no other config file.

`mw` reads the files and infers the flow graph from the triggers. `mw` validates the files, shows a plan, and applies it to the systems of the team. The team chooses the project tool, the event source, and the agents. At run time, jobs on the event source of the team call `mw` to run each stage.

Read `docs/specs/0001-overview.md` before you start work. Read `docs/specs/0002-agent-files.md` before you change the file format. Read the spec for the area that you change.

## 2. Obey the product rules

These rules are requirements. Do not break them. If a task needs you to break one, stop and ask a human.

1. Do not add a control plane. Do not add a server, a daemon, a hosted service, or a database.
2. Keep all factory state in the systems of the team. Read and write that state only through adapters.
3. Keep the core neutral. Put vendor logic only in adapter code. Do not put a vendor name in a core type.
4. Keep generated jobs thin. A generated job contains triggers, permissions, concurrency, setup, and a call to `mw`. Put all logic in Rust code.
5. Do not add a config file. The factory is the agent files and `_factory.md` only.
6. Reject unknown keys in frontmatter. Keep the schema small. Give the reason for each new key in the PR description.
7. Do not give an agent a write token. The agent proposes writes. A separate step applies only the writes that the `outputs` key of the file allows.
8. Make a missing `outputs` key mean "no writes". Do not let `outputs` come from `_factory.md`.
9. Apply limits to each agent run. Give each run a timeout, or an explicit `none` that lint `MW-S015` reports. Do not add a code path that runs an agent with no timeout and no `none`.
10. Do not let `mw` change or delete a resource that it did not create. Check the ownership marker or the inventory first.
11. Keep `mw plan` read-only. Do not write to a remote system in a plan code path.
12. Make each apply step idempotent. A second run of the same step must make no change.
13. Do not put secret values in agent files, in code, in tests, or in logs. Use secret references.
14. Do not give a factory identity permission to change workflows, secrets, or repository administration.
15. Do not add a merge path for agents. A human merges.

## 3. Know the repository layout

Current layout:

```text
Cargo.toml                    Workspace manifest. Lints and shared package data live here.
LICENSE                       MIT.
deny.toml                     cargo-deny policy: advisories, licenses, bans, sources.
clippy.toml                   Clippy settings. Tests may use unwrap, expect, and panic.
crates/millwright-cli/        The `mw` binary.
docs/prfaq.md                 The product narrative.
docs/specs/                   Design specs, numbered 0001 and up.
docs/prior-art.md             Other projects and what we borrow.
docs/roadmap.md               v0.1 slices with their tests, next items, and open questions.
.github/workflows/ci.yml      CI: fmt, clippy, test, MSRV, cargo-deny, docs links.
```

Planned crates (see `docs/roadmap.md`):

```text
crates/millwright-cli/        Command tree, output, exit codes. Thin.
crates/millwright-config/     Agent file and _factory.md types, parsing, inheritance, graph, schema, lint.
crates/millwright-diag/       Diagnostic type and renderers.
crates/millwright-core/       Plan, diff, apply engine, task and stage state machines, outputs checks.
crates/millwright-adapters/   Adapter traits. One module or crate for each adapter.
crates/millwright-testkit/    Fixture directories, HTTP record and replay, the conformance suite.
schema/v1/agent.json          Generated JSON Schema for agent files. Do not edit by hand.
schema/v1/factory.json        Generated JSON Schema for _factory.md. Do not edit by hand.
evals/                        The shared eval corpus. Synthetic tasks only. Do not add customer code.
setup/                        The setup action that installs and verifies `mw` in jobs.
```

Set `publish = false` on every crate. Remove it from `millwright-cli` only at the first release.

Do not add a new crate without a reason in the PR description.

## 4. Build and test

Use these commands from the repository root.

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo +1.89 check --workspace --all-targets --locked
cargo deny check
```

Run all five commands before you push. CI runs the same commands. CI also checks the links in the docs.

The minimum supported Rust version is 1.89. Do not use a language or library feature that needs a newer version. If you must raise it, change `rust-version` in `Cargo.toml` and the MSRV job in CI in the same PR, and give the reason.

Use these commands to update snapshots:

```bash
cargo insta test --workspace --review   # review changed insta snapshots
TRYCMD=overwrite cargo test --workspace # update trycmd transcripts
```

## 5. Write Rust code

### 5.1 General

- Use Rust edition 2024.
- Obey the workspace lints in `Cargo.toml`. Do not weaken them.
- Do not use `#[allow(...)]` without a comment that gives the reason. Use `#[expect(...)]` when possible.
- Do not use `unsafe` code. The workspace forbids it.
- Keep functions small. Keep modules focused on one concern.
- Make pure functions for parsing, inheritance, graph inference, planning, diffing, rendering, and validation. Keep network and file effects at the edges.

### 5.2 Errors

- Do not use `unwrap()`, `expect()`, `panic!()`, `todo!()`, or `unimplemented!()` in non-test code. The lints deny them.
- Use `thiserror` for error types in library crates.
- Use `anyhow` only in `main` and in the command layer of `millwright-cli`.
- Give each user-facing error a stable code, for example `MW0402`. Register the code in the diagnostics crate.
- Point each agent file error at the file, the line, and the column.
- Write each error message with three parts: what went wrong, where, and how to fix it. See `docs/specs/0003-cli-ux.md`.
- Do not show a Rust type name, a stack trace, or a raw HTTP body to the user.
- Redact tokens and secrets in all error text. Use the shared redaction function.

### 5.3 Output

- Write results to stdout. Write progress, warnings, and hints to stderr.
- Do not use `println!` or `eprintln!` directly. Use the output module. The lints warn about direct prints.
- Obey `NO_COLOR`, `--color`, and TTY detection. Do not show meaning with color only.
- Support `--json` on every command that prints results. Do not change or remove a field in a JSON schema version.
- Do not prompt when there is no TTY, when `--no-input` is set, or when `CI` is set.

### 5.4 Dependencies

- Use the crates that the specs name. See the table in `docs/prior-art.md`.
- Do not use `serde_yaml` or `serde_yml`. Use `serde-saphyr`.
- Do not add a dependency for a small function. Write the function.
- Give the reason for each new dependency in the PR description.
- Make sure that `cargo deny check` passes after you add a dependency.

## 6. Test

These rules are requirements. See `docs/specs/0009-testing-and-evals.md` for the test layers.

1. Ship each change with tests. A change in behavior without a test is not complete.
2. Review each snapshot update. Read each changed snapshot before you accept it. Do not accept a change that you cannot explain. Explain snapshot changes in the PR description.
3. Do not use the live network in the default test run. Use recorded HTTP responses. Put tests that need real services behind an explicit environment variable.

More rules:

- Use `insta` snapshots for rendered output: plans, diagnostics, `mw graph`, generated workflows, and status views.
- Use `trycmd` for end-to-end CLI transcripts.
- Use `proptest` for graph inference, inheritance, and parsers.
- Add a fixture directory under `tests/fixtures/` for each new agent file rule. Add one valid case and one invalid case.
- Add a snapshot test for each new `outputs` or `limits` rule.
- Make tests deterministic. Do not depend on time, random values, network, or test order. Inject a clock and a random source.
- Generated files must be byte-identical for the same input. Add a snapshot test for each generator.
- Run each new adapter against the shared conformance suite for its kind.
- Do not put real tokens in fixtures. Use fake values that the redaction tests recognize, for example `ghp_FAKE0000000000000000000000000000000`.

## 7. Change the docs

- Update the spec in the same PR when you change behavior that a spec describes.
- If code and spec disagree, fix one of them. Do not leave them in disagreement.
- Mark an unresolved decision as `OPEN` with an id, for example `OPEN (Q-EXAMPLE)`. Add the id to the open questions table in `docs/roadmap.md`. When a human decides it, move the id to the decided table and update every spec that mentions it.
- Write docs in plain, specific English. Do not use marketing words.
- Keep vendor details in the adapter sections of each spec.
- Check each external link before you add it.

## 8. Commit and open pull requests

- Use Conventional Commits: `feat:`, `fix:`, `docs:`, `test:`, `refactor:`, `chore:`, `ci:`.
- Write the commit subject in the imperative. Keep it under 72 characters.
- Make one logical change in each commit.
- Keep each PR to one roadmap slice or less.
- In the PR description, state the slice, the change, the tests, and any new dependency.
- Make sure that CI is green before you ask for review.
- Do not merge your own PR. A human merges.
- Do not force-push to `main`.

## 9. Keep secrets out of the repository

- Do not commit secrets, tokens, private keys, or `.env` files.
- Do not commit a PEM file. The `.gitignore` file excludes `*.pem`. Do not remove that rule.
- Do not print a secret in a test, a log, or a snapshot.
- If you find a secret in the repository, stop. Tell a human. Do not try to remove it from history yourself.

## 10. Work on generated jobs

- Generate jobs from Rust code. Do not edit a generated job by hand.
- Pin every third-party action to a full commit SHA. Put the tag in a comment.
- Set `permissions: {}` at the workflow level. Give each job only the permissions that it needs.
- Do not give the agent job a write token. Give the write token only to the job that applies outputs.
- Do not use `pull_request_target`.
- Do not put untrusted event fields in a `run:` script with `${{ }}` expressions. Read the event from `GITHUB_EVENT_PATH` in `mw`.
- Give each stage job only the secrets that its agent file references.

## 11. When you are not sure

- Read the relevant spec again.
- Look for an `OPEN` item on the topic in `docs/roadmap.md`.
- If the decision is not in the specs, do not guess. Write the question in the PR description and ask a human.
