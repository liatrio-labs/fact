# 0008: Platform guardrails: policy as code

- Status: Decided (Option A, policy as code). Audit is a complement.
- Applies to: after v0.1 (see the [roadmap](../roadmap.md#next-after-v01)). v0.1 reserves the CLI flag and lock table below so nothing has to change shape later.

## Decision

A platform team writes an **org policy file**. mw evaluates every factory against it, and the platform team makes that evaluation a required check, so a factory that breaks the policy cannot merge. App teams keep full ownership of their agent files; the policy only constrains them. A read-only **`mw audit`** reports, across many repositories, which factories break the policy or never run the check.

Options considered and not chosen:

| Option | Why not chosen |
| --- | --- |
| B: Base factories (blueprints) with `extends` | Mixes reuse and control in one mechanism; inheritance across two directories is hard to predict; teams that fork a blueprint lose governance. Reuse may come later through `imports:` (roadmap), whose layers may only tighten settings. |
| C: Both policy and blueprints | Two mechanisms to build and debug before either is proven with users. |
| D: Platform-native controls only | Human review does not scale, and cannot express rules such as "models must be in this list". Platform-native controls are still how the policy is enforced (below). |
| A2: Rego or CEL instead of a small declarative format | Harder for app developers to read, and a large dependency. Revisit only if real policies need expressions. |

## Constraint that shapes the design

There is no millwright server. Every check mw runs, it runs on a machine the app team controls: a laptop or the team's own job runner. An app team with admin rights can edit its generated jobs, skip `mw validate`, or pin an older `mw`. So:

> A check inside `mw` is advisory unless something the team's code host, tracker, or event source enforces depends on it.

The policy is therefore enforced by a check that the platform team owns and the code host requires (see [Enforcement](#enforcement)). Checks in the team's own `mw validate`, `mw plan`, and `mw run` give fast feedback and defense in depth, not enforcement.

## The policy file

One Markdown file with YAML frontmatter, the same format family as agent files and parsed by the same code. The frontmatter holds the rules; the body explains them to app teams, and diagnostics link to it. Unknown keys are errors. The schema is `schema/v1/policy.json`, generated like the agent file schemas.

```markdown
---
version: 1
name: acme-baseline
applies-to:
  repos: ["acme/*"]
  exclude: ["acme/sandbox-*"]
  custom-properties: { tier: [production, internal] }   # GitHub adapter selector
lint:
  as-errors: [MW-S001, MW-S004, MW-S009]                # these findings fail validate
  no-accept: [MW-S001]                                   # risk acceptances for these are not allowed
rules:
  - id: providers
    field: agent.provider
    in: [cursor, claude-code-action]
  - id: models
    field: agent.model
    in: [composer-2, sonnet, opus]
  - id: no-label-writes
    field: agent.outputs
    not-in: [add-labels]
  - id: one-pr
    field: agent.outputs.open-pr.max
    at-most: 1
  - id: no-run-hooks
    field: agent.hooks.run
    equals: false
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
  - id: intake-permission
    field: factory.coordination.intake.require-permission
    at-least: write
  - id: human-merge
    field: graph.approval-after-open-pr
    equals: true
  - id: daily-runs
    field: factory.limits.max-runs-per-day
    at-most: 100
    mode: warn                       # report only, until the date below
    enforce-from: 2027-03-01
---
Acme's baseline for factories on production and internal repositories.

**providers / models:** only vendors with a signed data agreement. Ask #platform to add one.
**human-merge:** every pull request a factory opens needs a person's approval before the task is done.
```

| Key | Description |
| --- | --- |
| `version` | Policy format major version. |
| `name` | `^[a-z][a-z0-9-]{0,31}$`. Shown in every diagnostic. |
| `applies-to` | Which factories the policy covers. `repos` and `exclude` are `owner/name` globs on the repository that holds the factory directory and on every repository the factory targets. Adapter selectors (on GitHub, repository `custom-properties`) narrow it further. Omitted: every factory under the policy's owner. |
| `lint.as-errors` | Lint rule ids whose findings are errors for covered factories, whatever their default severity. |
| `lint.no-accept` | Lint rule ids that a factory may not accept in `security.accept`. |
| `rules` | A list of rules. Each has a unique `id`, one `field`, one operator, and optionally `mode` and `enforce-from`. |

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

| Prefix | Evaluated | Examples |
| --- | --- | --- |
| `factory.` | Once, on the effective `_factory.md` settings | `factory.coordination.intake.require-permission`, `factory.limits.budget-per-day`, `factory.identities.github.kind`, `factory.repository.repos` |
| `agent.` | On every agent file | `agent.provider`, `agent.model`, `agent.tools`, `agent.outputs` (the set of output kinds), `agent.outputs.<kind>.max`, `agent.limits.<name>`, `agent.approval.before`, `agent.hooks.run` (true when any hook uses `run`), `agent.adapter.mode` |
| `graph.` | On the inferred flow graph | `graph.approval-after-open-pr` (every path through an agent with `open-pr` reaches an approval gate before `done`), `graph.max-chain-length`, `graph.cycles-without-limits` |

The list of fields is closed and versioned with the policy format, like agent file keys. An unknown field is an error in the policy file, not a silent pass.

## Where the policy lives

The policy lives in a repository the platform team controls. The code host adapter defines the default location:

- **GitHub:** `millwright/policy.md` on the default branch of the owner's `.github` repository, for example `acme/.github/millwright/policy.md`. The `.github` repository is where organizations already keep shared community files and workflow templates.

`mw validate`, `mw plan`, and `mw apply` look for the policy at that location automatically, or at `--policy <repo>//<path>[@ref]`. If no file exists there, no policy applies. If a file exists but the person running mw cannot read it, mw warns locally and continues; the required check (which can read it) still applies.

Policies are not inherited or layered in v1: a factory is covered by at most one policy file, its owner's. A policy cannot set or change any factory setting. It only accepts or rejects.

## Evaluation

- `mw validate` evaluates the policy as layer 8, after security lint ([validation layers](0002-agent-files.md#validation-layers)). Violations are diagnostics in the normal format, with the agent file and line of the effective value, the policy name and rule id, and a link to the policy body:

```text
error[MW0500]: coder breaks policy rule acme-baseline/budget-cap
  --> .millwright/agents/coder.md:15:46
   |
15 | limits: { timeout: 45m, max-turns: 60, budget: 12usd, cooldown: 5m }
   |                                              ^^^^^ at most 10usd allowed
   |
   = note: policy acme/.github/millwright/policy.md@3f2a91c
   = help: lower the budget, or ask the policy owner (see the policy's notes)
   = see: mw explain MW0500
```

- `mw plan` shows a "Policy" section with the policy name, digest, and any warnings or violations. `mw apply` refuses to apply a factory with policy errors unless `--ignore-policy` is passed; that flag is printed in the plan output and recorded in the lock, and the required check still fails.
- `millwright.lock` records the policy's location and digest in a `[policy]` table. `mw plan` reports when the policy changed since the last apply.
- `mw run` re-evaluates the policy recorded in the lock before each stage and fails the stage with reason `policy` on a violation. This catches a factory that was changed without `apply`; it is defense in depth, not enforcement.

Error codes `MW0500` to `MW0509` are reserved for policy. The first four: `MW0500` rule violated, `MW0501` policy file invalid, `MW0502` policy unreadable, `MW0503` unknown rule field.

## Enforcement

The policy is binding only where the code host or event source requires a check that the platform team owns. Each adapter documents its enforcement points.

**GitHub.** The platform team adds an organization **ruleset** that requires a platform-owned workflow to pass before merging to the default branch, targeted at repositories by name or custom property. That workflow runs `mw validate --policy <org>/.github//millwright/policy.md --strict` on any pull request that touches a factory directory or `.github/workflows/mw-*`. Because the workflow file lives in the platform repository, an app team cannot edit it. Supporting controls the platform team already operates:

- **CODEOWNERS** with the platform team as required reviewers of the policy file in the `.github` repository.
- **Organization secrets** shared only with selected repositories, so only covered repositories get agent provider keys.
- **GitHub App installation** control: org owners decide where the factory app and vendor apps may be installed. A shared org-wide factory app ([0006](0006-identity-and-secrets.md#shared-org-wide-app)) puts the app's maximum permissions under the platform team's control too.
- Org-level **Actions policies**: allowed actions, required SHA pinning, runner groups.

## Audit

`mw audit --org <owner>` is read-only. It lists repositories that contain a factory directory or `mw-*` workflows, evaluates each factory against the policy at its default branch, and reports:

- violations and warnings per factory and rule;
- factories with a stale lock, or a lock that records `--ignore-policy`;
- covered repositories where the required check is missing;
- the `mw` version each factory runs.

It runs on a schedule in a platform repository with a read-only token and, with `--open-issues`, opens or updates one issue per factory in the platform repository. It finds problems after the fact; the required check prevents them. Use both.

## Open questions

Option A makes Q-GR-2 (onboarding or control first), Q-GR-3 (`extends` override rules), and Q-GR-4 (platform-owned prompts) moot: there are no blueprints, and a policy cannot ship prompts. They are listed as decided in the [roadmap](../roadmap.md#decided). These remain open:

- **OPEN (Q-GR-1):** Which rules do real platform teams ask for first? The fields above are a candidate list: allowed providers and models, required human approval after a pull request, minimum intake permission, budget caps, banned risk acceptances, required lint rules. Interview at least three platform teams before building the first set.
- **OPEN (Q-GR-5):** Should a policy be able to require a range of `mw` versions?
- **OPEN (Q-GR-6):** How do exceptions work (a team needs one rule waived for one agent file)? Who approves, and where is the approval recorded: in the policy file, or in the factory as an `allow:` waiver (roadmap) that the policy permits?
- **OPEN (Q-GR-7):** With a shared org-wide factory app now supported, should a policy be able to require it (for example `factory.identities.github.shared: true`), and how does the policy check that the app's permissions are the ones the platform team approved?

## What v0.1 does to keep the design open

- `mw validate --policy <path>` is reserved and rejected in v0.1 with "not yet supported; see 0008".
- `millwright.lock` reserves a `[policy]` table.
- Lint rules and error codes have stable ids so policies can refer to them.
- The `extends` key is not reserved. A factory that uses it gets the normal unknown-key error.
