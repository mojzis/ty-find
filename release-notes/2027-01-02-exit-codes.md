---
kind: changed
---

`tyf find`, `show`, `refs` and `members` exit 1 when nothing matched (before: 0), and every command exits 2 on a runtime error such as an unreadable file or a missing `ty` (before: 1). Check scripts and CI steps that rely on the old codes.
