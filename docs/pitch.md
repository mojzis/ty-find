---
title: "Subclasses / overrides command (type hierarchy), without raising the ty floor"
issue: 166
scenario: small
---

# Type hierarchy commands: `tyf subs` and `tyf impls`

## Problem

Before changing a base class or an abstract method, you need to know which
classes inherit from it and which methods override it. `tyf` cannot answer
either: `refs` mixes subclasses with every other mention, and `members` shows
only what one class defines itself. Agents fall back to grepping for
`class X(Base)`, which misses indirect subclasses and aliased imports.

ty's language server already has the answers, but only in newer versions. At ty
1.0.0, on `test_project/protocols.py`:

| LSP request | Result |
|---|---|
| `textDocument/prepareTypeHierarchy` + `typeHierarchy/subtypes` on `Widget` | `Button`, `TextInput` |
| `typeHierarchy/supertypes` on `Widget` | `ABC`, in typeshed |
| `textDocument/implementation` on `Shape.area` | the base method and both overrides |

`typeHierarchyProvider` is absent at 0.0.18 and present at 0.0.49.
`implementationProvider` is absent at 0.0.49 and present at 0.0.73. Users on
older ty must lose nothing. `tyf calls` already solves the same version problem
and is the pattern to follow.

## Appetite

One orch run, about three phases:

1. Find the exact first ty version for each capability; add the version data,
   LSP client methods and capability gates.
2. `tyf subs`, end to end.
3. `tyf impls`, end to end, plus the remaining docs.

## Decisions

- Two commands: `subs` for classes, `impls` for methods. Each is gated on its
  own capability, so `subs` works on versions that lack `implementation`.
- CLI only, no MCP tools, for the same reason as `calls`: the features need a
  ty above the floor.
- No fallback on older ty. The command reports that it is unsupported.

## Requirements

### Versions and gating

- **R1** The first ty version advertising `typeHierarchyProvider`, and the first
  advertising `implementationProvider`, are found by checking the `initialize`
  result of real ty releases, including the release just before each boundary.
  The requests are also run at each boundary version to confirm they work. The
  method and results go in `docs/dev/TY_VERSIONS.md`.
- **R2** Both minimum versions are in `capabilities` in `ci/ty-versions.json`, as
  `type_hierarchy` and `implementation`. The mirrored constants in the product
  and in `tests/integration/common.rs` match them. `floor` and the CI matrix
  versions do not change.
- **R3** The LSP client records both capabilities from the `initialize` result,
  next to `callHierarchyProvider`. The commands are gated on the advertised
  capability, never on a version comparison.
- **R4** Without the needed capability, `subs` or `impls` exits `3` through the
  structured `unsupported_by_ty` error. The message names the feature, the
  installed ty version and the minimum version. It never prints an empty result.
  Unit tests cover this for both features without needing an old ty.

### `tyf subs`

- **R5** `tyf subs Widget` prints `Widget` as the root with `Button` and
  `TextInput` below it, each with its `file:line:column`. Subclasses of
  subclasses are nested as a tree, in a stable order. A fixture with at least
  two levels of inheritance tests this.
- **R6** `tyf subs Widget --up` prints supertypes instead. Types outside the
  workspace are marked `(external)` and are not expanded, as in `calls`.
- **R7** The walk always terminates. A class reached by two paths (diamond
  inheritance) is expanded once and marked with `↑` afterwards, as in `calls`.
  Any depth limit is documented, and output cut short by it says so.
- **R8** A class with no subclasses prints an explicit "no subclasses" line and
  exits `0`. This is distinct from a symbol that was not found, and from R4.
- **R9** A symbol that is not a class gets a message saying so, not "no
  subclasses".

### `tyf impls`

- **R10** `tyf impls Shape.area` lists `Shape.area`, `Circle.area` and
  `Rectangle.area`, each with its class name and `file:line:column`, in a stable
  order. The queried method is distinguishable from the others.
- **R11** A method with no overrides is listed alone with an explicit "no
  overrides" line, exit `0`.
- **R12** `impls` takes `Class.method`. An argument without a dot is a usage
  error, exit `2`, whose message points to `tyf subs` for classes.

### Both commands

- **R13** Both accept several symbols in one call, `--file` to narrow the lookup,
  and the one-level dotted notation rules of the other symbol commands. Unknown
  symbols are reported as `calls` reports them.
- **R14** Both support `--format human`, `json`, `csv` and `paths`. In JSON, the
  facts shown as markers in human output (external, already expanded, queried
  method) are explicit fields.
- **R15** The first query after a daemon start gives the same answer as a warm
  one, using the existing warmup retry.
- **R16** Results are nominal only: a class that satisfies a `Protocol` without
  inheriting from it is not found. The help text and docs of both commands say
  so, and so does the human output when the queried class, or the class of the
  queried method, is a `Protocol`. Tested with `Drawable`, which `Canvas`
  satisfies structurally.

### Tests, compatibility and docs

- **R17** Integration tests for each command run against a real ty and skip, with
  a printed reason, when the installed ty predates that command's capability.
  Any new test binary is registered in `Cargo.toml` and in every job of
  `.github/workflows/ty-version-matrix.yml` that lists the suites.
- **R18** The new tests are run, not skipped, on a ty that has both capabilities.
  The integration suite also passes at 0.0.15 and 0.0.18. The locked dev ty is
  0.0.18, where the new tests skip, so a green default run is not enough
  evidence. `uv.lock` keeps its ty pin.
- **R19** Existing commands keep their output, exit codes and MCP tools. No
  existing test assertion is loosened.
- **R20** Both commands are documented wherever `calls` is: the command pages and
  overview, `SUMMARY.md`, `README.md`, `llms.txt`, `docs/guide/use.md`, the shared
  CLAUDE.md snippet and the daemon method table. Each states the minimum ty
  version where `calls` does. `docs/src/mcp.md` and the `mcp` help say the new
  commands are CLI only.
- **R21** One release note of kind `added` covers the commands and passes the
  `relnotes` check.

## No-gos

- Raising the ty floor, or changing which versions block CI.
- A ripgrep or other fallback for older ty.
- Structural (Protocol) matching done by `tyf` itself.
- MCP tools for `subs` or `impls`, or for `calls`.
- New flags on `members` or `show`.
- Other unused ty capabilities, such as rename.
