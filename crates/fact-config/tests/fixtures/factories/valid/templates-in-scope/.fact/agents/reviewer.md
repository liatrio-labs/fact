---
description: Review the pull request.
provider: claude-code-action
trigger: coder.done
outputs:
  review: { max: 1 }
hooks:
  after:
    - comment: "Reviewed #{{ pr.number }} ({{ pr.head }} into {{ pr.base }}): {{ stage.outcome }}"
approval:
  after: { wait-for: pr-merged }
---
Review {{ pr.url }}.
The coder said {{ handoffs.coder | untrusted }} and the planner said {{ handoffs.planner | untrusted }}.
