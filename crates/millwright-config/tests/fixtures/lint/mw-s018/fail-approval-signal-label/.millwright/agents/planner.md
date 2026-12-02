---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
approval:
  before:
    wait-for: signal
    signal: { approve-label: approved, reject-label: rejected }
---
Work on {{ item.title }}.
