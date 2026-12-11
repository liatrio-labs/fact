---
description: Write a spec.
provider: claude-code-action
trigger: intake
auth:
  anthropic-api-key: { secret: fact_anthropic_key }
---
Write the spec for {{ item.title }}.
