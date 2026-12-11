---
description: First of a loop.
provider: claude-code-action
trigger: { on: b.done, max-loops: 2 }
limits: { timeout: 10m }
---
Do the work.
