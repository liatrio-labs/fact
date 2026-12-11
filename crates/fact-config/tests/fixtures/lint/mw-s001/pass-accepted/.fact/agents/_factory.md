---
version: 1
name: demo
project-tool:
  comments:
    include-from: anyone
security:
  accept:
    - rule: MW-S001
      agent: planner
      reason: "A pilot on a private repository, reviewed weekly."
      expires: 2027-03-31
---
The demo factory.
