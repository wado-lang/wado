//! `textDocument/rename` over the whole package.
//!
//! A document's own analysis reaches only what it imports, and a rename must
//! edit every file that names the declaration. So the rename analyzes a
//! synthetic entry importing each module of the package, as the host of
//! [`package_sources`] lists them, rooted at the nearest `wado.toml` or else
//! at the document's directory. The edits reach the `wado` blocks of the
//! package's Markdown that quote an edited file
//! ([`RenamePlan::carry_into_markdown`]). An open document, source or Markdown,
//! is read as its buffer holds it, since the edits apply to what the editor
//! shows: the server asks the client to sync Markdown for this alone, and edits
//! no Markdown for a client that declines. Where the client takes
//! `documentChanges`, each document's edits name the version they were
//! computed against, so a client refuses them once the buffer has moved on.
//!
//! The names a rename changes outside the source ([`RenameNotice`]), and the
//! Markdown it leaves as it is ([`MarkdownNotice`]), go to a client that
//! confirms annotated edits as one annotation asking to confirm every edit, and
//! to any other as a warning shown beside the edit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use wado_compiler::use_declaration;
use wado_manifest::DevDependencies;
use wado_path_pattern::WadoPath;

use crate::host::discovery::{Disk, nearest_manifest_dir, resolves_within};
use crate::host::package_sources;
use crate::rename::Overlay;
use crate::server::rpc::{
    ChangeAnnotation, OptionalVersionedTextDocumentIdentifier, RenameParams, TextDocumentEdit,
    TextEdit, WorkspaceEdit,
};
use crate::text::{self, PositionEncoding};
use crate::uri::Uri;
use crate::{Carry, Engine, FilesystemCompilerHost, RenamePlan, RenameTarget, WireNames};

/// The synthetic entry's file name, beside the package's root manifest. It is
/// never read: its text is the imports.
const EDIT_ENTRY: &str = "__wado_edit__.wado";

/// The one annotation a confirmed rename's edits carry.
const NOTICE_ANNOTATION: &str = "rename-notices";

/// How the client takes the names a rename changes outside the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Notices {
    /// In a warning shown beside the edit.
    #[default]
    Warn,
    /// As an annotation the client asks to confirm.
    Confirm,
}

/// What the client has said that shapes a rename's answer.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenameClient {
    pub notices: Notices,
    /// It takes `documentChanges`, whose edits name the version of each
    /// document they were computed against, so a stale one is refused.
    pub document_changes: bool,
    /// It shares its Markdown buffers: it took the server's registration. Else
    /// the server cannot know what a Markdown buffer holds, and edits none.
    pub markdown_synced: bool,
}

/// The rename `params` asks for, against the documents `engine` holds open: the
/// edit, and the warning to show with it. `Err` says why there is none.
pub(crate) async fn rename(
    engine: &Engine,
    params: &RenameParams,
    client: RenameClient,
) -> Result<(WorkspaceEdit, Option<String>), String> {
    let uri = &params.text_document.uri;
    let text = engine
        .get_document(uri)
        .ok_or_else(|| format!("{uri} is not open"))?;
    let path = PathBuf::from(Uri::new(uri).to_filename());
    let dir = path
        .parent()
        .ok_or_else(|| format!("{uri} names no file"))?;
    let root = nearest_manifest_dir(dir, &Disk).unwrap_or_else(|| dir.to_path_buf());
    let package_host = package_sources::installed()
        .ok_or("this server cannot list the package's files, which a rename edits")?;
    let sources = (package_host.list)(&root)?;

    let target = module_spec(&root, &path)?;
    let mut imports: Vec<String> = vec![target.clone()];
    imports.extend(sources.modules.into_iter().filter(|spec| *spec != target));
    let synthetic: String = imports
        .iter()
        .enumerate()
        .map(|(i, spec)| use_declaration(&format!("__wado_edit{i}"), spec))
        .collect();
    let entry_uri = Uri::from_file_path(&root.join(EDIT_ENTRY))
        .as_str()
        .to_string();
    let encoding = engine.position_encoding();
    let mut workspace = Engine::new();
    workspace.set_position_encoding(encoding);
    workspace.open_document(&entry_uri, synthetic);

    let package = root.clone();
    let disk = FilesystemCompilerHost::new(root).with_dev_dependencies(DevDependencies::Imported);
    let buffers: IndexMap<String, Vec<u8>> = engine
        .open_documents()
        .map(|(uri, text)| {
            let path = Uri::new(uri).to_path();
            (
                path.to_string_lossy().into_owned(),
                text.as_bytes().to_vec(),
            )
        })
        .collect();
    let host = Overlay::keyed(&disk, buffers, |disk, path| {
        disk.file(path).to_string_lossy().into_owned()
    });

    let line = params.position.line as usize;
    let line_text = text.split('\n').nth(line).unwrap_or("");
    let column = text::character_to_byte_offset(line_text, params.position.character, encoding);
    let mut plan = workspace
        .rename(
            &entry_uri,
            &RenameTarget::Position {
                module: &target,
                line: line + 1,
                column: column + 1,
            },
            &params.new_name,
            WireNames::Follow,
            &host,
        )
        .await
        .map_err(|e| e.to_string())?;
    let carry = if client.markdown_synced {
        Carry::Edit
    } else {
        Carry::Withhold
    };
    plan.carry_into_markdown(&sources.markdown, &host, package_host.fenced_blocks, carry)
        .await;
    for file in &plan.files {
        let path = Uri::new(&file.uri).to_filename();
        let within =
            resolves_within(&package, Path::new(&path)).map_err(|e| format!("{path}: {e}"))?;
        if !within {
            return Err(format!(
                "{path} resolves outside the package at {}, so nothing is renamed",
                package.display()
            ));
        }
    }
    Ok(workspace_edit(&plan, encoding, client, |uri| {
        engine.document_version(uri)
    }))
}

/// The spec a `use` in the synthetic entry at `root` names the document `file`
/// by. Unsaved, it may be one the lister has not seen.
fn module_spec(root: &Path, file: &Path) -> Result<String, String> {
    let rel = file
        .strip_prefix(root)
        .map_err(|_| format!("{} lies outside {}", file.display(), root.display()))?;
    WadoPath::of_host(rel)
        .map(WadoPath::into_string)
        .map_err(|e| format!("{}: {e}", file.display()))
}

/// `plan` as the client takes it, with the warning to show beside it. Each
/// document's edits name its `version`, where the client takes versions.
fn workspace_edit(
    plan: &RenamePlan,
    encoding: PositionEncoding,
    client: RenameClient,
    version: impl Fn(&str) -> Option<i32>,
) -> (WorkspaceEdit, Option<String>) {
    let described: Vec<String> = plan
        .notices
        .iter()
        .map(ToString::to_string)
        .chain(plan.markdown.iter().map(|notice| {
            let path = Uri::new(&notice.uri).to_filename();
            match notice.line() {
                Some(line) => format!("{path}:{line}: {notice}"),
                None => format!("{path}: {notice}"),
            }
        }))
        .collect();
    let summary = format!(
        "Renaming `{}` to `{}` reaches past its edits:",
        plan.old_name, plan.new_name
    );
    let confirm = !described.is_empty() && client.notices == Notices::Confirm;
    let annotation_id = confirm.then(|| NOTICE_ANNOTATION.to_string());
    let files: Vec<(String, Vec<TextEdit>)> = plan
        .files
        .iter()
        .map(|file| {
            let edits = file
                .edits
                .iter()
                .map(|edit| TextEdit {
                    range: text::byte_range_to_range(&file.text, edit.start..edit.end, encoding),
                    new_text: edit.new_text.clone(),
                    annotation_id: annotation_id.clone(),
                })
                .collect();
            (file.uri.clone(), edits)
        })
        .collect();
    let mut edit = WorkspaceEdit::default();
    if client.document_changes {
        edit.document_changes = Some(
            files
                .into_iter()
                .map(|(uri, edits)| TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        version: version(&uri),
                        uri,
                    },
                    edits,
                })
                .collect(),
        );
    } else {
        edit.changes = Some(files.into_iter().collect());
    }
    if confirm {
        edit.change_annotations = Some(BTreeMap::from([(
            NOTICE_ANNOTATION.to_string(),
            ChangeAnnotation {
                label: summary,
                needs_confirmation: true,
                description: described.join("\n"),
            },
        )]));
        return (edit, None);
    }
    let warning =
        (!described.is_empty()).then(|| format!("{summary}\n- {}", described.join("\n- ")));
    (edit, warning)
}
