//! Daemon server implementation for persistent LSP connections.
//!
//! This module provides the main daemon server that listens on both a Unix
//! socket and a TCP port (`127.0.0.1`) simultaneously. The TCP listener serves
//! as a fallback for sandboxed environments (e.g., macOS Seatbelt) that block
//! `connect()` to Unix domain sockets.
//!
//! Both transports feed into the same request router — no handler logic is
//! duplicated. The transport is just an `AsyncRead + AsyncWrite` stream.

#![allow(dead_code)]

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener};
use tokio::sync::broadcast;

use crate::daemon::pidfile::{self, PidfileData};
use crate::daemon::pool::LspClientPool;
use crate::daemon::protocol::{
    BatchReferencesEntry, BatchReferencesParams, BatchReferencesResult, CallHierarchyEntry,
    CallHierarchyParams, CallHierarchyResult, CallNode, DaemonError, DaemonRequest, DaemonResponse,
    DefinitionParams, DefinitionResult, DiagnosticsResult, DocumentSymbolsParams,
    DocumentSymbolsResult, HoverParams, HoverResult, ImplementationEntry, ImplementationParams,
    ImplementationResult, InspectParams, InspectResult, MemberInfo, MembersParams, MembersResult,
    Method, PingResult, PositionQuery, ReferencesParams, ReferencesResult, ShutdownResult,
    TypeHierarchyEntry, TypeHierarchyParams, TypeHierarchyResult, TypeHierarchyRoot,
    WorkspaceSymbolsParams, WorkspaceSymbolsResult, CALL_HIERARCHY_FEATURE, IMPLEMENTATION_FEATURE,
    MAX_CALL_DEPTH, TYPE_HIERARCHY_FEATURE,
};
use crate::daemon::type_walk::{is_protocol_class, percent_decode, TypeWalker};
use crate::lsp::client::TyLspClient;
use crate::lsp::protocol::{
    CallDirection, CallHierarchyItem, DocumentSymbol, Hover, Location, SymbolKind,
    TypeHierarchyItem,
};

/// Default warmup delays (ms) for LSP operations that may return empty on cold start.
/// Total: 100 + 200 + 400 + 800 = 1500ms.
const WARMUP_DELAYS: [u64; 4] = [100, 200, 400, 800];

/// The daemon server that handles client connections and LSP requests.
pub struct DaemonServer {
    /// Path to the Unix socket
    socket_path: PathBuf,

    /// Path to the pidfile
    pidfile_path: PathBuf,

    /// TCP port the daemon listens on (set after binding)
    tcp_port: u16,

    /// Pool of LSP clients (one per workspace).
    ///
    /// `LspClientPool` uses internal locking (`std::sync::Mutex`) so no outer
    /// async mutex is needed — this avoids holding a `MutexGuard` across the
    /// `.await` inside `get_or_create`.
    lsp_pool: Arc<LspClientPool>,

    /// Broadcast channel for shutdown signal
    shutdown_tx: broadcast::Sender<()>,

    /// Time when the daemon started
    start_time: Instant,
}

impl DaemonServer {
    /// Create a new daemon server with the specified socket path.
    pub fn new(socket_path: PathBuf) -> Self {
        let (shutdown_tx, _) = broadcast::channel(1);
        let pidfile_path =
            pidfile::get_pidfile_path().unwrap_or_else(|_| socket_path.with_extension("pid"));

        Self {
            socket_path,
            pidfile_path,
            tcp_port: 0,
            lsp_pool: Arc::new(LspClientPool::new()),
            shutdown_tx,
            start_time: Instant::now(),
        }
    }

    /// Get the socket path for the current user.
    ///
    /// Delegates to the canonical implementation in [`super::client::get_socket_path`].
    pub fn get_socket_path() -> Result<PathBuf> {
        super::client::get_socket_path()
    }

    /// Start the daemon server and listen for connections on both Unix socket
    /// and TCP `127.0.0.1`.
    pub async fn start(mut self) -> Result<()> {
        let (unix_listener, tcp_listener) = self.bind_listeners().await?;
        self.write_pidfile()?;

        let server = Arc::new(self);
        let local = tokio::task::LocalSet::new();

        Self::spawn_accept_loops(&server, &local, unix_listener, tcp_listener);

        // Wait for shutdown signal (this drives all spawned tasks)
        let server_clone = Arc::clone(&server);
        local
            .run_until(async move {
                let mut shutdown_rx = server_clone.shutdown_tx.subscribe();
                let _ = shutdown_rx.recv().await;
                tracing::info!("Shutdown signal received");
            })
            .await;

        server.cleanup().await?;
        Ok(())
    }

    /// Bind both Unix socket and TCP listeners.
    async fn bind_listeners(&mut self) -> Result<(UnixListener, TcpListener)> {
        // Remove existing socket file if it exists
        if self.socket_path.exists() {
            std::fs::remove_file(&self.socket_path)
                .context("Failed to remove existing socket file")?;
        }

        let unix_listener =
            UnixListener::bind(&self.socket_path).context("Failed to bind Unix socket")?;
        tracing::info!("Daemon listening on Unix socket {}", self.socket_path.display());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::Permissions::from_mode(0o600);
            std::fs::set_permissions(&self.socket_path, permissions)
                .context("Failed to set socket permissions")?;
        }

        let tcp_listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .context("Failed to bind TCP listener on 127.0.0.1")?;
        let tcp_addr = tcp_listener.local_addr().context("Failed to get TCP local address")?;
        self.tcp_port = tcp_addr.port();
        tracing::info!("Daemon listening on TCP {tcp_addr}");

        Ok((unix_listener, tcp_listener))
    }

    /// Write the pidfile with both transport addresses.
    fn write_pidfile(&self) -> Result<()> {
        let data = PidfileData {
            pid: std::process::id(),
            socket: self.socket_path.clone(),
            tcp_port: self.tcp_port,
            version: env!("CARGO_PKG_VERSION").to_string(),
        };
        data.write(&self.pidfile_path).context("Failed to write pidfile")?;
        tracing::info!("Wrote pidfile to {}", self.pidfile_path.display());
        Ok(())
    }

    /// Spawn idle timeout and both accept loops on the `LocalSet`.
    fn spawn_accept_loops(
        server: &Arc<Self>,
        local: &tokio::task::LocalSet,
        unix_listener: UnixListener,
        tcp_listener: TcpListener,
    ) {
        // NOTE: Using LocalSet because LspClientPool uses std::sync::Mutex
        // internally and spawn_local avoids Send requirements.

        // Idle timeout
        let s = Arc::clone(server);
        local.spawn_local(async move { s.idle_timeout_task().await });

        // Unix socket accept loop
        let s = Arc::clone(server);
        local.spawn_local(async move {
            let mut shutdown_rx = s.shutdown_tx.subscribe();
            loop {
                tokio::select! {
                    result = unix_listener.accept() => {
                        match result {
                            Ok((stream, _addr)) => {
                                let conn = Arc::clone(&s);
                                tokio::task::spawn_local(async move {
                                    if let Err(err) = conn.handle_connection(stream).await {
                                        tracing::error!("Unix connection error: {err}");
                                    }
                                });
                            }
                            Err(err) => tracing::error!("Unix accept error: {err}"),
                        }
                    }
                    _ = shutdown_rx.recv() => {
                        tracing::info!("Unix listener shutting down");
                        break;
                    }
                }
            }
        });

        // TCP accept loop
        let s = Arc::clone(server);
        local.spawn_local(async move {
            let mut shutdown_rx = s.shutdown_tx.subscribe();
            loop {
                tokio::select! {
                    result = tcp_listener.accept() => {
                        match result {
                            Ok((stream, addr)) => {
                                tracing::debug!("TCP connection from {addr}");
                                let conn = Arc::clone(&s);
                                tokio::task::spawn_local(async move {
                                    if let Err(err) = conn.handle_connection(stream).await {
                                        tracing::error!("TCP connection error: {err}");
                                    }
                                });
                            }
                            Err(err) => tracing::error!("TCP accept error: {err}"),
                        }
                    }
                    _ = shutdown_rx.recv() => {
                        tracing::info!("TCP listener shutting down");
                        break;
                    }
                }
            }
        });
    }

    /// Handle a single client connection.
    ///
    /// Generic over any stream implementing `AsyncRead + AsyncWrite`, allowing
    /// the same handler to serve both Unix socket and TCP connections.
    async fn handle_connection<S>(self: Arc<Self>, stream: S) -> Result<()>
    where
        S: tokio::io::AsyncRead + AsyncWrite + Unpin,
    {
        let (reader, writer) = tokio::io::split(stream);
        let mut reader = BufReader::new(reader);
        let mut writer = writer;
        let mut header_line = String::new();

        loop {
            header_line.clear();

            // Read Content-Length header
            let bytes_read = reader
                .read_line(&mut header_line)
                .await
                .context("Failed to read request header")?;
            if bytes_read == 0 {
                // EOF - client disconnected
                break;
            }

            // Parse content length
            let content_length =
                if let Some(len_str) = header_line.trim().strip_prefix("Content-Length: ") {
                    if let Ok(len) = len_str.parse::<usize>() {
                        len
                    } else {
                        send_error_response(&mut writer, DaemonError::parse_error()).await?;
                        continue;
                    }
                } else {
                    send_error_response(&mut writer, DaemonError::parse_error()).await?;
                    continue;
                };

            // Read empty separator line
            let mut empty_line = String::new();
            reader.read_line(&mut empty_line).await.context("Failed to read header separator")?;

            // Read request body
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).await.context("Failed to read request body")?;

            // Parse JSON-RPC request
            let Ok(request) = serde_json::from_slice::<DaemonRequest>(&body) else {
                send_error_response(&mut writer, DaemonError::parse_error()).await?;
                continue;
            };

            tracing::debug!("Received request: {:?}", request.method);

            // Process the request
            let response = self.handle_request(request).await;

            // Send response with Content-Length framing
            let response_json =
                serde_json::to_string(&response).context("Failed to serialize response")?;
            let framed = format!("Content-Length: {}\r\n\r\n{response_json}", response_json.len());
            writer.write_all(framed.as_bytes()).await.context("Failed to write response")?;
            writer.flush().await.context("Failed to flush response")?;

            tracing::debug!("Sent response for request ID {}", response.id);
        }

        Ok(())
    }

    /// Process a single JSON-RPC request and return a response.
    async fn handle_request(&self, request: DaemonRequest) -> DaemonResponse {
        let want_debug = request.debug;
        let lsp_method = Self::daemon_to_lsp_method(request.method);
        // Clone params for debug trace (only when debug is requested)
        let debug_params = if want_debug { Some(request.params.clone()) } else { None };

        let result = match request.method {
            Method::Hover => self.handle_hover(request.params).await,
            Method::Definition => self.handle_definition(request.params).await,
            Method::WorkspaceSymbols => self.handle_workspace_symbols(request.params).await,
            Method::DocumentSymbols => self.handle_document_symbols(request.params).await,
            Method::References => self.handle_references(request.params).await,
            Method::BatchReferences => self.handle_batch_references(request.params).await,
            Method::Inspect => self.handle_inspect(request.params).await,
            Method::Members => self.handle_members(request.params).await,
            Method::CallHierarchy => self.handle_call_hierarchy(request.params).await,
            Method::TypeHierarchy => self.handle_type_hierarchy(request.params).await,
            Method::Implementation => self.handle_implementation(request.params).await,
            Method::Diagnostics => self.handle_diagnostics(request.params).await,
            Method::Ping => self.handle_ping(request.params).await,
            Method::Shutdown => self.handle_shutdown(request.params).await,
        };

        let debug_trace = if want_debug {
            lsp_method.map(|method| {
                use crate::daemon::protocol::DebugTrace;
                DebugTrace {
                    method: method.to_string(),
                    params: debug_params.unwrap_or(Value::Null),
                    response: match &result {
                        Ok(v) => v.clone(),
                        Err(e) => serde_json::json!({"error": e.to_string()}),
                    },
                }
            })
        } else {
            None
        };

        let response = match result {
            Ok(value) => DaemonResponse::success(request.id, value),
            Err(e) => DaemonResponse::error(request.id, to_daemon_error(&e)),
        };
        response.with_debug_trace(debug_trace)
    }

    /// Resolve a file path against the workspace root.
    ///
    /// If the file path is relative, it is joined with the workspace root to
    /// produce an absolute path.  This ensures `file_uri()` (which calls
    /// `tokio::fs::canonicalize`) resolves relative to the workspace, not the
    /// daemon process's CWD.
    fn resolve_file(workspace: &std::path::Path, file: PathBuf) -> PathBuf {
        if file.is_absolute() {
            file
        } else {
            workspace.join(file)
        }
    }

    /// Map daemon method to the primary underlying LSP method.
    fn daemon_to_lsp_method(method: Method) -> Option<&'static str> {
        match method {
            Method::Hover => Some("textDocument/hover"),
            Method::Definition => Some("textDocument/definition"),
            Method::References | Method::BatchReferences => Some("textDocument/references"),
            Method::WorkspaceSymbols => Some("workspace/symbol"),
            Method::DocumentSymbols => Some("textDocument/documentSymbol"),
            Method::Inspect => Some("textDocument/hover + textDocument/references"),
            Method::Members => Some("textDocument/documentSymbol + textDocument/hover"),
            Method::CallHierarchy => {
                Some("textDocument/prepareCallHierarchy + callHierarchy/*Calls")
            }
            Method::TypeHierarchy => Some("textDocument/prepareTypeHierarchy + typeHierarchy/*"),
            Method::Implementation => Some("textDocument/implementation"),
            Method::Ping | Method::Shutdown | Method::Diagnostics => None,
        }
    }

    /// Handle a hover request.
    async fn handle_hover(&self, params: Value) -> Result<Value> {
        let params: HoverParams =
            serde_json::from_value(params).context("Invalid hover parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        let resolved = Self::resolve_file(&params.workspace, params.file);
        let file_str = resolved.to_string_lossy().to_string();
        client.open_document(&file_str).await?;

        let hover = Self::hover_with_warmup(&client, &file_str, params.line, params.column).await?;

        let result = HoverResult { hover };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a definition request.
    async fn handle_definition(&self, params: Value) -> Result<Value> {
        let params: DefinitionParams =
            serde_json::from_value(params).context("Invalid definition parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        let resolved = Self::resolve_file(&params.workspace, params.file);
        let file_str = resolved.to_string_lossy().to_string();
        client.open_document(&file_str).await?;
        let locations = with_warmup(
            "definition",
            &WARMUP_DELAYS,
            |locs: &Vec<Location>| !locs.is_empty(),
            || client.goto_definition(&file_str, params.line, params.column),
            None, // Definition lookups are position-based, rg check not applicable
        )
        .await?;

        let location = locations.into_iter().next();
        let result = DefinitionResult { location };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a workspace symbols request.
    async fn handle_workspace_symbols(&self, params: Value) -> Result<Value> {
        let params: WorkspaceSymbolsParams =
            serde_json::from_value(params).context("Invalid workspace symbols parameters")?;

        let workspace = params.workspace;
        let client = self.lsp_pool.get_or_create(workspace.clone()).await?;

        let mut symbols =
            Self::workspace_symbols_with_warmup(&client, &params.query, &workspace).await?;

        // Filter by exact name if specified (avoids serializing thousands of fuzzy matches)
        if let Some(ref exact_name) = params.exact_name {
            symbols.retain(|s| s.name == *exact_name);
        }

        // Filter by container name if specified (dotted notation: Class.method)
        if let Some(ref container) = params.container_name {
            symbols.retain(|s| s.container_name.as_deref() == Some(container.as_str()));
        }

        // Apply limit if specified
        if let Some(limit) = params.limit {
            symbols.truncate(limit);
        }

        let result = WorkspaceSymbolsResult { symbols };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a document symbols request.
    async fn handle_document_symbols(&self, params: Value) -> Result<Value> {
        let params: DocumentSymbolsParams =
            serde_json::from_value(params).context("Invalid document symbols parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        let resolved = Self::resolve_file(&params.workspace, params.file);
        let file_str = resolved.to_string_lossy().to_string();
        client.open_document(&file_str).await?;
        let symbols = with_warmup(
            "document symbols",
            &WARMUP_DELAYS,
            |syms: &Vec<DocumentSymbol>| !syms.is_empty(),
            || client.document_symbols(&file_str),
            None, // Document symbols are file-based, rg check not applicable
        )
        .await?;

        let result = DocumentSymbolsResult { symbols };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a references request.
    async fn handle_references(&self, params: Value) -> Result<Value> {
        let params: ReferencesParams =
            serde_json::from_value(params).context("Invalid references parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        let resolved = Self::resolve_file(&params.workspace, params.file);
        let file_str = resolved.to_string_lossy().to_string();
        client.open_document(&file_str).await?;
        let locations = with_warmup(
            "references",
            &WARMUP_DELAYS,
            |locs: &Vec<Location>| !locs.is_empty(),
            || {
                client.find_references(
                    &file_str,
                    params.line,
                    params.column,
                    params.include_declaration,
                )
            },
            None, // References are position-based, rg check not applicable
        )
        .await?;

        let result = ReferencesResult { locations };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a batch references request (multiple queries, one connection).
    async fn handle_batch_references(&self, params: Value) -> Result<Value> {
        let params: BatchReferencesParams =
            serde_json::from_value(params).context("Invalid batch references parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        let mut entries = Vec::with_capacity(params.queries.len());
        for q in &params.queries {
            let resolved = Self::resolve_file(&params.workspace, q.file.clone());
            let file_str = resolved.to_string_lossy().to_string();
            client.open_document(&file_str).await?;
            let locations = with_warmup(
                "batch references",
                &WARMUP_DELAYS,
                |locs: &Vec<Location>| !locs.is_empty(),
                || client.find_references(&file_str, q.line, q.column, params.include_declaration),
                None, // Batch references are position-based, rg check not applicable
            )
            .await?;
            entries.push(BatchReferencesEntry { label: q.label.clone(), locations });
        }

        let result = BatchReferencesResult { entries };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle an inspect request (hover, and optionally references).
    ///
    /// Requests are sequential because the LSP client communicates through a
    /// single stdin/stdout pipe — concurrent requests race on response routing.
    async fn handle_inspect(&self, params: Value) -> Result<Value> {
        let params: InspectParams =
            serde_json::from_value(params).context("Invalid inspect parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        let resolved = Self::resolve_file(&params.workspace, params.file);
        let file_str = resolved.to_string_lossy().to_string();
        client.open_document(&file_str).await?;

        let hover = Self::hover_with_warmup(&client, &file_str, params.line, params.column).await?;

        let references = if params.include_references {
            // Mirror the standalone references handler's cold-start retry: on a
            // freshly spawned daemon `ty` can return an empty reference set
            // before indexing settles, and `show` must not report "# Refs: none"
            // for a symbol that genuinely has references. Without this retry the
            // enrichment path raced the index (the only nondeterminism the
            // integration suite exhibited at a fixed `ty`).
            with_warmup(
                "inspect references",
                &WARMUP_DELAYS,
                |locs: &Vec<Location>| !locs.is_empty(),
                || client.find_references(&file_str, params.line, params.column, false),
                None,
            )
            .await?
        } else {
            Vec::new()
        };

        let result = InspectResult { hover, references };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a members request.
    ///
    /// Retrieves document symbols for the file, finds the target class,
    /// extracts its children, and calls hover on each to get type signatures.
    /// This is N+1 LSP calls per class (1 documentSymbol + N hovers).
    async fn handle_members(&self, params: Value) -> Result<Value> {
        let params: MembersParams =
            serde_json::from_value(params).context("Invalid members parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        let resolved = Self::resolve_file(&params.workspace, params.file);
        let file_str = resolved.to_string_lossy().to_string();
        client.open_document(&file_str).await?;

        // Retry on cold start like `handle_document_symbols`: a freshly spawned
        // daemon can return an empty symbol set before indexing settles, which
        // would make a real class look "not found".
        let doc_symbols = with_warmup(
            "members document symbols",
            &WARMUP_DELAYS,
            |syms: &Vec<DocumentSymbol>| !syms.is_empty(),
            || client.document_symbols(&file_str),
            None,
        )
        .await?;

        // Find the target class anywhere in the symbol tree (may be nested)
        let target = Self::find_symbol_recursive(&doc_symbols, &params.class_name);

        let Some(class_sym) = target else {
            // Symbol not found in file
            let result = MembersResult {
                class_name: params.class_name,
                file_uri: file_str,
                class_line: 0,
                class_column: 0,
                symbol_kind: None,
                members: Vec::new(),
            };
            return Ok(serde_json::to_value(result)?);
        };

        // Check that it's actually a class
        if !matches!(class_sym.kind, SymbolKind::Class) {
            let result = MembersResult {
                class_name: params.class_name,
                file_uri: file_str,
                class_line: class_sym.selection_range.start.line,
                class_column: class_sym.selection_range.start.character,
                symbol_kind: Some(class_sym.kind.clone()),
                members: Vec::new(),
            };
            return Ok(serde_json::to_value(result)?);
        }

        let children = class_sym.children.as_deref().unwrap_or(&[]);

        // Filter members based on include_all flag
        let filtered: Vec<_> = children
            .iter()
            .filter(|child| {
                if params.include_all {
                    return true;
                }
                // Exclude private (_prefixed) and dunder (__dunder__) members
                !child.name.starts_with('_')
            })
            .collect();

        // Read the source once (for the whole class) so we can recover literal
        // annotations for any member whose type `ty` reports as `Unknown` (e.g.
        // missing stubs). The CLI-side `show` path reaches the same
        // `annotation::substitute_unknown` via its `SourceCache`; the daemon has
        // no such cache, so it reads from disk directly. A single one-shot read
        // per `members` call is cheap relative to the N hover RPCs above.
        let source = tokio::fs::read_to_string(&file_str).await.ok();

        // Get hover info for each member (N LSP calls — sequential, single pipe)
        let mut members = Vec::with_capacity(filtered.len());
        for child in &filtered {
            let hover_line = child.selection_range.start.line;
            let hover_col = child.selection_range.start.character;
            let hover = Self::hover_with_warmup(&client, &file_str, hover_line, hover_col).await?;

            let signature = hover.as_ref().map(|h| {
                let sig = Self::extract_member_signature(&h.contents, &child.name);
                match source.as_deref() {
                    Some(src) => {
                        crate::annotation::substitute_unknown(&sig, src, child.range.start.line)
                    }
                    None => sig,
                }
            });

            members.push(MemberInfo {
                name: child.name.clone(),
                kind: child.kind.clone(),
                signature,
                line: child.selection_range.start.line,
                column: child.selection_range.start.character,
            });
        }

        let result = MembersResult {
            class_name: params.class_name,
            file_uri: file_str,
            class_line: class_sym.selection_range.start.line,
            class_column: class_sym.selection_range.start.character,
            symbol_kind: Some(class_sym.kind.clone()),
            members,
        };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a call-hierarchy request: resolve each starting position, then
    /// walk the graph breadth-first to the requested depth.
    ///
    /// The whole walk happens here rather than in the CLI so a client makes one
    /// RPC and gets a finished tree, matching how `batch_references` and
    /// `inspect` already work.
    async fn handle_call_hierarchy(&self, params: Value) -> Result<Value> {
        let params: CallHierarchyParams =
            serde_json::from_value(params).context("Invalid call hierarchy parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;

        require_capability(
            client.supports_call_hierarchy(),
            CALL_HIERARCHY_FEATURE,
            client.ty_version(),
        )?;

        // Clamped at both ends: `--depth 0` would render a bare root and the
        // formatter would report "no calls" for a function that has some. The
        // upper bound is clamped rather than rejected, so the lower one is too.
        let depth = params.depth.clamp(1, MAX_CALL_DEPTH);
        let workspace_uri_prefix = Self::workspace_uri_prefix(&params.workspace);

        let mut walker = CallWalker {
            client: &client,
            direction: params.direction,
            depth,
            include_external: params.include_external,
            workspace_uri_prefix,
            expanded: HashMap::new(),
        };

        let mut entries = Vec::with_capacity(params.queries.len());
        for query in &params.queries {
            let file_str =
                Self::open_query_document(walker.client, &params.workspace, query).await?;

            // Cold start returns null here exactly like every other query path,
            // so an empty result is retried before being believed.
            let items = with_warmup(
                "prepare call hierarchy",
                &WARMUP_DELAYS,
                |items: &Vec<CallHierarchyItem>| !items.is_empty(),
                || walker.client.prepare_call_hierarchy(&file_str, query.line, query.column),
                None,
            )
            .await?;

            let mut roots = Vec::with_capacity(items.len());
            for item in &items {
                roots.push(walker.walk_root(item).await?);
            }

            entries.push(CallHierarchyEntry { label: query.label.clone(), roots });
        }

        let result = CallHierarchyResult { direction: params.direction, depth, entries };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a type-hierarchy request: resolve the class at each position,
    /// then walk its supertypes or subtypes.
    ///
    /// The capability is checked before the queries are looked at, so a client
    /// with nothing to ask still learns that `ty` is too old.
    async fn handle_type_hierarchy(&self, params: Value) -> Result<Value> {
        let params: TypeHierarchyParams =
            serde_json::from_value(params).context("Invalid type hierarchy parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;
        require_capability(
            client.supports_type_hierarchy(),
            TYPE_HIERARCHY_FEATURE,
            client.ty_version(),
        )?;

        let direction = params.direction;
        let client = &client;
        let mut walker = TypeWalker::new(
            |item: TypeHierarchyItem| async move {
                // Not retried when empty: that is the normal answer for a class
                // with no neighbours, and `prepare` below proves ty is warm.
                client.type_hierarchy_related(&item, direction).await.map(without_repeats)
            },
            direction,
            Self::workspace_uri_prefix(&params.workspace),
        );

        let mut entries = Vec::with_capacity(params.queries.len());
        for query in params.queries {
            let file_str = Self::open_query_document(client, &params.workspace, &query).await?;
            let mut items = with_warmup(
                "prepare type hierarchy",
                &WARMUP_DELAYS,
                |items: &Vec<TypeHierarchyItem>| !items.is_empty(),
                || client.prepare_type_hierarchy(&file_str, query.line, query.column),
                None,
            )
            .await?;

            let path = tokio::fs::canonicalize(&file_str)
                .await
                .with_context(|| format!("Failed to resolve path: {file_str}"))?;
            if is_misread_as_uri(&path) && items.iter().any(|item| !is_in_file(&item.uri, &path)) {
                anyhow::bail!(
                    "ty reported the class '{}' from {} in a different file. Paths containing \
                     a '%' escape (such as %20), '#' or '?' are not supported yet: \
                     https://github.com/mojzis/ty-find/issues/190",
                    query.label,
                    path.display()
                );
            }
            items.retain(|item| is_class_at(item, &query) && is_in_file(&item.uri, &path));

            let source = tokio::fs::read_to_string(&file_str)
                .await
                .with_context(|| format!("Failed to read file: {file_str}"))?;
            let protocol = is_protocol_class(&source, query.line, query.column);

            let mut roots = Vec::with_capacity(items.len());
            for item in &items {
                roots.push(TypeHierarchyRoot { protocol, node: walker.walk_root(item).await? });
            }
            entries.push(TypeHierarchyEntry { label: query.label, roots });
        }

        let result = TypeHierarchyResult { direction, entries };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle an implementation request: the locations `ty` reports for each
    /// position.
    async fn handle_implementation(&self, params: Value) -> Result<Value> {
        let params: ImplementationParams =
            serde_json::from_value(params).context("Invalid implementation parameters")?;

        let client = self.lsp_pool.get_or_create(params.workspace.clone()).await?;
        require_capability(
            client.supports_implementation(),
            IMPLEMENTATION_FEATURE,
            client.ty_version(),
        )?;

        let mut entries = Vec::with_capacity(params.queries.len());
        for query in params.queries {
            let file_str = Self::open_query_document(&client, &params.workspace, &query).await?;
            let locations = with_warmup(
                "implementation",
                &WARMUP_DELAYS,
                |locations: &Vec<Location>| !locations.is_empty(),
                || client.goto_implementation(&file_str, query.line, query.column),
                None,
            )
            .await?;
            entries.push(ImplementationEntry { label: query.label, locations });
        }

        Ok(serde_json::to_value(ImplementationResult { entries })?)
    }

    /// Open the file a query points at and return its resolved path.
    async fn open_query_document(
        client: &TyLspClient,
        workspace: &std::path::Path,
        query: &PositionQuery,
    ) -> Result<String> {
        let resolved = Self::resolve_file(workspace, query.file.clone());
        let file_str = resolved.to_string_lossy().to_string();
        client.open_document(&file_str).await?;
        Ok(file_str)
    }

    /// The `file://` URI prefix that marks a definition as inside the workspace.
    ///
    /// Canonicalized so a symlinked or relative workspace path still matches the
    /// absolute URIs `ty` returns; falls back to the path as given if the
    /// workspace cannot be canonicalized.
    fn workspace_uri_prefix(workspace: &std::path::Path) -> String {
        let root = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
        format!("file://{}/", root.display())
    }

    /// Recursively search document symbols for a symbol with the given name.
    ///
    /// `document_symbols` returns a hierarchical tree — classes nested inside
    /// other classes or functions only appear as children, not at the top level.
    fn find_symbol_recursive<'a>(
        symbols: &'a [crate::lsp::protocol::DocumentSymbol],
        name: &str,
    ) -> Option<&'a crate::lsp::protocol::DocumentSymbol> {
        for s in symbols {
            if s.name == name {
                return Some(s);
            }
            if let Some(children) = &s.children {
                if let Some(found) = Self::find_symbol_recursive(children, name) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Extract a clean member signature from hover contents.
    ///
    /// ty's hover markdown looks like:
    ///   ```python\ndef method(self, x: int) -> str\n```\n---\nDocstring
    ///
    /// We want just the signature: `method(self, x: int) -> str`
    ///
    /// `member_name` is used to prefix bare type signatures (e.g. class
    /// variables where ty returns just the type like `int`).
    fn extract_member_signature(
        contents: &crate::lsp::protocol::HoverContents,
        member_name: &str,
    ) -> String {
        use crate::lsp::protocol::HoverContents;

        let full = match contents {
            HoverContents::Scalar(s) => s.clone(),
            HoverContents::Markup(markup) => markup.value.clone(),
            HoverContents::MarkedString(ms) => ms.value.clone(),
            HoverContents::Array(arr) => {
                use crate::lsp::protocol::MarkedStringOrString;
                arr.iter()
                    .map(|item| match item {
                        MarkedStringOrString::String(s) => s.clone(),
                        MarkedStringOrString::MarkedString(ms) => ms.value.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        };

        // Strip docstring (everything after "\n---")
        let type_part = match full.find("\n---") {
            Some(pos) => &full[..pos],
            None => &full,
        };

        // Strip markdown code fences
        let trimmed = type_part.trim();
        let cleaned = trimmed
            .strip_prefix("```python")
            .or_else(|| trimmed.strip_prefix("```xml"))
            .or_else(|| trimmed.strip_prefix("```text"))
            .or_else(|| trimmed.strip_prefix("```"))
            .unwrap_or(trimmed);

        let cleaned = cleaned.trim().strip_suffix("```").unwrap_or(cleaned).trim();

        // Strip leading `def ` for method signatures — show just `name(params) -> ret`
        let cleaned = cleaned.strip_prefix("def ").unwrap_or(cleaned);

        // Strip leading `(method) `, `(property) `, etc. prefixes ty may add
        let cleaned = if let Some(rest) = cleaned.strip_prefix('(') {
            if let Some(pos) = rest.find(") ") {
                let after = &rest[pos + 2..];
                after.strip_prefix("def ").unwrap_or(after)
            } else {
                cleaned
            }
        } else {
            cleaned
        };

        // Collapse multi-line signatures (ty wraps long parameter lists)
        // e.g. "assist(\n    self,\n    task: str\n) -> str" → "assist(self, task: str) -> str"
        let cleaned = Self::collapse_signature(cleaned);

        // If the signature is a bare type (no name prefix, no parens), prepend
        // the member name so it reads like `registry: dict[str, X]` instead of
        // just `dict[str, X]`.
        if !cleaned.contains('(') && !cleaned.contains(':') && cleaned != member_name {
            format!("{member_name}: {cleaned}")
        } else {
            cleaned
        }
    }

    /// Collapse a multi-line signature into a single line.
    ///
    /// ty formats long signatures like:
    /// ```text
    /// assist(
    ///     self,
    ///     task: str,
    ///     duration_minutes: int = 30
    /// ) -> str
    /// ```
    ///
    /// This collapses them to: `assist(self, task: str, duration_minutes: int = 30) -> str`
    fn collapse_signature(sig: &str) -> String {
        if !sig.contains('\n') {
            return sig.to_string();
        }
        // Replace newlines + surrounding whitespace with a single space,
        // then clean up spaces around parentheses and commas.
        let collapsed: String = sig.lines().map(str::trim).collect::<Vec<_>>().join(" ");
        // Normalize "( " → "(", " )" → ")", ",  " → ", "
        let collapsed = collapsed.replace("( ", "(").replace(" )", ")");
        // Collapse multiple spaces
        let mut result = String::with_capacity(collapsed.len());
        let mut prev_space = false;
        for ch in collapsed.chars() {
            if ch == ' ' {
                if !prev_space {
                    result.push(ch);
                }
                prev_space = true;
            } else {
                prev_space = false;
                result.push(ch);
            }
        }
        result
    }

    /// Handle a diagnostics request.
    #[allow(clippy::unused_async)] // Matches async handler interface
    async fn handle_diagnostics(&self, _params: Value) -> Result<Value> {
        // Diagnostics are not yet implemented in the LSP client
        // Return empty diagnostics for now
        let result = DiagnosticsResult { diagnostics: vec![] };
        Ok(serde_json::to_value(result)?)
    }

    /// Handle a ping request.
    #[allow(clippy::unused_async)] // Matches async handler interface
    async fn handle_ping(&self, _params: Value) -> Result<Value> {
        let workspace_paths: Vec<String> = self
            .lsp_pool
            .active_workspaces()
            .into_iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();

        let cwd = std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string());

        let result = PingResult {
            status: "running".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            uptime: self.start_time.elapsed().as_secs(),
            active_workspaces: workspace_paths.len(),
            cache_size: 0, // Cache not yet implemented
            socket_path: Some(self.socket_path.to_string_lossy().into_owned()),
            tcp_port: Some(self.tcp_port),
            workspace_paths,
            pid: std::process::id(),
            cwd,
        };
        Ok(serde_json::to_value(result)?)
    }

    /// Hover with retry on cold start.
    ///
    /// The ty LSP server may return null hover when a document was recently
    /// opened and analysis hasn't completed. Retry with back-off.
    async fn hover_with_warmup(
        client: &TyLspClient,
        file: &str,
        line: u32,
        column: u32,
    ) -> Result<Option<Hover>> {
        with_warmup(
            "hover",
            &WARMUP_DELAYS,
            |h: &Option<Hover>| h.is_some(),
            || client.hover(file, line, column),
            None, // No symbol name available for position-based hover
        )
        .await
    }

    /// Workspace symbols with retry on cold start.
    ///
    /// On cold start the ty LSP server may not have finished indexing the
    /// workspace yet, returning zero symbols. Retry with back-off.
    ///
    /// Uses ripgrep as a circuit-breaker: after the first empty result, if `rg`
    /// confirms the symbol doesn't exist in any `.py` file, skips retries.
    async fn workspace_symbols_with_warmup(
        client: &TyLspClient,
        query: &str,
        workspace_root: &std::path::Path,
    ) -> Result<Vec<crate::lsp::protocol::SymbolInformation>> {
        with_warmup(
            "workspace symbols",
            &WARMUP_DELAYS,
            |syms: &Vec<crate::lsp::protocol::SymbolInformation>| !syms.is_empty(),
            || client.workspace_symbols(query),
            Some(RgCheck { symbol: query, workspace_root }),
        )
        .await
    }

    /// Handle a shutdown request.
    #[allow(clippy::unused_async)] // Matches async handler interface
    async fn handle_shutdown(&self, _params: Value) -> Result<Value> {
        tracing::info!("Shutdown requested");

        // Send shutdown signal
        let _ = self.shutdown_tx.send(());

        let result = ShutdownResult { message: "Daemon shutting down".to_string() };
        Ok(serde_json::to_value(result)?)
    }

    /// Idle timeout task that shuts down the daemon after inactivity.
    async fn idle_timeout_task(&self) {
        let idle_timeout = Duration::from_secs(300); // 5 minutes
        let check_interval = Duration::from_secs(60); // 1 minute

        loop {
            tokio::time::sleep(check_interval).await;

            // Clean up idle LSP clients
            let removed = self.lsp_pool.cleanup_idle(idle_timeout);
            if removed > 0 {
                tracing::info!("Removed {removed} idle LSP clients");
            }

            // Check if daemon should shut down (all clients idle)
            if self.lsp_pool.is_empty() && self.start_time.elapsed() > idle_timeout {
                tracing::info!("Daemon idle timeout, shutting down");
                let _ = self.shutdown_tx.send(());
                break;
            }
        }
    }

    /// Graceful shutdown cleanup.
    #[allow(clippy::unused_async)] // Called from async context
    async fn cleanup(&self) -> Result<()> {
        tracing::info!("Cleaning up daemon resources");

        // Remove socket file
        if self.socket_path.exists() {
            std::fs::remove_file(&self.socket_path).context("Failed to remove socket file")?;
        }

        // Remove pidfile
        pidfile::remove_pidfile(&self.pidfile_path);

        Ok(())
    }
}

/// Marker error a handler returns when `ty` never advertised the capability it
/// needs.
///
/// Carries the installed `ty` version so the response can name it.
/// [`to_daemon_error`] turns this into a structured `unsupported_by_ty` error
/// instead of the generic internal error every other failure maps to.
#[derive(Debug)]
struct UnsupportedCapability {
    /// Feature slug, e.g. [`CALL_HIERARCHY_FEATURE`]
    feature: &'static str,
    ty_version: String,
}

impl std::fmt::Display for UnsupportedCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ty {} does not support {}", self.ty_version, self.feature.replace('_', " "))
    }
}

impl std::error::Error for UnsupportedCapability {}

/// Capability gate: fail unless the server advertised what `feature` needs.
///
/// On a `ty` without it the LSP method is unknown, and the client would see an
/// empty result — indistinguishable from "nothing found". Handlers call this
/// before opening a document or sending any request.
fn require_capability(
    advertised: bool,
    feature: &'static str,
    ty_version: &str,
) -> Result<(), UnsupportedCapability> {
    if advertised {
        return Ok(());
    }
    Err(UnsupportedCapability { feature, ty_version: ty_version.to_string() })
}

/// Map a handler failure to the error sent on the wire.
///
/// A missing ty capability is not an internal failure — it is a permanent,
/// actionable condition, so it gets its own error code and carries the version
/// the CLI should name.
fn to_daemon_error(error: &anyhow::Error) -> DaemonError {
    match error.downcast_ref::<UnsupportedCapability>() {
        Some(unsupported) => {
            DaemonError::unsupported_by_ty(unsupported.feature, &unsupported.ty_version)
        }
        None => DaemonError::internal_error(error.to_string()),
    }
}

/// Whether `item` is the class whose name is at the position in `query`.
///
/// For a class whose decorator returns something else, ty answers with the type
/// of that instead: `@print` above a class gives `NoneType`. Reporting it would
/// show the hierarchy of a class nobody asked about.
fn is_class_at(item: &TypeHierarchyItem, query: &PositionQuery) -> bool {
    let start = &item.selection_range.start;
    (start.line, start.character) == (query.line, query.column)
}

/// Whether ty takes `path` for another file.
///
/// tyf does not escape the URIs it sends, so ty reads `%XX`, `#` and `?` in a
/// path as URI syntax. It then finds none of the project's other classes:
/// <https://github.com/mojzis/ty-find/issues/190>.
fn is_misread_as_uri(path: &Path) -> bool {
    let path = path.to_string_lossy();
    path.contains(['#', '?']) || percent_decode(&path) != path
}

/// Whether `uri`, as ty returned it, is the file at `path` (canonicalized).
fn is_in_file(uri: &str, path: &Path) -> bool {
    Path::new(&percent_decode(uri.strip_prefix("file://").unwrap_or(uri))) == path
}

/// Drop classes that are in `items` more than once, keeping the order.
///
/// Seen once from ty 1.5.0 in projects with a symlinked file, and not
/// reproduced since. The walk would show the second one as already expanded.
fn without_repeats(mut items: Vec<TypeHierarchyItem>) -> Vec<TypeHierarchyItem> {
    let mut seen = HashSet::new();
    items.retain(|item| seen.insert(node_key(item)));
    items
}

/// Identity of a definition: `(uri, selectionRange.start)`.
///
/// `selectionRange` (the name token) rather than `range`, because `range`
/// starts at the first decorator line and would make a decorated function look
/// like a different node depending on how it was reached.
pub(super) type NodeKey = (String, u32, u32);

/// The [`NodeKey`] of a call or type hierarchy item.
pub(super) fn node_key(item: &CallHierarchyItem) -> NodeKey {
    (item.uri.clone(), item.selection_range.start.line, item.selection_range.start.character)
}

/// Breadth-first walker over the call graph.
///
/// Two separate suppression rules keep the output bounded, and they mean
/// different things:
///
/// * **cycle** — the node is already on the path from the root back to here.
///   Expanding would not terminate. Marked `(cycle)`.
/// * **deduped** — the node was already expanded *somewhere* in this tree, on
///   a different branch, **with at least as much depth budget as here**.
///   Expanding again would repeat a subtree the reader has already seen.
///   Marked `↑`.
///
/// A diamond hits the second rule, direct and mutual recursion hit the first.
struct CallWalker<'a> {
    client: &'a TyLspClient,
    direction: CallDirection,
    depth: u32,
    include_external: bool,
    /// `file://` prefix of the workspace root, with a trailing slash.
    workspace_uri_prefix: String,
    /// Every node expanded so far in this tree, mapped to the depth budget it
    /// was expanded with (`depth - level`). Drives the `deduped` marker.
    ///
    /// The budget matters: a node first met at the depth cap is expanded with
    /// nothing left, so its children are absent. Suppressing a later, shallower
    /// occurrence would point `↑` at a subtree that was never printed,
    /// silently dropping nodes that were inside the requested depth.
    expanded: HashMap<NodeKey, u32>,
}

impl CallWalker<'_> {
    /// Whether a definition lives outside the workspace root (stdlib,
    /// site-packages, vendored typeshed).
    fn is_external(&self, item: &CallHierarchyItem) -> bool {
        !item.uri.starts_with(&self.workspace_uri_prefix)
    }

    /// Build a node for `item`, without children.
    fn leaf(&self, item: &CallHierarchyItem, call_sites: Vec<u32>) -> CallNode {
        let external = self.is_external(item);
        // An external node carries no location unless asked for: the point of
        // the default is one unexpandable line per stdlib callee. The position
        // travels with the URI — coordinates without a file resolve to nothing.
        let located = !external || self.include_external;
        CallNode {
            name: item.name.clone(),
            kind: item.kind.clone(),
            detail: item.detail.clone(),
            uri: located.then(|| item.uri.clone()),
            line: located.then_some(item.selection_range.start.line),
            column: located.then_some(item.selection_range.start.character),
            call_sites,
            external,
            cycle: false,
            deduped: false,
            children: Vec::new(),
        }
    }

    /// Walk from a root item to the configured depth.
    async fn walk_root(&mut self, item: &CallHierarchyItem) -> Result<CallNode> {
        // Dedup is scoped to one tree: a `↑` in one symbol's output must never
        // point into another symbol's output, since each tree has to be
        // readable on its own.
        self.expanded.clear();

        let mut root = self.leaf(item, Vec::new());
        let key = node_key(item);
        self.expanded.insert(key.clone(), self.depth);
        root.children = self.expand(item, &[key], 0).await?;
        Ok(root)
    }

    /// One hop from `item`, then recurse.
    ///
    /// `path` is the chain of keys from the root down to (and including)
    /// `item`, used for cycle detection. It is a slice rather than a set
    /// because a call chain never gets deep enough for the linear scan to
    /// matter (max 5) and the order aids debugging.
    ///
    /// Recursion is boxed because this is an `async fn` calling itself.
    fn expand<'s>(
        &'s mut self,
        item: &'s CallHierarchyItem,
        path: &'s [NodeKey],
        level: u32,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<CallNode>>> + Send + 's>>
    {
        Box::pin(async move {
            if level >= self.depth {
                return Ok(Vec::new());
            }

            // No warm-up retry here, deliberately. An empty result is the
            // *normal* answer for a leaf function or an entry point, not a
            // cold-start miss — and the root's `prepareCallHierarchy` already
            // retried and came back non-empty, which proves the server is warm.
            // Retrying every empty result cost the full back-off ladder
            // (~1.5 s) per childless node: an 8-way fan-out took 12 s and a
            // 24-way one blew the request timeout, at the default depth.
            let calls = self.client.call_hierarchy_calls(item, self.direction).await?;

            let mut children: Vec<CallNode> = Vec::with_capacity(calls.len());
            // External callees are collapsed by name: `ty` reports one entry
            // per `@overload`, so `math.floor` arrives twice and `print` twice.
            // They are never expanded and carry no distinguishing detail, so
            // rendering them once is the honest shape.
            // (Spike finding 2 — docs/dev/call-hierarchy-spike.md.)
            let mut seen_external: HashSet<String> = HashSet::new();

            for (child_item, from_ranges) in &calls {
                let call_sites: Vec<u32> = from_ranges.iter().map(|r| r.start.line).collect();

                if self.is_external(child_item) {
                    if seen_external.insert(child_item.name.clone()) {
                        children.push(self.leaf(child_item, call_sites));
                    }
                    continue;
                }

                let child_key = node_key(child_item);

                if path.contains(&child_key) {
                    let mut node = self.leaf(child_item, call_sites);
                    node.cycle = true;
                    children.push(node);
                    continue;
                }

                // Suppress only when the earlier expansion had at least as much
                // budget as this one — otherwise its subtree is a truncated
                // version of what belongs here, and pointing at it would hide
                // nodes that are inside the requested depth.
                let budget = self.depth - level - 1;
                match self.expanded.get(&child_key) {
                    Some(&previous) if previous >= budget => {
                        let mut node = self.leaf(child_item, call_sites);
                        node.deduped = true;
                        children.push(node);
                        continue;
                    }
                    _ => self.expanded.insert(child_key.clone(), budget),
                };

                let mut node = self.leaf(child_item, call_sites);
                let mut child_path = path.to_vec();
                child_path.push(child_key);
                node.children = self.expand(child_item, &child_path, level + 1).await?;
                children.push(node);
            }

            Ok(children)
        })
    }
}

/// Context for the optional ripgrep-based early termination check.
///
/// When provided, `with_warmup` will run `rg` after the first empty result
/// to check whether the symbol text exists in any `.py` file. If it doesn't,
/// retries are skipped — the symbol provably does not exist.
struct RgCheck<'a> {
    symbol: &'a str,
    workspace_root: &'a std::path::Path,
}

/// Retry an LSP operation with exponential back-off when it returns an "empty" result.
///
/// On cold start the ty LSP server may not have finished indexing a document
/// or the workspace, causing operations to return empty/null results. This
/// helper retries with the given delays until `is_ready` returns `true`.
///
/// When `rg_check` is provided, uses ripgrep as a fast negative filter after the
/// first empty result: if the symbol doesn't appear in any `.py` file, bail
/// immediately instead of retrying.
async fn with_warmup<T, F, Fut>(
    description: &str,
    delays: &[u64],
    is_ready: impl Fn(&T) -> bool,
    mut operation: F,
    rg_check: Option<RgCheck<'_>>,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    let result = operation().await?;
    if is_ready(&result) {
        return Ok(result);
    }

    // After the first empty result, check if the symbol exists in the workspace
    // using ripgrep. If rg confirms it doesn't exist, skip all retries.
    // Run in spawn_blocking to avoid blocking the tokio runtime.
    if let Some(ref check) = rg_check {
        let symbol = check.symbol.to_owned();
        let workspace = check.workspace_root.to_owned();
        let exists = tokio::task::spawn_blocking(move || {
            crate::ripgrep::symbol_might_exist_in_workspace(&symbol, &workspace)
        })
        .await
        .unwrap_or(true); // If spawn_blocking panics, conservatively continue retries

        if !exists {
            tracing::debug!(
                "{description}: rg confirms symbol '{}' not found, skipping retries",
                check.symbol
            );
            return Ok(result);
        }
    }

    for delay_ms in delays {
        tracing::debug!("{description} not ready, retrying in {delay_ms}ms...");
        tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
        let result = operation().await?;
        if is_ready(&result) {
            return Ok(result);
        }
    }

    tracing::debug!("{description} still not ready after retries");
    operation().await
}

/// Send a framed error response to the client.
async fn send_error_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    error: DaemonError,
) -> Result<()> {
    let error_response = DaemonResponse::error(0, error);
    let response_json = serde_json::to_string(&error_response)?;
    let framed = format!("Content-Length: {}\r\n\r\n{response_json}", response_json.len());
    writer.write_all(framed.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_socket_path() {
        let path = DaemonServer::get_socket_path().expect("should return a valid socket path");
        assert!(path.to_string_lossy().contains("ty-find"));
    }

    #[test]
    fn capability_gate_passes_when_advertised() {
        assert!(require_capability(true, TYPE_HIERARCHY_FEATURE, "0.0.20").is_ok());
    }

    #[test]
    fn missing_capability_maps_to_unsupported_by_ty() {
        for feature in [CALL_HIERARCHY_FEATURE, TYPE_HIERARCHY_FEATURE, IMPLEMENTATION_FEATURE] {
            let gate = require_capability(false, feature, "0.0.18")
                .expect_err("a missing capability must be refused");
            let error = to_daemon_error(&gate.into());
            assert_eq!(error.code, -32005);
            assert_eq!(error.as_unsupported_by_ty(), Some((feature, "0.0.18")));
        }
    }

    fn class_item(uri: &str, line: u32, character: u32) -> TypeHierarchyItem {
        use crate::lsp::protocol::{Position, Range};
        let start = Position { line, character };
        let range = Range { start: start.clone(), end: start };
        TypeHierarchyItem {
            name: "A".to_string(),
            kind: SymbolKind::Class,
            detail: None,
            uri: uri.to_string(),
            range: range.clone(),
            selection_range: range,
            tags: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn a_class_returned_twice_is_kept_once() {
        let (a, b) = ("file:///w/a.py", "file:///w/b.py");
        let items = [(b, 3), (a, 3), (b, 3), (a, 9), (a, 3)];
        let kept = without_repeats(items.map(|(uri, line)| class_item(uri, line, 6)).to_vec());
        let kept: Vec<_> = kept.iter().map(node_key).collect();
        assert_eq!(kept, [(b, 3), (a, 3), (a, 9)].map(|(uri, line)| (uri.to_string(), line, 6)));
    }

    #[test]
    fn only_the_class_at_the_queried_position_is_kept() {
        let item = |line, character| class_item("file:///w/a.py", line, character);
        let query = PositionQuery {
            label: "A".to_string(),
            file: PathBuf::from("/w/a.py"),
            line: 3,
            column: 6,
        };
        assert!(is_class_at(&item(3, 6), &query));
        assert!(!is_class_at(&item(3, 7), &query));
        assert!(!is_class_at(&item(1004, 6), &query));
    }

    #[test]
    fn uris_match_the_file_they_were_made_from() {
        // What ty 1.0.0 returns for a file in a directory with that name.
        for (path, uri) in [
            ("/w/plain/a.py", "file:///w/plain/a.py"),
            ("/w/sp ace/a.py", "file:///w/sp%20ace/a.py"),
            ("/w/uni\u{f1}/a.py", "file:///w/uni%C3%B1/a.py"),
        ] {
            assert!(is_in_file(uri, Path::new(path)), "{path}");
            assert!(!is_misread_as_uri(Path::new(path)), "{path}");
        }
        for (path, uri) in [
            ("/w/per%20cent/a.py", "file:///w/per%20cent/a.py"),
            ("/w/per%41cent/a.py", "file:///w/perAcent/a.py"),
            ("/w/hash#dir/a.py", "file:///w/hash"),
            ("/w/q?dir/a.py", "file:///w/q"),
        ] {
            assert!(!is_in_file(uri, Path::new(path)), "{path}");
            assert!(is_misread_as_uri(Path::new(path)), "{path}");
        }
        // A `%` that does not start an escape is only a character.
        assert!(!is_misread_as_uri(Path::new("/w/100%/a.py")));
    }

    #[test]
    fn other_failures_map_to_internal_error() {
        let error = to_daemon_error(&anyhow::anyhow!("inner").context("Invalid parameters"));
        assert_eq!(error.code, -32603);
        assert_eq!(error.message, DaemonError::internal_error("Invalid parameters").message);
        assert_eq!(error.as_unsupported_by_ty(), None);
    }

    /// Parameters are checked before any ty process is started, so this needs
    /// no ty. The reply must carry the request's own id.
    #[tokio::test]
    async fn invalid_parameters_are_named_in_the_error() {
        let server = DaemonServer::new(PathBuf::from("/tmp/ty-find-invalid-params-test.sock"));
        for (method, message) in [
            (Method::CallHierarchy, "Invalid call hierarchy parameters"),
            (Method::TypeHierarchy, "Invalid type hierarchy parameters"),
            (Method::Implementation, "Invalid implementation parameters"),
        ] {
            let request = DaemonRequest::with_id(7, method, serde_json::json!({}));
            let response = server.handle_request(request).await;
            assert_eq!(response.id, 7);
            assert!(response.result.is_none());
            let error = response.error.expect("empty parameters must be refused");
            assert_eq!(error.code, -32603);
            assert_eq!(error.message, message);
        }
    }

    #[test]
    fn test_server_creation() {
        let socket_path = PathBuf::from("/tmp/test-ty-find.sock");
        let server = DaemonServer::new(socket_path.clone());
        assert_eq!(server.socket_path, socket_path);
    }

    #[tokio::test]
    async fn test_ping_handler() {
        let socket_path = PathBuf::from("/tmp/test-ty-find.sock");
        let server = DaemonServer::new(socket_path);

        let params = serde_json::json!({});
        let value = server.handle_ping(params).await.expect("ping should succeed");

        assert_eq!(value["status"], "running");
        assert_eq!(value["active_workspaces"], 0);
        assert_eq!(value["cache_size"], 0);
        // Uptime should be a small number since the server was just created
        assert!(value["uptime"].as_u64().unwrap() < 5);
    }

    #[tokio::test]
    async fn test_ping_includes_transport_info() {
        let socket_path = PathBuf::from("/tmp/test-ty-find-transport.sock");
        let server = DaemonServer::new(socket_path.clone());

        let params = serde_json::json!({});
        let value = server.handle_ping(params).await.expect("ping should succeed");

        // Socket path should be included
        assert_eq!(value["socket_path"].as_str().unwrap(), socket_path.to_string_lossy().as_ref());
        // TCP port defaults to 0 before binding
        assert!(value["tcp_port"].is_number());
    }

    #[test]
    fn test_find_symbol_recursive_top_level() {
        use crate::lsp::protocol::{DocumentSymbol, Position, Range, SymbolKind};

        let range = Range {
            start: Position { line: 0, character: 0 },
            end: Position { line: 5, character: 0 },
        };
        let symbols = vec![DocumentSymbol {
            name: "Animal".to_string(),
            detail: None,
            kind: SymbolKind::Class,
            tags: None,
            deprecated: None,
            range: range.clone(),
            selection_range: range,
            children: None,
        }];

        let found = DaemonServer::find_symbol_recursive(&symbols, "Animal");
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "Animal");

        let not_found = DaemonServer::find_symbol_recursive(&symbols, "Dog");
        assert!(not_found.is_none());
    }

    #[test]
    fn test_find_symbol_recursive_nested() {
        use crate::lsp::protocol::{DocumentSymbol, Position, Range, SymbolKind};

        let range = Range {
            start: Position { line: 0, character: 0 },
            end: Position { line: 20, character: 0 },
        };
        let inner_range = Range {
            start: Position { line: 10, character: 4 },
            end: Position { line: 15, character: 0 },
        };

        let nested_class = DocumentSymbol {
            name: "InnerWidget".to_string(),
            detail: None,
            kind: SymbolKind::Class,
            tags: None,
            deprecated: None,
            range: inner_range.clone(),
            selection_range: inner_range,
            children: None,
        };

        let outer_class = DocumentSymbol {
            name: "OuterPanel".to_string(),
            detail: None,
            kind: SymbolKind::Class,
            tags: None,
            deprecated: None,
            range: range.clone(),
            selection_range: range,
            children: Some(vec![nested_class]),
        };

        let symbols = vec![outer_class];

        // Should find the nested class
        let found = DaemonServer::find_symbol_recursive(&symbols, "InnerWidget");
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "InnerWidget");

        // Should still find the outer class
        let found = DaemonServer::find_symbol_recursive(&symbols, "OuterPanel");
        assert!(found.is_some());
    }

    #[test]
    fn test_extract_member_signature_method() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\ndef speak(self) -> str\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "speak");
        assert_eq!(sig, "speak(self) -> str");
    }

    #[test]
    fn test_extract_member_signature_property() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\n(property) name: str\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "name");
        assert_eq!(sig, "name: str");
    }

    #[test]
    fn test_extract_member_signature_with_docstring() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\ndef describe(self) -> str\n```\n---\nDescribe the animal."
                .to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "describe");
        assert_eq!(sig, "describe(self) -> str");
        assert!(!sig.contains("Describe"));
    }

    #[test]
    fn test_extract_member_signature_class_variable() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\nMAX_LEGS: int\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "MAX_LEGS");
        assert_eq!(sig, "MAX_LEGS: int");
    }

    #[test]
    fn test_extract_member_signature_scalar() {
        use crate::lsp::protocol::HoverContents;

        let contents = HoverContents::Scalar("int".to_string());
        let sig = DaemonServer::extract_member_signature(&contents, "count");
        assert_eq!(sig, "count: int");
    }

    #[test]
    fn test_extract_member_signature_multiline() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\ndef assist(\n    self,\n    task: str,\n    duration_minutes: int = 30\n) -> str\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "assist");
        assert_eq!(sig, "assist(self, task: str, duration_minutes: int = 30) -> str");
    }

    #[test]
    fn test_extract_member_signature_bare_type() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\ndict[str, ServiceDog]\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "registry");
        assert_eq!(sig, "registry: dict[str, ServiceDog]");
    }

    #[test]
    fn test_extract_member_signature_bare_property() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\nproperty\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "is_certified");
        assert_eq!(sig, "is_certified: property");
    }

    #[test]
    fn test_extract_member_signature_xml_fence() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```xml\n<element>text</element>\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "config");
        // The XML content doesn't start with def/class, so it should be treated as bare type
        assert!(sig.contains("config"));
    }

    #[test]
    fn test_extract_member_signature_text_fence() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```text\nstr | None\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "value");
        assert_eq!(sig, "value: str | None");
    }

    #[test]
    fn test_extract_member_signature_method_prefix() {
        use crate::lsp::protocol::{HoverContents, MarkupContent, MarkupKind};

        let contents = HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: "```python\n(method) def foo(self) -> int\n```".to_string(),
        });
        let sig = DaemonServer::extract_member_signature(&contents, "foo");
        assert_eq!(sig, "foo(self) -> int");
    }

    #[test]
    fn test_extract_member_signature_array_hover() {
        use crate::lsp::protocol::{HoverContents, MarkedString, MarkedStringOrString};

        let contents = HoverContents::Array(vec![
            MarkedStringOrString::MarkedString(MarkedString {
                language: "python".to_string(),
                value: "def greet(self) -> str".to_string(),
            }),
            MarkedStringOrString::String("A greeting method".to_string()),
        ]);
        let sig = DaemonServer::extract_member_signature(&contents, "greet");
        // Array hover concatenates all entries; the function signature is extracted and
        // the plain-text description is appended after it.
        assert_eq!(sig, "greet(self) -> str A greeting method");
    }

    #[test]
    fn test_collapse_signature_single_line() {
        let sig = "def foo(self, x: int) -> str";
        let result = DaemonServer::collapse_signature(sig);
        assert_eq!(result, sig);
    }

    #[test]
    fn test_collapse_signature_multiline_complex() {
        let sig = "def process(\n    self,\n    data: list[dict[str, Any]],\n    timeout: int = 30,\n    retries: int = 3\n) -> Result[str, Error]";
        let result = DaemonServer::collapse_signature(sig);
        assert_eq!(
            result,
            "def process(self, data: list[dict[str, Any]], timeout: int = 30, retries: int = 3) -> Result[str, Error]"
        );
    }

    #[test]
    fn test_find_symbol_recursive_empty_tree() {
        let symbols: Vec<crate::lsp::protocol::DocumentSymbol> = vec![];
        let found = DaemonServer::find_symbol_recursive(&symbols, "anything");
        assert!(found.is_none());
    }

    #[test]
    fn test_find_symbol_recursive_deeply_nested() {
        use crate::lsp::protocol::{DocumentSymbol, Position, Range, SymbolKind};

        let range = Range {
            start: Position { line: 0, character: 0 },
            end: Position { line: 30, character: 0 },
        };

        let deepest = DocumentSymbol {
            name: "deep_method".to_string(),
            detail: None,
            kind: SymbolKind::Method,
            tags: None,
            deprecated: None,
            range: range.clone(),
            selection_range: range.clone(),
            children: None,
        };

        let middle = DocumentSymbol {
            name: "InnerClass".to_string(),
            detail: None,
            kind: SymbolKind::Class,
            tags: None,
            deprecated: None,
            range: range.clone(),
            selection_range: range.clone(),
            children: Some(vec![deepest]),
        };

        let outer = DocumentSymbol {
            name: "OuterClass".to_string(),
            detail: None,
            kind: SymbolKind::Class,
            tags: None,
            deprecated: None,
            range: range.clone(),
            selection_range: range,
            children: Some(vec![middle]),
        };

        let symbols = vec![outer];
        let found = DaemonServer::find_symbol_recursive(&symbols, "deep_method");
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "deep_method");
    }
}
