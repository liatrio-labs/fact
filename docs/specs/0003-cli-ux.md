# 0003: CLI UX

- Status: Draft
- Applies to: v0.1

The bar is the best current CLIs: [uv](https://docs.astral.sh/uv/) (fast, clear progress, good errors), [jj](https://jj-vcs.github.io/jj/) (safe by default, undo-friendly), [gh](https://cli.github.com/) (consistent nouns and verbs, `--json`), [Railway CLI](https://docs.railway.com/guides/cli) (guided setup), [Terraform plan](https://developer.hashicorp.com/terraform/cli/commands/plan) and [Pulumi preview](https://www.pulumi.com/docs/iac/cli/commands/pulumi_preview/) (trustworthy diffs), and the guidelines at [clig.dev](https://clig.dev/).

Samples in this spec use the first-release adapters (GitHub Issues, GitHub, GitHub Actions, Cursor, Claude). Commands, flags, output structure, errors, and exit codes are the same for every adapter; only resource names and adapter-specific sections change.

## Rules

1. **Human first, machine on request.** Default output is for people. `--json` gives a stable, versioned document on stdout. Nothing else goes to stdout in JSON mode.
2. **stdout is data, stderr is talk.** Progress, spinners, warnings, and hints go to stderr. Results go to stdout. `mw plan > plan.txt` captures the plan, not the spinner.
3. **Color and symbols add meaning; they never carry it alone.** Every symbol has a word or sign next to it (`+ add`, `~ change`). Color is off when stdout is not a TTY, when `NO_COLOR` is set to any non-empty value ([no-color.org](https://no-color.org/)), when `TERM=dumb`, or with `--color never`. `--color always` and `CLICOLOR_FORCE=1` force it on.
4. **Unicode with an ASCII fallback.** Box-drawing and check marks only when the locale is UTF-8; otherwise `+`, `-`, `*`, `ok`, `!!`.
5. **Prompts only on a TTY.** Without a TTY, or with `--no-input`, or when `CI` is set, mw never prompts. A command that would need an answer fails with exit code `2` and names the flag that supplies it.
6. **Safe defaults.** Writes ask for confirmation. `--yes` skips it. Destructive operations (`destroy`, anything that deletes) need `--yes` and also print what they delete, even in non-interactive mode.
7. **Fast.** `mw validate` must finish in under 100 ms for a typical factory with no network. Commands that use the network show a spinner after 200 ms and a summary line with timing at the end.
8. **Every error says what to do next.** See [Errors](#errors).
9. **Suggest the next command.** After `init`, suggest `plan`. After `plan` with changes, suggest `apply`. After a failure, suggest the fix or `mw explain <code>`.
10. **Consistent nouns and verbs.** Top-level verbs for the main loop (`init`, `validate`, `plan`, `apply`, `status`). Noun groups for the rest (`mw secrets set`, `mw app show`).

## Global flags

| Flag | Env | Description |
| --- | --- | --- |
| `-C, --directory <dir>` | | Run as if started in `<dir>`. |
| `--config <path>` | `MW_CONFIG` | Path to `millwright.yaml`. |
| `--repo <name>` | `MW_REPO` | Override the target repository of the repository adapter. |
| `--json` | | Machine-readable output on stdout. Implies `--no-input`. |
| `--color <auto\|always\|never>` | `NO_COLOR`, `CLICOLOR_FORCE` | Color control. |
| `--no-input` | `MW_NO_INPUT`, `CI` | Never prompt. |
| `-y, --yes` | | Answer yes to confirmations. |
| `-q, --quiet` | | Only errors and results. |
| `-v, --verbose` (repeatable) | `MW_LOG` | More detail on stderr. `-vv` includes HTTP request lines (never bodies or headers with credentials). `MW_LOG` takes a `tracing` filter. |
| `-h, --help` | | Help. Short help with `-h`, long help with `--help`. |
| `-V, --version` | | Version, commit, build date, target. |

## Commands

| Command | Network | Writes | Purpose |
| --- | --- | --- | --- |
| `mw init` | optional | local files | Interactive wizard. Writes `millwright.yaml` and prompts. |
| `mw validate` | no | no | Parse, shape, semantics, security lint. |
| `mw plan` | read | no (optional plan file) | Desired versus actual. |
| `mw apply` | read/write | adapters' systems + local files | Make actual match desired. |
| `mw status [item]` | read | no | What is in flight. |
| `mw doctor` | read | no | Check environment, auth, permissions, providers. |
| `mw run stage <id>` | read/write | tracker, code host, agent | Run one stage for one task. Used by generated jobs. |
| `mw run signal` | read/write | tracker, code host | Route an event from the tracker or code host. Used by generated jobs. |
| `mw reconcile` | read/write | tracker, code host, agent | Timeouts, stuck tasks, provider polling, polled intake. Used by the scheduled job. |
| `mw retry <item>` | read/write | tracker | Restart the failed stage of a task. |
| `mw cancel <item>` | read/write | tracker, agent | Stop a task and cancel provider runs where supported. |
| `mw secrets list\|set\|check` | read/write | event adapter's secret store | Manage referenced secrets. Values never touch disk. |
| `mw app create\|show\|rotate-key` | read/write | GitHub | GitHub adapter only: GitHub App lifecycle (also done by `apply`). |
| `mw destroy` | read/write | adapters' systems + local files | Remove everything mw owns, nothing else. |
| `mw explain <code>` | no | no | Long explanation of an error or lint code. |
| `mw schema` | no | no | Print the JSON Schema. |
| `mw completions <shell>` | no | no | Shell completions (bash, zsh, fish, powershell, elvish). |
| `mw self update` | read | binary | Update `mw` when installed by the standalone installer. |
| `mw import` | read | local files | Later. Generate `millwright.yaml` from an existing hand-built setup (for GitHub: workflows and labels). |
| `mw migrate` | no | local files | Later. Rewrite config to a new schema major version. |
| `mw eval` | read/write | agent, scratch repository | Later. Run a stage prompt against a fixed task corpus and score it. See [0009](0009-testing-and-evals.md#mw-eval-evals-for-teams). |

### `mw init`

Interactive wizard built on cliclack-style prompts. Detects what it can and asks only the rest.

Flags: `--template <name>` (`standard`, `plan-code-review`, `code-review`, `minimal`), `--tracker <github-issues>`, `--events <github-actions>`, `--agent <cursor|claude>` (repeatable), `--intake-label <name>`, `--stage-marker <label|project>`, `--force` (overwrite existing files), `--no-input` (requires `--template`).

```text
$ mw init
┌  millwright · set up a software factory for acme/web
│
◇  Detected repository
│  acme/web (from git remote "origin") · default branch main · private
│
◇  Where do you track tasks?
│  GitHub Issues   (Linear and Jira: planned)
│
◇  What runs the factory's jobs?
│  GitHub Actions
│
◇  Which pipeline do you want to start from?
│  ● Plan → Code → Review → Human merge   (recommended)
│  ○ Code → Review → Human merge
│  ○ Minimal: one agent stage, then human merge
│
◇  Which agent should plan and review?
│  Claude (claude-code-action)
│
◇  Which agent should write code?
│  Cursor cloud agent
│
◇  Which label starts the factory?
│  factory
│
◇  Track stages with
│  Labels (works everywhere)
│
◆  Wrote 5 files
│  + millwright.yaml
│  + .millwright/prompts/plan.md
│  + .millwright/prompts/code.md
│  + .millwright/prompts/review.md
│  + .millwright/README.md
│
└  Next: review the files, then run `mw plan`
```

`init` does not touch any remote system. It writes files only, so a developer can try it in a branch and throw it away.

### `mw validate`

Flags: `--strict` (warnings are errors), `--rule <id>` (run one lint rule; repeatable), `--format <human|json|sarif|github>`.

`--format github` prints [workflow commands](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands) so findings show inline on PRs. `--format sarif` feeds code scanning.

```text
$ mw validate
error[MW0302]: unknown agent `cusor`
  --> millwright.yaml:41:12
   |
39 |   - id: code
40 |     type: agent
41 |     agent: cusor
   |            ^^^^^ not defined under `agents`
   |
   = help: did you mean `cursor`? (defined at millwright.yaml:24:3)

warning[MW-S011]: comments from anyone reach agents on a public repository
  --> millwright.yaml:9:20
   |
 9 |     include_from: anyone
   |                   ^^^^^^ untrusted input
   |
   = note: any GitHub user can comment instructions that the plan agent will read
   = help: use `include_from: collaborators`, or accept the risk under `security.accept`
   = see: mw explain MW-S011

validate: 1 error, 1 warning (12 ms)
```

### `mw plan`

Read-only. Computes desired state from `millwright.yaml` + lock + prompts, reads actual state from each adapter's system, and prints the difference. Output is grouped by adapter.

Flags:

| Flag | Description |
| --- | --- |
| `--out <file>` | Save the plan (JSON) for `apply --plan <file>`. |
| `--diff` | Show full unified diffs for changed files and long values. |
| `--target <address>` | Limit to one resource address or prefix, e.g. `label.*`. Repeatable. |
| `--refresh-only` | Report drift only; plan no changes. |
| `--exit-code` | Exit `8` when there are changes, `0` when none. |
| `--format <human\|json\|markdown>` | `markdown` is for posting as a PR comment. |

```text
$ mw plan
  Validated millwright.yaml (4 stages, 2 agents) in 11 ms
  Read acme/web in 1.4 s (34 API calls, 4,966 rate limit remaining)

mw will make these changes to acme/web:

  GitHub App
  + create   app acme-web-factory
               permissions  contents:write  issues:write  pull_requests:write  metadata:read
  + install  app acme-web-factory on acme/web            (opens your browser)

  Variables and secrets
  + create   variable MW_APP_ID                          (from app creation)
  + create   secret   MW_APP_PRIVATE_KEY                 (from app creation, never shown)
  = exists   secret   MW_CURSOR_API_KEY
  ! missing  secret   MW_ANTHROPIC_API_KEY               set it: mw secrets set MW_ANTHROPIC_API_KEY

  Labels
  ? adopt    label factory                               exists, not created by mw (see below)
  + create   label mw:stage:plan      #5319E7
  + create   label mw:stage:code      #1D76DB
  + create   label mw:stage:review    #FBCA04
  + create   label mw:stage:merge     #0E8A16
  + create   label mw:running, mw:waiting, mw:failed, mw:done, mw:paused

  Workflows (written to your working tree; commit and merge them to take effect)
  + write    .github/workflows/mw-signal.yml
  + write    .github/workflows/mw-stage-plan.yml
  + write    .github/workflows/mw-stage-code.yml
  + write    .github/workflows/mw-stage-review.yml
  + write    .github/workflows/mw-stage-merge.yml
  + write    .github/workflows/mw-reconcile.yml
  + write    millwright.lock

  Checks (not changed by mw)
  !! main has no branch protection or ruleset that requires pull requests.
     Agents push only to mw/* by instruction; GitHub must enforce the rest.
     see: mw explain MW-S009

Plan: 20 to create, 0 to change, 0 to delete, 1 to adopt.
Blocked: 1 missing secret. `mw apply` stops before the steps that need it.
Needs a decision: label "factory" exists. Run `mw apply` to adopt it, or set coordination.intake.label.

Next: mw secrets set MW_ANTHROPIC_API_KEY && mw apply
```

Change on a factory that already exists:

```text
$ mw plan
  Validated millwright.yaml (4 stages, 2 agents) in 9 ms
  Read acme/web in 0.9 s

mw will make these changes to acme/web:

  Labels
  ~ update   label mw:stage:review
               color        #FBCA04 → #D93F0B
  + create   label mw:stage:security

  Workflows
  + write    .github/workflows/mw-stage-security.yml
  ~ write    .github/workflows/mw-signal.yml             +4 −0 lines (--diff to show)
  ~ write    millwright.lock                             config digest

  Drift (changed outside mw; apply restores the declared state)
  ~ restore  label mw:stage:code
               description  "edited by hand" → "Item is in stage code (managed by millwright)"

  Not managed (ignored)
    7 labels, 3 workflows, 2 secrets exist that mw did not create. `--verbose` lists them.

Plan: 1 to create, 3 to change, 0 to delete.
Next: mw apply
```

### `mw apply`

Flags: `--plan <file>` (apply a saved plan; refused if actual state changed since, exit `9`), `--target <address>`, `-y/--yes`, `--pr` (commit generated files to a new branch and open a PR with the user's credentials instead of leaving them in the working tree), `--skip-local` (remote only), `--skip-remote` (files only).

`apply` always computes a fresh plan, prints it, and asks once. It then runs steps in dependency order with one line per step. Each step is idempotent (see [0005](0005-state-and-reconcile.md#apply-and-idempotency)).

```text
$ mw apply
  (plan output as above)

Apply 21 changes to acme/web? [y/N] y

  ✓ create   app acme-web-factory                 opened browser · confirmed in 21 s
  ✓ create   variable MW_APP_ID
  ✓ create   secret MW_APP_PRIVATE_KEY            encrypted with repo public key
  ◐ install  app acme-web-factory on acme/web     waiting for you in the browser…  (Ctrl-C to stop; apply resumes here)
  ✓ install  app acme-web-factory on acme/web     installation 51234567
  ✓ adopt    label factory
  ✓ create   label mw:stage:plan (+8 more)
  ✓ write    .github/workflows/mw-*.yml (6 files)
  ✓ write    millwright.lock

Applied 21 changes in 48 s.

Next steps:
  1. Commit and merge the generated files:   git add .github/workflows millwright.lock && git commit -m "chore: deploy factory"
     (or rerun with --pr to open the PR for you)
  2. After merge, try it: add the label "factory" to an issue.
  3. Watch it: mw status --watch
```

Interrupted apply:

```text
  ✓ create   app acme-web-factory
  ✓ create   secret MW_APP_PRIVATE_KEY
  ✗ create   label mw:stage:plan                  GitHub API 502 after 3 retries

Apply stopped after 2 of 21 changes. Nothing was rolled back; every step is safe to repeat.
Run `mw apply` again to continue.                                            (exit 6)
```

### `mw status [item]`

Reads stage markers, task records, and linked pull requests through the adapters (for GitHub: labels, state comments, PRs). Flags: `--watch` (refresh every 10 s, with a compact redraw; plain lines when not a TTY), `--all` (include finished items from the last 7 days), `--stage <id>`.

```text
$ mw status
acme/web · factory acme-web · mw 0.1.0 (lock 0.1.0)

  STAGE    ITEM                                       STATE     FOR    DETAIL
  plan     #41  Export invoices as CSV                running   3m     claude · run 13800291
  code     #38  Dark mode toggle                      running   22m    cursor · agent bc-7f3e…a1
  review   #36  Fix flaky login test       PR #52     running   1m     claude · loop 2 of 2
  merge    #33  Rate-limit webhooks        PR #49     waiting   2d     @acme/web-maintainers
  —        #30  Upgrade to Node 24                    failed    4h     code: agent run ERROR
  queued   #44  Add audit log                         queued    10m    3 of 3 in flight

6 items · 1 failed (mw retry 30) · 1 queued
```

```text
$ mw status 38
#38 Dark mode toggle                          https://github.com/acme/web/issues/38
  intake    by @alice (maintain)                       2h ago
  ✓ plan    claude · run 13799120 · 4m                 spec: issuecomment-2291
  ◐ code    cursor · agent bc-7f3e…a1 · 22m            branch mw/38-dark-mode-toggle
            https://cursor.com/agents/bc-7f3e…a1
  · review
  · merge
```

### `mw doctor`

Checks, in order, and prints one line each with `ok`, `warn`, or `fail`, and a fix for each non-ok line. Exit `0` if no `fail`. Neutral checks: `mw` version versus lock; config valid; adapters compatible; credentials found for each system; every referenced secret and variable exists; generated jobs on the running branch match the lock; each agent key is valid (an authenticated read call) and the configured model exists; capability table per adapter. Each adapter adds its own checks. GitHub adapters: GitHub auth (who, scopes); repository access level; Actions enabled; default `GITHUB_TOKEN` permissions; "Allow GitHub Actions to create and approve pull requests" setting (only when a stage needs it); app exists, permissions match, installed on the repo; branch protection or ruleset on the default branch; push ruleset on `.github/workflows/**` (MW-S017).

```text
$ mw doctor
  ok    mw 0.1.0 matches millwright.lock
  ok    millwright.yaml valid
  ok    GitHub: signed in as alice via gh (repo, workflow, read:org)
  ok    acme/web: you have admin
  ok    app acme-web-factory installed (id 912345, installation 51234567)
  warn  app permissions: has pull_requests:write, contents:write; also has workflows:write, which no stage needs
        fix: remove "Workflows" in the app settings, or run `mw apply` to see the planned change
  fail  secret MW_ANTHROPIC_API_KEY missing
        fix: mw secrets set MW_ANTHROPIC_API_KEY
  ok    cursor: key valid (service account "acme-ci"), model composer-2 available
  warn  main: no rule requires pull requests (MW-S009)
  ok    workflows on main match millwright.lock

2 warnings, 1 failure.
```

### `mw run stage <id>` and `mw run signal`

Run inside a job the event adapter started. The event adapter reads the triggering event from the job environment. Flags: `--item <id>` (required outside a job), `--phase <prepare|finish>` (for agent adapters that wrap a job step), `--local` (run from a laptop with the user's credentials, for debugging), `--dry-run` (compute and print what the stage would do; no writes). Log output uses the event source's conventions. GitHub Actions adapter: the event comes from `GITHUB_EVENT_PATH`; output uses groups (`::group::`), masks (`::add-mask::`) for every secret value and minted token, and a job summary in `$GITHUB_STEP_SUMMARY` that links the task, the handoff, and the provider run.

### `mw secrets`

```text
$ mw secrets set MW_ANTHROPIC_API_KEY
? Value for MW_ANTHROPIC_API_KEY (input hidden) ********
  ✓ set secret MW_ANTHROPIC_API_KEY on acme/web (Actions secret, encrypted with the repository public key)
```

`set` reads from a hidden prompt, or from stdin when stdin is not a TTY (`op read ... | mw secrets set NAME`). It never accepts the value as an argument (shell history). `list` shows referenced secrets with `exists`/`missing` and the stages that use each one. `check` exits non-zero if any is missing.

### `mw destroy`

Plans the deletion of every resource in the inventory and every generated file, prints it, and requires typing the factory name (or `--yes`). It never deletes resources without an ownership marker or inventory entry. Bot identities are deleted only if mw created them. GitHub adapter: GitHub requires deleting an app in the browser, so mw opens the settings page and waits.

## Errors

Every error has:

1. A stable code. `MW0xxx` for config and usage, `MW1xxx` for coordination, repository, and event adapters, `MW2xxx` for agent adapters, `MW-Sxxx` for security lint.
2. A one-line summary in plain words: what went wrong, not what the code was doing.
3. Where: a source snippet with a span for config errors; the resource address and API call for remote errors.
4. Why, when it is not obvious (`note:`).
5. What to do (`help:`), as a command when there is one.
6. A pointer to `mw explain <code>` for the long form.

```text
error[MW1103]: the factory app cannot add labels to acme/web
  --> stage review, item #36, POST /repos/acme/web/issues/36/labels
   |
   = note: GitHub answered 403 "Resource not accessible by integration"
   = note: app acme-web-factory has issues:read; this stage needs issues:write
   = help: run `mw plan` to see the permission change, then `mw apply`;
           an org owner must approve the new permission at
           https://github.com/organizations/acme/settings/installations/51234567
   = see: mw explain MW1103
```

Style rules for messages:

- Start with lowercase after the severity, no trailing period, at most about 80 characters for the summary.
- Name the thing: the file, key, label, secret, stage, item. Never "an error occurred".
- Never print a secret, a token, or a full HTTP header. Redact known token shapes in any text mw prints, including provider error bodies.
- No stack traces by default. `-vv` shows the cause chain. A panic prints a short message with a link to file a bug and the path of a crash report that contains no secrets.

Rendering uses [annotate-snippets](https://github.com/rust-lang/annotate-snippets-rs), the renderer Cargo uses, so diagnostics look like `rustc` and `cargo` output that Rust and non-Rust developers already read. Alternatives:

| Crate | Last release (checked 2026-12) | Why not chosen |
| --- | --- | --- |
| [miette](https://github.com/zkat/miette) | 7.6.0, April 2025 | Best ergonomics (derive, `Diagnostic` trait, fancy output), but no release in over 19 months, and it pulls a reporting framework into every error type. Risky as the foundation for a long-lived CLI. serde-saphyr's optional miette integration is not needed. |
| [ariadne](https://github.com/zesterer/ariadne) | 0.6.0, October 2025 | Attractive multi-label output, but a pre-1.0 API that changed between minor versions, and a more decorative style than we want for CI logs. |
| [annotate-snippets](https://github.com/rust-lang/annotate-snippets-rs) | 0.12.18, November 2026 | Chosen. Maintained under the rust-lang org, used by Cargo, plain output that degrades well without color. We own a small `Diagnostic` struct (code, severity, summary, labels, notes, help) and render it with annotate-snippets for humans and with serde for JSON/SARIF. |

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success. For `plan --exit-code`: no changes. |
| `1` | Runtime error not covered below. |
| `2` | Usage error: bad flags, or input needed with `--no-input`. |
| `3` | Config invalid (`validate` errors, or another command found the config invalid). |
| `4` | Authentication or permission problem. |
| `5` | Remote error (any adapter's system) after retries. |
| `6` | Apply incomplete. Safe to rerun. |
| `7` | Blocked by a missing prerequisite (secret, installation, manual provider step). |
| `8` | `plan --exit-code` only: there are changes. |
| `9` | Saved plan is stale (`apply --plan`). |
| `130` | Interrupted (Ctrl-C). |

`mw run stage` exits `0` when the stage ran and recorded an outcome, including `failure` outcomes, because the failure is reported on the task, not as a failed job. It exits non-zero only when mw itself could not do its job (auth, API outage, bug), so a failed job always means "mw needs attention", not "the agent's code was bad".

## `--json`

Every command that prints results supports `--json`. Rules:

- One JSON document on stdout, or NDJSON for streaming commands (`apply`, `status --watch`), one event per line.
- Every document has `"schema": "mw.<command>/v1"` and `"mw_version"`.
- Fields are added within a schema version, never removed or retyped. A breaking change ships as `/v2` alongside `/v1` for at least two minor releases.
- Diagnostics use the same shape everywhere: `{ "code", "severity", "summary", "location": { "path", "line", "column", "end_line", "end_column" } | { "resource", "request" }, "notes": [], "help": [] }`.
- Secrets are never in JSON output. Values that are secret are reported as `{ "redacted": true }`.

Plan document, abbreviated:

```json
{
  "schema": "mw.plan/v1",
  "mw_version": "0.1.0",
  "repository": "acme/web",
  "config_digest": "sha256:5d1e...",
  "observed_at": "2026-12-02T00:40:12Z",
  "changes": [
    {
      "address": "label.mw:stage:review",
      "action": "update",
      "reason": "config",
      "fields": [{ "path": "color", "before": "FBCA04", "after": "D93F0B" }]
    },
    {
      "address": "secret.MW_ANTHROPIC_API_KEY",
      "action": "blocked",
      "reason": "missing_secret",
      "help": ["mw secrets set MW_ANTHROPIC_API_KEY"]
    }
  ],
  "summary": { "create": 1, "update": 3, "delete": 0, "adopt": 0, "blocked": 1, "manual": 0 },
  "diagnostics": []
}
```

Apply event stream, one line each:

```json
{"schema":"mw.apply.event/v1","event":"step_started","address":"label.mw:stage:security","action":"create"}
{"schema":"mw.apply.event/v1","event":"step_finished","address":"label.mw:stage:security","action":"create","ok":true,"ms":212}
{"schema":"mw.apply.event/v1","event":"finished","ok":true,"applied":4,"remaining":0}
```

## Interactivity and terminal crates

| Need | Choice | Notes |
| --- | --- | --- |
| Argument parsing, help, completions | `clap` (derive) + `clap_complete` | Standard. Help text is reviewed like UI copy. |
| Wizard prompts | `cliclack` (preferred), `inquire` (fallback) | cliclack gives the guided, step-by-step look of `init`. inquire has more prompt types and more users. Decide in the `init` slice by building the wizard with both behind a feature flag for one iteration. **OPEN (Q-PROMPTS)** |
| Progress | `indicatif` | Spinners and step lines on stderr. Hidden when not a TTY. |
| Full-screen TUI | `ratatui`, maybe later | Only if `status --watch` outgrows a redraw loop. Not in v0.1. |
| Diffs | `similar` | Unified diffs for generated files and long values in `plan --diff`. |
| Color | `anstream` + `anstyle` | Same stack clap uses; strips styling automatically for non-TTY and `NO_COLOR`. |
| Diagnostics | `annotate-snippets` | See [Errors](#errors). |

## Help text

- `mw --help` lists the main loop first (`init`, `validate`, `plan`, `apply`, `status`), then the rest grouped.
- Every command's long help ends with two or three examples.
- `mw <command> --help` never needs the network or a config file.
- Typos in commands get a suggestion (`mw stauts` → "did you mean `status`?").
