---
description: Implement the task.
trigger: intake
provider: cursor
model: composer-2
auth:
  api-key: { secret: FACT_CURSOR_API_KEY }
limits:
  timeout: 15m
outputs:
  open-pr:
    max: 1
    draft: false
approval:
  after:
    wait-for: pr-merged
---
Implement {{ item.key }}.
