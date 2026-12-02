---
description: Do the work.
provider: cursor
trigger: intake
adapter:
  mode: automation
  experimental: true
outputs:
  open-pr: { max: 1 }
approval:
  after: { wait-for: pr-merged }
---
Work on {{ item.title }}.
