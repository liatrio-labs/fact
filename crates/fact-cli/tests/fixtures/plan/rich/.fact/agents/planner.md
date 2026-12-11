---
description: Write a spec with acceptance criteria on the task.
provider: claude-code-action
auth:
  anthropic-api-key: { secret: FACT_ANTHROPIC_API_KEY }
tools: [Read, Grep]
trigger: intake
outputs:
  comment: { max: 1 }
  add-labels: { max: 2, labels: [needs-spec, ready] }
limits: { timeout: 30m, max-turns: 50, budget: 5usd, cooldown: 1m }
hooks:
  before:
    - check: acceptance-criteria
  after:
    - if: done
      set-status: In Review
    - if: failed
      add-label: needs-human
    - comment: "{{ stage.description }}: {{ stage.outcome }}."
---
Write the spec for {{ item.title | untrusted }} in {{ repo.full_name }}.
