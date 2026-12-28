//! Rename, powered by `wado_compiler::semantics`.
//!
//! A rename edits every occurrence of one declaration's name, and of the
//! declarations that must share it ([`Semantics::member_family`]): their
//! declaration sites and every reference the analysis recorded. It runs only
//! over an analysis without errors, since an error can hide a reference.
//!
//! An alias or a namespace a `use` gives (`foo as bar`, `use ns from "…"`) is a
//! name of its own, spelled by the module writing it and, where it is
//! re-exported, by those importing it. Renaming it leaves the declaration
//! alone ([`Semantics::given_name`]).
//!
//! An occurrence is edited where its text spells the name, or a path ending in
//! it. A reference through an alias, or through `Self`, names the declaration
//! without spelling it and is left alone. A shorthand field names a
//! field and a binding at once, so it is expanded: `{ x }` becomes `{ new: x }`
//! when the field is renamed and `{ x: new }` when the binding is.
//!
//! The edit is then checked by analyzing the edited sources ([`verify`]): they
//! must analyze without error, and the renamed declarations' occurrences must
//! be exactly the old ones, moved by the edit. A name the new one captures, or
//! one that shadows it, fails that check, so a rename that succeeds changes
//! the meaning of no name.
//!
//! A name can also show outside the source: in what a format serializes, in
//! `${…:?}` and `${…}` output, and in what the component exports. The plan
//! notes each such name the rename changes ([`RenameNotice`]). A field or case
//! can keep its wire name instead, through the `#[wire(name)]` the rename then
//! adds ([`WireNames::Keep`]).

use std::collections::BTreeSet;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use indexmap::IndexMap;
use wado_compiler::ast::{
    AstId, AstIdSpace, AstVisitor, Attribute, EnumCase, EnumDecl, Expr, FlagsDecl, FlagsVariant,
    Function, GlobalDecl, InterfaceDecl, Item, Module, NamePolicy, Pattern, StructDecl,
    StructField, UseItem, VariantCase, VariantDecl, walk_expr, walk_function, walk_item,
    walk_pattern,
};
use wado_compiler::attribute;
use wado_compiler::lexer::is_valid_ident;
use wado_compiler::module_source::ModuleSource;
use wado_compiler::remote::Integrity;
use wado_compiler::semantics::{Cursor, Semantics};
use wado_compiler::symbol::SymbolKind;
use wado_compiler::symbol_notation::SymbolNotation;
use wado_compiler::token::Span;
use wado_compiler::{
    CompilerHost, Diagnostic as CompilerDiagnostic, GeneratorRequest, GeneratorResponse,
    GeneratorRunnerError, ProbeRequest, SourceError, SourceReader, SymbolResolveError,
};

use crate::text::byte_line_column;

mod markdown;

pub use markdown::{Carry, MarkdownLeft, MarkdownNotice};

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
    /// What the rename changes beyond the source.
    pub notices: Vec<RenameNotice>,
    /// The package's Markdown the rename leaves as it is: the `wado` blocks
    /// left spelling the old name, and the files it cannot read
    /// ([`RenamePlan::carry_into_markdown`]).
    pub markdown: Vec<MarkdownNotice>,
}

/// What a renamed member's wire name does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireNames {
    /// It follows the new name.
    Follow,
    /// It stays the old one: the rename adds `#[wire(name = "…")]` where the
    /// member admits one.
    Keep,
}

/// A name the program shows outside its source that the rename changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameNotice {
    /// The renamed declaration, as `Type` or `Type::member`.
    pub declaration: String,
    pub change: NameChange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameChange {
    /// A format that serializes the member writes `new` where it wrote `old`.
    /// `keepable`: a `#[wire(name)]` can keep `old`, as [`WireNames::Keep`]
    /// does.
    WireName {
        old: String,
        new: String,
        keepable: bool,
    },
    /// `${…:?}` spells the new name.
    Inspect,
    /// `${…}` prints the new name: an enum case.
    Display,
    /// The component exports it under the new name.
    Export,
    /// `-D` sets the `#[param]` global under the new name.
    BuildParam,
    /// A library that leaves the effect unhandled imports it under the new
    /// name.
    Import,
}

impl fmt::Display for RenameNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let declaration = &self.declaration;
        match &self.change {
            NameChange::WireName { old, new, .. } => {
                write!(f, "`{declaration}` serializes as `{new}`, not `{old}`")
            }
            NameChange::Inspect => write!(f, "`${{…:?}}` spells `{declaration}` by its new name"),
            NameChange::Display => write!(f, "`${{…}}` prints `{declaration}` by its new name"),
            NameChange::Export => {
                write!(f, "the component exports `{declaration}` by its new name")
            }
            NameChange::BuildParam => {
                write!(f, "`-D` sets `{declaration}` by its new name")
            }
            NameChange::Import => write!(
                f,
                "a library that leaves the effect unhandled imports `{declaration}` by its new name"
            ),
        }
    }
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
    /// The declaration is in a `#![generated]` module, whose generator would
    /// write the old name back.
    Generated { module: String },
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
            Self::Generated { module } => {
                write!(
                    f,
                    "`{module}` is generated, and its generator names what it declares"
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
    /// Whether it spells the renamed name, rather than an alias of it.
    spells: bool,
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
    notices: Vec<RenameNotice>,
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
            notices: self.notices,
            markdown: Vec::new(),
        }
    }
}

/// What a rename at `cursor` renames: the alias or namespace a `use` gives,
/// where the name there spells one, else the declaration it names.
fn renamed_by(sem: &Semantics, cursor: &Cursor<'_>) -> Option<AstId> {
    sem.given_name(cursor.key()).or_else(|| cursor.def_key())
}

/// Whether `def` is the alias or namespace a `use` gives, a name of its own
/// that declares nothing.
fn is_given(sem: &Semantics, def: AstId) -> bool {
    sem.given_name(def) == Some(def)
}

/// Where `def` writes its own name.
fn name_span(sem: &Semantics, def: AstId) -> Option<Span> {
    if is_given(sem, def) {
        sem.span_of_id(def)
    } else {
        sem.name_span_of(def)
    }
}

/// The name `target` names in `sem`: a declaration, or the alias or namespace
/// a `use` gives. `text_of` answers a module's text.
pub(crate) fn target_def(
    sem: &Semantics,
    target: &RenameTarget<'_>,
    text_of: impl Fn(&ModuleSource) -> Option<String>,
) -> Result<AstId, RenameError> {
    match target {
        RenameTarget::Symbol(notation) => match sem.resolve_symbol_notation(notation) {
            // A free name a re-export gives is that alias's, not the
            // declaration's it reaches.
            Ok(def) => Ok(notation
                .receiver
                .is_none()
                .then(|| sem.resolve_notation_module(&notation.module))
                .flatten()
                .and_then(|module| sem.exported_given_name(&module, &notation.member))
                .unwrap_or(def.ast_id)),
            Err(SymbolResolveError::ModuleNotLoaded) => Err(RenameError::ModuleNotFound {
                module: notation.module.clone(),
            }),
            Err(SymbolResolveError::SymbolNotFound) => {
                let module = sem
                    .resolve_notation_module(&notation.module)
                    .expect("the notation's module resolved, or it would not be loaded");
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
            let Some(source) = sem
                .resolve_notation_module(module)
                .filter(|source| sem.modules.contains_key(source))
            else {
                return Err(RenameError::ModuleNotFound {
                    module: (*module).to_string(),
                });
            };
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
            name_at(sem, &source, &text, *line, codepoint_column, text_of)
                .map(|(def, _)| def)
                .ok_or(RenameError::NoSymbol)
        }
    }
}

/// What a rename at the 1-based `line` and codepoint `column` of `module`,
/// whose text is `text`, renames, and the bytes there spelling its name. `None`
/// where nothing there spells one: not on a name, or on `Self`, which renaming
/// the declaration it reaches is not what was pointed at.
pub(crate) fn name_at(
    sem: &Semantics,
    module: &ModuleSource,
    text: &str,
    line: usize,
    column: usize,
    text_of: impl Fn(&ModuleSource) -> Option<String>,
) -> Option<(AstId, Range<usize>)> {
    let cursor = sem.cursor_at(module, line, column)?;
    let def = renamed_by(sem, &cursor)?;
    let old = old_name(sem, def, &text_of)?;
    // On a declaration the cursor's node is the whole declaration, so only its
    // name names it.
    let span = if cursor.key() == def {
        name_span(sem, def).filter(|name| name.contains(line, column))
    } else {
        cursor.span()
    }?;
    let name = spelled_at(text, &span_bytes(&span), &old)?;
    Some((def, name))
}

/// Whether every declaration renaming `def` renames lies in the entry's
/// package, which alone a rename edits.
pub(crate) fn within_package(sem: &Semantics, def: AstId) -> bool {
    sem.name_family(def).into_iter().all(|member| {
        sem.module_of_id(member)
            .is_some_and(ModuleSource::is_entry_package)
    })
}

/// The edits renaming `def` to `new_name` makes, unchecked.
pub(crate) fn draft(
    sem: &Semantics,
    def: AstId,
    new_name: &str,
    wire: WireNames,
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
    let declaring = sem
        .module_of_id(def)
        .expect("a declaration with a name is in a loaded module");
    if sem.modules[declaring].has_generated() {
        return Err(RenameError::Generated {
            module: declaring.to_string(),
        });
    }
    let occurrences = occurrences(sem, def);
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
    let published = published_sites(sem);
    let mut republished = false;
    for occurrence in occurrences.iter().filter(|o| o.spells) {
        let text = &texts[&occurrence.module];
        let Some(name) = spelled_at(text, &(occurrence.start..occurrence.end), &old_name) else {
            continue;
        };
        declared |= occurrence.id == def;
        republished |= published.contains(&occurrence.id);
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
    let mut notices = Vec::new();
    let module = sem
        .module_of_id(def)
        .expect("a declaration the draft edits lies in a module");
    if let Some(declared) = Declared::find(&sem.modules[module], def) {
        let Exposure {
            declaration,
            wire: wire_change,
            shown,
        } = declared.exposure(&old_name, new_name);
        let wire_change = match (wire, wire_change, declared.wire_anchor()) {
            (WireNames::Keep, Some(NameChange::WireName { old, .. }), Some(at)) => {
                keep_wire_name(&mut edits, module, &texts[module], at, &old);
                None
            }
            (_, change, _) => change,
        };
        notices.extend(
            wire_change
                .into_iter()
                .chain(shown)
                .map(|change| RenameNotice {
                    declaration: declaration.clone(),
                    change,
                }),
        );
    }
    if republished && !notices.iter().any(|n| n.change == NameChange::Export) {
        notices.push(RenameNotice {
            declaration: old_name.clone(),
            change: NameChange::Export,
        });
    }
    Ok(Draft {
        def,
        old_name,
        new_name: new_name.to_string(),
        occurrences,
        texts,
        edits,
        notices,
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
        let (line, column) = byte_line_column(&texts[module], start);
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
    let (line, column) = byte_line_column(&texts[&declaration.module], draft.moved(declaration));
    let renamed_def = renamed
        .cursor_at(&declaration.module, line, column)
        .and_then(|cursor| renamed_by(renamed, &cursor));
    let actual: IndexMap<(String, usize), String> = renamed_def
        .map(|def| occurrences(renamed, def))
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

/// The declaration and reference sites of what renaming `def` renames.
fn occurrences(sem: &Semantics, def: AstId) -> Vec<Occurrence> {
    let given = is_given(sem, def).then_some(def);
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
            spells: sem.given_name(id) == given,
        });
    };
    if given.is_some() {
        for site in sem.sites_of_given_name(def) {
            push(site, sem.span_of_id(site));
        }
        return out;
    }
    for def in sem.name_family(def) {
        push(def, declaration_span(sem, def));
        for use_id in sem.references_to(def) {
            push(use_id, sem.span_of_id(use_id));
        }
    }
    out
}

/// The specifiers of each `export use` that spell the name the component
/// exports.
fn published_sites(sem: &Semantics) -> BTreeSet<AstId> {
    sem.modules
        .values()
        .flat_map(Module::use_decls)
        .filter(|decl| decl.is_export)
        .flat_map(|decl| &decl.items)
        .filter_map(|item| match item {
            UseItem::Simple { id, alias, .. } => Some(alias.as_ref().map_or(*id, |alias| alias.id)),
            UseItem::InterfaceFunctions { .. } | UseItem::Namespace(_) | UseItem::Wildcard => None,
        })
        .collect()
}

fn declaration_span(sem: &Semantics, def: AstId) -> Option<Span> {
    sem.name_span_of(def)
        .or_else(|| sem.symbol_at(def).and_then(|s| s.span))
}

/// The name `def` is declared under, as its declaration spells it. `None` where
/// it has none that could be another.
fn old_name(
    sem: &Semantics,
    def: AstId,
    text_of: &impl Fn(&ModuleSource) -> Option<String>,
) -> Option<String> {
    let span = name_span(sem, def)?;
    let text = text_of(sem.module_of_id(def)?)?;
    let name = text.get(span_bytes(&span))?;
    // A receiver has no other name to take; a field called `self` has.
    let receiver = name == "self"
        && matches!(
            sem.symbol_at(def).map(|symbol| &symbol.kind),
            Some(SymbolKind::Variable(_))
        );
    (is_valid_ident(name) && !receiver).then(|| name.to_string())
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

/// A host that reads `files` in place of what `inner` holds there, and
/// delegates everything else. A path the loader asks for is looked up by its
/// key: the path itself, or what [`Overlay::keyed`] makes of it.
pub(crate) struct Overlay<'a, H> {
    inner: &'a H,
    files: IndexMap<String, Vec<u8>>,
    key: fn(&H, &str) -> String,
}

impl<'a, H> Overlay<'a, H> {
    /// `files` keyed by the path the loader asks for.
    pub(crate) fn new(inner: &'a H, files: IndexMap<String, Vec<u8>>) -> Self {
        Self::keyed(inner, files, |_, path| path.to_string())
    }

    /// `files` keyed by what `key` makes of the path the loader asks for, for
    /// files known by another spelling of their path.
    pub(crate) fn keyed(
        inner: &'a H,
        files: IndexMap<String, Vec<u8>>,
        key: fn(&H, &str) -> String,
    ) -> Self {
        Self { inner, files, key }
    }

    fn get(&self, path: &str) -> Option<&Vec<u8>> {
        self.files.get(&(self.key)(self.inner, path))
    }

    fn prefix(&self, path: &str, extent: Option<u64>) -> Option<Vec<u8>> {
        let bytes = self.get(path)?;
        let len = extent.map_or(bytes.len(), |n| {
            usize::try_from(n).unwrap_or(usize::MAX).min(bytes.len())
        });
        Some(bytes[..len].to_vec())
    }
}

#[deny(clippy::missing_trait_methods)]
impl<H: CompilerHost> CompilerHost for Overlay<'_, H> {
    async fn load_source(&self, path: &str) -> Result<Vec<u8>, SourceError> {
        match self.get(path) {
            Some(bytes) => Ok(bytes.clone()),
            None => self.inner.load_source(path).await,
        }
    }

    async fn source_exists(&self, path: &str) -> bool {
        self.get(path).is_some() || self.inner.source_exists(path).await
    }

    async fn open_source(
        &self,
        path: &str,
        integrity: Option<Integrity>,
    ) -> Result<Arc<dyn SourceReader>, SourceError> {
        match self.get(path) {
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

    fn phase_starting(&self) {
        self.inner.phase_starting();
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

/// A declaration that shows its name outside the source, with what holds it.
enum Declared<'a> {
    /// A struct, enum, variant, flags or newtype.
    Type {
        name: &'a str,
        is_export: bool,
        attrs: &'a [Attribute],
    },
    Field(&'a StructDecl, &'a StructField),
    EnumCase(&'a EnumDecl, &'a EnumCase),
    VariantCase(&'a VariantDecl, &'a VariantCase),
    FlagsMember(&'a FlagsDecl, &'a FlagsVariant),
    Function(&'a Function),
    /// A parameter, by the function that declares it.
    Param(&'a Function),
    Global(&'a GlobalDecl),
    /// An effect, one of its operations, or one of an operation's parameters.
    Effect {
        effect: &'a InterfaceDecl,
        member: EffectMember<'a>,
    },
}

enum EffectMember<'a> {
    Effect,
    Operation,
    /// A parameter, by the operation that declares it.
    Param(&'a Function),
}

/// The names a declaration shows outside the source that a rename changes.
struct Exposure {
    declaration: String,
    wire: Option<NameChange>,
    shown: Vec<NameChange>,
}

impl<'a> Declared<'a> {
    /// The declaration `def` is in `module`, where it is one of these.
    fn find(module: &'a Module, def: AstId) -> Option<Self> {
        let mut finder = FindDeclared { def, found: None };
        for item in &module.items {
            finder.visit_item(item);
        }
        finder.found
    }

    fn of_item(item: &'a Item, def: AstId) -> Option<Self> {
        let ty = |name: &'a String, is_export: bool, attrs: &'a [Attribute]| Self::Type {
            name,
            is_export,
            attrs,
        };
        match item {
            Item::Struct(s) if s.id == def => Some(ty(&s.name, s.is_export, &s.attrs)),
            Item::Struct(s) => s
                .fields
                .iter()
                .find(|f| f.id == def)
                .map(|f| Self::Field(s, f)),
            Item::Enum(e) if e.id == def => Some(ty(&e.name, e.is_export, &e.attrs)),
            Item::Enum(e) => e
                .cases
                .iter()
                .find(|c| c.id == def)
                .map(|c| Self::EnumCase(e, c)),
            Item::Variant(v) if v.id == def => Some(ty(&v.name, v.is_export, &v.attrs)),
            Item::Variant(v) => v
                .cases
                .iter()
                .find(|c| c.id == def)
                .map(|c| Self::VariantCase(v, c)),
            Item::Flags(f) if f.id == def => Some(ty(
                &f.name,
                f.is_export,
                f.attributes.as_deref().unwrap_or_default(),
            )),
            Item::Flags(f) => f
                .flags
                .iter()
                .find(|m| m.id == def)
                .map(|m| Self::FlagsMember(f, m)),
            Item::Newtype(n) if n.id == def => Some(ty(&n.name, n.is_export, &n.attrs)),
            Item::Global(g) if g.id == def => Some(Self::Global(g)),
            Item::Interface(effect) => {
                let member = if effect.id == def {
                    EffectMember::Effect
                } else {
                    effect.methods.iter().find_map(|op| {
                        if op.id == def {
                            Some(EffectMember::Operation)
                        } else {
                            (op.params.iter().any(|p| p.id == def))
                                .then_some(EffectMember::Param(op))
                        }
                    })?
                };
                Some(Self::Effect { effect, member })
            }
            Item::Use(_)
            | Item::Function(_)
            | Item::Newtype(_)
            | Item::Global(_)
            | Item::Impl(_)
            | Item::Trait(_)
            | Item::TupleTypeDecl(_)
            | Item::BuiltinTypeDecl(_)
            | Item::Resource(_)
            | Item::World(_)
            | Item::Test(_)
            | Item::Error(_) => None,
        }
    }

    /// Where a `#[wire(name)]` goes: the start of the member, past its
    /// attributes. `None` for a declaration that takes none.
    fn wire_anchor(&self) -> Option<usize> {
        let span = match self {
            Self::Field(_, f) => &f.span,
            Self::EnumCase(_, c) => &c.span,
            Self::VariantCase(_, c) => &c.span,
            Self::Type { .. }
            | Self::FlagsMember(..)
            | Self::Function(_)
            | Self::Param(..)
            | Self::Global(_)
            | Self::Effect { .. } => return None,
        };
        Some(span_bytes(span).start)
    }

    /// What renaming the declaration from `old` to `new` changes beyond the
    /// source.
    fn exposure(&self, old: &str, new: &str) -> Exposure {
        let has = |attrs: &[Attribute], name: &str| attrs.iter().any(|a| a.name == name);
        let is_cm_named = |attrs: &[Attribute]| has(attrs, attribute::CM);
        // A function the component exports under its own name, its
        // parameters' included: a world export names its own.
        let exports =
            |f: &Function| f.is_export && f.export_targets.is_empty() && !is_cm_named(&f.attrs);
        // A member: its owner's name and export, its own attributes, and the
        // owner's wire name policy.
        let member = |owner: &str, owner_export: bool, attrs: &[Attribute], policy| {
            (
                format!("{owner}::{old}"),
                owner_export && !is_cm_named(attrs),
                attribute::wire_name_override(attrs)
                    .is_none()
                    .then_some(policy),
            )
        };
        let (declaration, exported, wire_policy) = match self {
            Self::Type {
                name,
                is_export,
                attrs,
            } => ((*name).to_string(), *is_export && !is_cm_named(attrs), None),
            Self::Field(s, f) => member(
                &s.name,
                s.is_export,
                &f.attrs,
                attribute::wire_name_policy(&s.attrs),
            ),
            Self::EnumCase(e, c) => member(
                &e.name,
                e.is_export,
                &c.attrs,
                attribute::wire_name_policy(&e.attrs),
            ),
            Self::VariantCase(v, c) => member(
                &v.name,
                v.is_export,
                &c.attrs,
                attribute::wire_name_policy(&v.attrs),
            ),
            Self::FlagsMember(f, m) => member(
                &f.name,
                f.is_export,
                &m.attrs,
                f.attributes
                    .as_deref()
                    .and_then(attribute::wire_name_policy),
            ),
            Self::Function(f) => (old.to_string(), exports(f), None),
            Self::Param(f) => (
                format!("{}({old})", f.name),
                exports(f) && !has(&f.attrs, attribute::CM_PARAMS),
                None,
            ),
            Self::Global(_) => (old.to_string(), false, None),
            Self::Effect { effect, member } => {
                let declaration = match member {
                    EffectMember::Effect => old.to_string(),
                    EffectMember::Operation => format!("{}::{old}", effect.name),
                    EffectMember::Param(op) => format!("{}::{}({old})", effect.name, op.name),
                };
                (declaration, false, None)
            }
        };
        let wire = wire_policy.and_then(|policy| {
            let old = NamePolicy::wire_name(None, policy, old);
            let new = NamePolicy::wire_name(None, policy, new);
            (old != new).then(|| NameChange::WireName {
                old,
                new,
                keepable: self.wire_anchor().is_some(),
            })
        });
        let mut shown = Vec::new();
        if matches!(
            self,
            Self::Type { .. }
                | Self::Field(..)
                | Self::EnumCase(..)
                | Self::VariantCase(..)
                | Self::FlagsMember(..)
        ) {
            shown.push(NameChange::Inspect);
        }
        if matches!(self, Self::EnumCase(..)) {
            shown.push(NameChange::Display);
        }
        if exported {
            shown.push(NameChange::Export);
        }
        if let Self::Global(g) = self
            && let Some(param) = g.attributes.iter().find(|a| a.name == attribute::PARAM)
            && param.kv_value("name").is_none()
        {
            shown.push(NameChange::BuildParam);
        }
        if let Self::Effect { effect, .. } = self
            && effect.is_guest_effect()
        {
            shown.push(NameChange::Import);
        }
        Exposure {
            declaration,
            wire,
            shown,
        }
    }
}

struct FindDeclared<'a> {
    def: AstId,
    found: Option<Declared<'a>>,
}

impl<'a> AstVisitor<'a> for FindDeclared<'a> {
    fn visit_item(&mut self, item: &'a Item) {
        if self.found.is_none() {
            self.found = Declared::of_item(item, self.def);
        }
        walk_item(self, item);
    }

    fn visit_function(&mut self, function: &'a Function) {
        // An operation is a function too, but `of_item` has found it with its
        // effect.
        if self.found.is_none() {
            if function.id == self.def {
                self.found = Some(Declared::Function(function));
            } else if function.params.iter().any(|p| p.id == self.def) {
                self.found = Some(Declared::Param(function));
            }
        }
        walk_function(self, function);
    }
}

/// Adds `#[wire(name = "old")]` to the member starting at byte `at` of `text`:
/// on a line of its own where the member starts its line, else before it.
fn keep_wire_name(
    edits: &mut IndexMap<ModuleSource, Vec<PlannedEdit>>,
    module: &ModuleSource,
    text: &str,
    at: usize,
    old: &str,
) {
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let indent = &text[line_start..at];
    let attribute = format!("#[wire(name = \"{old}\")]");
    let inserted = if indent.trim().is_empty() {
        format!("{attribute}\n{indent}")
    } else {
        format!("{attribute} ")
    };
    let list = edits.entry(module.clone()).or_default();
    // A member that starts with its name: one edit writes both.
    if let Some(planned) = list.iter_mut().find(|planned| planned.edit.start == at) {
        planned.edit.new_text.insert_str(0, &inserted);
        planned.name_at += inserted.len();
    } else {
        let index = list.partition_point(|planned| planned.edit.start < at);
        list.insert(
            index,
            PlannedEdit {
                edit: RenameEdit {
                    start: at,
                    end: at,
                    new_text: inserted,
                },
                name_at: 0,
            },
        );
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
        let plan = plan(files, target, new_name, WireNames::Follow)?;
        Ok(plan
            .files
            .iter()
            .map(|f| (f.uri.clone(), f.edited_text()))
            .collect())
    }

    fn plan(
        files: &[(&str, &str)],
        target: &RenameTarget<'_>,
        new_name: &str,
        wire: WireNames,
    ) -> Result<RenamePlan, RenameError> {
        let mut entry = String::new();
        for (i, (path, _)) in files.iter().enumerate() {
            writeln!(entry, "use __q{i} from \"{path}\";").expect("a String takes any write");
        }
        let mut all = files.to_vec();
        all.push((ENTRY, &entry));
        let opened = open_files(&all, ENTRY);
        block_on(
            opened
                .engine
                .rename(&opened.uri, target, new_name, wire, &opened.host),
        )
    }

    fn changes(plan: &RenamePlan) -> Vec<NameChange> {
        plan.notices.iter().map(|n| n.change.clone()).collect()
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

    /// Rename the declaration `old` names, once from each place that spells it.
    /// Every rename must reach all of them, and nothing else: `files` spell
    /// `old` for that declaration alone.
    fn renames_everywhere(files: &[(&str, &str)], old: &str) {
        let new = "renamed";
        let mut expected: Vec<(String, String)> = files
            .iter()
            .filter(|(_, text)| text.contains(old))
            .map(|(path, text)| {
                let path = path.trim_start_matches('.');
                (format!("file://{path}"), text.replace(old, new))
            })
            .collect();
        assert!(!expected.is_empty(), "no file spells `{old}`");
        expected.sort();
        for (path, text) in files {
            for (start, _) in text.match_indices(old) {
                let (line, column) = byte_line_column(text, start);
                let mut out = rename(files, &at(path, line, column), new)
                    .unwrap_or_else(|e| panic!("`{old}` from {path}:{line}:{column}: {e}"));
                out.sort();
                assert_eq!(out, expected, "`{old}` from {path}:{line}:{column}");
            }
        }
    }

    #[test]
    fn every_type_declaration() {
        let a = "pub struct Dot { pub x: i32 }
pub variant Shape { Round(i32), Blank }
pub enum Hue { Red, Green }
pub flags Perms { Read, Write }
pub type Metres = f64;
impl Dot { pub fn make() -> Dot { return Dot { x: 1 }; } }
pub fn shape(s: &Shape) -> i32 { return match s { Shape::Round(n) => *n, _ => 0 }; }
pub fn hue() -> Hue { return Hue::Red; }
pub fn perms() -> Perms { return Perms::Read | Perms::none(); }
pub fn metres(m: Metres) -> List<Metres> { return [m, 1.0 as Metres]; }
pub fn inner() -> i32 {
    struct Local { n: i32 }
    let l = Local { n: 1 };
    return l.n;
}
";
        let b = "use { Dot, Shape, Hue, Perms, Metres } from \"./a.wado\";
use ns from \"./a.wado\";
pub fn dot(d: &Dot) -> ns::Dot { return ns::Dot { x: d.x }; }
pub fn shape() -> Shape { return ns::Shape::Blank; }
pub fn blank(s: &Shape) -> bool { return s matches { ns::Shape::Blank }; }
pub fn made() -> i32 { return Dot::make().x + ns::Dot::make().x; }
pub fn dots(ds: [..Dot]) -> i32 { return ds.len(); }
pub fn hue(h: Hue) -> bool { return h == ns::Hue::Green; }
pub fn perms(p: &Perms) -> ns::Perms { return *p; }
pub fn metres() -> Metres { return 2.0; }
";
        let files = [("./a.wado", a), ("./b.wado", b)];
        for old in ["Dot", "Shape", "Hue", "Perms", "Metres"] {
            renames_everywhere(&files, old);
        }
        renames_everywhere(&[("./a.wado", a)], "Local");
    }

    #[test]
    fn a_resource_with_its_methods() {
        let a = "#[cm(\"example:ui/target\", linearity = \"unrestricted\", repr = \"externref\", classes = \"0..=1\")]
pub resource Target {
    #[cm(\"example:ui/target#id\")]
    fn number(&self) -> i32;
}
#[cm(\"example:ui/widget\", linearity = \"unrestricted\", repr = \"externref\", classes = \"1..=1\")]
pub resource Widget extends Target {
    #[cm(\"example:ui/widget#size\")]
    fn width(&self) -> i32;
}
pub fn size(w: Widget) -> i32 with (Target, Widget) { return w.width() + w.number(); }
pub fn part(t: Target) -> bool { return t matches { _: Widget }; }
";
        let b = "use { Target, Widget } from \"./a.wado\";
use ns from \"./a.wado\";
pub fn both(t: Target, w: ns::Widget) -> i32 with (Target, Widget) { return t.number() + w.width(); }
pub struct Held { pub it: ns::Target, pub other: Option<Widget> }
";
        for old in ["Target", "Widget", "number", "width"] {
            renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], old);
        }
    }

    #[test]
    fn a_generic_type_through_every_turbofish() {
        let a = "pub struct Cell<T> { pub held: T }
pub variant Choice<T> { One(T), Nothing }
pub trait Make with () { fn make() -> Self; }
impl<T> Cell<T> {
    pub fn new(held: T) -> Cell<T> { return Cell { held }; }
    pub fn get(&self) -> T { return self.held; }
}
impl Make for i32 { fn make() -> i32 { return 1; } }
impl Make for Cell<i32> { fn make() -> Cell<i32> { return Cell::<i32>::new(Make::<Self = i32>::make()); } }
pub fn cells() -> i32 {
    let a = Cell::<i32> { held: 1 };
    let b = Cell::new(2);
    let c = Make::<Self = Cell<i32>>::make();
    return Cell::get(&a) + Cell::<i32>::get(&b) + c.get();
}
pub fn choices() -> List<Choice<i32>> {
    return [Choice::<i32>::One(1), Choice::One::<i32>(2), Choice::<i32>::Nothing, Choice::Nothing];
}
";
        let b = "use { Make } from \"./a.wado\";
use ns from \"./a.wado\";
pub fn cells() -> i32 {
    let a = ns::Cell::<i32> { held: 1 };
    let b = ns::Cell::<i32>::new(2);
    return a.get() + ns::Cell::new(3).get() + b.get() + ns::Make::<Self = i32>::make();
}
pub fn choice() -> ns::Choice<i32> { return ns::Choice::<i32>::One(1); }
";
        for old in ["Cell", "Choice", "Make", "new", "One", "Nothing"] {
            renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], old);
        }
    }

    #[test]
    fn every_member_of_a_type() {
        let a = "pub variant Shape { Round(i32), Blank }
pub flags Perms { Read, Write }
pub struct Dot { pub x: i32 }
impl Dot {
    pub const ZERO: i32 = 0;
    pub fn origin() -> Dot { return Dot { x: Dot::ZERO }; }
    pub fn moved(&self, by: i32) -> Dot { return Dot { x: self.x + by }; }
}
pub fn area(s: &Shape) -> i32 {
    if let Round(n) = s { return *n; }
    return match s { Shape::Round(n) => *n, _::Blank => Dot::ZERO };
}
pub fn both() -> Perms { return Perms::Read | Perms::Write; }
";
        let b = "use { Dot, Shape } from \"./a.wado\";
use ns from \"./a.wado\";
pub fn far() -> i32 { return Dot::origin().moved(1).x + ns::Dot::origin().moved(Dot::ZERO).x; }
pub fn round() -> Shape { return Shape::Round(ns::Dot::ZERO); }
pub fn blank() -> Shape { return ns::Shape::Blank; }
pub fn read() -> ns::Perms { return ns::Perms::Read; }
";
        for old in ["Round", "Blank", "Read", "ZERO", "origin", "moved"] {
            renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], old);
        }
    }

    #[test]
    fn every_value_binding() {
        let a = "pub global LIMIT: i32 = 3;
pub fn pick<Item: Eq>(first: Item, other: &Item) -> Item {
    assert first == *other;
    return first;
}
pub fn walk(xs: List<i32>, opt: Option<i32>) -> i32 {
    let mut total = 0;
    for let elem of xs { if elem > LIMIT { total += elem; } }
    for let mut idx = 0; idx < 3; idx += 1 { total += idx; }
    let twice = |arg: i32| arg * 2;
    let bound = match opt { Some(held) => held + 1, null => 0 };
    if let Some(seen) = opt && seen > 1 { total += seen; }
    return twice(total) + bound;
}
pub fn swap<Head, ..Rest: Default>(t: [Head, ..Rest]) -> [..Rest, Head] {
    let made: [..Rest] = [..Rest::default()];
    return [..made, t.0];
}
pub fn blank<Kind: Default>() -> Kind { return Kind::default(); }
pub fn relay<effect Perform>(f: fn() with Perform) with Perform { f(); }
pub fn keep<affine Held>(h: Held) -> Held { return move h; }
";
        let b = "use { LIMIT } from \"./a.wado\";
use ns from \"./a.wado\";
pub fn cap() -> i32 { return LIMIT + ns::LIMIT; }
";
        renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], "LIMIT");
        for old in [
            "Item", "first", "other", "xs", "opt", "total", "elem", "idx", "twice", "arg", "bound",
            "held", "seen", "Head", "Rest", "Kind", "Perform", "Held",
        ] {
            renames_everywhere(&[("./a.wado", a)], old);
        }
    }

    /// Whatever its head says of effects: a head that says nothing still
    /// declares the name where it is written.
    #[test]
    fn a_trait_under_every_head() {
        for head in ["", " with ()", " with _"] {
            let a = format!(
                "pub trait Area{head} {{ fn size(&self) -> i32; }}
pub trait Solid: Area{head} {{ fn mass(&self) -> i32; }}
struct P {{}}
impl Area for P {{ fn size(&self) -> i32 {{ return 1; }} }}
pub fn f<T: Area>(t: &T) -> i32 with _ {{ return t.size(); }}
"
            );
            let b = "use { Area } from \"./a.wado\";
use ns from \"./a.wado\";
struct Q {}
impl ns::Area for Q { fn size(&self) -> i32 { return 2; } }
fn h(q: &Q) -> i32 { return Area::size(q) + ns::Area::size(q); }
pub fn g<T: Area, U: ns::Area>(t: &T, u: &U) -> i32 with _ { return t.size() + u.size(); }
";
            renames_everywhere(&[("./a.wado", &a), ("./b.wado", b)], "Area");
        }
    }

    #[test]
    fn an_associated_type_with_every_binding_and_projection() {
        let a = "pub trait Source with () {
    type Item: Eq;
    fn get(&self) -> Self::Item;
    fn twice(&self) -> [Self::Item, Self::Item] { return [self.get(), self.get()]; }
}
pub trait Wide: Source with () { fn wide(&self) -> List<Self::Item>; }
pub struct A {}
pub struct B<T> { t: T }
impl Source for A {
    type Item = i32;
    fn get(&self) -> Self::Item {
        let one: Self::Item = 1;
        return one;
    }
}
impl<T: Eq> Source for B<T> { type Item = T; fn get(&self) -> T { return self.t; } }
pub fn read<S: Source>(s: &S) -> S::Item { let got: S::Item = s.get(); return got; }
pub fn sum<S: Source<Item = i32>>(s: &S) -> i32 { return s.get() + 1; }
pub fn less<S: Source<Item: Ord>>(s: &S) -> bool { return s.get() < s.get(); }
";
        let b = "use { Source } from \"./a.wado\";
struct C {}
impl Source for C { type Item = bool; fn get(&self) -> Self::Item { return true; } }
pub fn all<S: Source>(s: List<S>) -> List<S::Item> {
    let mut out: List<S::Item> = [];
    for let one of s { out.push(one.get()); }
    return out;
}
";
        renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], "Item");
    }

    #[test]
    fn an_interface_with_its_handlers_and_dispatches() {
        let a = "pub interface Ticker { fn tick() -> i32; }
struct Fixed { at: i32 }
impl Ticker for Fixed { fn tick(&mut self) -> i32 { resume self.at } }
pub fn twice() -> i32 with Ticker { return Ticker::tick() * 2; }
pub fn run() -> i32 {
    let mut fixed = Fixed { at: 1 };
    let mut out = 0;
    with Ticker => &mut fixed do { out = twice(); }
    return out;
}
";
        let b = "use { Ticker } from \"./a.wado\";
use ns from \"./a.wado\";
pub fn once() -> i32 with Ticker { return ns::Ticker::tick(); }
pub fn each(f: fn() -> i32 with Ticker) -> i32 with Ticker { return f(); }
pub trait Beat with Ticker { fn beat(&self) -> i32; fn rest(&self) -> i32; }
";
        renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], "Ticker");
    }

    #[test]
    fn a_function_through_a_namespace() {
        let a = "pub fn double(n: i32) -> i32 { return n * 2; }\n";
        let b = "use ns from \"./a.wado\";
pub fn call() -> i32 { return ns::double(1); }
pub fn value() -> i32 {
    let f: fn(i32) -> i32 = ns::double;
    return f(1);
}
";
        renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], "double");
    }

    /// The trait keeps its method's clauses in a method of its own, which
    /// repeats the parameters they read.
    #[test]
    fn a_parameter_a_contract_reads() {
        let a = "pub trait Pick with () {
    fn pick(&self, index: i32) -> i32
        contract index >= 0, \"in range\";
}
pub fn half(num: i32) -> i32
    contract num % 2 == 0
{
    return num / 2;
}
";
        for old in ["index", "num"] {
            renames_everywhere(&[("./a.wado", a)], old);
        }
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
    fn a_generated_declaration_is_refused() {
        let b = "#![generated(by = \"gen\", sources = [])]\npub fn helper() -> i32 { return 1; }\n";
        let a = "use { helper } from \"./b.wado\";\nfn f() -> i32 { return helper(); }\n";
        let err = rename(
            &[("./a.wado", a), ("./b.wado", b)],
            &at("./a.wado", 2, 24),
            "k",
        )
        .unwrap_err();
        assert!(matches!(err, RenameError::Generated { .. }), "{err}");
    }

    #[test]
    fn the_name_an_import_gives() {
        let a = "pub global LIMIT: i32 = 3;
pub fn double(n: i32) -> i32 { return n * 2; }
pub struct Dot { pub x: i32 }
impl Dot { pub fn make() -> Dot { return Dot { x: 1 }; } }
pub variant Shape { Round(i32), Blank }
pub trait Area with () { type Unit; fn size(&self) -> i32; }
pub interface Ticker { fn tick() -> i32; }
";
        let b = "use {
    LIMIT as BOUND, double as twice, Dot as Spot, Shape as Form, Area as Extent,
    Ticker as Clock, Ticker::{tick as beat},
} from \"./a.wado\";
struct Fixed { at: i32 }
impl Clock for Fixed { fn tick(&mut self) -> i32 { resume self.at } }
impl Extent for Fixed { type Unit = i32; fn size(&self) -> i32 { return self.at; } }
pub fn value() -> i32 {
    let f: fn(i32) -> i32 = twice;
    return f(BOUND) + twice(1);
}
pub fn spot(s: &Spot) -> List<Spot> {
    let Spot { x } = *s;
    return [Spot { x }, Spot::make(), *s as Spot];
}
pub fn form(f: Form) -> i32 { return match f { Form::Round(n) => n, _ => 0 }; }
pub fn blank() -> Form { return Form::Blank; }
pub fn size<T: Extent>(t: &T) -> i32 { return Extent::size(t); }
pub fn once() -> i32 with Clock { return beat() + Clock::tick(); }
pub fn run() -> i32 {
    let mut fixed = Fixed { at: 1 };
    let mut out = 0;
    with Clock => &mut fixed do { out = once(); }
    return out;
}
pub fn at_bound(n: i32) -> bool { return n matches { == BOUND }; }
";
        let files = [("./a.wado", a), ("./b.wado", b)];
        for old in [
            "BOUND", "twice", "Spot", "Form", "Extent", "Clock", "beat", "LIMIT", "double", "Dot",
            "Shape", "Area", "Ticker",
        ] {
            renames_everywhere(&files, old);
        }
    }

    /// `f` is imported under a name of the re-exporting module's own, which
    /// its importers spell and the declaration does not.
    #[test]
    fn the_name_a_re_export_gives() {
        let a = "pub fn double(n: i32) -> i32 { return n * 2; }
pub struct Dot { pub x: i32 }
";
        let facade = "pub use { double as twice, Dot as Spot } from \"./a.wado\";\n";
        let outer = "pub use { twice, Spot } from \"./facade.wado\";\n";
        let b = "use { twice, Spot } from \"./outer.wado\";
use { twice as again } from \"./facade.wado\";
use ns from \"./outer.wado\";
pub fn four() -> i32 { return twice(1) + ns::twice(1) + again(1); }
pub fn spot(s: Spot) -> ns::Spot { return ns::Spot { x: s.x }; }
";
        let files = [
            ("./a.wado", a),
            ("./facade.wado", facade),
            ("./outer.wado", outer),
            ("./b.wado", b),
        ];
        for old in ["twice", "Spot", "again", "double", "Dot"] {
            renames_everywhere(&files, old);
        }
    }

    /// The alias and the declaration are two names, whatever they spell.
    /// A notation naming a re-export's alias renames the alias alone.
    #[test]
    fn a_notation_naming_an_alias() {
        let a = "pub fn double(n: i32) -> i32 { return n * 2; }\n";
        let facade = "pub use { double as twice } from \"./a.wado\";\n";
        let files = [("./a.wado", a), ("./facade.wado", facade)];
        for (notation, expected) in [
            (
                "./facade.wado#twice",
                vec![(
                    "file:///facade.wado".to_string(),
                    facade.replace("twice", "renamed"),
                )],
            ),
            (
                "./a.wado#double",
                vec![
                    ("file:///a.wado".to_string(), a.replace("double", "renamed")),
                    (
                        "file:///facade.wado".to_string(),
                        facade.replace("double", "renamed"),
                    ),
                ],
            ),
        ] {
            let notation = wado_compiler::symbol_notation::parse(notation).unwrap();
            let mut renamed = rename(&files, &RenameTarget::Symbol(&notation), "renamed").unwrap();
            renamed.sort();
            assert_eq!(renamed, expected);
        }
    }

    /// The name an `export use` writes is the one the component exports,
    /// whichever declaration it reaches.
    #[test]
    fn the_name_an_export_use_gives_is_noted_as_exported() {
        let public = "pub struct Dot { pub x: i32 }\n";
        let exported = "export struct Dot { pub x: i32 }\n";
        let same = "export use { Dot } from \"./a.wado\";\n";
        let aliased = "export use { Dot as Spot } from \"./a.wado\";\n";
        let unexported = "pub use { Dot as Spot } from \"./a.wado\";\n";
        for (a, facade, column, noted) in [
            (public, aliased, 21, 1),
            (public, aliased, 14, 0),
            (public, same, 14, 1),
            (public, unexported, 18, 0),
            (exported, same, 14, 1),
        ] {
            let renamed = plan(
                &[("./a.wado", a), ("./facade.wado", facade)],
                &at("./facade.wado", 1, column),
                "renamed",
                WireNames::Follow,
            )
            .unwrap();
            assert_eq!(
                changes(&renamed)
                    .iter()
                    .filter(|change| **change == NameChange::Export)
                    .count(),
                noted,
                "{a}{facade} at {column}"
            );
        }
    }

    #[test]
    fn a_constant_a_pattern_reads_through_a_namespace() {
        let a = "pub global LIMIT: i32 = 7;\n";
        let facade = "pub use { LIMIT as BOUND } from \"./a.wado\";\n";
        let b = "use ns from \"./facade.wado\";
pub fn at(n: i32) -> bool { return n matches { == ns::BOUND }; }
pub fn below(n: i32) -> bool { return n matches { 0..<ns::BOUND }; }
";
        let files = [("./a.wado", a), ("./facade.wado", facade), ("./b.wado", b)];
        for old in ["LIMIT", "BOUND", "ns"] {
            renames_everywhere(&files, old);
        }
    }

    #[test]
    fn an_import_a_default_reads_past_a_parameter_of_its_name() {
        let b = "pub global LIMIT: i32 = 7;\n";
        let a = "use { LIMIT as cap } from \"./b.wado\";
pub fn own(cap: i32 = cap) -> i32 { return cap; }
pub fn later(a: i32 = cap, cap: i32 = 1) -> i32 { return a + cap; }
";
        let out = rename(
            &[("./a.wado", a), ("./b.wado", b)],
            &at("./a.wado", 1, 16),
            "k",
        )
        .unwrap();
        assert_eq!(
            out[0].1,
            a.replace("as cap", "as k").replace("i32 = cap", "i32 = k")
        );
    }

    /// Two imports may share a name where one is a namespace: ahead of `::` the
    /// name is the namespace's.
    #[test]
    fn a_namespace_beside_a_function_of_its_name() {
        let b = "pub enum Level { Hi, Lo }
pub trait Say { fn say(&self) -> i32 with (); }
pub struct Rec { pub n: i32 }
pub global MAX: i32 = 3;
pub fn log(n: i32) -> i32 { return n; }
";
        let a = "use log from \"./b.wado\";
use { log } from \"./b.wado\";
pub struct S {}
impl log::Say for S { fn say(&self) -> i32 { return log(1); } }
pub fn bound<T: log::Say>(t: &T) -> i32 { return t.say(); }
pub fn case(l: log::Level) -> bool { return l matches { log::Level::Hi | log::Lo }; }
pub fn constant(n: i32) -> bool { return n matches { == log::MAX }; }
pub fn range(n: i32) -> bool { return n matches { 0..<log::MAX }; }
pub fn record() -> i32 { let log::Rec { n } = log::Rec { n: log::log(4) }; return n; }
";
        let files = [("./a.wado", a), ("./b.wado", b)];
        let namespace = rename(&files, &at("./a.wado", 1, 5), "ns").unwrap();
        assert_eq!(
            namespace[0].1,
            a.replace("use log", "use ns").replace("log::", "ns::")
        );
        assert_eq!(namespace.len(), 1);
        let function = rename(&files, &at("./b.wado", 5, 8), "emit").unwrap();
        assert_eq!(
            function[0].1,
            a.replace("{ log }", "{ emit }").replace("log(", "emit(")
        );
    }

    /// An import outranks the prelude, whose types these two are.
    #[test]
    fn a_namespace_of_a_prelude_name() {
        let b = "pub enum Level { Hi, Lo }
pub trait Say { fn say(&self) -> i32 with (); }
pub struct Rec { pub n: i32 }
pub fn make() -> Rec { return Rec { n: 2 }; }
";
        for name in ["Error", "Option"] {
            let a = "use NAME from \"./b.wado\";
pub struct S {}
impl NAME::Say for S { fn say(&self) -> i32 { return NAME::make().n; } }
pub fn case(l: NAME::Level) -> bool { return l matches { NAME::Level::Hi }; }
pub fn record() -> i32 { let NAME::Rec { n } = NAME::Rec { n: 4 }; return n; }
"
            .replace("NAME", name);
            let files = [("./a.wado", a.as_str()), ("./b.wado", b)];
            let out = rename(&files, &at("./a.wado", 1, 5), "ns").unwrap();
            assert_eq!(out[0].1, a.replace(name, "ns"));
            assert_eq!(out.len(), 1);
        }
    }

    #[test]
    fn an_alias_spelled_as_its_declaration() {
        let b = "pub fn helper() -> i32 { return 1; }\n";
        let a = "use { helper as helper } from \"./b.wado\";\nfn f() -> i32 { return helper(); }\n";
        let files = [("./a.wado", a), ("./b.wado", b)];
        let out = rename(&files, &at("./b.wado", 1, 8), "k").unwrap();
        assert_eq!(out[0].1, a.replace("{ helper as", "{ k as"));
        assert_eq!(out[1].1, b.replace("helper", "k"));
        for position in [at("./a.wado", 1, 17), at("./a.wado", 2, 24)] {
            let out = rename(&files, &position, "k").unwrap();
            assert_eq!(out.len(), 1);
            assert_eq!(
                out[0].1,
                a.replace("as helper", "as k")
                    .replace("return helper", "return k")
            );
        }
    }

    #[test]
    fn a_local_hiding_an_alias_is_not_the_alias() {
        let b = "pub global LIMIT: i32 = 3;\n";
        let a = "use { LIMIT as cap } from \"./b.wado\";
#[allow(shadowed_name)]
pub fn f() -> i32 {
    let was = cap;
    let cap = 1;
    return cap + was;
}
";
        let files = [("./a.wado", a), ("./b.wado", b)];
        let out = rename(&files, &at("./a.wado", 4, 15), "top").unwrap();
        assert_eq!(
            out[0].1,
            a.replace("as cap", "as top").replace("= cap;", "= top;")
        );
        let out = rename(&files, &at("./a.wado", 6, 12), "low").unwrap();
        assert_eq!(
            out[0].1,
            a.replace("let cap", "let low")
                .replace("cap + was", "low + was")
        );
    }

    #[test]
    fn an_ambient_effect() {
        let a = "pub interface Ticker { fn tick() -> i32 { return 1; } }
#[ambient(Ticker)]
pub fn one() -> i32 { return Ticker::tick(); }
";
        let b = "use { Ticker as Clock } from \"./a.wado\";
#[ambient(Clock)]
pub fn two() -> i32 { return Clock::tick(); }
";
        let files = [("./a.wado", a), ("./b.wado", b)];
        for old in ["Ticker", "Clock"] {
            renames_everywhere(&files, old);
        }
    }

    #[test]
    fn a_namespace_wherever_it_qualifies() {
        let a = "pub global LIMIT: i32 = 3;
pub struct Dot { pub x: i32 }
impl Dot { pub const ZERO: i32 = 0; pub fn make() -> Dot { return Dot { x: 1 }; } }
pub struct Cell<T> { pub held: T }
impl<T> Cell<T> { pub fn new(held: T) -> Cell<T> { return Cell { held }; } }
pub variant Shape { Round(i32), Blank }
pub variant Choice<T> { One(T), Nothing }
pub trait Area with () { fn size(&self) -> i32; }
pub interface Ticker { fn tick() -> i32; }
";
        let b = "use geo from \"./a.wado\";
use other from \"./a.wado\";
use { Ticker } from \"./a.wado\";
struct Fixed { at: i32 }
impl geo::Ticker for Fixed { fn tick(&mut self) -> i32 { resume self.at } }
impl geo::Area for Fixed { fn size(&self) -> i32 { return self.at + geo::LIMIT; } }
impl geo::Area for geo::Dot { fn size(&self) -> i32 { return geo::Dot::ZERO; } }
pub fn dot(d: &geo::Dot) -> List<geo::Dot> {
    let geo::Dot { x } = *d;
    return [geo::Dot { x }, geo::Dot::make(), other::Dot::make()];
}
pub fn cell() -> geo::Cell<i32> {
    let made = geo::Cell::<i32>::new(1);
    let made2 = geo::Cell::<i32> { held: made.held };
    return made2;
}
pub fn shape(s: geo::Shape) -> i32 {
    return match s { geo::Shape::Round(n) => n, geo::Shape::Blank => geo::LIMIT };
}
pub fn choice() -> geo::Choice<i32> { return geo::Choice::<i32>::Nothing; }
pub fn size<T: geo::Area>(t: &T) -> i32 { return geo::Area::size(t); }
pub fn once() -> i32 with Ticker { return geo::Ticker::tick(); }
pub fn run() -> i32 {
    let mut fixed = Fixed { at: 1 };
    let mut out = 0;
    with geo::Ticker => &mut fixed do { out = once(); }
    return out;
}
pub fn at_limit(n: i32) -> bool { return n matches { == geo::LIMIT }; }
";
        let files = [("./a.wado", a), ("./b.wado", b)];
        for old in ["geo", "other", "Dot", "LIMIT", "Area", "Ticker", "Shape"] {
            renames_everywhere(&files, old);
        }
    }

    #[test]
    fn a_label_with_its_breaks() {
        let a = "pub fn find(xs: List<i32>) -> i32 {
    let mut hit = 0;
    search: {
        for let x of xs { if x > 1 { hit = x; break search; } }
        hit = -1;
    }
    let even = pick: {
        for let x of xs { if x % 2 == 0 { break pick: x; } }
        0
    };
    return hit + even;
}
pub fn nested(b: bool) -> i32 {
    let mut n = 0;
    outer: {
        inner: { if b { break outer; } n = 1; break inner; }
        n += 1;
    }
    return n;
}
";
        for old in ["search", "pick", "outer", "inner"] {
            renames_everywhere(&[("./a.wado", a)], old);
        }
    }

    #[test]
    fn a_label_a_nested_block_reuses() {
        let a = "pub fn f(b: bool) -> i32 {
    let mut n = 0;
    out: {
        out: { if b { break out; } n = 1; }
        if b { break out; }
        n = 2;
    }
    return n;
}
";
        let out = rename(&[("./a.wado", a)], &at("./a.wado", 5, 22), "end").unwrap();
        assert_eq!(
            out[0].1,
            a.replace("    out: {\n        out", "    end: {\n        out")
                .replace("break out; }\n        n = 2", "break end; }\n        n = 2")
        );
        let a = "pub fn f() -> i32 {
    let mut n = 0;
    out: { far: { n = 1; break out; } n = 2; }
    return n;
}
";
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 3, 5), "far").unwrap_err();
        assert!(matches!(err, RenameError::ChangesMeaning { .. }), "{err}");
    }

    /// Each pattern form, and each construct that binds one.
    #[test]
    fn every_pattern_binding() {
        let a = "pub struct P { x: i32, y: i32 }
pub variant E { Num(i32), Neg(i32), Two([i32, i32]) }
pub fn f(p: P, e: E, opt: Option<i32>, xs: List<P>, it: List<i32>) -> i32 {
    let [left, mut right] = [1, 2];
    right += left;
    let { x: across, y: down } = p;
    let sum = match e { Num(either) | Neg(either) => either, Two([low, high]) => low + high };
    let Some(sure) = opt else { return 0; };
    let mut walk = it.into_iter();
    while let Some(mut step) = walk.next() { step += 1; right += step; }
    for let { x: near, .. } of xs { right += near; }
    let many = opt matches { Some(big) && big > 9 };
    if let Some(typed: i32) = opt && let whole = typed + 1 { right += whole; }
    let add = |first: i32, second: i32| first + second;
    if many { right += add(1, 1); }
    return right + across + down + sum + sure;
}
pub fn same<..T>(all: [..T]) -> [..T] { return [for let part of all { part }]; }
";
        for old in [
            "left", "right", "across", "down", "either", "low", "high", "sure", "walk", "step",
            "near", "many", "big", "all", "part", "typed", "whole", "first", "second",
        ] {
            renames_everywhere(&[("./a.wado", a)], old);
        }
    }

    /// A parameter of each kind of item, from its projections as well.
    #[test]
    fn a_type_parameter_of_every_item() {
        let a = "pub trait Source<Key> with () {
    type Item;
    type Buf<Elem: Eq>: Eq;
    fn get(&self, key: Key) -> Self::Item;
    fn hold<Unit: Eq>(&self, one: Unit) -> Self::Buf<Unit>;
}
pub struct Held<Inner> { inner: Inner }
pub variant Maybe<Just> { Some2(Just), Nothing }
pub type Many<Each> = List<Each>;
impl<Own: Eq> Source<i32> for Held<Own> {
    type Item = List<Own>;
    type Buf<Thing: Eq> = Many<Thing>;
    fn get(&self, key: i32) -> List<Own> { return [self.inner]; }
    fn hold<Piece: Eq>(&self, one: Piece) -> Many<Piece> { return [one] as Many<Piece>; }
}
pub fn read<Src: Source<i32>>(s: &Src) -> Src::Item {
    let got: Src::Item = s.get(1);
    return got;
}
pub fn all<Src2: Source<i32, Item = Val>, Val>(s: List<Src2>) -> List<Src2::Item> {
    let mut out: List<Val> = [];
    for let one of s { out.push(one.get(1)); }
    return out;
}
";
        for old in [
            "Key", "Elem", "Unit", "Inner", "Just", "Each", "Own", "Thing", "Piece", "Src2", "Val",
            "Buf",
        ] {
            renames_everywhere(&[("./a.wado", a)], old);
        }
        let one = a.replace("Src2", "Other");
        renames_everywhere(&[("./a.wado", &one)], "Src");
    }

    #[test]
    fn a_parameter_of_every_function() {
        let a = "pub interface Ticker { fn tick(step: i32) -> i32; }
struct Fixed { at: i32 }
impl Ticker for Fixed { fn tick(&mut self, by: i32) -> i32 { resume self.at + by } }
impl Fixed { fn far(&self, off: i32) -> i32 { return self.at + off; } }
pub fn run(start: i32) -> i32 {
    type Local = i32;
    let mut fixed = Fixed { at: start };
    let mut out: Local = 0;
    with Ticker => &mut fixed do { out = Ticker::tick(2) as Local; }
    return out as i32 + fixed.far(1);
}
";
        for old in ["step", "by", "off", "start", "Local"] {
            renames_everywhere(&[("./a.wado", a)], old);
        }
    }

    #[test]
    fn a_world_and_the_exports_naming_it() {
        let a = "pub world Tool { export fn run(); }\nexport(Tool::run) fn main() {}\n";
        let b = "use { Tool as Kit } from \"./a.wado\";\nuse ns from \"./a.wado\";\nexport(Kit::run) fn one() {}\n";
        let files = [("./a.wado", a), ("./b.wado", b)];
        for old in ["Tool", "Kit"] {
            renames_everywhere(&files, old);
        }
        let b = "use ns from \"./a.wado\";\nexport(ns::Tool::run) fn one() {}\n";
        renames_everywhere(&[("./a.wado", a), ("./b.wado", b)], "ns");
    }

    /// A name no declaration of the package gives.
    #[test]
    fn a_name_that_declares_nothing_is_refused() {
        let a = "struct P { x: i32 }
impl P { fn get(&self) -> Self { return Self::of(self.x); } fn of(x: i32) -> P { return P { x }; } }
test \"named\" { let n: i32 = 1; assert n == 1; }
";
        for name in [
            "self)", "Self {", "Self::of", "self.x", "named", "i32 = 1", "assert",
        ] {
            let (line, column) = byte_line_column(a, a.find(name).unwrap());
            let err = rename(&[("./a.wado", a)], &at("./a.wado", line, column), "k").unwrap_err();
            assert_eq!(err, RenameError::NoSymbol, "`{name}`");
        }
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
    fn a_field_notes_its_wire_name_under_the_policy_and_its_export() {
        let a = "#[wire(name_policy = \"camelCase\")]\nexport struct E {\n    pub created_at: i32,\n    #[wire(name = \"k\")]\n    pub kind: i32,\n}\n";
        let renamed = plan(
            &[("./a.wado", a)],
            &at("./a.wado", 3, 9),
            "made_at",
            WireNames::Follow,
        )
        .unwrap();
        assert_eq!(
            changes(&renamed),
            vec![
                NameChange::WireName {
                    old: "createdAt".to_string(),
                    new: "madeAt".to_string(),
                    keepable: true,
                },
                NameChange::Inspect,
                NameChange::Export,
            ]
        );
        assert_eq!(renamed.notices[0].declaration, "E::created_at");
        // `#[wire(name)]` fixes the wire name already.
        let renamed = plan(
            &[("./a.wado", a)],
            &at("./a.wado", 5, 9),
            "sort",
            WireNames::Follow,
        )
        .unwrap();
        assert_eq!(
            changes(&renamed),
            vec![NameChange::Inspect, NameChange::Export]
        );
    }

    #[test]
    fn keeping_the_wire_name_adds_the_attribute() {
        let a = "struct P {\n    x: i32,\n    pub y: i32,\n}\nstruct Q { z: i32 }\nfn f(p: P, q: Q) -> i32 { return p.x + p.y + q.z; }\n";
        let kept = |line, column, new_name| {
            let renamed = plan(
                &[("./a.wado", a)],
                &at("./a.wado", line, column),
                new_name,
                WireNames::Keep,
            )
            .unwrap();
            assert_eq!(changes(&renamed), vec![NameChange::Inspect]);
            renamed.files[0].edited_text()
        };
        assert_eq!(
            kept(2, 5, "xx"),
            "struct P {\n    #[wire(name = \"x\")]\n    xx: i32,\n    pub y: i32,\n}\nstruct Q { z: i32 }\nfn f(p: P, q: Q) -> i32 { return p.xx + p.y + q.z; }\n"
        );
        assert_eq!(
            kept(3, 9, "yy"),
            "struct P {\n    x: i32,\n    #[wire(name = \"y\")]\n    pub yy: i32,\n}\nstruct Q { z: i32 }\nfn f(p: P, q: Q) -> i32 { return p.x + p.yy + q.z; }\n"
        );
        assert_eq!(
            kept(5, 12, "zz"),
            "struct P {\n    x: i32,\n    pub y: i32,\n}\nstruct Q { #[wire(name = \"z\")] zz: i32 }\nfn f(p: P, q: Q) -> i32 { return p.x + p.y + q.zz; }\n"
        );
    }

    #[test]
    fn an_enum_case_notes_its_display_and_a_local_notes_nothing() {
        let a = "enum Color { Red, Blue }\nfn f() -> Color {\n    let c = Color::Red;\n    return c;\n}\n";
        let renamed = plan(
            &[("./a.wado", a)],
            &at("./a.wado", 1, 14),
            "Crimson",
            WireNames::Follow,
        )
        .unwrap();
        assert_eq!(
            changes(&renamed),
            vec![
                NameChange::WireName {
                    old: "Red".to_string(),
                    new: "Crimson".to_string(),
                    keepable: true,
                },
                NameChange::Inspect,
                NameChange::Display,
            ]
        );
        let renamed = plan(
            &[("./a.wado", a)],
            &at("./a.wado", 3, 9),
            "color",
            WireNames::Follow,
        )
        .unwrap();
        assert_eq!(changes(&renamed), vec![]);
    }

    #[test]
    fn a_position_off_the_name_names_nothing() {
        let a = "fn compute() -> i32 {\n\n    return 1;\n}\nfn g() -> i32 { return compute(); }\n";
        // The `fn` keyword, and the blank line in the body.
        for (line, column) in [(1, 1), (2, 1)] {
            let err =
                rename(&[("./a.wado", a)], &at("./a.wado", line, column), "total").unwrap_err();
            assert_eq!(err, RenameError::NoSymbol, "{line}:{column}");
        }
    }

    #[test]
    fn a_guest_effect_is_noted_as_an_import() {
        let a = "interface Track {\n    fn read(node: i32) -> i32;\n}\nfn f() -> i32 with Track { return Track::read(1); }\n";
        for ((line, column), declaration) in [
            ((1, 11), "Track"),
            ((2, 8), "Track::read"),
            ((2, 13), "Track::read(node)"),
        ] {
            let renamed = plan(
                &[("./a.wado", a)],
                &at("./a.wado", line, column),
                "other",
                WireNames::Follow,
            )
            .unwrap();
            assert_eq!(changes(&renamed), vec![NameChange::Import], "{declaration}");
            assert_eq!(renamed.notices[0].declaration, declaration);
        }
    }

    #[test]
    fn a_build_parameter_and_an_export_parameter_are_noted() {
        let a = "#[param]\nglobal API_URL: String = \"x\";\n#[param(name = \"build.id\")]\nglobal BUILD_ID: String = \"dev\";\nexport fn greet(name: String) -> String { return `${name}${API_URL}${BUILD_ID}`; }\n";
        let renamed = plan(
            &[("./a.wado", a)],
            &at("./a.wado", 2, 8),
            "ENDPOINT",
            WireNames::Follow,
        )
        .unwrap();
        assert_eq!(changes(&renamed), vec![NameChange::BuildParam]);
        // `name = "…"` fixes the build input's name already.
        let renamed = plan(
            &[("./a.wado", a)],
            &at("./a.wado", 4, 8),
            "BUILD",
            WireNames::Follow,
        )
        .unwrap();
        assert_eq!(changes(&renamed), vec![]);
        let renamed = plan(
            &[("./a.wado", a)],
            &at("./a.wado", 5, 17),
            "who",
            WireNames::Follow,
        )
        .unwrap();
        assert_eq!(changes(&renamed), vec![NameChange::Export]);
        assert_eq!(renamed.notices[0].declaration, "greet(name)");
    }

    #[test]
    fn an_analysis_with_errors_is_refused() {
        let a = "fn f() -> i32 {\n    let a = 1;\n    return a + missing;\n}\n";
        let err = rename(&[("./a.wado", a)], &at("./a.wado", 2, 9), "n").unwrap_err();
        assert!(matches!(err, RenameError::Incomplete { .. }), "{err}");
    }
}
