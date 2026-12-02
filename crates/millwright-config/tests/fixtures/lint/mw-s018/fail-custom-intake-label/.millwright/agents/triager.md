---
description: Triage the task.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
outputs:
  add-labels: { labels: [ship-it] }
---
Work on {{ item.title }}.
