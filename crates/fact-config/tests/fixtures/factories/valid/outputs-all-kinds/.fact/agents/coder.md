---
description: Do one job.
provider: claude-code-action
trigger: intake
outputs:
  comment: { max: 3 }
  review: { max: 1, staged: true }
  open-pr: { max: 1, labels: [fact], draft: true, branch: "fact/{item.key}-{item.slug}" }
  add-labels: { max: 2, labels: [needs-design, needs-tests], staged: true }
approval:
  after: { wait-for: pr-merged }
---
Do the work.
