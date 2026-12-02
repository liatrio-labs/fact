---
description: Write a spec.
provider: claude-code-action
trigger: intake
auth:
  anthropic-api-key: { variable: MW_KEY, scope: org }
---
Write the spec for {{ item.title }}.
