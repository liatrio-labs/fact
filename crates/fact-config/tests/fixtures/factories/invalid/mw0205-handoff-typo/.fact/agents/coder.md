---
description: Implement the spec.
provider: claude-code-action
trigger: planner.done
outputs:
  open-pr: { max: 1 }
---
Read {{ handoffs.planer | untrusted }}.
