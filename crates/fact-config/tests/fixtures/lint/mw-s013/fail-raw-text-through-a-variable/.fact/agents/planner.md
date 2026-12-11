---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
---
{% set text = item.body | trim %}
Plan this: {{ text }}

