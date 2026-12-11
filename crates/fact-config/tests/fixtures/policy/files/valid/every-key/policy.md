---
version: 1
name: acme-baseline
fact-version: ">=0.1.0, <0.3.0"
applies-to:
  repos: ["acme/*"]
  exclude: ["acme/sandbox-*"]
  custom-properties: { tier: [production, internal], owner: platform }
rules:
  - id: providers
    field: agent.provider
    in: [cursor, claude-code-action]
  - id: models
    field: agent.model
    in: [composer-2, sonnet, opus]
  - id: no-opus
    field: agent.model
    not-in: [opus-max]
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
  - id: budget-floor
    field: agent.limits.budget
    at-least: 0.50usd
  - id: daily-budget-cap
    field: factory.limits.budget-per-day
    at-most: 200usd
    mode: warn
    enforce-from: 2027-03-01
  - id: human-merge
    field: graph.approval-after-open-pr
    equals: true
  - id: model-set
    field: agent.model
    required: true
  - id: provider-is-cursor
    field: agent.provider
    equals: cursor
  - id: exact-budget
    field: agent.limits.budget
    equals: 5usd
waivers:
  - rule: budget-cap
    repo: acme/data-pipeline
    agent: researcher
    reason: Long literature runs. Reviewed with #platform on 2026-11-20.
    expires: 2027-02-01
  - rule: daily-budget-cap
    repo: acme/data-pipeline
    reason: Nightly batch.
    expires: 2027-02-01
---
Acme's baseline.
