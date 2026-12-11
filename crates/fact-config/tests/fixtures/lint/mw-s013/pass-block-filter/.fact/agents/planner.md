---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
---
{% filter untrusted %}{{ item.body }}{% endfilter %}

