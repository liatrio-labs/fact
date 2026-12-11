---
description: Do one job.
provider: claude-code-action
trigger: intake
outputs:
  comment: { max: 1 }
hooks:
  after:
    - add-label: reviewed
---
Do the work.
