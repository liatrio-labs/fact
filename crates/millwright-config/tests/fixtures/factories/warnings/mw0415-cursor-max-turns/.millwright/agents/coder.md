---
description: Do one job.
provider: cursor
trigger: intake
outputs:
  open-pr: { max: 1 }
limits: { max-turns: 10 }
approval:
  after: { wait-for: pr-merged }
---
Do the work.
