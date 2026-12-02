---
description: Triage the task.
provider: claude-code-action
tools: [Read, Grep]
trigger: planner.done
outputs:
  add-labels: { labels: [Approved] }
---
Work on {{ item.title }}.
