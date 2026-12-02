---
description: Write a spec.
provider: claude-code-action
trigger: intake
hooks:
  before:
    - run: ./scripts/preflight.sh
      env:
        API_TOKEN: not-a-reference
---
Write the spec for {{ item.title }}.
