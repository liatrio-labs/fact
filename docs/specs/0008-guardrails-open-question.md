# 0008: Platform guardrails (OPEN)

- Status: **OPEN**. This document lists options and trade-offs. It does not decide.
- Applies to: after v0.1. v0.1 ships no guardrail mechanism beyond the per-repository lint in [0007](0007-security.md).

## The question

The primary user is an app team that owns its factory. Platform teams also need to set limits across many repositories: which agent providers are allowed, which models, minimum intake permission, a required human approval before merge, banned `run:` hooks, budget caps, required security rules, banned risk acceptances. How should a platform team express and enforce those limits, given that millwright has **no control plane**?

## Constraint that shapes every option

There is no millwright server. Every check mw runs, it runs on a machine the app team controls: a laptop or the team's own job runner. An app team with admin rights on its systems can edit the generated jobs, skip `mw validate`, or pin an older `mw`. So:

> A check inside `mw` is advisory unless something the team's code host, tracker, or event source enforces depends on it.

Enforcement points differ per system. Each adapter should document the ones its system offers. For the first-release GitHub adapters, the enforcement points that exist without a server are:

- Organization **rulesets** that require a status check, or require a **workflow** to pass, before merging to the default branch.
- **CODEOWNERS** with required review from a platform team on factory files.
- **Organization secrets** shared only with selected repositories (the platform controls which repositories get provider keys at all).
- **GitHub App installation** control: org owners decide where the factory app or vendor apps can be installed.
- Org-level **Actions policies**: allowed actions, required SHA pinning, runner groups.
- **Repository custom properties** to target rulesets at classes of repositories.

## Options

### Option A: Policy as code

A platform team publishes a policy file in a central repository (for example `acme/.github/millwright-policy.yaml`). `mw validate` and `mw plan` fetch it (by repository and pinned ref in `millwright.lock`) and evaluate the factory against it. Violations are errors with the same diagnostic format as lint findings.

Rules target frontmatter fields, as effective values after inheritance, and properties of the inferred graph:

```yaml
# acme/.github/millwright-policy.yaml (illustrative)
version: 1
applies-to: { custom-property: { tier: [production] } }
require:
  factory.coordination.intake.require-permission: { at-least: write }
  graph.approval-before-done-after-pr: true       # some approval gate on every path after a pull request
  lint-rules-as-errors: [MW-S001, MW-S004, MW-S009]
allow:
  agent.provider: [cursor, claude-code-action]
  agent.model: { cursor: [composer-2], claude-code-action: [sonnet, opus] }
  agent.outputs: [comment, open-pr, review]       # no add-labels anywhere
  agent.hooks.run: false                          # no arbitrary commands in hooks
deny:
  risk-acceptance: [MW-S001]
limits:
  agent.limits.budget: { at-most: 10usd }
  agent.outputs.open-pr.max: { at-most: 1 }
  factory.limits.max-runs-per-day: { at-most: 100 }
```

Enforcement: an org ruleset requires a workflow (owned by the platform team, not generated per repository) that runs `mw validate --policy` on PRs touching factory files.

| For | Against |
| --- | --- |
| App teams keep full ownership of their agent files; policy only constrains. | A new language to design, version, and document (expressions, targeting, exceptions). |
| Clear separation of concerns: platform says "what must hold", teams say "what we want". | Policy evolution can break many repositories at once; needs dry-run and rollout. |
| Maps well to existing GitHub enforcement (required workflows). | Does not help teams start: they still write a factory from scratch. |
| Same model as Conftest/OPA, safe-settings override validators. | Fetching a remote policy adds a network dependency to `validate` (cacheable, pinned). |

Sub-option A2: write policies in an existing policy language (Rego, CEL) instead of a bespoke YAML. More expressive, but heavier for app developers to read, and adds a large dependency.

### Option B: Base factories (blueprints)

A platform team publishes versioned blueprints. A blueprint is a factory directory: a base `_factory.md` (tracker connection, profiles, defaults, limits) and, optionally, agent files. A team's `_factory.md` extends it with `extends:` (reserved in format v1).

```markdown
---
# .millwright/agents/_factory.md in the app repository
version: 1
name: acme-web
extends: github:acme/factory-blueprints//standard@v2.3.0   # pinned in millwright.lock with a digest
profiles:
  cursor:
    model: composer-2      # allowed override
---
```

Inheritance follows the same merge rules as `_factory.md` defaults ([0002](0002-agent-files.md#inheritance)): the blueprint's `_factory.md` applies first, then the team's. A blueprint agent file is part of the team's factory unless the team's directory has a file with the same id, which overrides the blueprint file's frontmatter key by key and replaces its body, but only where the blueprint allows:

```markdown
---
# blueprint: _factory.md (illustrative)
version: 1
blueprint:
  name: standard
  final: [coordination.intake.require-permission, security, "reviewer.approval"]
  overridable: ["*.model", "*.timeout", "*.body"]
---
```

Enforcement: the lockfile pins blueprint version and digest; a required workflow checks that the factory still extends an approved blueprint and that `final` fields are untouched.

| For | Against |
| --- | --- |
| Great onboarding: `mw init --blueprint acme/standard` gives a working, compliant factory. | Inheritance across two directories is hard to make predictable (which file wins, partial frontmatter overrides, prompt bodies that drift from the base). |
| Upgrades are explicit: bump the version, review the plan. | Teams that need a slightly different pipeline fork the blueprint, and governance is lost. |
| Reuse of agent files and prompts across teams. | Mixes two jobs (reuse and control) in one mechanism; a change made for reuse can loosen control. |
| Familiar from Terraform modules, reusable workflows, devcontainer features. | `final` fields are still only advisory unless a required check verifies them. |

### Option C: Both

Blueprints for reuse; policy for control. A blueprint must satisfy the policy for the repositories it targets, and so must every factory, whether or not it uses a blueprint.

| For | Against |
| --- | --- |
| Each mechanism does one job; neither needs to be as expressive alone. | Two mechanisms to build, document, and debug ("is this error from the blueprint or the policy?"). |
| Teams can leave the blueprint and still be governed. | Highest cost; risk of building both before either is validated with users. |

### Option D: Platform-native controls only

No millwright policy feature. Document how to use each system's own controls. For GitHub: CODEOWNERS on factory files with a platform team as required reviewer, org secrets limited to approved repositories, rulesets requiring `mw validate --strict` as a status check from a platform-owned workflow, Actions allowlists.

| For | Against |
| --- | --- |
| Nothing new to build; uses controls platform teams already operate. | Human review does not scale to many repositories and cannot express "models must be in this list". |
| Real enforcement, no false sense of security. | Weak onboarding; every team designs its own factory. |

### Option E: Audit, not enforce

`mw audit --org acme` (read-only) scans repositories, reads each factory directory and lock, and reports factories that violate a policy or use an old blueprint. Can run on a schedule in a platform repository and open issues.

| For | Against |
| --- | --- |
| Visibility first; cheap to build on top of `validate`. | Detection after the fact, not prevention. |
| Works across org boundaries where rulesets do not reach. | Needs a token with read access to many repositories. |

Options are not exclusive: E complements any of A to D.

## Evaluation criteria

1. **Enforcement reality:** what is blocked by the team's systems (code host, tracker, event source), not just warned by mw?
2. **App team experience:** can a team still read and change its factory in one file and understand errors?
3. **Onboarding:** time from zero to a compliant factory.
4. **Change safety:** how a platform change rolls out across many repositories without breaking them all at once.
5. **Cost to build and explain.**
6. **Fit with no control plane:** works with only the team's existing systems and its own job runners.
7. **Fit with any tracker:** does not depend on one vendor's enforcement features, or degrades clearly where a system lacks them.

## Questions to answer before deciding

- **OPEN (Q-GR-1):** Which guardrails do real platform teams ask for first? Candidate list: allowed providers and models, required human merge, minimum intake permission, budget caps, banned risk acceptances, required lint rules. Interview at least three platform teams.
- **OPEN (Q-GR-2):** Is onboarding (blueprints) or control (policy) the stronger pull for early adopters?
- **OPEN (Q-GR-3):** Under `extends`, does a team's agent file override a blueprint file with the same id key by key (as drafted above), or must it replace the whole file? Can a team remove a blueprint agent? The roadmap's `imports:` idea (layers may only tighten `outputs`, `limits`, and `approval`, never loosen them) is one answer.
- **OPEN (Q-GR-4):** Where do platform-owned prompts live, and can app teams override them?
- **OPEN (Q-GR-5):** Should a policy be able to require a specific `mw` version range?
- **OPEN (Q-GR-6):** How do exceptions work (a team needs `MW-S001` accepted for one agent file)? Who approves, and where is the approval recorded?
- **OPEN (Q-GR-7):** Interaction with a shared org-wide factory app ([0006 Q-SHARED-APP](0006-identity-and-secrets.md)).

## What v0.1 does to keep options open

- The `extends` key is reserved in schema v1 and rejected with "not yet supported; see 0008".
- `millwright.lock` reserves a `[blueprints]` table.
- `mw validate` has a `--policy <path>` flag reserved (rejected in v0.1) so the CLI shape does not need to change.
- Lint rules have stable ids so any future policy can refer to them.
