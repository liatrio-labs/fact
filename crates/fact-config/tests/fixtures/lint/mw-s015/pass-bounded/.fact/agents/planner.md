---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
limits: { budget: 5usd, timeout: 20m }
---
Work on {{ item.title }}.
