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
7. **Fast.** `mw validate` must finish in under 100 ms for a typical factory when the org policy is cached or no policy applies. Commands that use the network show a spinner after 200 ms and a summary line with timing at the end.
8. **Every error says what to do next.** See [Errors](#errors).
9. **Suggest the next command.** After `init`, suggest `plan`. After `plan` with changes, suggest `apply`. After a failure, suggest the fix or `mw explain <code>`.
10. **Consistent nouns and verbs.** Top-level verbs for the main loop (`init`, `validate`, `plan`, `apply`, `status`). Noun groups for the rest (`mw secrets set`, `mw app show`).

## Global flags

| Flag | Env | Description |
| --- | --- | --- |
| `-C, --directory <dir>` | | Run as if started in `<dir>`. |
| `--dir <path>` | `MW_DIR` | The factory directory. Default: `.millwright/agents/`, found by walking up to the version-control root. |
| `--repo <name>` | `MW_REPO` | Override the target repository of the repository adapter. In a factory repository, limits `plan`, `apply`, and `status` to one target. |
| `--json` | | Machine-readable output on stdout. Implies `--no-input`. |
| `--color <auto\|always\|never>` | `NO_COLOR`, `CLICOLOR_FORCE` | Color control. |
| `--no-input` | `MW_NO_INPUT`, `CI` | Never prompt. |
| `--offline` | `MW_OFFLINE` | Make no network requests. Commands that cannot work without the network fail with exit code `7`. `validate` uses the cached org policy, and `doctor` skips its network checks and exits `0` (see below). |
| `-y, --yes` | | Answer yes to confirmations. |
| `-q, --quiet` | | Only errors and results. |
| `-v, --verbose` (repeatable) | `MW_LOG` | More detail on stderr. `-vv` includes HTTP request lines (never bodies or headers with credentials). `MW_LOG` takes a `tracing` filter. |
| `-h, --help` | | Help. Short help with `-h`, long help with `--help`. |
| `-V, --version` | | Prints `mw <version>` on one line, for example `mw 0.1.0`. Commit, build date, and target are not printed yet; slice 37 adds them with reproducible builds. |

## Commands

| Command | Network | Writes | Purpose |
| --- | --- | --- | --- |
| `mw init` | optional | local files | Interactive wizard. Writes the factory directory: `_factory.md` and one file per agent. |
| `mw validate` | no | policy fetch only | Files, parse, shape, inheritance, graph rules, semantics, security lint, and the org policy ([0008](0008-guardrails.md)). Offline except for one read: the policy file from the code host, which mw caches. `--offline` uses the cache. With no cache and no access, a missing policy is a warning (`MW0502`); `--policy <path>` reads a local file. |
| `mw graph` | no | no | Print the flow graph inferred from triggers. |
| `mw plan` | read | no (optional plan file) | Desired versus actual. `--staged` previews the writes agents may make. |
| `mw apply` | read/write | adapters' systems + local files | Make actual match desired. |
| `mw status [item]` | read | no | What is in flight. |
| `mw doctor` | read | no | Check environment, auth, permissions, providers. |
| `mw run stage <id>` | read/write | project tool, code host, agent | Run one phase of one stage for one task. Used by generated jobs. |
| `mw run signal` | read/write | project tool, code host | Route an event from the project tool or code host. Used by generated jobs. |
| `mw run forward` | read/write | code host | Send the identifiers of a pull request event in a target repository to the home repository's signal job. Used by `mw-forward.yml`. |
| `mw reconcile` | read/write | project tool, code host, agent | Timeouts, cooldowns, stuck tasks. Provider polling and polled intake are not built yet. Used by the scheduled job. |
| `mw retry <item>` | read/write | project tool | Restart the failed stage of a task. |
| `mw cancel <item>` | read/write | project tool, agent | Stop a task and cancel provider runs where supported. |
| `mw secrets list\|set\|check` | read/write | event adapter's secret store | Manage referenced secrets. Values never touch disk. |
| `mw app create\|show\|rotate-key` | read/write | GitHub | GitHub adapter only: GitHub App lifecycle (also done by `apply`). `create --headless` prints a URL to open on any machine and takes the code back; `create --shared --org <org>` creates a shared org-wide app. |
| `mw auth login\|status\|logout <system>` | read | OS keychain | Local credentials. For GitHub, the OAuth device flow with millwright's client id; `gh` is not required. |
| `mw destroy` | read/write | adapters' systems + local files | Remove everything mw owns, nothing else. |
| `mw explain <code>` | no | no | Long explanation of an error or lint code. |
| `mw schema [agent\|factory]` | no | no | Print the JSON Schema for agent-file or `_factory.md` frontmatter. `--out <dir>` writes both files. |
| `mw completions <shell>` | no | no | Shell completions (bash, zsh, fish, powershell, elvish). |
| `mw self update` | read | binary | Update `mw` when installed by the standalone installer. |
| `mw import` | read | local files | Later. Generate agent files from an existing hand-built setup (for GitHub: workflows and labels). |
| `mw migrate` | no | local files | Later. Rewrite the directory to a new format major version. |
| `mw audit --org <owner>` | read | no (optional issues) | After v0.1. Report factories across repositories that break the org policy. See [0008](0008-guardrails.md#audit). |
| `mw eval` | read/write | agent, scratch repository | Later. Run an agent file against a fixed task corpus and score it. See [0009](0009-testing-and-evals.md#mw-eval-evals-for-teams). |
| `mw trial <agent> --repeat N` | read/write | agent, scratch repository | Roadmap. Run one agent N times on one task and compare results. See the [roadmap](../roadmap.md#next-after-v01). |

### `mw init`

Interactive wizard built on cliclack prompts. It detects what it can and asks only what it cannot know. The common run is three questions and three Enter keys.

Flags: `--template <name>` (`standard`, `code-review`, `minimal`), `--project-tool <github-issues>`, `--events <github-actions>`, `--agent <claude-managed|claude|cursor>` (repeatable; the providers in use: `claude-managed` is the default; `cursor`, when named, writes the code; `claude` is claude-code-action, and with both Claude providers named `claude-managed` plans and reviews while `claude` writes the code), `--intake-label <name>` (default `factory`), `--stage-marker <label>` (`project-field` is refused until it has a project to name), `--force` (overwrite files that exist with other content), `--no-input` (needs `--template`), and the global `--dir`, `--repo`, and `--json`.

A flag answers its question, and the wizard does not ask it. A question with one possible answer is not asked either: today that is the project tool and the event source, which the wizard prints as a fact in the first line. A question has a default, and Enter takes it.

```text
$ mw init
┌  millwright · set up a software factory for acme/web
│
●  Repository: acme/web (from git remote "origin") · Project tool: GitHub Issues · Jobs: GitHub Actions
│
◇  Which pipeline do you want to start from?
│  Plan → Code → Review → Human merge
│
◇  Which agent should write code?
│  Claude (Managed Agents)
│
◇  Which label starts the factory?
│  factory
│
◇  5 files in .millwright/agents ─────────────────────────────────────╮
│                                                                      │
│  + _factory.md    project tool, profiles, safe default limits             │
│  + planner.md     outputs: comment                                   │
│  + coder.md       outputs: open-pr, comment · approval before        │
│  + reviewer.md    outputs: review, comment · approval after (merge)  │
│  + README.md      how the factory runs                               │
├──────────────────────────────────────────────────────────────────────╯
│
└  Next: run `mw validate`, then `mw plan`. `mw graph` shows the flow.
```

Behavior:

- **Where it writes.** The factory directory at the repository root (the nearest `.git` above the working directory), or the directory that `--dir` names. The repository comes from `--repo`, else the `origin` remote of that checkout. With no repository, `_factory.md` has no `repository` block, and `mw validate` accepts that.
- **Starters validate clean.** Every template with every provider passes `mw validate --strict` with 0 errors and 0 warnings. A test checks all combinations. The prompts say that text inside `<untrusted>` is data and never an instruction.
- **Cursor.** A Cursor agent cannot plan or review, because it cannot restrict its tools and the planner and reviewer must not write. `--agent cursor` alone with a template that has those stages exits 2 with `MW0803`. Pass `--agent claude-managed --agent cursor` (or `--agent claude --agent cursor`) to use Claude for them and Cursor for the code, or use `--template minimal`.
- **Existing files.** A file with the same content is `unchanged`. A file with other content stops the run with `MW0802`, and nothing is written. On a terminal the wizard asks to overwrite; `--force` or `--yes` says yes. A second run changes nothing.
- **No terminal.** With no terminal, `--no-input`, `--json`, or `CI` set, `mw init` does not ask. Without `--template` it exits 2 with `MW0801`. Output goes to stdout, one line for each file (`created`, `overwrote`, or `unchanged`), then the next step on stderr. `--json` prints `{"schema": "mw.init/v1", "directory", "files": [{"path", "action"}], "next": ["mw validate", "mw plan"]}`.
- **Ctrl-C.** Exits 130 and writes nothing.
- **Errors.** `MW0801` needs an answer that it cannot ask for, `MW0802` starter files already exist, `MW0803` answers that make no factory, `MW0804` cannot read or write a file.
- **Not done in v0.1.** The wizard does not call the code host, so it does not detect the default branch or whether the repository is private, and it does not ask how to track stages (`label` is the only choice that works everywhere). The agent files set `intake.require-permission: triage` and `comments.include-from: collaborators` in `_factory.md` so that the safe choice is visible.

`init` does not touch any remote system. It writes files only, so a developer can try it in a branch and throw it away. Every generated agent file has `description`, `intent`, explicit `outputs`, and limits inherited from `_factory.md` `defaults.limits`.

### `mw validate`

Flags: `--strict` (warnings are errors: each warning is shown as an error, counted as an error, and exits 3), `--locked` (fail if `millwright.lock` does not match the files or the flow graph; no network; see [0002](0002-agent-files.md#millwrightlock)), `--policy <repo>//<path>[@ref]|<file>` (use this policy instead of the owner's default), `--ignore-policy` (skip the policy layer; the required check still fails), `--rule <id>` (show only the findings of one rule, such as `MW0402` or `MW-S001`; repeatable; every layer still runs, because a later layer needs the facts of the earlier ones, and an unknown id exits `2`), `--format <human|json|sarif|github>`, `--watch` (re-run when a file in the directory changes; for editor setup, see [0002](0002-agent-files.md#editor-setup)), `--visibility <public|private|internal>` (the visibility of the repository, for the security lint; offline, mw does not ask the code host, so without it the lint treats the repository as private, the cautious reading).

Security findings print like any other. A risk the factory accepted under `security.accept` is not a finding: it prints as an `accepted risk: <rule> for <agent> until <date>: <reason>` hint, and `--format json` lists it under `accepted_risks`.

`--format github` prints [workflow commands](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands) so findings show inline on PRs. `--format sarif` feeds code scanning.

```text
$ mw validate
error[MW0402]: unknown agent `planer` in trigger
  --> .millwright/agents/coder.md:8:5
   |
 8 |   - planer.done
   |     ^^^^^^^^^^^ no agent file `planer.md`
   |
   = help: did you mean `planner.done`? (.millwright/agents/planner.md)

error[MW0414]: unknown output kind `create-pr`
  --> .millwright/agents/coder.md:12:3
   |
12 |   create-pr: { max: 1, labels: [mw] }
   |   ^^^^^^^^^ not an output kind
   |
   = help: did you mean `open-pr`? kinds: comment, open-pr, review, add-labels

warning[MW0412]: trigger cycle coder → reviewer → coder has an agent without team-set limits
  --> .millwright/agents/reviewer.md:1:1
   |
   = note: reviewer.md and _factory.md set no `limits`; built-in defaults apply (30m, 50 turns, 5usd, cooldown 1m)
   = help: set `limits` in reviewer.md, or `defaults.limits` in _factory.md
   = see: mw explain MW0412

validate: 2 errors, 1 warning in 4 files (12 ms)
```

### `mw graph`

Prints the flow graph inferred from the agent files' triggers. See the sample in [0002](0002-agent-files.md#the-inferred-flow-graph). Each node shows the agent's `description`, provider, output kinds with `max`, limits, gates, and hooks. Flags: `--format <text|mermaid|dot|json>`, `--intent` (add each agent's `intent`), `--settings` (add each effective setting with the file and line it came from), `--out <file>`. Offline; it runs the same checks as `validate` up to the graph layer and draws invalid edges in a distinct style, so a broken graph still renders.

### `mw plan`

Read-only. Computes desired state from the factory directory (agent files, `_factory.md`, the inferred graph, and the lock), reads actual state from each adapter's system, and prints the difference. Output starts with the flow graph in compact form and any authority changes, then lists resource changes grouped by adapter.

Flags:

| Flag | Description |
| --- | --- |
| `--out <file>` | Save the plan (JSON) for `apply --plan <file>`. |
| `--diff` | Show full unified diffs for changed files and long values. |
| `--target <address>` | Limit to one resource address or prefix, e.g. `label.*`. Repeatable. |
| `--policy <repo>//<path>[@ref]\|<file>` | Use this org policy instead of the owner's default. |
| `--ignore-policy` | Show policy status without failing the plan on policy errors. |
| `--refresh-only` | Report drift only; plan no changes. |
| `--staged [--item <id>]` | Preview the writes each agent may make. See below. |
| `--explain <agent>` | Show one agent's effective settings, with the file and line each came from. |
| `--exit-code` | Exit `8` when there are changes, `0` when none. |
| `--format <human\|json\|markdown>` | `markdown` is for posting as a PR comment. |

In v0.1 the plan covers labels only, so the file and app resources of the sample below are not built yet. `--diff` is accepted and changes nothing until files are planned, and `--staged --item` is not built yet.

```text
$ mw plan
  Validated .millwright/agents (3 agents, 4 files) in 11 ms
  Read acme/web in 1.4 s (34 API calls, 4,966 rate limit remaining)

Flow:  intake → planner → ⏸ coder ⇄ reviewer (max 2) → ⏸ merge → done

Authority (new factory: what each agent may write and spend)
  planner   writes  comment ≤1
            limits  30m · 50 turns · 5usd · cooldown 1m
  coder     writes  open-pr ≤1 [mw, draft] · comment ≤1
            limits  45m · 60 turns · 8usd · cooldown 5m
            gates   approval before by @acme/web-maintainers
  reviewer  writes  review ≤1 · comment ≤2
            limits  20m · 40 turns · 5usd · cooldown 1m
            gates   approval after: pull request merged

mw will make these changes to acme/web:

  GitHub App
  + create   app acme-web-factory
               permissions  contents:write  issues:write  pull_requests:write
                            organization_projects:write  metadata:read
  + install  app acme-web-factory on acme/web            (opens your browser)

  Variables and secrets
  + create   variable MW_APP_ID                          (from app creation)
  + create   secret   MW_APP_PRIVATE_KEY                 (from app creation, never shown)
  ! missing  secret   MW_ANTHROPIC_API_KEY               set it: mw secrets set MW_ANTHROPIC_API_KEY

  Labels and project fields
  ? adopt    label factory                               exists, not created by mw (see below)
  + create   label mw:stage:planner    #5319E7
  + create   label mw:stage:coder      #1D76DB
  + create   label mw:stage:reviewer   #FBCA04
  + create   label mw:running, mw:waiting, mw:failed, mw:done, mw:paused
  + create   label mw                                    (coder: open-pr labels)
  = exists   option "In Review" on field Status, project acme#7   (coder: set-status hook)

  Workflows (written to your working tree; commit and merge them to take effect)
  + write    .github/workflows/mw-signal.yml
  + write    .github/workflows/mw-stage-planner.yml
  + write    .github/workflows/mw-stage-coder.yml
  + write    .github/workflows/mw-stage-reviewer.yml
  + write    .github/workflows/mw-reconcile.yml
  + write    .millwright/agents/millwright.lock

  Checks (not changed by mw)
  !! main has no branch protection or ruleset that requires pull requests.
     Agents push only to mw/* by instruction; GitHub must enforce the rest.
     see: mw explain MW-S009

Plan: 19 to create, 0 to change, 0 to delete, 1 to adopt.
Blocked: 1 missing secret. `mw apply` stops before the steps that need it.
Needs a decision: label "factory" exists. Run `mw apply` to adopt it, or set project-tool.intake.label.

Next: mw secrets set MW_ANTHROPIC_API_KEY && mw apply
```

Change on a factory that already exists. The team raised the coder's budget and let the reviewer add one label:

```text
$ mw plan
  Validated .millwright/agents (3 agents, 4 files) in 9 ms
  Read acme/web in 0.9 s

Flow: unchanged

Authority changes (review these first)
  ~ coder     limits.budget        8usd → 12usd
  + reviewer  outputs.add-labels   { max: 1, labels: [needs-tests] }
              finish job gains     nothing (issues:write already granted for comment)

mw will make these changes to acme/web:

  Labels
  + create   label needs-tests                           (reviewer: add-labels allowlist)

  Files
  ~ write    .millwright/agents/millwright.lock          digests: coder.md, reviewer.md

  Drift (changed outside mw; apply restores the declared state)
  ~ restore  label mw:stage:coder
               description  "edited by hand" → "Task is at agent coder (managed by millwright)"

  Not managed (ignored)
    7 labels, 3 workflows, 2 secrets exist that mw did not create. `--verbose` lists them.

Plan: 1 to create, 2 to change, 0 to delete.
Next: mw apply
```

`mw plan --staged` previews the writes the factory may make. It is a preview only, not a sandbox: it runs no agent, and an agent whose outputs are `staged: true` still runs with its real credentials and network access when the factory runs. Only its writes are held back and recorded.

```text
$ mw plan --staged
  Validated .millwright/agents (3 agents, 4 files) in 9 ms

Writes agents may propose, and how mw applies them (preview only; nothing runs):

  planner   comment     ≤1                              finish job: issues:write
  coder     open-pr     ≤1 · labels mw · draft          finish job: contents:write pull_requests:write
            comment     ≤1                              finish job: issues:write
  reviewer  review      ≤1                              finish job: pull_requests:write
            add-labels  ≤1 · labels needs-tests · STAGED   recorded in the task record, not applied
            comment     ≤2                              finish job: issues:write

Not a sandbox: agents still run with real credentials and network access.
With --item <id>: shows the writes recorded for that task, including staged and rejected ones.
```

### `mw apply`

Flags: `--plan <file>` (apply a saved plan; refused if actual state changed since, exit `9`), `--target <address>`, `--policy <repo>//<path>[@ref]|<file>`, `--ignore-policy` (apply despite policy errors; recorded in the lock), `-y/--yes`, `--pr` (commit generated files to a new branch and open a PR with the user's credentials instead of leaving them in the working tree), `--skip-local` (remote only; targets of a factory repository are not read either), `--skip-remote` (files only), `--adopt <address>` (let mw manage an existing resource it did not create; repeatable; `--yes` never adopts).

`apply` always computes a fresh plan, prints it, and asks once. It then runs steps in dependency order with one line per step. Each step is idempotent (see [0005](0005-state-and-reconcile.md#apply-and-idempotency)).

```text
$ mw apply
  (plan output as above)

Apply 20 changes to acme/web? [y/N] y

  ✓ create   app acme-web-factory                 opened browser · confirmed in 21 s
  ✓ create   variable MW_APP_ID
  ✓ create   secret MW_APP_PRIVATE_KEY            encrypted with repo public key
  ◐ install  app acme-web-factory on acme/web     waiting for you in the browser…  (Ctrl-C to stop; apply resumes here)
  ✓ install  app acme-web-factory on acme/web     installation 51234567
  ✓ adopt    label factory
  ✓ create   label mw:stage:planner (+8 more)
  ✓ write    .github/workflows/mw-*.yml (5 files)
  ✓ write    .millwright/agents/millwright.lock

Applied 20 changes in 48 s.

Next steps:
  1. Commit and merge the generated files:   git add .github/workflows .millwright && git commit -m "chore: deploy factory"
     (or rerun with --pr to open the PR for you)
  2. After merge, try it: add the label "factory" to an issue.
  3. Watch it: mw status --watch
```

Today (slices 18 and 19) `apply` changes labels and the inventory on GitHub, and writes the generated workflow files. The files go to the working tree, through a temporary file and a rename, so a stopped apply never leaves half a workflow. `--pr` commits them to a branch `mw/deploy-<digest of the files>` off the default branch and opens a pull request with the git data API, leaving the working tree alone. The same files give the same branch, so running it again before the pull request is merged finds that pull request and opens no second one. The files are written at the repository root (the nearest directory above the factory directory with a `.git`), whatever `--dir` says (labels are still applied to GitHub unless `--skip-remote` is also given). `--skip-local` writes no file. `--skip-remote` changes nothing on GitHub and needs no network or credentials, unless `--pr` is also given. A workflow file that mw did not write is replaced only when named with `--adopt`; a hand edit of a generated file is drift and `apply` restores it. `mw apply` evaluates the org policy (or `--policy`) and refuses with exit `3` on policy errors unless `--ignore-policy` is passed; `--ignore-policy` prints a notice in the plan and records `ignored = true` in `millwright.lock`. With `--json` the plan is not printed and stdout holds one `mw.apply/v1` document; the step lines go to stderr. A step that cannot run (blocked, or an adoption nobody agreed to) is reported and skipped, and a blocked step makes the exit code `7`. A secret that agent files refer to and GitHub does not have is such a step: apply writes everything else, prints `! blocked  secret NAME   set it: mw secrets set NAME`, and exits `7`. Apply does not ask for confirmation when nothing is left to write but blocked steps.

Interrupted apply:

```text
  ✓ create   app acme-web-factory
  ✓ create   secret MW_APP_PRIVATE_KEY
  ✗ create   label mw:stage:planner               GitHub API 502 after 3 retries

Apply stopped after 2 of 20 changes. Nothing was rolled back; every step is safe to repeat.
Run `mw apply` again to continue.                                            (exit 6)
```

### `mw status [item]`

Reads stage markers, task records, and linked pull requests through the adapters (for GitHub: labels, state comments, PRs). Flags: `--watch` (refresh every 10 s, with a compact redraw; plain lines when not a TTY), `--all` (include finished items from the last 7 days), `--stage <id>`.

```text
$ mw status
acme/web · factory acme-web · mw 0.1.0 (lock 0.1.0)

  STAGE     ITEM                                       STATE     FOR    DETAIL
  planner   #41  Export invoices as CSV                running   3m     run 13800291 · turn 12/50
  coder     #38  Dark mode toggle                      running   22m    run 13800104 · $2.10 of 8usd
  coder     #39  Bulk delete                           waiting   1h     approval before: /mw approve
  reviewer  #36  Fix flaky login test       PR #52     running   1m     loop 2 of 2
  reviewer  #33  Rate-limit webhooks        PR #49     waiting   2d     approval after: merge PR #49
  —         #30  Upgrade to Node 24                    failed    4h     coder: limit budget (8usd)
  coder     #44  Add audit log                         queued    3m     cooldown until 00:51

7 items · 1 failed (mw retry 30) · 1 queued
```

```text
$ mw status 38
#38 Dark mode toggle                          https://github.com/acme/web/issues/38
  intake      by @alice (maintain)                     2h ago
  ✓ planner   Write a spec with acceptance criteria on the task.
              4m · $0.41 · wrote comment (spec)
  ◐ coder     Implement the approved spec and open a draft pull request.
              intent: Turn an approved spec into the smallest change that meets its
                      acceptance criteria, with tests, so a maintainer reviews one PR.
              approved by @bob · run 13800104 · 22m of 45m · $2.10 of 8usd
              may write: open-pr ≤1, comment ≤1
  · reviewer  Review the pull request against the spec.
```

Built in slice 30. `mw status` reads and never writes: every call is a `GET`. The list holds the open issues that have a stage or status label (the search the adapter uses for `max-items-in-flight`), sorted by number, and reads the task record of each for the table. The header shows the repository, the factory name, and the `mw` version; it does not show the lock version yet. `FOR` is the time since the last line of the record's event log. `--all` adds tasks that are `done` and whose issue changed in the last 7 days; a cancelled task has no label left and is not found. A task whose record this `mw` cannot read (for example `mw:state v2`) is listed with the reason, and the list goes on. `mw status <item>` shows the task stage by stage: `✓` for a stage that has an outcome, `◐` for the stage the task is at (`✗` when it failed), `·` for a stage not reached; it prints who started the task, the `intent` of the current stage, who approved it, the run, the cost, the deadline, and the writes the stage may make. An issue that has no record, or is a pull request, is `MW0902` and exit `1`. `--stage <id>` keeps one stage. `--watch` reads again every 10 seconds; on a terminal it clears the screen first, and otherwise it prints each reading below the last. `--json` prints one `mw.status/v1` document (with `--watch`, one per line) with `schema`, `mw_version`, `repository`, `factory`, `at`, `items`, and `counts`. Each item has `item`, `title`, `stage`, `status`, `phase`, `attempt`, `last_event_at`, `detail`, and `note` (why the record could not be read); `mw status <item> --json` adds `stages`. The pull request column and the turn counter of the sample are not built: the record has no pull request or turn count yet.

### `mw retry <item>` and `mw cancel <item>`

A person gives the comment commands `/mw retry` and `/mw cancel` from the command line. Both read the task record, ask GitHub who the signed-in account is and what it may do, and decide with the same function that reads the words in a comment ([0005](0005-state-and-reconcile.md#state-comment)), so the two ways never differ. The account needs write access (`MW0904`, exit `4`). Only a failed task takes either command: `retry` starts the stage again as a new attempt and starts its job again; `cancel` closes the task and removes its markers. Any other state is `MW0903`, exit `1`, and nothing is written; to stop a task that is running or waiting, comment `/mw pause`. A task with no record is `MW0902`. With `--json` stdout holds one `mw.retry/v1` or `mw.cancel/v1` document with `item`, `changed`, `status`, `stage`, and `retriggered`. A failed task has no provider run in progress, so `cancel` has none to cancel yet; cancelling the run of a task that is paused or waiting on an agent arrives with the agent adapters.

### `mw doctor`

Checks, in order, and prints one line each with `ok`, `warn`, `fail`, or `skip`, and a fix for each non-ok line. Exit `0` if no `fail`. Neutral checks: `mw` version versus lock; factory directory valid; adapters compatible; credentials found for each system; every referenced secret and variable exists; generated jobs on the running branch match the lock; each agent key is valid (an authenticated read call) and the configured model exists; which limits each agent's adapter enforces; capability table per adapter. Each adapter adds its own checks. GitHub adapters: GitHub auth (who, scopes); repository access level; Actions enabled; default `GITHUB_TOKEN` permissions; app exists, permissions match, installed on the repo; branch protection or ruleset on the default branch; push ruleset on `.github/workflows/**` (MW-S017).

```text
$ mw doctor
  ok    mw 0.1.0 matches millwright.lock
  ok    .millwright/agents valid (3 agents)
  ok    GitHub: signed in as alice via mw auth (repo, workflow, read:org)
  ok    acme/web: you have admin
  ok    app acme-web-factory installed (id 912345, installation 51234567)
  warn  app permissions: also has workflows:write, which no stage needs
        fix: remove "Workflows" in the app settings, or run `mw apply` to see the planned change
  fail  secret MW_ANTHROPIC_API_KEY missing
        fix: mw secrets set MW_ANTHROPIC_API_KEY
  ok    limits: every agent's timeout, max-turns, and budget are enforced by its adapter
  warn  main: no rule requires pull requests (MW-S009)
  ok    workflows on main match millwright.lock

2 warnings, 1 failure.
```

Every `doctor` request is a read. It never writes to a remote system, and it never prints a token or a raw response body. A setting that the credential cannot read gives a `warn` line that says why. It is never read as "not set", so a missing permission cannot hide or fake a finding.

Implemented now (roadmap slice 14): factory directory valid; GitHub auth (who, scopes, and where the credential came from); repository access level; Actions enabled, default `GITHUB_TOKEN` permission, and whether Actions may create pull requests; each referenced secret and variable exists (repository, then organization); which limits each agent's adapter enforces and which `mw` emulates; `MW-S009`, `MW-S010`, and `MW-S017`. Also built: `millwright.lock` against the running `mw` and the files, and the generated workflows against the working tree (both read local files and run offline). A difference is a `warn` that names the digests, files, or workflows and says `mw apply`; a factory that was never applied has neither file, and each check says `skip`. The app check reads the variable `MW_APP_ID` and the key secret, and asks GitHub about the app only when `MW_APP_PRIVATE_KEY` is in the environment (the key, or the path of a file that holds it): it fails for a missing id or key, a key that GitHub rejects, an app that is not installed, or a permission that the stages need and the app lacks, and warns for a permission that no stage needs. A variable that the credential cannot read is a `warn`. The key of each Cursor agent and its model are checked when the key is in the environment of the command (`MW_CURSOR_API_KEY`, or the name the agent file gives): Cursor must accept the key, and `model:` must be one it offers; without the key the line is `skip`. The key of the Claude action is not checked, because the action holds it and mw has no client for that API. The check of the workflows on the default branch is not run yet.

- `--offline` skips every check that needs the network with a `skip` line. It runs the factory and limits checks and exits `0`.
- Exit codes: `0` no `fail` line (warnings do not change it); `3` the factory is invalid, and no later check runs; `4` no credential, or GitHub rejected it; `5` GitHub failed after retries; `7` at least one `fail` line, for example a missing secret.
- `--json` prints one document. Its `schema` is `mw.doctor/v1`. Fields: `mw_version`, `repository`, `ok`, `warnings`, `failures`, `skipped` (counts), and `checks`, a list of `{id, status, summary, notes, fix, rule}`. `rule` is a lint rule id such as `MW-S009`, or `null`. A field is never changed or removed inside `v1`.

### `mw reconcile`

Built in slice 29, in part ([0005](0005-state-and-reconcile.md#reconcile) lists what it does and what is not built). It reads the tasks in flight and writes only what the table there says. Flags: `--dry-run` (print what would change and write nothing) and `--time-budget <duration>` (default `5m`, at least `1s`; the run stops reading tasks when it is spent, says so on stderr, and the next run goes on). Each change prints `#<n>: <action>, now <status> at <stage>`, where the action is `timed-out`, `restarted`, `interrupted`, or `started`, and a last line `Checked N tasks, changed M.` A task whose record is missing or cannot be read is skipped with a line on stderr. `--json` prints one `mw.reconcile/v1` document with `mw_version`, `dry_run`, `checked`, `changed` (a list of `{item, action, stage, status}`), `skipped` (a list of `{item, why}`), `stopped`, and, when the drift check ran, `drift` (`{action, issue, changes}`). After the tasks it keeps the drift task up to date and prints `Drift: N changes to restore; the drift task #M opened.` (or `updated`, `closed`); see [0005](0005-state-and-reconcile.md#drift). A drift check that cannot read the repository prints a line on stderr and does not change the exit code. Exit codes: `0`, `4` no credential, `5` GitHub failed after retries, `7` offline (`--offline`).

### `mw run stage <id>` and `mw run signal`

Run inside a job the event adapter started. The event adapter reads the triggering event from the job environment. Flags: `--item <id>` (required outside a job), `--phase <prepare|agent|collect|finish>` (which job of the stage this is; see [0004](0004-providers.md#github-actions-event-adapter)), `--local` (run from a laptop with the user's credentials, for debugging), `--dry-run` (compute and print what the stage would do; no writes). `mw run signal` also takes `--resolve`, which prints the number of the task that the event is about (an issue, or a pull request on an `mw/` branch whose body has `<!-- mw:item N -->`; the `item` input of a forwarded `workflow_dispatch`) and writes `item=N` to `$GITHUB_OUTPUT`, and does nothing else: it reads nothing from GitHub and needs no token. Without `--resolve` it reads the task record and who acted, decides, and applies the decision, and `--json` prints one `mw.run.signal/v1` document with `item`, `changed`, `retriggered`, `replies`, `status`, `stage`, `ignored`, and `command`. The login that the factory's own writes carry is `MW_FACTORY_LOGIN`, or the slug of the app's name plus `[bot]`; events that it caused are ignored. An event that cannot be read is `MW0901` and exit `2`. Log output uses the event source's conventions. GitHub Actions adapter: the event comes from `GITHUB_EVENT_PATH`; output uses groups (`::group::`), masks (`::add-mask::`) for every secret value and minted token, and a job summary in `$GITHUB_STEP_SUMMARY` that links the task, the handoff, the provider run, and every applied, staged, or rejected write.

### `mw run forward`

Built in slice 33. Run by `mw-forward.yml` in a target repository of a factory repository ([0002](0002-agent-files.md#where-the-directory-lives)). It reads the event from the job environment and sends no event data except three identifiers. Flags: `--home <owner/name>` (the home repository; required), and the same `--local` and `--dry-run` as the other `mw run` commands. A `pull_request` or `pull_request_review` event is forwarded only when its head branch starts with `mw/`. A `check_suite` is forwarded once for each of up to 5 pull requests whose head branch starts with `mw/`. An `issue_comment` is forwarded only when it is on a pull request. Every other event, and every event for another branch, is ignored with exit `0`. A forward dispatches `mw-signal.yml` in the home repository, on its default branch, with the inputs `repository`, `number`, and `event`. `--dry-run` prints what it would dispatch and writes nothing. `--json` prints one `mw.run.forward/v1` document with `home`, `dry_run`, and `forwarded` (a list of `{repository, number, event}`; empty when the event is ignored). An event that cannot be read is `MW0901` and exit `2`.

The signal job in the home repository never trusts these inputs. It checks that `repository` is one of the factory's targets, reads the pull request, its merge state, and its reviews from that repository's API, and decides from what it read. A forward for a repository that is not a target, for a pull request that is not on an `mw/` branch, or for a pull request that belongs to another target than the task's, changes nothing. See [0004](0004-providers.md#github-actions-event-adapter).

### `mw secrets`

```text
$ mw secrets set MW_ANTHROPIC_API_KEY
? Value for MW_ANTHROPIC_API_KEY (input hidden) ********
  ✓ set secret MW_ANTHROPIC_API_KEY on acme/web (Actions secret, encrypted with the repository public key)
```

`set` reads from a hidden prompt, or from stdin when stdin is not a TTY (`op read ... | mw secrets set NAME`). It never accepts the value as an argument (shell history). `list` shows referenced secrets with `exists`/`missing` and the agent files that use each one. `check` exits non-zero if any is missing.

Built in slice 19. The value is held in a buffer that is wiped when it is dropped, is encrypted before it leaves the process, and is never written to disk, to a log, or to the output; an empty value is `MW0607`. `set` takes the scope from the reference in the files: no `scope` or `scope: repo` writes a repository secret; `scope: org` writes an organization secret that is shared with this repository only, and when the secret already exists it keeps its visibility and adds this repository to a `selected` list instead of replacing it; `scope: org-all` shares it with all repositories and fails lint `MW-S014` unless a risk acceptance covers it. A name that no file refers to is set as a repository secret, with a note and a did-you-mean. A name that is not capital letters, digits, and `_`, or that starts with `GITHUB_`, is `MW0609`. A name that the files refer to with different scopes is `MW0610`, because one secret cannot be in both places; `set` stops before it reads a value. `list` and `check` read secret names only: GitHub never returns values. A reference with no scope is found among the repository's secrets and the organization secrets that the repository can read; `scope: repo` and `scope: org` look in one place. `check` prints only what is missing, and exits `7` when something is. A credential that cannot read the names (`403` or `404`) is `MW0608` and exit `4` for `list` and `check`; `mw plan` and `mw apply` say that they did not check and go on. With `--json`, `list` and `check` print one `mw.secrets.list/v1` or `mw.secrets.check/v1` document, and `set` prints `mw.secrets.set/v1` (and, as prompts are off with `--json`, the value must come on stdin). Variables are not set by `mw secrets`.

### `mw app`

Built in slice 20, except `rotate-key`, which is still a stub. The commands apply to a factory whose `identities.github` is a GitHub App (the default); with `kind: actions-token` there is no app and `show` says so.

`create` makes the factory's app from a manifest, so that the person confirms it once and never copies a key. It stops with `MW0613` and exit `2` when the factory uses an app that exists (`existing: true`), unless `--shared` is given, or when it uses the job's own token. When the variable `MW_APP_ID` and the secret `MW_APP_PRIVATE_KEY` already exist, it says so and does nothing. The owner is the repository's organization, or the signed-in account when the owner is a user; `--org` names another one. The permissions are the ones that the agent files need (`mw app show` lists them); `--shared` asks for every permission that any factory can need, because a shared app serves factories that do not exist yet. The manifest never asks for `workflows`, `secrets`, or `administration`.

By default it opens the browser at a one-shot server on `127.0.0.1`, which sends the manifest to GitHub, and waits for GitHub to send the person back with the code. `--headless` (and `--html <path>`, which writes the static page to a file) prints one address to open on any machine and asks for the code, or the whole address of the page that GitHub sends the person to; the `state` value in a pasted address must match the one of this run (`MW0611` and exit `2` when it does not, and nothing is written). A session over SSH, or a Linux machine with no display, gets the headless flow without the flag. A bare code carries no `state`, so mw says that it could not check it. GitHub converts the code once (`MW0612` when it refuses), and mw stores the id as the Actions variable `MW_APP_ID` and the key as the secret `MW_APP_PRIVATE_KEY` (an organization secret shared with this repository for `--shared`), and discards the client secret and the webhook secret. The key is never printed. `--save-key <path>` also writes it to a file that only the owner can read, with a warning; GitHub shows the key once, so this is the only copy outside the secret. Last, mw opens the installation page and asks GitHub, signing a JWT with the key, until the app is installed on the repository (the plan says "not installed" later if the person does not). `create` exits `6` when the app exists but is not installed yet. With `--json` it prints one `mw.app.create/v1` document.

`show` prints the app id, whether the key secret exists, the installation, and each permission that the files need next to the one that the app holds. GitHub never returns the key, so mw asks GitHub about the app only when the environment variable `MW_APP_PRIVATE_KEY` holds the key (a PEM, or the path of a PEM file); without it, `show` says "not checked" and the plan shows no app rows beyond what it can read. It exits `7` when something is missing, unknown, or not covered. With `--json` it prints one `mw.app.show/v1` document.

In `mw plan`, a managed app that is not set up is a `blocked` row with the command `mw app create`, and `mw apply` stops before the steps that need it. An existing or shared app that is not set up, whose key GitHub rejects, that is not installed, or that lacks a permission is a `manual` row: mw never changes an app that it did not create, and it never changes a shared one.

### `mw destroy`

Plans the deletion of every resource in the inventory and every generated file, prints it, and requires typing the factory name (or `--yes`). It never deletes resources without an ownership marker or inventory entry, and it never deletes the agent files: they are the team's source, not generated output. Bot identities are deleted only if mw created them. GitHub adapter: GitHub requires deleting an app in the browser, so mw opens the settings page and waits.

## Errors

Every error has:

1. A stable code. `MW0xxx` for agent files and usage (`MW000x` is reserved for usage and command errors: `MW0001` unknown code, `MW0002` command not yet implemented, `MW0003` internal error), `MW1xxx` for project tool, repository, and event adapters, `MW2xxx` for agent adapters, `MW-Sxxx` for security lint.
2. A one-line summary in plain words: what went wrong, not what the code was doing.
3. Where: a source snippet with a span in the right file for agent-file errors; the resource address and API call for remote errors.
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
- Name the thing: the file, key, label, secret, agent, item. Never "an error occurred".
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
| `3` | Factory directory invalid (`validate` errors, or another command found it invalid). |
| `4` | Authentication or permission problem. |
| `5` | Remote error (any adapter's system) after retries. |
| `6` | Apply incomplete. Safe to rerun. |
| `7` | Blocked by a missing prerequisite (secret, installation, manual provider step). |
| `8` | `plan --exit-code` only: there are changes. |
| `9` | Saved plan is stale (`apply --plan`). |
| `130` | Interrupted (Ctrl-C). |

`mw run stage` exits `0` when the stage ran and recorded an outcome, including `failed` outcomes, because the failure is reported on the task, not as a failed job. It exits non-zero only when mw itself could not do its job (auth, API outage, bug), so a failed job always means "mw needs attention", not "the agent's code was bad".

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
  "graph_digest": "sha256:e41b...",
  "observed_at": "2026-12-02T00:40:12Z",
  "graph_changed": false,
  "authority_changes": [
    { "agent": "coder", "path": "limits.budget", "before": "8usd", "after": "12usd",
      "location": { "path": ".millwright/agents/coder.md", "line": 14, "column": 3 } },
    { "agent": "reviewer", "path": "outputs.add-labels", "before": null,
      "after": { "max": 1, "labels": ["needs-tests"] } }
  ],
  "changes": [
    {
      "address": "github-issues.label.needs-tests",
      "action": "create",
      "reason": "config",
      "fields": [{ "path": "name", "before": null, "after": "needs-tests" }]
    },
    {
      "address": "github.secret.MW_ANTHROPIC_API_KEY",
      "action": "blocked",
      "reason": "missing_secret",
      "help": ["mw secrets set MW_ANTHROPIC_API_KEY"]
    }
  ],
  "summary": { "create": 1, "update": 2, "delete": 0, "adopt": 0, "blocked": 1, "manual": 0 },
  "diagnostics": []
}
```

Apply event stream, one line each:

```json
{"schema":"mw.apply.event/v1","event":"step_started","address":"github-issues.label.needs-tests","action":"create"}
{"schema":"mw.apply.event/v1","event":"step_finished","address":"github-issues.label.needs-tests","action":"create","ok":true,"ms":212}
{"schema":"mw.apply.event/v1","event":"finished","ok":true,"applied":4,"remaining":0}
```

## Interactivity and terminal crates

| Need | Choice | Notes |
| --- | --- | --- |
| Argument parsing, help, completions | `clap` (derive) + `clap_complete` | Standard. Help text is reviewed like UI copy. |
| Wizard prompts | `cliclack` | Gives the guided, step-by-step look of `init`. `inquire` has more prompt types and more users and was considered; cliclack covers every prompt the wizard needs. |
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
