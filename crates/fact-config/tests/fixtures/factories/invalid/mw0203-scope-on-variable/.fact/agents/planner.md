---
description: Write a spec.
provider: claude-code-action
trigger: intake
auth:
  anthropic-api-key: { variable: FACT_KEY, scope: org }
---
Write the spec for {{ item.title }}.
