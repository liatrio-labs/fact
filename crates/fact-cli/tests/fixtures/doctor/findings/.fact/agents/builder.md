---
description: Turn the spec into a pull request.
provider: cursor
auth:
  api-key: { secret: FACT_CURSOR_API_KEY }
trigger: planner.done
outputs:
  open-pr: { max: 1 }
limits: { timeout: 45m }
approval:
  after:
    approvers: ["@acme/web-maintainers"]
    wait-for: pr-merged
---
Implement the spec for {{ item.title }} in {{ repo.full_name }}.
