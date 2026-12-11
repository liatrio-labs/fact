# 0008: Platform guardrails: policy as code

- Status: Decided (Option A, policy as code). Audit is a complement.
- Applies to: v0.1 ships policy evaluation with a small, closed rule set (see [What v0.1 does](#what-v01-does-and-does-not-do)). `fact audit` and further rules come after v0.1 (see the [roadmap](../roadmap.md#next-after-v01)).

## Decision

A platform team writes an **org policy file**. fact evaluates every factory against it, and the platform team makes that evaluation a required check, so a factory that breaks the policy cannot merge. App teams keep full ownership of their agent files; the policy only constrains them. A read-only **`fact audit`** reports, across many repositories, which factories break the policy or never run the check.

Options considered and not chosen:

| Option | Why not chosen |
| --- | --- |
| B: Base factories (blueprints) with `extends` | Mixes reuse and control in one mechanism; inheritance across two directories is hard to predict; teams that fork a blueprint lose governance. Reuse may come later through `imports:` (roadmap), whose layers may only tighten settings. |
| C: Both policy and blueprints | Two mechanisms to build and debug before either is proven with users. |
| D: Platform-native controls only | Human review does not scale, and cannot express rules such as "models must be in this list". Platform-native controls are still how the policy is enforced (below). |
| A2: Rego or CEL instead of a small declarative format | Harder for app developers to read, and a large dependency. Revisit only if real policies need expressions. |

## Constraint that shapes the design

There is no fact server. Every check fact runs, it runs on a machine the app team controls: a laptop or the team's own job runner. An app team with admin rights can edit its generated jobs, skip `fact validate`, or pin an older `fact`. So:

> A check inside `fact` is advisory unless something the team's code host, project tool, or event source enforces depends on it.

The policy is therefore enforced by a check that the platform team owns and the code host requires (see [Enforcement](#enforcement)). Checks in the team's own `fact validate`, `fact plan`, and `fact run` give fast feedback and defense in depth, not enforcement.

## The policy file

One Markdown file with YAML frontmatter, the same format family as agent files and parsed by the same code. The frontmatter holds the rules; the body explains them to app teams, and diagnostics link to it. Unknown keys are errors. The schema is `schema/v1/policy.json`, generated like the agent file schemas.

```markdown
---
version: 1
name: acme-baseline
fact-version: ">=0.1.0, <0.3.0"
applies-to:
  repos: ["acme/*"]
  exclude: ["acme/sandbox-*"]
  custom-properties: { tier: [production, internal] }   # GitHub adapter selector
rules:
  - id: providers
    field: agent.provider
    in: [cursor, claude-code-action]
  - id: models
    field: agent.model
    in: [composer-2, sonnet, opus]
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
  - id: daily-budget-cap
    field: factory.limits.budget-per-day
    at-most: 200usd
    mode: warn                       # report only, until the date below
    enforce-from: 2027-03-01
  - id: human-merge
    field: graph.approval-after-open-pr
    equals: true
waivers:
  - rule: budget-cap
    repo: acme/data-pipeline
    agent: researcher                # optional: one agent file only
    reason: "Long literature runs. Reviewed with #platform on 2026-11-20."
    expires: 2027-02-01
---
Acme's baseline for factories on production and internal repositories.

**providers / models:** only vendors with a signed data agreement. Ask #platform to add one.
**human-merge:** every pull request a factory opens needs a person's approval before the task is done.
**waivers:** open a pull request against this file. #platform approves it by merging it.
```

| Key | Description |
| --- | --- |
| `version` | Policy format major version. |
| `name` | `^[a-z][a-z0-9-]{0,31}$`. Shown in every diagnostic. |
| `fact-version` | Optional. A [semver](https://semver.org/) requirement, with the same syntax as Cargo version requirements (`>=0.1.0, <0.3.0`). See [Required `fact` version](#required-fact-version). |
| `applies-to` | Which factories the policy covers. `repos` and `exclude` are `owner/name` globs on the repository that holds the factory directory and on every repository the factory targets. Adapter selectors (on GitHub, repository `custom-properties`) narrow it further. Omitted: every factory under the policy's owner. |
| `rules` | A list of rules. Each has a unique `id`, one `field`, one operator, and optionally `mode` and `enforce-from`. |
| `waivers` | Exceptions to a rule, approved by the platform team. See [Waivers](#waivers). |

Operators (exactly one per rule):

| Operator | Meaning |
| --- | --- |
| `equals` | The value equals this scalar. |
| `in` / `not-in` | The value (or each element of a set-valued field) is in, or not in, this list. |
| `at-most` / `at-least` | Ordered comparison. Works on integers, durations, amounts, and ordered enums such as roles (`triage` < `write` < `maintain` < `admin`). A limit of `none` fails `at-most`. |
| `required` | `true`: the field must be set (after inheritance). |

`mode` is `enforce` (default) or `warn`. A rule with `enforce-from: <date>` is a warning before that date and enforced from it. This is how a platform team rolls a stricter rule out across many repositories without breaking them all on one day.

### Fields

Rules see **effective** values, after `_factory.md` defaults and profiles are merged into each agent file ([inheritance](0002-agent-files.md#inheritance)). A team cannot pass a rule by moving a setting between files.

| Prefix | Evaluated | v0.1 fields |
| --- | --- | --- |
| `agent.` | On every agent file | `agent.provider`, `agent.model`, `agent.limits.budget` |
| `factory.` | Once, on the effective `_factory.md` settings | `factory.limits.budget-per-day` |
| `graph.` | On the inferred flow graph | `graph.approval-after-open-pr`: every path through an agent with `open-pr` reaches an approval gate before `done`. This is the "required human merge" rule. |

Those three groups are the whole v0.1 set: allowed providers and models, required human merge, and budget caps. A field that is not set fails `in`, `equals`, `at-most`, and `at-least`, so a rule on `agent.model` also catches an agent file that leaves the model to the provider's default.

The list of fields is closed and versioned with the policy format, like agent file keys. An unknown field is an error in the policy file (`MW0503`), not a silent pass. Other candidate rules are on the [roadmap](../roadmap.md#next-after-v01) and need a design note each:

- minimum intake permission (`factory.project-tool.intake.require-permission`);
- allowed and banned output kinds, and output counts (`agent.outputs`);
- banned `run` hooks (`agent.hooks.run`);
- `lint.as-errors` and `lint.no-accept`, to raise lint severity and forbid risk acceptances;
- factory limits other than the daily budget (`max-runs-per-day`) and `graph.max-chain-length`;
- requiring the shared org-wide app and checking its permissions;
- the identity kind (`factory.identities.github.kind`) and the allowed target repositories.

### Required `fact` version

`fact-version` is a version requirement. fact checks it against the running `fact` and against `[fact].version` in `fact.lock`, which is the version the generated jobs install ([0002](0002-agent-files.md#factlock)). If either is outside the range, `fact validate`, `fact plan`, and `fact apply` fail with `MW0506`, and the required check fails. `fact run` fails the stage with reason `policy` when the job's `fact` is outside the range. The policy file itself is parsed by a policy-aware `fact`: a policy format version that the running `fact` does not know is `MW0501`, and the help text tells the person to upgrade.

### Waivers

A waiver excuses one rule for one repository, or for one agent file in it. The platform team approves exceptions, and the approval is a change to the policy file, so it goes through the same required review as every other policy change (CODEOWNERS, below).

| Key | Description |
| --- | --- |
| `rule` | Id of the rule to waive. Required. An unknown id is `MW0501`. |
| `repo` | `owner/name` of the repository that holds the factory. Required. No globs, so a waiver cannot quietly grow to cover new repositories. |
| `agent` | Optional. The agent file `name`. Omitted: the waiver covers the rule for every agent file in that repository. |
| `reason` | Required, non-empty text. Why the exception is needed and who agreed. |
| `expires` | Required date (`YYYY-MM-DD`). |

- A waiver without a `reason` (missing, empty, or only whitespace) makes the policy file invalid: `MW0505`. Everything that reads the file fails, so a reasonless waiver cannot merge past the required check.
- An expired waiver is not honored. The covered rule is checked again, and fact reports `MW0504` on the waiver (error, with the policy file and line) in addition to any violation that the rule now finds. A waiver is expired on the day after its `expires` date, in UTC.
- Waivers live only in the policy file. A factory cannot waive a policy rule: `security.accept` in `_factory.md` accepts lint findings and has no effect on policy rules, and `--ignore-policy` leaves the required check failing.
- `fact plan` lists each waiver that applies to the factory, with its reason and expiry, so reviewers see what is excused. `fact audit` reports waivers per repository and those that expire soon.

### The policy is a floor

The policy sets the minimum, and a factory may only tighten it. A factory may set a lower budget, a narrower provider list, a stricter approval, or more limits than the policy requires. Nothing in a factory loosens a rule: policies are not layered, `_factory.md` has no key that overrides a rule, and only a waiver in the policy file lowers the floor.

This matters most with a shared GitHub App and OIDC broker ([0010](0010-github-identity-broker.md#deployment-and-self-hosted-setup)). Every factory in the organization mints tokens from the same app, so the platform team's policy is the one control they all share. For every factory that uses the shared app and that the policy covers (see `applies-to`), the policy applies as the floor, whatever that factory's own settings say. A factory the policy does not cover has no floor from it; narrow `applies-to` with care, and use `fact audit` to find factories on the shared app that fall outside it. A factory on the shared app still narrows each token to one repository and the permissions its job needs, so a factory's own settings can only make its tokens narrower than the app allows, never wider.

## Where the policy lives

The policy lives in a repository the platform team controls. The code host adapter defines the default location:

- **GitHub:** `fact/policy.md` on the default branch of the owner's `.github` repository, for example `acme/.github/fact/policy.md`. The `.github` repository is where organizations already keep shared community files and workflow templates.

`fact validate`, `fact plan`, and `fact apply` look for the policy at that location automatically, or at `--policy <repo>//<path>[@ref]` (or a local file path). fact caches the file by commit, so `--offline` and a short outage still evaluate the last policy it read; with no cache, `MW0502` applies. If no file exists there, no policy applies. If a file exists but the person running fact cannot read it, fact warns locally and continues; the required check (which can read it) still applies.

Policies are not inherited or layered in v1: a factory is covered by at most one policy file, its owner's. A policy cannot set or change any factory setting. It only accepts or rejects.

## Evaluation

- `fact validate` evaluates the policy as layer 8, after security lint ([validation layers](0002-agent-files.md#validation-layers)). Violations are diagnostics in the normal format, with the agent file and line of the effective value, the policy name and rule id, and a link to the policy body:

```text
error[MW0500]: coder breaks policy rule acme-baseline/budget-cap
  --> .fact/agents/coder.md:15:46
   |
15 | limits: { timeout: 45m, max-turns: 60, budget: 12usd, cooldown: 5m }
   |                                              ^^^^^ at most 10usd allowed
   |
   = note: `agent.limits.budget` is 12usd
   = note: policy acme/.github/fact/policy.md
   = help: change the setting, or ask the policy owner for a waiver (see the policy's notes)
   = help: for the long form, run `fact explain MW0500`
```

The label underlines the key and its value. When the value is a built-in default or is not set, the label points at the opening line of the file.

### How `fact validate` applies the policy

- **Where the policy comes from.** `--policy <file>` reads a local file, relative to `-C`. `--policy <owner>/<name>//<path>[@ref]` names a file in a repository. With neither flag, fact reads the default location of the owner of the home repository. The home repository is `--repo <owner>/<name>`, else the `origin` remote of the git checkout that holds the factory directory, when that remote is on `github.com`.
- **One fetch, then the cache.** A remote file is read once and written to the cache, keyed by repository, path, and ref, with its commit. The cache directory is `FACT_CACHE_DIR`, else `$XDG_CACHE_HOME/fact`, else `~/.cache/fact`. A file that is gone removes its cache entry, and no policy applies. A failed read, or `--offline`, uses the cache. With no cache, fact reports `MW0502` as a warning and continues. `--strict` makes that warning fail: fact shows it as an error, counts it as an error, and exits 3.
- **A build with no code host client.** Until the code host adapter ships its client, the default location is skipped silently when nothing is cached, and a named remote file with nothing cached is `MW0502`. Local files and the cache work in every build.
- **When it runs.** Layer 8 runs only when layers 1 to 7 find no errors, because it tests effective settings. The JSON report says `skipped` in that case.
- **Coverage.** A policy covers the factory when `applies-to` selects the home repository. A policy file read with `--policy <file>` that has no `applies-to.repos` covers every repository. `applies-to.custom-properties` is not evaluated locally: a policy that lists them covers the factory, and the required check on the code host is where they narrow it. A policy that does not cover the factory adds no rule or version findings. Its file is still checked, so a reasonless waiver (`MW0505`) fails every reader.
- **The `graph.approval-after-open-pr` rule** holds for an agent that proposes `open-pr` when the task cannot end `done` after that stage without passing a human gate. The gate is `wait-for: pr-merged` or `wait-for: pr-approval`, on the opening stage (after it) or on any later stage on the path (before or after it). A `command` gate does not count.
- **JSON.** `fact validate --json` adds a `policy` object: `status` (`none`, `ignored`, `applied`, `not-covered`, `unreadable`, `invalid`, or `skipped`), and when a file was read, `name`, `source`, `commit` (for a cached or fetched file), and the honored `waivers` with their reasons and expiry dates.
- **`--ignore-policy`** skips the layer and prints a line on stderr. It does not change what the required check does.
- **A `#` in YAML starts a comment** when it follows a space. Quote a `reason` that contains `#platform` or a similar tag, as the example above does.

- `fact plan` shows a "Policy" section with the policy name, digest, applied waivers, and any warnings or violations. `fact apply` refuses to apply a factory with policy errors unless `--ignore-policy` is passed; that flag is printed in the plan output and recorded in the lock, and the required check still fails.
- `fact.lock` records the policy's location and digest in a `[policy]` table. `fact plan` reports when the policy changed since the last apply.
- `fact run` re-evaluates the policy recorded in the lock before each stage and fails the stage with reason `policy` on a violation. This catches a factory that was changed without `apply`; it is defense in depth, not enforcement. The re-check runs in the `prepare` job, before `hooks.before` and the factory limits. It skips a lock with no `[policy]` table, one that records `ignored`, and a policy it cannot read: the token of a job reaches only the factory repository, so a policy in another repository is read from the cache or not at all. The summary of the stage starts with `policy:` and names each broken rule.

Error codes `MW0500` to `MW0509` are reserved for policy:

| Code | Meaning |
| --- | --- |
| `MW0500` | A rule is violated. |
| `MW0501` | The policy file is invalid (shape, unknown waiver rule id, unknown policy format version). |
| `MW0502` | The policy file is unreadable. |
| `MW0503` | Unknown rule field. |
| `MW0504` | A waiver is expired. |
| `MW0505` | A waiver has no reason. |
| `MW0506` | The `fact` version is outside `fact-version`. |

## Enforcement

The policy is binding only where the code host or event source requires a check that the platform team owns. Each adapter documents its enforcement points.

**GitHub.** The platform team adds an organization **ruleset** that requires a platform-owned workflow to pass before merging to the default branch, targeted at repositories by name or custom property. That workflow runs `fact validate --policy <org>/.github//fact/policy.md --strict` on any pull request that touches a factory directory or `.github/workflows/fact-*`. Because the workflow file lives in the platform repository, an app team cannot edit it. Supporting controls the platform team already operates:

- **CODEOWNERS** with the platform team as required reviewers of the policy file in the `.github` repository.
- **Organization secrets** shared only with selected repositories, so only covered repositories get agent provider keys.
- **GitHub App installation** control: org owners decide where the factory app and vendor apps may be installed. Self-hosting the broker with an org-owned GitHub App ([0010](0010-github-identity-broker.md#deployment-and-self-hosted-setup)) puts the app's maximum permissions under the platform team's control too.
- Org-level **Actions policies**: allowed actions, required SHA pinning, runner groups.

## Audit

`fact audit --org <owner>` is read-only. It lists repositories that contain a factory directory or `fact-*` workflows, evaluates each factory against the policy at its default branch, and reports:

- violations and warnings per factory and rule;
- factories with a stale lock, or a lock that records `--ignore-policy`;
- covered repositories where the required check is missing;
- the `fact` version each factory runs.

It runs on a schedule in a platform repository with a read-only token and, with `--open-issues`, opens or updates one issue per factory in the platform repository. It finds problems after the fact; the required check prevents them. Use both.

## Open questions

None. Q-GR-1 (first rule set), Q-GR-5 (`fact` version range), Q-GR-6 (waivers), and Q-GR-7 (shared app floor) are decided; see the [roadmap](../roadmap.md#decided). Q-GR-2 to Q-GR-4 do not apply under policy as code. The one open question in the docs is [Q-VENDOR-WORKFLOWS](../roadmap.md#open-questions).

## What v0.1 does and does not do

v0.1 does:

- Parse and validate policy files (`schema/v1/policy.json`, `MW0500` to `MW0506`), with the three rule groups, `fact-version`, `mode` and `enforce-from`, and waivers.
- Evaluate the policy in `fact validate` (layer 8), show it in `fact plan`, and record it in the `[policy]` table of `fact.lock`.
- Support `fact validate --policy <repo>//<path>[@ref]` and `--ignore-policy`, which is how the platform-owned required workflow calls fact.
- Re-check the policy in `fact run`.

Slice 22 builds the file format, the evaluation, `fact validate` (layer 8), the `[policy]` lock table, the `Policy` section and flags in `fact plan`, and policy refusal and `--ignore-policy` lock recording in `fact apply`. The run-time re-check is part of `fact run stage` (slice 24).

v0.1 does not:

- Ship `fact audit` (after v0.1).
- Support the other candidate rules above.
- Read policies from anywhere but the owner's `.github` repository or `--policy`.
- Reserve the `extends` key. A factory that uses it gets the normal unknown-key error.

Lint rules and error codes have stable ids so later rules can refer to them.
