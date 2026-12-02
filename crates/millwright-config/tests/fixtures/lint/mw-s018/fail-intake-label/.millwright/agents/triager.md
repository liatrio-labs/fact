---
description: Triage the task.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
outputs:
  add-labels: { labels: [factory, needs-design] }
---
Work on {{ item.title }}.
