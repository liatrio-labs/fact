---
description: Sort the task into a size.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
tools: [Read, Grep]
trigger: { command: "/fact triage" }
outputs:
  comment: { max: 1 }
limits: { timeout: 10m, max-turns: 20, budget: 2usd, cooldown: 1m }
---
Size the task {{ item.title }}.
