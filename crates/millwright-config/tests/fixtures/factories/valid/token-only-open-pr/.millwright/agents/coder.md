---
description: Do one job.
provider: claude-code-action
trigger: intake
outputs:
  open-pr: { max: 1 }
  comment: { max: 1 }
hooks:
  before:
    - comment: Starting.
approval:
  after: { wait-for: pr-merged }
---
Do the work.
