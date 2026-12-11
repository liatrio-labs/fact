---
name: planner
description: Write a spec with acceptance criteria on the task.
intent: >
  Turn a task into a spec that a coder can
  implement without asking questions.
model: sonnet
tools: [Read, Grep, Glob]
profile: claude
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
trigger: intake
context: [handoffs, task]
outputs:
  comment: { max: 1 }
limits: { timeout: 30m, max-turns: 40, budget: 5usd, cooldown: 5m }
approval:
  before:
    approvers: ["@acme/web-maintainers"]
    wait-for: command
hooks:
  before:
    - check: acceptance-criteria
  after:
    - if: done
      set-status: In Review
mcp-servers: []
adapter:
  action-ref: v1
x-team: web
---
Write the spec for {{ item.title }} in {{ repo.full_name }}.
