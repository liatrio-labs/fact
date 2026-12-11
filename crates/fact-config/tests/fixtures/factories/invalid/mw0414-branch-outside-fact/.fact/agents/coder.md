---
description: Do one job.
provider: claude-code-action
trigger: intake
outputs:
  open-pr: { branch: "feature/{item.key}" }
---
Do the work.
