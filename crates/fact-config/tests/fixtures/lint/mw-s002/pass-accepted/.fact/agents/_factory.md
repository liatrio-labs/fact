---
version: 1
name: demo
project-tool:
  intake:
    require-permission: none
security:
  accept:
    - rule: MW-S002
      reason: "Only the owner can label issues in this repository."
      expires: 2027-03-31
---
The demo factory.
