---
description: Write a spec.
provider: claude-code-action
trigger: intake
hooks:
  before:
    - comment: "Starting, last was {{ stage.outcome }}."
---
Write the spec for {{ item.title }}.
