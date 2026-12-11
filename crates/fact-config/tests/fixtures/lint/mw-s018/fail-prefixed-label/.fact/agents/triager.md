---
description: Triage the task.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
outputs:
  add-labels: { labels: ["fact:waiting"] }
---
Work on {{ item.title }}.
