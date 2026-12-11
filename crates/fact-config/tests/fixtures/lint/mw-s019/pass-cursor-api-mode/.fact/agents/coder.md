---
description: Do the work.
provider: cursor
trigger: intake
adapter:
  mode: api
outputs:
  open-pr: { max: 1 }
approval:
  after: { wait-for: pr-merged }
---
Work on {{ item.title }}.
