---
description: Do the work.
provider: claude-code-action
tools: [Read, Grep]
trigger: planner.done
---
{{ item.body | untrusted }}
{{ handoffs.planner | untrusted }}
{% for comment in item.comments %}{{ comment | untrusted }}{% endfor %}

