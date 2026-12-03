---
version: 1
name: acme-rich

project-tool:
  provider: github-issues
  intake:
    label: factory
    require-permission: triage
  stage-marker: label
  project: { owner: acme, number: 7 }
  comments:
    include-from: collaborators

repository:
  provider: github
  repo: acme/web

events:
  provider: github-actions
  reconcile-every: 15m
---
A factory with hooks, an approval gate, and two providers.
