---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
mcp-servers:
  - name: docs
    url: https://mcp.example.com
    headers:
      Authorization: { secret: FACT_DOCS_TOKEN }
---
Work on {{ item.title }}.
