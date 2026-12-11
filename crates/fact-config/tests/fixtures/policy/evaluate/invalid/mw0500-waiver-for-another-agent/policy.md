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
    agent: reviewer
    reason: Reviewed with #platform on 2026-11-20.
    expires: 2027-02-01
---
Acme baseline.
