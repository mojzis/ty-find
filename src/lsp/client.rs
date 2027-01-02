use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

use crate::lsp::protocol::{
    CallDirection, CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall,
    DocumentSymbol, DocumentSymbolParams, GotoDefinitionParams, Hover, HoverParams, LSPRequest,
    LSPResponse, Location, Position, ReferenceContext, ReferenceParams, SymbolInformation,
    TextDocumentIdentifier, TextDocumentPositionParams, TypeDirection, TypeHierarchyItem,
    WorkspaceSymbolParams,
};
use crate::lsp::server::TyLspServer;

/// Keys under `capabilities` in the `initialize` result for the features tyf
/// gates on. All three are newer than tyf's ty version floor.
const CALL_HIERARCHY_PROVIDER: &str = "callHierarchyProvider";
const TYPE_HIERARCHY_PROVIDER: &str = "typeHierarchyProvider";
const IMPLEMENTATION_PROVIDER: &str = "implementationProvider";

pub struct TyLspClient {
    /// Kept alive so the child process is killed when the client is dropped.
    server: TyLspServer,
    stdin: tokio::sync::Mutex<tokio::process::ChildStdin>,
    request_id: AtomicU64,
    pending_requests: Arc<Mutex<HashMap<u64, oneshot::Sender<LSPResponse>>>>,
    /// URIs of documents already sent via `textDocument/didOpen`.
    /// Duplicate opens violate LSP protocol and can cause the server to
    /// re-analyze the file, returning null hover during the re-analysis window.
    opened_documents: Mutex<HashSet<String>>,
    /// Whether the server advertised `callHierarchyProvider` at `initialize`.
    ///
    /// Recorded once, from the initialize result. `ty` only gained call
    /// hierarchy in 0.0.41, well above tyf's 0.0.15 version floor, so this is
    /// the first capability tyf has to gate on rather than assume.
    supports_call_hierarchy: AtomicBool,
    /// Whether the server advertised `typeHierarchyProvider` at `initialize`.
    supports_type_hierarchy: AtomicBool,
    /// Whether the server advertised `implementationProvider` at `initialize`.
    supports_implementation: AtomicBool,
}

/// Build a `file://` URI from a file path, canonicalizing it first.
async fn file_uri(file_path: &str) -> Result<String> {
    let canonical = tokio::fs::canonicalize(file_path)
        .await
        .with_context(|| format!("Failed to resolve path: {file_path}"))?;
    Ok(format!("file://{}", canonical.display()))
}

/// Parse an LSP response that returns an array of items.
fn parse_response_array<T: DeserializeOwned>(response: LSPResponse) -> Result<Vec<T>> {
    match response.result {
        Some(Value::Array(arr)) => {
            serde_json::from_value(Value::Array(arr)).context("Failed to parse LSP response array")
        }
        _ => Ok(vec![]),
    }
}

/// Turn an LSP error response into an `Err`.
///
/// The parsers here read a response without a result as empty. Queries where
/// empty is a meaningful answer ("no subclasses") check for an error first.
fn reject_lsp_error(response: LSPResponse, method: &str) -> Result<LSPResponse> {
    if let Some(error) = &response.error {
        anyhow::bail!("ty failed {method}: {} (code {})", error.message, error.code);
    }
    Ok(response)
}

/// The LSP error code for an answer that became outdated while it was computed.
const CONTENT_MODIFIED: i32 = -32801;

/// How long (ms) to wait before sending a request again after
/// [`CONTENT_MODIFIED`].
const CONTENT_MODIFIED_DELAYS: [u64; 5] = [10, 50, 100, 200, 400];

/// Send a request for which an error must not read as an empty answer.
///
/// ty cancels running requests with [`CONTENT_MODIFIED`] whenever a document is
/// opened, which another `tyf` using the same daemon can do at any moment. The
/// request itself is fine, so it is sent again.
async fn send_checked<F, Fut>(method: &str, mut send: F) -> Result<LSPResponse>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<LSPResponse>>,
{
    for delay in CONTENT_MODIFIED_DELAYS {
        let response = send().await?;
        if response.error.as_ref().is_none_or(|error| error.code != CONTENT_MODIFIED) {
            return reject_lsp_error(response, method);
        }
        tracing::debug!("{method}: content modified, retrying in {delay}ms...");
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }
    reject_lsp_error(send().await?, method)
}

/// Parse a response that is a single `Location`, an array of them, or null.
///
/// `what` names the request in the error message.
fn parse_locations(response: LSPResponse, what: &str) -> Result<Vec<Location>> {
    match response.result {
        Some(Value::Array(arr)) => serde_json::from_value(Value::Array(arr))
            .with_context(|| format!("Failed to parse {what} locations")),
        Some(value @ Value::Object(_)) => {
            let loc: Location = serde_json::from_value(value)
                .with_context(|| format!("Failed to parse {what} location"))?;
            Ok(vec![loc])
        }
        _ => Ok(vec![]),
    }
}

/// Whether an `initialize` result advertises `provider`.
///
/// LSP lets a provider be a boolean or an options object, so absent, `null`
/// and `false` mean unsupported and anything else means supported.
fn advertises(initialize_result: Option<&Value>, provider: &str) -> bool {
    initialize_result
        .and_then(|result| result.get("capabilities"))
        .and_then(|capabilities| capabilities.get(provider))
        .is_some_and(|value| !value.is_null() && value != false)
}

/// Build the `InitializeParams` JSON for the ty LSP server.
///
/// Includes `initializationOptions.configuration.src.include = ["**"]` to
/// override any restrictive `[tool.ty.src]` settings in `pyproject.toml`,
/// ensuring tyf can search the entire workspace.
fn build_init_params(workspace_root: &str) -> serde_json::Value {
    serde_json::json!({
        "processId": std::process::id(),
        "rootPath": workspace_root,
        "rootUri": format!("file://{workspace_root}"),
        "capabilities": {
            "textDocument": {
                "definition": {
                    "dynamicRegistration": false,
                    "linkSupport": false
                },
                "hover": {
                    "dynamicRegistration": false,
                    "contentFormat": ["markdown", "plaintext"]
                },
                "references": {
                    "dynamicRegistration": false
                },
                "documentSymbol": {
                    "dynamicRegistration": false,
                    "hierarchicalDocumentSymbolSupport": true
                },
                "callHierarchy": {
                    "dynamicRegistration": false
                },
                "typeHierarchy": {
                    "dynamicRegistration": false
                },
                "implementation": {
                    "dynamicRegistration": false,
                    "linkSupport": false
                }
            },
            "workspace": {
                "symbol": {
                    "dynamicRegistration": false
                }
            }
        },
        "initializationOptions": {
            "configuration": {
                "src": {
                    "include": ["**"]
                }
            }
        }
    })
}

impl TyLspClient {
    pub async fn new(workspace_root: &str) -> Result<Self> {
        let mut server =
            TyLspServer::start(workspace_root).await.context("Failed to start ty LSP server")?;

        let stdin = server.take_stdin();
        let stdout = server.take_stdout();

        let client = Self {
            server,
            stdin: tokio::sync::Mutex::new(stdin),
            request_id: AtomicU64::new(1),
            pending_requests: Arc::new(Mutex::new(HashMap::new())),
            opened_documents: Mutex::new(HashSet::new()),
            supports_call_hierarchy: AtomicBool::new(false),
            supports_type_hierarchy: AtomicBool::new(false),
            supports_implementation: AtomicBool::new(false),
        };

        // Must start reading responses before sending initialize,
        // otherwise the initialize response is never consumed and we deadlock.
        client.start_response_handler(stdout);
        tracing::debug!("Sending LSP initialize request...");
        tracing::debug!(
            "overriding ty src.include to [\"**\"] (ignoring pyproject.toml restrictions)"
        );
        client.initialize(workspace_root).await.context("Failed to initialize LSP session")?;
        tracing::debug!("LSP client initialized successfully");
        Ok(client)
    }

    async fn initialize(&self, workspace_root: &str) -> Result<()> {
        let init_params = build_init_params(workspace_root);

        let response = self.send_request("initialize", init_params).await?;

        // TODO(version-floor): `callHierarchyProvider` first appears in ty
        // 0.0.41 (see docs/dev/call-hierarchy-spike.md), far above the current
        // 0.0.15 floor in ci/ty-versions.json. This gate is what lets `tyf
        // calls` fail with a clear message instead of an empty tree on an older
        // ty; feed it into the version-floor decision.
        // Type hierarchy (0.0.20) and implementation (0.0.64) are gated the same
        // way; see docs/dev/TY_VERSIONS.md.
        for (provider, flag) in [
            (CALL_HIERARCHY_PROVIDER, &self.supports_call_hierarchy),
            (TYPE_HIERARCHY_PROVIDER, &self.supports_type_hierarchy),
            (IMPLEMENTATION_PROVIDER, &self.supports_implementation),
        ] {
            let supported = advertises(response.result.as_ref(), provider);
            flag.store(supported, Ordering::SeqCst);
            tracing::debug!("server advertises {provider}: {supported}");
        }

        self.send_notification("initialized", serde_json::json!({})).await?;

        // Readiness probe: ensure the server can process requests after
        // initialization. Without this, the first real request often arrives
        // before the server is ready, returning empty/null results.
        self.send_request("workspace/symbol", serde_json::json!({"query": ""})).await?;

        Ok(())
    }

    /// Open a document and return whether it was newly opened.
    ///
    /// Returns `true` if this was the first `didOpen` for this URI.
    /// Returns `false` if the document was already open (no notification sent).
    ///
    /// LSP protocol requires exactly one `didOpen` per document. Sending it
    /// again causes the server to re-analyze from scratch, which can make
    /// hover/references return null during the re-analysis window.
    pub async fn open_document(&self, file_path: &str) -> Result<bool> {
        let uri = file_uri(file_path).await?;

        {
            let mut opened = self.opened_documents.lock().expect("opened_documents mutex poisoned");
            if !opened.insert(uri.clone()) {
                tracing::debug!("open_document: already open, skipping didOpen for {uri}");
                return Ok(false);
            }
        }

        let text = tokio::fs::read_to_string(file_path)
            .await
            .with_context(|| format!("Failed to read file: {file_path}"))?;

        self.send_notification(
            "textDocument/didOpen",
            serde_json::json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": "python",
                    "version": 1,
                    "text": text
                }
            }),
        )
        .await?;

        Ok(true)
    }

    pub async fn goto_definition(
        &self,
        file_path: &str,
        line: u32,
        character: u32,
    ) -> Result<Vec<Location>> {
        let uri = file_uri(file_path).await?;

        let params = GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: Position { line, character },
            },
            work_done_token: None,
            partial_result_token: None,
        };

        let response =
            self.send_request("textDocument/definition", serde_json::to_value(params)?).await?;

        parse_locations(response, "definition")
    }

    pub async fn find_references(
        &self,
        file_path: &str,
        line: u32,
        character: u32,
        include_declaration: bool,
    ) -> Result<Vec<Location>> {
        let uri = file_uri(file_path).await?;

        let params = ReferenceParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: Position { line, character },
            },
            context: ReferenceContext { include_declaration },
            work_done_token: None,
            partial_result_token: None,
        };

        let response =
            self.send_request("textDocument/references", serde_json::to_value(params)?).await?;

        parse_response_array(response)
    }

    pub async fn hover(&self, file_path: &str, line: u32, character: u32) -> Result<Option<Hover>> {
        let uri = file_uri(file_path).await?;

        let params = HoverParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri },
                position: Position { line, character },
            },
            work_done_token: None,
        };

        let response =
            self.send_request("textDocument/hover", serde_json::to_value(params)?).await?;

        match response.result {
            Some(value) if !value.is_null() => {
                let hover: Hover =
                    serde_json::from_value(value).context("Failed to parse hover response")?;
                Ok(Some(hover))
            }
            _ => Ok(None),
        }
    }

    pub async fn workspace_symbols(&self, query: &str) -> Result<Vec<SymbolInformation>> {
        let params = WorkspaceSymbolParams {
            query: query.to_string(),
            work_done_token: None,
            partial_result_token: None,
        };

        let response = self.send_request("workspace/symbol", serde_json::to_value(params)?).await?;

        parse_response_array(response)
    }

    pub async fn document_symbols(&self, file_path: &str) -> Result<Vec<DocumentSymbol>> {
        let uri = file_uri(file_path).await?;

        let params = DocumentSymbolParams {
            text_document: TextDocumentIdentifier { uri },
            work_done_token: None,
            partial_result_token: None,
        };

        let response =
            self.send_request("textDocument/documentSymbol", serde_json::to_value(params)?).await?;

        parse_response_array(response)
    }

    /// The `ty` version backing this client (e.g. `"0.0.73"`).
    pub fn ty_version(&self) -> &str {
        self.server.ty_version()
    }

    /// Whether the server advertised call hierarchy support at `initialize`.
    pub fn supports_call_hierarchy(&self) -> bool {
        self.supports_call_hierarchy.load(Ordering::SeqCst)
    }

    /// Whether the server advertised type hierarchy support at `initialize`.
    pub fn supports_type_hierarchy(&self) -> bool {
        self.supports_type_hierarchy.load(Ordering::SeqCst)
    }

    /// Whether the server advertised implementation lookup at `initialize`.
    pub fn supports_implementation(&self) -> bool {
        self.supports_implementation.load(Ordering::SeqCst)
    }

    /// Send a request whose only parameters are a document and a position.
    async fn send_position_request(
        &self,
        method: &str,
        file_path: &str,
        line: u32,
        character: u32,
    ) -> Result<LSPResponse> {
        let params = TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri: file_uri(file_path).await? },
            position: Position { line, character },
        };
        self.send_request(method, serde_json::to_value(params)?).await
    }

    /// Resolve the call hierarchy item(s) at a position.
    ///
    /// The position must be on the symbol's **name token** — `ty` returns
    /// `null` for the `def`/`class` keyword itself (see
    /// `docs/dev/call-hierarchy-spike.md`). Callers coming from
    /// `workspace/symbol` must adjust the column first.
    ///
    /// An empty vector means either "not a callable here" or "server still
    /// warming up"; the two are indistinguishable in one response, so callers
    /// retry via the daemon's `with_warmup`.
    pub async fn prepare_call_hierarchy(
        &self,
        file_path: &str,
        line: u32,
        character: u32,
    ) -> Result<Vec<CallHierarchyItem>> {
        let response = self
            .send_position_request("textDocument/prepareCallHierarchy", file_path, line, character)
            .await?;

        parse_response_array(response)
    }

    /// Fetch the calls one hop from `item`, in the given direction.
    ///
    /// The item is sent back as the server produced it (including any fields
    /// tyf does not model), per the LSP call-hierarchy contract.
    ///
    /// Returns `(item, from_ranges)` pairs: for `Outgoing` the item is the
    /// callee and the ranges are its call sites in `item`'s body; for
    /// `Incoming` the item is the caller and the ranges are the call sites
    /// inside *that* caller.
    pub async fn call_hierarchy_calls(
        &self,
        item: &CallHierarchyItem,
        direction: CallDirection,
    ) -> Result<Vec<(CallHierarchyItem, Vec<crate::lsp::protocol::Range>)>> {
        let params = serde_json::json!({ "item": serde_json::to_value(item)? });
        let response = self.send_request(direction.lsp_method(), params).await?;

        match direction {
            CallDirection::Outgoing => {
                let calls: Vec<CallHierarchyOutgoingCall> = parse_response_array(response)?;
                Ok(calls.into_iter().map(|c| (c.to, c.from_ranges)).collect())
            }
            CallDirection::Incoming => {
                let calls: Vec<CallHierarchyIncomingCall> = parse_response_array(response)?;
                Ok(calls.into_iter().map(|c| (c.from, c.from_ranges)).collect())
            }
        }
    }

    /// Resolve the type hierarchy item(s) at a position.
    ///
    /// An empty vector means either "not a class here" or "server still
    /// warming up", so callers retry via the daemon's `with_warmup`.
    pub async fn prepare_type_hierarchy(
        &self,
        file_path: &str,
        line: u32,
        character: u32,
    ) -> Result<Vec<TypeHierarchyItem>> {
        let method = "textDocument/prepareTypeHierarchy";
        let send = || self.send_position_request(method, file_path, line, character);

        parse_response_array(send_checked(method, send).await?)
    }

    /// Fetch the classes one hop from `item`, in the given direction.
    ///
    /// The item is sent back as the server produced it, including any fields
    /// tyf does not model.
    pub async fn type_hierarchy_related(
        &self,
        item: &TypeHierarchyItem,
        direction: TypeDirection,
    ) -> Result<Vec<TypeHierarchyItem>> {
        let params = serde_json::json!({ "item": serde_json::to_value(item)? });
        let method = direction.lsp_method();
        let send = || self.send_request(method, params.clone());

        parse_response_array(send_checked(method, send).await?)
    }

    /// Find the implementations of the symbol at a position. For a method that
    /// is the method itself plus its overrides.
    pub async fn goto_implementation(
        &self,
        file_path: &str,
        line: u32,
        character: u32,
    ) -> Result<Vec<Location>> {
        let method = "textDocument/implementation";
        let response = self.send_position_request(method, file_path, line, character).await?;

        parse_locations(reject_lsp_error(response, method)?, "implementation")
    }

    async fn send_request(&self, method: &str, params: Value) -> Result<LSPResponse> {
        let id = self.request_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();

        {
            let mut pending =
                self.pending_requests.lock().expect("pending_requests mutex poisoned");
            pending.insert(id, tx);
        }

        let request = LSPRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::Number(id.into()),
            method: method.to_string(),
            params,
        };

        tracing::debug!("Sending LSP request: {method} (id: {id})");
        self.send_message(&request).await?;

        let response = rx.await.context("LSP response channel closed unexpectedly")?;

        if let Some(ref error) = response.error {
            tracing::debug!("LSP error response for {method} (id: {id}): {error:?}");
        } else {
            tracing::debug!("LSP response received for {method} (id: {id})");
        }

        Ok(response)
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<()> {
        let notification = serde_json::json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });

        self.send_raw_message(&notification.to_string()).await
    }

    async fn send_message<T: serde::Serialize>(&self, message: &T) -> Result<()> {
        let content = serde_json::to_string(message).context("Failed to serialize LSP message")?;
        self.send_raw_message(&content).await
    }

    async fn send_raw_message(&self, content: &str) -> Result<()> {
        let message = format!("Content-Length: {}\r\n\r\n{content}", content.len());
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(message.as_bytes()).await.context("Failed to write to LSP stdin")?;
        stdin.flush().await.context("Failed to flush LSP stdin")?;
        Ok(())
    }

    fn start_response_handler(&self, stdout: BufReader<tokio::process::ChildStdout>) {
        let pending_requests = Arc::clone(&self.pending_requests);

        // JoinHandle intentionally not stored — the task exits naturally when
        // the server's stdout closes (EOF), which happens when TyLspServer is
        // dropped and the child process is killed.
        tokio::spawn(async move {
            let mut stdout = stdout;
            let mut buffer = String::new();
            let mut content_length: Option<usize> = None;

            loop {
                buffer.clear();
                match stdout.read_line(&mut buffer).await {
                    Ok(0) => {
                        tracing::debug!("LSP server stdout closed (EOF)");
                        break;
                    }
                    Ok(_) => {
                        if buffer.starts_with("Content-Length:") {
                            if let Some(len_str) =
                                buffer.strip_prefix("Content-Length:").map(str::trim)
                            {
                                content_length = len_str.parse().ok();
                            }
                        } else if buffer.trim().is_empty() {
                            if let Some(len) = content_length.take() {
                                let mut content = vec![0; len];
                                if stdout.read_exact(&mut content).await.is_ok() {
                                    if let Ok(response_str) = String::from_utf8(content) {
                                        // Parse as generic JSON first to distinguish
                                        // responses from server-initiated messages.
                                        // Server notifications and requests have a "method"
                                        // field; responses do not. Without this check,
                                        // serde ignores unknown fields and a server request
                                        // like client/registerCapability could deserialize
                                        // as LSPResponse{id, result:None, error:None},
                                        // consuming a pending request's channel with a
                                        // bogus empty response.
                                        match serde_json::from_str::<Value>(&response_str) {
                                            Ok(value) => {
                                                if value.get("method").is_some() {
                                                    let method = value
                                                        .get("method")
                                                        .and_then(|m| m.as_str())
                                                        .unwrap_or("unknown");
                                                    tracing::debug!(
                                                        "Skipping server-initiated message: {method}"
                                                    );
                                                    continue;
                                                }
                                                if let Ok(response) =
                                                    serde_json::from_value::<LSPResponse>(value)
                                                {
                                                    if let Value::Number(id_num) = &response.id {
                                                        if let Some(id) = id_num.as_u64() {
                                                            let mut pending = pending_requests
                                                                .lock()
                                                                .expect(
                                                                    "pending_requests mutex poisoned",
                                                                );
                                                            if let Some(sender) =
                                                                pending.remove(&id)
                                                            {
                                                                let _ = sender.send(response);
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    tracing::debug!(
                                                        "Failed to parse LSP response: {}",
                                                        response_str
                                                            .chars()
                                                            .take(200)
                                                            .collect::<String>()
                                                    );
                                                }
                                            }
                                            Err(e) => {
                                                tracing::debug!(
                                                    "Failed to parse LSP message as JSON: {e}"
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        tracing::debug!("LSP server stdout read error: {e}");
                        break;
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::protocol::{LSPError, LSPResponse};
    use serde_json::{json, Value};

    #[test]
    fn initialize_params_include_src_override() {
        let params = build_init_params("/tmp/test");
        let include = &params["initializationOptions"]["configuration"]["src"]["include"];
        assert_eq!(include, &serde_json::json!(["**"]));
    }

    #[test]
    fn initialize_params_no_other_overrides() {
        let params = build_init_params("/tmp/test");
        let config = &params["initializationOptions"]["configuration"];
        // Only src should be present — no environment, rules, or other overrides
        let obj = config.as_object().expect("configuration should be an object");
        assert_eq!(obj.len(), 1, "only src should be overridden");
        assert!(obj.contains_key("src"));
    }

    #[test]
    fn initialize_params_declare_type_hierarchy_and_implementation() {
        let params = build_init_params("/tmp/test");
        let text_document = &params["capabilities"]["textDocument"];
        assert_eq!(text_document["typeHierarchy"], json!({ "dynamicRegistration": false }));
        // `linkSupport: false` keeps replies as plain `Location[]`.
        assert_eq!(
            text_document["implementation"],
            json!({ "dynamicRegistration": false, "linkSupport": false })
        );
    }

    const PROVIDERS: [&str; 3] =
        [CALL_HIERARCHY_PROVIDER, TYPE_HIERARCHY_PROVIDER, IMPLEMENTATION_PROVIDER];

    #[test]
    fn provider_values_that_mean_unsupported() {
        for provider in PROVIDERS {
            for capabilities in [json!({}), json!({ provider: null }), json!({ provider: false })] {
                let result = json!({ "capabilities": capabilities });
                assert!(!advertises(Some(&result), provider), "{provider} in {result}");
            }
        }
    }

    #[test]
    fn provider_values_that_mean_supported() {
        for provider in PROVIDERS {
            for value in [json!(true), json!({}), json!({ "workDoneProgress": true })] {
                let result = json!({ "capabilities": { provider: value } });
                assert!(advertises(Some(&result), provider), "{provider} in {result}");
            }
        }
    }

    #[test]
    fn nothing_is_advertised_without_capabilities() {
        for provider in PROVIDERS {
            assert!(!advertises(None, provider));
            assert!(!advertises(Some(&json!({})), provider));
        }
    }

    /// Each provider is read on its own: ty 0.0.20 to 0.0.40 has type
    /// hierarchy and neither of the others.
    #[test]
    fn providers_are_independent() {
        for advertised in PROVIDERS {
            let result = json!({ "capabilities": { advertised: true } });
            for provider in PROVIDERS {
                assert_eq!(advertises(Some(&result), provider), provider == advertised);
            }
        }
    }

    /// An LSP error must not read as "nothing found".
    #[test]
    fn lsp_error_is_reported_and_success_passes_through() {
        let response =
            |result, error| LSPResponse { jsonrpc: "2.0".into(), id: json!(1), result, error };
        let error = LSPError { code: -32603, message: "boom".into() };
        let failed = reject_lsp_error(response(None, Some(error)), "typeHierarchy/subtypes");
        let Err(err) = failed else { panic!("an LSP error must be an error") };
        assert_eq!(err.to_string(), "ty failed typeHierarchy/subtypes: boom (code -32603)");

        let passed = reject_lsp_error(response(Some(json!([])), None), "typeHierarchy/subtypes");
        assert_eq!(passed.unwrap().result, Some(json!([])));
    }

    /// Answer a request with each of `codes` in turn, `None` being a success.
    /// Returns the result and how many requests were sent.
    async fn send_checked_against(codes: &[Option<i32>]) -> (Result<LSPResponse>, usize) {
        let sent = std::cell::Cell::new(0);
        let result = send_checked("typeHierarchy/subtypes", || {
            let code = codes[sent.get().min(codes.len() - 1)];
            sent.set(sent.get() + 1);
            let error = code.map(|code| LSPError { code, message: "boom".into() });
            let result = code.is_none().then(|| json!([]));
            async { Ok(LSPResponse { jsonrpc: "2.0".into(), id: json!(1), result, error }) }
        })
        .await;
        (result, sent.get())
    }

    #[tokio::test]
    async fn content_modified_is_retried_and_other_errors_are_not() {
        let (result, sent) =
            send_checked_against(&[Some(CONTENT_MODIFIED), Some(CONTENT_MODIFIED), None]).await;
        assert_eq!((result.unwrap().result, sent), (Some(json!([])), 3));

        let (result, sent) = send_checked_against(&[Some(-32603), None]).await;
        assert!(result.is_err());
        assert_eq!(sent, 1);

        let (result, sent) = send_checked_against(&[Some(CONTENT_MODIFIED)]).await;
        let Err(err) = result else { panic!("must give up with an error") };
        assert_eq!(err.to_string(), "ty failed typeHierarchy/subtypes: boom (code -32801)");
        assert_eq!(sent, CONTENT_MODIFIED_DELAYS.len() + 1);
    }

    #[test]
    fn locations_parse_from_array_single_object_and_null() {
        let location = |line: u32| {
            json!({
                "uri": "file:///test.py",
                "range": {
                    "start": { "line": line, "character": 8 },
                    "end": { "line": line, "character": 12 }
                }
            })
        };
        let lines = |result: Option<Value>| -> Vec<u32> {
            let response = LSPResponse { jsonrpc: "2.0".into(), id: json!(1), result, error: None };
            let locations = parse_locations(response, "implementation").unwrap();
            locations.iter().map(|l| l.range.start.line).collect()
        };
        assert_eq!(lines(Some(json!([location(10), location(32)]))), [10, 32]);
        assert_eq!(lines(Some(location(49))), [49]);
        assert_eq!(lines(Some(Value::Null)), [0; 0]);
    }

    #[test]
    fn test_parse_response_array_with_locations() {
        let response = LSPResponse {
            jsonrpc: "2.0".to_string(),
            id: Value::Number(1.into()),
            result: Some(json!([
                {
                    "uri": "file:///test.py",
                    "range": {
                        "start": {"line": 0, "character": 0},
                        "end": {"line": 0, "character": 5}
                    }
                }
            ])),
            error: None,
        };
        let locations: Vec<crate::lsp::protocol::Location> =
            parse_response_array(response).unwrap();
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0].uri, "file:///test.py");
    }

    #[test]
    fn test_parse_response_array_null_result() {
        let response = LSPResponse {
            jsonrpc: "2.0".to_string(),
            id: Value::Number(1.into()),
            result: None,
            error: None,
        };
        let locations: Vec<crate::lsp::protocol::Location> =
            parse_response_array(response).unwrap();
        assert!(locations.is_empty());
    }

    #[test]
    fn test_parse_response_array_non_array_result() {
        let response = LSPResponse {
            jsonrpc: "2.0".to_string(),
            id: Value::Number(1.into()),
            result: Some(json!({"key": "value"})),
            error: None,
        };
        let locations: Vec<crate::lsp::protocol::Location> =
            parse_response_array(response).unwrap();
        assert!(locations.is_empty());
    }

    #[test]
    fn test_parse_response_array_empty_array() {
        let response = LSPResponse {
            jsonrpc: "2.0".to_string(),
            id: Value::Number(1.into()),
            result: Some(json!([])),
            error: None,
        };
        let locations: Vec<crate::lsp::protocol::Location> =
            parse_response_array(response).unwrap();
        assert!(locations.is_empty());
    }

    #[tokio::test]
    async fn test_file_uri_valid_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.py");
        std::fs::write(&file, "x = 1").unwrap();

        let uri = file_uri(file.to_str().unwrap()).await.unwrap();
        assert!(uri.starts_with("file://"));
        assert!(uri.contains("test.py"));
    }

    #[tokio::test]
    async fn test_file_uri_nonexistent_path() {
        let result = file_uri("/nonexistent/path/to/file.py").await;
        assert!(result.is_err());
    }
}
