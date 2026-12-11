---
description: Write a spec.
provider: claude-code-action
trigger: intake
auth:
  anthropic-api-key: { secret: FACT_KEY, variable: FACT_KEY }
---
Write the spec for {{ item.title }}.
