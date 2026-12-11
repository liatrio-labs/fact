---
description: Review the change.
provider: claude-code-action
tools: [Read, Grep]
trigger: [intake, { event: pull_request.synchronize }]
context: [pr-diff]
---
Work on {{ item.title }}.
