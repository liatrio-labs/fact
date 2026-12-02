---
description: Implement the spec.
provider: claude-code-action
trigger: [planner.done, { on: reviewer.changes-requested, max-loops: 2 }]
outputs:
  open-pr: { max: 1 }
---
Implement {{ handoffs.planner | untrusted }}.
{% if stage.attempt > 1 %}Address {{ review.comments | untrusted }} on {{ pr.url }}.{% endif %}
