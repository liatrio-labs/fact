---
description: Turn the spec into a pull request.
intent: Turn an approved spec into the smallest change that meets its acceptance criteria, with tests, so a maintainer reviews one focused pull request.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
tools: [Read, Edit, Bash]
trigger:
  - planner.done
  - { on: reviewer.changes-requested, max-loops: 2 }
outputs:
  open-pr: { max: 1, labels: [fact], draft: true }
  comment: { max: 1 }
limits: { timeout: 45m, max-turns: 60, budget: 8usd, cooldown: 5m }
approval:
  before: { wait-for: signal, signal: { approve-label: approved, reject-label: rejected }, approvers: ["@acme/web-maintainers"] }
---
Implement the spec for {{ item.title }} in {{ repo.full_name }}.
