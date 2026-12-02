---
description: Do the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
outputs:
  open-pr: { max: 1 }
approval:
  after: { wait-for: pr-merged }
---
Work on {{ item.title }}.
