---
description: Plan the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
---
{% for comment in item.comments %}
- {{ comment }}
{% endfor %}

