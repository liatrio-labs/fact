---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
  - id: providers
    field: agent.provider
    in: [claude-code-action]
waivers:
  - rule: providers
    repo: acme/web
    reason: Reviewed with #platform on 2026-11-20.
    expires: 2027-02-01
---
Acme baseline.
