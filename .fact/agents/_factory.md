---
version: 1
name: fact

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
  repo: liatrio-labs/fact

events:
  provider: github-actions

profiles:
  claude:
    provider: claude-code-action
    model: sonnet
    auth:
      anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
    limits: { max-turns: 50, budget: 5usd }

defaults:
  limits: { timeout: 30m, cooldown: 1m }

limits:
  max-items-in-flight: 3
  max-runs-per-item: 10
  max-runs-per-day: 50
  budget-per-day: 100usd
---
The fact factory for `liatrio-labs/fact`. Add the `factory` label to an issue to start it.

The planner writes a spec on the task. A maintainer approves it with `/fact approve`. The coder opens a draft pull request, and the reviewer reviews it. A maintainer merges.
