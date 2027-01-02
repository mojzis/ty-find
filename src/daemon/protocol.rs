//! JSON-RPC 2.0 protocol types for daemon communication.
//!
//! This module defines the communication protocol between the tyf CLI
//! and the persistent daemon server. The protocol uses JSON-RPC 2.0 over
//! Unix domain sockets.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_repr::{Deserialize_repr, Serialize_repr};
use std::path::PathBuf;

// Re-export LSP types that are used in responses
pub use crate::lsp::protocol::{
    CallDirection, DocumentSymbol, Hover, Location, Range, SymbolInformation, SymbolKind,
    TypeDirection,
};

/// JSON-RPC 2.0 request from CLI to daemon.
///
/// # Example
/// ```json
/// {
///   "jsonrpc": "2.0",
///   "id": 1,
///   "method": "hover",
///   "params": {
///     "workspace": "/path/to/workspace",
///     "file": "/path/to/file.py",
///     "line": 10,
///     "column": 5
///   }
/// }
/// ```
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DaemonRequest {
    /// JSON-RPC version (always "2.0")
    pub jsonrpc: String,

    /// Unique request identifier
    pub id: u64,

    /// Method name to invoke
    pub method: Method,

    /// Method-specific parameters
    pub params: Value,

    /// When true, the daemon includes raw LSP request/response in the response.
    #[serde(default, skip_serializing_if = "is_false")]
    pub debug: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(v: &bool) -> bool {
    !v
}

impl DaemonRequest {
    /// Create a new daemon request with auto-generated ID.
    pub fn new(method: Method, params: Value) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        Self {
            jsonrpc: "2.0".to_string(),
            id: NEXT_ID.fetch_add(1, Ordering::SeqCst),
            method,
            params,
            debug: false,
        }
    }

    /// Create a request with a specific ID.
    pub fn with_id(id: u64, method: Method, params: Value) -> Self {
        Self { jsonrpc: "2.0".to_string(), id, method, params, debug: false }
    }
}

/// JSON-RPC 2.0 response from daemon to CLI.
///
/// Either `result` or `error` will be present, but not both.
///
/// # Success Example
/// ```json
/// {
///   "jsonrpc": "2.0",
///   "id": 1,
///   "result": {
///     "symbol": "foo",
///     "type": "str"
///   }
/// }
/// ```
///
/// # Error Example
/// ```json
/// {
///   "jsonrpc": "2.0",
///   "id": 1,
///   "error": {
///     "code": -32000,
///     "message": "File not found",
///     "data": {"file": "/path/to/file.py"}
///   }
/// }
/// ```
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DaemonResponse {
    /// JSON-RPC version (always "2.0")
    pub jsonrpc: String,

    /// Request ID this response corresponds to
    pub id: u64,

    /// Successful result (mutually exclusive with error)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,

    /// Error result (mutually exclusive with result)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<DaemonError>,

    /// Raw LSP request/response trace (only when request had `debug: true`)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_trace: Option<DebugTrace>,
}

/// Captured LSP exchange for debug logging.
///
/// When the CLI sends a daemon request with `debug: true`, the daemon captures
/// the raw LSP request/response and returns it here so the CLI can log everything
/// in one place.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DebugTrace {
    /// The LSP method called (e.g. "textDocument/definition", "workspace/symbol")
    pub method: String,

    /// The full LSP request params as JSON
    pub params: Value,

    /// The full LSP response as JSON
    pub response: Value,
}

impl DaemonResponse {
    /// Create a successful response.
    pub fn success(id: u64, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
            debug_trace: None,
        }
    }

    /// Create an error response.
    pub fn error(id: u64, error: DaemonError) -> Self {
        Self { jsonrpc: "2.0".to_string(), id, result: None, error: Some(error), debug_trace: None }
    }

    /// Attach a debug trace to the response.
    pub fn with_debug_trace(mut self, trace: Option<DebugTrace>) -> Self {
        self.debug_trace = trace;
        self
    }

    /// Check if this response represents an error.
    pub fn is_error(&self) -> bool {
        self.error.is_some()
    }

    /// Check if this response represents a success.
    pub fn is_success(&self) -> bool {
        self.result.is_some()
    }
}

/// JSON-RPC 2.0 error object.
///
/// Error codes follow JSON-RPC conventions with custom application errors
/// starting at -32000.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DaemonError {
    /// Error code
    pub code: i32,

    /// Human-readable error message
    pub message: String,

    /// Additional error data (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl DaemonError {
    /// Create a new daemon error.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    /// Create an error with additional data.
    pub fn with_data(code: i32, message: impl Into<String>, data: Value) -> Self {
        Self { code, message: message.into(), data: Some(data) }
    }

    // Standard JSON-RPC errors

    /// Parse error (-32700): Invalid JSON
    pub fn parse_error() -> Self {
        Self::new(-32700, "Parse error")
    }

    /// Invalid request (-32600): Invalid request object
    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self::new(-32600, msg)
    }

    /// Method not found (-32601): Unknown method
    pub fn method_not_found(method: impl Into<String>) -> Self {
        let method = method.into();
        Self::new(-32601, format!("Method not found: {method}"))
    }

    /// Invalid params (-32602): Invalid method parameters
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(-32602, msg)
    }

    /// Internal error (-32603): Internal JSON-RPC error
    pub fn internal_error(msg: impl Into<String>) -> Self {
        Self::new(-32603, msg)
    }

    // Application-specific errors (starting at -32000)

    /// File not found error (-32000)
    pub fn file_not_found(file: impl Into<String>) -> Self {
        let file = file.into();
        Self::with_data(-32000, "File not found", serde_json::json!({"file": file}))
    }

    /// Workspace not found error (-32001)
    pub fn workspace_not_found(workspace: impl Into<String>) -> Self {
        let workspace = workspace.into();
        Self::with_data(-32001, "Workspace not found", serde_json::json!({"workspace": workspace}))
    }

    /// LSP server error (-32002)
    pub fn lsp_error(msg: impl Into<String>) -> Self {
        let msg = msg.into();
        Self::new(-32002, format!("LSP error: {msg}"))
    }

    /// Timeout error (-32003)
    pub fn timeout(operation: impl Into<String>) -> Self {
        Self::with_data(
            -32003,
            "Operation timed out",
            serde_json::json!({"operation": operation.into()}),
        )
    }

    /// Symbol not found error (-32004)
    pub fn symbol_not_found(symbol: impl Into<String>) -> Self {
        let symbol = symbol.into();
        Self::with_data(-32004, "Symbol not found", serde_json::json!({"symbol": symbol}))
    }

    /// The installed `ty` does not support a feature tyf needs (-32005).
    ///
    /// Distinct from a query that simply matched nothing: this means `ty`
    /// never advertised the capability, so no amount of retrying will help.
    /// The `data` carries the installed version so the CLI can name it.
    pub fn unsupported_by_ty(feature: impl Into<String>, ty_version: impl Into<String>) -> Self {
        // The message is a sentence, like every other DaemonError: a caller
        // that does not special-case -32005 falls back to printing it verbatim,
        // and "unsupported_by_ty" is a slug, not an explanation. The slug lives
        // in `data.feature` where a machine can read it.
        Self::with_data(
            -32005,
            "Feature not supported by the installed ty",
            serde_json::json!({
                "feature": feature.into(),
                "ty_version": ty_version.into(),
            }),
        )
    }

    /// Whether this is an [`Self::unsupported_by_ty`] error, and if so the
    /// feature slug and the `ty` version it reported.
    pub fn as_unsupported_by_ty(&self) -> Option<(&str, &str)> {
        if self.code != -32005 {
            return None;
        }
        let data = self.data.as_ref()?;
        let feature = data.get("feature")?.as_str()?;
        let ty_version = data.get("ty_version")?.as_str()?;
        Some((feature, ty_version))
    }
}

/// Supported daemon methods.
///
/// Each method corresponds to a specific LSP operation or daemon command.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Get hover information (type, docs) at a position
    Hover,

    /// Go to definition at a position
    Definition,

    /// Search for symbols across the workspace
    WorkspaceSymbols,

    /// Get document outline (all symbols in a file)
    DocumentSymbols,

    /// Find all references to a symbol at a position
    References,

    /// Find references for multiple positions in one call (batched server-side)
    BatchReferences,

    /// Inspect a symbol: hover + references in one call (parallelized server-side)
    Inspect,

    /// Get class members (methods, properties, class variables) with type signatures
    Members,

    /// Walk the call hierarchy from one or more positions, recursively
    CallHierarchy,

    /// Get the direct supertypes or subtypes of classes at one or more positions
    TypeHierarchy,

    /// Find implementations (overrides) for one or more positions
    Implementation,

    /// Get diagnostics (type errors, warnings) for a file
    Diagnostics,

    /// Health check - verify daemon is responsive
    Ping,

    /// Gracefully shutdown the daemon
    Shutdown,
}

impl Method {
    /// Get the method name as a string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hover => "hover",
            Self::Definition => "definition",
            Self::WorkspaceSymbols => "workspace_symbols",
            Self::DocumentSymbols => "document_symbols",
            Self::References => "references",
            Self::BatchReferences => "batch_references",
            Self::Inspect => "inspect",
            Self::Members => "members",
            Self::CallHierarchy => "call_hierarchy",
            Self::TypeHierarchy => "type_hierarchy",
            Self::Implementation => "implementation",
            Self::Diagnostics => "diagnostics",
            Self::Ping => "ping",
            Self::Shutdown => "shutdown",
        }
    }
}

// ============================================================================
// Request parameter types for each method
// ============================================================================

/// Parameters for hover request.
///
/// Returns type information and documentation at a specific position.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct HoverParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// File path (absolute or relative to workspace)
    pub file: PathBuf,

    /// Line number (0-based)
    pub line: u32,

    /// Column number (0-based)
    pub column: u32,
}

/// Parameters for definition request.
///
/// Returns the location where a symbol is defined.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DefinitionParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// File path (absolute or relative to workspace)
    pub file: PathBuf,

    /// Line number (0-based)
    pub line: u32,

    /// Column number (0-based)
    pub column: u32,
}

/// Parameters for workspace symbols request.
///
/// Searches for symbols matching a query across the entire workspace.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WorkspaceSymbolsParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// Search query (can be fuzzy)
    pub query: String,

    /// Maximum number of results to return (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,

    /// If set, only return symbols whose name exactly matches this string.
    /// The query is still sent to the LSP server for fuzzy matching, but
    /// results are filtered daemon-side before serialization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_name: Option<String>,

    /// If set, only return symbols whose `container_name` exactly matches
    /// this string. Used for dotted notation like `Class.method`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_name: Option<String>,
}

/// Parameters for document symbols request.
///
/// Returns an outline of all symbols in a file.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DocumentSymbolsParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// File path (absolute or relative to workspace)
    pub file: PathBuf,
}

/// Parameters for references request.
///
/// Returns all locations where a symbol is referenced.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ReferencesParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// File path (absolute or relative to workspace)
    pub file: PathBuf,

    /// Line number (0-based)
    pub line: u32,

    /// Column number (0-based)
    pub column: u32,

    /// Whether to include the declaration in results
    pub include_declaration: bool,
}

/// A single query in a batch references request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct BatchReferencesQuery {
    /// Display label for output grouping (e.g. symbol name or `file:line:col`)
    pub label: String,

    /// File path (absolute or relative to workspace)
    pub file: PathBuf,

    /// Line number (0-based)
    pub line: u32,

    /// Column number (0-based)
    pub column: u32,
}

/// Parameters for batch references request.
///
/// Sends multiple reference queries in one RPC call. The daemon processes
/// them sequentially on the same LSP client, avoiding per-query connection
/// overhead.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct BatchReferencesParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// Queries to resolve
    pub queries: Vec<BatchReferencesQuery>,

    /// Whether to include the declaration in results
    pub include_declaration: bool,
}

/// Parameters for inspect request.
///
/// Runs hover and optionally references on the daemon side.
/// Requests are sequential because the LSP client uses a single stdin/stdout pipe.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct InspectParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// File path (absolute or relative to workspace)
    pub file: PathBuf,

    /// Line number (0-based)
    pub line: u32,

    /// Column number (0-based)
    pub column: u32,

    /// Whether to include references (can be slow on large codebases)
    #[serde(default)]
    pub include_references: bool,
}

/// Parameters for members request.
///
/// Returns the public interface of a class: methods, properties, and class
/// variables with type signatures obtained via hover.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct MembersParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// File path containing the class
    pub file: PathBuf,

    /// Class name to inspect
    pub class_name: String,

    /// Include dunder methods (default: exclude `__*__` and `_*` members)
    #[serde(default)]
    pub include_all: bool,
}

/// The `ty` version that first advertises `callHierarchyProvider`.
///
/// Established empirically: `0.0.40` does not, `0.0.41` does. See
/// `docs/dev/call-hierarchy-spike.md`.
///
/// Mirrors `capabilities.call_hierarchy` in `ci/ty-versions.json`, the single
/// source of truth for ty version data; change both together.
pub const CALL_HIERARCHY_MIN_TY: &str = "0.0.41";

/// The `ty` version that first advertises `typeHierarchyProvider`.
///
/// Established empirically: `0.0.19` does not, `0.0.20` does. See
/// `docs/dev/TY_VERSIONS.md`. Mirrors `capabilities.type_hierarchy` in
/// `ci/ty-versions.json`; change both together.
pub const TYPE_HIERARCHY_MIN_TY: &str = "0.0.20";

/// The `ty` version that first advertises `implementationProvider`.
///
/// Established empirically: `0.0.63` does not, `0.0.64` does. See
/// `docs/dev/TY_VERSIONS.md`. Mirrors `capabilities.implementation` in
/// `ci/ty-versions.json`; change both together.
pub const IMPLEMENTATION_MIN_TY: &str = "0.0.64";

/// Feature slugs carried by the `unsupported_by_ty` error. The same names are
/// the keys under `capabilities` in `ci/ty-versions.json`.
pub const CALL_HIERARCHY_FEATURE: &str = "call_hierarchy";
pub const TYPE_HIERARCHY_FEATURE: &str = "type_hierarchy";
pub const IMPLEMENTATION_FEATURE: &str = "implementation";

/// The installed `ty` lacks a capability tyf needs.
///
/// Surfaced by the daemon as the `unsupported_by_ty` error and re-typed here so
/// the CLI can print an actionable message naming the version, rather than a
/// generic daemon failure. Distinct from "symbol not found", which is a normal
/// empty result and exits 0.
#[derive(Debug)]
pub struct UnsupportedByTy {
    /// Human-readable feature name (e.g. `"call hierarchy"`)
    pub feature: String,
    /// The `ty` version that first provides it
    pub min_version: String,
    /// The `ty` version actually installed
    pub ty_version: String,
}

impl UnsupportedByTy {
    /// Build the error for a feature slug as the daemon reports it.
    ///
    /// Unknown slugs still produce a usable message rather than being dropped —
    /// a newer daemon gating a feature this CLI has not heard of should not
    /// degrade to a blank error.
    pub fn from_slug(slug: &str, ty_version: impl Into<String>) -> Self {
        let (feature, min_version) = match slug {
            CALL_HIERARCHY_FEATURE => ("call hierarchy", CALL_HIERARCHY_MIN_TY),
            TYPE_HIERARCHY_FEATURE => ("type hierarchy", TYPE_HIERARCHY_MIN_TY),
            IMPLEMENTATION_FEATURE => ("implementation lookup", IMPLEMENTATION_MIN_TY),
            other => (other, "a newer version"),
        };
        Self {
            feature: feature.to_string(),
            min_version: min_version.to_string(),
            ty_version: ty_version.into(),
        }
    }
}

impl std::fmt::Display for UnsupportedByTy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "tyf: {} requires a newer ty \u{2014} the installed ty is {}.\n\
             It first appears in ty {}; upgrade with: uv add --dev --upgrade ty",
            self.feature, self.ty_version, self.min_version
        )
    }
}

impl std::error::Error for UnsupportedByTy {}

/// Hard ceiling on call-hierarchy recursion depth.
///
/// Enforced by the daemon, not the CLI: a client asking for more is clamped,
/// not rejected. Each extra level multiplies both LSP round-trips and output
/// size, and the command exists to *save* an agent tokens.
pub const MAX_CALL_DEPTH: u32 = 5;

/// How many levels below the root a type-hierarchy walk goes.
///
/// There is no smaller default: a missing indirect subclass is the problem the
/// command solves. The limit also keeps the reply under `serde_json`'s nesting
/// limit of 128, as each level adds two.
pub const MAX_TYPE_DEPTH: u32 = 20;

/// One resolved position to query, shared by the batched position RPCs
/// (`call_hierarchy`, `type_hierarchy`, `implementation`).
///
/// `line`/`column` are 0-based and must already point at the symbol's **name
/// token** — `ty` returns nothing for the `def`/`class` keyword. The CLI
/// resolves this with the same `find_name_column` adjustment `show` and `refs`
/// use.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PositionQuery {
    /// Display label for output grouping (the symbol as the user typed it)
    pub label: String,

    /// File containing the starting position
    pub file: PathBuf,

    /// 0-based line
    pub line: u32,

    /// 0-based column, on the name token
    pub column: u32,
}

/// Parameters for a call-hierarchy request.
///
/// The daemon performs the entire recursive walk and returns a finished tree —
/// the CLI never issues per-level requests.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct CallHierarchyParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// Starting points, resolved by the CLI
    pub queries: Vec<PositionQuery>,

    /// Which way to walk
    pub direction: CallDirection,

    /// Requested recursion depth. Clamped to [`MAX_CALL_DEPTH`] by the daemon.
    pub depth: u32,

    /// Include locations for out-of-workspace nodes. They are never expanded
    /// either way.
    #[serde(default)]
    pub include_external: bool,
}

/// One node in the returned call tree.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct CallNode {
    /// Symbol name
    pub name: String,

    /// LSP symbol kind (`Function`, `Method`, and — for module-level callers —
    /// `Module`)
    pub kind: SymbolKind,

    /// Module name as `ty` reports it. `null` for module-level callers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,

    /// `file://` URI of the definition. `None` for an external node unless
    /// `include_external` was set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,

    /// 0-based line of the name token. `None` whenever `uri` is `None` — a
    /// position with no file to resolve it against means nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,

    /// 0-based column of the name token. `None` whenever `uri` is `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,

    /// 0-based lines of the call sites that produced this edge, from
    /// `fromRanges`. Empty for a root. Shown by `--detail full`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub call_sites: Vec<u32>,

    /// Defined outside the workspace root (stdlib, site-packages). Never
    /// expanded, under any flag.
    pub external: bool,

    /// This node re-enters a definition already on the path from the root — a
    /// cycle back-reference. Not expanded.
    pub cycle: bool,

    /// This node was already expanded elsewhere in **this** tree (dedup is
    /// scoped per requested symbol); the subtree is shown at its first
    /// occurrence. Not expanded again.
    pub deduped: bool,

    /// Expanded children. Always empty when `cycle`, `deduped`, or `external`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Self>,
}

/// The tree(s) for one requested symbol.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct CallHierarchyEntry {
    /// The symbol as the user typed it
    pub label: String,

    /// One root per position the label resolved to (usually exactly one).
    /// Empty when the symbol resolved but `ty` reported nothing callable there.
    pub roots: Vec<CallNode>,
}

/// Result of a call-hierarchy request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct CallHierarchyResult {
    /// The direction actually walked
    pub direction: CallDirection,

    /// The depth actually used, after clamping to [`MAX_CALL_DEPTH`]
    pub depth: u32,

    /// One entry per requested symbol, in request order
    pub entries: Vec<CallHierarchyEntry>,
}

/// Parameters for a type-hierarchy request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct TypeHierarchyParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// Positions of the classes to look up
    pub queries: Vec<PositionQuery>,

    /// Which way to look
    pub direction: TypeDirection,
}

/// One class in the returned type tree.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct TypeNode {
    /// Class name
    pub name: String,

    /// LSP symbol kind, `Class`
    pub kind: SymbolKind,

    /// Module name as `ty` reports it
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,

    /// `file://` URI of the definition. `None` for an external class, unless
    /// it is the root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,

    /// 0-based line of the name token. `None` whenever `uri` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,

    /// 0-based column of the name token. `None` whenever `uri` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,

    /// Defined outside the workspace or in a `site-packages` directory. Not
    /// expanded, unless it is the root.
    pub external: bool,

    /// Already expanded elsewhere in this tree. Not expanded again.
    pub deduped: bool,

    /// Has neighbours that were left out because of [`MAX_TYPE_DEPTH`].
    pub truncated: bool,

    /// The direct supertypes or subtypes
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Self>,
}

/// The tree for one queried class.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct TypeHierarchyRoot {
    /// Whether the class is itself a `Protocol`. Classes that only match it
    /// structurally are not in the tree.
    pub protocol: bool,

    #[serde(flatten)]
    pub node: TypeNode,
}

/// The type-hierarchy answer for one query.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct TypeHierarchyEntry {
    /// The label of the query
    pub label: String,

    /// Usually exactly one. Empty when there is no class at the position.
    pub roots: Vec<TypeHierarchyRoot>,
}

/// Result of a type-hierarchy request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct TypeHierarchyResult {
    /// The direction that was looked up
    pub direction: TypeDirection,

    /// One entry per query, in request order
    pub entries: Vec<TypeHierarchyEntry>,
}

/// Parameters for an implementation request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ImplementationParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// Positions to look up
    pub queries: Vec<PositionQuery>,
}

/// The implementation answer for one query.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ImplementationEntry {
    /// The label of the query
    pub label: String,

    /// Locations as `ty` returned them. For a method this includes the queried
    /// definition itself.
    pub locations: Vec<Location>,
}

/// Result of an implementation request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ImplementationResult {
    /// One entry per query, in request order
    pub entries: Vec<ImplementationEntry>,
}

/// Parameters for diagnostics request.
///
/// Returns type errors and warnings for a file.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DiagnosticsParams {
    /// Workspace root directory
    pub workspace: PathBuf,

    /// File path (absolute or relative to workspace)
    pub file: PathBuf,
}

/// Parameters for ping request.
///
/// Health check with no parameters.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PingParams {}

/// Parameters for shutdown request.
///
/// Graceful shutdown with no parameters.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ShutdownParams {}

// ============================================================================
// Response result types for each method
// ============================================================================

/// Result of a hover request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct HoverResult {
    /// Hover information (if found)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover: Option<Hover>,
}

/// Result of a definition request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DefinitionResult {
    /// Definition location (if found)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<Location>,
}

/// Result of a workspace symbols request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WorkspaceSymbolsResult {
    /// List of matching symbols
    pub symbols: Vec<SymbolInformation>,
}

/// Result of a document symbols request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DocumentSymbolsResult {
    /// Hierarchical symbol tree
    pub symbols: Vec<DocumentSymbol>,
}

/// Result of a references request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ReferencesResult {
    /// List of reference locations
    pub locations: Vec<Location>,
}

/// A single result entry in a batch references response.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct BatchReferencesEntry {
    /// Display label matching the query
    pub label: String,

    /// Reference locations found
    pub locations: Vec<Location>,
}

/// Result of a batch references request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct BatchReferencesResult {
    /// Results for each query, in the same order as the request
    pub entries: Vec<BatchReferencesEntry>,
}

/// Result of an inspect request (hover + references combined).
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct InspectResult {
    /// Hover information (if found)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover: Option<Hover>,

    /// Reference locations
    pub references: Vec<Location>,
}

/// Information about a single class member.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct MemberInfo {
    /// Member name (e.g. `calculate_total`, `name`, `MAX_RETRIES`)
    pub name: String,

    /// LSP symbol kind (Method, Property, Variable, etc.)
    pub kind: crate::lsp::protocol::SymbolKind,

    /// Type signature from hover (e.g. "def add(self, a, b) -> int")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,

    /// Line number (0-based)
    pub line: u32,

    /// Column number (0-based)
    pub column: u32,
}

/// Result of a members request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct MembersResult {
    /// The class name
    pub class_name: String,

    /// File URI (file:///...)
    pub file_uri: String,

    /// Class definition line (0-based)
    pub class_line: u32,

    /// Class definition column (0-based)
    pub class_column: u32,

    /// The kind of the resolved symbol (None if not found)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol_kind: Option<crate::lsp::protocol::SymbolKind>,

    /// Class members grouped by kind
    pub members: Vec<MemberInfo>,
}

/// A single diagnostic message.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Diagnostic {
    /// Range where the diagnostic applies
    pub range: Range,

    /// Severity level
    pub severity: DiagnosticSeverity,

    /// Diagnostic code (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,

    /// Source of the diagnostic (e.g., "ty", "pyright")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,

    /// Diagnostic message
    pub message: String,

    /// Related information (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_information: Option<Vec<DiagnosticRelatedInformation>>,
}

/// Severity level of a diagnostic.
#[derive(Serialize_repr, Deserialize_repr, Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DiagnosticSeverity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

/// Related information for a diagnostic.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DiagnosticRelatedInformation {
    /// Location of related information
    pub location: Location,

    /// Message describing the relation
    pub message: String,
}

/// Result of a diagnostics request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct DiagnosticsResult {
    /// List of diagnostics for the file
    pub diagnostics: Vec<Diagnostic>,
}

/// Result of a ping request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PingResult {
    /// Daemon status message
    pub status: String,

    /// Daemon binary version (from `CARGO_PKG_VERSION` at compile time)
    pub version: String,

    /// Daemon uptime in seconds
    pub uptime: u64,

    /// Number of active workspaces
    pub active_workspaces: usize,

    /// Number of cached responses
    pub cache_size: usize,

    /// Unix socket path the daemon is listening on
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,

    /// TCP port on 127.0.0.1 the daemon is listening on
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tcp_port: Option<u16>,

    /// Paths of loaded workspaces (empty if none)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_paths: Vec<String>,

    /// Daemon process ID
    #[serde(default)]
    pub pid: u32,

    /// Daemon process working directory
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Result of a shutdown request.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ShutdownResult {
    /// Shutdown confirmation message
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_daemon_request_serialization() {
        let request = DaemonRequest::with_id(
            1,
            Method::Hover,
            json!({
                "workspace": "/path/to/workspace",
                "file": "/path/to/file.py",
                "line": 10,
                "column": 5
            }),
        );

        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("\"jsonrpc\":\"2.0\""));
        assert!(json.contains("\"id\":1"));
        assert!(json.contains("\"method\":\"hover\""));
    }

    #[test]
    fn test_daemon_response_success() {
        let response = DaemonResponse::success(1, json!({"status": "ok"}));

        assert!(response.is_success());
        assert!(!response.is_error());
        assert_eq!(response.id, 1);

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("\"result\""));
        assert!(!json.contains("\"error\""));
    }

    #[test]
    fn test_daemon_response_error() {
        let error = DaemonError::file_not_found("/path/to/file.py");
        let response = DaemonResponse::error(1, error);

        assert!(response.is_error());
        assert!(!response.is_success());

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("\"error\""));
        assert!(!json.contains("\"result\""));
    }

    #[test]
    fn test_method_serialization() {
        assert_eq!(serde_json::to_string(&Method::Hover).unwrap(), "\"hover\"");
        assert_eq!(serde_json::to_string(&Method::Definition).unwrap(), "\"definition\"");
        assert_eq!(
            serde_json::to_string(&Method::WorkspaceSymbols).unwrap(),
            "\"workspace_symbols\""
        );
    }

    #[test]
    fn test_hover_params() {
        let params = HoverParams {
            workspace: PathBuf::from("/workspace"),
            file: PathBuf::from("file.py"),
            line: 10,
            column: 5,
        };

        let json = serde_json::to_value(&params).unwrap();
        assert_eq!(json["line"], 10);
        assert_eq!(json["column"], 5);
    }

    #[test]
    fn test_error_codes() {
        assert_eq!(DaemonError::parse_error().code, -32700);
        assert_eq!(DaemonError::invalid_request("test").code, -32600);
        assert_eq!(DaemonError::method_not_found("test").code, -32601);
        assert_eq!(DaemonError::file_not_found("test").code, -32000);
        assert_eq!(DaemonError::workspace_not_found("test").code, -32001);
    }

    #[test]
    fn test_diagnostic_severity() {
        assert_eq!(DiagnosticSeverity::Error as u8, 1);
        assert_eq!(DiagnosticSeverity::Warning as u8, 2);
        assert_eq!(DiagnosticSeverity::Information as u8, 3);
        assert_eq!(DiagnosticSeverity::Hint as u8, 4);
    }

    #[test]
    fn test_ping_result_includes_version() {
        let result = PingResult {
            status: "running".to_string(),
            version: "0.1.11".to_string(),
            uptime: 42,
            active_workspaces: 2,
            cache_size: 0,
            socket_path: Some("/tmp/ty-find-1000.sock".to_string()),
            tcp_port: Some(52341),
            workspace_paths: vec!["/path/to/ws1".to_string(), "/path/to/ws2".to_string()],
            pid: 12345,
            cwd: Some("/home/user".to_string()),
        };

        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["version"], "0.1.11");

        // Roundtrip
        let parsed: PingResult = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.version, "0.1.11");
    }

    #[test]
    fn test_members_method_serialization() {
        assert_eq!(serde_json::to_string(&Method::Members).unwrap(), "\"members\"");
    }

    #[test]
    fn test_members_params_serialization() {
        let params = MembersParams {
            workspace: PathBuf::from("/workspace"),
            file: PathBuf::from("models.py"),
            class_name: "MyClass".to_string(),
            include_all: false,
        };

        let json = serde_json::to_value(&params).unwrap();
        assert_eq!(json["class_name"], "MyClass");
        assert_eq!(json["include_all"], false);
    }

    #[test]
    fn test_members_result_roundtrip() {
        use crate::lsp::protocol::SymbolKind;

        let result = MembersResult {
            class_name: "Animal".to_string(),
            file_uri: "file:///src/models.py".to_string(),
            class_line: 5,
            class_column: 0,
            symbol_kind: Some(SymbolKind::Class),
            members: vec![
                MemberInfo {
                    name: "speak".to_string(),
                    kind: SymbolKind::Method,
                    signature: Some("speak(self) -> str".to_string()),
                    line: 10,
                    column: 4,
                },
                MemberInfo {
                    name: "name".to_string(),
                    kind: SymbolKind::Property,
                    signature: Some("name: str".to_string()),
                    line: 7,
                    column: 4,
                },
            ],
        };

        let json = serde_json::to_string(&result).unwrap();
        let parsed: MembersResult = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.class_name, "Animal");
        assert_eq!(parsed.members.len(), 2);
        assert_eq!(parsed.members[0].name, "speak");
        assert!(matches!(parsed.members[0].kind, SymbolKind::Method));
    }

    #[test]
    fn test_batch_references_query_roundtrip() {
        let query = BatchReferencesQuery {
            label: "my_func".to_string(),
            file: PathBuf::from("src/main.py"),
            line: 10,
            column: 4,
        };
        let json = serde_json::to_string(&query).unwrap();
        let parsed: BatchReferencesQuery = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.label, "my_func");
        assert_eq!(parsed.line, 10);
        assert_eq!(parsed.column, 4);
    }

    #[test]
    fn test_batch_references_params_roundtrip() {
        let params = BatchReferencesParams {
            workspace: PathBuf::from("/workspace"),
            queries: vec![
                BatchReferencesQuery {
                    label: "foo".to_string(),
                    file: PathBuf::from("a.py"),
                    line: 1,
                    column: 0,
                },
                BatchReferencesQuery {
                    label: "bar".to_string(),
                    file: PathBuf::from("b.py"),
                    line: 5,
                    column: 3,
                },
            ],
            include_declaration: true,
        };
        let json = serde_json::to_string(&params).unwrap();
        let parsed: BatchReferencesParams = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.queries.len(), 2);
        assert!(parsed.include_declaration);
    }

    #[test]
    fn test_batch_references_result_roundtrip() {
        use crate::lsp::protocol::{Position, Range};

        let result = BatchReferencesResult {
            entries: vec![BatchReferencesEntry {
                label: "foo".to_string(),
                locations: vec![Location {
                    uri: "file:///test.py".to_string(),
                    range: Range {
                        start: Position { line: 0, character: 0 },
                        end: Position { line: 0, character: 3 },
                    },
                }],
            }],
        };
        let json = serde_json::to_string(&result).unwrap();
        let parsed: BatchReferencesResult = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.entries.len(), 1);
        assert_eq!(parsed.entries[0].locations.len(), 1);
    }

    #[test]
    fn test_inspect_result_roundtrip() {
        let result = InspectResult { hover: None, references: vec![] };
        let json = serde_json::to_string(&result).unwrap();
        let parsed: InspectResult = serde_json::from_str(&json).unwrap();
        assert!(parsed.hover.is_none());
        assert!(parsed.references.is_empty());
    }

    #[test]
    fn test_diagnostics_result_roundtrip() {
        use crate::lsp::protocol::{Position, Range};

        let result = DiagnosticsResult {
            diagnostics: vec![Diagnostic {
                range: Range {
                    start: Position { line: 1, character: 0 },
                    end: Position { line: 1, character: 10 },
                },
                severity: DiagnosticSeverity::Warning,
                code: Some("E001".to_string()),
                source: Some("ty".to_string()),
                message: "unused variable".to_string(),
                related_information: None,
            }],
        };
        let json = serde_json::to_string(&result).unwrap();
        let parsed: DiagnosticsResult = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.diagnostics.len(), 1);
        assert_eq!(parsed.diagnostics[0].severity, DiagnosticSeverity::Warning);
    }

    #[test]
    fn test_daemon_request_debug_flag_serialization() {
        let mut request = DaemonRequest::with_id(1, Method::Hover, json!({}));

        // debug=false should be omitted (skip_serializing_if)
        let json_str = serde_json::to_string(&request).unwrap();
        assert!(!json_str.contains("\"debug\""));

        // debug=true should be included
        request.debug = true;
        let json_str = serde_json::to_string(&request).unwrap();
        assert!(json_str.contains("\"debug\":true"));
    }

    #[test]
    fn test_daemon_response_with_debug_trace() {
        let trace = DebugTrace {
            method: "textDocument/definition".to_string(),
            params: json!({"uri": "file:///test.py"}),
            response: json!({"result": []}),
        };
        let response = DaemonResponse::success(1, json!({})).with_debug_trace(Some(trace));

        let json_str = serde_json::to_string(&response).unwrap();
        assert!(json_str.contains("debug_trace"));
        assert!(json_str.contains("textDocument/definition"));
    }

    #[test]
    fn test_method_as_str_all_variants() {
        assert_eq!(Method::Hover.as_str(), "hover");
        assert_eq!(Method::Definition.as_str(), "definition");
        assert_eq!(Method::WorkspaceSymbols.as_str(), "workspace_symbols");
        assert_eq!(Method::DocumentSymbols.as_str(), "document_symbols");
        assert_eq!(Method::References.as_str(), "references");
        assert_eq!(Method::BatchReferences.as_str(), "batch_references");
        assert_eq!(Method::Inspect.as_str(), "inspect");
        assert_eq!(Method::Members.as_str(), "members");
        assert_eq!(Method::Diagnostics.as_str(), "diagnostics");
        assert_eq!(Method::Ping.as_str(), "ping");
        assert_eq!(Method::Shutdown.as_str(), "shutdown");
    }

    #[test]
    fn type_hierarchy_and_implementation_wire_names() {
        for (method, name) in
            [(Method::TypeHierarchy, "type_hierarchy"), (Method::Implementation, "implementation")]
        {
            assert_eq!(method.as_str(), name);
            assert_eq!(serde_json::to_value(method).unwrap(), name);
            assert_eq!(serde_json::from_value::<Method>(json!(name)).unwrap(), method);
        }
    }

    #[test]
    fn test_all_method_variants_deserialize() {
        let variants = [
            "hover",
            "definition",
            "workspace_symbols",
            "document_symbols",
            "references",
            "batch_references",
            "inspect",
            "members",
            "diagnostics",
            "ping",
            "shutdown",
        ];
        for name in &variants {
            let json_str = format!("\"{name}\"");
            let method: Method = serde_json::from_str(&json_str)
                .unwrap_or_else(|e| panic!("Failed to deserialize {name}: {e}"));
            assert_eq!(method.as_str(), *name);
        }
    }

    #[test]
    fn unsupported_by_ty_knows_every_gated_feature() {
        for (slug, feature, min_version) in [
            ("call_hierarchy", "call hierarchy", "0.0.41"),
            ("type_hierarchy", "type hierarchy", "0.0.20"),
            ("implementation", "implementation lookup", "0.0.64"),
        ] {
            let error = UnsupportedByTy::from_slug(slug, "0.0.18");
            assert_eq!(error.feature, feature);
            assert_eq!(error.min_version, min_version);
            assert_eq!(error.ty_version, "0.0.18");
        }
    }

    /// The constants mirror `ci/ty-versions.json`; this is what keeps the two
    /// from drifting apart.
    #[test]
    fn minimum_ty_versions_match_ci_version_data() {
        let data: serde_json::Value =
            serde_json::from_str(include_str!("../../ci/ty-versions.json")).unwrap();
        let capabilities = &data["capabilities"];
        assert_eq!(capabilities["call_hierarchy"], CALL_HIERARCHY_MIN_TY);
        assert_eq!(capabilities["type_hierarchy"], TYPE_HIERARCHY_MIN_TY);
        assert_eq!(capabilities["implementation"], IMPLEMENTATION_MIN_TY);
    }

    #[test]
    fn test_daemon_error_helpers() {
        let err = DaemonError::lsp_error("connection refused");
        assert_eq!(err.code, -32002);
        assert!(err.message.contains("connection refused"));

        let err = DaemonError::timeout("hover");
        assert_eq!(err.code, -32003);
        assert!(err.data.is_some());

        let err = DaemonError::symbol_not_found("MyClass");
        assert_eq!(err.code, -32004);
        assert!(err.data.is_some());

        let err = DaemonError::invalid_params("missing field");
        assert_eq!(err.code, -32602);

        let err = DaemonError::internal_error("unexpected");
        assert_eq!(err.code, -32603);

        let err = DaemonError::with_data(-1, "custom", json!({"key": "val"}));
        assert_eq!(err.code, -1);
        assert!(err.data.is_some());
    }
}
