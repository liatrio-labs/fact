---
version: 1
name: demo
project-tool:
  comments:
    include-from: anyone
security:
  accept:
    - rule: MW-S001
      agent: coder
      reason: "The coder has no network."
      expires: 2027-03-31
---
The demo factory.
