---
description: Do one job.
provider: claude-code-action
trigger: intake
hooks:
  after:
    - check: ci-green
---
Do the work.
