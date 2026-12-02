---
description: Implement and open a pull request.
provider: claude-code-action
model: sonnet
trigger: intake
outputs:
  open-pr: { max: 1 }
limits: { budget: 4usd }
---
Do the work.
