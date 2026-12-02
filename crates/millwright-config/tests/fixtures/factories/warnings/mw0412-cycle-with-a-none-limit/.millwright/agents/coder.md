---
description: Code it.
provider: claude-code-action
trigger: [planner.done, { on: reviewer.changes-requested, max-loops: 2 }]
limits: { timeout: 20m }
---
Do the work.
