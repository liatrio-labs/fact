---
version: 1
name: demo
repository:
  provider: github
  repos: [acme/web, acme/api]
events:
  provider: github-actions
  forward: true
---
Shared settings.
