---
version: 1
name: acme-baseline
rules:
  - id: providers
    field: agent.provider
    in: [cursor]
    not-in: [claude-code-action]
---
Acme's baseline.
