//! Rename, powered by `wado_compiler::semantics`.
//!
//! A rename edits every occurrence of one declaration's name, and of the
//! declarations that must share it ([`Semantics::member_family`]): their
//! declaration sites and every reference the analysis recorded. It runs only
//! over an analysis without errors, since an error can hide a reference.
//!
//! An occurrence is edited where its text spells the name, or a path ending in
//! it. A reference through an import alias, or through `Self`, names the
//! declaration without spelling it and is left alone. A shorthand field names a
//! field and a binding at once, so it is expanded: `{ x }` becomes `{ new: x }`
//! when the field is renamed and `{ x: new }` when the binding is.
//!
//! The edit is then checked by analyzing the edited sources ([`verify`]): they
//! must analyze without error, and the renamed declarations' occurrences must
//! be exactly the old ones, moved by the edit. A name the new one captures, or
//! one that shadows it, fails that check, so a rename that succeeds changes
//! the meaning of no name.

use std::collections::BTreeSet;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use indexmap::IndexMap;
use wado_compiler::ast::{AstId, AstIdSpace, AstVisitor, Expr, Pattern, walk_expr, walk_pattern};
use wado_compiler::lexer::is_valid_ident;
use wado_compiler::module_source::ModuleSource;
use wado_compiler::remote::Integrity;
use wado_compiler::semantics::Semantics;
use wado_compiler::symbol_notation::SymbolNotation;
use wado_compiler::token::Span;
use wado_compiler::{
    CompilerHost, Diagnostic as CompilerDiagnostic, GeneratorRequest, GeneratorResponse,
    GeneratorRunnerError, ProbeRequest, SourceError, SourceReader, SymbolResolveError,
};

/// What to rename.
pub enum RenameTarget<'a> {
    /// The name at a position in a module the analysis loads. `module` is the
    /// module's spec as a `use` in the entry writes it (`./a.wado`); `line` and
    /// `column` are 1-based, the column in bytes, as `rg --column` prints it.
    Position {
        module: &'a str,
        line: usize,
        column: usize,
    },
    /// The declaration a [symbol notation](wado_compiler::symbol_notation)
    /// names.
    Symbol(&'a SymbolNotation),
}

/// One replacement in a file: the bytes `start..end` become `new_text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameEdit {
    pub start: usize,
    pub end: usize,
    pub new_text: String,
}

/// The edits a rename makes in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRename {
    pub uri: String,
    /// The file's text the edits apply to.
    pub text: String,
    /// Sorted by `start`, and disjoint.
    pub edits: Vec<RenameEdit>,
}

impl FileRename {
    /// The file's text with every edit applied.
    #[must_use]
    pub fn edited_text(&self) -> String {
        apply(&self.text, &self.edits)
    }
}

/// A checked rename: what changes, file by file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePlan {
    pub old_name: String,
    pub new_name: String,
    /// Sorted by URI.
    pub files: Vec<FileRename>,
}

/// Why a rename was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    /// The analysis could not be built.
    Unavailable,
    /// The analysis reports errors, which can hide a reference.
    Incomplete { errors: Vec<String> },
    /// The target's module is not loaded.
    ModuleNotFound { module: String },
    /// The notation names no declaration; `available` lists what it could.
    SymbolNotFound { available: Vec<String> },
    /// Nothing renamable is at the position.
    NoSymbol,
    /// `name` is no identifier.
    InvalidName { name: String },
    /// The new name is the old one.
    SameName,
    /// An occurrence lies outside the entry's package, which a rename does not
    /// edit: the standard library, a dependency, generated code.
    OutsidePackage { module: String },
    /// The renamed source does not analyze.
    Breaks { errors: Vec<String> },
    /// In the renamed source, the new name means what the old one did not, or
    /// the reverse: `places` lists where.
    ChangesMeaning { places: Vec<String> },
}

impl fmt::Display for RenameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("could not analyze the workspace"),
            Self::Incomplete { errors } => {
                f.write_str("the workspace does not analyze, so a reference may be missed:")?;
                write_lines(f, errors)
            }
            Self::ModuleNotFound { module } => write!(f, "module `{module}` is not loaded"),
            Self::SymbolNotFound { available } => {
                f.write_str("no such symbol")?;
                if available.is_empty() {
                    return Ok(());
                }
                f.write_str("; available:")?;
                write_lines(f, available)
            }
            Self::NoSymbol => f.write_str("no renamable name at the position"),
            Self::InvalidName { name } => write!(f, "`{name}` is not an identifier"),
            Self::SameName => f.write_str("the new name is the old one"),
            Self::OutsidePackage { module } => {
                write!(
                    f,
                    "`{module}` is outside the package, and a rename does not edit it"
                )
            }
            Self::Breaks { errors } => {
                f.write_str("the renamed source does not analyze:")?;
                write_lines(f, errors)
            }
            Self::ChangesMeaning { places } => {
                f.write_str("the new name would change what these names refer to:")?;
                write_lines(f, places)
            }
        }
    }
}

fn write_lines(f: &mut fmt::Formatter<'_>, lines: &[String]) -> fmt::Result {
    for line in lines {
        write!(f, "\n  {line}")?;
    }
    Ok(())
}

impl std::error::Error for RenameError {}

/// One place a declaration of the family is named: its declaration site or a
/// reference.
#[derive(Debug, Clone)]
struct Occurrence {
    id: AstId,
    module: ModuleSource,
    start: usize,
    end: usize,
    /// 1-based, the column in codepoints.
    line: u32,
    column: u32,
}

/// An edit, and where the renamed name starts within its `new_text`.
#[derive(Debug, Clone)]
struct PlannedEdit {
    edit: RenameEdit,
    name_at: usize,
}

/// A rename worked out against one analysis, before [`verify`] checks it.
pub(crate) struct Draft {
    def: AstId,
    old_name: String,
    new_name: String,
    occurrences: Vec<Occurrence>,
    texts: IndexMap<ModuleSource, String>,
    edits: IndexMap<ModuleSource, Vec<PlannedEdit>>,
}

impl Draft {
    /// The plan, its files named by `uri_of`.
    pub(crate) fn into_plan(self, uri_of: impl Fn(&ModuleSource) -> String) -> RenamePlan {
        let mut files: Vec<FileRename> = self
            .edits
            .into_iter()
            .map(|(module, edits)| FileRename {
                uri: uri_of(&module),
                text: self.texts[&module].clone(),
                edits: edits.into_iter().map(|e| e.edit).collect(),
            })
            .collect();
        files.sort_by(|a, b| a.uri.cmp(&b.uri));
        RenamePlan {
            old_name: self.old_name,
            new_name: self.new_name,
            files,
        }
    }
}

/// The declaration `target` names in `sem`. `text_of` answers a module's text.
pub(crate) fn target_def(
    sem: &Semantics,
    target: &RenameTarget<'_>,
    text_of: impl Fn(&ModuleSource) -> Option<String>,
) -> Result<AstId, RenameError> {
    match target {
        RenameTarget::Symbol(notation) => match sem.resolve_symbol_notation(notation) {
            Ok(def) => Ok(def.ast_id),
            Err(SymbolResolveError::ModuleNotLoaded) => Err(RenameError::ModuleNotFound {
                module: notation.module.clone(),
            }),
            Err(SymbolResolveError::SymbolNotFound) => {
                let module = sem.resolve_notation_module(&notation.module);
                let available = match &notation.receiver {
                    Some(receiver) => sem.type_member_names(&module, receiver, false),
                    None => sem.module_symbol_names(&module, false),
                };
                Err(RenameError::SymbolNotFound { available })
            }
        },
        RenameTarget::Position {
            module,
            line,
            column,
        } => {
            let source = sem.resolve_notation_module(module);
            if !sem.modules.contains_key(&source) {
                return Err(RenameError::ModuleNotFound {
                    module: (*module).to_string(),
                });
            }
            let text = text_of(&source).ok_or(RenameError::NoSymbol)?;
            let line_text = text
                .split('\n')
                .nth(line.checked_sub(1).ok_or(RenameError::NoSymbol)?)
                .ok_or(RenameError::NoSymbol)?;
            let byte = column.checked_sub(1).ok_or(RenameError::NoSymbol)?;
            let codepoint_column = line_text
                .get(..byte)
                .ok_or(RenameError::NoSymbol)?
                .chars()
                .count()
                + 1;
            let cursor = sem
                .cursor_at(&source, *line, codepoint_column)
                .ok_or(RenameError::NoSymbol)?;
            let def = cursor.def_key().ok_or(RenameError::NoSymbol)?;
            // A name reached through an alias or `Self` does not spell the
            // declaration's, and renaming it is not what was pointed at.
            let old = old_name(sem, def, &text_of).ok_or(RenameError::NoSymbol)?;
            // On a declaration the cursor's node is the whole declaration.
            let span = if cursor.key() == def {
                sem.name_span_of(def)
            } else {
                cursor.span()
            }
            .ok_or(RenameError::NoSymbol)?;
            if spelled_at(&text, &span_bytes(&span), &old).is_none() {
                return Err(RenameError::NoSymbol);
            }
            Ok(def)
        }
    }
}

/// The edits renaming `def` to `new_name` makes, unchecked.
pub(crate) fn draft(
    sem: &Semantics,
    def: AstId,
    new_name: &str,
    text_of: impl Fn(&ModuleSource) -> Option<String>,
) -> Result<Draft, RenameError> {
    if !is_valid_ident(new_name) {
        return Err(RenameError::InvalidName {
            name: new_name.to_string(),
        });
    }
    let old_name = old_name(sem, def, &text_of).ok_or(RenameError::NoSymbol)?;
    if old_name == new_name {
        return Err(RenameError::SameName);
    }
    let occurrences = occurrences(sem, &sem.member_family(def));
    let mut texts: IndexMap<ModuleSource, String> = IndexMap::new();
    for occurrence in &occurrences {
        if !occurrence.module.is_entry_package() {
            return Err(RenameError::OutsidePackage {
                module: occurrence.module.to_string(),
            });
        }
        if !texts.contains_key(&occurrence.module) {
            let text = text_of(&occurrence.module).ok_or_else(|| RenameError::OutsidePackage {
                module: occurrence.module.to_string(),
            })?;
            texts.insert(occurrence.module.clone(), text);
        }
    }

    let mut shorthands: IndexMap<ModuleSource, IndexMap<usize, AstId>> = IndexMap::new();
    let mut edits: IndexMap<ModuleSource, Vec<PlannedEdit>> = IndexMap::new();
    let mut declared = false;
    for occurrence in &occurrences {
        let text = &texts[&occurrence.module];
        let Some(name) = spelled_at(text, &(occurrence.start..occurrence.end), &old_name) else {
            continue;
        };
        declared |= occurrence.id == def;
        let keys = shorthands
            .entry(occurrence.module.clone())
            .or_insert_with(|| shorthand_keys(sem, &occurrence.module));
        let (new_text, name_at) = match keys.get(&name.start) {
            // The field is renamed; the binding keeps the old name.
            Some(key) if *key == occurrence.id => (format!("{new_name}: {old_name}"), 0),
            // The binding is renamed; the field keeps the old name.
            Some(_) => (format!("{old_name}: {new_name}"), old_name.len() + 2),
            None => (new_name.to_string(), 0),
        };
        edits
            .entry(occurrence.module.clone())
            .or_default()
            .push(PlannedEdit {
                edit: RenameEdit {
                    start: name.start,
                    end: name.end,
                    new_text,
                },
                name_at,
            });
    }
    for list in edits.values_mut() {
        list.sort_by_key(|e| e.edit.start);
        list.dedup_by_key(|e| e.edit.start);
    }
    // A declaration whose site does not spell its name (an anonymous `impl`, a
    // resource) has nothing to rename.
    if !declared {
        return Err(RenameError::NoSymbol);
    }
    Ok(Draft {
        def,
        old_name,
        new_name: new_name.to_string(),
        occurrences,
        texts,
        edits,
    })
}

/// Check `draft` against `renamed`, the analysis of the edited sources, whose
/// errors are `errors`.
pub(crate) fn verify(
    draft: &Draft,
    renamed: &Semantics,
    errors: Vec<String>,
) -> Result<(), RenameError> {
    if !errors.is_empty() {
        return Err(RenameError::Breaks { errors });
    }
    let texts = draft.renamed_texts();
    // Every place, keyed by module and byte, with how to name it.
    let place = |module: &ModuleSource, start: usize| -> ((String, usize), String) {
        let (line, column) = line_column(&texts[module], start);
        (
            (module.to_string(), start),
            format!("{module}:{line}:{column}"),
        )
    };
    let expected: IndexMap<(String, usize), String> = draft
        .occurrences
        .iter()
        .map(|o| place(&o.module, draft.moved(o)))
        .collect();
    let declaration = draft
        .occurrences
        .iter()
        .find(|o| o.id == draft.def)
        .expect("a draft holds its declaration");
    let (line, column) = line_column(&texts[&declaration.module], draft.moved(declaration));
    let renamed_def = renamed
        .cursor_at(&declaration.module, line, column)
        .and_then(|cursor| cursor.def_key());
    let actual: IndexMap<(String, usize), String> = renamed_def
        .map(|def| occurrences(renamed, &renamed.member_family(def)))
        .unwrap_or_default()
        .iter()
        .map(|o| {
            (
                (o.module.to_string(), o.start),
                format!("{}:{}:{}", o.module, o.line, o.column),
            )
        })
        .collect();
    let expected_keys: BTreeSet<&(String, usize)> = expected.keys().collect();
    let actual_keys: BTreeSet<&(String, usize)> = actual.keys().collect();
    if expected_keys == actual_keys {
        return Ok(());
    }
    let places = expected_keys
        .symmetric_difference(&actual_keys)
        .map(|key| {
            expected
                .get(*key)
                .or_else(|| actual.get(*key))
                .expect("a key of either")
                .clone()
        })
        .collect();
    Err(RenameError::ChangesMeaning { places })
}

impl Draft {
    /// The text of every module holding an occurrence, as the rename leaves it.
    pub(crate) fn renamed_texts(&self) -> IndexMap<ModuleSource, String> {
        self.texts
            .iter()
            .map(|(module, text)| {
                let plain: Vec<RenameEdit> = self
                    .edits
                    .get(module)
                    .map(|list| list.iter().map(|e| e.edit.clone()).collect())
                    .unwrap_or_default();
                (module.clone(), apply(text, &plain))
            })
            .collect()
    }

    /// Where `occurrence` starts once the edits are applied.
    fn moved(&self, occurrence: &Occurrence) -> usize {
        let mut shift: isize = 0;
        for planned in self.edits.get(&occurrence.module).into_iter().flatten() {
            let edit = &planned.edit;
            if edit.start <= occurrence.start && occurrence.start < edit.end {
                return offset(edit.start, shift) + planned.name_at;
            }
            if edit.end <= occurrence.start {
                shift += isize::try_from(edit.new_text.len()).expect("an edit fits in memory")
                    - isize::try_from(edit.end - edit.start).expect("an edit fits in memory");
            }
        }
        offset(occurrence.start, shift)
    }
}

fn offset(at: usize, shift: isize) -> usize {
    at.checked_add_signed(shift)
        .expect("an edit moves no position before the file's start")
}

/// The declaration and reference sites of every declaration in `family`.
fn occurrences(sem: &Semantics, family: &[AstId]) -> Vec<Occurrence> {
    let mut out = Vec::new();
    let mut push = |id: AstId, span: Option<Span>| {
        let (Some(span), Some(module)) = (span, sem.module_of_id(id)) else {
            return;
        };
        if span.space == AstIdSpace::FRESH {
            return;
        }
        let bytes = span_bytes(&span);
        out.push(Occurrence {
            id,
            module: module.clone(),
            start: bytes.start,
            end: bytes.end,
            line: span.line,
            column: span.column,
        });
    };
    for &def in family {
        push(def, declaration_span(sem, def));
        for use_id in sem.references_to(def) {
            push(use_id, sem.span_of_id(use_id));
        }
    }
    out
}

fn declaration_span(sem: &Semantics, def: AstId) -> Option<Span> {
    sem.name_span_of(def)
        .or_else(|| sem.symbol_at(def).and_then(|s| s.span))
}

/// The name `def` is declared under, as its declaration spells it.
fn old_name(
    sem: &Semantics,
    def: AstId,
    text_of: &impl Fn(&ModuleSource) -> Option<String>,
) -> Option<String> {
    let span = sem.name_span_of(def)?;
    let text = text_of(sem.module_of_id(def)?)?;
    let name = text.get(span_bytes(&span))?;
    is_valid_ident(name).then(|| name.to_string())
}

/// The bytes of `range` in `text` that spell `name`: all of it, or the last
/// segment of a path.
fn spelled_at(text: &str, range: &Range<usize>, name: &str) -> Option<Range<usize>> {
    let written = text.get(range.clone())?;
    if written == name {
        return Some(range.clone());
    }
    let head = written.strip_suffix(name)?;
    head.ends_with("::")
        .then(|| range.end - name.len()..range.end)
}

fn span_bytes(span: &Span) -> Range<usize> {
    let start = usize::try_from(span.start).expect("a span offset fits in usize");
    let end = usize::try_from(span.end).expect("a span offset fits in usize");
    start..end
}

/// The 1-based line and codepoint column of `byte` in `text`.
fn line_column(text: &str, byte: usize) -> (usize, usize) {
    let before = &text[..byte];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (
        before.matches('\n').count() + 1,
        before[line_start..].chars().count() + 1,
    )
}

/// `text` with `edits`, sorted and disjoint, applied.
fn apply(text: &str, edits: &[RenameEdit]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for edit in edits {
        out.push_str(&text[at..edit.start]);
        out.push_str(&edit.new_text);
        at = edit.end;
    }
    out.push_str(&text[at..]);
    out
}

/// Why an analysis cannot be trusted to hold every reference: each error among
/// its `diagnostics`, or, where it stopped early without one, that.
pub(crate) fn analysis_faults(diagnostics: &[CompilerDiagnostic], complete: bool) -> Vec<String> {
    let mut faults: Vec<String> = diagnostics
        .iter()
        .filter(|d| d.severity.is_error())
        .map(CompilerDiagnostic::located_message)
        .collect();
    if faults.is_empty() && !complete {
        faults.push("the analysis stopped early".to_string());
    }
    faults
}

/// A host that reads `files`, by the path the loader asks for, in place of what
/// `inner` holds there, and delegates everything else.
pub(crate) struct Overlay<'a, H> {
    inner: &'a H,
    files: IndexMap<String, Vec<u8>>,
}

impl<'a, H> Overlay<'a, H> {
    pub(crate) fn new(inner: &'a H, files: IndexMap<String, Vec<u8>>) -> Self {
        Self { inner, files }
    }

    fn prefix(&self, path: &str, extent: Option<u64>) -> Option<Vec<u8>> {
        let bytes = self.files.get(path)?;
        let len = extent.map_or(bytes.len(), |n| {
            usize::try_from(n).unwrap_or(usize::MAX).min(bytes.len())
        });
        Some(bytes[..len].to_vec())
    }
}

#[deny(clippy::missing_trait_methods)]
impl<H: CompilerHost> CompilerHost for Overlay<'_, H> {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        match self.files.get(path) {
            Some(bytes) => Ok(bytes.clone()),
            None => self.inner.load_source(path).await,
        }
    }

    async fn source_exists(&self, path: &str) -> bool {
        self.files.contains_key(path) || self.inner.source_exists(path).await
    }

    async fn open_source(
        &self,
        path: &str,
        integrity: Option<Integrity>,
    ) -> Result<Arc<dyn SourceReader>, SourceError> {
        match self.files.get(path) {
            Some(bytes) => Ok(Arc::new(bytes.clone()) as Arc<dyn SourceReader>),
            None => self.inner.open_source(path, integrity).await,
        }
    }

    async fn load_source_prefix(
        &self,
        path: &str,
        extent: Option<u64>,
    ) -> Result<Vec<u8>, SourceError> {
        match self.prefix(path, extent) {
            Some(bytes) => Ok(bytes),
            None => self.inner.load_source_prefix(path, extent).await,
        }
    }

    async fn load_remote(
        &self,
        url: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> Result<Vec<u8>, SourceError> {
        self.inner.load_remote(url, extent, integrity).await
    }

    async fn load_file(
        &self,
        path: &str,
        extent: Option<u64>,
        integrity: Option<Integrity>,
    ) -> Result<Vec<u8>, SourceError> {
        match self.prefix(path, extent) {
            Some(bytes) => Ok(bytes),
            None => self.inner.load_file(path, extent, integrity).await,
        }
    }

    fn save_internal_artifact(&self, file_stem: &str, bytes: &[u8]) -> Option<String> {
        self.inner.save_internal_artifact(file_stem, bytes)
    }

    fn emit_diagnostic(&self, diagnostic: CompilerDiagnostic) {
        self.inner.emit_diagnostic(diagnostic);
    }

    fn dependency_index(&self) -> wado_compiler::DependencyIndex {
        self.inner.dependency_index()
    }

    fn serves_core(&self) -> bool {
        self.inner.serves_core()
    }

    fn module_dir(&self, path: &str) -> wado_compiler::ModuleDir {
        self.inner.module_dir(path)
    }

    fn package_index(&self, root: &str) -> wado_compiler::DependencyIndex {
        self.inner.package_index(root)
    }

    fn unpackaged_index(&self) -> wado_compiler::DependencyIndex {
        self.inner.unpackaged_index()
    }

    fn env_var(&self, name: &str) -> Option<String> {
        self.inner.env_var(name)
    }

    fn stdlib_module_read(&self, import_path: &str) {
        self.inner.stdlib_module_read(import_path);
    }

    fn run_generator(
        &self,
        component_wasm: &[u8],
        request: GeneratorRequest,
    ) -> impl Future<Output = Result<GeneratorResponse, GeneratorRunnerError>> + Send {
        self.inner.run_generator(component_wasm, request)
    }

    fn probe_generator(
        &self,
        component_wasm: &[u8],
        request: &ProbeRequest,
    ) -> impl Future<Output = Result<Vec<Option<u64>>, GeneratorRunnerError>> + Send {
        self.inner.probe_generator(component_wasm, request)
    }
}

/// The shorthand fields of `module`, by the byte their name starts at, each
/// with the id of the field key there. The binding or the value at that byte
/// has another id.
fn shorthand_keys(sem: &Semantics, module: &ModuleSource) -> IndexMap<usize, AstId> {
    let mut collector = ShorthandKeys::default();
    if let Some(ast) = sem.modules.get(module) {
        for item in &ast.items {
            collector.visit_item(item);
        }
    }
    collector.keys
}

#[derive(Default)]
struct ShorthandKeys {
    keys: IndexMap<usize, AstId>,
}

impl<'ast> AstVisitor<'ast> for ShorthandKeys {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::StructLiteral(literal) = expr {
            for field in literal.fields.iter().filter(|f| f.is_shorthand) {
                self.keys
                    .insert(span_bytes(&field.name_span).start, field.name_id);
            }
        }
        walk_expr(self, expr);
    }

    fn visit_pattern(&mut self, pattern: &'ast Pattern) {
        if let Pattern::Struct { fields, .. } = pattern {
            for field in fields {
                if let Pattern::Ident { span, .. } = &field.pattern
                    && span.start == field.span.start
                {
                    self.keys.insert(span_bytes(&field.span).start, field.id);
                }
            }
        }
        walk_pattern(self, pattern);
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use futures::executor::block_on;

    use super::*;
    use crate::test_support::open_files;

    const ENTRY: &str = "/__entry.wado";

    /// Rename in a package of `files`, loaded as `wado edit` loads one: a
    /// synthetic entry importing each. Answers each edited file's new text.
    fn rename(
        files: &[(&str, &str)],
        target: &RenameTarget<'_>,
        new_name: &str,
    ) -> Result<Vec<(String, String)>, RenameError> {
        let mut entry = String::new();
        for (i, (path, _)) in files.iter().enumerate() {
            writeln!(entry, "use __q{i} from \"{path}\";").expect("a String takes any write");
        }
        let mut all = files.to_vec();
        all.push((ENTRY, &entry));
        let opened = open_files(&all, ENTRY);
        let plan = block_on(
            opened
                .engine
                .rename(&opened.uri, target, new_name, &opened.host),
        )?;
        Ok(plan
            .files
            .iter()
            .map(|f| (f.uri.clone(), f.edited_text()))
            .collect())
    }

    fn at(module: &str, line: usize, column: usize) -> RenameTarget<'_> {
        RenameTarget::Position {
            module,
            line,
            column,
        }
    }

    #[test]
    fn a_local_and_its_shorthand_uses() {
        let a = "struct P { x: i32 }\nfn f() -> i32 {\n    let x = 1;\n    let p = P { x };\n    return x + p.x;\n}\n";
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 3, 9), "n").unwrap();
        assert_eq!(
            out,
            vec![(
                "file:///a.wado".to_string(),
                "struct P { x: i32 }\nfn f() -> i32 {\n    let n = 1;\n    let p = P { x: n };\n    return n + p.x;\n}\n".to_string()
            )]
        );
    }

    #[test]
    fn a_field_its_shorthands_and_its_pattern_keys() {
        let a = "struct P { x: i32 }\nfn f(x: i32) -> P {\n    return P { x };\n}\nfn g(p: P) -> i32 {\n    let { x: a } = p;\n    let P { x } = p;\n    return a + x + p.x;\n}\n";
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 1, 12), "y").unwrap();
        assert_eq!(
            out[0].1,
            "struct P { y: i32 }\nfn f(x: i32) -> P {\n    return P { y: x };\n}\nfn g(p: P) -> i32 {\n    let { y: a } = p;\n    let P { y: x } = p;\n    return a + x + p.y;\n}\n"
        );
        // The binding a shorthand pattern declares keeps the field's name.
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 7, 13), "v").unwrap();
        assert_eq!(
            out[0].1,
            "struct P { x: i32 }\nfn f(x: i32) -> P {\n    return P { x };\n}\nfn g(p: P) -> i32 {\n    let { x: a } = p;\n    let P { x: v } = p;\n    return a + v + p.x;\n}\n"
        );
    }

    #[test]
    fn a_trait_method_with_every_impl_and_call() {
        let a = "trait T { fn go(&self) -> i32; }\nstruct A {}\nstruct B {}\nimpl T for A { fn go(&self) -> i32 { return 1; } }\nimpl T for B { fn go(&self) -> i32 { return 2; } }\nfn run<U: T>(u: &U) -> i32 { return u.go(); }\nfn both() -> i32 { return A {}.go() + run(&B {}); }\n";
        // From one impl's member: the trait and the other impl follow.
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 5, 19), "step").unwrap();
        assert_eq!(out[0].1, a.replace("go(", "step("));
    }

    #[test]
    fn an_imported_function_across_files() {
        let b = "pub fn helper() -> i32 { return 1; }\n";
        let a = "use { helper, helper as h } from \"./b.wado\";\nuse bb from \"./b.wado\";\nfn f() -> i32 { return helper() + h() + bb::helper(); }\n";
        let out = rename(
            &[("./a.wado", a), ("./b.wado", b)],
            &RenameTarget::Symbol(
                &wado_compiler::symbol_notation::parse("./b.wado#helper").unwrap(),
            ),
            "assist",
        )
        .unwrap();
        assert_eq!(
            out,
            vec![
                (
                    "file:///a.wado".to_string(),
                    "use { assist, assist as h } from \"./b.wado\";\nuse bb from \"./b.wado\";\nfn f() -> i32 { return assist() + h() + bb::assist(); }\n".to_string()
                ),
                (
                    "file:///b.wado".to_string(),
                    "pub fn assist() -> i32 { return 1; }\n".to_string()
                ),
            ]
        );
    }

    #[test]
    fn an_enum_case_in_paths_and_patterns() {
        let a = "enum Shape { Dot, Box }\nfn f(s: Shape) -> i32 {\n    return match s { _::Dot => 1, Shape::Box => 2 };\n}\nfn g() -> i32 { return f(Shape::Dot); }\n";
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 1, 14), "Point").unwrap();
        assert_eq!(out[0].1, a.replace("Dot", "Point"));
    }

    #[test]
    fn an_interface_operation_with_its_handler() {
        let a = "interface Tick { fn tick() -> i32; }\nstruct H {}\nimpl Tick for H { fn tick(&mut self) -> i32 { resume 1 } }\nfn f() -> i32 {\n    let mut h = H {};\n    with Tick => &mut h do { return Tick::tick(); }\n}\n";
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 1, 21), "step").unwrap();
        assert_eq!(out[0].1, a.replace("tick(", "step("));
    }

    #[test]
    fn a_position_after_multibyte_text() {
        let a = "fn f() -> String {\n    let u = \"üé\"; let s = u;\n    return s;\n}\n";
        // `s` sits after two two-byte characters: byte column 25.
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 2, 25), "t").unwrap();
        assert_eq!(
            out[0].1,
            "fn f() -> String {\n    let u = \"üé\"; let t = u;\n    return t;\n}\n"
        );
    }

    #[test]
    fn a_name_that_would_capture_another_is_refused() {
        let a = "global b: i32 = 1;\nfn f() -> i32 {\n    let a = 2;\n    return a + b;\n}\n";
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 3, 9), "b").unwrap_err();
        assert!(matches!(err, RenameError::ChangesMeaning { .. }), "{err}");
    }

    #[test]
    fn a_name_that_breaks_the_source_is_refused() {
        let a = "fn f() -> i32 {\n    let a = 1;\n    let b = 2;\n    return a + b;\n}\n";
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 2, 9), "b").unwrap_err();
        assert!(matches!(err, RenameError::Breaks { .. }), "{err}");
    }

    #[test]
    fn a_member_of_a_stdlib_trait_is_refused() {
        let a = "struct P {}\nimpl Display for P {\n    fn fmt(&self, f: &mut Formatter) { f.write_str(\"p\"); }\n}\n";
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 3, 8), "show").unwrap_err();
        assert!(matches!(err, RenameError::OutsidePackage { .. }), "{err}");
    }

    #[test]
    fn a_name_through_an_alias_is_not_the_declaration() {
        let b = "pub fn helper() -> i32 { return 1; }\n";
        let a = "use { helper as h } from \"./b.wado\";\nfn f() -> i32 { return h(); }\n";
        let err = rename(
            &[("./a.wado", a), ("./b.wado", b)],
            &at("./a.wado", 2, 24),
            "k",
        )
        .unwrap_err();
        assert_eq!(err, RenameError::NoSymbol);
    }

    #[test]
    fn a_name_must_be_an_identifier_and_new() {
        let a = "fn f() -> i32 {\n    let a = 1;\n    return a;\n}\n";
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 2, 9), "1a").unwrap_err();
        assert!(matches!(err, RenameError::InvalidName { .. }), "{err}");
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 2, 9), "a").unwrap_err();
        assert_eq!(err, RenameError::SameName);
    }

    #[test]
    fn an_analysis_with_errors_is_refused() {
        let a = "fn f() -> i32 {\n    let a = 1;\n    return a + missing;\n}\n";
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 2, 9), "n").unwrap_err();
        assert!(matches!(err, RenameError::Incomplete { .. }), "{err}");
    }
}
