# list

All functions, classes, and variables defined in a file — like a table of contents for your code.

Examples:
  tyf list src/services/user.py

## Usage

```
tyf list <FILE>
```

## Arguments

**`<file>`** *(required)*
:

## Examples

```bash
# List all symbols in a file
tyf list main.py
```

## Exit code

A file with no symbols exits 0; a file that cannot be read exits 2. See
[Exit codes](overview.md#exit-codes).

## See also

- [Commands Overview](overview.md)
