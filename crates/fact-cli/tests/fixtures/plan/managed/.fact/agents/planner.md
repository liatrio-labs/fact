---
description: Write a spec with acceptance criteria on the task.
provider: claude-managed
tools: [Read, Grep, Glob]
trigger: intake
outputs:
  comment: { max: 1 }
limits: { timeout: 30m, budget: 5usd, cooldown: 1m }
---
Write the spec for {{ item.title }} in {{ repo.full_name }}.
