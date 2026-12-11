---
description: Review the pull request.
provider: claude-code-action
trigger: coder.done
outputs:
  review: { max: 1 }
approval:
  after: { wait-for: pr-merged }
---
Do the work.
