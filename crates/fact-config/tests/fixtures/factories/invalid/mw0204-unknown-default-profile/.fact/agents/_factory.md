---
version: 1
name: demo
defaults:
  profile: gold
  limits: { timeout: 20m, max-turns: 40, budget: 5usd }
profiles:
  claude:
    model: sonnet
---
Shared settings.
