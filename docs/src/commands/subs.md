# subs

Subclass tree of a class: every class that inherits from it, directly or indirectly, across the project. With `--up`, what it inherits from.

Use it before changing a base class. Searching for `class X(Base)` misses indirect subclasses and aliased imports; `subs` finds both.

Only inheritance counts. A class that matches a `Protocol` without inheriting from it is not shown (see [Limitations](#limitations)).

Requires a `ty` with type-hierarchy support (**ty 0.0.20 or newer**).

## Usage

```
tyf subs <SYMBOLS> [OPTIONS]
```

## Arguments

**`<symbols>`** *(required)*
: Class name(s). Use `Outer.Inner` (one level) for a nested class

## Options

**`--up`**
: Show what the class inherits from instead

**`-f, --file`**
: Only look up classes defined in this file. The tree still covers the whole project. A relative path is resolved against the working directory, then against the workspace root

## Examples

```bash
# Everything that inherits from Widget
tyf subs Widget

# What Widget inherits from
tyf subs Widget --up

# A nested class
tyf subs Outer.Inner

# Several classes in one invocation
tyf subs Shape Widget

# The Widget defined in this file, if there are several
tyf subs Widget --file src/widgets.py

# Machine-readable
tyf --format json subs Widget
tyf --format csv subs Widget
```

## Output format

A tree, two spaces of indent per level:

```
Vehicle (hierarchy.py:4:7)
  LandVehicle (hierarchy.py:8:7)
    Amphibious (hierarchy.py:16:7)
      Hovercraft (hierarchy.py:20:7)
    Rover (hierarchy.py:24:7)
      MarsRover (hierarchy.py:28:7)
  WaterVehicle (hierarchy.py:12:7)
    Amphibious ↑
  Rover ↑
  Tram (hierarchy_remote.py:6:7)
```

Subclasses are sorted by file and line. With `--up`, base classes are in the order the class lists them.

| Marker | Meaning |
|--------|---------|
| `↑` | Already expanded elsewhere in this tree; its subclasses are shown there. Exception: a class whose subtree was cut by the depth limit is expanded again when it is met closer to the root |
| `(external)` | Defined outside the workspace or in `site-packages`; not expanded |
| `(depth limit)` | Has more classes below it, more than 20 levels from the root. Query that class to see them |

If several classes have the same name, each one gets its own tree. A class you ask for is always located and expanded, even if it is external itself.

When there is no tree to show, the output says why:

| Output | Meaning |
|--------|---------|
| `(no subclasses)`, `(no superclasses)` | The class exists and nothing is there |
| `'area' is a method, not a class.` | The name belongs to something else |
| `No symbol found for: X` | Nothing has that name |
| `ty returned no type hierarchy for 'X'.` | The class exists, but `ty` gave no answer for it, for example because of a decorator that returns something else |

`--format json` has one entry per symbol with a `status` (`found`, `not_found`, `not_a_class`, `no_hierarchy`). Every class in `roots` and `children` has the booleans `external`, `deduped` and `truncated`, and every root also has `protocol`. Positions are 0-based.

`--format csv` has the columns `symbol,depth,name,file,line,column,flag`, where `flag` is `external`, `deduped`, `truncated` or empty. `--format paths` lists the files. In both, the messages for "not a class" and "no type hierarchy" go to stderr, and a name that is not found prints nothing.

## Exit codes

| Code | Meaning |
|------|---------|
| `0` | Success, including all the cases in the table above |
| `1` | Runtime error, for example a missing `--file` or a timeout |
| `2` | Usage error, for example 2+ dots in a name |
| `3` | The installed `ty` is older than 0.0.20. The message names both versions |

## Limitations

- **Protocols are matched by inheritance only.** In `test_project`, `Canvas` has
  the `draw` method the `Drawable` protocol asks for but does not inherit from
  it, so `tyf subs Drawable` does not list it. When listing subclasses, the
  output has a note if the class you asked for is a `Protocol`. With `--up`
  there is no note, because nothing is missing from that list. The check goes by
  the name `Protocol`, so a class of that name from another library can also get
  the note; the tree is not affected.
- **Standard library classes cannot be looked up by name.** `tyf subs ValueError`
  reports "not found". They do appear in `--up` output, as `(external)`.
- **Directories without `__init__.py` need ty 0.0.85 or newer.** An older `ty`
  does not report the subclasses defined in them.
- **Edits made while the daemon is running can be missed.** If a result does not
  match the code, run `tyf daemon stop` and query again.
- **Paths with a space or another character that URIs escape need `--file`.**
  Without it the command fails. With it, only a `%` escape (such as `%20`), `#`
  or `?` in the path fails. Both are errors, never a partial tree
  ([#190](https://github.com/mojzis/ty-find/issues/190)).
- **The tree stops 20 levels below the root.** There is no option to change this.
- **Very large hierarchies can hit the 30-second timeout**, which is an error,
  never a partial tree. Raise it with the global option: `tyf --timeout 120 subs Base`.

## See also

- [Commands Overview](overview.md)
- [members](members.md) -- what one class defines itself
- [refs](refs.md) -- every mention of a class, not only subclasses
