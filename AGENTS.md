# AGENTS.md

This file gives instructions to coding agents that work on this repository. Humans can use it too.

This file uses ASD-STE100 Simplified Technical English. Each sentence is short. Each instruction is one sentence. Instructions use the imperative.

## 1. Know the product

millwright is a Rust CLI. The binary name is `mw`. The crate name is `millwright-cli`.

A team writes its software factory in `millwright.yaml`. `mw` validates the file, shows a plan, and applies it to GitHub. At run time, GitHub Actions jobs call `mw` to run each stage.

Read `docs/specs/0001-overview.md` before you start work. Read the spec for the area that you change.

## 2. Obey the product rules

These rules are requirements. Do not break them. If a task needs you to break one, stop and ask a human.

1. Do not add a control plane. Do not add a server, a daemon, a hosted service, or a database.
2. Keep all factory state in GitHub. Use labels, Project fields, comments, PRs, and Actions variables.
3. Keep generated workflows thin. A generated workflow contains triggers, permissions, concurrency, setup, and a call to `mw`. Put all logic in Rust code.
4. Do not let `mw` change or delete a resource that it did not create. Check the ownership marker or the inventory first.
5. Keep `mw plan` read-only. Do not write to GitHub or to a provider in a plan code path.
6. Make each apply step idempotent. A second run of the same step must make no change.
7. Do not put secret values in YAML, in prompts, in code, in tests, or in logs. Use secret references.
8. Do not give the factory GitHub App the `workflows`, `secrets`, or `administration` permission.
9. Do not add a merge path for agents. A human merges.

## 3. Know the repository layout

Current layout:

```text
Cargo.toml                    Workspace manifest. Lints and shared package data live here.
crates/millwright-cli/        The `mw` binary.
docs/specs/                   Design specs, numbered 0001 and up.
docs/prior-art.md             Other projects and what we borrow.
docs/roadmap.md               v0.1 slices and open questions.
.github/workflows/ci.yml      CI: fmt, clippy, test, MSRV.
```

Planned crates (see `docs/roadmap.md`):

```text
crates/millwright-cli/        Command tree, output, exit codes. Thin.
crates/millwright-config/     Config types, parsing, schema, validation, lint.
crates/millwright-diag/       Diagnostic type and renderers.
crates/millwright-core/       Plan, diff, apply engine, item state machine.
crates/millwright-github/     GitHub client, auth, app, secrets encryption.
crates/millwright-providers/  Provider traits and adapters.
schema/v1.json                Generated JSON Schema. Do not edit by hand.
```

Set `publish = false` on every crate except `millwright-cli`.

Do not add a new crate without a reason in the PR description.

## 4. Build and test

Use these commands from the repository root.

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo +1.89 check --workspace --locked
```

Run all four commands before you push. CI runs the same commands.

The minimum supported Rust version is 1.89. Do not use a language or library feature that needs a newer version. If you must raise it, change `rust-version` in `Cargo.toml` and the MSRV job in CI in the same PR, and give the reason.

When snapshot tests exist, use these commands:

```bash
cargo insta test --workspace --review   # review changed insta snapshots
TRYCMD=overwrite cargo test --workspace # update trycmd transcripts
```

Read each changed snapshot before you accept it. Do not accept a snapshot change that you cannot explain.

## 5. Write Rust code

### 5.1 General

- Use Rust edition 2024.
- Obey the workspace lints in `Cargo.toml`. Do not weaken them.
- Do not use `#[allow(...)]` without a comment that gives the reason. Use `#[expect(...)]` when possible.
- Do not use `unsafe` code. The workspace forbids it.
- Keep functions small. Keep modules focused on one concern.
- Make pure functions for planning, diffing, rendering, and validation. Keep network and file effects at the edges.

### 5.2 Errors

- Do not use `unwrap()`, `expect()`, `panic!()`, `todo!()`, or `unimplemented!()` in non-test code. The lints deny them.
- Use `thiserror` for error types in library crates.
- Use `anyhow` only in `main` and in the command layer of `millwright-cli`.
- Give each user-facing error a stable code, for example `MW0302`. Register the code in the diagnostics crate.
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

## 6. Test

- Write a test for each change in behavior.
- Use `insta` snapshots for rendered output: plans, diagnostics, generated workflows, and status views.
- Use `trycmd` for end-to-end CLI transcripts.
- Use `assert_cmd` for exit codes and environment behavior.
- Use recorded HTTP responses for GitHub and provider tests. Do not call real services in default tests.
- Put tests that need real services behind an explicit environment variable. CI runs them only when the secret is present.
- Make tests deterministic. Do not depend on time, random values, network, or test order. Inject a clock and a random source.
- Generated files must be byte-identical for the same input. Add a snapshot test for each generator.
- Do not put real tokens in fixtures. Use fake values that the redaction tests recognize, for example `ghp_FAKE0000000000000000000000000000000`.

## 7. Change the docs

- Update the spec in the same PR when you change behavior that a spec describes.
- If code and spec disagree, fix one of them. Do not leave them in disagreement.
- Mark an unresolved decision as `OPEN` with an id, for example `OPEN (Q-EXAMPLE)`. Add the id to the table in `docs/roadmap.md`.
- Write docs in plain, specific English. Do not use marketing words.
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

## 10. Work on generated workflows

- Generate workflows from Rust code. Do not edit a generated workflow by hand.
- Pin every third-party action to a full commit SHA. Put the tag in a comment.
- Set `permissions: {}` at the workflow level. Give each job only the permissions that it needs.
- Do not use `pull_request_target`.
- Do not put untrusted event fields in a `run:` script with `${{ }}` expressions. Read the event from `GITHUB_EVENT_PATH` in `mw`.
- Give each stage job only the secrets that the stage references.

## 11. When you are not sure

- Read the relevant spec again.
- Look for an `OPEN` item on the topic in `docs/roadmap.md`.
- If the decision is not in the specs, do not guess. Write the question in the PR description and ask a human.
