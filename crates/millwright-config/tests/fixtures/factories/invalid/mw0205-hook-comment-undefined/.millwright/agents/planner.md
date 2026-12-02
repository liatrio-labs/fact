---
description: Write a spec.
provider: claude-code-action
trigger: intake
hooks:
  after:
    - comment: "{{ stage.name }} done."
---
Write the spec for {{ item.title }}.
