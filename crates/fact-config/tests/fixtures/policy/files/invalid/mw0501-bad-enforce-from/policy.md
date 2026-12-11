---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
    enforce-from: 2027-02-30
---
Acme's baseline.
