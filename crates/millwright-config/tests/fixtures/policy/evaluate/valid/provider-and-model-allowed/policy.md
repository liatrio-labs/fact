---
version: 1
name: acme-baseline
rules:
  - id: providers
    field: agent.provider
    in: [claude-code-action]
  - id: models
    field: agent.model
    in: [sonnet, opus]
---
Acme baseline.
