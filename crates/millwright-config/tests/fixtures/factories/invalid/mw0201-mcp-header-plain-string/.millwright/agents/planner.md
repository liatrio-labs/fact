---
description: Write a spec.
provider: claude-code-action
trigger: intake
mcp-servers:
  - name: docs
    url: https://example.com/mcp
    headers:
      Authorization: Bearer-something
---
Write the spec for {{ item.title }}.
