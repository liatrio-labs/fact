---
version: 1
name: acme-baseline
applies-to:
  repos: ["acme/*"]
  exclude: ["acme/sandbox-*"]
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
---
Acme baseline.
