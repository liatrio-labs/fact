---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
---
Plan {{ item.title }} ({{ item.url }}) by {{ item.author }} in {{ repo.full_name }}.

