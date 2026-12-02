---
description: Write a spec.
provider: claude-code-action
trigger: intake
auth:
  anthropic-api-key: { secret: MW_KEY, variable: MW_KEY }
---
Write the spec for {{ item.title }}.
