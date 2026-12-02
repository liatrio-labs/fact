---
description: Write a spec.
provider: claude-code-action
trigger: intake
approval:
  after:
    wait-for: command
    message: |
      Approve {{ pr.url }} to continue.
---
Write the spec for {{ item.title }}.
