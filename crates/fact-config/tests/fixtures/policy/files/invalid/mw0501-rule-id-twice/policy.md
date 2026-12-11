---
version: 1
name: acme-baseline
rules:
  - id: providers
    field: agent.provider
    in: [cursor]
  - id: providers
    field: agent.model
    required: true
---
Acme's baseline.
