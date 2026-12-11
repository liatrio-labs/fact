---
description: Implement the approved spec and open a draft pull request.
profile: cursor
trigger: planner.done
model: composer-2
outputs:
  open-pr: { max: 1 }
context: null
limits: { cooldown: 5m }
approval:
  after: { wait-for: pr-merged }
---
Implement the spec.
