---
version: 1
name: acme-baseline
rules:
  - id: daily-cap
    field: factory.limits.budget-per-day
    at-most: 200usd
---
Acme baseline.
