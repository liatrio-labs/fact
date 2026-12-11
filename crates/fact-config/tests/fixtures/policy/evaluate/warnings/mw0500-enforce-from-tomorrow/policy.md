---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
    enforce-from: 2026-12-03
---
Acme baseline.
