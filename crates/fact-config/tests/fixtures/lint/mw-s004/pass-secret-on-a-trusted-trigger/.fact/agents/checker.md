---
description: Check the change.
provider: claude-code-action
tools: [Read, Grep]
trigger: intake
hooks:
  before:
    - run: ./scripts/preflight.sh
      env:
        API_TOKEN: { secret: FACT_PREFLIGHT_TOKEN }
---
Work on {{ item.title }}.
