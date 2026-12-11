---
version: 1
name: web

project-tool:
  provider: github-issues
  intake:
    label: factory
    require-permission: triage
  stage-marker: label
  comments:
    include-from: collaborators

repository:
  provider: github
  repo: acme/web

events:
  provider: github-actions

profiles:
  claude:
    provider: claude-code-action
    model: sonnet
    auth:
      anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
    limits: { max-turns: 50, budget: 5usd }
  cursor:
    provider: cursor
    model: composer-2
    auth:
      api-key: { secret: FACT_CURSOR_API_KEY }

defaults:
  limits: { timeout: 30m, cooldown: 1m }

limits:
  max-items-in-flight: 3
  max-runs-per-item: 10
  max-runs-per-day: 50
  budget-per-day: 100usd
---
The web factory. Add the `factory` label to an issue to start it.

The coder opens a draft pull request for the task. The reviewer reviews it. A maintainer merges.
