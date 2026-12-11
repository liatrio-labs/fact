---
description: Do one job.
provider: cursor
trigger: intake
outputs:
  open-pr: { labels: [fact] }
approval:
  after: { wait-for: pr-merged }
---
Do the work.
