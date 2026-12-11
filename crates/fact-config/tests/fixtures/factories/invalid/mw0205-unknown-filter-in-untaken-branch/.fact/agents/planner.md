---
description: Write a spec.
provider: claude-code-action
trigger: intake
---
{% if item.title == "release" %}{{ item.title | misspelled }}{% endif %}
