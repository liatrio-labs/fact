---
version: 1
name: acme-baseline
fact-version: ">=1.0.0"
applies-to:
  repos: ["acme/*"]
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
waivers:
  - rule: budget-cap
    repo: acme/web
    reason: Reviewed with #platform on 2026-11-20.
    expires: 2020-01-01
---
Acme baseline.
