# refs

All usages of a symbol across the codebase. Useful before renaming or removing code to understand the impact.

Use `Class.member` dotted notation (one level only) to narrow to a specific class member. Module-qualified names (`module.func`) and nested paths (`Outer.Inner.method`) are not supported; using 2+ dots is a usage error.

## Usage

```
# Position mode (exact)
tyf refs -f <FILE> -l <LINE> -c <COLUMN>

# Symbol mode (parallel search)
tyf refs <QUERIES>... [-f <FILE>]

# Stdin mode (pipe positions or symbol names)
... | tyf refs --stdin
```

## Arguments

| Argument | Description |
|----------|-------------|
| `<QUERIES>...` | Symbol names or `file:line:col` positions (auto-detected) |

## Options

| Option | Description |
|--------|-------------|
| `-f, --file` | File path (required for position mode, optional for symbol mode) |
| `-l, --line` | Line number (position mode, requires --file and --column) |
| `-c, --column` | Column number (position mode, requires --file and --line) |
| `--stdin` | Read queries from stdin (one per line) |
| `--include-declaration` | Include the declaration in the results |

## Examples

```bash
# Position mode: exact location
tyf refs -f main.py -l 10 -c 5

# Symbol mode: find references by name
tyf refs my_function

# Symbol mode: dotted notation for a specific method
tyf refs Calculator.add

# Symbol mode: multiple symbols searched in parallel
tyf refs my_function MyClass calculate_sum

# Auto-detected file:line:col positions (parallel)
tyf refs main.py:10:5 utils.py:20:3

# Mixed: positions and symbols together
tyf refs main.py:10:5 my_function

# Pipe from list
tyf list file.py --format csv \
  | awk -F, 'NR>1{printf "file.py:%s:%s\n",$3,$4}' \
  | tyf refs --stdin

# Pipe symbol names
tyf list file.py --format csv \
  | tail -n+2 | cut -d, -f1 \
  | tyf refs --stdin
```

## Dotted notation (`Class.member`)

In symbol mode, `Class.member` narrows references to a member of a specific
class (the container is resolved first, then its members), disambiguating a
method name that exists on several classes.

Limitations:

- **One level only** — `Outer.Inner.method` is not supported.
- **Module-qualified names (`module.func`) are not supported.**
- **2+ dots is a usage error** (stderr message + nonzero exit); so is a leading
  or trailing dot (`.foo`, `foo.`). `file:line:col` positions are unaffected —
  dots in a file path are not treated as dotted notation.
- A valid dotted query matching nothing exits 1 (normal "not found") with no
  fallback.

## Exit code

A query with no references, bare or dotted, exits 1. With several queries, the
exit code is 1 only if all of them miss. The declaration counts as a reference,
so a symbol that exists but is never used exits 0. References in test files
count too, even when the output only says how many were hidden. See
[Exit codes](overview.md#exit-codes).

## See also

- [Commands Overview](overview.md)
