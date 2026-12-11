---
description: Fix what the review found.
provider: claude-code-action
tools: [Read, WebFetch]
trigger: reviewer.done
---
Fix {{ handoffs.reviewer | untrusted }}.
