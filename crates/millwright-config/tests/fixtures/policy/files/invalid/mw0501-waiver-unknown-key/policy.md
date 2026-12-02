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
    reason: Needed.
    expires: 2027-02-01
    approved-by: casey
---
Acme's baseline.
