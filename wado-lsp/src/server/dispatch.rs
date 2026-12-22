//! LSP request dispatcher: routes incoming JSON-RPC methods to `Engine` calls
//! and enforces the server-lifecycle rules from LSP 3.18.

use std::io::Write;

use serde_json::Value;

use crate::Engine;
use crate::host::FilesystemCompilerHost;
use crate::host::package_sources;
use crate::semantic_tokens::{TOKEN_MODIFIERS, TOKEN_TYPES};
use crate::server::rename::{self, Notices, RenameClient};
use crate::server::rpc::{
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DocumentFilter, InitializeParams, InitializeResult, InlayHintParams, JsonRpcIncomingResponse,
    JsonRpcRequest, PrepareRenameResult, PublishDiagnosticsParams, ReferenceParams, Registration,
    RegistrationParams, RenameOptions, RenameParams, RenameProvider, SemanticTokens,
    SemanticTokensLegend, SemanticTokensOptions, SemanticTokensParams, ServerCapabilities,
    ServerInfo, ShowMessageParams, TextDocumentContentOptions, TextDocumentContentParams,
    TextDocumentContentResult, TextDocumentPositionParams, TextDocumentRegistrationOptions,
    TextDocumentSyncOptions, WorkspaceServerCapabilities, error_codes, message_type,
    text_document_sync_kind,
};
use crate::server::transport;
use crate::text::PositionEncoding;

const STDLIB_SCHEMES: &[&str] = &["core", "wasi"];

/// The `languageId` of the Markdown documents a rename edits the `wado` blocks
/// of. The server asks a client to sync them and offers them nothing else, so
/// it holds them as text and never analyzes them.
const MARKDOWN: &str = "markdown";

const MARKDOWN_SELECTOR: &[DocumentFilter] = &[DocumentFilter { language: MARKDOWN }];

/// The id of the request carrying [`markdown_sync`], by which its reply is
/// known.
const MARKDOWN_SYNC_ID: &str = "register-markdown-sync";

/// The registration asking the client to sync Markdown, sent once
/// `initialized` arrives.
fn markdown_sync() -> RegistrationParams {
    let options = |sync_kind| TextDocumentRegistrationOptions {
        document_selector: MARKDOWN_SELECTOR,
        sync_kind,
    };
    RegistrationParams {
        registrations: vec![
            Registration {
                id: "markdown-did-open",
                method: "textDocument/didOpen",
                register_options: options(None),
            },
            Registration {
                id: "markdown-did-change",
                method: "textDocument/didChange",
                register_options: options(Some(text_document_sync_kind::FULL)),
            },
            Registration {
                id: "markdown-did-close",
                method: "textDocument/didClose",
                register_options: options(None),
            },
        ],
    }
}

/// The document a request targets. [`query`] needs it before the handler
/// runs, to root the request's [`FilesystemCompilerHost`].
trait TargetDocument {
    fn uri(&self) -> &str;
}

macro_rules! target_document {
    ($($params:ty),+ $(,)?) => {
        $(
            impl TargetDocument for $params {
                fn uri(&self) -> &str {
                    &self.text_document.uri
                }
            }
        )+
    };
}

target_document!(
    TextDocumentPositionParams,
    ReferenceParams,
    SemanticTokensParams,
    InlayHintParams,
);

/// Run a document-scoped query: decode the params, build the host for the
/// document they name, hand both to `handler`, and reply with its result.
async fn query<P, R, W, F>(
    engine: &Engine,
    writer: &mut W,
    id: Option<&Value>,
    params: Value,
    handler: F,
) -> Result<(), String>
where
    P: serde::de::DeserializeOwned + TargetDocument,
    R: serde::Serialize,
    W: Write,
    F: AsyncFnOnce(&Engine, P, &FilesystemCompilerHost) -> R,
{
    transport::typed_request(writer, id, params, async |p: P| {
        let host = transport::host_for_uri(p.uri());
        handler(engine, p, &host).await
    })
    .await
}

/// Tracks server lifecycle per LSP 3.18 §Server lifecycle.
///
/// - `initialized` flips to `true` once the server has *responded* to
///   `initialize`. Before that, requests must be rejected with
///   `ServerNotInitialized` and notifications (except `exit`) must be dropped.
/// - `shutdown_requested` flips to `true` once the server has responded to
///   `shutdown`. After that, every request except `exit` must fail with
///   `InvalidRequest` and every notification except `exit` must be dropped.
/// - `exit_code` is set by the `exit` notification. `dispatch` never calls
///   `std::process::exit` itself — `wado lsp` invokes it inside a
///   longer-lived process — so the owning loop reads this and returns.
///
/// It also holds what the client has said that later requests answer by:
/// `rename` shapes a rename's answer, and `markdown_sync` is whether to ask it
/// to sync Markdown.
#[derive(Default)]
pub struct Lifecycle {
    pub initialized: bool,
    pub shutdown_requested: bool,
    pub exit_code: Option<i32>,
    pub rename: RenameClient,
    pub markdown_sync: bool,
}

impl Lifecycle {
    /// Takes the client's reply to a request the server sent: Markdown is
    /// synced once the client accepts the registration asking for it.
    pub fn receive(&mut self, response: &JsonRpcIncomingResponse) {
        if response.id == MARKDOWN_SYNC_ID && response.error.is_none() {
            self.rename.markdown_synced = true;
        }
    }
}

pub async fn dispatch<W: Write>(
    engine: &mut Engine,
    writer: &mut W,
    lifecycle: &mut Lifecycle,
    request: JsonRpcRequest,
) -> Result<(), String> {
    let method = request.method.as_str();
    let id = request.id.as_ref();
    let params = request.params;

    if method == "exit" {
        // LSP 3.18 §exit: 0 when `shutdown` was requested first, else 1.
        lifecycle.exit_code = Some(i32::from(!lifecycle.shutdown_requested));
        return Ok(());
    }

    if !lifecycle.initialized && method != "initialize" {
        if let Some(id) = id {
            transport::send_error(
                writer,
                id,
                error_codes::SERVER_NOT_INITIALIZED,
                format!("server not initialized: received {method} before initialize"),
            )?;
        }
        return Ok(());
    }

    if lifecycle.shutdown_requested {
        if let Some(id) = id {
            transport::send_error(
                writer,
                id,
                error_codes::INVALID_REQUEST,
                format!("server is shutting down: rejected {method}"),
            )?;
        }
        return Ok(());
    }

    match method {
        "initialize" => {
            if let Some(id) = id {
                if lifecycle.initialized {
                    transport::send_error(
                        writer,
                        id,
                        error_codes::INVALID_REQUEST,
                        "server already initialized".to_string(),
                    )?;
                    return Ok(());
                }
                let parsed: InitializeParams = serde_json::from_value(params).unwrap_or_default();
                let client_encodings = parsed
                    .capabilities
                    .general
                    .as_ref()
                    .and_then(|g| g.position_encodings.clone())
                    .unwrap_or_default();
                let encoding = PositionEncoding::negotiate(&client_encodings);
                engine.set_position_encoding(encoding);
                let rename = parsed
                    .capabilities
                    .text_document
                    .as_ref()
                    .and_then(|t| t.rename.clone())
                    .unwrap_or_default();
                let annotated = rename.honors_change_annotations
                    && parsed
                        .capabilities
                        .workspace
                        .as_ref()
                        .and_then(|w| w.workspace_edit.as_ref())
                        .is_some_and(|e| {
                            e.document_changes && e.change_annotation_support.is_some()
                        });
                lifecycle.rename.notices = if annotated {
                    Notices::Confirm
                } else {
                    Notices::Warn
                };
                lifecycle.rename.document_changes = parsed
                    .capabilities
                    .workspace
                    .as_ref()
                    .and_then(|w| w.workspace_edit.as_ref())
                    .is_some_and(|e| e.document_changes);
                // A rename edits every file of the package, which only a
                // server that can list them may offer.
                let rename_provider =
                    package_sources::available().then_some(if rename.prepare_support {
                        RenameProvider::Options(RenameOptions {
                            prepare_provider: true,
                        })
                    } else {
                        RenameProvider::Plain(true)
                    });
                // The Markdown a rename edits is synced where the client can
                // register sync for it alone; elsewhere it is read from disk.
                lifecycle.markdown_sync = rename_provider.is_some()
                    && parsed
                        .capabilities
                        .text_document
                        .as_ref()
                        .and_then(|t| t.synchronization.as_ref())
                        .is_some_and(|s| s.dynamic_registration);
                let result = InitializeResult {
                    capabilities: ServerCapabilities {
                        position_encoding: Some(encoding.as_wire()),
                        text_document_sync: Some(TextDocumentSyncOptions {
                            open_close: true,
                            change: text_document_sync_kind::FULL,
                        }),
                        definition_provider: Some(true),
                        hover_provider: Some(true),
                        references_provider: Some(true),
                        document_highlight_provider: Some(true),
                        rename_provider,
                        semantic_tokens_provider: Some(SemanticTokensOptions {
                            legend: SemanticTokensLegend {
                                token_types: TOKEN_TYPES,
                                token_modifiers: TOKEN_MODIFIERS,
                            },
                            full: true,
                        }),
                        inlay_hint_provider: Some(true),
                        workspace: Some(WorkspaceServerCapabilities {
                            text_document_content: Some(TextDocumentContentOptions {
                                schemes: STDLIB_SCHEMES,
                            }),
                        }),
                    },
                    server_info: Some(ServerInfo {
                        name: "wado-lsp",
                        version: Some(env!("CARGO_PKG_VERSION")),
                    }),
                };
                transport::send_response(writer, id, result)?;
                lifecycle.initialized = true;
            }
        }
        "initialized" => {
            if lifecycle.markdown_sync {
                transport::send_request(
                    writer,
                    MARKDOWN_SYNC_ID,
                    "client/registerCapability",
                    markdown_sync(),
                )?;
            }
        }
        "shutdown" => {
            lifecycle.shutdown_requested = true;
            if let Some(id) = id {
                transport::send_response(writer, id, Value::Null)?;
            }
        }
        "textDocument/didOpen" => {
            let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(params) else {
                return Ok(());
            };
            let uri = &p.text_document.uri;
            if let Some(version) = p.text_document.version {
                engine.set_document_version(uri, version);
            }
            if p.text_document.language_id.as_deref() == Some(MARKDOWN) {
                engine.open_text(uri, p.text_document.text);
            } else {
                engine.open_document(uri, p.text_document.text);
                transport::publish_diagnostics(engine, uri, writer).await?;
            }
        }
        "textDocument/didChange" => {
            let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(params) else {
                return Ok(());
            };
            let uri = &p.text_document.uri;
            engine.set_document_version(uri, p.text_document.version);
            if let Some(change) = p.content_changes.into_iter().last() {
                engine.update_document(uri, change.text);
                if engine.get_document(uri).is_some() {
                    transport::publish_diagnostics(engine, uri, writer).await?;
                }
            }
        }
        "textDocument/definition" => {
            query(
                engine,
                writer,
                id,
                params,
                async |e, p: TextDocumentPositionParams, host| {
                    e.definition(&p.text_document.uri, p.position, host).await
                },
            )
            .await?;
        }
        "textDocument/hover" => {
            query(
                engine,
                writer,
                id,
                params,
                async |e, p: TextDocumentPositionParams, host| {
                    e.hover(&p.text_document.uri, p.position, host).await
                },
            )
            .await?;
        }
        "textDocument/references" => {
            query(
                engine,
                writer,
                id,
                params,
                async |e, p: ReferenceParams, host| {
                    e.references(
                        &p.text_document.uri,
                        p.position,
                        p.context.include_declaration,
                        host,
                    )
                    .await
                },
            )
            .await?;
        }
        "textDocument/documentHighlight" => {
            query(
                engine,
                writer,
                id,
                params,
                async |e, p: TextDocumentPositionParams, host| {
                    e.document_highlight(&p.text_document.uri, p.position, host)
                        .await
                },
            )
            .await?;
        }
        "textDocument/prepareRename" => {
            query(
                engine,
                writer,
                id,
                params,
                async |e, p: TextDocumentPositionParams, host| {
                    e.prepare_rename(&p.text_document.uri, p.position, host)
                        .await
                        .map(|(range, placeholder)| PrepareRenameResult { range, placeholder })
                },
            )
            .await?;
        }
        "textDocument/rename" => {
            if let Some(id) = id {
                let Some(p) = transport::decode_or_error::<RenameParams, _>(writer, id, params)?
                else {
                    return Ok(());
                };
                match rename::rename(engine, &p, lifecycle.rename).await {
                    Ok((edit, warning)) => {
                        if let Some(message) = warning {
                            let params = ShowMessageParams {
                                kind: message_type::WARNING,
                                message,
                            };
                            transport::send_notification(writer, "window/showMessage", params)?;
                        }
                        transport::send_response(writer, id, edit)?;
                    }
                    Err(message) => {
                        transport::send_error(writer, id, error_codes::REQUEST_FAILED, message)?;
                    }
                }
            }
        }
        "textDocument/semanticTokens/full" => {
            query(
                engine,
                writer,
                id,
                params,
                async |e, p: SemanticTokensParams, host| SemanticTokens {
                    data: e.semantic_tokens(&p.text_document.uri, host).await,
                },
            )
            .await?;
        }
        "textDocument/inlayHint" => {
            query(
                engine,
                writer,
                id,
                params,
                async |e, p: InlayHintParams, host| {
                    e.inlay_hints(&p.text_document.uri, p.range, host).await
                },
            )
            .await?;
        }
        "workspace/textDocumentContent" => {
            if let Some(id) = id {
                let Some(p) =
                    transport::decode_or_error::<TextDocumentContentParams, _>(writer, id, params)?
                else {
                    return Ok(());
                };
                match engine.text_document_content(&p.uri) {
                    Some(text) => {
                        let result = TextDocumentContentResult {
                            text: text.to_string(),
                        };
                        transport::send_response(writer, id, result)?;
                    }
                    None => {
                        transport::send_error(
                            writer,
                            id,
                            error_codes::REQUEST_FAILED,
                            format!("no bundled content for URI: {}", p.uri),
                        )?;
                    }
                }
            }
        }
        "textDocument/didClose" => {
            let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(params) else {
                return Ok(());
            };
            let uri = &p.text_document.uri;
            engine.close_document(uri);
            let params = PublishDiagnosticsParams {
                uri: uri.clone(),
                diagnostics: Vec::new(),
            };
            transport::send_notification(writer, "textDocument/publishDiagnostics", params)?;
        }
        _ => {
            if let Some(id) = id {
                transport::send_error(
                    writer,
                    id,
                    error_codes::METHOD_NOT_FOUND,
                    format!("method not found: {method}"),
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Markdown is synced once the client accepts the registration, and not
    /// when it declines it or answers another request.
    #[test]
    fn markdown_is_synced_by_an_accepted_registration_alone() {
        let reply = |id: &str, error: Option<Value>| JsonRpcIncomingResponse {
            jsonrpc: "2.0".to_string(),
            id: Value::from(id),
            result: None,
            error,
        };
        let synced = |response| {
            let mut lifecycle = Lifecycle::default();
            lifecycle.receive(&response);
            lifecycle.rename.markdown_synced
        };
        assert!(synced(reply(MARKDOWN_SYNC_ID, None)));
        assert!(!synced(reply(
            MARKDOWN_SYNC_ID,
            Some(Value::from("declined"))
        )));
        assert!(!synced(reply("another", None)));
    }

    /// A server no lister was installed in, as the wasm build is, cannot read
    /// the package a rename edits, so it does not offer one.
    #[test]
    fn no_rename_without_a_lister() {
        let mut engine = Engine::new();
        let mut lifecycle = Lifecycle::default();
        let mut out = Vec::new();
        let request: JsonRpcRequest = serde_json::from_value(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "capabilities": { "textDocument": { "rename": { "prepareSupport": true } } } },
        }))
        .unwrap();
        futures::executor::block_on(dispatch(&mut engine, &mut out, &mut lifecycle, request))
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        let (_, body) = text.split_once("\r\n\r\n").unwrap();
        let response: Value = serde_json::from_str(body).unwrap();
        let capabilities = &response["result"]["capabilities"];
        assert!(capabilities.is_object(), "got: {response}");
        assert!(
            capabilities.get("renameProvider").is_none(),
            "got: {capabilities}"
        );
    }
}
