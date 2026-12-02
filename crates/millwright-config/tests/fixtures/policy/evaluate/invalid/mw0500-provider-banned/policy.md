---
version: 1
name: acme-baseline
rules:
  - id: no-claude
    field: agent.provider
    not-in: [claude-code-action]
---
Acme baseline.
