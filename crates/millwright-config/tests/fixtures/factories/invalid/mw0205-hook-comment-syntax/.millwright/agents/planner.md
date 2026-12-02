---
description: Write a spec.
provider: claude-code-action
trigger: intake
hooks:
  after:
    - comment: "{{ stage.id "
---
Write the spec for {{ item.title }}.
