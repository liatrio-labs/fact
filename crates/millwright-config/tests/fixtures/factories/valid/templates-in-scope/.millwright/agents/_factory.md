---
version: 1
name: demo
defaults:
  limits: { timeout: 20m, max-turns: 40, budget: 5usd }
  hooks:
    after:
      - comment: "{{ stage.id }} finished with {{ stage.outcome }} on {{ repo.full_name }}."
      - if: done
        comment: "{{ handoffs.anything }} {{ pr.url }}"
---
Shared settings.
