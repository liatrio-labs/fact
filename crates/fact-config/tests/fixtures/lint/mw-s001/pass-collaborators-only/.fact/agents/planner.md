---
description: Plan the work.
provider: cursor
trigger: intake
outputs:
  open-pr: { max: 1 }
approval:
  after: { wait-for: pr-merged }
---
Work on {{ item.title }}.
