---
description: Do one job.
provider: cursor
trigger: intake
outputs:
  open-pr: { labels: [mw] }
approval:
  after: { wait-for: pr-merged }
---
Do the work.
