---
description: Review the task.
provider: cursor
adapter: { mode: automation, experimental: true }
trigger: intake
outputs:
  comment: { max: 1 }
  open-pr: { max: 1, draft: false }
approval:
  after: { wait-for: pr-merged }
---
Review the work for {{ factory.name }} as {{ stage.id }}.
