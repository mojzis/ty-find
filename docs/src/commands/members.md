# members

Public interface of a class -- methods with signatures, properties, and class variables with types. Like 'list' scoped to a class, with type info included.

Excludes private (_prefixed) and dunder (__dunder__) members by default; use --all to include everything.

Note: only shows members defined directly on the class, not inherited members.

Examples:
  tyf members MyClass
  tyf members MyClass UserService        # multiple classes
  tyf members MyClass --all              # include __init__, __repr__, etc
  tyf members MyClass -f src/models.py   # narrow to one file

## Usage

```
tyf members <SYMBOLS> [OPTIONS]
```

## Arguments

**`<symbols>`** *(required)*
: Class name(s) to show (supports multiple classes)

## Options

**`-f, --file`**
: Narrow the search to a specific file (searches whole project if omitted)

**`--all`**
: Include dunder methods and private members (excluded by default)

## Examples

```bash
# Show public interface of a class
tyf members MyClass

# Multiple classes at once
tyf members MyClass UserService

# Include dunder methods and private members
tyf members MyClass --all

# Narrow to a specific file
tyf members MyClass --file src/models.py
```

## Output format

The default text output groups members by category:

```
MyClass (src/models.py:15:1)
  Methods:
    calculate_total(self, items: list[Item]) -> Decimal    :42:5
    validate(self) -> bool                                 :58:5
  Properties:
    name: str                                              :20:5
    is_active: bool                                        :23:5
  Class variables:
    MAX_RETRIES: int = 3                                   :16:5
```

Line/col references on the right allow jumping to the source.

## Unresolved types

When ty cannot resolve a type — most often because a third-party library's
stubs are not installed in the analyzed environment — it would normally report
the type as `Unknown`. Instead of surfacing that, `tyf` substitutes the literal
type annotation as written in the source file:

```
Workshop (src/workshop.py:4:1)
  Methods:
    build(self) -> pa.Table                                :7:5     # source said `-> pa.Table`
  Class variables:
    default_table: pa.Table                                :5:5
```

This works without the analyzed project's dependencies or stubs installed —
only the source file is read. If a member genuinely has no annotation in
source, it is marked `(unannotated)` rather than `Unknown`.

## Limitations

- Only shows members defined directly on the class, not inherited members (MRO traversal is not yet supported by ty's LSP)
- Type signatures come from hover, so they require ty to have analyzed the file
- When a type cannot be resolved, the literal source annotation is shown in place of `Unknown`; `(unannotated)` marks a member with no source annotation

## Exit code

A name that matches no class exits 1. This includes a name that exists but is
not a class, such as a function: a hint on stderr says so. With several names,
the exit code is 1 only if all of them miss. A class with no public members
exits 0. See [Exit codes](overview.md#exit-codes).

## See also

- [Commands Overview](overview.md)
- [show](show.md) -- for definition, type, and usages of any symbol
- [list](list.md) -- for all symbols in a file
