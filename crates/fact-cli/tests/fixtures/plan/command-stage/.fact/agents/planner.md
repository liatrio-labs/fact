---
description: Write a spec with acceptance criteria on the task.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
tools: [Read, Grep]
trigger: intake
outputs:
  comment: { max: 1 }
limits: { timeout: 30m, max-turns: 50, budget: 5usd, cooldown: 1m }
approval:
  after: { wait-for: command, approvers: ["@acme/web-maintainers"] }
---
Write the spec for {{ item.title }} in {{ repo.full_name }}.
