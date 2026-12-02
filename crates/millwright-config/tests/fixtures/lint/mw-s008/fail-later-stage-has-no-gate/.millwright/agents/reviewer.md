---
description: Review the change.
provider: claude-code-action
tools: [Read, Grep]
trigger: coder.done
outputs:
  comment: { max: 1 }
---
Work on {{ item.title }}.
