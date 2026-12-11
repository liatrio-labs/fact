---
description: Review the pull request.
provider: claude-code-action
model: sonnet
trigger: coder.done
outputs:
  comment: { max: 1 }
limits: { budget: 4usd }
---
Review.
