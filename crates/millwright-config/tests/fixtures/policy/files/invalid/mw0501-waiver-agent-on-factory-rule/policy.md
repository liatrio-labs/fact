---
version: 1
name: acme-baseline
rules:
  - id: daily-cap
    field: factory.limits.budget-per-day
    at-most: 200usd
waivers:
  - rule: daily-cap
    repo: acme/web
    agent: coder
    reason: Needed.
    expires: 2027-02-01
---
Acme's baseline.
