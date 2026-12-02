---
description: Triage the task.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
outputs:
  add-labels: { labels: [needs-design, needs-tests] }
---
Work on {{ item.title }}.
