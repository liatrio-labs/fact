---
description: Review the change.
provider: claude-code-action
tools: [Read, Grep]
trigger: coder.done
outputs:
  comment: { max: 1 }
approval:
  after: { wait-for: pr-merged }
---
Work on {{ item.title }}.
