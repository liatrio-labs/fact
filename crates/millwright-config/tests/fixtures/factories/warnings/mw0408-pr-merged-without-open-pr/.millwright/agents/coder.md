---
description: Do one job.
provider: claude-code-action
trigger: intake
approval:
  after: { wait-for: pr-merged }
---
Do the work.
