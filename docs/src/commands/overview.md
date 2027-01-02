# Commands Overview

Type-aware Python code navigation (powered by ty)

## Usage

```
tyf [OPTIONS] <COMMAND>
```

## Global Options

**`--workspace`**
: Project root (default: auto-detect)

**`-v, --verbose`**
: Enable verbose output

**`--format`**
: Output format: human (default), json, csv, or paths

**`--detail`**
: Output detail level: condensed (token-efficient, default) or full (verbose)

**`--timeout`**
: Timeout in seconds for daemon operations (default: 30)

**`--color`**
: When to use colored output: auto (default), always, or never. Respects the `NO_COLOR` environment variable.

## Exit codes

| Code | Meaning |
|------|---------|
| `0` | At least one query returned a result. Also `calls` and `list` on an empty result |
| `1` | The invocation was valid, but no query returned a result (`find`, `show`, `refs` and `members` only) |
| `2` | Usage error (e.g. 2+ dots in a dotted symbol), or a runtime error (unreadable file, daemon unreachable, `ty` not installed) |
| `3` | The installed `ty` lacks a capability the command needs (see [calls](calls.md)) |

As in `grep`, a miss is not a failure: it has its own code, separate from errors.

**Several queries at once** exit 1 only when every one of them missed. If at least one returned a result, the exit code is 0 and each miss is still reported in the output.

**`calls` and `list` never exit 1.** A symbol `calls` cannot find, a symbol with no calls, and a file with no symbols all exit 0.

In a script, `||` runs a fallback when nothing was found:

```bash
tyf find calculate_sum || grep -rn "calculate_sum" docs/
```

`||` also runs the fallback on codes 2 and 3. Check `$?` to tell a miss from an error.

## Commands

**[show](show.md)**
: Definition, type signature, and usages of a symbol by name

**[find](find.md)**
: Find where a symbol is defined by name (--fuzzy for partial matching)

**[refs](refs.md)**
: All usages of a symbol across the codebase (by name or file:line:col)

**[members](members.md)**
: Public interface of a class: methods, properties, and class variables

**[calls](calls.md)**
: Call tree of a symbol: what it calls (`--in` for what calls it)

**[list](list.md)**
: All functions, classes, and variables defined in a file

**[mcp](mcp.md)**
: Serve the same commands as an MCP server over stdio (see [MCP server](../mcp.md))

**[daemon](daemon.md)**
: Manage the background LSP server (auto-starts on first use)

**[guide](guide.md)**
: Agent-facing instructions: setup, then the command reference
