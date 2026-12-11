---
description: Write a spec.
provider: claude-code-action
trigger: intake
---
| Field | Meaning |
| --- | --- |
| `title` | the task title |

{{ item.title | upper }} {{ item.title is string }}
