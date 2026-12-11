---
description: Review the change.
provider: claude-code-action
tools: [Read, WebFetch]
trigger: [intake, { event: pull_request.synchronize }]
context: [pr-diff]
---
Work on {{ item.title }}.
