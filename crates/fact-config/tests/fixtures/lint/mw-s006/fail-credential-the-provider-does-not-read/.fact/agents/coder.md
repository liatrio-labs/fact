---
description: Do the work.
provider: cursor
trigger: intake
auth:
  api-key: { secret: FACT_CURSOR_API_KEY }
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
outputs:
  open-pr: { max: 1 }
approval:
  after: { wait-for: pr-merged }
---
Work on {{ item.title }}.
