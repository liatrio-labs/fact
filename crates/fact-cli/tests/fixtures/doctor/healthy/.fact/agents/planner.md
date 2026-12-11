---
description: Write a spec with acceptance criteria on the task.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
trigger: intake
outputs:
  comment: { max: 1 }
limits: { timeout: 30m, max-turns: 40, budget: 5usd }
---
Write the spec for {{ item.title }} in {{ repo.full_name }}.
