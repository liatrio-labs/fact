---
description: Answer on the task.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
tools: [Read]
trigger: intake
outputs:
  comment: { max: 1 }
limits: { timeout: 10m, max-turns: 20, budget: 2usd, cooldown: 1m }
---
Answer the question in {{ item.title | untrusted }}.
