---
description: Do the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
outputs:
  open-pr: { max: 1 }
---
Work on {{ item.title }}.
