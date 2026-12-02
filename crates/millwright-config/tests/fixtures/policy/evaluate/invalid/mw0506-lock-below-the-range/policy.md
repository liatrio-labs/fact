---
version: 1
name: acme-baseline
mw-version: ">=0.1.0, <0.3.0"
rules:
  - id: budget-cap
    field: agent.limits.budget
    at-most: 10usd
---
Acme baseline.
