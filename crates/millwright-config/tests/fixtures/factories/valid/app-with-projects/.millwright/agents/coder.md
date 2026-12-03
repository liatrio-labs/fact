---
description: Do one job.
provider: claude-code-action
trigger: intake
hooks:
  after:
    - set-status: Done
---
Do the work.
