---
description: Do one job.
provider: cursor
trigger: intake
outputs:
  open-pr: { max: 1 }
profile: fast
approval:
  after: { wait-for: pr-merged }
---
Do the work.
