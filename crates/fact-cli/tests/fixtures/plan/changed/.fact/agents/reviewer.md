---
description: Review the pull request.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
tools: [Read, Grep]
trigger: coder.done
outputs:
  review: { max: 1 }
  comment: { max: 2 }
  add-labels: { max: 1, labels: [needs-tests] }
limits: { timeout: 20m, max-turns: 40, budget: 5usd, cooldown: 1m }
approval:
  after: { wait-for: pr-merged }
---
Review the pull request for {{ item.title }}.
