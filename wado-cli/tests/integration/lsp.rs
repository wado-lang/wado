//! Integration tests for `wado lsp` and `wado query` subcommands.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use predicates::prelude::*;
use serde_json::{Value, json};

use crate::common::{project_root, wado, wado_in, wado_process};

/// Cap on `read_message` so a regression that stops the LSP from
/// responding fails the test in seconds rather than hanging until the
/// outer cargo timeout (often minutes). Generous enough for cold starts
/// and the bundled-stdlib parse on the first request.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// JSON-RPC helpers
// ---------------------------------------------------------------------------

fn encode_message(msg: &Value) -> Vec<u8> {
    let body = serde_json::to_string(msg).unwrap();
    format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes()
}

/// Read one Content-Length-framed JSON-RPC message from `reader`. Returns
/// `Err` on EOF or a malformed frame; the caller is responsible for
/// surfacing the error (typically as a channel close).
fn read_framed<R: Read>(reader: &mut R) -> std::io::Result<Value> {
    let mut header_buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        reader.read_exact(&mut byte)?;
        header_buf.push(byte[0]);
        if header_buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let header = std::str::from_utf8(&header_buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let length: usize = header
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "missing Content-Length")
        })?
        .trim()
        .parse()
        .map_err(|e: std::num::ParseIntError| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e)
        })?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

// ---------------------------------------------------------------------------
// LSP session helper
// ---------------------------------------------------------------------------

/// Drives a `wado lsp` child process from a sync test thread. The child's
/// stdout is parsed on a background thread and queued onto an mpsc channel
/// so `read_message` can apply a timeout — without the channel, a regressed
/// server that simply stops emitting frames would hang the whole test
/// binary on a blocking `read_exact`.
struct LspSession {
    child: std::process::Child,
    next_id: i64,
    rx: Receiver<Value>,
    stderr_buf: Arc<Mutex<String>>,
}

impl LspSession {
    fn start() -> Self {
        Self::start_with_env(&[])
    }

    fn start_with_env(env: &[(&str, &std::path::Path)]) -> Self {
        let mut child = wado_process(&project_root())
            .args(["lsp"])
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn wado lsp");

        let mut stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let (tx, rx) = mpsc::channel::<Value>();
        thread::spawn(move || {
            // EOF / parse errors silently terminate the reader; the test
            // thread sees `Disconnected` from `recv_timeout` and panics
            // with the captured stderr.
            while let Ok(msg) = read_framed(&mut stdout) {
                if tx.send(msg).is_err() {
                    return;
                }
            }
        });

        let stderr_buf: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        {
            let buf = Arc::clone(&stderr_buf);
            thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines() {
                    let Ok(line) = line else { return };
                    let mut g = buf.lock().unwrap();
                    g.push_str(&line);
                    g.push('\n');
                }
            });
        }

        Self {
            child,
            next_id: 1,
            rx,
            stderr_buf,
        }
    }

    fn send(&mut self, msg: &Value) {
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(&encode_message(msg)).unwrap();
        stdin.flush().unwrap();
    }

    /// Write a raw byte sequence to the server (for malformed-input tests).
    fn send_raw(&mut self, bytes: &[u8]) {
        let stdin = self.child.stdin.as_mut().unwrap();
        stdin.write_all(bytes).unwrap();
        stdin.flush().unwrap();
    }

    fn send_request(&mut self, method: &str, params: Value) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
        id
    }

    /// Send a request with a caller-provided id (e.g. a string id).
    fn send_request_with_id(&mut self, id: Value, method: &str, params: Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }));
    }

    /// Initialize boilerplate — sends `initialize` + reads response + sends
    /// `initialized`. Returns the `initialize` response for callers that want
    /// to inspect the advertised capabilities.
    fn initialize(&mut self) -> Value {
        self.initialize_with(json!({}))
    }

    /// [`Self::initialize`] for a client stating `capabilities`.
    fn initialize_with(&mut self, capabilities: Value) -> Value {
        self.send_request("initialize", json!({ "capabilities": capabilities }));
        let resp = self.read_message();
        self.send_notification("initialized", json!({}));
        resp
    }

    /// Open the `file:` document `uri` as it reads on disk.
    fn open_from_disk(&mut self, uri: &str) -> Value {
        let path = uri.strip_prefix("file://").expect("a file: URI");
        self.open_doc(uri, &std::fs::read_to_string(path).unwrap())
    }

    /// Open a document and read+return the initial `publishDiagnostics`
    /// notification that the server emits in response.
    fn open_doc(&mut self, uri: &str, text: &str) -> Value {
        self.open_as(uri, "wado", text);
        self.read_message()
    }

    /// Opens `uri` as a document of `language`, reading nothing back.
    fn open_as(&mut self, uri: &str, language: &str, text: &str) {
        self.send_notification(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": uri,
                    "languageId": language,
                    "version": 1,
                    "text": text,
                }
            }),
        );
    }

    fn send_notification(&mut self, method: &str, params: Value) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }));
    }

    /// Read one message from the server with a timeout. Panics with the
    /// captured stderr if the server fails to respond — this turns a
    /// hung-server regression from a multi-minute cargo timeout into a
    /// fast, diagnosable test failure.
    fn read_message(&mut self) -> Value {
        self.read_message_within(READ_TIMEOUT)
    }

    fn read_message_within(&mut self, timeout: Duration) -> Value {
        match self.rx.recv_timeout(timeout) {
            Ok(v) => v,
            Err(RecvTimeoutError::Timeout) => {
                let stderr = self.stderr_buf.lock().unwrap().clone();
                panic!(
                    "wado lsp did not emit a framed response within {timeout:?}.\nstderr:\n{stderr}"
                );
            }
            Err(RecvTimeoutError::Disconnected) => {
                // Reader thread exited (server closed stdout, or framing
                // error). Surface stderr so the failure is diagnosable.
                let stderr = self.stderr_buf.lock().unwrap().clone();
                panic!("wado lsp closed stdout before emitting a response.\nstderr:\n{stderr}");
            }
        }
    }

    /// Send `exit` (with no preceding `shutdown`), close stdin, and wait.
    /// Returns the process exit code. For the happy-path `shutdown` →
    /// `exit` flow, use [`shutdown_and_exit`] instead.
    fn exit_now(mut self) -> i32 {
        self.send_notification("exit", Value::Null);
        drop(self.child.stdin.take());
        self.child.wait().unwrap().code().unwrap_or(-1)
    }

    fn shutdown_and_exit(mut self) -> i32 {
        // shutdown request
        let id = self.send_request("shutdown", Value::Null);
        let resp = self.read_message();
        assert_eq!(resp["id"], id);
        assert_eq!(resp["result"], Value::Null);

        // exit notification
        self.send_notification("exit", Value::Null);

        // Close stdin so the process can exit
        drop(self.child.stdin.take());

        self.child.wait().unwrap().code().unwrap_or(-1)
    }
}

impl Drop for LspSession {
    fn drop(&mut self) {
        // `std::process::Child::drop` is a documented no-op, so a test that
        // panics — e.g. inside `read_message_within` on timeout — would leak
        // the `wado lsp` subprocess and risk flaking the rest of the suite.
        // Best-effort kill+wait covers that path. On the happy
        // `shutdown_and_exit` / `exit_now` paths the child has already
        // exited; both calls return ESRCH/ECHILD, which we ignore.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ===========================================================================
// LSP tests
// ===========================================================================

#[test]
fn lsp_initialize_returns_capabilities() {
    let mut session = LspSession::start();

    let id = session.send_request("initialize", json!({ "capabilities": {} }));

    let resp = session.read_message();
    assert_eq!(resp["id"], id);

    let caps = &resp["result"]["capabilities"];
    assert_eq!(caps["textDocumentSync"]["openClose"], true);
    assert_eq!(caps["textDocumentSync"]["change"], 1); // Full sync

    let schemes = caps["workspace"]["textDocumentContent"]["schemes"]
        .as_array()
        .expect("workspace.textDocumentContent.schemes should be advertised");
    let schemes: Vec<&str> = schemes.iter().filter_map(Value::as_str).collect();
    assert!(schemes.contains(&"core"));
    assert!(schemes.contains(&"wasi"));

    assert_eq!(
        caps["inlayHintProvider"], true,
        "server should advertise inlayHintProvider",
    );

    let info = &resp["result"]["serverInfo"];
    assert_eq!(info["name"], "wado-lsp");

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_workspace_text_document_content_returns_bundled_stdlib() {
    let mut session = LspSession::start();
    session.initialize();

    let id = session.send_request(
        "workspace/textDocumentContent",
        json!({ "uri": "core:cli" }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let text = resp["result"]["text"]
        .as_str()
        .expect("text field should be present");
    assert!(text.contains("println"));

    let id = session.send_request(
        "workspace/textDocumentContent",
        json!({ "uri": "wasi:filesystem/types.wado" }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let text = resp["result"]["text"].as_str().unwrap();
    assert!(text.contains("Descriptor"));

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_workspace_text_document_content_rejects_unknown_uri() {
    let mut session = LspSession::start();
    session.initialize();

    let id = session.send_request(
        "workspace/textDocumentContent",
        json!({ "uri": "core:does_not_exist" }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    // The request was syntactically valid but the URI doesn't resolve to any
    // bundled module → RequestFailed (-32803) per LSP 3.18, not InvalidParams.
    assert_eq!(resp["error"]["code"].as_i64(), Some(-32803));

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_diagnostics_on_did_open_valid() {
    let mut session = LspSession::start();

    session.initialize();

    // Open a valid document
    let notif = session.open_doc(
        "file:///tmp/lsp_test_valid.wado",
        "use { println, Stdout } from \"core:cli\";\n\nexport fn run() with Stdout {\n    println(\"hello\");\n}\n",
    );
    assert_eq!(notif["method"], "textDocument/publishDiagnostics");
    assert_eq!(notif["params"]["uri"], "file:///tmp/lsp_test_valid.wado");

    let diags = notif["params"]["diagnostics"].as_array().unwrap();
    assert!(
        diags.is_empty(),
        "valid file should produce no diagnostics, got: {diags:?}"
    );

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_diagnostics_on_did_open_invalid() {
    let mut session = LspSession::start();

    session.initialize();

    // Open a document with a type error
    let notif = session.open_doc(
        "file:///tmp/lsp_test_invalid.wado",
        "export fn run() {\n    let x: i32 = \"oops\";\n}\n",
    );
    assert_eq!(notif["method"], "textDocument/publishDiagnostics");

    let diags = notif["params"]["diagnostics"].as_array().unwrap();
    assert!(!diags.is_empty(), "invalid file should produce diagnostics");

    let first = &diags[0];
    assert_eq!(first["severity"], 1); // Error
    assert_eq!(first["source"], "wado");
    assert!(
        first["message"].as_str().unwrap().contains("type mismatch"),
        "expected type mismatch, got: {}",
        first["message"]
    );

    // Range should be 0-based
    let start = &first["range"]["start"];
    assert_eq!(start["line"], 1); // line 2, 0-based = 1

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_diagnostics_update_on_did_change() {
    let mut session = LspSession::start();

    session.initialize();

    // Open with errors
    let notif1 = session.open_doc(
        "file:///tmp/lsp_test_change.wado",
        "export fn run() {\n    let x: i32 = \"oops\";\n}\n",
    );
    let diags1 = notif1["params"]["diagnostics"].as_array().unwrap();
    assert!(!diags1.is_empty(), "should have errors initially");

    // Fix the error via didChange
    session.send_notification(
        "textDocument/didChange",
        json!({
            "textDocument": {
                "uri": "file:///tmp/lsp_test_change.wado",
                "version": 2,
            },
            "contentChanges": [{
                "text": "use { println, Stdout } from \"core:cli\";\n\nexport fn run() with Stdout {\n    println(\"fixed\");\n}\n"
            }]
        }),
    );

    let notif2 = session.read_message();
    let diags2 = notif2["params"]["diagnostics"].as_array().unwrap();
    assert!(
        diags2.is_empty(),
        "errors should be cleared after fix, got: {diags2:?}"
    );

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_did_close_clears_diagnostics() {
    let mut session = LspSession::start();

    session.initialize();

    // Open with errors — drop the initial `publishDiagnostics`.
    session.open_doc("file:///tmp/lsp_test_close.wado", "invalid syntax here ???");

    // Close the document
    session.send_notification(
        "textDocument/didClose",
        json!({
            "textDocument": {
                "uri": "file:///tmp/lsp_test_close.wado",
            }
        }),
    );

    let notif2 = session.read_message();
    assert_eq!(notif2["method"], "textDocument/publishDiagnostics");
    let diags = notif2["params"]["diagnostics"].as_array().unwrap();
    assert!(diags.is_empty(), "diagnostics should be cleared on close");

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_definition_same_file() {
    let mut session = LspSession::start();

    session.initialize();

    let source =
        "fn helper() -> i32 {\n    return 42;\n}\n\nexport fn run() {\n    let _ = helper();\n}\n";
    session.open_doc("file:///tmp/lsp_def_same.wado", source);

    let id = session.send_request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_def_same.wado" },
            "position": { "line": 5, "character": 13 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);

    let result = &resp["result"];
    assert!(
        !result.is_null(),
        "definition should be found, got: {result}"
    );
    assert_eq!(result["uri"], "file:///tmp/lsp_def_same.wado");
    assert_eq!(result["range"]["start"]["line"], 0);
    assert_eq!(result["range"]["start"]["character"], 3);

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_definition_cross_file() {
    let tmpdir = tempfile::tempdir().unwrap();
    let helper_path = tmpdir.path().join("helper.wado");
    let main_path = tmpdir.path().join("main.wado");
    std::fs::write(
        &helper_path,
        "pub fn helper() -> i32 {\n    return 42;\n}\n",
    )
    .unwrap();
    std::fs::write(
        &main_path,
        "use { helper } from \"./helper.wado\";\n\nexport fn run() {\n    let _ = helper();\n}\n",
    )
    .unwrap();

    let helper_uri = format!("file://{}", helper_path.display());
    let main_uri = format!("file://{}", main_path.display());

    let mut session = LspSession::start();
    session.initialize();

    let source = std::fs::read_to_string(&main_path).unwrap();
    session.open_doc(&main_uri, &source);

    let id = session.send_request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": main_uri },
            "position": { "line": 3, "character": 13 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);

    let result = &resp["result"];
    assert!(
        !result.is_null(),
        "cross-file definition should be found, got: {result}"
    );
    assert_eq!(result["uri"], helper_uri);
    assert_eq!(result["range"]["start"]["line"], 0);

    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A pinned dependency missing from the cache is pulled in the background, and
/// a pull that fails says so rather than vanishing.
#[test]
fn lsp_warns_when_a_prefetch_fails() {
    let tmpdir = tempfile::tempdir().unwrap();
    let project = tmpdir.path().join("app");
    std::fs::create_dir_all(&project).unwrap();
    // Port 9 (discard) refuses the connection, so the pull fails at once.
    std::fs::write(
        project.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n[registries]\ndefault = \"oci://127.0.0.1:9\"\n\n[dependencies]\n\"acme:demo\" = { version = \"^0.1\" }\n",
    )
    .unwrap();
    std::fs::write(
        project.join("wado.lock"),
        "[[package]]\nid = \"registry+oci://127.0.0.1:9/acme:demo\"\nversion = \"0.1.0\"\nintegrity = \"sha256:00\"\ndeps = []\n",
    )
    .unwrap();
    let main_path = project.join("main.wado");
    let source = "export fn run() {}\n";
    std::fs::write(&main_path, source).unwrap();

    let mut session = LspSession::start_with_env(&[
        ("WADO_ROOT", &tmpdir.path().join("cache")),
        ("DOCKER_CONFIG", &tmpdir.path().join("docker")),
    ]);
    session.initialize();
    session.open_doc(&format!("file://{}", main_path.display()), source);

    let deadline = std::time::Instant::now() + READ_TIMEOUT;
    let warned = loop {
        let stderr = session.stderr_buf.lock().unwrap().clone();
        if stderr.contains("warning: prefetching acme:demo@0.1.0") {
            break true;
        }
        if std::time::Instant::now() > deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(50));
    };
    let stderr = session.stderr_buf.lock().unwrap().clone();
    assert!(warned, "no prefetch warning; stderr:\n{stderr}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_hover_function_signature() {
    let mut session = LspSession::start();

    session.initialize();

    let source = "fn add(a: i32, b: i32) -> i32 {\n    return a + b;\n}\n\nexport fn run() {\n    let _ = add(1, 2);\n}\n";
    session.open_doc("file:///tmp/lsp_hover.wado", source);

    let id = session.send_request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_hover.wado" },
            "position": { "line": 5, "character": 13 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);

    let result = &resp["result"];
    assert!(!result.is_null(), "hover should be found, got: {result}");
    let contents = result["contents"]["value"].as_str().unwrap();
    assert!(
        contents.contains("fn add(a: i32, b: i32) -> i32"),
        "hover should show signature, got: {contents}"
    );

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_references_includes_call_sites() {
    let mut session = LspSession::start();

    session.initialize();

    let source = "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n    let _ = helper();\n}\n";
    session.open_doc("file:///tmp/lsp_refs.wado", source);

    let id = session.send_request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_refs.wado" },
            "position": { "line": 0, "character": 4 },
            "context": { "includeDeclaration": true }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);

    let arr = resp["result"].as_array().unwrap();
    assert_eq!(arr.len(), 3, "decl + 2 calls, got: {arr:?}");
    for r in arr {
        assert_eq!(r["uri"], "file:///tmp/lsp_refs.wado");
    }
    // Declaration at line 0, character 3..9 (helper)
    assert_eq!(arr[0]["range"]["start"]["line"], 0);
    assert_eq!(arr[0]["range"]["start"]["character"], 3);
    // Call sites at lines 5 and 6
    assert_eq!(arr[1]["range"]["start"]["line"], 5);
    assert_eq!(arr[2]["range"]["start"]["line"], 6);

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_document_highlight_classifies_read_write() {
    let mut session = LspSession::start();

    session.initialize();

    let source = "fn f() -> i32 {\n    let mut x = 0;\n    x = 1;\n    return x;\n}\n";
    session.open_doc("file:///tmp/lsp_highlight.wado", source);

    let id = session.send_request(
        "textDocument/documentHighlight",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_highlight.wado" },
            "position": { "line": 1, "character": 12 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);

    let arr = resp["result"].as_array().unwrap();
    assert_eq!(arr.len(), 3, "decl + write + read, got: {arr:?}");
    // Declaration: write
    assert_eq!(arr[0]["kind"], 3);
    // x = 1: write
    assert_eq!(arr[1]["range"]["start"]["line"], 2);
    assert_eq!(arr[1]["kind"], 3);
    // return x: read
    assert_eq!(arr[2]["range"]["start"]["line"], 3);
    assert_eq!(arr[2]["kind"], 2);

    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A package of three files, `main.wado` among them, for the rename tests.
/// `helper` is declared in one file and called from the other two.
fn rename_package() -> (tempfile::TempDir, String) {
    let tmpdir = tempfile::tempdir().unwrap();
    let dir = tmpdir.path();
    std::fs::write(
        dir.join("helper.wado"),
        "pub fn helper() -> i32 {\n    return 42;\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("other.wado"),
        "use { helper } from \"./helper.wado\";\n\npub fn twice() -> i32 {\n    return helper() + helper();\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.wado"),
        "use { helper } from \"./helper.wado\";\n\nexport fn run() {\n    let _ = helper();\n}\n",
    )
    .unwrap();
    let root = format!("file://{}", dir.display());
    (tmpdir, root)
}

/// The text edits a `WorkspaceEdit.changes` holds for `uri`, as
/// `(line, start, end, new text)`.
fn edits_in(changes: &Value, uri: &str) -> Vec<(u64, u64, u64, String)> {
    changes[uri]
        .as_array()
        .unwrap_or_else(|| panic!("no edits for {uri} in {changes}"))
        .iter()
        .map(|e| {
            let range = &e["range"];
            assert_eq!(range["start"]["line"], range["end"]["line"]);
            (
                range["start"]["line"].as_u64().unwrap(),
                range["start"]["character"].as_u64().unwrap(),
                range["end"]["character"].as_u64().unwrap(),
                e["newText"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// Each document a `WorkspaceEdit.documentChanges` edits: its version, and its
/// edits keyed by `""` for [`edits_in`].
fn versioned_changes(edit: &Value) -> BTreeMap<String, (Value, Value)> {
    edit["documentChanges"]
        .as_array()
        .unwrap_or_else(|| panic!("no documentChanges in {edit}"))
        .iter()
        .map(|change| {
            let document = &change["textDocument"];
            (
                document["uri"].as_str().unwrap().to_string(),
                (document["version"].clone(), json!({ "": change["edits"] })),
            )
        })
        .collect()
}

/// A client that does not sync Markdown gets no edit of it, since the server
/// cannot know what its buffer holds; the rename warns of each file instead.
#[test]
fn lsp_rename_withholds_markdown_a_client_does_not_sync() {
    let (tmpdir, root) = rename_package();
    std::fs::write(
        tmpdir.path().join("README.md"),
        "<!-- {\"source\": \"./other.wado\"} -->\n\n```wado\nreturn helper() + helper();\n```\n",
    )
    .unwrap();
    let helper_uri = format!("{root}/helper.wado");
    let mut session = LspSession::start();
    session.initialize();
    session.open_from_disk(&helper_uri);

    let id = request_rename(&mut session, &helper_uri, (0, 9), "assist");
    let warning = session.read_message();
    assert_eq!(warning["method"], "window/showMessage", "got: {warning}");
    let message = warning["params"]["message"].as_str().unwrap();
    assert!(
        message.contains("README.md: this editor does not share its Markdown"),
        "got: {message}"
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    let changes = resp["result"]["changes"].as_object().unwrap();
    assert!(
        !changes.contains_key(&format!("{root}/README.md")),
        "got: {resp}"
    );
    assert_eq!(changes.len(), 3, "got: {resp}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A rename whose edits reach a file resolving outside the package, through a
/// symlink, is refused whole.
#[cfg(unix)]
#[test]
fn lsp_rename_refuses_a_file_resolving_outside_the_package() {
    let (tmpdir, root) = rename_package();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(
        outside.path().join("notes.md"),
        "<!-- {\"source\": \"./other.wado\"} -->\n\n```wado\nreturn helper() + helper();\n```\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("notes.md"),
        tmpdir.path().join("README.md"),
    )
    .unwrap();
    let helper_uri = format!("{root}/helper.wado");
    let mut session = LspSession::start();
    session.initialize_with(json!({
        "textDocument": { "synchronization": { "dynamicRegistration": true } }
    }));
    let register = session.read_message();
    session.send(&json!({ "jsonrpc": "2.0", "id": register["id"], "result": null }));
    session.open_from_disk(&helper_uri);

    let id = request_rename(&mut session, &helper_uri, (0, 9), "assist");
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    let message = resp["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("README.md") && message.contains("outside the package"),
        "got: {resp}"
    );
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// Ask to rename what is at the 0-based `(line, character)` of `uri`; the
/// request's id.
fn request_rename(
    session: &mut LspSession,
    uri: &str,
    (line, character): (u32, u32),
    new_name: &str,
) -> i64 {
    session.send_request(
        "textDocument/rename",
        json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character },
            "newName": new_name,
        }),
    )
}

/// A rename edits every file of the package, the files no editor has open
/// included, and edits an open file as its unsaved buffer reads.
#[test]
fn lsp_rename_edits_the_whole_package() {
    let (_tmpdir, root) = rename_package();
    let main_uri = format!("{root}/main.wado");
    let mut session = LspSession::start();
    session.initialize();
    // Unsaved: a second call the file on disk does not have.
    session.open_doc(
        &main_uri,
        "use { helper } from \"./helper.wado\";\n\nexport fn run() {\n    let _ = helper();\n    let _ = helper();\n}\n",
    );

    let id = request_rename(&mut session, &main_uri, (3, 14), "assist");
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    let changes = &resp["result"]["changes"];
    let assist = || "assist".to_string();
    assert_eq!(
        edits_in(changes, &main_uri),
        [
            (0, 6, 12, assist()),
            (3, 12, 18, assist()),
            (4, 12, 18, assist())
        ]
    );
    assert_eq!(
        edits_in(changes, &format!("{root}/helper.wado")),
        [(0, 7, 13, assist())]
    );
    assert_eq!(
        edits_in(changes, &format!("{root}/other.wado")),
        [
            (0, 6, 12, assist()),
            (3, 11, 17, assist()),
            (3, 22, 28, assist())
        ]
    );
    assert_eq!(changes.as_object().unwrap().len(), 3, "got: {changes}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A rename edits the `wado` blocks of the package's Markdown that quote an
/// edited file, an open document as its buffer reads.
#[test]
fn lsp_rename_edits_the_markdown_that_quotes_a_file() {
    let (tmpdir, root) = rename_package();
    let block =
        "<!-- {\"source\": \"./other.wado\"} -->\n\n```wado\nreturn helper() + helper();\n```\n";
    std::fs::write(tmpdir.path().join("README.md"), block).unwrap();
    let readme_uri = format!("{root}/README.md");
    let helper_uri = format!("{root}/helper.wado");
    let mut session = LspSession::start();
    session.initialize_with(json!({
        "textDocument": { "synchronization": { "dynamicRegistration": true } },
        "workspace": { "workspaceEdit": { "documentChanges": true } },
    }));
    // The server asks for Markdown to be synced, and offers it nothing else.
    let register = session.read_message();
    assert_eq!(
        register["method"], "client/registerCapability",
        "got: {register}"
    );
    let markdown = json!([{ "language": "markdown" }]);
    let registrations = register["params"]["registrations"].as_array().unwrap();
    let methods: Vec<&str> = registrations
        .iter()
        .map(|r| r["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods,
        [
            "textDocument/didOpen",
            "textDocument/didChange",
            "textDocument/didClose"
        ]
    );
    assert!(
        registrations
            .iter()
            .all(|r| r["registerOptions"]["documentSelector"] == markdown),
        "got: {register}"
    );
    session.send(&json!({ "jsonrpc": "2.0", "id": register["id"], "result": null }));
    // Unsaved: a heading the file on disk does not have.
    let edited = format!("# Docs\n\n{block}");
    session.open_as(&readme_uri, "markdown", &edited);
    session.send_notification(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": readme_uri, "version": 2 },
            "contentChanges": [{ "text": edited }],
        }),
    );
    session.open_from_disk(&helper_uri);

    let id = request_rename(&mut session, &helper_uri, (0, 9), "assist");
    // Markdown is held as text and never analyzed, so the response is the
    // first message: no diagnostics were published for the README.
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    // Each edit names the version it was computed against: an open document's
    // as the client last sent it, and none for a file read from disk.
    let changes = versioned_changes(&resp["result"]);
    let assist = || "assist".to_string();
    assert_eq!(changes[&readme_uri].0, json!(2));
    assert_eq!(changes[&helper_uri].0, json!(1));
    assert_eq!(changes[&format!("{root}/main.wado")].0, Value::Null);
    assert_eq!(
        edits_in(&changes[&readme_uri].1, ""),
        [(5, 7, 13, assist()), (5, 18, 24, assist())]
    );
    assert_eq!(changes.len(), 4, "got: {resp}");

    // A query on the README answers nothing.
    let id = session.send_request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": readme_uri },
            "position": { "line": 5, "character": 8 },
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    assert_eq!(resp["result"], Value::Null, "got: {resp}");
    let id = session.send_request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": readme_uri } }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    assert_eq!(resp["result"]["data"], json!([]), "got: {resp}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A document is held as text only where the client names it Markdown, which
/// the server asked it to sync; under any other language it is Wado.
#[test]
fn lsp_document_of_another_language_id_is_analyzed() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_as(
        "file:///tmp/lsp_language_id.wado",
        "Wado",
        "fn f() { 1 + }\n",
    );
    let diagnostics = session.read_message();
    assert_eq!(
        diagnostics["method"], "textDocument/publishDiagnostics",
        "got: {diagnostics}"
    );
    assert!(
        !diagnostics["params"]["diagnostics"]
            .as_array()
            .unwrap()
            .is_empty(),
        "got: {diagnostics}"
    );
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A rename the engine refuses answers with an error that says why.
#[test]
fn lsp_rename_refusal_is_an_error() {
    let (_tmpdir, root) = rename_package();
    let main_uri = format!("{root}/main.wado");
    let mut session = LspSession::start();
    session.initialize();
    session.open_from_disk(&main_uri);

    let id = request_rename(&mut session, &main_uri, (3, 14), "1x");
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    assert_eq!(resp["error"]["code"], -32803, "got: {resp}");
    assert_eq!(resp["error"]["message"], "`1x` is not an identifier");
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// `prepareRename` names the range a rename at the position replaces, and
/// answers `null` where nothing is renamable.
#[test]
fn lsp_prepare_rename_names_the_range() {
    let (_tmpdir, root) = rename_package();
    let main_uri = format!("{root}/main.wado");
    let mut session = LspSession::start();
    let init = session
        .initialize_with(json!({ "textDocument": { "rename": { "prepareSupport": true } } }));
    assert_eq!(
        init["result"]["capabilities"]["renameProvider"],
        json!({ "prepareProvider": true })
    );
    session.open_from_disk(&main_uri);

    let prepare = |session: &mut LspSession, line: u32, character: u32| {
        let id = session.send_request(
            "textDocument/prepareRename",
            json!({
                "textDocument": { "uri": main_uri },
                "position": { "line": line, "character": character },
            }),
        );
        let resp = session.read_message();
        assert_eq!(resp["id"], id, "got: {resp}");
        resp["result"].clone()
    };
    assert_eq!(
        prepare(&mut session, 3, 14),
        json!({
            "range": {
                "start": { "line": 3, "character": 12 },
                "end": { "line": 3, "character": 18 },
            },
            "placeholder": "helper",
        })
    );
    // The `fn` keyword.
    assert_eq!(prepare(&mut session, 2, 8), Value::Null);
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A package whose `Point` a format serializes, renaming `x` changes its
/// wire name.
fn wire_name_package() -> (tempfile::TempDir, String) {
    let tmpdir = tempfile::tempdir().unwrap();
    std::fs::write(
        tmpdir.path().join("main.wado"),
        "use { to_string } from \"core:json\";\n\nstruct Point { x: i32 }\n\nexport fn run() {\n    let _ = to_string(&Point { x: 1 });\n}\n",
    )
    .unwrap();
    let uri = format!("file://{}/main.wado", tmpdir.path().display());
    (tmpdir, uri)
}

/// A client that confirms annotated edits is asked to confirm a rename that
/// changes a name outside the source.
#[test]
fn lsp_rename_asks_to_confirm_a_name_outside_the_source() {
    let (_tmpdir, uri) = wire_name_package();
    let mut session = LspSession::start();
    session.initialize_with(json!({
        "workspace": { "workspaceEdit": {
            "documentChanges": true,
            "changeAnnotationSupport": {},
        } },
        "textDocument": { "rename": { "honorsChangeAnnotations": true } },
    }));
    session.open_from_disk(&uri);

    let id = request_rename(&mut session, &uri, (2, 15), "xx");
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    let result = &resp["result"];
    let document = &result["documentChanges"][0];
    assert_eq!(document["textDocument"]["uri"], uri);
    let edits = document["edits"].as_array().unwrap();
    assert_eq!(edits.len(), 2, "got: {result}");
    let annotation = edits[0]["annotationId"].as_str().unwrap();
    assert!(edits.iter().all(|e| e["annotationId"] == annotation));
    let note = &result["changeAnnotations"][annotation];
    assert_eq!(note["needsConfirmation"], true, "got: {result}");
    let description = note["description"].as_str().unwrap();
    assert!(
        description.contains("`Point::x` serializes as `xx`, not `x`"),
        "got: {description}"
    );
    assert_eq!(session.shutdown_and_exit(), 0);
}

/// A client that does not honor annotations on a rename is warned in a message
/// instead.
#[test]
fn lsp_rename_warns_of_a_name_outside_the_source() {
    let (_tmpdir, uri) = wire_name_package();
    let mut session = LspSession::start();
    // Annotated edits, but not honored on a rename.
    session.initialize_with(json!({ "workspace": { "workspaceEdit": {
        "documentChanges": true,
        "changeAnnotationSupport": {},
    } } }));
    session.open_from_disk(&uri);

    let id = request_rename(&mut session, &uri, (2, 15), "xx");
    let warning = session.read_message();
    assert_eq!(warning["method"], "window/showMessage", "got: {warning}");
    assert_eq!(warning["params"]["type"], 2);
    let message = warning["params"]["message"].as_str().unwrap();
    assert!(
        message.contains("`Point::x` serializes as `xx`, not `x`"),
        "got: {message}"
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id, "got: {resp}");
    let changes = versioned_changes(&resp["result"]);
    assert_eq!(changes[&uri].0, json!(1));
    assert_eq!(edits_in(&changes[&uri].1, "").len(), 2);
    assert_eq!(resp["result"]["changeAnnotations"], Value::Null);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_unknown_method_returns_error() {
    let mut session = LspSession::start();
    session.initialize();

    let id = session.send_request(
        "textDocument/unknownMethod",
        json!({
            "textDocument": { "uri": "file:///tmp/test.wado" },
            "position": { "line": 0, "character": 0 }
        }),
    );

    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32601); // MethodNotFound

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_invalid_params_returns_error() {
    let mut session = LspSession::start();
    session.initialize();

    // Send a well-formed request with malformed params (missing required fields).
    let id = session.send_request("textDocument/hover", json!({ "bogus": true }));

    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32602); // InvalidParams

    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_exit_without_shutdown_returns_nonzero() {
    // Per LSP 3.18 §exit: an `exit` notification without a preceding
    // `shutdown` request must terminate the server with a non-zero code.
    let mut session = LspSession::start();
    session.send_request("initialize", json!({ "capabilities": {} }));
    let _init = session.read_message();
    assert_eq!(
        session.exit_now(),
        1,
        "exit without shutdown should return 1"
    );
}

// ===========================================================================
// LSP spec conformance tests — base protocol
//
// These tests pin down behaviour described by LSP 3.18 (see wado-lsp/lsp.md):
// JSON-RPC 2.0 framing, id echoing, `$/`-prefixed requests, the default
// pattern for notifications vs. requests, and lifecycle messages.
// ===========================================================================

#[test]
fn lsp_response_includes_jsonrpc_version_field() {
    let mut session = LspSession::start();
    let id = session.send_request("initialize", json!({ "capabilities": {} }));
    let resp = session.read_message();
    assert_eq!(resp["jsonrpc"], "2.0", "response must carry jsonrpc: 2.0");
    assert_eq!(resp["id"], id);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_request_with_string_id_is_echoed() {
    let mut session = LspSession::start();
    session.send_request_with_id(
        json!("init-string-id"),
        "initialize",
        json!({ "capabilities": {} }),
    );
    let resp = session.read_message();
    assert_eq!(resp["jsonrpc"], "2.0");
    assert_eq!(resp["id"], "init-string-id");
    assert!(resp["result"].is_object(), "got: {resp}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_initialize_advertises_all_providers() {
    let mut session = LspSession::start();
    let resp = session.initialize();
    let caps = &resp["result"]["capabilities"];
    assert_eq!(caps["textDocumentSync"]["openClose"], true);
    assert_eq!(caps["textDocumentSync"]["change"], 1);
    assert_eq!(caps["definitionProvider"], true);
    assert_eq!(caps["hoverProvider"], true);
    assert_eq!(caps["referencesProvider"], true);
    assert_eq!(caps["documentHighlightProvider"], true);
    assert_eq!(caps["renameProvider"], true);
    let st = &caps["semanticTokensProvider"];
    assert_eq!(st["full"], true);
    let types = st["legend"]["tokenTypes"].as_array().unwrap();
    assert!(
        types.contains(&json!("keyword")) && types.contains(&json!("function")),
        "token types missing core entries: {types:?}"
    );
    let mods = st["legend"]["tokenModifiers"].as_array().unwrap();
    assert!(mods.contains(&json!("declaration")), "got: {mods:?}");
    assert_eq!(caps["inlayHintProvider"], true);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_inlay_hint_returns_type_and_parameter_hints() {
    // End-to-end wire test: open a document, request inlay hints, and
    // verify the JSON-RPC response carries the expected `Type` (let-binding)
    // and `Parameter` (call-site) hints.
    let mut session = LspSession::start();
    session.initialize();
    let uri = "file:///inlay_test.wado";
    let text = concat!(
        "fn add(a: i32, b: i32) -> i32 { return a + b; }\n",
        "fn run() -> i32 {\n",
        "    let total = add(1, 2);\n",
        "    return total;\n",
        "}\n",
    );
    session.send_notification(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": uri,
                "languageId": "wado",
                "version": 1,
                "text": text,
            }
        }),
    );
    // Drain the diagnostics notification that `didOpen` triggers.
    let _ = session.read_message();
    let id = session.send_request(
        "textDocument/inlayHint",
        json!({
            "textDocument": { "uri": uri },
            "range": {
                "start": { "line": 0, "character": 0 },
                "end": { "line": 999, "character": 0 },
            },
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let hints = resp["result"]
        .as_array()
        .expect("result must be an InlayHint[]");
    let labels: Vec<&str> = hints.iter().filter_map(|h| h["label"].as_str()).collect();
    assert!(
        labels.contains(&": i32"),
        "expected `: i32` type hint for `let total = ...`; got {labels:?}",
    );
    assert!(
        labels.contains(&"a: ") && labels.contains(&"b: "),
        "expected `a: `/`b: ` parameter hints; got {labels:?}",
    );
    // Each hint kind is the wire integer (Type=1, Parameter=2).
    for hint in hints {
        let kind = hint["kind"].as_u64().expect("kind must be a uint");
        assert!(kind == 1 || kind == 2, "unexpected kind: {hint}");
    }
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_initialized_notification_is_accepted() {
    // `initialized` is a notification — it must not yield a response and must
    // not crash the server. We verify by issuing a known request afterwards
    // and confirming the server still responds.
    let mut session = LspSession::start();
    session.send_request("initialize", json!({ "capabilities": {} }));
    let _ = session.read_message();
    session.send_notification("initialized", json!({}));
    // Next request must still succeed.
    let id = session.send_request("shutdown", Value::Null);
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["result"], Value::Null);
    assert_eq!(session.exit_now(), 0);
}

#[test]
fn lsp_dollar_notification_is_silently_ignored() {
    // Per spec §$-notifications: "If a server or client receives notifications
    // starting with '$/' it is free to ignore the notification." We confirm
    // the server keeps running by issuing a normal request afterwards.
    let mut session = LspSession::start();
    session.initialize();
    session.send_notification("$/cancelRequest", json!({ "id": 99 }));
    session.send_notification("$/setTrace", json!({ "value": "off" }));
    let id = session.send_request("shutdown", Value::Null);
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["result"], Value::Null);
    assert_eq!(session.exit_now(), 0);
}

#[test]
fn lsp_dollar_request_returns_method_not_found() {
    // Per spec §$-notifications: "If a server or client receives a request
    // starting with '$/' it must error the request with error code
    // MethodNotFound (e.g. -32601)."
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request("$/unknownDollar", json!({}));
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32601);
    assert!(resp["error"]["message"].is_string());
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_unknown_notification_is_silently_ignored() {
    // Unknown notifications (no id) must not elicit any response. We confirm
    // by issuing a normal request afterwards and expecting exactly one reply.
    let mut session = LspSession::start();
    session.initialize();
    session.send_notification("workspace/didChangeSomethingBogus", json!({}));
    let id = session.send_request("shutdown", Value::Null);
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(session.exit_now(), 0);
}

#[test]
fn lsp_multiple_sequential_requests_all_get_responses() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_seq.wado",
        "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n}\n",
    );

    let id1 = session.send_request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_seq.wado" },
            "position": { "line": 4, "character": 13 }
        }),
    );
    let id2 = session.send_request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_seq.wado" },
            "position": { "line": 4, "character": 13 }
        }),
    );
    let id3 = session.send_request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_seq.wado" },
            "position": { "line": 0, "character": 4 },
            "context": { "includeDeclaration": false }
        }),
    );

    let r1 = session.read_message();
    let r2 = session.read_message();
    let r3 = session.read_message();
    assert_eq!(r1["id"], id1);
    assert_eq!(r2["id"], id2);
    assert_eq!(r3["id"], id3);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_content_type_header_is_accepted() {
    // Per spec §header: `Content-Type` is optional and defaults to
    // application/vscode-jsonrpc; charset=utf-8. The server must accept
    // messages carrying an explicit Content-Type header.
    let mut session = LspSession::start();
    let body = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "initialize",
        "params": { "capabilities": {} }
    }))
    .unwrap();
    let raw = format!(
        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n\
         Content-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    session.send_raw(raw.as_bytes());
    let resp = session.read_message();
    assert_eq!(resp["id"], 7);
    assert!(resp["result"]["capabilities"].is_object());
    assert_eq!(session.shutdown_and_exit(), 0);
}

// ===========================================================================
// LSP spec conformance tests — lifecycle
// ===========================================================================

#[test]
fn lsp_shutdown_returns_null_result() {
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request("shutdown", Value::Null);
    let resp = session.read_message();
    assert_eq!(resp["jsonrpc"], "2.0");
    assert_eq!(resp["id"], id);
    // Spec §shutdown: the response result is `null`.
    assert_eq!(resp["result"], Value::Null);
    // Exit with shutdown flag set → exit code 0.
    assert_eq!(session.exit_now(), 0);
}

#[test]
fn lsp_exit_after_shutdown_returns_zero() {
    let mut session = LspSession::start();
    session.initialize();
    // `shutdown_and_exit` already asserts id echo and null result; we assert
    // the exit-code = 0 contract explicitly here.
    assert_eq!(session.shutdown_and_exit(), 0);
}

// ===========================================================================
// LSP spec conformance tests — text document synchronization
// ===========================================================================

#[test]
fn lsp_did_change_full_sync_last_change_wins() {
    // Server advertises Full sync (change: 1). Per spec, the content change
    // array contains the full document text and the last entry is the final
    // document state.
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_full_sync.wado",
        "export fn run() {\n    let x: i32 = \"oops\";\n}\n",
    );
    session.send_notification(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_full_sync.wado", "version": 2 },
            "contentChanges": [
                { "text": "still broken \"nope\"" },
                { "text": "use { println, Stdout } from \"core:cli\";\n\nexport fn run() with Stdout {\n    println(\"ok\");\n}\n" }
            ]
        }),
    );
    let notif = session.read_message();
    assert_eq!(notif["method"], "textDocument/publishDiagnostics");
    let diags = notif["params"]["diagnostics"].as_array().unwrap();
    assert!(
        diags.is_empty(),
        "last change should win and clear errors, got: {diags:?}"
    );
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_did_change_empty_content_changes_is_noop() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_empty_change.wado",
        "export fn run() {\n    let x: i32 = \"oops\";\n}\n",
    );
    session.send_notification(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_empty_change.wado", "version": 2 },
            "contentChanges": []
        }),
    );
    // With no content changes, the server should not re-publish diagnostics.
    // Confirm by issuing a request and expecting exactly that request's
    // response (not a stray publishDiagnostics notification).
    let id = session.send_request("shutdown", Value::Null);
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(session.exit_now(), 0);
}

#[test]
fn lsp_did_open_on_empty_text_produces_no_errors() {
    let mut session = LspSession::start();
    session.initialize();
    let notif = session.open_doc("file:///tmp/lsp_empty.wado", "");
    assert_eq!(notif["method"], "textDocument/publishDiagnostics");
    // An empty file has no top-level items — compiler may warn or stay silent,
    // but it must not crash the server.
    assert!(notif["params"]["diagnostics"].is_array());
    assert_eq!(session.shutdown_and_exit(), 0);
}

// ===========================================================================
// LSP spec conformance tests — language features (empty / null results)
// ===========================================================================

#[test]
fn lsp_definition_returns_null_for_whitespace_position() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_def_null.wado",
        "fn f() -> i32 {\n    return 1;\n}\n",
    );
    let id = session.send_request(
        "textDocument/definition",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_def_null.wado" },
            // Column 0 on the blank `return` line: no identifier at this spot.
            "position": { "line": 1, "character": 0 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    // Spec §definition allows `Location | Location[] | LocationLink[] | null`.
    assert!(
        resp["result"].is_null(),
        "definition on whitespace should be null, got: {}",
        resp["result"]
    );
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_hover_returns_null_for_whitespace_position() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_hover_null.wado",
        "fn f() -> i32 {\n    return 1;\n}\n",
    );
    let id = session.send_request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_hover_null.wado" },
            "position": { "line": 1, "character": 0 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert!(
        resp["result"].is_null(),
        "hover on whitespace should be null, got: {}",
        resp["result"]
    );
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_references_returns_empty_array_for_whitespace_position() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_refs_empty.wado",
        "fn f() -> i32 {\n    return 1;\n}\n",
    );
    let id = session.send_request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_refs_empty.wado" },
            "position": { "line": 1, "character": 0 },
            "context": { "includeDeclaration": true }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let arr = resp["result"].as_array().expect("references returns array");
    assert!(arr.is_empty(), "got: {arr:?}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_document_highlight_returns_empty_array_for_whitespace_position() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_hl_empty.wado",
        "fn f() -> i32 {\n    return 1;\n}\n",
    );
    let id = session.send_request(
        "textDocument/documentHighlight",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_hl_empty.wado" },
            "position": { "line": 1, "character": 0 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let arr = resp["result"]
        .as_array()
        .expect("documentHighlight returns array");
    assert!(arr.is_empty(), "got: {arr:?}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_references_without_context_defaults_to_exclude_declaration() {
    // `ReferenceContext` is optional in our RPC shape (`#[serde(default)]`),
    // which means an omitted `context` implies `includeDeclaration: false`.
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_refs_no_context.wado",
        "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n}\n",
    );
    let id = session.send_request(
        "textDocument/references",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_refs_no_context.wado" },
            "position": { "line": 0, "character": 4 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let arr = resp["result"].as_array().unwrap();
    // Only the single call-site (line 5 `    let _ = helper();`), no declaration.
    assert_eq!(arr.len(), 1, "got: {arr:?}");
    assert_eq!(arr[0]["range"]["start"]["line"], 5);
    assert_eq!(session.shutdown_and_exit(), 0);
}

// ===========================================================================
// LSP spec conformance tests — semantic tokens
// ===========================================================================

#[test]
fn lsp_semantic_tokens_full_returns_data_array() {
    let mut session = LspSession::start();
    session.initialize();
    session.open_doc(
        "file:///tmp/lsp_semtoks.wado",
        "fn run() -> i32 {\n    return 42;\n}\n",
    );
    let id = session.send_request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///tmp/lsp_semtoks.wado" } }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let data = resp["result"]["data"]
        .as_array()
        .expect("data must be array");
    // Delta-encoded tokens come in 5-tuples. Must be a non-empty multiple of 5.
    assert!(!data.is_empty(), "expected semantic tokens, got none");
    assert_eq!(
        data.len() % 5,
        0,
        "semantic tokens data length must be a multiple of 5: {}",
        data.len()
    );
    for v in data {
        assert!(v.is_number(), "data must contain only integers: {v}");
    }
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_semantic_tokens_unopened_document_returns_empty() {
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": { "uri": "file:///tmp/lsp_never_opened.wado" } }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    let data = resp["result"]["data"].as_array().unwrap();
    assert!(data.is_empty(), "got: {data:?}");
    assert_eq!(session.shutdown_and_exit(), 0);
}

// ===========================================================================
// LSP spec conformance tests — InvalidParams across all request methods
// ===========================================================================

#[test]
fn lsp_invalid_params_on_definition() {
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request("textDocument/definition", json!({ "nope": true }));
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_invalid_params_on_references() {
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request("textDocument/references", json!({ "nope": true }));
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_invalid_params_on_document_highlight() {
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request("textDocument/documentHighlight", json!({ "nope": true }));
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_invalid_params_on_semantic_tokens() {
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request(
        "textDocument/semanticTokens/full",
        json!({ "wrong": "shape" }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32602);
    assert_eq!(session.shutdown_and_exit(), 0);
}

// ===========================================================================
// LSP spec conformance tests — lifecycle enforcement
//
// Covers the "only `initialize` first" and "no work after `shutdown`" rules
// (LSP 3.18 §Server lifecycle) plus JSON-RPC 2.0 §5.1 parse-error recovery.
// ===========================================================================

#[test]
fn lsp_request_before_initialize_returns_server_not_initialized() {
    let mut session = LspSession::start();
    let id = session.send_request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///tmp/x.wado" },
            "position": { "line": 0, "character": 0 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32002);
    assert!(resp["error"]["message"].is_string());
    // Cannot `shutdown` gracefully here — that would also be rejected with
    // ServerNotInitialized. Send `exit` directly; per spec this is allowed
    // before `initialize` and must exit non-zero when no shutdown was seen.
    assert_eq!(session.exit_now(), 1);
}

#[test]
fn lsp_notification_before_initialize_is_silently_dropped() {
    // Notifications before `initialize` must be dropped (spec §initialize).
    // We confirm by initializing afterwards and seeing a normal response.
    let mut session = LspSession::start();
    session.send_notification(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": "file:///tmp/lsp_pre_init.wado",
                "languageId": "wado",
                "version": 1,
                "text": "fn f() {}\n"
            }
        }),
    );
    // No publishDiagnostics should have been emitted for that didOpen.
    let id = session.send_request("initialize", json!({ "capabilities": {} }));
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert!(resp["result"]["capabilities"].is_object());
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_duplicate_initialize_returns_invalid_request() {
    let mut session = LspSession::start();
    session.initialize();
    let id = session.send_request("initialize", json!({ "capabilities": {} }));
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32600);
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_request_after_shutdown_returns_invalid_request() {
    let mut session = LspSession::start();
    session.initialize();
    let id_shut = session.send_request("shutdown", Value::Null);
    let shut_resp = session.read_message();
    assert_eq!(shut_resp["id"], id_shut);
    assert_eq!(shut_resp["result"], Value::Null);

    let id_req = session.send_request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///tmp/x.wado" },
            "position": { "line": 0, "character": 0 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id_req);
    assert_eq!(resp["error"]["code"], -32600);

    session.send_notification("exit", Value::Null);
    drop(session.child.stdin.take());
    // Exit after shutdown → code 0.
    assert_eq!(session.child.wait().unwrap().code().unwrap(), 0);
}

#[test]
fn lsp_notification_after_shutdown_is_silently_dropped() {
    let mut session = LspSession::start();
    session.initialize();
    let id_shut = session.send_request("shutdown", Value::Null);
    let _ = session.read_message();
    // This didOpen must not be processed and must not produce a
    // publishDiagnostics notification.
    session.send_notification(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": "file:///tmp/lsp_post_shutdown.wado",
                "languageId": "wado",
                "version": 1,
                "text": "fn f() {}\n"
            }
        }),
    );
    // Follow with a request we expect to fail with InvalidRequest — its
    // response is the *next* message the client sees, proving the stray
    // didOpen did not emit anything.
    let id = session.send_request(
        "textDocument/hover",
        json!({
            "textDocument": { "uri": "file:///tmp/lsp_post_shutdown.wado" },
            "position": { "line": 0, "character": 0 }
        }),
    );
    let resp = session.read_message();
    assert_eq!(resp["id"], id);
    assert_eq!(resp["error"]["code"], -32600);
    let _ = id_shut;

    assert_eq!(session.exit_now(), 0);
}

#[test]
fn lsp_malformed_json_returns_parse_error_and_keeps_server_alive() {
    let mut session = LspSession::start();
    session.initialize();

    let bogus = b"not valid json at all";
    let header = format!("Content-Length: {}\r\n\r\n", bogus.len());
    session.send_raw(header.as_bytes());
    session.send_raw(bogus);

    let resp = session.read_message();
    assert_eq!(resp["jsonrpc"], "2.0");
    assert_eq!(resp["error"]["code"], -32700);
    // JSON-RPC 2.0: when the id cannot be determined, response id is null.
    assert!(resp["id"].is_null(), "got: {}", resp["id"]);

    // Server must still be alive — follow-up requests are processed.
    assert_eq!(session.shutdown_and_exit(), 0);
}

#[test]
fn lsp_missing_content_length_returns_parse_error() {
    let mut session = LspSession::start();
    session.initialize();

    // A terminated header block with no Content-Length: header.
    session.send_raw(b"NoLengthHeader: hello\r\n\r\n");

    let resp = session.read_message();
    assert_eq!(resp["error"]["code"], -32700);
    assert!(resp["id"].is_null());

    assert_eq!(session.shutdown_and_exit(), 0);
}

// ===========================================================================
// `wado query` tests
// ===========================================================================

#[test]
fn query_diagnostics_valid_file() {
    wado()
        .args(["query", "diagnostics", "example/hello.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No diagnostics."));
}

#[test]
fn query_diagnostics_invalid_file() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "export fn run() {\n    let x: i32 = \"oops\";\n}\n",
    )
    .unwrap();

    wado()
        .args(["query", "diagnostics", tmp.path().to_str().unwrap()])
        .assert()
        .failure()
        .stdout(predicate::str::contains("error"))
        .stdout(predicate::str::contains("type mismatch"));
}

#[test]
fn query_diagnostics_json_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "export fn run() {\n    let x: i32 = \"oops\";\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "diagnostics",
            "--json",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .failure()
        .get_output()
        .stdout
        .clone();

    let parsed: Vec<Value> =
        serde_json::from_slice(&output).expect("output should be valid JSON array");
    assert!(!parsed.is_empty(), "should have at least one diagnostic");

    let first = &parsed[0];
    assert_eq!(first["severity"], "error");
    assert!(first["message"].as_str().unwrap().contains("type mismatch"));
    assert!(first["range"]["start"]["line"].is_number());
    assert!(first["code"].is_string());
}

#[test]
fn query_diagnostics_json_valid_file() {
    let output = wado()
        .args(["query", "diagnostics", "--json", "example/hello.wado"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parsed: Vec<Value> = serde_json::from_slice(&output).unwrap();
    assert!(
        parsed.is_empty(),
        "valid file should produce empty JSON array"
    );
}

#[test]
fn query_missing_kind() {
    wado()
        .args(["query"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing query kind"));
}

#[test]
fn query_unknown_kind() {
    wado()
        .args(["query", "bogus"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown query kind"));
}

#[test]
fn query_missing_file() {
    wado()
        .args(["query", "diagnostics"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing input file"));
}

#[test]
fn query_help() {
    wado()
        .args(["query", "--help"])
        .assert()
        .success()
        .stderr(predicate::str::contains("diagnostics"))
        .stderr(predicate::str::contains("references"))
        .stderr(predicate::str::contains("document-highlight"))
        .stderr(predicate::str::contains("--json"))
        .stderr(predicate::str::contains("--line"))
        .stderr(predicate::str::contains("--column"))
        .stderr(predicate::str::contains("--include-declaration"));
}

#[test]
fn query_references_text_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n    let _ = helper();\n}\n",
    )
    .unwrap();

    let path_str = tmp.path().to_str().unwrap();
    let output = wado()
        .args([
            "query",
            "references",
            "--line",
            "1",
            "--column",
            "4",
            path_str,
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "expected 2 call sites, got: {text}");
    assert!(lines[0].ends_with(":6:13"), "got: {}", lines[0]);
    assert!(lines[1].ends_with(":7:13"), "got: {}", lines[1]);
}

#[test]
fn query_references_include_declaration() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "references",
            "--include-declaration",
            "--line",
            "1",
            "--column",
            "4",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "expected decl + 1 call, got: {text}");
    assert!(lines[0].ends_with(":1:4"), "decl, got: {}", lines[0]);
    assert!(lines[1].ends_with(":6:13"), "call, got: {}", lines[1]);
}

/// A sibling's file name reaches the workspace load as written, whatever
/// characters a string literal escapes.
#[test]
fn query_references_reach_a_sibling_whose_name_a_string_literal_escapes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("a\"b.wado"),
        "use { helper } from \"./lib.wado\";\nfn run() -> i32 { return helper(); }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "references", "--symbol", "./lib.wado#helper"])
        .assert()
        .success()
        .stdout(predicate::str::contains("a\"b.wado:2:26"));
}

#[test]
fn query_references_json_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "references",
            "--json",
            "--line",
            "1",
            "--column",
            "4",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Vec<Value> = serde_json::from_slice(&output).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["range"]["start"]["line"], 5);
    assert_eq!(parsed[0]["range"]["start"]["character"], 12);
    assert!(parsed[0]["uri"].as_str().unwrap().starts_with("file://"));
}

#[test]
fn query_document_highlight_text_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn f() -> i32 {\n    let mut x = 0;\n    x = 1;\n    return x;\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "document-highlight",
            "--line",
            "2",
            "--column",
            "13",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();
    assert!(text.contains(":2:13: write"), "decl write, got: {text}");
    assert!(text.contains(":3:5: write"), "x = 1, got: {text}");
    assert!(text.contains(":4:12: read"), "return x, got: {text}");
}

#[test]
fn query_document_highlight_json_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn f() -> i32 {\n    let x = 1;\n    return x;\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "document-highlight",
            "--json",
            "--line",
            "2",
            "--column",
            "9",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Vec<Value> = serde_json::from_slice(&output).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0]["kind"], "write");
    assert_eq!(parsed[1]["kind"], "read");
}

#[test]
fn query_definition_text_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n}\n",
    )
    .unwrap();

    let path_str = tmp.path().to_str().unwrap();
    let output = wado()
        .args([
            "query",
            "definition",
            "--line",
            "6",
            "--column",
            "13",
            path_str,
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();
    let line = text.trim();
    assert!(line.ends_with(":1:4"), "got: {line}");
}

#[test]
fn query_definition_json_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn helper() -> i32 {\n    return 1;\n}\n\nexport fn run() {\n    let _ = helper();\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "definition",
            "--json",
            "--line",
            "6",
            "--column",
            "13",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(parsed["range"]["start"]["line"], 0);
    assert_eq!(parsed["range"]["start"]["character"], 3);
    assert!(parsed["uri"].as_str().unwrap().starts_with("file://"));
}

#[test]
fn query_definition_no_match_text() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(tmp.path(), "export fn run() {\n}\n").unwrap();

    let assertion = wado()
        .args([
            "query",
            "definition",
            "--line",
            "2",
            "--column",
            "1",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success();
    let raw = assertion.get_output();
    let text = String::from_utf8(raw.stdout.clone()).unwrap();
    let err = String::from_utf8(raw.stderr.clone()).unwrap();
    assert!(text.contains("No definition"), "got: {text}");
    // Valid program — no compile-error warning should appear.
    assert!(
        !err.contains("compile errors"),
        "expected no warning, got: {err}"
    );
}

#[test]
fn query_definition_warns_on_compile_errors() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "export fn run() {\n    let x: i32 = \"oops\";\n    let y = nonexistent();\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "definition",
            "--line",
            "3",
            "--column",
            "14",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let err = String::from_utf8(output).unwrap();
    assert!(
        err.contains("warning: result may be incomplete due to compile errors:"),
        "got: {err}"
    );
    assert!(
        err.contains("type mismatch") || err.contains("nonexistent"),
        "expected error details, got: {err}"
    );
}

#[test]
fn query_definition_requires_line_and_column() {
    wado()
        .args(["query", "definition", "example/hello.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--line is required"));
}

#[test]
fn query_references_requires_line_and_column() {
    wado()
        .args(["query", "references", "example/hello.wado"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--line is required"));
}

#[test]
fn query_unknown_kind_lists_available_kinds() {
    let output = wado()
        .args(["query", "signature"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(output).unwrap();
    assert_eq!(
        stderr,
        "Error: unknown query kind 'signature'. Available: diagnostics, references, document-highlight, definition, hover, inlay-hints, scip, reach\n",
    );
}

#[test]
fn query_definition_by_symbol_relative_module() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\n",
    )
    .unwrap();

    // `helper` name starts at column 8 (1-based) on line 1.
    wado_in(dir.path())
        .args(["query", "definition", "--symbol", "./lib.wado#helper"])
        .assert()
        .success()
        .stdout(predicate::str::contains("lib.wado:1:8"));
}

#[test]
fn query_definition_by_symbol_with_base() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("src");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(
        sub.join("geo.wado"),
        "pub struct Point { x: i32, y: i32 }\n",
    )
    .unwrap();

    wado()
        .args([
            "query",
            "definition",
            "--symbol",
            "./geo.wado#Point",
            "--base",
            sub.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("geo.wado:1:12"));
}

#[test]
fn query_definition_by_symbol_unknown_symbol() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "definition", "--symbol", "./lib.wado#nope"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No definition."))
        .stderr(predicate::str::contains("no symbol 'nope'"))
        .stderr(predicate::str::contains("public symbols in ./lib.wado:"))
        .stderr(predicate::str::contains("helper"));
}

#[test]
fn query_symbol_rejects_input_file() {
    wado()
        .args([
            "query",
            "definition",
            "--symbol",
            "core:cli#println",
            "example/hello.wado",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "--symbol does not take an input file",
        ));
}

#[test]
fn query_references_by_symbol() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\npub fn use_it() -> i32 { return helper(); }\n",
    )
    .unwrap();

    // Call site of `helper` inside `use_it`: line 2, column 33 (1-based).
    wado_in(dir.path())
        .args(["query", "references", "--symbol", "./lib.wado#helper"])
        .assert()
        .success()
        .stdout(predicate::str::contains("lib.wado:2:33"));
}

#[test]
fn query_references_by_symbol_include_declaration() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\npub fn use_it() -> i32 { return helper(); }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args([
            "query",
            "references",
            "--symbol",
            "./lib.wado#helper",
            "--include-declaration",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("lib.wado:1:8"))
        .stdout(predicate::str::contains("lib.wado:2:33"));
}

#[test]
fn query_document_highlight_by_symbol() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\npub fn use_it() -> i32 { return helper(); }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args([
            "query",
            "document-highlight",
            "--symbol",
            "./lib.wado#helper",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("lib.wado:1:8: write"))
        .stdout(predicate::str::contains("lib.wado:2:33: read"));
}

#[test]
fn query_hover_by_symbol_function() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn add(a: i32, b: i32) -> i32 { return a + b; }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "hover", "--symbol", "./lib.wado#add"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fn add(a: i32, b: i32) -> i32"));
}

#[test]
fn query_hover_position_based() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("m.wado");
    std::fs::write(&file, "fn add(a: i32, b: i32) -> i32 { return a + b; }\n").unwrap();

    // Cursor on the `add` declaration (line 1, column 4, 1-based).
    wado()
        .args([
            "query",
            "hover",
            "--line",
            "1",
            "--column",
            "4",
            file.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("fn add(a: i32, b: i32) -> i32"));
}

#[test]
fn query_hover_by_symbol_unknown_lists_symbols() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn add(a: i32, b: i32) -> i32 { return a + b; }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "hover", "--symbol", "./lib.wado#missing"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No hover."))
        .stderr(predicate::str::contains("public symbols in ./lib.wado:"))
        .stderr(predicate::str::contains("add"));
}

#[test]
fn query_definition_by_symbol_method() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("geo.wado"),
        "pub struct Point { x: i32 }\nimpl Point { pub fn zero() -> i32 { return 0; } }\n",
    )
    .unwrap();

    // `zero` is declared on line 2 (the impl line).
    wado_in(dir.path())
        .args(["query", "definition", "--symbol", "./geo.wado#Point::zero"])
        .assert()
        .success()
        .stdout(predicate::str::contains("geo.wado:2:"));
}

#[test]
fn query_hover_by_symbol_method() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("geo.wado"),
        "pub struct Point { x: i32 }\nimpl Point { pub fn zero() -> i32 { return 0; } }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "hover", "--symbol", "./geo.wado#Point::zero"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fn zero() -> i32"));
}

#[test]
fn query_by_symbol_unknown_member_lists_type_members() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("geo.wado"),
        "pub struct Point { x: i32 }\nimpl Point { pub fn zero() -> i32 { return 0; } }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "definition", "--symbol", "./geo.wado#Point::nope"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No definition."))
        .stderr(predicate::str::contains("no member 'nope' on Point"))
        .stderr(predicate::str::contains("members of Point:"))
        .stderr(predicate::str::contains("zero"));
}

#[test]
fn query_hover_type_default_view_lists_public_api() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("c.wado"),
        "pub struct Counter { n: i32 }\nimpl Counter { pub fn get(&self) -> i32 { return self.n; } fn helper(&self) -> i32 { return 0; } }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "hover", "--symbol", "./c.wado#Counter"])
        .assert()
        .success()
        .stdout(predicate::str::contains("struct Counter { .. }"))
        .stdout(predicate::str::contains("impl Counter {"))
        .stdout(predicate::str::contains("pub fn get(&self) -> i32"))
        .stdout(predicate::str::contains("helper").not());
}

#[test]
fn query_hover_type_all_view_shows_private() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("c.wado"),
        "pub struct Counter { n: i32 }\nimpl Counter { pub fn get(&self) -> i32 { return self.n; } fn helper(&self) -> i32 { return 0; } }\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "hover", "--symbol", "./c.wado#Counter", "--all"])
        .assert()
        .success()
        .stdout(predicate::str::contains("struct Counter { n: i32 }"))
        .stdout(predicate::str::contains("fn helper(&self) -> i32"));
}

#[test]
fn query_references_by_symbol_spans_workspace() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\n",
    )
    .unwrap();
    // A sibling file that does not appear in lib.wado's own import graph.
    std::fs::write(
        dir.path().join("main.wado"),
        "use { helper } from \"./lib.wado\";\nfn run() -> i32 { return helper(); }\n",
    )
    .unwrap();

    // Default workspace context finds the call in main.wado (line 2, col 26).
    wado_in(dir.path())
        .args(["query", "references", "--symbol", "./lib.wado#helper"])
        .assert()
        .success()
        .stdout(predicate::str::contains("main.wado:2:26"));
}

#[test]
fn query_references_by_symbol_method_include_declaration() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("geo.wado"),
        "pub struct Point { x: i32 }\nimpl Point { pub fn zero() -> i32 { return 0; } }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("use.wado"),
        "use { Point } from \"./geo.wado\";\nfn run() -> i32 { return Point::zero(); }\n",
    )
    .unwrap();

    // The method declaration (geo.wado:2) must appear alongside the call site
    // (use.wado:2) when --include-declaration is set, even though methods are
    // not symbol-table entries.
    wado_in(dir.path())
        .args([
            "query",
            "references",
            "--symbol",
            "./geo.wado#Point::zero",
            "--include-declaration",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("geo.wado:2:"))
        .stdout(predicate::str::contains("use.wado:2:"));
}

#[test]
fn query_references_by_symbol_tolerates_unanalyzable_sibling() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("lib.wado"),
        "pub fn helper() -> i32 { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("main.wado"),
        "use { helper } from \"./lib.wado\";\nfn run() -> i32 { return helper(); }\n",
    )
    .unwrap();
    // A sibling that fails to load (missing import) must not sink the whole
    // workspace reference search.
    std::fs::write(
        dir.path().join("broken.wado"),
        "use { nope } from \"./does_not_exist.wado\";\n",
    )
    .unwrap();

    wado_in(dir.path())
        .args(["query", "references", "--symbol", "./lib.wado#helper"])
        .assert()
        .success()
        .stdout(predicate::str::contains("main.wado:2:26"));
}

/// Build a generator package + a consumer that routes a schema through it
/// via an inline `with { generator }` clause. Returns the consumer dir.
/// `wado compile` must be run in it to materialize the Kiln artifacts.
fn kiln_consumer_fixture(root: &std::path::Path) -> std::path::PathBuf {
    let gen_pkg = root.join("gen");
    std::fs::create_dir_all(gen_pkg.join("src")).unwrap();
    std::fs::write(
        gen_pkg.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"gen\"\nversion = \"0.1.0\"\n\n[world]\n\"core:kiln/generator\" = \"src/generator.wado\"\n",
    )
    .unwrap();
    std::fs::write(
        gen_pkg.join("src/generator.wado"),
        r#"use { Request, Response, OutputFile, Error } from "core:kiln";

export fn generate(req: Request) -> Result<Response, Error> {
    return Result::Ok(Response {
        files: [OutputFile {
            path: "greeting.wado",
            content: `${req.origin().header()}pub fn greeting() -> String { return "hi"; }`,
            is_entry: true,
        }],
    });
}
"#,
    )
    .unwrap();

    let app = root.join("app");
    std::fs::create_dir_all(app.join("src")).unwrap();
    std::fs::write(
        app.join("wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"app\"\nversion = \"0.1.0\"\n\n[world]\n\"wasi:cli/command\" = \"src/main.wado\"\n\n[build-dependencies]\n\"lib:gen\" = { path = \"../gen\" }\n",
    )
    .unwrap();
    std::fs::write(app.join("src/schema.idl"), "anything\n").unwrap();
    std::fs::write(
        app.join("src/main.wado"),
        "use { println, Stdout } from \"core:cli\";\nuse { greeting } from \"./schema.idl\" with {\n    generator: { module: \"lib:gen\" },\n};\n\nexport fn run() with Stdout {\n    println(greeting());\n}\n",
    )
    .unwrap();
    app
}

/// With the cache already warm from a prior `wado compile`, `wado query`
/// still resolves the generated symbol: the pipeline re-runs cache-aware
/// (no regeneration) and the redirect to the generated module fires — no
/// stale-cache warning, hover reports the generated signature.
#[test]
fn query_resolves_kiln_generated_symbol_after_compile() {
    let tmp = tempfile::tempdir().unwrap();
    let app = kiln_consumer_fixture(tmp.path());

    // Materialize the generated `.wado` + `<primary>.kiln.json`.
    wado_in(&app)
        .args(["compile", "-o", "out.wasm", "src/main.wado"])
        .assert()
        .success();

    wado_in(&app)
        .args(["query", "diagnostics", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No diagnostics."));

    // `greeting` is on line 7 (`println(greeting())`), column 13.
    wado_in(&app)
        .args([
            "query",
            "hover",
            "--line",
            "7",
            "--column",
            "13",
            "src/main.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("fn greeting() -> String"));
}

/// Native `wado query` runs the generator itself (wasmtime), so it resolves
/// a generated symbol even with **no prior `wado compile`** and no on-disk
/// artifact — the whole point of running generators on the query path.
#[test]
fn query_runs_generator_without_prior_compile() {
    let tmp = tempfile::tempdir().unwrap();
    let app = kiln_consumer_fixture(tmp.path());

    wado_in(&app)
        .args(["query", "diagnostics", "src/main.wado"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No diagnostics."))
        .stdout(predicate::str::contains("KILN_STALE_CACHE").not());

    // `greeting` resolves on line 7 (`println(greeting())`), column 13.
    wado_in(&app)
        .args([
            "query",
            "hover",
            "--line",
            "7",
            "--column",
            "13",
            "src/main.wado",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("fn greeting() -> String"));

    // Running the generator wrote its output under the default cache dir,
    // exactly as `wado compile` would.
    assert!(
        app.join("build/kiln").is_dir(),
        "running the generator should have materialized build/kiln/"
    );
}

/// Tier 2: a `--symbol` query whose target module consumes a generator.
/// The kiln `with` clause lives in `src/main.wado`, not the synthetic query
/// entry, so `run` resolves only if the generator ran for the target module
/// and the redirect was re-keyed to the module identity the loader uses.
#[test]
fn query_symbol_runs_generator_for_target_module() {
    let tmp = tempfile::tempdir().unwrap();
    let app = kiln_consumer_fixture(tmp.path());

    // `--base` defaults to the working directory (the app), and the notation
    // addresses the consumer module that carries the inline generator clause.
    wado_in(&app)
        .args(["query", "hover", "--symbol", "./src/main.wado#run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fn run"));
}

/// A module path containing a space is a valid filesystem path, not an invalid
/// URI: the query must resolve it without panicking inside
/// `normalize_module_path` and degrade cleanly when the file is absent
/// (regression for #1417).
#[test]
fn query_symbol_path_with_space_does_not_panic() {
    let output = wado()
        .args(["query", "hover", "--symbol", "./a b.wado#run"])
        .assert()
        .get_output()
        .clone();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        !stderr.contains("panicked"),
        "must not panic on a --symbol module path with a space, got: {stderr}"
    );
    assert!(
        !stderr.contains("invalid module"),
        "a space is a valid filesystem path, not an invalid module, got: {stderr}"
    );
}

/// When the generator cannot run (here: its source does not compile), the
/// query must not crash — it degrades to consume-only on-disk discovery and
/// surfaces a `KILN_STALE_CACHE` warning rather than panicking or hanging.
#[test]
fn query_degrades_when_generator_cannot_run() {
    let tmp = tempfile::tempdir().unwrap();
    let app = kiln_consumer_fixture(tmp.path());
    // Corrupt the generator so the provider fails to compile it.
    std::fs::write(
        tmp.path().join("gen/src/generator.wado"),
        "this is not valid wado source !!!\n",
    )
    .unwrap();

    wado_in(&app)
        .args(["query", "diagnostics", "src/main.wado"])
        .assert()
        .stderr(predicate::str::contains("kiln generators could not run"))
        .stdout(predicate::str::contains("KILN_STALE_CACHE"));
}

#[test]
fn query_inlay_hints_splices_labels_into_the_source() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn add(a: i32, b: i32) -> i32 { return a + b }\n\
         export fn run() -> i32 {\n\
         \x20   let x = add(1, 2);\n\
         \x20   return x\n\
         }\n",
    )
    .unwrap();

    wado()
        .args(["query", "inlay-hints", tmp.path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "let x‹: i32› = add(‹a: ›1, ‹b: ›2);",
        ));
}

#[test]
fn query_inlay_hints_json_output() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "export fn run() -> i32 {\n    let x = 1;\n    return x\n}\n",
    )
    .unwrap();

    let output = wado()
        .args([
            "query",
            "inlay-hints",
            "--json",
            tmp.path().to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let parsed: Vec<Value> = serde_json::from_slice(&output).unwrap();
    let hint = parsed
        .iter()
        .find(|h| h["label"] == ": i32")
        .expect("the unannotated `let x = 1` should carry a type hint");
    assert_eq!(hint["kind"], "type");
    // `    let x = 1;` — the hint anchors right after the binding name.
    assert_eq!(hint["position"]["line"], 1);
    assert_eq!(hint["position"]["character"], 9);
    // A type hint sets no padding, and the wire omits an unset flag rather
    // than sending null; this output mirrors what the client receives.
    assert!(
        hint.get("paddingLeft").is_none() && hint.get("paddingRight").is_none(),
        "unset padding must be absent, not null; got {hint}",
    );
}

/// A hint's anchor is a position in the negotiated encoding, so a line with
/// non-BMP text must still splice where the client would render it.
#[test]
fn query_inlay_hints_anchor_past_a_surrogate_pair() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "fn take(s: String, n: i32) -> i32 { return n }\n\
         export fn run() -> i32 {\n\
         \x20   return take(\"😀\", 1)\n\
         }\n",
    )
    .unwrap();

    wado()
        .args(["query", "inlay-hints", tmp.path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("return take(‹s: ›\"😀\", ‹n: ›1)"));
}

/// End to end, through the splice: the receiver holds argument slot 0.
#[test]
fn query_inlay_hints_path_form_call_keeps_the_receiver_slot() {
    let tmp = tempfile::NamedTempFile::with_suffix(".wado").unwrap();
    std::fs::write(
        tmp.path(),
        "trait Scale {\n\
         \x20   fn scaled(&self, factor: i32, bias: i32) -> i32;\n\
         }\n\
         struct P { x: i32 }\n\
         impl Scale for P {\n\
         \x20   fn scaled(&self, factor: i32, bias: i32) -> i32 {\n\
         \x20       return self.x * factor + bias\n\
         \x20   }\n\
         }\n\
         export fn run() -> i32 {\n\
         \x20   let p = P { x: 1 };\n\
         \x20   return Scale::scaled(&p, 2, 3)\n\
         }\n",
    )
    .unwrap();

    wado()
        .args(["query", "inlay-hints", tmp.path().to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "return Scale::scaled(&p, ‹factor: ›2, ‹bias: ›3)",
        ));
}

#[test]
fn query_scip_indexes_a_file_nothing_imports() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("a.wado"),
        "pub fn greet() -> i32 {\n    return 1;\n}\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("b.wado"),
        "use { greet } from \"./a.wado\";\nfn twice() -> i32 {\n    return greet() + greet();\n}\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["query", "scip", "--output", "index.scip", "."])
        .assert()
        .success();

    let index = std::fs::read(tmp.path().join("index.scip")).unwrap();
    let count = |needle: &str| {
        index
            .windows(needle.len())
            .filter(|w| *w == needle.as_bytes())
            .count()
    };
    // Each declaration's symbol: its definition and its SymbolInformation.
    assert_eq!(count("wado . b.wado . twice()."), 2);
    // Those two in a.wado's document, and the import and both calls in b.wado's.
    assert_eq!(count("wado . a.wado . greet()."), 5);
}

#[test]
fn query_refuses_a_flag_its_kind_does_not_read() {
    for (args, flag) in [
        (&["query", "scip", "--json", "."][..], "--json"),
        (
            &[
                "query",
                "hover",
                "--include-declaration",
                "--line",
                "1",
                "--column",
                "1",
                "a.wado",
            ][..],
            "--include-declaration",
        ),
        (&["query", "diagnostics", "--all", "a.wado"][..], "--all"),
        (
            &["query", "hover", "--exclude", "x", "a.wado"][..],
            "--exclude",
        ),
        (&["query", "scip", "--line", "1", "."][..], "--line"),
        (
            &["query", "inlay-hints", "--column", "1", "a.wado"][..],
            "--column",
        ),
        (
            &["query", "diagnostics", "--symbol", "core:cli#println"][..],
            "--symbol",
        ),
        (
            &["query", "diagnostics", "--base", "x", "a.wado"][..],
            "--base",
        ),
        (
            &["query", "diagnostics", "--output", "index.scip", "a.wado"][..],
            "--output",
        ),
    ] {
        let stderr = wado()
            .args(args)
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        let stderr = String::from_utf8(stderr).unwrap();
        assert!(
            stderr.contains(&format!("{flag} does not apply to")),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn query_scip_paths_are_spelled_as_the_filesystem_does() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("my file.wado"),
        "fn f() -> i32 {\n    return 1;\n}\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["query", "scip", "."])
        .assert()
        .success();

    let index = std::fs::read(tmp.path().join("index.scip")).unwrap();
    let has = |needle: &str| index.windows(needle.len()).any(|w| w == needle.as_bytes());
    assert!(has("my file.wado"));
    assert!(!has("my%20file.wado"));
}

#[test]
fn query_scip_leaves_out_what_an_exclude_matches() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("a.wado"),
        "pub fn greet() -> i32 {\n    return 1;\n}\n",
    )
    .unwrap();
    let fixtures = tmp.path().join("pkg/tests");
    std::fs::create_dir_all(&fixtures).unwrap();
    // A package of its own: the glob still reaches it from the root.
    std::fs::write(
        tmp.path().join("pkg/wado.toml"),
        "[package]\nnamespace = \"acme\"\nname = \"pkg\"\n",
    )
    .unwrap();
    std::fs::write(
        fixtures.join("f.wado"),
        "use { greet } from \"../../a.wado\";\nfn f() -> i32 {\n    return greet();\n}\n",
    )
    .unwrap();

    wado_in(tmp.path())
        .args(["query", "scip", "--exclude", "pkg/tests/**", "."])
        .assert()
        .success();

    let index = std::fs::read(tmp.path().join("index.scip")).unwrap();
    let has = |needle: &str| index.windows(needle.len()).any(|w| w == needle.as_bytes());
    assert!(has("wado . a.wado . greet()."));
    assert!(!has("pkg/tests/f.wado"));
}

#[test]
fn query_scip_reads_each_exclude_from_the_working_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    for (path, source) in [
        ("keep.wado", "fn keep() {}\n"),
        ("skip.wado", "fn skip() {}\n"),
        ("nested/also_skip.wado", "fn also_skip() {}\n"),
    ] {
        std::fs::write(root.join(path), source).unwrap();
    }

    wado_in(tmp.path())
        .args([
            "query",
            "scip",
            "--output",
            "result.scip",
            "--exclude",
            "project/skip.wado",
            "--exclude",
            "project/nested/**",
            "project",
        ])
        .assert()
        .success();

    let index = std::fs::read(tmp.path().join("result.scip")).unwrap();
    let has = |needle: &str| index.windows(needle.len()).any(|w| w == needle.as_bytes());
    assert!(has("keep.wado"));
    assert!(!has("skip.wado"));
    assert!(!has("nested/also_skip.wado"));
}
