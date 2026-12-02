---
version: 1
name: demo
defaults:
  hooks:
    after:
      - comment: "{{ stage.nope }}"
  limits: { timeout: 20m, max-turns: 40, budget: 5usd }
---
Shared settings.
