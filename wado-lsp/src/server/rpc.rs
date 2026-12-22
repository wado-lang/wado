//! LSP JSON-RPC envelope and request/response param types used by the stdio
//! server.
//!
//! Semantic LSP types (Position, Range, Diagnostic, ...) live at the crate root
//! and are reused here. This module only defines the protocol-handling layer:
//! JSON-RPC framing, request param shapes, server capabilities.
//!
//! Spec reference:
//! <https://microsoft.github.io/language-server-protocol/specifications/lsp/3.18/specification/>.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Diagnostic, Position, Range};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextDocumentIdentifier {
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionedTextDocumentIdentifier {
    pub uri: String,
    pub version: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentItem {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DidOpenTextDocumentParams {
    pub text_document: TextDocumentItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DidChangeTextDocumentParams {
    pub text_document: VersionedTextDocumentIdentifier,
    pub content_changes: Vec<TextDocumentContentChangeEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextDocumentContentChangeEvent {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DidCloseTextDocumentParams {
    pub text_document: TextDocumentIdentifier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentPositionParams {
    pub text_document: TextDocumentIdentifier,
    pub position: Position,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceParams {
    pub text_document: TextDocumentIdentifier,
    pub position: Position,
    #[serde(default)]
    pub context: ReferenceContext,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceContext {
    #[serde(default)]
    pub include_declaration: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameParams {
    pub text_document: TextDocumentIdentifier,
    pub position: Position,
    pub new_name: String,
}

/// LSP `PrepareRenameResult`, in its `{ range, placeholder }` form.
#[derive(Debug, Clone, Serialize)]
pub struct PrepareRenameResult {
    pub range: Range,
    pub placeholder: String,
}

/// LSP `WorkspaceEdit`: `changes` for a client that takes no annotations,
/// `document_changes` with `change_annotations` for one that does.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEdit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<BTreeMap<String, Vec<TextEdit>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_changes: Option<Vec<TextDocumentEdit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_annotations: Option<BTreeMap<String, ChangeAnnotation>>,
}

/// LSP `TextEdit`, or `AnnotatedTextEdit` where `annotation_id` is set.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextEdit {
    pub range: Range,
    pub new_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotation_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentEdit {
    pub text_document: OptionalVersionedTextDocumentIdentifier,
    pub edits: Vec<TextEdit>,
}

/// A document named without a version: the edit applies to it as it stands.
#[derive(Debug, Clone, Serialize)]
pub struct OptionalVersionedTextDocumentIdentifier {
    pub uri: String,
    pub version: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeAnnotation {
    pub label: String,
    pub needs_confirmation: bool,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShowMessageParams {
    #[serde(rename = "type")]
    pub kind: u32,
    pub message: String,
}

/// LSP `MessageType`, the values the server sends.
pub mod message_type {
    pub const WARNING: u32 = 2;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticTokensParams {
    pub text_document: TextDocumentIdentifier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlayHintParams {
    pub text_document: TextDocumentIdentifier,
    pub range: Range,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentContentParams {
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentContentResult {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticTokens {
    pub data: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishDiagnosticsParams {
    pub uri: String,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub capabilities: ServerCapabilities,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_info: Option<ServerInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerInfo {
    pub name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<&'static str>,
}

/// Subset of LSP `InitializeParams` the engine consults during
/// negotiation. Everything we do not read is ignored via `#[serde(default)]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    #[serde(default)]
    pub capabilities: ClientCapabilities,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCapabilities {
    #[serde(default)]
    pub general: Option<GeneralClientCapabilities>,
    #[serde(default)]
    pub text_document: Option<TextDocumentClientCapabilities>,
    #[serde(default)]
    pub workspace: Option<WorkspaceClientCapabilities>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentClientCapabilities {
    #[serde(default)]
    pub synchronization: Option<TextDocumentSyncClientCapabilities>,
    #[serde(default)]
    pub rename: Option<RenameClientCapabilities>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentSyncClientCapabilities {
    #[serde(default)]
    pub dynamic_registration: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameClientCapabilities {
    #[serde(default)]
    pub prepare_support: bool,
    #[serde(default)]
    pub honors_change_annotations: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceClientCapabilities {
    #[serde(default)]
    pub workspace_edit: Option<WorkspaceEditClientCapabilities>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEditClientCapabilities {
    #[serde(default)]
    pub document_changes: bool,
    /// Present when the client honors `changeAnnotations`; what it holds does
    /// not matter here.
    #[serde(default)]
    pub change_annotation_support: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneralClientCapabilities {
    /// Position encodings the client supports (LSP 3.18
    /// §general.positionEncodings). The server picks one and echoes
    /// it back in `InitializeResult::capabilities.positionEncoding`.
    /// Absent / empty means "utf-16 only" per spec.
    #[serde(default)]
    pub position_encodings: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerCapabilities {
    /// Echo of the negotiated position encoding. `None` falls back to the
    /// LSP default `utf-16`; the dispatcher always populates this for
    /// clarity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_encoding: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_document_sync: Option<TextDocumentSyncOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition_provider: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover_provider: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references_provider: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_highlight_provider: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rename_provider: Option<RenameProvider>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_tokens_provider: Option<SemanticTokensOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inlay_hint_provider: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceServerCapabilities>,
}

/// `true`, or `RenameOptions`, which the server may send only to a client
/// that states `prepareSupport` (LSP 3.18 §rename).
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum RenameProvider {
    Plain(bool),
    Options(RenameOptions),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameOptions {
    pub prepare_provider: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceServerCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_document_content: Option<TextDocumentContentOptions>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TextDocumentContentOptions {
    pub schemes: &'static [&'static str],
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentSyncOptions {
    pub open_close: bool,
    pub change: u32,
}

/// LSP `TextDocumentSyncKind`, mirrored whole so the value the server
/// advertises reads against its alternatives. Only `FULL` is served today;
/// `INCREMENTAL` is on the roadmap.
pub mod text_document_sync_kind {
    pub const NONE: u32 = 0;
    pub const FULL: u32 = 1;
    pub const INCREMENTAL: u32 = 2;
}

#[derive(Debug, Clone, Serialize)]
pub struct SemanticTokensOptions {
    pub legend: SemanticTokensLegend,
    pub full: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticTokensLegend {
    pub token_types: &'static [&'static str],
    pub token_modifiers: &'static [&'static str],
}

/// `client/registerCapability`'s params (LSP 3.18 §`client_registerCapability`).
#[derive(Debug, Clone, Serialize)]
pub struct RegistrationParams {
    pub registrations: Vec<Registration>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Registration {
    pub id: &'static str,
    pub method: &'static str,
    pub register_options: TextDocumentRegistrationOptions,
}

/// The options of a text document sync registration: `sync_kind` only for
/// `textDocument/didChange`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDocumentRegistrationOptions {
    pub document_selector: &'static [DocumentFilter],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_kind: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentFilter {
    pub language: &'static str,
}

/// A message from the client: a request or a notification, or the response to
/// a request the server sent.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum IncomingMessage {
    Request(JsonRpcRequest),
    Response(JsonRpcIncomingResponse),
}

/// The client's response to a request the server sent. The server waits on
/// none; [`Lifecycle::receive`](super::dispatch::Lifecycle::receive) takes it
/// when it comes.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JsonRpcIncomingResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// A request the server sends the client.
#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcOutgoingRequest<T: Serialize> {
    pub jsonrpc: &'static str,
    pub id: &'static str,
    pub method: &'static str,
    pub params: T,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse<'a, T: Serialize> {
    pub jsonrpc: &'static str,
    pub id: &'a Value,
    pub result: T,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcErrorResponse<'a> {
    pub jsonrpc: &'static str,
    pub id: &'a Value,
    pub error: JsonRpcError,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcNotification<T: Serialize> {
    pub jsonrpc: &'static str,
    pub method: &'static str,
    pub params: T,
}

pub mod error_codes {
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    /// Server received a request/notification before `initialize`.
    /// LSP 3.18 §initialize.
    pub const SERVER_NOT_INITIALIZED: i32 = -32002;
    /// A request was syntactically correct (method known, params valid)
    /// but failed for a request-specific reason. LSP 3.18 §responseError.
    pub const REQUEST_FAILED: i32 = -32803;
}
