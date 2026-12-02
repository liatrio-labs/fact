---
version: 1
name: demo
defaults:
  profile: claude
  model: sonnet
  tools: [Read, Grep]
  context: [task]
  limits: { timeout: 20m, max-turns: 40 }
profiles:
  claude:
    provider: claude-code-action
    tools: [Read, Grep, Glob, Bash]
    limits: { budget: 8usd }
    auth:
      anthropic-api-key: { secret: MW_ANTHROPIC_API_KEY }
  cursor:
    provider: cursor
    model: composer
---
Shared settings for the demo factory.
