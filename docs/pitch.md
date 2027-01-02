---
title: "`--format json|csv|paths` emits English prose on \"not found\" instead of valid empty output"
issue: 126
scenario: small
---

# Valid empty output for `--format json|csv|paths`

## Problem

`--format json`, `csv` and `paths` exist for scripts and agents. When a lookup
matches nothing, some commands ignore the chosen format and print an English
sentence, or nothing parseable, on stdout. From the code today:

| Case | stdout today | Where |
|------|--------------|-------|
| `find X`, one missing symbol | `No results found for: 'X'` in every format | early return in `format_find_results`, `src/cli/output.rs` |
| `find --fuzzy X`, no match | `No results found matching 'X'` in every format | `handle_find_command`, `src/commands.rs` |
| `list FILE`, no symbols | `No symbols found in FILE` in every format | `handle_document_symbols_command`, `src/commands.rs` |
| `members X`, no class matched | nothing, so JSON does not parse and CSV has no header (the message is already on stderr) | `handle_members_command`, `src/commands.rs` |
| any command with `--format paths` and no paths | a blank line, not empty output | `CommandOutput::line` adds `\n` to an empty string |

`refs`, `show`, `calls` and `find` with several symbols already give valid empty
JSON and CSV. Only their `paths` output has the blank line.

## Appetite

Small: one or two phases. The formatters for the empty shapes mostly exist; the
work is to reach them, route the message to stderr, and test it.

## Requirements

"Structured format" means `json`, `csv` or `paths`. "Header only" means the header
row is the only non-blank line on stdout.

- **R1. `find` with one missing symbol.** stdout is `[]` for `json`, header only
  (`file,line,column`) for `csv`, and zero bytes for `paths`. This holds with and
  without `--file`.
- **R2. `find --fuzzy` where no requested symbol matches.** stdout is one `[]` for
  `json`, header only (`name,kind,file,line,column`) for `csv`, and zero bytes for
  `paths`. With several symbols that all miss, there is still exactly one `[]` or
  one header.
- **R3. `find --fuzzy` where some symbols match and some do not.** In a structured
  format, a missing symbol adds nothing to stdout. Output for the symbols that
  match is unchanged.
- **R4. `list` on a file with no symbols.** stdout is `[]` for `json`, header only
  (`name,kind,line,column`) for `csv`, and zero bytes for `paths`.
- **R5. `members` where no requested symbol is a class.** stdout is `[]` for `json`,
  header only (`class,member,kind,signature,line,column`) for `csv`, and zero bytes
  for `paths`. This covers both an unknown symbol and a symbol that is not a class.
  The existing stderr messages stay as they are.
- **R6. No blank line for `paths`.** When there are no paths to print, `find` (one or
  several symbols), `show`, `refs` and `calls` also write zero bytes to stdout.
- **R7. Message on stderr.** In the cases of R1 to R4, the existing "No results
  found" or "No symbols found" sentence for each miss goes to stderr in structured
  formats and never to stdout.
- **R8. Human output unchanged.** With `--format human`, stdout and stderr are the
  same as before for every command. MCP tool output, which uses the human format, is
  unchanged too.
- **R9. Exit code unchanged.** A query that matches nothing still exits 0, as
  `docs/src/commands/overview.md` documents.
- **R10. Tests.** Regression tests, written first and failing without the fix, check
  exact stdout for R1, R2, R4 and R5 in all three formats, and for R6 in `paths`. JSON
  is checked by parsing it. Integration tests that run the binary check the
  stdout/stderr split and exit code 0. Existing assertions are not weakened.
- **R11. Docs.** The `--format` entry in `docs/src/commands/overview.md` says what each
  structured format prints when nothing matches, and that the message goes to stderr.
  One `kind: fixed` file is added to `release-notes/`, following `CLAUDE.md`.

## No-gos

- No new or changed exit codes.
- No change to the JSON or CSV shape of results that were found, or to the empty JSON
  and CSV that `refs`, `show`, `calls` and multi-symbol `find` already produce. No new
  wrapper such as `{"results": []}`.
- No fix for other prose in successful structured output: the `Document outline for`
  line of `list` and the `=== symbol ===` headings of multi-symbol `find --fuzzy`.
- No change to error output for failures (exit codes 1, 2 and 3).
- No new formats or flags, and no daemon or LSP changes.
