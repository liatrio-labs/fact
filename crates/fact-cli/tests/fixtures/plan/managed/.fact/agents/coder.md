---
description: Turn the spec into a pull request.
provider: claude-managed
trigger: planner.done
outputs:
  open-pr: { max: 1, draft: true }
limits: { timeout: 45m, budget: 8usd, cooldown: 5m }
approval:
  after: { wait-for: pr-merged }
---
Implement the spec for {{ item.title }} in {{ repo.full_name }}.
