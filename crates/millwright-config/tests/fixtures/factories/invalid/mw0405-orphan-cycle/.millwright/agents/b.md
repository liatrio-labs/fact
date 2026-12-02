---
description: Second of a loop.
provider: claude-code-action
trigger: { on: a.done, max-loops: 2 }
limits: { timeout: 10m }
---
Do the work.
