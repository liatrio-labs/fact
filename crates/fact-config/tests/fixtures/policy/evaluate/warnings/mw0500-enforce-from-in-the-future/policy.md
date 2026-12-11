---
version: 1
name: acme-baseline
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
    mode: warn
    enforce-from: 2027-03-01
---
Acme baseline.
