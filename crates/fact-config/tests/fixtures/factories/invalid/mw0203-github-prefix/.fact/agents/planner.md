---
description: Write a spec.
provider: claude-code-action
trigger: intake
auth:
  anthropic-api-key: { secret: GITHUB_TOKEN_COPY }
---
Write the spec for {{ item.title }}.
