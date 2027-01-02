#[path = "common.rs"]
mod common;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use std::io::Write as _;
use std::path::PathBuf;
use std::process;

/// Path to the shared test fixture at the repo root.
fn fixture_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("example.py")
}

/// Workspace root (repo root) used as the `--workspace` argument.
fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[tokio::test]
async fn test_find_command() {
    common::require_ty();

    // Find the `add` method in example.py
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("find")
        .arg("add")
        .arg("--file")
        .arg(fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(predicate::str::contains("add").eval(&stdout));
}

#[tokio::test]
async fn test_json_output() {
    common::require_ty();

    // Find `calculate_sum` with JSON output
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("--format")
        .arg("json")
        .arg("find")
        .arg("calculate_sum")
        .arg("--file")
        .arg(fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(predicate::str::contains("uri").eval(&stdout));
    assert!(predicate::str::contains("range").eval(&stdout));
}

#[tokio::test]
async fn test_show_command_with_file() {
    common::require_ty();

    // Show the `hello_world` function (--file path, uses SymbolFinder)
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Definition section must show the file location
    assert!(
        predicate::str::contains("example.py:1:").eval(&stdout),
        "show should find definition, got:\n{stdout}"
    );
    // Hover/Signature section must contain actual type info (not "(none)")
    assert!(
        predicate::str::contains("hello_world").eval(&stdout),
        "show should show type signature, got:\n{stdout}"
    );
    assert!(
        !predicate::str::contains("# Signature\n(none)").eval(&stdout),
        "hover should not be empty — type info must be returned, got:\n{stdout}"
    );
    // Reference count is always shown now (no -r needed)
    assert!(
        predicate::str::contains("# Refs:").eval(&stdout),
        "show should always show reference count summary, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_command_workspace_symbols() {
    common::require_ty();

    // Show `hello_world` WITHOUT --file (uses workspace symbols + find_name_column)
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("show").arg("hello_world");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Definition section must show the file location
    assert!(
        predicate::str::contains("example.py:1:").eval(&stdout),
        "show should find definition, got:\n{stdout}"
    );
    // Hover/Signature section must contain actual type info (not "(none)")
    assert!(
        !predicate::str::contains("# Signature\n(none)").eval(&stdout),
        "hover should not be empty — type info must be returned.\n\
         If this fails, find_name_column may have returned the wrong column.\n\
         Got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_class_workspace_symbols() {
    common::require_ty();

    // Show `Calculator` class WITHOUT --file — this is the case where
    // workspace symbols return column at "class" keyword, and find_name_column
    // must correct it to the "Calculator" name position for hover to work.
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("show").arg("Calculator");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should show as class kind
    assert!(
        predicate::str::contains("(class)").eval(&stdout),
        "Calculator should be identified as a class, got:\n{stdout}"
    );
    // Hover must return actual type info
    assert!(
        !predicate::str::contains("# Signature\n(none)").eval(&stdout),
        "hover should not be empty for Calculator class.\n\
         This tests that find_name_column correctly shifts from 'class' keyword \
         to 'Calculator' name.\nGot:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_command_with_references() {
    common::require_ty();

    // Show `hello_world` with --references to verify all three sections
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path())
        .arg("--references");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Definition
    assert!(
        predicate::str::contains("example.py:1:").eval(&stdout),
        "should find hello_world definition, got:\n{stdout}"
    );
    // Hover must have actual type info
    assert!(
        !predicate::str::contains("# Signature\n(none)").eval(&stdout),
        "show should return hover info, got:\n{stdout}"
    );
    // References section must show count and file summary
    assert!(
        predicate::str::contains("# Refs:").eval(&stdout),
        "show should show reference count, got:\n{stdout}"
    );
    assert!(
        predicate::str::contains("across").eval(&stdout),
        "should show 'N across M file(s)', got:\n{stdout}"
    );
    // With -r, individual refs should be listed with enclosing context
    assert!(
        predicate::str::contains("example.py:").eval(&stdout),
        "individual references should be displayed, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_references_by_position() {
    common::require_ty();

    // Find references to `hello_world` via its definition at line 1, col 5
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("refs")
        .arg("-f")
        .arg(fixture_path())
        .arg("-l")
        .arg("1")
        .arg("-c")
        .arg("5");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(predicate::str::contains("example.py").eval(&stdout));
}

#[tokio::test]
async fn test_references_by_symbol_name() {
    common::require_ty();

    // Find references to `calculate_sum` by symbol name
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("refs")
        .arg("calculate_sum")
        .arg("-f")
        .arg(fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(predicate::str::contains("calculate_sum").eval(&stdout));
}

#[tokio::test]
async fn test_references_multiple_symbols() {
    common::require_ty();

    // Find references to multiple symbols in one call (batched via daemon)
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("refs")
        .arg("hello_world")
        .arg("calculate_sum")
        .arg("-f")
        .arg(fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(predicate::str::contains("hello_world").eval(&stdout));
    assert!(predicate::str::contains("calculate_sum").eval(&stdout));
}

#[tokio::test]
async fn test_references_stdin_piping() {
    common::require_ty();

    // Pipe symbol names via stdin using std::process::Command
    let fixture = fixture_path();
    let bin = assert_cmd::cargo::cargo_bin!("tyf");
    let mut child = process::Command::new(bin)
        .arg("--workspace")
        .arg(workspace_root())
        .arg("refs")
        .arg("--stdin")
        .arg("-f")
        .arg(&fixture)
        .stdin(process::Stdio::piped())
        .stdout(process::Stdio::piped())
        .stderr(process::Stdio::piped())
        .spawn()
        .expect("failed to spawn tyf");

    {
        let stdin = child.stdin.as_mut().expect("failed to open stdin");
        writeln!(stdin, "hello_world").expect("failed to write to stdin");
        writeln!(stdin, "calculate_sum").expect("failed to write to stdin");
    }

    let output = child.wait_with_output().expect("failed to wait for tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(predicate::str::contains("hello_world").eval(&stdout));
    assert!(predicate::str::contains("calculate_sum").eval(&stdout));
}

#[tokio::test]
async fn test_references_file_line_col_format() {
    common::require_ty();

    // Use file:line:col auto-detection format
    let fixture = fixture_path();
    let position = format!("{}:1:5", fixture.display());
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("refs").arg(&position);

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(predicate::str::contains("example.py").eval(&stdout));
}

// ── Members command tests ──────────────────────────────────────────────

/// Path to the members test fixture.
fn members_fixture_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir.join("members_example.py")
}

#[tokio::test]
async fn test_members_command_basic() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("members")
        .arg("Animal")
        .arg("--file")
        .arg(members_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should show class name and file location
    assert!(
        predicate::str::contains("Animal").eval(&stdout),
        "should show class name, got:\n{stdout}"
    );
    // Should show Methods section with public methods
    assert!(
        predicate::str::contains("Methods:").eval(&stdout),
        "should have Methods section, got:\n{stdout}"
    );
    assert!(
        predicate::str::contains("speak").eval(&stdout),
        "should show speak method, got:\n{stdout}"
    );
    assert!(
        predicate::str::contains("describe").eval(&stdout),
        "should show describe method, got:\n{stdout}"
    );
    // Should NOT show dunder methods by default
    assert!(
        !predicate::str::contains("__init__").eval(&stdout),
        "should NOT show __init__ by default, got:\n{stdout}"
    );
    assert!(
        !predicate::str::contains("__repr__").eval(&stdout),
        "should NOT show __repr__ by default, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_members_command_all_flag() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("members")
        .arg("Animal")
        .arg("--all")
        .arg("--file")
        .arg(members_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // --all should include dunder methods
    assert!(
        predicate::str::contains("__init__").eval(&stdout),
        "--all should include __init__, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_members_command_non_class_error() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("members")
        .arg("standalone_function")
        .arg("--file")
        .arg(members_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Should print an error about not being a class
    assert!(
        predicate::str::contains("not a class").eval(&stderr),
        "should indicate it's not a class, got stderr:\n{stderr}"
    );
}

#[tokio::test]
async fn test_members_command_multiple_classes() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("members")
        .arg("Animal")
        .arg("Dog")
        .arg("--file")
        .arg(members_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    assert!(
        predicate::str::contains("Animal").eval(&stdout),
        "should show Animal class, got:\n{stdout}"
    );
    assert!(predicate::str::contains("Dog").eval(&stdout), "should show Dog class, got:\n{stdout}");
    assert!(
        predicate::str::contains("fetch").eval(&stdout),
        "should show Dog.fetch method, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_members_command_json_format() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("--format")
        .arg("json")
        .arg("members")
        .arg("Animal")
        .arg("--file")
        .arg(members_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    assert!(
        predicate::str::contains("\"class_name\"").eval(&stdout),
        "JSON should have class_name field, got:\n{stdout}"
    );
    assert!(
        predicate::str::contains("\"members\"").eval(&stdout),
        "JSON should have members field, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_members_command_csv_format() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("--format")
        .arg("csv")
        .arg("members")
        .arg("Animal")
        .arg("--file")
        .arg(members_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    assert!(
        predicate::str::contains("class,member,kind,signature,line,column").eval(&stdout),
        "CSV should have header, got:\n{stdout}"
    );
    assert!(
        predicate::str::contains("Animal,speak").eval(&stdout),
        "CSV should have speak member, got:\n{stdout}"
    );
}

/// Path to the fixture with unresolvable annotations.
fn unknown_types_fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("unknown_types_example.py")
}

#[tokio::test]
async fn test_members_substitutes_unknown_with_source_annotation() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("members")
        .arg("Workshop")
        .arg("--all")
        .arg("--file")
        .arg(unknown_types_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // `ty` cannot resolve `Widget`, so without substitution these would render
    // as `Unknown`. The literal source annotation must be shown instead. Assert
    // on the rendered type tokens (`-> Unknown`, `: Unknown`) rather than the
    // bare word, which can legitimately appear elsewhere (e.g. docstrings).
    assert!(
        !predicate::str::contains("-> Unknown").eval(&stdout),
        "Unknown must not leak into a return type, got:\n{stdout}"
    );
    assert!(
        !predicate::str::contains(": Unknown").eval(&stdout),
        "Unknown must not leak into a variable type, got:\n{stdout}"
    );

    // Simple unresolvable return type.
    assert!(
        predicate::str::contains("build(self) -> Widget").eval(&stdout),
        "should substitute return annotation, got:\n{stdout}"
    );
    // Generic over the unresolvable type.
    assert!(
        predicate::str::contains("build_many(self) -> list[Widget]").eval(&stdout),
        "should substitute generic return annotation, got:\n{stdout}"
    );
    // Multi-line signature: collapsed, with substituted return type.
    assert!(
        predicate::str::contains("build_with_options(self, name: str, count: int = 1) -> Widget")
            .eval(&stdout),
        "should handle multi-line signature, got:\n{stdout}"
    );
    // Stringized annotation: shown without quotes.
    assert!(
        predicate::str::contains("build_lazy(self) -> Widget").eval(&stdout),
        "should show stringized annotation contents, got:\n{stdout}"
    );
    // Class variable annotated with the unresolvable type.
    assert!(
        predicate::str::contains("default_widget: Widget").eval(&stdout),
        "should substitute class-variable annotation, got:\n{stdout}"
    );
    // Normally-resolvable type is unchanged.
    assert!(
        predicate::str::contains("resolved(self) -> str").eval(&stdout),
        "resolvable type must be unchanged, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_substitutes_unknown_with_source_annotation() {
    common::require_ty();

    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("build")
        .arg("--file")
        .arg(unknown_types_fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    assert!(
        predicate::str::contains("-> Widget").eval(&stdout),
        "show should surface source annotation, got:\n{stdout}"
    );
    assert!(
        !predicate::str::contains("-> Unknown").eval(&stdout),
        "Unknown must not leak into show output, got:\n{stdout}"
    );
}

// ── Reference count and enrichment tests ───────────────────────────

#[tokio::test]
async fn test_show_shows_reference_count_without_r_flag() {
    common::require_ty();

    // Show WITHOUT --references should still show reference count
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should show "# Refs: N across M file(s)" even without -r
    assert!(
        predicate::str::contains("# Refs:").eval(&stdout),
        "show should always show ref count, got:\n{stdout}"
    );
    assert!(
        predicate::str::contains("across").eval(&stdout)
            || predicate::str::contains("none").eval(&stdout),
        "should show 'N across M file(s)' or 'none', got:\n{stdout}"
    );
    // Without -r, should NOT show individual reference lines with file:line:col
    // (the definition line matches, but we check that there's no "(module scope)" or similar context)
    assert!(
        !predicate::str::contains("(module scope)").eval(&stdout)
            && !predicate::str::contains("--references-limit").eval(&stdout),
        "without -r, should not show individual refs or truncation message, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_references_with_limit_truncation() {
    common::require_ty();

    // Show with --references and --references-limit 1 to test truncation
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path())
        .arg("--references")
        .arg("--references-limit")
        .arg("1");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should show the count summary
    assert!(
        predicate::str::contains("# Refs:").eval(&stdout),
        "should show refs header, got:\n{stdout}"
    );
    // If there are more than 1 reference, should show truncation
    // (hello_world has at least 2 refs: definition + call in main)
    if predicate::str::contains("... and").eval(&stdout) {
        assert!(
            predicate::str::contains("--references-limit 0").eval(&stdout),
            "truncation message should mention --references-limit 0, got:\n{stdout}"
        );
    }
}

#[tokio::test]
async fn test_show_references_limit_zero_shows_all() {
    common::require_ty();

    // Show with --references --references-limit 0 should show all refs
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path())
        .arg("--references")
        .arg("--references-limit")
        .arg("0");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should NOT show truncation message
    assert!(
        !predicate::str::contains("... and").eval(&stdout),
        "--references-limit 0 should show all refs without truncation, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_enriched_refs_show_context() {
    common::require_ty();

    // Show with --references to check enclosing symbol context
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path())
        .arg("--references")
        .arg("--references-limit")
        .arg("0");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Each reference line should have a context in parentheses
    // e.g. "example.py:45:12 (main)" or "example.py:1:5 (module scope)"
    let refs_section = stdout.split("# Refs:").nth(1).unwrap_or("");
    let has_context = refs_section
        .lines()
        .any(|line| line.contains("example.py:") && (line.contains('(') && line.contains(')')));
    assert!(has_context, "references should include enclosing context, got:\n{stdout}");
}

#[tokio::test]
async fn test_show_module_scope_reference() {
    common::require_ty();

    // hello_world is defined at module scope — at least one ref should show "(module scope)"
    // since it's referenced in the file's top-level `if __name__` block or similar
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path())
        .arg("--references")
        .arg("--references-limit")
        .arg("0");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // At least one reference should be at module scope or in a function
    // (we just verify context parentheses are present for all displayed refs)
    let refs_section = stdout.split("# Refs:").nth(1).unwrap_or("");
    for line in refs_section.lines() {
        if line.contains("example.py:") && line.contains(':') {
            // Each ref line should have context
            assert!(
                line.contains('('),
                "each reference should have context in parentheses, got: {line}"
            );
        }
    }
}

#[tokio::test]
async fn test_references_command_with_limit() {
    common::require_ty();

    // References command with --references-limit
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("refs")
        .arg("hello_world")
        .arg("-f")
        .arg(fixture_path())
        .arg("--references-limit")
        .arg("1");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should show enriched refs with context
    assert!(
        predicate::str::contains("hello_world").eval(&stdout)
            || predicate::str::contains("reference").eval(&stdout),
        "should show references, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_references_command_enriched_context() {
    common::require_ty();

    // References command should show context for each reference
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("refs")
        .arg("hello_world")
        .arg("-f")
        .arg(fixture_path())
        .arg("--references-limit")
        .arg("0");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Each reference line should include enclosing context
    let has_context = stdout.lines().any(|line| line.contains("example.py:") && line.contains('('));
    assert!(has_context, "references should include context, got:\n{stdout}");
}

#[tokio::test]
async fn test_debug_flag_creates_log_file() {
    common::require_ty();

    // Run find with --debug flag
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("--debug")
        .arg("find")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path());

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "command failed: {stdout}\nstderr: {stderr}");

    // Debug log path is printed to stderr so it appears even on error
    let debug_line = stderr
        .lines()
        .find(|line| line.starts_with("Debug log: "))
        .expect("stderr should contain 'Debug log: ...' line");

    let log_path = debug_line.strip_prefix("Debug log: ").unwrap().trim();
    let log_content = std::fs::read_to_string(log_path).expect("debug log file should be readable");

    // Check for key sections (not line-by-line content)
    assert!(
        log_content.contains("CLI args:"),
        "debug log should contain CLI args section\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("Workspace resolution:"),
        "debug log should contain workspace resolution\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("Reproduction commands"),
        "debug log should contain reproduction commands\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("tyf daemon status"),
        "debug log should contain daemon status command\nLog:\n{log_content}"
    );

    // Clean up debug log file
    let _ = std::fs::remove_file(log_path);
}

#[tokio::test]
async fn test_debug_flag_with_daemon_logs_rpc() {
    common::require_ty();

    // Run find WITHOUT --file (uses daemon workspace symbols)
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("--debug").arg("find").arg("hello_world");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "command failed: {stdout}\nstderr: {stderr}");

    // Debug log path is printed to stderr so it appears even on error
    let debug_line = stderr
        .lines()
        .find(|line| line.starts_with("Debug log: "))
        .expect("stderr should contain 'Debug log: ...' line");

    let log_path = debug_line.strip_prefix("Debug log: ").unwrap().trim();
    let log_content = std::fs::read_to_string(log_path).expect("debug log file should be readable");

    // When using daemon, should log RPC request/response
    assert!(
        log_content.contains("Daemon connection:"),
        "debug log should contain daemon connection info\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("RPC request sent:"),
        "debug log should contain RPC request\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("RPC response received"),
        "debug log should contain RPC response\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("Result:"),
        "debug log should contain result summary\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("LSP details (daemon-side):"),
        "debug log should contain LSP trace from daemon\nLog:\n{log_content}"
    );
    assert!(
        log_content.contains("LSP method:"),
        "debug log should contain LSP method\nLog:\n{log_content}"
    );

    // Clean up debug log file
    let _ = std::fs::remove_file(log_path);
}

// ── Ripgrep early termination tests ────────────────────────────────

#[tokio::test]
async fn test_find_nonexistent_symbol_returns_quickly() {
    common::require_ty();

    // First, warm up the daemon with a known-good query so startup latency
    // doesn't affect our timing measurement.
    let mut warmup = cargo_bin_cmd!("tyf");
    warmup
        .arg("--workspace")
        .arg(workspace_root())
        .arg("find")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path());
    let _ = warmup.output().expect("warmup failed");

    // Now search for a symbol that definitely does not exist.
    // With the rg circuit-breaker, this should be fast (<300ms on warm daemon).
    let start = std::time::Instant::now();
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("find")
        .arg("this_symbol_absolutely_does_not_exist_xyz_12345");

    let output = cmd.output().expect("failed to run tyf");
    let elapsed = start.elapsed();

    // The command should succeed (exit 0) with no results
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // With rg early termination, this should complete well under 1 second.
    // Without it, the retry chain would take ~3 seconds.
    // Use a generous 2-second threshold to avoid flaky CI.
    assert!(
        elapsed.as_millis() < 2000,
        "non-existent symbol lookup took {}ms, expected <2000ms with rg early termination",
        elapsed.as_millis()
    );
}

#[tokio::test]
async fn test_find_existing_symbol_still_works_with_rg() {
    common::require_ty();

    // Ensure that the rg circuit-breaker does not interfere with finding
    // symbols that actually exist.
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("find").arg("hello_world");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");
    assert!(
        predicate::str::contains("hello_world").eval(&stdout),
        "should find hello_world, got:\n{stdout}"
    );
}

// ── Alias test ─────────────────────────────────────────────────────

#[tokio::test]
async fn test_inspect_alias_matches_show() {
    common::require_ty();

    // Warm-up run: the daemon's reference index must be populated before the two
    // comparison runs, otherwise the first invocation can report "Refs: none"
    // while the second (warm) one reports the real count — making the byte-for-byte
    // comparison below flaky. This first call discards its output and only serves
    // to warm the daemon for `hello_world`'s references.
    let mut warmup_cmd = cargo_bin_cmd!("tyf");
    warmup_cmd
        .arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path());
    let warmup_output = warmup_cmd.output().expect("failed to run tyf warm-up");
    assert!(
        warmup_output.status.success(),
        "warm-up command failed: {}",
        String::from_utf8_lossy(&warmup_output.stdout)
    );

    // Run with `show`
    let mut show_cmd = cargo_bin_cmd!("tyf");
    show_cmd
        .arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path());
    let show_output = show_cmd.output().expect("failed to run tyf show");
    let show_stdout = String::from_utf8_lossy(&show_output.stdout).to_string();
    assert!(show_output.status.success(), "show command failed: {show_stdout}");

    // Run with `inspect` (alias)
    let mut inspect_cmd = cargo_bin_cmd!("tyf");
    inspect_cmd
        .arg("--workspace")
        .arg(workspace_root())
        .arg("inspect")
        .arg("hello_world")
        .arg("--file")
        .arg(fixture_path());
    let inspect_output = inspect_cmd.output().expect("failed to run tyf inspect");
    let inspect_stdout = String::from_utf8_lossy(&inspect_output.stdout).to_string();
    assert!(inspect_output.status.success(), "inspect alias command failed: {inspect_stdout}");

    // Both should produce the same output
    assert_eq!(
        show_stdout, inspect_stdout,
        "inspect alias should produce identical output to show"
    );
}

// ==================== Dotted notation tests ====================

#[tokio::test]
async fn test_show_dotted_notation() {
    common::require_ty();

    // Show Calculator.add — should find the `add` method inside Calculator
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("show").arg("Calculator.add");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should find the method definition
    assert!(
        predicate::str::contains("example.py:").eval(&stdout),
        "dotted show should find Calculator.add, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_dotted_notation_nonexistent() {
    common::require_ty();

    // Show Calculator.nonexistent — should return empty (no fallback)
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("show").arg("Calculator.nonexistent");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should not find anything
    assert!(
        !predicate::str::contains("example.py:").eval(&stdout),
        "dotted show with nonexistent member should return empty, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_bare_name_still_works() {
    common::require_ty();

    // Bare name (no dot) should still work — no regressions
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("show").arg("calculate_sum");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    assert!(
        predicate::str::contains("example.py:").eval(&stdout),
        "bare name show should still work, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_find_dotted_notation() {
    common::require_ty();

    // Find Calculator.multiply — should find the method
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("find").arg("Calculator.multiply");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    assert!(
        predicate::str::contains("example.py:").eval(&stdout),
        "dotted find should find Calculator.multiply, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_refs_dotted_notation() {
    common::require_ty();

    // Refs for Calculator.multiply — should find references
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("refs").arg("Calculator.multiply");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    assert!(
        predicate::str::contains("example.py:").eval(&stdout),
        "dotted refs should find Calculator.multiply references, got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_show_mixed_dotted_and_bare() {
    common::require_ty();

    // Mix dotted and bare names: tyf show Calculator.add hello_world
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace")
        .arg(workspace_root())
        .arg("show")
        .arg("Calculator.add")
        .arg("hello_world");

    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "command failed: {stdout}");

    // Should find both symbols
    assert!(
        predicate::str::contains("hello_world").eval(&stdout),
        "mixed notation should find bare name, got:\n{stdout}"
    );
}

// ---------------------------------------------------------------------------
// One-level dotted-notation matrix (Class.member) across show / find / refs.
//
// Uses `dotted_fixture.py`, which defines two classes (`Database`, `Cache`)
// that each have a `get_data` method, so disambiguation can be verified.
// ---------------------------------------------------------------------------

/// `Database.get_data` and `Cache.get_data` live on these lines in the fixture.
const DATABASE_GET_DATA_LINE: &str = "dotted_fixture.py:10:";
const CACHE_GET_DATA_LINE: &str = "dotted_fixture.py:18:";

/// Result of running `tyf <cmd> <token>`: exit code plus captured streams.
struct DottedRun {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// Run `tyf <cmd> <token>` against the workspace and capture its outcome.
fn run_dotted(cmd_name: &str, token: &str) -> DottedRun {
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg(cmd_name).arg(token);
    let output = cmd.output().expect("failed to run tyf");
    DottedRun {
        success: output.status.success(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

#[tokio::test]
async fn test_dotted_disambiguation_across_commands() {
    common::require_ty();

    // For show and refs the definition appears as `file:line:col`; for find as
    // a numbered location. In every case Database.get_data must resolve to the
    // Database member (line 10) and never the same-named Cache member (line 18).
    for cmd_name in ["show", "find", "refs"] {
        let run = run_dotted(cmd_name, "Database.get_data");
        assert!(run.success, "`{cmd_name} Database.get_data` failed: {}{}", run.stdout, run.stderr);
        assert!(
            run.stdout.contains(DATABASE_GET_DATA_LINE),
            "`{cmd_name} Database.get_data` should resolve Database's member (line 10):\n{}",
            run.stdout
        );
        assert!(
            !run.stdout.contains(CACHE_GET_DATA_LINE),
            "`{cmd_name} Database.get_data` must NOT show Cache's same-named member (line 18):\n{}",
            run.stdout
        );
    }
}

#[tokio::test]
async fn test_dotted_nonexistent_member_clean_miss() {
    common::require_ty();

    // Database.nope: valid container, missing member → clean miss, exit 0, no fallback.
    for cmd_name in ["show", "find", "refs"] {
        let run = run_dotted(cmd_name, "Database.nope");
        assert!(
            run.success,
            "`{cmd_name} Database.nope` should exit 0 (clean miss), got:\n{}",
            run.stdout
        );
        assert!(
            !run.stdout.contains("dotted_fixture.py:"),
            "`{cmd_name} Database.nope` should not resolve to any location:\n{}",
            run.stdout
        );
    }
}

#[tokio::test]
async fn test_dotted_nonexistent_container_clean_miss() {
    common::require_ty();

    // Nonesuch.get_data: missing container → clean miss, exit 0, no fallback to
    // the bare `get_data` that exists on Database/Cache.
    for cmd_name in ["show", "find", "refs"] {
        let run = run_dotted(cmd_name, "Nonesuch.get_data");
        assert!(
            run.success,
            "`{cmd_name} Nonesuch.get_data` should exit 0 (clean miss), got:\n{}",
            run.stdout
        );
        assert!(
            !run.stdout.contains("dotted_fixture.py:"),
            "`{cmd_name} Nonesuch.get_data` must not fall back to Database/Cache members:\n{}",
            run.stdout
        );
    }
}

#[tokio::test]
async fn test_dotted_fuzzy_prefix_member_exact_container() {
    common::require_ty();

    // `find Calculator.mult --fuzzy`: container exact (Calculator), member by
    // prefix (mult → multiply). Should resolve within example.py.
    let mut cmd = cargo_bin_cmd!("tyf");
    cmd.arg("--workspace").arg(workspace_root()).arg("find").arg("Calculator.mult").arg("--fuzzy");
    let output = cmd.output().expect("failed to run tyf");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "fuzzy dotted find failed: {stdout}");
    assert!(
        predicate::str::contains("multiply").eval(&stdout),
        "fuzzy dotted find should prefix-match the member 'mult' → 'multiply', got:\n{stdout}"
    );
}

#[tokio::test]
async fn test_dotted_multi_dot_unsupported() {
    common::require_ty();

    // 2+ dots → usage error: a distinct nonzero exit code (2) + exact stderr message.
    for cmd_name in ["show", "find", "refs"] {
        let run = run_dotted(cmd_name, "a.b.c");
        assert!(!run.success, "`{cmd_name} a.b.c` should exit nonzero");
        assert_eq!(
            run.code,
            Some(2),
            "`{cmd_name} a.b.c` should use the distinct usage-error exit code 2 (not 1, not 0)"
        );
        assert!(
            run.stderr.contains("a.b.c") && run.stderr.contains("one level only"),
            "`{cmd_name} a.b.c` should print the usage message to stderr, got:\n{}",
            run.stderr
        );
    }
}

#[tokio::test]
async fn test_dotted_malformed_leading_trailing_dot() {
    common::require_ty();

    // Leading/trailing dots are malformed → same usage-error path as 2+ dots.
    for token in [".foo", "foo."] {
        let run = run_dotted("show", token);
        assert!(!run.success, "`show {token}` should exit nonzero");
        assert_eq!(run.code, Some(2), "`show {token}` should use usage-error exit code 2");
        assert!(
            run.stderr.contains("one level only"),
            "`show {token}` should print the usage message, got:\n{}",
            run.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// Queries that match nothing: valid empty output in the structured formats,
// with the human-readable sentence on stderr.
// ---------------------------------------------------------------------------

/// A scratch project: `a.py` with a function and a class, and an `empty.py`.
///
/// Every file exists before the first query, because the daemon can miss files
/// created later (<https://github.com/mojzis/ty-find/issues/182>).
fn miss_project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let files = [
        ("pyproject.toml", "[project]\nname = \"scratch\"\nversion = \"0.1.0\"\n"),
        ("empty.py", ""),
        (
            "a.py",
            "def helper():\n    return 1\n\n\nclass Widget:\n    def run(self):\n        return helper()\n",
        ),
    ];
    for (name, content) in files {
        std::fs::write(dir.path().join(name), content).expect("write scratch file");
    }
    dir
}

/// Run `tyf --format <format> <args>` inside `project`, assert exit code 0 and
/// return `(stdout, stderr)`.
fn run_in(project: &tempfile::TempDir, format: &str, args: &[&str]) -> (String, String) {
    let output = cargo_bin_cmd!("tyf")
        .current_dir(project.path())
        .args(["--format", format])
        .args(args)
        .output()
        .expect("failed to run tyf");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
    assert_eq!(output.status.code(), Some(0), "{format} {args:?}:\n{stdout}\n{stderr}");
    (stdout, stderr)
}

/// Assert that `args` print `[]`, only `csv_header`, and zero bytes in json,
/// csv and paths, with exactly `expected_stderr` on stderr each time.
fn assert_empty_structured(
    project: &tempfile::TempDir,
    args: &[&str],
    csv_header: &str,
    expected_stderr: &str,
) {
    let (json, stderr) = run_in(project, "json", args);
    let parsed: serde_json::Value = serde_json::from_str(&json)
        .unwrap_or_else(|e| panic!("{args:?} printed invalid json ({e}):\n{json}"));
    assert_eq!(parsed, serde_json::json!([]), "json {args:?}");
    assert_eq!(stderr, expected_stderr, "json {args:?}");

    // The blank line after the header is what every csv output ends with today.
    let (csv, stderr) = run_in(project, "csv", args);
    assert_eq!(csv, format!("{csv_header}\n\n"), "csv {args:?}");
    assert_eq!(stderr, expected_stderr, "csv {args:?}");

    let (paths, stderr) = run_in(project, "paths", args);
    assert_eq!(paths, "", "paths {args:?}");
    assert_eq!(stderr, expected_stderr, "paths {args:?}");
}

#[tokio::test]
async fn test_find_miss_structured_is_empty() {
    common::require_ty();
    let project = miss_project();

    for args in [&["find", "nope_zz"][..], &["find", "nope_zz", "--file", "a.py"][..]] {
        assert_empty_structured(
            &project,
            args,
            "file,line,column",
            "No results found for: 'nope_zz'\n",
        );
    }
}

#[tokio::test]
async fn test_find_fuzzy_all_miss_structured_is_one_empty_document() {
    common::require_ty();
    let project = miss_project();
    let header = "name,kind,file,line,column";

    assert_empty_structured(
        &project,
        &["find", "--fuzzy", "nope_zz"],
        header,
        "No results found matching 'nope_zz'\n",
    );
    assert_empty_structured(
        &project,
        &["find", "--fuzzy", "nope_zz", "nope_yy"],
        header,
        "No results found matching 'nope_zz'\nNo results found matching 'nope_yy'\n",
    );
}

#[tokio::test]
async fn test_find_fuzzy_partial_miss_structured_keeps_only_matches_on_stdout() {
    common::require_ty();
    let project = miss_project();

    for format in ["json", "csv", "paths"] {
        let (stdout, stderr) = run_in(&project, format, &["find", "--fuzzy", "helper", "nope_zz"]);
        // What `helper` prints on its own, under the multi-symbol heading.
        let (match_only, _) = run_in(&project, format, &["find", "--fuzzy", "helper"]);
        assert!(match_only.contains("a.py"), "{format} should find helper:\n{match_only}");
        assert_eq!(stdout, format!("=== helper (1 match(es)) ===\n\n{match_only}"), "{format}");
        assert_eq!(stderr, "No results found matching 'nope_zz'\n", "{format}");
    }
}

#[tokio::test]
async fn test_list_empty_file_structured_is_empty() {
    common::require_ty();
    let project = miss_project();

    assert_empty_structured(
        &project,
        &["list", "empty.py"],
        "name,kind,line,column",
        "No symbols found in empty.py\n",
    );
}

#[tokio::test]
async fn test_members_without_a_class_structured_is_empty() {
    common::require_ty();
    let project = miss_project();
    let header = "class,member,kind,signature,line,column";

    assert_empty_structured(
        &project,
        &["members", "nope_zz"],
        header,
        "No symbol 'nope_zz' found in the project.\n",
    );
    assert_empty_structured(
        &project,
        &["members", "helper"],
        header,
        "'helper' is a function, not a class. Use 'show' instead.\n",
    );
}

#[tokio::test]
async fn test_members_partial_miss_structured_keeps_only_the_class_on_stdout() {
    common::require_ty();
    let project = miss_project();

    let (stdout, stderr) = run_in(&project, "json", &["members", "Widget", "nope_zz"]);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
    assert_eq!(parsed["class_name"], "Widget");
    assert_eq!(stderr, "No symbol 'nope_zz' found in the project.\n\n");
}

#[tokio::test]
async fn test_paths_format_without_paths_is_zero_bytes() {
    common::require_ty();
    let project = miss_project();

    for args in [
        &["find", "nope_zz", "nope_yy"][..],
        &["show", "nope_zz"][..],
        &["show", "nope_zz", "nope_yy"][..],
        &["refs", "nope_zz"][..],
        &["refs", "nope_zz", "nope_yy"][..],
        // A blank line in a.py: no symbol there, so no references.
        &["refs", "--file", "a.py", "-l", "3", "-c", "1"][..],
    ] {
        let (stdout, _) = run_in(&project, "paths", args);
        assert_eq!(stdout, "", "{args:?}");
    }
}

#[tokio::test]
async fn test_human_misses_stay_on_stdout() {
    common::require_ty();
    let project = miss_project();

    for (args, expected) in [
        (&["find", "nope_zz"][..], "No results found for: 'nope_zz'\n"),
        (&["find", "--fuzzy", "nope_zz"][..], "No results found matching 'nope_zz'\n"),
        (&["list", "empty.py"][..], "No symbols found in empty.py\n"),
    ] {
        let (stdout, stderr) = run_in(&project, "human", args);
        assert_eq!(stdout, expected, "{args:?}");
        assert_eq!(stderr, "", "{args:?}");
    }
}
