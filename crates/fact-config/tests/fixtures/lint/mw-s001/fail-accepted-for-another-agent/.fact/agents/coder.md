---
description: Do the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: planner.done
---
Do {{ handoffs.planner | untrusted }}.
