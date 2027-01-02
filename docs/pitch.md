---
title: "`tyf` exits 0 when no symbol is found \u2014 inconsistent with `grep` / Unix convention"
issue: 125
scenario: small
---

# Grep-style exit codes for symbol lookups

## Problem

`tyf find`, `show`, `refs` and `members` exit 0 when nothing matched, the same
as when they found something. `tyf` is offered as a replacement for grep on
Python symbols, and grep exits 1 on no match. So `tyf find X || fallback` never
falls back, a CI step cannot gate on a symbol existing, and agents that expect
grep's semantics misread a miss as a hit.

Exit 1 is not free today: it means "runtime error" (daemon unreachable,
unreadable file, `ty` missing). Runtime errors have to move to 2, as in grep, or
a miss and a broken environment would look the same.

The current behaviour is documented and tested on purpose. This pitch changes
that contract; the tests and docs that state it change with it.

## Appetite

Small: one orch run, two or three phases (lookup outcome and exit codes, error
codes, docs and release note).

## Target contract

| Code | Meaning |
|------|---------|
| 0 | At least one query returned a result |
| 1 | Valid invocation, no query returned a result (`find`, `show`, `refs`, `members`) |
| 2 | Usage error, or runtime/environment failure |
| 3 | The installed `ty` lacks a needed capability (unchanged) |

## Requirements

**R1. A miss exits 1.** `find`, `show`, `refs` and `members`, given one valid
symbol that does not exist, exit 1. This covers bare names, and for `find`,
`show` and `refs` also dotted names with a missing member (`Database.nope`) or a
missing container (`Nonesuch.get_data`). It also holds for `find --fuzzy` and
with `--file` pointing at a readable file that lacks the symbol.

**R2. A hit exits 0.** What counts as a result:

- `find`: at least one location, including one from the existing fuzzy fallback.
- `show`: at least one definition, even with zero references.
- `refs`: at least one reference in total. Test references count even when they
  are only reported as hidden. Zero references exits 1, whether the query was a
  symbol, a `file:line:col` position or `--file --line --column`.
- `members`: at least one query resolved to a class, even if it has no members
  to list. A name that resolves only to a non-class (a function, say) exits 1
  and keeps its current stderr hint.

**R3. Batches exit 1 only when every query missed.** `tyf find hello_world
nope` exits 0 and still reports the miss for `nope`; `tyf find nope1 nope2`
exits 1. The same rule holds for `show`, `refs` (including `--stdin`) and
`members`.

**R4. Runtime errors exit 2.** Every failure that exits 1 today exits 2,
including the generic branch of `classify_error`, the `guide` write failure and
the `ty-find` wrapper failing to launch `tyf`. Example: `tyf find x --file
missing.py` exits 2. Usage errors stay 2. An unsupported `ty` stays 3. After
this, exit 1 from `tyf` means only "no results".

**R5. Output does not change.** For the same query, stdout and stderr are the
same as before in every `--format`; a miss gets no extra "Error:" line. Output
is fully flushed, and the `--debug` log path still printed, before a nonzero
exit.

**R6. The exit code comes from the data, not the text.** Handlers report whether
anything was found as a structured value next to their output. Nothing parses
rendered messages to decide the code.

**R7. MCP is unchanged.** A query that matches nothing is still a successful
tool result with the "not found" text, not `isError: true`. The existing MCP
tests pass unmodified.

**R8. Tests state the new contract.** Failing tests come first. Integration
tests assert exact codes (not just "nonzero") for R1 to R4, for each of the four
commands. Existing tests that assert the old contract are updated to the exact
new code, with the reason given in the commit message: the dotted clean-miss
tests, the nonexistent-symbol timing test, and the `classify_error` unit test
that expects 1. No other assertion is loosened.

**R9. Docs match.** Nothing in the repository still says a miss in these four
commands exits 0 or a runtime error exits 1. At least:

- `docs/src/commands/overview.md`: the exit code table, with the batch rule
- `docs/src/commands/find.md`, `show.md`, `refs.md`, `members.md`
- `docs/guide/setup.md` and `docs/guide/use.md` (embedded in the binary)
- `docs/src/mcp.md`: its comparison with the CLI's exit codes
- `llms.txt`, kept in line with its sources
- code comments in `src/main.rs`, `src/cli/mod.rs`, `src/commands.rs` and
  `src/mcp/server.rs`

**R10. Release note.** One `kind: changed` file in `release-notes/` tells users
that a miss now exits 1 and runtime errors exit 2, so scripts that relied on the
old codes need a look. `relnotes check` passes.

## No-gos

- No change to `calls` or `list` on an empty result: both still exit 0, and the
  docs say so. Their runtime errors do follow R4.
- No flag, environment variable or config to choose the old codes.
- No change to how symbols are resolved, to the fuzzy fallback, or to message
  wording or which stream a message goes to.
- No change to exit code 3 or to the daemon protocol.
