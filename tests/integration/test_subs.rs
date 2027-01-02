//! Integration tests for `tyf subs`, the type-hierarchy command.
//!
//! These drive the real `tyf` binary against a real `ty` over `test_project`
//! and temporary projects. The suite skips on a `ty` older than 0.0.20
//! (`common::has_type_hierarchy`). What `ty` returns per version is recorded in
//! `docs/dev/TY_VERSIONS.md`.

#[path = "common.rs"]
mod common;

use assert_cmd::cargo::cargo_bin_cmd;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn test_project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test_project")
}

/// Run `tyf` in `workspace` and return `(stdout, stderr, exit code)`.
///
/// The working directory is the workspace, so paths print relative to it.
fn run_in(workspace: &Path, args: &[&str]) -> (String, String, i32) {
    let output = cargo_bin_cmd!("tyf")
        .current_dir(workspace)
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .output()
        .expect("failed to run tyf");
    (
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
        output.status.code().expect("tyf was killed"),
    )
}

/// Run `tyf` in `workspace` and return stdout, asserting success and a clean stderr.
fn stdout_in(workspace: &Path, args: &[&str]) -> String {
    let (stdout, stderr, code) = run_in(workspace, args);
    assert_eq!((code, stderr.as_str()), (0, ""), "tyf {args:?} failed:\n{stdout}");
    stdout
}

/// [`stdout_in`] for `test_project`.
fn subs(args: &[&str]) -> String {
    stdout_in(&test_project_root(), args)
}

/// `name (file:line:col)`, with the position read from the fixture.
fn located(file: &str, name: &str) -> String {
    let source = std::fs::read_to_string(test_project_root().join(file)).expect("fixture exists");
    let is_definition = |line: &&str| {
        line.strip_prefix("class ")
            .and_then(|rest| rest.strip_prefix(name))
            .is_some_and(|rest| rest.starts_with(['(', ':']))
    };
    let index = source.lines().position(|line| is_definition(&line)).expect("class in fixture");
    format!("{name} ({file}:{}:7)", index + 1)
}

/// A temporary project with these files, all written before the first query.
fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create a temporary project");
    write_project(dir.path(), files);
    dir
}

/// Write these files and a `pyproject.toml` into `root`, creating directories.
fn write_project(root: &Path, files: &[(&str, &str)]) {
    std::fs::create_dir_all(root).expect("create the project directory");
    std::fs::write(root.join("pyproject.toml"), "[project]\nname = \"scratch\"\n")
        .expect("write pyproject.toml");
    for (name, content) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().expect("has a parent")).expect("create directory");
        std::fs::write(path, content).expect("write file");
    }
}

/// The tree documented for the `Vehicle` fixture.
fn vehicle_tree() -> String {
    let at = |name| located("hierarchy.py", name);
    format!(
        "{}\n  {}\n    {}\n      {}\n    {}\n      {}\n  {}\n    Amphibious \u{2191}\n  \
         Rover \u{2191}\n  {}\n",
        at("Vehicle"),
        at("LandVehicle"),
        at("Amphibious"),
        at("Hovercraft"),
        at("Rover"),
        at("MarsRover"),
        at("WaterVehicle"),
        located("hierarchy_remote.py", "Tram"),
    )
}

#[tokio::test]
async fn test_subs_trees() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }

    // Indirect subclasses, both diamonds, and one through an aliased import.
    assert_eq!(subs(&["subs", "Vehicle"]), vehicle_tree());

    let at = |name| located("protocols.py", name);
    assert_eq!(
        subs(&["subs", "Widget"]),
        format!("{}\n  {}\n  {}\n", at("Widget"), at("Button"), at("TextInput"))
    );
}

#[tokio::test]
async fn test_subs_up() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }

    assert_eq!(
        subs(&["subs", "Widget", "--up"]),
        format!("{}\n  ABC (external)\n", located("protocols.py", "Widget"))
    );

    // Bases in declaration order, and the shared one expanded once.
    let at = |name| located("hierarchy.py", name);
    assert_eq!(
        subs(&["subs", "Hovercraft", "--up"]),
        format!(
            "{}\n  {}\n    {}\n      {}\n        object (external)\n    {}\n      \
             Vehicle \u{2191}\n",
            at("Hovercraft"),
            at("Amphibious"),
            at("LandVehicle"),
            at("Vehicle"),
            at("WaterVehicle"),
        )
    );
}

/// Declaration order differs from file order here, and a library inside the
/// project's own `.venv` is not the project's code.
#[tokio::test]
async fn test_subs_up_declaration_order_and_site_packages() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let dir = project(&[
        (".venv/pyvenv.cfg", "home = /usr/bin\nversion = 3.12.0\n"),
        (".venv/lib/python3.12/site-packages/mylib.py", "class LibBase:\n    pass\n"),
        (
            "m.py",
            "from mylib import LibBase\n\n\
             class Right: ...\nclass Left: ...\n\
             class Rev(Left, Right): ...\nclass Mine(LibBase): ...\n",
        ),
    ]);
    assert_eq!(
        stdout_in(dir.path(), &["subs", "Rev", "Mine", "--up"]),
        "Rev (m.py:5:7)\n  Left (m.py:4:7)\n    object (external)\n  Right (m.py:3:7)\n    \
         object (external)\n\nMine (m.py:6:7)\n  LibBase (external)\n"
    );
}

/// `@print` makes the name refer to `None`. Some ty versions then answer with
/// `NoneType`, which must not be shown as if it had been asked for.
#[tokio::test]
async fn test_subs_never_answers_for_another_class() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let dir = project(&[("m.py", "@print\nclass Odd: ...\n")]);
    let out = stdout_in(dir.path(), &["subs", "Odd"]);
    assert!(
        out == "Odd (m.py:2:7)\n  (no subclasses)\n"
            || out == "ty returned no type hierarchy for 'Odd'.\n",
        "{out}"
    );
}

/// Each way of having nothing to show has its own message, and one of them
/// does not stop the other symbols.
#[tokio::test]
async fn test_subs_nothing_to_show() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }

    let at = |name| located("protocols.py", name);
    let args = ["subs", "Button", "no_such_name", "calculate_total_area", "Shape.area", "Shape"];
    assert_eq!(
        subs(&args),
        format!(
            "{}\n  (no subclasses)\n\n\
             No symbol found for: no_such_name\n\n\
             'calculate_total_area' is a function, not a class.\n\n\
             'Shape.area' is a method, not a class.\n\n\
             {}\n  {}\n  {}\n",
            at("Button"),
            at("Shape"),
            at("Circle"),
            at("Rectangle"),
        )
    );

    // A symbol typed twice is answered once.
    assert_eq!(
        subs(&["subs", "Button", "Button"]),
        format!("{}\n  (no subclasses)\n", at("Button"))
    );
}

/// `Canvas` satisfies `Drawable` without inheriting from it.
#[tokio::test]
async fn test_subs_protocol_is_nominal_only() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    assert_eq!(
        subs(&["subs", "Drawable"]),
        format!(
            "{}\n  (no subclasses)\n  (Drawable is a Protocol: classes that match it without \
             inheriting from it are not shown)\n",
            located("protocols.py", "Drawable")
        )
    );

    let dir = project(&[(
        "p.py",
        "import typing as t\nfrom typing import Protocol as P, TypeVar\n\nT = TypeVar('T')\n\n\
         class Multi(\n    t.Sized,\n    t.Protocol[T],\n): ...\n\
         class Aliased(P): ...\nclass Inherits(Aliased): ...\n",
    )]);
    let json = stdout_in(dir.path(), &["--format", "json", "subs", "Multi", "Aliased", "Inherits"]);
    let json: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    let protocol = |index: usize| json["entries"][index]["roots"][0]["protocol"].as_bool();
    assert_eq!([0, 1, 2].map(protocol), [Some(true), Some(true), Some(false)]);
}

#[tokio::test]
async fn test_subs_file_and_dotted_names() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }

    let widget = subs(&["subs", "Widget"]);
    let absolute = test_project_root().join("protocols.py");
    let absolute = absolute.to_str().expect("UTF-8 path");
    assert_eq!(subs(&["subs", "Widget", "--file", absolute]), widget);
    assert_eq!(subs(&["subs", "Widget", "--file", "protocols.py"]), widget);
    assert_eq!(
        subs(&["subs", "Widget", "Shape.area", "--file", "models.py"]),
        "No symbol found for: Widget\n\nNo symbol found for: Shape.area\n"
    );
    assert_eq!(
        subs(&["subs", "Shape.area", "--file", "protocols.py"]),
        "'Shape.area' is a method, not a class.\n"
    );

    // Relative to a working directory that is not the workspace root.
    let output = cargo_bin_cmd!("tyf")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--workspace", "test_project", "subs", "Widget"])
        .args(["--file", "test_project/protocols.py"])
        .output()
        .expect("failed to run tyf");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        widget.replace("protocols.py", "test_project/protocols.py")
    );

    let dir = project(&[
        ("a.py", "class Outer:\n    class Inner: ...\n    class Sub(Inner): ...\n"),
        ("b.py", "import functools\n\n\n@functools.total_ordering\nclass Inner: ...\n"),
    ]);
    let nested = "Inner (a.py:2:11)\n  Sub (a.py:3:11)\n";
    assert_eq!(stdout_in(dir.path(), &["subs", "Outer.Inner"]), nested);
    assert_eq!(stdout_in(dir.path(), &["subs", "Outer.Inner", "--file", "a.py"]), nested);
    // The bare name finds both, in file order, past the decorator.
    assert_eq!(
        stdout_in(dir.path(), &["subs", "Inner"]),
        format!("{nested}\nInner (b.py:5:7)\n  (no subclasses)\n")
    );
}

/// The replacement class is at the same position in another file. That is not a
/// problem with the path, and it must not stop the other symbols.
#[tokio::test]
async fn test_subs_drops_a_replacement_class_from_another_file() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let dir = project(&[
        ("r.py", "# 1\n# 2\n# 3\n# 4\nclass Repl: ...\n"),
        ("h.py", "from r import Repl\n\n\ndef swap(cls) -> type[Repl]:\n    return Repl\n"),
        ("a.py", "from h import swap\n\n\n@swap\nclass Wrapped: ...\n\n\nclass Ok: ...\n"),
    ]);
    let out = stdout_in(dir.path(), &["subs", "Ok", "Wrapped"]);
    let ok = "Ok (a.py:8:7)\n  (no subclasses)\n\n";
    assert!(
        out == format!("{ok}Wrapped (a.py:5:7)\n  (no subclasses)\n")
            || out == format!("{ok}ty returned no type hierarchy for 'Wrapped'.\n"),
        "{out}"
    );
}

/// ty looks at another file when the path has URI syntax in it. That must be an
/// error, not a tree without the subclasses.
#[cfg(unix)]
#[tokio::test]
async fn test_subs_file_with_an_escape_in_the_path() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let parent = dir.path().canonicalize().expect("canonicalize");
    let source = "class Base: ...\nclass Mid(Base): ...\n";
    // The file ty reads instead of the one in `per%20cent`, with the class at
    // another position.
    write_project(&parent.join("per cent"), &[("a.py", "\n\nclass Base: ...\n")]);

    for (name, format) in
        [("per%20cent", "human"), ("per%20cent", "json"), ("hash#dir", "human"), ("q?dir", "human")]
    {
        let root = parent.join(name);
        write_project(&root, &[("a.py", source)]);
        let (stdout, stderr, code) =
            run_in(&root, &["--format", format, "subs", "Base", "--file", "a.py"]);
        assert_eq!((stdout.as_str(), code), ("", 1), "{stderr}");
        let file = root.join("a.py");
        assert!(stderr.contains(file.to_str().expect("UTF-8 path")), "{stderr}");
        assert!(stderr.contains("https://github.com/mojzis/ty-find/issues/190"), "{stderr}");
    }
}

/// Counterpart of the test above: ty escapes a space itself. A symlinked
/// `--file` is the file it points to.
#[cfg(unix)]
#[tokio::test]
async fn test_subs_file_with_a_space_or_a_symlink_in_the_path() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let dir = tempfile::tempdir().expect("create a temporary directory");
    let root = dir.path().canonicalize().expect("canonicalize").join("sp ace");
    write_project(&root, &[("a.py", "class Base: ...\nclass Mid(Base): ...\n")]);
    std::os::unix::fs::symlink("a.py", root.join("link.py")).expect("create a symlink");

    for file in ["a.py", "link.py"] {
        let tree = stdout_in(&root, &["subs", "Base", "--file", file]);
        let lines: Vec<&str> = tree.lines().collect();
        assert_eq!(lines.len(), 2, "{tree}");
        // The paths are still printed as ty escapes them (#190).
        assert!(lines[0].starts_with("Base (") && lines[0].ends_with("a.py:1:7)"), "{tree}");
        assert!(lines[1].starts_with("  Mid (") && lines[1].ends_with("a.py:2:7)"), "{tree}");
    }
}

#[tokio::test]
async fn test_subs_errors() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let root = test_project_root();

    for bad in ["a.b.c", ".a", "a."] {
        let (stdout, stderr, code) = run_in(&root, &["subs", bad]);
        assert_eq!((stdout.as_str(), code), ("", 2), "{bad}");
        assert!(stderr.contains("dotted notation supports one level only"), "{stderr}");
    }

    let (stdout, stderr, code) = run_in(&root, &["subs", "Widget", "--file", "nofile.py"]);
    assert_eq!((stdout.as_str(), code), ("", 1));
    assert_eq!(stderr, "Error: File not found: nofile.py\n");
}

#[tokio::test]
async fn test_subs_formats() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }

    let json = subs(&["--format", "json", "subs", "Vehicle", "Button", "nope", "Shape.area"]);
    let json: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    assert_eq!(json["direction"], "subtypes");
    let entries = json["entries"].as_array().expect("entries");
    let statuses: Vec<_> = entries.iter().map(|e| e["status"].as_str().unwrap_or("")).collect();
    assert_eq!(statuses, ["found", "found", "not_found", "not_a_class"]);
    let children = entries[0]["roots"][0]["children"].as_array().expect("children");
    let summary: Vec<_> = children
        .iter()
        .map(|c| (c["name"].as_str().unwrap_or(""), c["deduped"].as_bool()))
        .collect();
    assert_eq!(
        summary,
        [
            ("LandVehicle", Some(false)),
            ("WaterVehicle", Some(false)),
            ("Rover", Some(true)),
            ("Tram", Some(false)),
        ]
    );

    let csv = subs(&["--format", "csv", "subs", "Vehicle"]);
    let rows: Vec<&str> = csv.lines().collect();
    assert_eq!(rows[0], "symbol,depth,name,file,line,column,flag");
    assert_eq!(rows.len(), 11, "a header and ten classes:\n{csv}");
    assert!(rows.iter().all(|row| row.split(',').count() == 7), "{csv}");
    assert_eq!(rows[1], "Vehicle,0,Vehicle,hierarchy.py,4,7,");
    assert!(rows[9].starts_with("Vehicle,1,Rover,hierarchy.py,"), "{csv}");
    assert!(rows[9].ends_with(",deduped"), "{csv}");

    assert_eq!(
        subs(&["--format", "paths", "subs", "Vehicle"]),
        "hierarchy.py\nhierarchy_remote.py\n"
    );

    let (stdout, stderr, code) =
        run_in(&test_project_root(), &["--format", "csv", "subs", "Shape.area", "nope"]);
    assert_eq!(stdout, "symbol,depth,name,file,line,column,flag\n");
    assert_eq!(stderr, "'Shape.area' is a method, not a class.\n");
    assert_eq!(code, 0);
}

/// A chain of exactly 20 levels is complete; one more is cut and says so.
#[tokio::test]
async fn test_subs_depth_limit() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let mut source = String::from("class K0: ...\n");
    for i in 1..=24 {
        writeln!(source, "class K{i}(K{}): ...", i - 1).expect("write to a string");
    }
    let dir = project(&[("chain.py", &source)]);

    let cut = stdout_in(dir.path(), &["subs", "K0"]);
    assert_eq!(cut.lines().count(), 21, "{cut}");
    assert!(cut.ends_with("K20 (chain.py:21:7) (depth limit)\n"), "{cut}");
    assert_eq!(cut.matches("(depth limit)").count(), 1, "{cut}");

    let complete = stdout_in(dir.path(), &["subs", "K4"]);
    assert_eq!(complete.lines().count(), 21, "{complete}");
    assert!(complete.ends_with("K24 (chain.py:25:7)\n"), "{complete}");
    assert!(!complete.contains("(depth limit)"), "{complete}");
}

/// The first query in a workspace starts a new ty, so this covers a cold start
/// without stopping the daemon the other tests use.
#[tokio::test]
async fn test_subs_cold_start_equals_warm() {
    common::require_ty();
    if !common::has_type_hierarchy() {
        return;
    }
    let dir = project(&[
        ("base.py", "class Base: ...\n"),
        ("one.py", "from base import Base as B\nclass One(B): ...\n"),
        // Without this, ty before 0.0.85 does not find the class next to it.
        ("pkg/__init__.py", ""),
        ("pkg/two.py", "import one\nclass Two(one.One): ...\n"),
    ]);
    let cold = stdout_in(dir.path(), &["subs", "Base"]);
    assert_eq!(cold, "Base (base.py:1:7)\n  One (one.py:2:7)\n    Two (pkg/two.py:2:7)\n");
    assert_eq!(stdout_in(dir.path(), &["subs", "Base"]), cold);
}
