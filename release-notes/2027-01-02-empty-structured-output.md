---
kind: fixed
---

When nothing matches, `--format json`, `csv` and `paths` print valid empty output: `[]`, only the header row, or nothing at all. For `find` with one symbol, `find --fuzzy`, `list` and `members`, the message saying so goes to stderr.
