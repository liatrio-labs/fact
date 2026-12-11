---
description: Build the change on Cursor.
provider: cursor
model: composer-2
auth:
  api-key: { secret: FACT_CURSOR_API_KEY }
trigger: planner.done
outputs:
  open-pr: { max: 1, labels: [factory], draft: true }
limits: { timeout: 40m, cooldown: 2m }
hooks:
  before:
    - check: linked-task
  after:
    - if: done
      assign: [octocat]
approval:
  after: { wait-for: pr-merged, approvers: ["@acme/web-maintainers"] }
---
Implement the spec for {{ item.title | untrusted }}.
