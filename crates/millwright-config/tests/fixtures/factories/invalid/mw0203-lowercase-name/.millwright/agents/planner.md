---
description: Write a spec.
provider: claude-code-action
trigger: intake
auth:
  anthropic-api-key: { secret: mw_anthropic_key }
---
Write the spec for {{ item.title }}.
