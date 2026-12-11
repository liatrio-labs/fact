---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
x-allowed-bots: [dependabot, renovate]
---
Work on {{ item.title }}.
