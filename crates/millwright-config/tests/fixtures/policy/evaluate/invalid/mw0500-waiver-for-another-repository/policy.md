---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
waivers:
  - rule: budget-cap
    repo: acme/other
    reason: Reviewed with #platform on 2026-11-20.
    expires: 2020-01-01
---
Acme baseline.
