//! Builtin function registry for compiler intrinsics
//!
//! This module collects function signatures from lib/core/builtin.wado
//! and provides type information for code generation.

use crate::hashmap::IndexMap;
use std::cell::RefCell;

use crate::ast;
use crate::ast::{Attribute, CmBoundary, Function, Module, Type};
use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::elaborator::sig::call_type;
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::{ARRAY_TYPE_NAME, RefKind};
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;

/// Information about a builtin function
#[derive(Debug, Clone)]
pub struct BuiltinFunctionInfo {
    /// Function name (e.g., "`stream_new`")
    pub name: String,
    /// Canonical name from #[canonical("...")] attribute (e.g., "stream-new")
    /// None means this builtin compiles to Wasm instructions directly
    pub canonical_name: Option<String>,
    /// Import namespace from #[namespace("...")] attribute (default: "wasi")
    /// Only relevant for functions with `canonical_name`
    pub namespace: String,
    /// Generic type parameters (e.g., `T` for `fn array_new<T>`), in order
    pub type_params: Vec<TypeId>,
    /// Parameter types (resolved to `TypeIds`)
    pub params: Vec<(String, TypeId)>,
    /// The type of a call (resolved to `TypeId`, UNIT for void functions): the
    /// place, for a function that lends one.
    pub return_type: TypeId,
    /// Whether this function diverges (returns !)
    pub diverges: bool,
}

/// Registry of builtin functions for code generation
///
/// Collects function signatures from core:builtin and provides:
/// - Type lookup for `builtin::` calls
/// - Parameter validation (future)
#[derive(Debug, Default, Clone)]
pub struct BuiltinRegistry {
    /// Keyed by the declaring module first: a wasm asset may export any name,
    /// one `core:builtin` declares included.
    functions: IndexMap<ModuleSource, IndexMap<String, BuiltinFunctionInfo>>,
    /// How each function that lends its result does.
    lending: IndexMap<DefId, RefKind>,
}

impl BuiltinRegistry {
    /// Create a new empty registry
    pub fn new() -> Self {
        Self::default()
    }

    /// Register every function signature `core:builtin` declares, its types
    /// resolved to `TypeId`s in `type_table`.
    pub fn build(builtin: &Module, type_table: &RefCell<TypeTable>) -> Self {
        let mut registry = Self::new();
        let source = ModuleSource::builtin();
        for func in builtin.functions() {
            let name = &func.name;
            assert!(
                Intrinsic::declared_as(name).is_some(),
                "`builtin::{name}` is an `Intrinsic`"
            );
            registry.register(&source, func, type_table);
        }
        registry
    }

    /// Register the `#[canonical(...)]` bodiless functions of the wasm asset
    /// `source`, so a call to one lowers to an import as a `core:builtin` one does.
    pub fn register_wasm_module(
        &mut self,
        source: &ModuleSource,
        module: &ast::Module,
        type_table: &RefCell<TypeTable>,
    ) {
        assert!(source.is_wasm_asset(), "{source} is not a wasm asset");
        for func in module.functions() {
            if func.body.is_none() && func.attrs.iter().any(is_canonical_builtin) {
                self.register(source, func, type_table);
            }
        }
    }

    /// Register a builtin function from a parsed function declaration
    fn register(
        &mut self,
        source: &ModuleSource,
        func: &Function,
        type_table: &RefCell<TypeTable>,
    ) {
        let owner = type_table.borrow().defs().def_at(func.id);
        let lends = func.lends();
        if let Some(kind) = lends {
            self.lending.insert(owner, kind);
        }
        let type_params: Vec<(String, TypeId)> = {
            let mut table = type_table.borrow_mut();
            func.type_params
                .iter()
                .filter(|p| p.is_real_type_param())
                .zip(0..)
                .map(|(p, index)| {
                    let id = table.make_type_param(owner, p.name.clone(), index);
                    (p.name.clone(), id)
                })
                .collect()
        };

        let params: Vec<(String, TypeId)> = func
            .params
            .iter()
            .map(|p| {
                let type_id = Self::resolve_type(&p.ty, &type_params, type_table);
                (p.name.clone(), type_id)
            })
            .collect();

        let (return_type, diverges) = if let Some(ref ty) = func.return_type {
            // Check if it's the never type (!)
            if matches!(ty, Type::Named(named) if named.name == "!") {
                (TypeTable::NEVER, true)
            } else {
                let written = Self::resolve_type(ty, &type_params, type_table);
                let called = call_type(Some(written), lends, &type_table.borrow());
                (called.expect("a written type has a call's"), false)
            }
        } else {
            (TypeTable::UNIT, false)
        };

        // Extract canonical info from `#[canonical("namespace", "name")]`.
        // The parser is the single source of truth for this attribute's shape;
        // a malformed form (`#[canonical(...)]` without two string arguments)
        // never reaches `CmBoundary::Canonical`, so the function falls back to
        // the Wasm-instruction default below.
        let (namespace, canonical_name) = func
            .attrs
            .iter()
            .find_map(|a| match &a.cm_boundary {
                Some(CmBoundary::Canonical { namespace, name }) => {
                    Some((namespace.clone(), Some(name.clone())))
                }
                Some(CmBoundary::Import(_) | CmBoundary::WorldImport(_) | CmBoundary::Name(_))
                | None => None,
            })
            .unwrap_or_else(|| ("wasi".to_string(), None));

        let info = BuiltinFunctionInfo {
            name: func.name.clone(),
            canonical_name,
            namespace,
            type_params: type_params.into_iter().map(|(_, id)| id).collect(),
            params,
            return_type,
            diverges,
        };

        self.functions
            .entry(source.clone())
            .or_default()
            .insert(func.name.clone(), info);
    }

    /// The `TypeId` a `core:builtin` signature type names.
    fn resolve_type(
        ty: &Type,
        type_params: &[(String, TypeId)],
        type_table: &RefCell<TypeTable>,
    ) -> TypeId {
        match ty {
            Type::Named(named) => {
                if let Some(&(_, param)) = type_params.iter().find(|(p, _)| p == &named.name) {
                    return param;
                }
                if let Some(id) = TypeTable::primitive_by_name(&named.name) {
                    return id;
                }
                // The prelude structs `core:builtin` imports; nothing here reads
                // its import list.
                match named.name.as_str() {
                    "i128" => type_table
                        .borrow_mut()
                        .make_compiler_struct(CompilerItem::I128),
                    "u128" => type_table
                        .borrow_mut()
                        .make_compiler_struct(CompilerItem::U128),
                    "Formatter" => type_table
                        .borrow_mut()
                        .make_compiler_struct(CompilerItem::Formatter),
                    "String" => type_table
                        .borrow_mut()
                        .make_compiler_struct(CompilerItem::String),
                    "ByteList" => type_table.borrow_mut().make_byte_list(),
                    other => panic!("core:builtin names unknown type `{other}`"),
                }
            }
            // `Array<T>` is the user-facing spelling of the raw GC array
            // builtin; the builtin module's own signatures use it.
            Type::Generic(g) if g.name == ARRAY_TYPE_NAME => {
                let [element] = g.args.as_slice() else {
                    panic!("core:builtin writes `Array` without one type argument");
                };
                let element_type = Self::resolve_type(element, type_params, type_table);
                type_table
                    .borrow_mut()
                    .intern(ResolvedType::BuiltinArray(element_type))
            }
            Type::Generic(g) if matches!(g.name.as_str(), "Stream" | "Future") => {
                let [payload] = g.args.as_slice() else {
                    panic!("core:builtin writes `{}` without one type argument", g.name);
                };
                let payload = Self::resolve_type(payload, type_params, type_table);
                let mut type_table = type_table.borrow_mut();
                if g.name == "Stream" {
                    type_table.make_stream(payload)
                } else {
                    type_table.make_future(payload)
                }
            }
            Type::Tuple(elements) => {
                let element_types: Vec<TypeId> = elements
                    .iter()
                    .map(|t| Self::resolve_type(t, type_params, type_table))
                    .collect();
                type_table.borrow_mut().make_tuple(element_types)
            }
            Type::Reference(inner) => {
                let inner_id = Self::resolve_type(inner, type_params, type_table);
                type_table.borrow_mut().make_ref(inner_id)
            }
            Type::MutReference(inner) => {
                let inner_id = Self::resolve_type(inner, type_params, type_table);
                type_table.borrow_mut().make_mut_ref(inner_id)
            }
            Type::Function(f) => {
                assert!(
                    f.effects.is_empty(),
                    "core:builtin writes an effectful fn type"
                );
                let params = f
                    .params
                    .iter()
                    .map(|t| Self::resolve_type(t, type_params, type_table))
                    .collect();
                let return_type = Self::resolve_type(&f.return_type, type_params, type_table);
                (type_table.borrow_mut()).make_function(params, return_type, Vec::new())
            }
            other => panic!("core:builtin writes an unsupported type: {other:?}"),
        }
    }

    /// How a call of `function` lends its result, where it is registered and
    /// does.
    pub fn lends(&self, function: DefId) -> Option<RefKind> {
        self.lending.get(&function).copied()
    }

    /// The function `source` declares under `name`.
    pub fn get(&self, source: &ModuleSource, name: &str) -> Option<&BuiltinFunctionInfo> {
        self.functions.get(source)?.get(name)
    }

    /// What `core:builtin` declares of `intrinsic`, one a source can name.
    pub fn intrinsic(&self, intrinsic: Intrinsic) -> &BuiltinFunctionInfo {
        self.get(&ModuleSource::builtin(), intrinsic.name())
            .unwrap_or_else(|| panic!("core:builtin declares no `{intrinsic}`"))
    }
}

/// Returns true if the attribute is a well-formed `#[canonical(ns, name)]` that
/// marks a CM canonical built-in.
fn is_canonical_builtin(attr: &Attribute) -> bool {
    matches!(attr.cm_boundary, Some(CmBoundary::Canonical { .. }))
}
