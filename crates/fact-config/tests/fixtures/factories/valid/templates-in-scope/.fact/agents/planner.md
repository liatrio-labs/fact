---
description: Write a spec.
provider: claude-code-action
trigger: intake
---
Plan {{ item.key }} for {{ factory.name }} in {{ repo.full_name }}.

{{ item.title | upper }}
{% for comment in item.comments %}
{{ comment | untrusted }}
{% endfor %}
{{ item.body | untrusted }}
Stage {{ stage.id }}, attempt {{ stage.attempt }}, on {{ stage.branch }}: {{ stage.description }}
