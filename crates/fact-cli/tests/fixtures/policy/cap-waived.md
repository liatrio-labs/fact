---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
waivers:
  - rule: budget-cap
    repo: acme/web
    reason: "Reviewed with #platform for the migration."
    expires: 2999-12-31
---
Acme baseline.
