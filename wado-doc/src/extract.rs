//! Reads a module's [`DocModule`] off its source and the analysis of the
//! program it is in.

use wado_compiler::ast::{
    self, AssociatedConst, BuiltinTypeDecl, EnumDecl, FlagsDecl, Function, GenericParam,
    GlobalDecl, ImplBlock, InterfaceDecl, Item, Module, Newtype, Param, ResourceDecl, SelfKind,
    StructDecl, StructField, TraitDecl, Type, UseItem, VariantDecl, Visibility, bound_name,
    type_head_name,
};
use wado_compiler::attribute::SYNOPSIS;
use wado_compiler::comment::{Comment, CommentKind, TriviaMap};
use wado_compiler::hashmap::{IndexMap, IndexSet};
use wado_compiler::module_source::ModuleSource;
use wado_compiler::primitive::PrimitiveType;
use wado_compiler::semantics::Semantics;
use wado_compiler::unparse::{
    get_item_id, unparse_assoc_type_decl, unparse_attributes, unparse_contract_clause,
    unparse_enum_signature, unparse_function_signature, unparse_generic_params_into,
    unparse_struct_signature, unparse_trait_header, unparse_type_into,
};
use wado_compiler::{ParseResult, parse, stdlib, use_declaration};

use crate::dom::{
    DocAssocType, DocEffect, DocEnum, DocEnumCase, DocField, DocFlags, DocFlagsMember, DocFunction,
    DocGlobal, DocImplMembers, DocModule, DocPrimitiveType, DocResource, DocStruct, DocTrait,
    DocTraitImpl, DocType, DocVariant, DocVariantCase,
};

/// The program a page's module is loaded in, read at that module. The page
/// parses its own source, for the comments, and asks this what a name in it
/// resolves to. The program has no errors, so every name resolves.
struct DocScope<'a> {
    sem: &'a Semantics,
    module: ModuleSource,
}

impl<'a> DocScope<'a> {
    /// The program's entry module.
    fn of_entry(sem: &'a Semantics) -> Self {
        Self::in_module(sem, sem.entry_module_source.clone())
    }

    /// `module_spec` as the program's entry imports it.
    fn new(sem: &'a Semantics, module_spec: &str) -> Self {
        let module = (sem.resolve_notation_module(module_spec))
            .expect("the analysis loaded the page's module");
        Self::in_module(sem, module)
    }

    fn in_module(sem: &'a Semantics, module: ModuleSource) -> Self {
        assert!(sem.is_complete(), "a page reads a complete analysis");
        assert!(
            sem.modules.contains_key(&module),
            "the analysis loaded the page's module {module}"
        );
        Self { sem, module }
    }

    /// The module `module_spec` names, imported from this one.
    fn at(&self, module_spec: &str) -> Self {
        let module = (self.sem.resolve_module_from(&self.module, module_spec))
            .expect("the analysis loaded what the page's module imports");
        Self::in_module(self.sem, module)
    }

    /// What `b`, a block of this module in the page's own parse, implements,
    /// and the `contract` clauses that bind each of its methods.
    fn analyzed_impl(&self, b: &ImplBlock) -> (Option<&'a Item>, Vec<Vec<String>>) {
        let block = self.sem.impl_block_at(&self.module, b.span);
        let contracts = block
            .methods
            .iter()
            .map(|m| self.sem.method_contracts(m))
            .collect();
        (self.sem.implemented(block), contracts)
    }
}

/// An `impl` block the page documents, with the `contract` clauses that bind
/// each of its methods, in their order.
struct DocImpl<'a> {
    block: &'a ImplBlock,
    method_contracts: Vec<Vec<String>>,
}

/// Extract the documentation of `source`, the entry module `sem` analyzes, as a
/// page named `module_name`. `include_private` documents non-`pub` items,
/// fields, and inherent methods too (the `wado doc --all` view); without it the
/// page is the public API.
///
/// # Panics
/// If `source` does not parse, which [`crate::analyze`] refuses.
#[must_use]
pub fn extract_doc(
    source: &str,
    module_name: &str,
    include_private: bool,
    sem: &Semantics,
) -> DocModule {
    let parsed = parse(source)
        .into_fail_fast()
        .expect("an analyzed source parses");
    extract_doc_filtered(
        &parsed.ast,
        &parsed.trivia,
        source,
        module_name,
        include_private,
        false,
        &DocScope::of_entry(sem),
    )
}

/// Like [`extract_doc`], but `include_internal` also admits top-level
/// `internal` items, while their members stay at the `include_private` level.
/// Lets a `pub use` re-export publish an `internal` item without leaking its
/// own private fields / methods.
fn extract_doc_filtered(
    module: &Module,
    trivia: &TriviaMap,
    source: &str,
    module_name: &str,
    include_private: bool,
    include_internal: bool,
    scope: &DocScope,
) -> DocModule {
    let module_doc = extract_module_doc(trivia, module);
    let synopsis = collect_synopsis(module, source);

    let mut traits: Vec<DocTrait> = Vec::new();
    let mut structs: Vec<DocStruct> = Vec::new();
    let mut types: Vec<DocType> = Vec::new();
    let mut globals: Vec<DocGlobal> = Vec::new();
    let mut enums: Vec<DocEnum> = Vec::new();
    let mut variants: Vec<DocVariant> = Vec::new();
    let mut flags: Vec<DocFlags> = Vec::new();
    let mut effects: Vec<DocEffect> = Vec::new();
    let mut resources: Vec<DocResource> = Vec::new();
    let mut functions: Vec<DocFunction> = Vec::new();
    let impls = documented_impls(module, include_private, scope);

    for item in &module.items {
        let visible = include_private
            || is_public_or_export(item)
            || (include_internal && is_internal_item(item));
        if !visible {
            continue;
        }
        match item {
            Item::Trait(t) => traits.push(build_doc_trait(t)),
            Item::Struct(s) => structs.push(build_doc_struct(s, &impls, include_private)),
            Item::Newtype(t) => types.push(build_doc_type(t, &impls, include_private)),
            Item::BuiltinTypeDecl(t) if !t.type_params.is_empty() => {
                types.push(build_doc_builtin_type(t, &impls, include_private));
            }
            Item::Global(g) => globals.push(build_doc_global(g)),
            Item::Enum(e) => enums.push(build_doc_enum(e, &impls, include_private)),
            Item::Variant(v) => variants.push(build_doc_variant(v, &impls, include_private)),
            Item::Flags(f) => flags.push(build_doc_flags(f, &impls, include_private)),
            Item::Interface(e) => effects.push(build_doc_interface(e)),
            Item::Resource(r) => {
                resources.push(build_doc_resource(r, &impls, include_private));
            }
            Item::Function(f) => functions.push(build_doc_function(f)),
            _ => {}
        }
    }

    DocModule {
        name: module_name.to_string(),
        doc: module_doc,
        synopsis,
        traits,
        structs,
        types,
        globals,
        enums,
        variants,
        flags,
        effects,
        resources,
        functions,
        primitive_types: Vec::new(),
    }
}

fn collect_synopsis(module: &Module, source: &str) -> Vec<String> {
    module
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Test(t) if t.attributes.iter().any(|a| a.name == SYNOPSIS) => {
                let span = t.body.span;
                let range = span.range();
                let inner = source.get(range.start + 1..range.end.saturating_sub(1))?;
                Some(dedent_synopsis(inner))
            }
            _ => None,
        })
        .collect()
}

fn dedent_synopsis(body: &str) -> String {
    let lines: Vec<&str> = body
        .trim_matches(|c| c == '\n' || c == '\r')
        .lines()
        .collect();
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| if l.len() >= indent { &l[indent..] } else { l })
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
}

fn build_doc_trait(t: &TraitDecl) -> DocTrait {
    let sig = unparse_trait_header(t);

    let associated_types = t
        .associated_types
        .iter()
        .map(|assoc| DocAssocType {
            signature: unparse_assoc_type_decl(assoc),
            doc: assoc.doc.clone(),
        })
        .collect();

    let methods: Vec<DocFunction> = t
        .methods
        .iter()
        .filter(|m| !m.is_contract_holder())
        .map(|m| {
            let contracts = t.method_contracts(&m.name).map(unparse_contract_clause);
            build_doc_function_with(m, contracts.collect())
        })
        .collect();

    DocTrait {
        name: t.name.clone(),
        signature: sig,
        doc: t.doc.clone(),
        associated_types,
        methods,
    }
}

fn build_doc_struct(s: &StructDecl, impls: &[DocImpl], include_private: bool) -> DocStruct {
    // A hidden field still flags the struct as having hidden state via
    // `has_private_fields`, so the rendered signature gets a `..`
    // placeholder. With `include_private`, nothing is hidden.
    let is_hidden = |f: &StructField| !include_private && !f.visibility.is_public();
    let has_private_fields = s.fields.iter().any(is_hidden);

    let fields: Vec<DocField> = s
        .fields
        .iter()
        .filter(|f| !is_hidden(f))
        .map(|f| DocField {
            name: f.name.clone(),
            ty: render_type(&f.ty),
            doc: f.doc.clone(),
        })
        .collect();

    DocStruct {
        name: s.name.clone(),
        signature: unparse_struct_signature(s, !include_private),
        doc: s.doc.clone(),
        fields,
        has_private_fields,
        impls: collect_impl_members(&s.name, impls, include_private),
    }
}

fn build_doc_type(t: &Newtype, impls: &[DocImpl], include_private: bool) -> DocType {
    let mut sig = String::new();
    if t.visibility.is_public() {
        sig.push_str("pub ");
    }
    sig.push_str("type ");
    sig.push_str(&t.name);
    sig.push_str(" = ");
    sig.push_str(&render_type(&t.ty));

    DocType {
        name: t.name.clone(),
        base_type: Some(render_type(&t.ty)),
        signature: sig,
        doc: t.doc.clone(),
        impls: collect_impl_members(&t.name, impls, include_private),
    }
}

/// The generic type the compiler builds, `Array<T>`. One without parameters is
/// a primitive, documented with the primitive types.
fn build_doc_builtin_type(
    t: &BuiltinTypeDecl,
    impls: &[DocImpl],
    include_private: bool,
) -> DocType {
    let visibility = if t.visibility.is_public() { "pub " } else { "" };
    DocType {
        name: t.name.clone(),
        base_type: None,
        signature: format!(
            "{visibility}type {}{}",
            t.name,
            render_generic_params(&t.type_params)
        ),
        doc: t.doc.clone(),
        impls: collect_impl_members(&t.name, impls, include_private),
    }
}

fn build_doc_global(g: &GlobalDecl) -> DocGlobal {
    let mut sig = String::new();
    if g.visibility.is_public() {
        sig.push_str("pub ");
    }
    sig.push_str("global ");
    if g.mutable {
        sig.push_str("mut ");
    }
    sig.push_str(&g.name);
    sig.push_str(": ");
    sig.push_str(&render_type(&g.ty));

    DocGlobal {
        name: g.name.clone(),
        ty: render_type(&g.ty),
        mutable: g.mutable,
        signature: sig,
        doc: g.doc.clone(),
    }
}

fn build_doc_enum(e: &EnumDecl, impls: &[DocImpl], include_private: bool) -> DocEnum {
    let cases = e
        .cases
        .iter()
        .map(|c| DocEnumCase {
            name: c.name.clone(),
            doc: c.doc.clone(),
        })
        .collect();
    DocEnum {
        name: e.name.clone(),
        signature: unparse_enum_signature(e),
        cases,
        doc: e.doc.clone(),
        impls: collect_impl_members(&e.name, impls, include_private),
    }
}

fn build_doc_variant(v: &VariantDecl, impls: &[DocImpl], include_private: bool) -> DocVariant {
    let mut sig = String::new();
    if v.visibility.is_public() {
        sig.push_str("pub ");
    }
    sig.push_str("variant ");
    sig.push_str(&v.name);
    sig.push_str(&render_generic_params(&v.type_params));

    let cases: Vec<DocVariantCase> = v
        .cases
        .iter()
        .map(|c| {
            let payload = c.payload.as_ref().map(render_type);
            DocVariantCase {
                name: c.name.clone(),
                signature: payload
                    .as_ref()
                    .map_or_else(|| c.name.clone(), |p| format!("{}({p})", c.name)),
                payload,
                doc: c.doc.clone(),
            }
        })
        .collect();

    DocVariant {
        name: v.name.clone(),
        signature: sig,
        cases,
        doc: v.doc.clone(),
        impls: collect_impl_members(&v.name, impls, include_private),
    }
}

fn build_doc_flags(f: &FlagsDecl, impls: &[DocImpl], include_private: bool) -> DocFlags {
    let mut sig = String::new();
    if f.visibility.is_public() {
        sig.push_str("pub ");
    }
    sig.push_str("flags ");
    sig.push_str(&f.name);

    let members = f
        .flags
        .iter()
        .map(|m| DocFlagsMember {
            name: m.name.clone(),
            doc: m.doc.clone(),
        })
        .collect();
    DocFlags {
        name: f.name.clone(),
        signature: sig,
        members,
        doc: f.doc.clone(),
        impls: collect_impl_members(&f.name, impls, include_private),
    }
}

fn build_doc_interface(e: &InterfaceDecl) -> DocEffect {
    let mut sig = String::new();
    if e.visibility.is_public() {
        sig.push_str("pub ");
    }
    sig.push_str("interface ");
    sig.push_str(&e.name);

    let methods: Vec<DocFunction> = e.methods.iter().map(build_doc_operation).collect();

    DocEffect {
        name: e.name.clone(),
        signature: sig,
        methods,
        doc: e.doc.clone(),
    }
}

/// A resource's declared members plus, like a struct, whatever an `impl` adds —
/// `Stream<T>::read_to_end` is not in the `resource` body.
fn build_doc_resource(r: &ResourceDecl, impls: &[DocImpl], include_private: bool) -> DocResource {
    let mut sig = String::new();
    if r.visibility.is_public() {
        sig.push_str("pub ");
    }
    sig.push_str("resource ");
    sig.push_str(&r.name);
    sig.push_str(&render_generic_params(&r.type_params));

    DocResource {
        name: r.name.clone(),
        signature: sig,
        operations: r.methods.iter().map(build_doc_operation).collect(),
        doc: r.doc.clone(),
        impls: collect_impl_members(&r.name, impls, include_private),
    }
}

/// An interface operation or a resource method, neither of which the parser
/// lets carry a `contract` clause.
fn build_doc_operation(m: &Function) -> DocFunction {
    DocFunction {
        name: m.name.clone(),
        signature: render_interface_method_signature(m),
        attrs: unparse_attributes(&m.attrs),
        contracts: Vec::new(),
        doc: m.doc.clone(),
    }
}

fn build_doc_function(f: &Function) -> DocFunction {
    build_doc_function_with(f, own_contracts(f))
}

fn own_contracts(f: &Function) -> Vec<String> {
    f.contracts().map(unparse_contract_clause).collect()
}

/// `contracts` are the clauses that bind `f`, which a trait method's trait
/// declares.
fn build_doc_function_with(f: &Function, contracts: Vec<String>) -> DocFunction {
    DocFunction {
        name: f.name.clone(),
        signature: unparse_function_signature(f),
        attrs: unparse_attributes(&f.attrs),
        contracts,
        doc: f.doc.clone(),
    }
}

fn extract_module_doc(trivia: &TriviaMap, module: &Module) -> Option<String> {
    // `//!` module-doc comments are pinned by the parser to the leading
    // trivia of the first allocated id (= the first item, since the
    // module itself has no `AstId`). When the module has no items at
    // all, the comments end up in `dangling`.
    let leading = match module.items.first() {
        Some(first) => trivia.leading_of(get_item_id(first)),
        None => trivia.dangling(),
    };
    let doc_lines: Vec<&str> = leading
        .iter()
        .filter(|c| c.kind == CommentKind::ModuleDoc)
        .map(Comment::doc_text)
        .collect();

    if doc_lines.is_empty() {
        None
    } else {
        Some(doc_lines.join("\n"))
    }
}

fn is_public_or_export(item: &Item) -> bool {
    // `impl` carries no visibility but always contributes; `export` implies pub.
    matches!(item, Item::Impl(_))
        || matches!(item, Item::Function(f) if f.is_export)
        || item.visibility().is_some_and(Visibility::is_public)
}

fn is_internal_item(item: &Item) -> bool {
    item.visibility().is_some_and(Visibility::is_internal)
}

/// The `impl` blocks the page documents: every one under `include_private`,
/// else those whose trait or interface, if any, is `pub`. A reader who cannot
/// name a trait cannot call its methods, so listing them would advertise an
/// API that does not exist.
fn documented_impls<'a>(
    module: &'a Module,
    include_private: bool,
    scope: &DocScope<'a>,
) -> Vec<DocImpl<'a>> {
    module
        .items
        .iter()
        .filter_map(|item| {
            let Item::Impl(block) = item else {
                return None;
            };
            let (implemented, method_contracts) = scope.analyzed_impl(block);
            (include_private || implemented.is_none_or(Item::is_public)).then_some(DocImpl {
                block,
                method_contracts,
            })
        })
        .collect()
}

fn render_type(ty: &Type) -> String {
    let mut out = String::new();
    unparse_type_into(ty, &mut out);
    out
}

fn render_generic_params(params: &[GenericParam]) -> String {
    let mut out = String::new();
    unparse_generic_params_into(params, &mut out);
    out
}

fn render_param(param: &Param) -> String {
    match param.self_kind {
        SelfKind::Value => "self".to_string(),
        SelfKind::Ref => "&self".to_string(),
        SelfKind::MutRef => "&mut self".to_string(),
        SelfKind::None => {
            format!("{}: {}", param.name, render_type(&param.ty))
        }
    }
}

fn render_interface_method_signature(m: &ast::Function) -> String {
    let mut sig = String::new();
    if m.is_async {
        sig.push_str("async ");
    }
    sig.push_str("fn ");
    sig.push_str(&m.name);
    sig.push('(');
    for (i, param) in m.params.iter().enumerate() {
        if i > 0 {
            sig.push_str(", ");
        }
        sig.push_str(&render_param(param));
    }
    sig.push(')');
    if let Some(ret) = &m.return_type {
        sig.push_str(" -> ");
        sig.push_str(&render_type(ret));
    }
    sig
}

/// Parse a bundled stdlib source. Bundled stdlib must always parse cleanly;
/// a recovered lex or parse error here is a compiler bug, so fail loudly
/// rather than silently produce partial docs (matches `parse_stdlib`
/// in `loader.rs`).
fn parse_stdlib_for_doc(label: &str, source: &str) -> ParseResult {
    let parsed = parse(source);
    assert!(
        parsed.lex_errors.is_empty(),
        "stdlib '{label}' must lex cleanly: {:?}",
        parsed.lex_errors,
    );
    assert!(
        parsed.errors.is_empty(),
        "stdlib '{label}' must parse cleanly: {:?}",
        parsed.errors,
    );
    parsed
}

/// The source of a program that loads the stdlib module `module_name`, for the
/// [`Semantics`] its page reads.
#[must_use]
pub fn stdlib_doc_entry(module_name: &str) -> String {
    use_declaration("_", module_name)
}

/// Extract documentation from a stdlib module by name.
///
/// For `core:prelude`, follows `pub use` re-exports and merges items from
/// the sub-modules into a single `DocModule`. For other modules, extracts
/// docs directly from the source. `include_private` is as in
/// [`extract_doc`].
///
/// Returns `None` if the module name is not a known stdlib module. `sem`
/// analyzes [`stdlib_doc_entry`] for `module_name`.
#[must_use]
pub fn extract_stdlib_doc(
    module_name: &str,
    include_private: bool,
    sem: &Semantics,
) -> Option<DocModule> {
    let source = stdlib::get_stdlib_module(module_name)?;
    let parsed = parse_stdlib_for_doc(module_name, source);
    let scope = DocScope::new(sem, module_name);
    let mut doc = extract_doc_filtered(
        &parsed.ast,
        &parsed.trivia,
        source,
        module_name,
        include_private,
        false,
        &scope,
    );

    // For modules with pub use re-exports, follow them to get the actual items
    let reexport_sources = collect_pub_use_sources(&parsed.ast);
    if !reexport_sources.is_empty() {
        let exported_names = collect_pub_use_names(&parsed.ast);
        for reexport_source in &reexport_sources {
            let sub_source = reexported_stdlib_module(module_name, reexport_source);
            let sub_parsed = parse_stdlib_for_doc(reexport_source, sub_source);
            // Admit `internal` items so a `pub use` re-export can publish
            // them, but keep `include_private = false` to hide their fields.
            let sub_doc = extract_doc_filtered(
                &sub_parsed.ast,
                &sub_parsed.trivia,
                sub_source,
                reexport_source,
                false,
                true,
                &scope.at(reexport_source),
            );
            merge_reexported_items(&mut doc, &sub_doc, &exported_names);
        }
    }

    // Follow `use _ from "..."` (side-effect imports) to collect impl blocks on primitive types
    let side_effect_sources = collect_side_effect_import_sources(&parsed.ast);
    for se_source in &side_effect_sources {
        if let Some(sub_source) = stdlib::get_stdlib_module(se_source) {
            let sub_parsed = parse_stdlib_for_doc(se_source, sub_source);
            let prim_types = collect_primitive_types_from_module(
                &sub_parsed.ast,
                include_private,
                &scope.at(se_source),
            );
            merge_primitive_types(&mut doc.primitive_types, prim_types);
        }
    }

    // Also collect from any pub use re-export sources that may have primitive impls
    for reexport_source in &reexport_sources {
        let sub_source = reexported_stdlib_module(module_name, reexport_source);
        let sub_parsed = parse_stdlib_for_doc(reexport_source, sub_source);
        let sub_scope = scope.at(reexport_source);
        // Recursively follow side-effect imports from re-exported sub-modules
        let sub_se_sources = collect_side_effect_import_sources(&sub_parsed.ast);
        for sub_se in &sub_se_sources {
            if let Some(se_source) = stdlib::get_stdlib_module(sub_se) {
                let se_parsed = parse_stdlib_for_doc(sub_se, se_source);
                let prim_types = collect_primitive_types_from_module(
                    &se_parsed.ast,
                    include_private,
                    &sub_scope.at(sub_se),
                );
                merge_primitive_types(&mut doc.primitive_types, prim_types);
            }
        }
        // Also check the re-exported module itself
        let prim_types =
            collect_primitive_types_from_module(&sub_parsed.ast, include_private, &sub_scope);
        merge_primitive_types(&mut doc.primitive_types, prim_types);
    }

    Some(doc)
}

/// The source of a module a stdlib module re-exports. The page follows only
/// Wado source, so a re-export from anything else, such as a component asset,
/// would publish nothing for the names it re-exports.
fn reexported_stdlib_module(module_name: &str, reexport_source: &str) -> &'static str {
    stdlib::get_stdlib_module(reexport_source).unwrap_or_else(|| {
        panic!("{module_name} re-exports `{reexport_source}`, which is not a stdlib module")
    })
}

/// Collect source paths from `pub use { ... } from "source"` declarations.
fn collect_pub_use_sources(module: &Module) -> Vec<String> {
    let mut sources = IndexSet::default();
    for u in module.use_decls() {
        if u.visibility.is_public() && !u.items.iter().any(|i| matches!(i, UseItem::Wildcard)) {
            // A module re-exported by two statements is still one module, and
            // the names are collected across all of them; walking it twice
            // would publish every item it names twice.
            sources.insert(u.source.value.clone());
        }
    }
    sources.into_iter().collect()
}

/// Collect item names from `pub use { Name1, Name2 } from "..."` declarations.
fn collect_pub_use_names(module: &Module) -> IndexSet<String> {
    let mut names = IndexSet::default();
    for u in module.use_decls() {
        if u.visibility.is_public() {
            for use_item in &u.items {
                match use_item {
                    UseItem::Simple { name, alias, .. } => {
                        names.insert(bound_name(name, alias.as_ref()).to_string());
                    }
                    UseItem::InterfaceFunctions { interface_name, .. } => {
                        names.insert(interface_name.clone());
                    }
                    UseItem::Wildcard | UseItem::Namespace(_) => {}
                }
            }
        }
    }
    names
}

/// Rewrite a re-exported item's signature to read `pub`: the re-export
/// publishes it regardless of its own modifier.
fn promote_reexport_signature(sig: &str) -> String {
    if let Some(rest) = sig.strip_prefix("internal ") {
        format!("pub {rest}")
    } else if sig.starts_with("pub ") || sig.starts_with("export ") {
        sig.to_string()
    } else {
        format!("pub {sig}")
    }
}

/// Merge re-exported sub-module items into the parent doc, presented as `pub`
/// (see [`promote_reexport_signature`]).
fn merge_reexported_items(parent: &mut DocModule, child: &DocModule, names: &IndexSet<String>) {
    macro_rules! merge {
        ($field:ident, $it:ident => $key:expr) => {
            for $it in &child.$field {
                let key: &str = $key;
                if names.contains(key) {
                    let mut cloned = $it.clone();
                    cloned.signature = promote_reexport_signature(&cloned.signature);
                    parent.$field.push(cloned);
                }
            }
        };
    }
    merge!(traits, it => &it.name);
    merge!(structs, it => &it.name);
    merge!(types, it => &it.name);
    merge!(globals, it => &it.name);
    merge!(enums, it => &it.name);
    merge!(variants, it => &it.name);
    merge!(flags, it => &it.name);
    merge!(effects, it => &it.name);
    merge!(resources, it => &it.name);
    merge!(functions, it => &it.name);
}

/// Merge primitive impl entries, combining methods for the same type name.
fn merge_primitive_types(target: &mut Vec<DocPrimitiveType>, source: Vec<DocPrimitiveType>) {
    for src in source {
        if let Some(existing) = target.iter_mut().find(|t| t.name == src.name) {
            existing.impls.extend(src.impls);
        } else {
            target.push(src);
        }
    }
}

/// What the `impl` blocks on `type_name` declare: the inherent blocks' constants
/// and methods, and each trait impl.
fn collect_impl_members(
    type_name: &str,
    impls: &[DocImpl],
    include_private: bool,
) -> DocImplMembers {
    let mut members = DocImplMembers::default();
    for DocImpl {
        block: i,
        method_contracts,
    } in impls
    {
        if type_head_name(&i.ty) != Some(type_name) {
            continue;
        }
        let methods = i.methods.iter().zip(method_contracts);

        if let Some(ref trait_ty) = i.trait_type {
            let methods: Vec<DocFunction> = methods
                .map(|(m, contracts)| build_doc_function_with(m, contracts.clone()))
                .collect();
            if methods.is_empty() {
                continue;
            }
            members.trait_impls.push(DocTraitImpl {
                signature: format!("impl {} for {}", render_type(trait_ty), render_type(&i.ty)),
                methods,
            });
        } else {
            for c in &i.constants {
                if include_private || c.visibility.is_public() {
                    members.constants.push(build_doc_const(c));
                }
            }
            for (m, contracts) in methods {
                if include_private || m.visibility.is_public() || m.is_export {
                    members
                        .methods
                        .push(build_doc_function_with(m, contracts.clone()));
                }
            }
        }
    }
    members
}

fn build_doc_const(c: &AssociatedConst) -> DocFunction {
    let mut sig = String::new();
    if c.visibility.is_public() {
        sig.push_str("pub ");
    }
    sig.push_str("const ");
    sig.push_str(&c.name);
    sig.push_str(": ");
    unparse_type_into(&c.ty, &mut sig);
    DocFunction {
        name: c.name.clone(),
        signature: sig,
        attrs: Vec::new(),
        contracts: Vec::new(),
        doc: c.doc.clone(),
    }
}

/// Collect `use _ from "..."` (side-effect import) source paths.
fn collect_side_effect_import_sources(module: &Module) -> Vec<String> {
    let mut sources = Vec::new();
    for u in module.use_decls() {
        if u.items.iter().any(|i| matches!(i, UseItem::Wildcard)) {
            sources.push(u.source.value.clone());
        }
    }
    sources
}

/// Collect `impl` blocks on primitive types from a parsed module, grouping by type name.
fn collect_primitive_types_from_module(
    module: &Module,
    include_private: bool,
    scope: &DocScope,
) -> Vec<DocPrimitiveType> {
    let impls = documented_impls(module, include_private, scope);
    let mut by_name: IndexMap<&str, DocPrimitiveType> = IndexMap::default();

    for prim_name in PrimitiveType::all_primitive_names() {
        let members = collect_impl_members(prim_name, &impls, include_private);
        if members.is_empty() {
            continue;
        }
        by_name
            .entry(prim_name)
            .or_insert_with(|| DocPrimitiveType {
                name: prim_name.to_string(),
                doc: None,
                impls: DocImplMembers::default(),
            })
            .impls
            .extend(members);
    }

    by_name.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze;
    use futures::executor::block_on;
    use serde_json::{Value, to_value};
    use wado_compiler::kiln::InvocationIndex;
    use wado_lsp::test_support::in_memory_host;

    /// The public page of `source`.
    fn page(source: &str) -> DocModule {
        page_importing(source, &[], false)
    }

    /// The `--all` page of `source`.
    fn full_page(source: &str) -> DocModule {
        page_importing(source, &[], true)
    }

    /// The page of `source`, beside the `(path, source)` files of `deps`.
    fn page_importing(source: &str, deps: &[(&str, &str)], include_private: bool) -> DocModule {
        let sem = analyzed(source, deps);
        extract_doc(source, "demo", include_private, &sem)
    }

    fn stdlib_page(module: &str, include_private: bool) -> DocModule {
        let sem = analyzed(&stdlib_doc_entry(module), &[]);
        extract_stdlib_doc(module, include_private, &sem).expect("a stdlib module")
    }

    fn analyzed(source: &str, deps: &[(&str, &str)]) -> Semantics {
        let host = in_memory_host(deps);
        block_on(analyze(
            source,
            &host,
            || host.has_errors(),
            Some("./demo.wado"),
            InvocationIndex::new(),
        ))
        .unwrap_or_else(|| panic!("the program has errors: {:?}", host.diagnostics()))
    }

    fn signatures(functions: &[DocFunction]) -> Vec<&str> {
        functions.iter().map(|f| f.signature.as_str()).collect()
    }

    fn trait_impls(impls: &DocImplMembers) -> Vec<&str> {
        let impls = impls.trait_impls.iter();
        impls.map(|ti| ti.signature.as_str()).collect()
    }

    #[test]
    fn a_module_doc_is_its_text() {
        assert_eq!(page("//! Scales a * b.\n").doc.unwrap(), "Scales a * b.");
        for marker in ["-", "*", "+"] {
            let doc = page(&format!(
                "//! Notes:\n//! {marker} first\n//!   continued\n//!   {marker} nested\n"
            ));
            assert_eq!(
                doc.doc.unwrap(),
                format!("Notes:\n{marker} first\n  continued\n  {marker} nested")
            );
        }
        assert_eq!(page("pub fn f() {}\n").doc, None);
    }

    #[test]
    fn a_newtype_lists_its_impls() {
        let doc = page(
            "/// Bytes.\npub type Bytes = List<u8>;\n\n\
             impl Bytes {\n    /// The first byte.\n    pub fn head(&self) -> u8 { return self[0]; }\n}\n\n\
             pub trait Sized2 with () {\n    fn size(&self) -> i32;\n}\n\n\
             impl Sized2 for Bytes {\n    fn size(&self) -> i32 { return self.len(); }\n}\n",
        );
        let [bytes] = doc.types.as_slice() else {
            panic!("{:?}", doc.types)
        };
        assert_eq!(bytes.signature, "pub type Bytes = List<u8>");
        assert_eq!(bytes.base_type.as_deref(), Some("List<u8>"));
        assert_eq!(bytes.doc.as_deref(), Some("Bytes."));
        assert_eq!(
            signatures(&bytes.impls.methods),
            ["pub fn head(&self) -> u8"]
        );
        assert_eq!(
            bytes.impls.methods[0].doc.as_deref(),
            Some("The first byte.")
        );
        assert_eq!(trait_impls(&bytes.impls), ["impl Sized2 for Bytes"]);
        assert_eq!(
            signatures(&bytes.impls.trait_impls[0].methods),
            ["fn size(&self) -> i32"]
        );
    }

    #[test]
    fn a_variant_an_enum_and_flags_list_their_impls() {
        let doc = page(
            "pub variant Shape {\n    Dot,\n    Disc(f64),\n}\n\n\
             impl Shape {\n    pub fn area(&self) -> f64 { return 0.0; }\n}\n\n\
             pub enum Hue {\n    Red,\n}\n\n\
             impl Hue {\n    pub const FIRST: Hue = Hue::Red;\n}\n\n\
             pub flags Mode {\n    Read,\n}\n\n\
             impl Mode {\n    pub fn readable(&self) -> bool { return true; }\n}\n",
        );
        let shape = &doc.variants[0];
        let cases: Vec<&str> = shape.cases.iter().map(|c| c.signature.as_str()).collect();
        assert_eq!(cases, ["Dot", "Disc(f64)"]);
        assert_eq!(
            signatures(&shape.impls.methods),
            ["pub fn area(&self) -> f64"]
        );
        let hue = &doc.enums[0];
        assert_eq!(hue.cases[0].name, "Red");
        assert_eq!(signatures(&hue.impls.constants), ["pub const FIRST: Hue"]);
        let mode = &doc.flags[0];
        assert_eq!(mode.members[0].name, "Read");
        assert_eq!(
            signatures(&mode.impls.methods),
            ["pub fn readable(&self) -> bool"]
        );
    }

    #[test]
    fn a_resource_lists_its_impls() {
        let doc = page(
            "pub resource Conn {\n    fn close(&self);\n}\n\n\
             impl Conn {\n    pub const LIMIT: i32 = 4;\n}\n\n\
             pub affine trait Named with () {\n    fn label(&self) -> i32;\n}\n\n\
             impl Named for Conn {\n    fn label(&self) -> i32 { return 0; }\n}\n",
        );
        let conn = &doc.resources[0];
        assert_eq!(signatures(&conn.operations), ["fn close(&self)"]);
        assert_eq!(signatures(&conn.impls.constants), ["pub const LIMIT: i32"]);
        assert_eq!(trait_impls(&conn.impls), ["impl Named for Conn"]);
    }

    /// A resource's operations and its `impl` methods are two keys of its JSON
    /// object: one key holding both would leave a parser one of them.
    #[test]
    fn a_resource_json_keeps_operations_and_methods_apart() {
        let doc = page(
            "pub resource Conn {\n    fn close(&self);\n}\n\n\
             impl Conn {\n    pub fn open() -> i32 { return 0; }\n}\n",
        );
        let json: Value = to_value(&doc).unwrap();
        let conn = &json["resources"][0];
        assert_eq!(conn["operations"][0]["name"], "close", "{json}");
        assert_eq!(conn["methods"][0]["name"], "open", "{json}");
    }

    /// An impl owes each associated type as it owes each method: its parameters,
    /// its bounds and `affine` included.
    #[test]
    fn a_trait_documents_its_associated_types_as_declared() {
        let doc = page(
            "pub trait Elem {}\n\npub trait Len {}\n\npub trait Store {\n    /// What it holds.\n    type Buf<E: Elem>: Len;\n    affine type Plain;\n}\n",
        );
        let [buf, plain] = doc.traits[2].associated_types.as_slice() else {
            panic!("{:?}", doc.traits)
        };
        assert_eq!(buf.signature, "type Buf<E: Elem>: Len");
        assert_eq!(buf.doc.as_deref(), Some("What it holds."));
        assert_eq!(plain.signature, "affine type Plain");
    }

    /// The `export(…)` targets parse ahead of the `fn`, yet the doc comment
    /// above them is the function's.
    #[test]
    fn an_export_mapping_keeps_the_doc_comment_of_its_function() {
        let doc = page(
            "use { Command } from \"wasi:cli\";\n\n/// The entry.\nexport(Command::run) fn main() {}\n",
        );
        assert_eq!(doc.functions[0].signature, "export(Command::run) fn main()");
        assert_eq!(doc.functions[0].doc.as_deref(), Some("The entry."));
    }

    #[test]
    fn a_struct_hides_what_is_private() {
        let source = "pub struct Limit {\n    /// The most.\n    pub max: i32,\n    used: i32,\n}\n\n\
                      impl Limit {\n    pub const MAX: i32 = 99;\n    const MIN: i32 = 1;\n\n    \
                      pub fn get(&self) -> i32 { return self.used; }\n    \
                      fn left(&self) -> i32 { return self.max - self.used; }\n}\n\n\
                      internal struct Inner {}\n";
        let fields = |s: &DocStruct| -> Vec<String> {
            let fields = s.fields.iter();
            fields.map(|f| format!("{}: {}", f.name, f.ty)).collect()
        };

        let doc = page(source);
        let [limit] = doc.structs.as_slice() else {
            panic!("{:?}", doc.structs)
        };
        assert_eq!(limit.head(), "pub struct Limit");
        assert_eq!(fields(limit), ["max: i32"]);
        assert_eq!(limit.fields[0].doc.as_deref(), Some("The most."));
        assert!(limit.has_private_fields);
        assert_eq!(signatures(&limit.impls.constants), ["pub const MAX: i32"]);
        assert_eq!(
            signatures(&limit.impls.methods),
            ["pub fn get(&self) -> i32"]
        );

        let doc = full_page(source);
        let [limit, inner] = doc.structs.as_slice() else {
            panic!("{:?}", doc.structs)
        };
        assert_eq!(fields(limit), ["max: i32", "used: i32"]);
        assert!(!limit.has_private_fields);
        assert_eq!(
            signatures(&limit.impls.constants),
            ["pub const MAX: i32", "const MIN: i32"]
        );
        assert_eq!(
            signatures(&limit.impls.methods),
            ["pub fn get(&self) -> i32", "fn left(&self) -> i32"]
        );
        assert_eq!(inner.name, "Inner");
    }

    /// A reader who cannot name a trait cannot call its methods, so the public
    /// page lists no impl of one.
    #[test]
    fn an_impl_of_a_private_trait_is_left_out() {
        let source = "trait Hidden {\n    fn hidden(&self) -> i32;\n}\n\n\
                      pub trait Shown {\n    fn shown(&self) -> i32;\n}\n\n\
                      pub struct Gauge {\n    value: i32,\n}\n\n\
                      impl Hidden for Gauge {\n    fn hidden(&self) -> i32 { return self.value; }\n}\n\n\
                      impl Shown for Gauge {\n    fn shown(&self) -> i32 { return self.value; }\n}\n";
        let doc = page(source);
        assert_eq!(trait_impls(&doc.structs[0].impls), ["impl Shown for Gauge"]);
        let [shown] = doc.traits.as_slice() else {
            panic!("{:?}", doc.traits)
        };
        assert_eq!(shown.name, "Shown");
        assert_eq!(
            trait_impls(&full_page(source).structs[0].impls),
            ["impl Hidden for Gauge", "impl Shown for Gauge"]
        );
    }

    /// The trait and its impl reach the page from different modules, so the
    /// page follows the `use` to the trait's declaration, under any spelling.
    #[test]
    fn an_impl_of_an_imported_internal_trait_is_left_out() {
        let dep = "internal trait Hidden {\n    fn hidden(&self) -> i32;\n}\n\n\
                   internal use { Hidden as Veiled } from \"./veiled.wado\";\n\n\
                   pub trait Shown {\n    fn shown(&self) -> i32;\n}\n";
        let veiled = "internal trait Hidden {\n    fn hidden(&self) -> i32;\n}\n";
        let source = "use { Hidden, Veiled as Masked, Shown as Visible } from \"./dep.wado\";\n\
                      use dep from \"./dep.wado\";\n\n\
                      pub struct Gauge {\n    value: i32,\n}\n\n\
                      pub struct Meter {\n    value: i32,\n}\n\n\
                      impl Hidden for Gauge {\n    fn hidden(&self) -> i32 { return self.value; }\n}\n\n\
                      impl Masked for Gauge {\n    fn hidden(&self) -> i32 { return self.value; }\n}\n\n\
                      impl dep::Hidden for Meter {\n    fn hidden(&self) -> i32 { return self.value; }\n}\n\n\
                      impl Visible for Gauge {\n    fn shown(&self) -> i32 { return self.value; }\n}\n\n\
                      impl dep::Shown for Meter {\n    fn shown(&self) -> i32 { return self.value; }\n}\n";
        let deps = [("./dep.wado", dep), ("./veiled.wado", veiled)];
        let doc = page_importing(source, &deps, false);
        let [gauge, meter] = doc.structs.as_slice() else {
            panic!("{:?}", doc.structs)
        };
        assert_eq!(trait_impls(&gauge.impls), ["impl Visible for Gauge"]);
        assert_eq!(trait_impls(&meter.impls), ["impl dep::Shown for Meter"]);
    }

    /// A caller owes the contract, so the page states it.
    #[test]
    fn a_function_documents_its_contract() {
        let doc = page(
            "pub fn half(n: i32) -> i32\n    contract n % 2 == 0, \"n must be even\"\n{\n    return n / 2;\n}\n",
        );
        assert_eq!(
            doc.functions[0].contracts,
            ["contract n % 2 == 0, \"n must be even\""]
        );
    }

    /// A trait method's clauses live in a hidden holder, which is no method.
    #[test]
    fn a_trait_method_documents_its_contract() {
        let doc = page(
            "pub trait Pick with () {\n    fn size(&self) -> i32;\n\n    fn pick(&self, i: i32) -> i32\n        contract 0 <= i < self.size();\n}\n",
        );
        let [size, pick] = doc.traits[0].methods.as_slice() else {
            panic!("{:?}", doc.traits[0].methods)
        };
        assert_eq!(size.contracts, Vec::<String>::new());
        assert_eq!(pick.contracts, ["contract 0 <= i < self.size()"]);
    }

    /// A trait's clauses bind every impl of it, wherever the trait is declared,
    /// and read under the names the impl's own signature declares.
    #[test]
    fn an_impl_method_documents_its_trait_methods_contract() {
        let dep = "pub trait Pick with () {\n    fn pick(&self, i: i32) -> i32\n        contract i >= 0;\n}\n";
        let source = "use { Pick } from \"./dep.wado\";\nuse dep from \"./dep.wado\";\n\n\
                      pub struct Deck {\n    top: i32,\n}\n\n\
                      pub struct Hand {\n    top: i32,\n}\n\n\
                      impl Pick for Deck {\n    fn pick(&self, i: i32) -> i32 { return self.top + i; }\n}\n\n\
                      impl dep::Pick for Hand {\n    fn pick(&self, j: i32) -> i32 { let i = j; return self.top + i; }\n}\n";
        let doc = page_importing(source, &[("./dep.wado", dep)], false);
        let contracts = |s: &DocStruct| s.impls.trait_impls[0].methods[0].contracts.clone();
        assert_eq!(contracts(&doc.structs[0]), ["contract i >= 0"]);
        assert_eq!(contracts(&doc.structs[1]), ["contract j >= 0"]);
    }

    /// Every kind of item states its type parameters as declared.
    #[test]
    fn type_parameters_are_as_declared() {
        let doc = page(
            "pub trait Combine<Rhs = Self> {\n    fn combine(&self, rhs: &Rhs) -> i32;\n}\n\n\
             pub variant Held<affine T: Ord> {\n    Empty,\n    Full(T),\n}\n",
        );
        assert_eq!(doc.traits[0].signature, "pub trait Combine<Rhs = Self>");
        assert_eq!(doc.variants[0].signature, "pub variant Held<affine T: Ord>");
    }

    #[test]
    fn synopses_are_dedented_in_source_order() {
        let doc = page(
            "#[synopsis]\ntest {\n    if true {\n        let _a = 1;\n    }\n}\n\n\
             test {\n    let _plain = 0;\n}\n\n\
             #[synopsis]\n#[expect_trap]\ntest {\n    panic(\"boom\");\n}\n\n\
             #[synopsis]\n#[TODO]\ntest {\n    let _b = 2;\n}\n",
        );
        assert_eq!(
            doc.synopsis,
            [
                "if true {\n    let _a = 1;\n}",
                "panic(\"boom\");",
                "let _b = 2;"
            ]
        );
    }

    #[test]
    fn a_stdlib_page_hides_private_methods_unless_asked() {
        let has_helper = |include_private| {
            let doc = stdlib_page("core:cbor", include_private);
            let mut methods = doc.structs.iter().flat_map(|s| &s.impls.methods);
            methods.any(|m| m.name == "append_bytes")
        };
        assert!(!has_helper(false));
        assert!(has_helper(true));
    }

    /// The prelude publishes its items from other modules, and the primitives'
    /// methods from modules it imports for their `impl` blocks alone.
    #[test]
    fn the_prelude_page_has_what_it_re_exports() {
        let doc = stdlib_page("core:prelude", false);
        let option = doc.variants.iter().find(|v| v.name == "Option");
        let option = option.expect("Option");
        assert!(option.signature.starts_with("pub variant Option<"));
        assert!(option.impls.methods.iter().any(|m| m.name == "unwrap_or"));
        let i32s: Vec<_> = (doc.primitive_types.iter())
            .filter(|p| p.name == "i32")
            .collect();
        let [i32_page] = i32s.as_slice() else {
            panic!("{i32s:?}")
        };
        assert!(i32_page.impls.constants.iter().any(|c| c.name == "MAX"));
    }

    #[test]
    fn a_program_with_an_error_has_no_page() {
        let host = in_memory_host(&[]);
        let source = "pub fn f() -> i32 { return \"\"; }\n";
        let sem = block_on(analyze(
            source,
            &host,
            || host.has_errors(),
            Some("./demo.wado"),
            InvocationIndex::new(),
        ));
        assert!(sem.is_none());
        assert!(host.has_errors());
    }
}
