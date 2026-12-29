//! Item-level resolution (structs, functions, methods, globals, variants, tests).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::ast::{self, Function, GlobalDecl, ReturnKeyword, SelfKind, Type};
use crate::attribute::{self, WIRE};
use crate::compiler_host::CompilerHost;
use crate::compiler_item::{
    CompilerItem, CompilerItemKind, RegisterError, Resolved, parse_compiler_item_attrs,
};
use crate::component_model::wado_primitive_name_to_cm;
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::Logger;
use crate::module_source::ModuleSource;
use crate::name::{
    FqTypeName, LocalMethodName, default_holder_name, display_generic_name, global_name,
};
use crate::resolve::Resolution;
use crate::tir::{
    AssocTypeSig, TirEffectOp, TirParam, TraitFrame, TraitRef, TypeId, impl_slot_end,
};
use crate::token::Span;
use crate::type_table::{DeclaredBound, DeclaredParam, TypeTable};

use super::held_mut_ref::Holder;
use super::infer_hole::InferHoleTable;
use super::pending_selection::Undecided;
use super::scope::{
    BinderInScope, BoundsOf, Scope, ScopedBound, TraitContext, TypeParamScope, param_decl,
};
use super::sem::BodyKey;
use super::sig::{DeclSig, MethodSig, call_type, own_effect_params};
use super::trait_query::SelfBinding;
use super::types::{ComponentLocalResource, FunctionContext, TypeError};
use super::tysys::TypeSystem;
use super::util;
use super::{AbstractSelections, Elaborator};
use crate::ast::{AssociatedTypeDecl, AstId, AstVisitor, Attribute, walk_expr, walk_stmt};
use crate::compiler_item::TraitAssocType;
use crate::defs::{DefId, DefKind};
use crate::elaborator::method_lookup::{ImplParamSlots, impl_target_args, impl_target_head_args};
use crate::elaborator::sem::decls::FunctionSig;
use crate::elaborator::sem::types::{DefaultHolderSig, MethodNames, site_params};
use crate::elaborator::sig;
use crate::elaborator::sig::{ImplSig, TraitMethod, TraitSig, own_params_of};
use crate::elaborator::trait_env::get_type_name_static;
use crate::hashmap;
use crate::name::{FqTraitName, test_function_name};
use crate::tir::{ResolvedType, StructDef, TirTypeParam, TypeArgMap, TypeParamId};

/// Extract the [`CompilerItem`] marker — if any — from a declaration's
/// `#[compiler_item("...")]` attributes, emitting a diagnostic for
/// each unrecognised name. Returns the first matched [`CompilerItem`]
/// (in attribute order); subsequent matches are silently dropped — a
/// declaration may carry at most one marker per the design contract.
pub(super) fn extract_compiler_item<H: CompilerHost>(
    attrs: &[Attribute],
    decl_span: Span,
    module_source: &ModuleSource,
    logger: &Logger<'_, H>,
) -> Option<CompilerItem> {
    let (items, unknown) = parse_compiler_item_attrs(attrs);
    for raw in unknown {
        let _ = logger.error_in(
            module_source,
            TypeError::CompilerItemAttr {
                message: format!("unknown compiler item `{raw}`"),
                span: decl_span,
            },
        );
    }
    items.into_iter().next()
}

/// Push a [`RegisterError`] into the diagnostic stream. Duplicate
/// registrations are kept as errors because they always indicate a
/// stdlib bug (two declarations claiming the same anchor); kind
/// mismatches are reported by [`check_kind`] before reaching this
/// path, so the error surface here is small.
fn report_register_error<H: CompilerHost>(
    err: RegisterError,
    span: Span,
    module_source: &ModuleSource,
    logger: &Logger<'_, H>,
) {
    let _ = logger.error_in(
        module_source,
        TypeError::CompilerItemAttr {
            message: err.to_string(),
            span,
        },
    );
}

/// Whether the declaration is the kind [`CompilerItem::expected_kind`] names,
/// reporting it when not. Where the attribute may be written is the attribute
/// schema's rule (`stdlib_only`), checked before elaboration.
fn check_compiler_item_kind<H: CompilerHost>(
    item: CompilerItem,
    actual_kind: CompilerItemKind,
    module_source: &ModuleSource,
    span: Span,
    logger: &Logger<'_, H>,
) -> bool {
    if item.expected_kind() != actual_kind {
        let _ = logger.error_in(
            module_source,
            TypeError::CompilerItemAttr {
                message: format!(
                    "`#[compiler_item(\"{name}\")]` expects a {expected}, but it is attached to a {actual}",
                    name = item.attr_name(),
                    expected = item.expected_kind(),
                    actual = actual_kind,
                ),
                span,
            },
        );
        return false;
    }
    true
}

/// Register the `#[compiler_item(...)]` annotation in `attrs`, if any, as
/// naming the declaration `resolved` describes.
fn register_annotated<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    attrs: &[Attribute],
    kind: CompilerItemKind,
    module_source: &ModuleSource,
    span: Span,
    logger: &Logger<'_, H>,
    resolved: impl FnOnce() -> Resolved,
) {
    let Some(item) = extract_compiler_item(attrs, span, module_source, logger) else {
        return;
    };
    if !check_compiler_item_kind(item, kind, module_source, span, logger) {
        return;
    }
    let resolved = resolved();
    if let Err(err) = type_table
        .borrow_mut()
        .compiler_items_mut()
        .register(item, resolved)
    {
        report_register_error(err, span, module_source, logger);
    }
}

/// Register a named type declaration's `#[compiler_item(...)]` annotation, if any.
pub(super) fn register_type_compiler_item<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    kind: CompilerItemKind,
    attrs: &[Attribute],
    decl: AstId,
    name: &str,
    module_source: &ModuleSource,
    span: Span,
    logger: &Logger<'_, H>,
) {
    register_annotated(type_table, attrs, kind, module_source, span, logger, || {
        let module_source = module_source.clone();
        let name = name.to_string();
        match kind {
            CompilerItemKind::Struct => Resolved::Struct {
                module_source,
                name,
                decl,
            },
            CompilerItemKind::Variant => Resolved::Variant {
                module_source,
                name,
                decl,
            },
            CompilerItemKind::Enum => Resolved::Enum {
                module_source,
                name,
                decl,
            },
            CompilerItemKind::Resource => Resolved::Resource {
                module_source,
                name,
                decl,
            },
            CompilerItemKind::Newtype => Resolved::Newtype {
                module_source,
                name,
                decl,
            },
            CompilerItemKind::BuiltinType => Resolved::BuiltinType {
                module_source,
                name,
                decl,
            },
            CompilerItemKind::Trait
            | CompilerItemKind::Function
            | CompilerItemKind::Method
            | CompilerItemKind::Field
            | CompilerItemKind::TupleFamily
            | CompilerItemKind::VariantCase
            | CompilerItemKind::EnumCase => panic!("`{kind:?}` is not a named type declaration"),
        }
    });
}

/// Register a struct's `#[compiler_item(...)]` annotations: the declaration's
/// and each field's, the field numbered by its position.
pub(super) fn register_struct_compiler_items<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    decl: &ast::StructDecl,
    module_source: &ModuleSource,
    logger: &Logger<'_, H>,
) {
    register_type_compiler_item(
        type_table,
        CompilerItemKind::Struct,
        &decl.attrs,
        decl.id,
        &decl.name,
        module_source,
        decl.span,
        logger,
    );
    for (field_index, field) in decl.fields.iter().enumerate() {
        register_annotated(
            type_table,
            &field.attrs,
            CompilerItemKind::Field,
            module_source,
            field.span,
            logger,
            || Resolved::Field {
                module_source: module_source.clone(),
                owner: type_table.borrow().defs().def_at(decl.id),
                field_index: field_index as u32,
            },
        );
    }

    check_struct_layout(&type_table.borrow(), decl, module_source, logger);
}

/// Report where a struct the compiler reads by field index departs from its
/// [`CompilerItem::layout`].
fn check_struct_layout<H: CompilerHost>(
    type_table: &TypeTable,
    decl: &ast::StructDecl,
    module_source: &ModuleSource,
    logger: &Logger<'_, H>,
) {
    let items = type_table.compiler_items();
    let Some(item) = items.type_item_of_decl(decl.id) else {
        return;
    };
    let report = |message, span| {
        let _ = logger.error_in(module_source, TypeError::CompilerItemAttr { message, span });
    };
    let layout = item.layout();
    let owner = type_table.defs().def_at(decl.id);
    for (field, index) in layout {
        if !items.is_field(*field, owner, *index) {
            let message = format!(
                "`{field}` must mark field {index} of `{}`, where the compiler reads it",
                decl.name
            );
            report(message, decl.span);
        }
    }
    if item.is_built_by_field() {
        for field in decl.fields.iter().skip(layout.len()) {
            let message = format!(
                "the compiler builds `{}` field by field, and knows no field `{}`",
                decl.name, field.name
            );
            report(message, field.span);
        }
    }
}

/// Register a variant's `#[compiler_item(...)]` annotations: the declaration's
/// and each case's, the case numbered by its position.
pub(super) fn register_variant_compiler_items<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    decl: &ast::VariantDecl,
    module_source: &ModuleSource,
    logger: &Logger<'_, H>,
) {
    register_type_compiler_item(
        type_table,
        CompilerItemKind::Variant,
        &decl.attrs,
        decl.id,
        &decl.name,
        module_source,
        decl.span,
        logger,
    );
    for (case_index, case) in decl.cases.iter().enumerate() {
        register_annotated(
            type_table,
            &case.attrs,
            CompilerItemKind::VariantCase,
            module_source,
            case.span,
            logger,
            || Resolved::VariantCase {
                module_source: module_source.clone(),
                parent_type: decl.name.clone(),
                name: case.name.clone(),
                case_index: case_index as u32,
            },
        );
    }
}

/// Register an enum's `#[compiler_item(...)]` annotations, as
/// [`register_variant_compiler_items`] does a variant's.
pub(super) fn register_enum_compiler_items<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    decl: &ast::EnumDecl,
    module_source: &ModuleSource,
    logger: &Logger<'_, H>,
) {
    register_type_compiler_item(
        type_table,
        CompilerItemKind::Enum,
        &decl.attrs,
        decl.id,
        &decl.name,
        module_source,
        decl.span,
        logger,
    );
    for (case_index, case) in decl.cases.iter().enumerate() {
        register_annotated(
            type_table,
            &case.attrs,
            CompilerItemKind::EnumCase,
            module_source,
            case.span,
            logger,
            || Resolved::EnumCase {
                module_source: module_source.clone(),
                parent_type: decl.name.clone(),
                name: case.name.clone(),
                case_index: case_index as u32,
            },
        );
    }
}

/// Register a trait declaration's `#[compiler_item(...)]` annotation, if any.
/// A single-method trait also caches its method's name (see [`Resolved::Trait::method_name`]).
pub(super) fn register_trait_compiler_item<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    attrs: &[Attribute],
    decl: AstId,
    name: &str,
    methods: &[ast::Function],
    assoc_types: &[AssociatedTypeDecl],
    module_source: &ModuleSource,
    span: Span,
    logger: &Logger<'_, H>,
) {
    register_annotated(
        type_table,
        attrs,
        CompilerItemKind::Trait,
        module_source,
        span,
        logger,
        || {
            let method_name = (methods.len() == 1).then(|| methods[0].name.clone());
            // The synthesiser identifies an assoc type by its bound, so both
            // spellings come from the declaration and stay rename-stable.
            let assoc_types = assoc_types
                .iter()
                .map(|a| TraitAssocType {
                    name: a.name.clone(),
                    bound_names: a.bounds.iter().map(|b| b.name.clone()).collect(),
                })
                .collect();
            let type_table = type_table.borrow();
            let defs = type_table.defs();
            let fq = Some(FqTraitName::declared(defs, defs.def_at(decl)));
            let method_def = (methods.len() == 1).then(|| defs.def_at(methods[0].id));
            Resolved::Trait {
                module_source: module_source.clone(),
                name: name.to_string(),
                decl,
                fq,
                method_name,
                method_def,
                assoc_types,
            }
        },
    );
}

/// Register a free function's `#[compiler_item(...)]` annotation, if any.
/// A CM ABI helper the binding synthesis calls by name lives here: it has no
/// receiver, so the method form cannot carry it.
pub(super) fn register_function_compiler_item<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    attrs: &[Attribute],
    name: &str,
    def: DefId,
    module_source: &ModuleSource,
    span: Span,
    logger: &Logger<'_, H>,
) {
    register_annotated(
        type_table,
        attrs,
        CompilerItemKind::Function,
        module_source,
        span,
        logger,
        || Resolved::Function {
            module_source: module_source.clone(),
            name: name.to_string(),
            def: Some(def),
        },
    );
}

/// Register an impl-block method's `#[compiler_item(...)]` annotation, if any.
pub(super) fn register_method_compiler_item<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    attrs: &[Attribute],
    method_name: &str,
    (def, block): (DefId, Option<DefId>),
    owner_type: &str,
    owner_head: &FqTypeName,
    module_source: &ModuleSource,
    span: Span,
    logger: &Logger<'_, H>,
) {
    register_annotated(
        type_table,
        attrs,
        CompilerItemKind::Method,
        module_source,
        span,
        logger,
        || Resolved::Method {
            module_source: module_source.clone(),
            owner_type: owner_type.to_string(),
            owner_head: Some(owner_head.clone()),
            name: method_name.to_string(),
            def: Some(def),
            block,
        },
    );
}

/// Register a `pub type [..T];` declaration's `#[compiler_item("tuple")]` annotation.
pub(super) fn register_tuple_compiler_item<H: CompilerHost>(
    type_table: &RefCell<TypeTable>,
    attrs: &[Attribute],
    decl: AstId,
    module_source: &ModuleSource,
    span: Span,
    logger: &Logger<'_, H>,
) {
    register_annotated(
        type_table,
        attrs,
        CompilerItemKind::TupleFamily,
        module_source,
        span,
        logger,
        || Resolved::TupleFamily {
            module_source: module_source.clone(),
            decl,
        },
    );
}

/// Everything an impl method's signature resolves against: the impl's
/// `TypeParam` scheme in its positional slots, the method's own params
/// numbered from 0 under the method, and `Self` bound to the impl target.
///
/// Built in one place so the decl pass (which records the canonical
/// signature) and the body walk (which resolves the method against it)
/// cannot disagree about slot numbering.
pub(super) struct MethodFrame {
    pub(super) impl_type_params: Vec<TirTypeParam>,
    /// The impl's binders, by name, taken before a method parameter of the
    /// same name shadows one.
    pub(super) declaring_type_params: Vec<(String, TypeId)>,
    /// The method's own slots, in index order.
    pub(super) method_type_params: Vec<(String, TypeId)>,
}

impl<H: CompilerHost> TypeParamScope<'_, '_, H> {
    /// Intern one of the impl target's parameters, put it in this frame's
    /// scope, and describe it for the TIR.
    fn bind_target_param(
        &mut self,
        impl_def: DefId,
        name: &str,
        index: u32,
        is_pack: bool,
        bounds: Vec<String>,
        projected: bool,
        decl: Option<&ast::GenericParam>,
    ) -> TirTypeParam {
        let type_id = self.tysys.type_table.borrow_mut().make_declared_param(
            impl_def,
            name.to_string(),
            index,
            is_pack,
        );
        self.annotate_ctx
            .trait_ctx
            .bind(name, BinderInScope::of(index, type_id, decl));
        TirTypeParam {
            name: name.to_string(),
            is_pack,
            bounds,
            default: None,
            id: TypeParamId {
                owner: impl_def,
                index,
            },
            projected,
        }
    }

    /// A declaration's parameters for the TIR: those taking a slot, which an
    /// instance and an impl over it take one argument for. An effect one takes
    /// none.
    ///
    /// Resolved in this frame, where a default naming a sibling (`<A, B = A>`)
    /// reaches it and the frame binds each parameter; once the frame is torn
    /// down it cannot.
    pub(super) fn project_type_params(
        &mut self,
        params: &[ast::GenericParam],
    ) -> Vec<TirTypeParam> {
        params
            .iter()
            .filter(|p| p.is_real_type_param())
            .map(|p| {
                let binder = self
                    .annotate_ctx
                    .trait_ctx
                    .binder_of(&self.tysys.resolutions, p)
                    .expect("the frame binds each parameter it projects")
                    .type_id;
                let id = self.tysys.type_table.borrow().declared_param(binder);
                TirTypeParam {
                    name: p.name.clone(),
                    is_pack: p.is_pack,
                    bounds: p.bounds.iter().map(ast::TraitBound::written_name).collect(),
                    default: p.default.as_ref().map(|ty| self.resolve_type(ty)),
                    id,
                    projected: false,
                }
            })
            .collect()
    }

    fn saved_param_bounds(&self, name: &str) -> Vec<String> {
        self.saved()
            .bounds_named(name)
            .iter()
            .map(ScopedBound::written_name)
            .collect()
    }

    /// `impl<T> Trait for Foo<T>` — the target's arguments name the impl's
    /// own parameters, numbered by argument position. A concrete argument
    /// (`String` in `Foo<String, T>`) is not one, so it leaves its index
    /// unused rather than shifting the rest.
    fn bind_declared_target_params(
        &mut self,
        impl_def: DefId,
        target_args: &[Type],
        impl_declared_params: &[ast::GenericParam],
        slots: &ImplParamSlots,
    ) -> Vec<TirTypeParam> {
        let mut params = Vec::new();
        for arg in target_args {
            let ast::Type::Named(named) = arg else {
                continue;
            };
            let name = &named.name;
            if self.annotate_ctx.trait_ctx.type_params.contains_key(name) {
                continue;
            }
            // A name the block does not declare is a type the module does, or
            // was refused before resolution began.
            if !self.tysys.is_impl_target_param(impl_declared_params, name) {
                continue;
            }
            let Some(slot) = slots.of_name(name) else {
                continue;
            };
            params.push(self.bind_target_param(
                impl_def,
                name,
                slot,
                false,
                vec![],
                false,
                param_decl(impl_declared_params, name),
            ));
        }
        params
    }

    /// `impl<I: Iterator> IntoIterator for I` — the target *is* a parameter,
    /// registered by the caller and now living in the saved frame.
    fn bind_blanket_target_param(
        &mut self,
        impl_def: DefId,
        named: &ast::NamedType,
        impl_declared_params: &[ast::GenericParam],
        slots: &ImplParamSlots,
    ) -> Vec<TirTypeParam> {
        if slots.of_name(&named.name).is_none() {
            return Vec::new();
        }
        // Declaration order, not "receiver then projections": the impl's type
        // arguments are consumed by position, so a parameter written before
        // the receiver must be bound before it.
        let projected = self.blanket_projections(&named.name, impl_declared_params);
        let mut params = Vec::new();
        for declared in impl_declared_params {
            if !declared.is_real_type_param() {
                continue;
            }
            let Some(index) = slots.of_name(&declared.name) else {
                continue;
            };
            let bounds = self.saved_param_bounds(&declared.name);
            if declared.name == named.name {
                params.push(self.bind_target_param(
                    impl_def,
                    &declared.name,
                    index,
                    false,
                    bounds,
                    false,
                    Some(declared),
                ));
                continue;
            }
            // A parameter the receiver's bound determines. One neither the
            // target nor a bound names is rejected at the impl, so anything
            // left here is projectable.
            if projected.contains(&declared.name) {
                params.push(self.bind_target_param(
                    impl_def,
                    &declared.name,
                    index,
                    declared.is_pack,
                    bounds,
                    true,
                    Some(declared),
                ));
            }
        }
        params
    }

    /// The impl's other parameters the receiver's bound determines — `..F`
    /// from `Assoc = [..F]`, `A` from `Assoc = A`.
    fn blanket_projections(
        &self,
        target_name: &str,
        impl_declared_params: &[ast::GenericParam],
    ) -> IndexSet<String> {
        let mut out = IndexSet::default();
        for assoc in impl_declared_params
            .iter()
            .filter(|p| p.name == target_name)
            .flat_map(|p| &p.bounds)
            .flat_map(ast::TraitBound::pins)
        {
            let mut named = Vec::new();
            assoc.ty.mentioned_names(&mut named);
            out.extend(named);
        }
        out
    }

    /// `impl<T: Bound> Trait for &T` / `&mut T` — the inner type is a
    /// parameter the caller registered.
    fn bind_ref_target_param(
        &mut self,
        impl_def: DefId,
        inner: &ast::Type,
        impl_declared_params: &[ast::GenericParam],
        slots: &ImplParamSlots,
    ) -> Vec<TirTypeParam> {
        let ast::Type::Named(named) = inner else {
            return Vec::new();
        };
        let Some(index) = slots.of_name(&named.name) else {
            return Vec::new();
        };
        let bounds = self.saved_param_bounds(&named.name);
        let decl = param_decl(impl_declared_params, &named.name);
        vec![self.bind_target_param(impl_def, &named.name, index, false, bounds, false, decl)]
    }

    /// `impl<..T: Trait> Trait for [..T]` — the target's spread elements are
    /// the packs.
    fn bind_tuple_pack_params(
        &mut self,
        impl_def: DefId,
        elements: &[ast::Type],
        impl_declared_params: &[ast::GenericParam],
        slots: &ImplParamSlots,
    ) -> Vec<TirTypeParam> {
        let mut params = Vec::new();
        for element in elements {
            let ast::Type::TypePackSpread(ast::NamedType { name, .. }) = element else {
                continue;
            };
            let Some(index) = slots.of_name(name) else {
                continue;
            };
            let bounds = self.saved_param_bounds(name);
            let decl = param_decl(impl_declared_params, name);
            params.push(self.bind_target_param(impl_def, name, index, true, bounds, false, decl));
        }
        params
    }

    /// Enter an `impl` block's own frame: its target type parameters bound
    /// into the positional slots the block is abstract over, the trait
    /// reference's parameters bound to the impl's arguments, and `Self` set to
    /// the impl target.
    ///
    /// The one definition of an impl's slot numbering. A method frame is this
    /// plus the method's own parameters, numbered past these slots.
    pub(super) fn enter_impl_frame(
        &mut self,
        impl_def: DefId,
        impl_type: &Type,
        trait_type: Option<&Type>,
        impl_is_concrete: bool,
        impl_declared_params: &[ast::GenericParam],
    ) -> Vec<TirTypeParam> {
        let slots = ImplParamSlots::of(impl_type, impl_declared_params);
        // However the head is spelled: `Cell<T>` and `ns::Cell<T>` write one
        // target a namespace apart.
        let head_args = impl_target_head_args(impl_type.referent());
        let impl_type_params = if let Some(args) = head_args
            && !impl_is_concrete
        {
            self.bind_declared_target_params(impl_def, args, impl_declared_params, &slots)
        } else {
            match impl_type {
                ast::Type::Named(named) => {
                    self.bind_blanket_target_param(impl_def, named, impl_declared_params, &slots)
                }
                ast::Type::Reference(boxed) | ast::Type::MutReference(boxed) => self
                    .bind_ref_target_param(impl_def, boxed.as_ref(), impl_declared_params, &slots),
                ast::Type::Tuple(elements) => {
                    self.bind_tuple_pack_params(impl_def, elements, impl_declared_params, &slots)
                }
                _ => Vec::new(),
            }
        };

        // Before the trait's parameters, since `impl<T> From<T> for ByAny`
        // spells both `T`: binding the trait's first claims the name for an
        // argument that does not resolve yet, and the block's own slot never
        // gets made.
        let mut impl_type_params = impl_type_params;
        for param in impl_declared_params
            .iter()
            .filter(|p| p.is_real_type_param())
        {
            if self
                .annotate_ctx
                .trait_ctx
                .type_params
                .contains_key(&param.name)
            {
                continue;
            }
            let slot = slots
                .of_name(&param.name)
                .expect("a real type parameter fills an impl slot");
            let bounds = self.saved_param_bounds(&param.name);
            impl_type_params.push(self.bind_target_param(
                impl_def,
                &param.name,
                slot,
                param.is_pack,
                bounds,
                false,
                Some(param),
            ));
        }

        // After the impl's own parameters, which `Maker<Container<U>>` names,
        // and before the trait's, whose bounds pin the `Self` they mean.
        let implementing = self.impl_self_binding(impl_type, trait_type);
        self.set_self_binding(implementing);
        if let Some(trait_t) = trait_type {
            self.bind_trait_type_params_from_impl(trait_t, implementing);
        }
        self.record_fn_bounds(impl_declared_params);
        impl_type_params
    }

    /// Resolve and record the `impl` block's own declaration facts — its
    /// target and trait type arguments and its `type X = …;` bindings — in
    /// the block's frame.
    ///
    /// Numbered against the same slots the block's method signatures are, so
    /// a use site substitutes both through one alignment
    /// ([`super::sig::ImplSig::slots`]).
    fn record_impl_sig(&mut self, impl_block: &ast::ImplBlock, impl_is_concrete: bool) {
        let impl_def = self.tysys.def_at(impl_block.id);
        let mut scope = self.enter_inherited_type_param_scope();
        scope.annotate_ctx.trait_ctx.clear_binders();
        let impl_type_params = scope.enter_impl_frame(
            impl_def,
            &impl_block.ty,
            impl_block.trait_type.as_ref(),
            impl_is_concrete,
            &impl_block.type_params,
        );
        let type_params = scope.bound_slots(&impl_type_params);

        let target = scope.resolve_type(&impl_block.ty);
        let target_type_args = scope.resolve_written_type_args(&impl_block.ty);
        // The header cannot name what the impl binds, which is read under it.
        (scope.annotate_ctx.trait_ctx.assoc_type_bindings).awaiting_header = impl_block
            .associated_types
            .iter()
            .map(|binding| binding.name.clone())
            .collect();
        let trait_type_args = impl_block
            .trait_type
            .as_ref()
            .map(|t| scope.resolve_written_type_args(t))
            .unwrap_or_default();
        scope.annotate_ctx.trait_ctx.assoc_type_bindings.clear();

        // The one place the impl's trait is resolved. Everything downstream
        // keys off the written name, so a name that resolves to nothing indexes
        // an impl of a trait that does not exist — it matches no query and no
        // phase objects. Resolving it here, in the frame, is what makes the
        // impl's own declaration facts complete.
        if let Some(trait_type) = &impl_block.trait_type {
            scope.check_impl_trait_resolves(impl_block, trait_type);
        }
        scope.check_impl_params_constrained(impl_block);

        // The header's own site answers: `check_impl_trait_resolves` rejects a
        // header whose trait position names no trait, so a well-formed block
        // has an identity here and an erroneous one contributes none.
        let trait_decl = impl_block
            .trait_type
            .as_ref()
            .and_then(|t| scope.tysys.resolutions.impl_trait_decl(t));
        if let (Some(trait_), Some(trait_type)) = (trait_decl, &impl_block.trait_type) {
            scope.check_trait_ref_arg_bounds(trait_, &trait_type_args, target, trait_type.span());
        }
        // `impl Tr for X` under `trait Tr<U = Self>` implements `Tr<X>`, the
        // instantiation `Tr<X>` names: one list, whichever way it is spelled.
        let trait_type_args = match trait_decl {
            Some(trait_) => {
                (scope.trait_args_at(trait_, target, &trait_type_args)).unwrap_or_else(|| {
                    // The header is reported for its count: every reader of the
                    // block takes no more than the trait has parameters.
                    let frame = (scope.trait_frame(trait_)).expect("a trait has a frame");
                    let kept = frame
                        .pack
                        .map_or(frame.params.len(), |_| trait_type_args.len());
                    trait_type_args.into_iter().take(kept).collect()
                })
            }
            None => trait_type_args,
        };

        if let [source] = trait_type_args[..]
            && trait_decl.is_some()
            && trait_decl == scope.tysys.compiler_trait_def(CompilerItem::From)
        {
            scope.reject_provided_from(target, source, impl_block.span);
        }
        if scope.tysys.type_table.borrow().is_never(target) {
            let type_name = scope.tysys.type_table.borrow().name(target);
            let _ = scope.emit(TypeError::ImplForNever {
                type_name,
                span: impl_block.span,
            });
        }
        for binding in &impl_block.associated_types {
            scope.reject_unsupported_assoc_params(&binding.name, &binding.type_params);
        }
        let associated_types: hashmap::IndexMap<String, TypeId> = scope
            .bind_impl_assoc_types(impl_block)
            .into_iter()
            .collect();

        // The block's name-level facts. Answered here because this is the only
        // phase standing in the block's own frame.
        let target_fq = scope.impl_receiver_name(impl_block);
        let pinned = scope.impl_pinned_types(impl_block);
        scope.declare_impl_params(impl_def, impl_block);
        scope.tysys.type_table.borrow_mut().record_impl_target(
            impl_def,
            target,
            target_type_args,
            &pinned,
            trait_type_args.clone(),
        );
        let sig = ImplSig {
            type_params,
            trait_type_args,
            associated_types,
            target_fq,
            trait_decl,
        };
        Rc::make_mut(&mut scope.tysys.signatures)
            .impl_sigs
            .insert(impl_def, sig.clone());
        scope.sem.decls.impl_sigs.insert(impl_def, sig);
    }

    /// Record what the block's own parameters are bounded by, once the types it
    /// binds, which a bound may project (`Self::Item`), are known.
    fn declare_impl_params(&mut self, block: DefId, impl_block: &ast::ImplBlock) {
        let slots = ImplParamSlots::of(&impl_block.ty, &impl_block.type_params);
        for param in &impl_block.type_params {
            let Some(index) = slots.of_name(&param.name) else {
                continue;
            };
            let id = TypeParamId {
                owner: block,
                index,
            };
            let declared = DeclaredParam {
                bounds: self.resolve_bounds(&param.bounds),
                affine: param.is_affine,
            };
            (self.tysys.type_table.borrow_mut()).declare_param(id, declared);
        }
    }

    /// Reject `impl From<source> for target` where the language provides the
    /// conversion (WEP: Conversion Traits).
    fn reject_provided_from(&self, target: TypeId, source: TypeId, span: Span) {
        let (provided, header) = {
            let tt = self.tysys.type_table.borrow();
            if !tt.converts_without_impl(target, source) {
                return;
            }
            let provided = if target == source {
                "every type converts to itself"
            } else {
                "a newtype converts to and from each type down its chain"
            };
            let header = format!(
                "{} for {}",
                display_generic_name("From", &[tt.name(source)]),
                tt.name(target)
            );
            (provided, header)
        };
        let _ = self.emit(TypeError::FromOverlapsProvided {
            header,
            provided,
            span,
        });
    }

    /// What each `P: Trait<Assoc = …>` bound on the block's parameters pins
    /// an associated type to, where that names another of them: a use site
    /// reads it off `P`'s argument.
    fn impl_pinned_types(&mut self, impl_block: &ast::ImplBlock) -> Vec<TypeId> {
        let slots = ImplParamSlots::of(&impl_block.ty, &impl_block.type_params);
        let mut pinned = Vec::new();
        for param in &impl_block.type_params {
            if slots.of_name(&param.name).is_none() {
                continue;
            }
            for bound in &param.bounds {
                if self.tysys.resolutions.bound_decl(bound).is_none() {
                    continue;
                }
                for assoc in bound.pins() {
                    let mut named = Vec::new();
                    assoc.ty.mentioned_names(&mut named);
                    if named.iter().any(|n| slots.of_name(n).is_some()) {
                        pinned.push(self.resolve_type(&assoc.ty));
                    }
                }
            }
        }
        pinned
    }

    /// Require the impl's target and trait reference to name, between them, every
    /// type parameter it declares — a use site determines them from the receiver
    /// and trait arguments alone, so one they never mention has no value to be
    /// given (Rust's E0207). A bound's arguments count as mentions, its subject
    /// does not; an effect parameter is bound by the handler.
    fn check_impl_params_constrained(&self, impl_block: &ast::ImplBlock) {
        let mut named: Vec<String> = Vec::new();
        impl_block.ty.mentioned_names(&mut named);
        if let Some(trait_type) = &impl_block.trait_type {
            trait_type.mentioned_names(&mut named);
        }
        // A binding's own parameters shadow the impl's in its right-hand side.
        for binding in &impl_block.associated_types {
            let mut in_binding = Vec::new();
            binding.ty.mentioned_names(&mut in_binding);
            named.extend(
                in_binding
                    .into_iter()
                    .filter(|n| !binding.type_params.iter().any(|p| &p.name == n)),
            );
        }
        for param in &impl_block.type_params {
            for bound in &param.bounds {
                for assoc in bound.pins() {
                    assoc.ty.mentioned_names(&mut named);
                }
                if let Some(sig) = &bound.fn_signature {
                    for p in &sig.params {
                        p.mentioned_names(&mut named);
                    }
                    sig.return_type.mentioned_names(&mut named);
                }
            }
        }
        for param in &impl_block.type_params {
            if param.is_effect || named.iter().any(|n| n == &param.name) {
                continue;
            }
            let _ = self.emit(TypeError::UnconstrainedImplTypeParam {
                param_name: param.name.clone(),
                span: impl_block.span,
            });
        }
    }

    /// Require that an `impl` header's trait position names a trait, an
    /// `interface` or a resource, at the header's own reference site.
    fn check_impl_trait_resolves(&self, impl_block: &ast::ImplBlock, trait_type: &Type) {
        if self.tysys.resolutions.impl_trait_decl(trait_type).is_some() {
            return;
        }
        let _ = self.emit(TypeError::UnknownTraitImpl {
            name: get_type_name_static(trait_type),
            span: impl_block.span,
        });
    }

    fn reject_second_effect_param(&self, type_params: &[ast::GenericParam]) {
        if let Some(second) = type_params.iter().filter(|p| p.is_effect).nth(1) {
            let _ = self.emit(TypeError::SecondEffectParam { span: second.span });
        }
    }

    /// Each of an impl block's `params`, as the frame it was entered in binds
    /// it.
    fn bound_slots(&self, params: &[TirTypeParam]) -> Vec<(String, TypeId)> {
        let bound = &self.annotate_ctx.trait_ctx.type_params;
        (params.iter())
            .filter_map(|param| Some((param.name.clone(), bound.get(&param.name)?.type_id)))
            .collect()
    }

    pub(super) fn enter_impl_method_frame(
        &mut self,
        impl_def: DefId,
        func: &Function,
        impl_type: &Type,
        trait_type: Option<&Type>,
        impl_is_concrete: bool,
        impl_declared_params: &[ast::GenericParam],
    ) -> MethodFrame {
        let method_def = self.tysys.def_at(func.id);
        let impl_type_params = self.enter_impl_frame(
            impl_def,
            impl_type,
            trait_type,
            impl_is_concrete,
            impl_declared_params,
        );
        let sig = self.tysys.signatures.impl_sig(impl_def);
        if let Some(trait_decl) = sig.trait_decl {
            let written = sig.trait_type_args.clone();
            self.stand_at_trait_args(&TraitRef::new(trait_decl, written));
        }

        self.reject_second_effect_param(&func.type_params);
        let declaring_type_params = self.bound_slots(&impl_type_params);

        // Only the parameters taking a slot reach the inference cache. The
        // method owns them, so they number from 0 whatever frame walks its body: a
        // trait's default body is walked under every impl inheriting it.
        let method_type_params = self.register_generic_params(method_def, &func.type_params, 0);
        MethodFrame {
            impl_type_params,
            declaring_type_params,
            method_type_params,
        }
    }
}
impl<'a, H: CompilerHost> Elaborator<'a, H> {
    /// The type arguments a head writes, resolved in the current frame — the
    /// reading the impl frame binds through, so a block's recorded arguments
    /// and its bound parameters share one set of positions. `[..T]` writes
    /// none, since its pack takes every element of the receiver.
    pub(super) fn resolve_written_type_args(&mut self, ty: &Type) -> Vec<TypeId> {
        let args = impl_target_args(ty).unwrap_or_default();
        if matches!(args, [Type::TypePackSpread(_)]) {
            return Vec::new();
        }
        args.iter().map(|arg| self.resolve_type(arg)).collect()
    }

    /// Build the frame of every trait `module` declares, the signature of each
    /// of its associated types, and its supertrait clauses, so a reader past
    /// the declaration pass finds each one. See [`TraitFrame`] and
    /// [`AssocTypeSig`].
    pub(super) fn register_trait_types(&mut self, module: &ast::Module) {
        for item in &module.items {
            let ast::Item::Trait(trait_decl) = item else {
                continue;
            };
            let owner = self.tysys.def_at(trait_decl.id);
            self.trait_frame(owner);
            for assoc in &trait_decl.associated_types {
                self.assoc_type_sig(owner, &assoc.name);
            }
            self.supertrait_clauses(owner);
        }
    }

    /// The supertrait clauses `owner` lists, as its own frame reads them. One
    /// read while a sibling is leaves a projection the sibling answers open,
    /// so a reader answers what is left ([`Self::answer_frame_projections`]).
    pub(super) fn supertrait_clauses(&mut self, owner: DefId) -> Vec<DeclaredBound> {
        let trait_env = Arc::clone(&self.tysys.trait_env);
        let Some(header) = trait_env.decl_header_of(&owner) else {
            return Vec::new();
        };
        (header.supertraits.iter())
            .filter_map(|clause| self.supertrait_clause(owner, clause))
            .collect()
    }

    /// `clause`, a supertrait clause of `owner`, resolved once in the trait's
    /// own frame and kept. One clause may read another
    /// (`trait A: B<Item = i32> + C<Self::Item>`), so each is resolved on its
    /// own. What it owes is asked where the trait is declared
    /// ([`Self::resolve_trait_decl`]).
    fn supertrait_clause(
        &mut self,
        owner: DefId,
        clause: &ast::TraitBound,
    ) -> Option<DeclaredBound> {
        if let Some(kept) = (self.tysys.type_table.borrow()).supertrait_clause(clause.id) {
            return Some(kept.clone());
        }
        let whole = !self.is_reading_bound(clause.id);
        let read = self.in_trait_frame(owner, |e, _| {
            e.rereading_bound(|e| e.declared_bound(clause))
        })?;
        // A sibling whose arguments are being read names no type yet, and nor
        // does what is projected through it.
        if whole && read.names_types(&self.tysys.type_table.borrow()) {
            (self.tysys.type_table.borrow_mut())
                .register_supertrait_clause(clause.id, read.clone());
        }
        Some(read)
    }

    /// What `owning_trait` declares of its associated type `assoc`, resolved
    /// once in the trait's own frame and kept. Built on first asking, since a
    /// declaration's bound may project another associated type of any trait,
    /// in any module. `None` while it is being built: two associated types may
    /// each bound the other, and the inner asking reads no bounds.
    pub(super) fn assoc_type_sig(
        &mut self,
        owning_trait: DefId,
        assoc: &str,
    ) -> Option<Arc<AssocTypeSig>> {
        if let Some(sig) = self
            .tysys
            .type_table
            .borrow()
            .assoc_type_sig(owning_trait, assoc)
        {
            return Some(Arc::clone(sig));
        }
        let sig = self.unless_on_walk(
            |scope| &mut scope.assoc_sig_stack,
            (owning_trait, assoc.to_string()),
            |e| {
                Some(e.in_trait_frame(owning_trait, |e, frame| {
                    e.build_assoc_type_sig(owning_trait, assoc, frame)
                }))
            },
        )?;
        let sig = Arc::new(sig);
        self.tysys.type_table.borrow_mut().register_assoc_type_sig(
            owning_trait,
            assoc.to_string(),
            Arc::clone(&sig),
        );
        Some(sig)
    }

    /// [`Self::assoc_type_sig`] resolved in the trait's `frame`.
    fn build_assoc_type_sig(
        &mut self,
        owning_trait: DefId,
        assoc: &str,
        frame: Arc<TraitFrame>,
    ) -> AssocTypeSig {
        let decl = self
            .tysys
            .trait_env
            .assoc_type_decl(&owning_trait, assoc)
            .cloned()
            .expect("the trait declares the associated type asked of it");
        self.with_assoc_params(owning_trait, assoc, &decl.type_params, None, |e| {
            AssocTypeSig {
                owning_trait,
                assoc_name: assoc.to_string(),
                frame,
                params: e.family_params(owning_trait, assoc),
                param_bounds: e.family_param_bounds(&decl.type_params),
                bounds: e.resolve_bounds(&decl.bounds),
            }
        })
    }

    /// `owning_trait`'s own frame, resolved once and kept. `None` for an
    /// interface or a resource, which an impl also names and which has none.
    pub(super) fn trait_frame(&mut self, owning_trait: DefId) -> Option<Arc<TraitFrame>> {
        if let Some(frame) = self.tysys.type_table.borrow().trait_frame(owning_trait) {
            return Some(Arc::clone(frame));
        }
        self.tysys.trait_env.decl_header_of(&owning_trait)?;
        Some(self.in_trait_frame(owning_trait, |_, frame| frame))
    }

    /// Run `body` in `owning_trait`'s own frame, handing it the frame: read
    /// where the trait is written, whoever asks, so neither the asking frame's
    /// bounds nor its module's imports reach it.
    fn in_trait_frame<R>(
        &mut self,
        owning_trait: DefId,
        body: impl FnOnce(&mut Self, Arc<TraitFrame>) -> R,
    ) -> R {
        let header = self
            .tysys
            .trait_env
            .decl_header_of(&owning_trait)
            .cloned()
            .expect("a trait has a header");
        let home = self.tysys.resolutions.defs().module(owning_trait).clone();
        let trait_id = self.tysys.resolutions.defs().ast_id(owning_trait);
        self.with_module_perspective_for(&home, |e| {
            let mut clean = e.enter_inherited_type_param_scope();
            clean.annotate_ctx.trait_ctx = TraitContext::default();
            let (mut scope, self_param) =
                clean.enter_trait_frame(trait_id, &header.name, &header.type_params);
            let known = scope
                .tysys
                .type_table
                .borrow()
                .trait_frame(owning_trait)
                .cloned();
            let frame = known.unwrap_or_else(|| {
                let trait_env = Arc::clone(&scope.tysys.trait_env);
                let type_params = trait_env.trait_type_params(owning_trait);
                let params = type_params
                    .iter()
                    .map(|param| {
                        let trait_ctx = &scope.annotate_ctx.trait_ctx;
                        let binder = trait_ctx.binder_of(&scope.tysys.resolutions, param)?;
                        Some(binder.type_id)
                    })
                    .collect();
                let defaults = type_params
                    .iter()
                    .map(|param| param.default.as_ref().map(|ty| scope.resolve_type(ty)))
                    .collect();
                let pack = type_params.iter().position(|param| param.is_pack);
                let frame = Arc::new(TraitFrame {
                    self_param,
                    params,
                    defaults,
                    pack,
                });
                scope
                    .tysys
                    .type_table
                    .borrow_mut()
                    .register_trait_frame(owning_trait, Arc::clone(&frame));
                frame
            });
            body(&mut scope, frame)
        })
    }

    /// The bounds each of `written`, the parameters of an associated type in
    /// scope here ([`Self::with_assoc_params`]), declares.
    pub(super) fn family_param_bounds(
        &mut self,
        written: &[ast::GenericParam],
    ) -> Vec<Vec<DeclaredBound>> {
        (written.iter())
            .filter_map(|param| {
                let binder = (self.annotate_ctx.trait_ctx).binder_declared_by(param.id)?;
                let of = BoundsOf::Binder(binder.key());
                Some(self.frame_bounds_as_written(of))
            })
            .collect()
    }

    /// Each of `bounds` naming a trait, resolved in this frame.
    fn resolve_bounds(&mut self, bounds: &[ast::TraitBound]) -> Vec<DeclaredBound> {
        (bounds.iter())
            .filter_map(|bound| self.declared_bound(bound))
            .collect()
    }

    /// Report each of a generic associated type's `params` that is not a plain
    /// type parameter. A projection supplies one type per parameter, so a pack,
    /// an effect or a default has nothing to take.
    pub(super) fn reject_unsupported_assoc_params(
        &self,
        assoc_name: &str,
        params: &[ast::GenericParam],
    ) {
        for param in params {
            let bounded_by_traits = param.bounds.iter().all(ast::TraitBound::names_a_trait);
            if param.is_pack
                || !param.is_real_type_param()
                || param.default.is_some()
                || !bounded_by_traits
            {
                let _ = self.emit(TypeError::UnsupportedAssocTypeParam {
                    assoc_name: assoc_name.to_string(),
                    param_name: param.name.clone(),
                    span: param.span,
                });
            }
        }
    }

    /// Substitute a signature's own defaulted type parameters into `ty`.
    ///
    /// A parameter without a default is left alone: it is opaque, and the
    /// caller chooses it.
    fn apply_type_param_defaults(
        &mut self,
        type_params: &[ast::GenericParam],
        ty: TypeId,
    ) -> TypeId {
        let defaulted: Vec<(&ast::GenericParam, ast::Type)> = type_params
            .iter()
            .filter(|p| p.is_real_type_param())
            .filter_map(|p| p.default.as_ref().map(|d| (p, d.clone())))
            .collect();
        if defaulted.is_empty() {
            return ty;
        }
        let mut subst = TypeArgMap::default();
        for (declared, default_ty) in defaulted {
            let &BinderInScope { type_id, .. } = self
                .annotate_ctx
                .trait_ctx
                .binder_of(&self.tysys.resolutions, declared)
                .expect("a signature's own type parameters are in scope for its defaults");
            let param = self.tysys.type_table.borrow().declared_param(type_id);
            let resolved = self.resolve_type(&default_ty);
            subst.insert(param, resolved);
        }
        self.tysys
            .type_table
            .borrow_mut()
            .substitute_type_params(ty, &subst)
    }

    /// Resolve a parameter's default and check it against the parameter type,
    /// with the signature's own type-parameter defaults applied:
    /// `fn event<T = NoFields>(fields: T = NoFields {})` promises that value
    /// only for the `T` a caller gets by default. A default naming the
    /// parameter itself (`fields: T = T::default()`) answers for every `T`, so
    /// it is checked against the bare one.
    fn check_param_default(
        &mut self,
        default_ast: &ast::Expr,
        type_id: TypeId,
        type_params: &[ast::GenericParam],
        earlier: &[(AstId, TypeId)],
        of: DefaultOf,
        ctx: &mut FunctionContext,
    ) {
        let defaulted = self.apply_type_param_defaults(type_params, type_id);
        // A statement of its own: a report here stands for no slot another
        // default leaves open.
        let located = reaches_location(default_ast);
        let returns = self.in_statement(default_ast.span(), |s| {
            let resolved = s.resolve_default(default_ast, ctx, located, defaulted);
            let expected = if resolved == type_id {
                type_id
            } else {
                defaulted
            };
            s.typecheck_value(default_ast, resolved, expected);
            expected
        });
        let named = self.refuse_named_affine_params(default_ast, earlier);
        self.record_default_holder(default_ast, of, named, located, returns);
    }

    /// Resolve `default_ast` against `expected` in `ctx`, as its holder walks
    /// it: where it is `located`, with the parameters the holder takes the
    /// site in bound, so a closure there captures them.
    fn resolve_default(
        &mut self,
        default_ast: &ast::Expr,
        ctx: &mut FunctionContext,
        located: bool,
        expected: TypeId,
    ) -> TypeId {
        let ctx = &mut ctx.enter_scope();
        if located {
            let span = default_ast.span();
            for (name, type_id) in site_params(&mut self.tysys.type_table.borrow_mut()) {
                ctx.add_local_at(name.to_string(), type_id, false, None, span);
            }
        }
        self.resolve_expr(default_ast, ctx, Some(expected))
    }

    /// The earlier parameters `default_ast` names, in declaration order, each
    /// refused whose value the call takes and is affine: nothing may read it
    /// ahead of the call. A `&mut` is lent again rather than taken.
    fn refuse_named_affine_params(
        &self,
        default_ast: &ast::Expr,
        earlier: &[(AstId, TypeId)],
    ) -> Vec<(String, TypeId)> {
        let affine_params = self.annotate_ctx.trait_ctx.affine_params();
        let mut idents = SpelledIdents::default();
        idents.visit_expr(default_ast);
        let mut named: IndexMap<AstId, String> = IndexMap::default();
        for (use_id, name, span) in idents.0 {
            let Some(&param) = self.sem.bindings.references.get(&use_id) else {
                continue;
            };
            let Some(&(_, param_type)) = earlier.iter().find(|(id, _)| *id == param) else {
                continue;
            };
            if named.contains_key(&param) {
                continue;
            }
            let taken = !self
                .tysys
                .type_table
                .borrow()
                .is_spelled_mut_ref(param_type)
                && self.tysys.is_affine(param_type, &affine_params);
            if taken {
                let _ = self.emit(TypeError::DefaultNamesAffineParam {
                    param: name.clone(),
                    span,
                });
            }
            named.insert(param, name);
        }
        (earlier.iter())
            .filter_map(|&(id, ty)| Some((named.get(&id)?.clone(), ty)))
            .collect()
    }

    /// Record the holder `default_ast` is reified into, generic over the
    /// binders of the frame it reads.
    fn record_default_holder(
        &mut self,
        default_ast: &ast::Expr,
        of: DefaultOf,
        named: Vec<(String, TypeId)>,
        located: bool,
        returns: TypeId,
    ) {
        let owner = self.tysys.resolutions.defs().name(of.decl);
        let name = default_holder_name(owner, &default_ast.span());
        let read: Vec<TypeId> = std::iter::once(returns)
            .chain(named.iter().map(|&(_, ty)| ty))
            .collect();
        let reached = self.default_reach(default_ast, &read);
        let type_params = {
            let table = self.tysys.type_table.borrow();
            // A binder standing for a concrete type, or for a function type, is
            // that type in the default, not a parameter of its holder.
            (self.annotate_ctx.trait_ctx.binders().into_iter())
                .filter_map(|binder| {
                    let id = table.type_param_id(binder.type_id)?;
                    if !reached.contains(&id) {
                        return None;
                    }
                    Some(TirTypeParam {
                        name: table.param_name(id).to_string(),
                        is_pack: table.is_type_pack(binder.type_id),
                        bounds: (binder.bounds.iter())
                            .map(|scoped| scoped.written_name())
                            .collect(),
                        default: None,
                        id,
                        projected: false,
                    })
                })
                .collect()
        };
        self.sem.types.default_holders.insert(
            default_ast.id(),
            DefaultHolderSig {
                name,
                of: of.decl,
                index: u32::try_from(of.index)
                    .expect("a declaration lists fewer than 2^32 parameters"),
                type_params,
                named: named.into_iter().map(|(name, _)| name).collect(),
                located,
                returns,
            },
        );
    }

    /// The parameters of the frame `default_ast` reads: those `read` mentions,
    /// those it spells, and, from each one reached, those its bounds name. A
    /// trait's `Self` is an implementor at the trait's own parameters, so
    /// reaching it reaches them all. Its holder is generic over these alone.
    fn default_reach(&self, default_ast: &ast::Expr, read: &[TypeId]) -> IndexSet<TypeParamId> {
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        let binders = trait_ctx.binders();
        let self_binding = self.self_binding();
        let table = self.tysys.type_table.borrow();
        let mut ids = ast::IdCollector::default();
        ids.visit_expr(default_ast);
        let mut pending: Vec<TypeId> = read.to_vec();
        pending.extend(self.spelled_binders(&ids.ids));
        let mut reached = IndexSet::default();
        while let Some(ty) = pending.pop() {
            for param in table.type_params_in(ty) {
                if !reached.insert(param) {
                    continue;
                }
                let Some(binder) = (binders.iter())
                    .find(|binder| table.type_param_id(binder.type_id) == Some(param))
                else {
                    continue;
                };
                for bound in &binder.bounds {
                    if let ScopedBound::Resolved(bound) = bound {
                        pending.extend(bound.written_types());
                    }
                }
                if let Some(SelfBinding {
                    type_id,
                    declaring_trait: Some(owner),
                    ..
                }) = self_binding
                    && type_id == binder.type_id
                {
                    pending.extend(
                        (binders.iter())
                            .map(|b| b.type_id)
                            .filter(|&b| table.type_param_id(b).is_some_and(|p| p.owner == owner)),
                    );
                }
            }
        }
        reached
    }

    /// The type each binder of the frame a site among `ids` spells stands for:
    /// a parameter's own, `Self`'s what it is bound to.
    fn spelled_binders(&self, ids: &[AstId]) -> Vec<TypeId> {
        let resolutions = &self.tysys.resolutions;
        let trait_ctx = &self.annotate_ctx.trait_ctx;
        (ids.iter())
            .filter_map(|&site| match resolutions.walked(site)? {
                Resolution::Binder(binder) | Resolution::Projection(binder) => Some(binder),
                Resolution::Def(_) | Resolution::Unresolved => None,
            })
            // An item the text declares binds its own parameters and `Self`.
            .filter(|binder| !ids.contains(binder))
            .filter_map(|binder| {
                if let Some(declared) = trait_ctx.binder_declared_by(binder) {
                    return Some(declared.type_id);
                }
                assert!(
                    resolutions.defs().of_ast_id(binder).is_some(),
                    "a binder no parameter of the frame declares is `Self`, resolved to the \
                     item introducing it"
                );
                self.self_binding().map(|binding| binding.type_id)
            })
            .collect()
    }

    /// Bind a parameter of `decl` in its function's body frame, `earlier`
    /// holding every parameter ahead of it. A default is walked for the facts
    /// it records; reify emits it in its holder.
    fn bind_fn_param(
        &mut self,
        param: &ast::Param,
        type_id: TypeId,
        type_params: &[ast::GenericParam],
        earlier: &[(AstId, TypeId)],
        decl: DefId,
        ctx: &mut FunctionContext,
    ) {
        if let Some(default_ast) = &param.default {
            let of = DefaultOf {
                decl,
                index: earlier.len(),
            };
            self.check_param_default(default_ast, type_id, type_params, earlier, of, ctx);
        }
        self.bind_body_param(param, type_id, ctx);
    }

    /// Bind a parameter in its function's body frame, leaving its default to
    /// the walk of the declaration.
    fn bind_body_param(&mut self, param: &ast::Param, type_id: TypeId, ctx: &mut FunctionContext) {
        self.refuse_held_mut_ref(type_id, Holder::Param, param.span);
        self.bind_declared_param(param, type_id, ctx);
    }

    /// Bind a parameter as its declaration's own, which a default after it
    /// and the body read.
    fn bind_declared_param(
        &mut self,
        param: &ast::Param,
        type_id: TypeId,
        ctx: &mut FunctionContext,
    ) {
        ctx.add_local_at(
            param.name.clone(),
            type_id,
            param.is_mut,
            Some(param.id),
            param.span,
        );
        self.record_local_symbol(
            param.id,
            &param.name,
            param.name_span,
            param.is_mut,
            type_id,
        );
    }

    /// Walk a function's body, with its parameters bound, and check how it ends.
    fn walk_fn_body(&mut self, func: &Function, return_type: TypeId, ctx: &mut FunctionContext) {
        self.infer_holes.frame = Some(self.annotate_ctx.trait_ctx.clone());
        let affine_params = self.annotate_ctx.trait_ctx.affine_params();
        self.sem
            .types
            .decl_affine_params
            .insert(func.id, affine_params);
        // A declaration without a body is an intrinsic, which returns nothing
        // it holds.
        if func.body.is_some() {
            let holder = match func.lends() {
                Some(_) => Holder::Lent,
                None => Holder::Held("a returned value"),
            };
            self.refuse_held_mut_ref(return_type, holder, func.name_span);
        }
        if ctx.delivers == ReturnKeyword::Return && func.lends().is_some() {
            ctx.delivers = ReturnKeyword::Yield;
        }
        if let Some(b) = func.body.as_ref() {
            self.settling_selections(Undecided::Report, |this| this.resolve_block(b, ctx, None));
        }
        self.validate_missing_return_ast(return_type, func, ctx.delivers);
        self.validate_loop_jumps_ast(func.body.as_ref());
    }

    /// Resolve one parameter's type. A receiver's comes from the frame's
    /// `Self` — the parser desugars `self` / `&self` / `&mut self` into
    /// `Self`-based annotations — and anything else's from its annotation.
    fn resolve_param_type(&mut self, param: &ast::Param) -> TypeId {
        if param.self_kind == SelfKind::None {
            return self.resolve_type(&param.ty);
        }
        // The receiver takes the `Self` the impl frame already fixed, not a
        // re-resolution of the written target. By the time a parameter is
        // typed the method's own type parameters are in scope, and they are
        // keyed by name: `fn map<U>` inside `impl<I, U> Iterator for
        // IterMap<I, U>` shadows the impl's `U`, so re-resolving `IterMap<I,
        // U>` here would answer with the method's slot and give the receiver a
        // type no caller can produce.
        let Some(self_type) = self.annotate_ctx.trait_ctx.self_type else {
            // An interface has no `Self`; its operation's receiver is refused
            // where the operation is declared.
            return TypeTable::ERROR;
        };
        let mut table = self.tysys.type_table.borrow_mut();
        match param.self_kind {
            SelfKind::Ref => table.make_ref(self_type),
            SelfKind::MutRef => table.make_mut_ref(self_type),
            SelfKind::Value | SelfKind::None => self_type,
        }
    }

    /// Record `impl_block`'s own declaration facts, ahead of every other impl
    /// question: whether an impl reaches a receiver reads its recorded target.
    pub(super) fn record_impl_block_sig(&mut self, impl_block: &ast::ImplBlock) {
        let mut block = self.enter_impl_params_scope(impl_block);
        let impl_is_concrete = block
            .tysys
            .impl_is_concrete_instantiation(&impl_block.ty, &impl_block.type_params);
        block.record_impl_sig(impl_block, impl_is_concrete);
    }

    /// Record the canonical signature of every method in `impl_block`, in its own
    /// frame, so dispatch never re-resolves one from the caller's (WEP 2026-05-26).
    pub(super) fn record_impl_decls(&mut self, impl_block: &ast::ImplBlock) {
        let impl_def = self.tysys.def_at(impl_block.id);
        let mut block = self.enter_impl_params_scope(impl_block);

        let impl_is_concrete = block
            .tysys
            .impl_is_concrete_instantiation(&impl_block.ty, &impl_block.type_params);

        if impl_block.is_synthesize_request {
            return;
        }

        let trait_name = block.impl_block_trait_name(impl_block);
        block.record_impl_block_facts(impl_block, trait_name.clone());

        for method in &impl_block.methods {
            let mut frame_scope = block.enter_inherited_type_param_scope();
            frame_scope.annotate_ctx.trait_ctx.clear_binders();
            let frame = frame_scope.enter_impl_method_frame(
                impl_def,
                method,
                &impl_block.ty,
                impl_block.trait_type.as_ref(),
                impl_is_concrete,
                &impl_block.type_params,
            );
            // In this frame, not one scope out: a signature naming
            // `Self::Item` is numbered by these slots.
            frame_scope.bind_impl_assoc_types(impl_block);

            let param_types: Vec<TypeId> = method
                .params
                .iter()
                .map(|p| frame_scope.resolve_param_type(p))
                .collect();
            let return_type = method
                .return_type
                .as_ref()
                .map(|t| frame_scope.resolve_type(t));
            frame_scope.reject_signature_annotations(&method.params, method.return_type.as_ref());
            let effects = frame_scope.resolve_effects(&method.effects);
            let receiver =
                frame_scope.receiver_name_of_impl(&impl_block.ty, &impl_block.type_params);
            let method_names = MethodNames {
                display: LocalMethodName::format_local(
                    &FqTypeName::binder(&frame_scope.get_type_name(&impl_block.ty)),
                    None,
                    &method.name,
                ),
                mangled: LocalMethodName::format_local(
                    &receiver,
                    trait_name.as_ref(),
                    &method.name,
                ),
            };
            let types = &mut frame_scope.sem.types;
            types.method_names.insert(method.id, method_names);
            types.function_effects.insert(method.id, effects);
            types.fn_param_types.insert(method.id, param_types.clone());
            types
                .fn_return_types
                .insert(method.id, return_type.unwrap_or(TypeTable::UNIT));
            let mut type_params = frame.declaring_type_params;
            let declaring_slot_count = type_params.len() as u32;
            let declaring_slot_end = impl_slot_end(&frame.impl_type_params);
            type_params.extend(frame.method_type_params.iter().cloned());
            let self_kind = method
                .params
                .first()
                .map(|p| p.self_kind)
                .unwrap_or(ast::SelfKind::None);
            let method_def = frame_scope.tysys.def_at(method.id);
            let defaults_module = frame_scope.current_module_source.clone();
            let lends = method.lends();
            let return_type = call_type(return_type, lends, &frame_scope.tysys.type_table.borrow());
            frame_scope.sem.decls.method_sigs.insert(
                method_def,
                MethodSig {
                    def: method_def,
                    decl: DeclSig {
                        type_params,
                        param_types,
                        return_type,
                        lends,
                        own_effects: own_effect_params(&method.type_params),
                    },
                    self_kind,
                    params: method
                        .params
                        .iter()
                        .filter(|p| p.self_kind == ast::SelfKind::None)
                        .map(|p| sig::Param {
                            name: p.name.clone(),
                            is_mut: p.is_mut,
                            default: p.default.clone(),
                        })
                        .collect(),
                    declaring_slot_count,
                    declaring_slot_end,
                    declaring_impl: Some(impl_def),
                    trait_frame: TypeArgMap::default(),
                    own_params: own_params_of(&method.type_params),
                    cm_name: method.attrs.iter().find_map(Attribute::cm_identifier),
                    is_async: method.is_async,
                    // A trait impl takes the trait's, once every module's
                    // declarations are assembled.
                    defaults_module,
                },
            );
        }
    }

    /// Whether `type_id` mentions a `fn(...)` closure type anywhere
    /// within it, which no Component Model signature can carry.
    pub(super) fn type_contains_closure(&self, type_id: TypeId) -> bool {
        self.first_type_within(type_id, true, &|scope: &Self, t| {
            let tt = scope.tysys.type_table.borrow();
            matches!(
                tt.get(tt.representation_head(t)),
                ResolvedType::Function { .. }
            )
        })
        .is_some()
    }

    /// Reject a resource no other component can hold, anywhere within
    /// `type_id`, the type of `position` in the `export` `func`.
    fn check_export_resources(
        &self,
        func: &ast::Function,
        position: String,
        type_id: TypeId,
        span: Span,
    ) {
        let Some(found) = self.first_type_within(type_id, true, &|scope: &Self, t| {
            let tt = scope.tysys.type_table.borrow();
            tt.is_extern_handle(t) || tt.is_hostless_resource_type(t)
        }) else {
            return;
        };
        let resource = {
            let tt = self.tysys.type_table.borrow();
            if tt.is_extern_handle(found) {
                ComponentLocalResource::ExternHandle
            } else {
                ComponentLocalResource::Hostless(tt.name(found))
            }
        };
        let _ = self.emit(TypeError::ComponentLocalResourceAtExport {
            function: func.name.clone(),
            position,
            resource,
            span,
        });
    }

    /// The first reference `type_id` is or holds anywhere within it, as the
    /// program names it: a `&T`, or a view (`ByteSlice`, not the `Slice<u8>` it
    /// wraps). Either points into storage it does not own, which has no
    /// Component Model representation. A reference to a resource is exempt: it
    /// crosses as a `borrow<R>` handle.
    pub(super) fn cm_ref_within(&self, type_id: TypeId) -> Option<TypeId> {
        self.first_type_within(type_id, true, &|scope: &Self, t| {
            scope.is_cm_view(t) || scope.is_storage_reference(t)
        })
    }

    /// The first named type within `type_id` that an `export fn` in `module`
    /// cannot name, since its package does not publish it: WIT copies every
    /// type such a signature reaches into the package's interface.
    pub(super) fn unpublished_within(
        &self,
        type_id: TypeId,
        module: &ModuleSource,
    ) -> Option<TypeId> {
        self.first_type_within(type_id, true, &|scope: &Self, t| {
            let tt = scope.tysys.type_table.borrow();
            let named = match tt.get(t) {
                ResolvedType::Enum { .. }
                | ResolvedType::Flags { .. }
                | ResolvedType::Newtype { .. } => true,
                ResolvedType::Struct { type_args, .. }
                | ResolvedType::Variant { type_args, .. } => type_args.is_empty(),
                _ => false,
            };
            if !named {
                return false;
            }
            tt.nominal_def(t).is_some_and(|def| {
                tt.compiler_type_item(def).is_none()
                    && !scope
                        .tysys
                        .resolutions
                        .defs()
                        .crosses_cm_boundary_from(def, module)
            })
        })
    }

    /// Diagnose the first type in `position` of the `export fn` `function`
    /// that [`Self::unpublished_within`] finds.
    fn check_published(&self, function: &Function, position: &str, type_id: TypeId, span: Span) {
        let module = self
            .tysys
            .resolutions
            .defs()
            .module(self.tysys.def_at(function.id));
        if let Some(ty) = self.unpublished_within(type_id, module) {
            let _ = self.emit(TypeError::UnpublishedAtCmBoundary {
                function: function.name.clone(),
                position: position.to_string(),
                ty: self.tysys.type_table.borrow().name(ty),
                span,
            });
        }
    }

    /// `Slice<T>`, or a struct with a field that holds a reference, through
    /// anything but another struct (`StrSlice`, `Option<&T>`).
    fn is_cm_view(&self, type_id: TypeId) -> bool {
        let head = {
            let tt = self.tysys.type_table.borrow();
            let head = tt.representation_head(type_id);
            if let ResolvedType::Struct {
                def: StructDef::Decl(def),
                ..
            } = tt.get(head)
                && tt.is_compiler_item(*def, CompilerItem::Slice)
            {
                return true;
            }
            head
        };
        self.struct_field_types(head).is_some_and(|fields| {
            fields.iter().any(|(_, t)| {
                self.first_type_within(*t, false, &Self::is_storage_reference)
                    .is_some()
            })
        })
    }

    /// A reference to anything but a resource.
    fn is_storage_reference(&self, type_id: TypeId) -> bool {
        let tt = self.tysys.type_table.borrow();
        tt.referent(type_id)
            .is_some_and(|inner| !tt.is_resource_type(tt.representation_head(inner)))
    }

    /// The first type within `type_id`, itself included, that `hit` holds for.
    /// The walk reaches through newtypes, references, arrays, type arguments and
    /// variant payloads, and into a struct's fields when `into_fields` is set. A
    /// struct the compiler declares shows only its type arguments: the fields of
    /// `AsyncCall<T>` or `List<T>` are its own business.
    fn first_type_within(
        &self,
        type_id: TypeId,
        into_fields: bool,
        hit: &dyn Fn(&Self, TypeId) -> bool,
    ) -> Option<TypeId> {
        let mut visited: IndexSet<TypeId> = IndexSet::default();
        self.first_type_within_inner(type_id, into_fields, hit, &mut visited)
    }

    fn first_type_within_inner(
        &self,
        type_id: TypeId,
        into_fields: bool,
        hit: &dyn Fn(&Self, TypeId) -> bool,
        visited: &mut IndexSet<TypeId>,
    ) -> Option<TypeId> {
        if !visited.insert(type_id) {
            return None;
        }
        if hit(self, type_id) {
            return Some(type_id);
        }
        // One layer at a time, so `hit` sees each named base of a newtype chain.
        let base = match self.tysys.type_table.borrow().get(type_id) {
            ResolvedType::Newtype { base_type, .. } => Some(*base_type),
            _ => None,
        };
        if let Some(base) = base {
            return self.first_type_within_inner(base, into_fields, hit, visited);
        }
        let (head, resolved) = {
            let tt = self.tysys.type_table.borrow();
            let head = tt.representation_head(type_id);
            (head, tt.get(head).clone())
        };
        let within = match resolved {
            ResolvedType::Ref(t) | ResolvedType::MutRef(t) | ResolvedType::BuiltinArray(t) => {
                vec![t]
            }
            ResolvedType::Variant { type_args, .. } if type_args.is_empty() => {
                self.tysys.case_payload_types(head).unwrap_or_default()
            }
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            } if !type_args.is_empty() => {
                let own_fields = into_fields
                    && self
                        .tysys
                        .type_table
                        .borrow()
                        .compiler_type_item(def)
                        .is_none();
                match own_fields.then(|| self.struct_field_types(head)).flatten() {
                    Some(fields) => fields.into_iter().map(|(_, t)| t).collect(),
                    None => type_args,
                }
            }
            ResolvedType::Struct { .. } if into_fields => self
                .struct_field_types(head)
                .map(|fields| fields.into_iter().map(|(_, t)| t).collect())
                .unwrap_or_default(),
            ResolvedType::Variant { type_args, .. }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Tuple(type_args) => type_args,
            _ => Vec::new(),
        };
        within
            .into_iter()
            .find_map(|t| self.first_type_within_inner(t, into_fields, hit, visited))
    }

    /// Diagnose a closure in parameter `param` of the import `function`. A bare
    /// closure crosses as a callback, which the host calls with scalars and handles.
    pub(super) fn check_import_param_closure(
        &self,
        function: &str,
        param: &str,
        type_id: TypeId,
        span: Span,
    ) {
        let callback = self
            .tysys
            .type_table
            .borrow()
            .function_signature(type_id)
            .map(|(params, return_type)| (params.to_vec(), return_type));
        let Some((params, return_type)) = callback else {
            if self.type_contains_closure(type_id) {
                let _ = self.emit(TypeError::ClosureAtCmBoundary {
                    function: function.to_string(),
                    position: format!("parameter '{param}'"),
                    span,
                });
            }
            return;
        };
        let tt = self.tysys.type_table.borrow();
        let crosses = |ty: TypeId| {
            tt.is_extern_handle(ty)
                || matches!(
                    tt.get(tt.representation_head(ty)),
                    ResolvedType::Primitive(p) if wado_primitive_name_to_cm(p.as_str()).is_some()
                )
        };
        let admitted = (return_type == TypeTable::UNIT || crosses(return_type))
            && params.iter().all(|&p| crosses(p));
        drop(tt);
        if !admitted {
            let _ = self.emit(TypeError::CallbackAtCmBoundary {
                function: function.to_string(),
                param: param.to_string(),
                span,
            });
        }
    }

    /// One field's declared type, with what the declaration cannot mean
    /// reported.
    pub(super) fn resolve_struct_field(&mut self, field: &ast::StructField) -> TypeId {
        let type_id = self.resolve_type(&field.ty);
        self.reject_non_pack_spreads(&field.ty);
        if let Some(serde_default) = field
            .attrs
            .iter()
            .find(|a| a.name == WIRE && a.has_arg("default"))
        {
            let _ = self.emit(TypeError::WireDefaultAttr {
                field: field.name.clone(),
                span: serde_default.span,
            });
        }
        type_id
    }

    /// Each field's default expression, resolved against its declared type in
    /// `field_types`. A local struct resolves its defaults through here too,
    /// so a default coerces the same way wherever the struct is written.
    pub(super) fn resolve_field_defaults(
        &mut self,
        struct_decl: &ast::StructDecl,
        field_types: &[TypeId],
    ) {
        let affine_params = self.annotate_ctx.trait_ctx.affine_params();
        self.sem
            .types
            .decl_affine_params
            .insert(struct_decl.id, affine_params);
        // A field default is standalone — no self, no sibling fields in
        // scope — and must be pure; `effect_check` enforces that. It is not
        // located: its location literals report the struct's declaration.
        let mut field_ctx =
            FunctionContext::new(TypeTable::UNIT, format!("struct:{}", struct_decl.name));
        let decl = self.tysys.def_at(struct_decl.id);
        for (index, (field, &type_id)) in struct_decl.fields.iter().zip(field_types).enumerate() {
            if let Some(default_ast) = &field.default {
                self.in_statement(default_ast.span(), |s| {
                    let resolved = s.resolve_default(default_ast, &mut field_ctx, false, type_id);
                    s.typecheck_value(default_ast, resolved, type_id);
                });
                let of = DefaultOf { decl, index };
                self.record_default_holder(default_ast, of, Vec::new(), false, type_id);
            }
        }
    }

    /// Record the struct's field types, a declaration fact the body walk and
    /// the effect check read before any body is walked.
    pub(super) fn record_struct_field_types(&mut self, struct_decl: &ast::StructDecl) {
        let owner = self.tysys.def_at(struct_decl.id);
        let mut scope = self.enter_decl_params_scope(owner, &struct_decl.type_params);
        let struct_field_types: Vec<TypeId> = struct_decl
            .fields
            .iter()
            .map(|field| scope.resolve_struct_field(field))
            .collect();
        drop(scope);
        self.sem
            .types
            .struct_field_types
            .insert(struct_decl.id, struct_field_types);
    }

    pub(super) fn resolve_struct(&mut self, struct_decl: &ast::StructDecl) {
        let owner = self.tysys.def_at(struct_decl.id);
        let struct_field_types = self.sem.types.struct_field_types[&struct_decl.id].clone();
        let mut scope = self.enter_decl_params_scope(owner, &struct_decl.type_params);
        scope.resolve_field_defaults(struct_decl, &struct_field_types);
        for (field, &type_id) in struct_decl.fields.iter().zip(&struct_field_types) {
            scope.refuse_held_mut_ref(type_id, Holder::Held("a struct field"), field.span);
        }

        let type_params = scope.project_type_params(&struct_decl.type_params);
        drop(scope);

        self.sem
            .types
            .decl_type_params
            .insert(struct_decl.id, type_params);
    }

    /// The scope a `trait`'s methods resolve in: `Self` as slot 0, bounded by
    /// the trait itself, then the trait's own type parameters. Returned with
    /// the `Self` slot.
    fn enter_trait_scope(
        &mut self,
        trait_decl: &ast::TraitDecl,
    ) -> (TypeParamScope<'_, 'a, H>, TypeId) {
        self.enter_trait_frame(trait_decl.id, &trait_decl.name, &trait_decl.type_params)
    }

    /// [`Self::enter_trait_scope`] for the trait the node `id` declares, named
    /// `name` with `type_params`.
    fn enter_trait_frame(
        &mut self,
        id: AstId,
        name: &str,
        type_params: &[ast::GenericParam],
    ) -> (TypeParamScope<'_, 'a, H>, TypeId) {
        let mut scope = self.enter_inherited_type_param_scope();
        scope.annotate_ctx.trait_ctx.clear_binders();

        let trait_def = scope.tysys.def_at(id);
        let self_slot =
            scope
                .tysys
                .type_table
                .borrow_mut()
                .make_type_param(trait_def, "Self".to_string(), 0);
        // Before the parameters, since each one's bounds pin the `Self` they
        // mean, and inside the declaration that is this trait.
        let declaring = SelfBinding::of_static(self_slot, Some(trait_def));
        scope.set_self_binding(declaring);
        let is_affine = scope
            .tysys
            .trait_env
            .decl_header_of(&trait_def)
            .expect("a trait has a header")
            .is_affine;
        // `Self` holds the trait at the trait's own parameters.
        let own = (1..)
            .zip(type_params.iter().filter(|p| p.is_real_type_param()))
            .map(|(slot, param)| {
                (scope.tysys.type_table.borrow_mut()).make_declared_param(
                    trait_def,
                    param.name.clone(),
                    slot,
                    param.is_pack,
                )
            })
            .collect();
        let own_bound = DeclaredBound {
            trait_: TraitRef::new(trait_def, own),
            site: id,
            written: name.to_string(),
            unread: None,
            members: Vec::new(),
        };
        scope.bind_param(
            "Self",
            BinderInScope {
                is_affine,
                ..BinderInScope::undeclared(0, self_slot)
            },
            Vec::new(),
        );
        let trait_ctx = &mut scope.annotate_ctx.trait_ctx;
        trait_ctx.set_bounds(self_slot, vec![own_bound]);
        scope.register_generic_params(trait_def, type_params, 1);
        (scope, self_slot)
    }

    /// What each method call in `func`, a default body of `trait_decl`, selects
    /// through a bound the declaration states, by the call's node.
    ///
    /// The body is walked once per impl inheriting it, standing on that impl's
    /// types, where a projection is only the type it binds: `Self::SeqAccess`
    /// and `Self::MapAccess` bound to one type are one receiver there. Its
    /// author read it with `Self` abstract, so it is walked that way first, in
    /// the frame [`Self::resolve_trait_decl`] gives the trait's signatures, and
    /// each impl's walk takes the bound its author's reading selected. That
    /// walk decides only this: [`Self::resolve_trait_bodies`] reports what the
    /// abstract reading finds, and every fact this one records is dropped.
    fn abstract_selections(
        &mut self,
        trait_decl: DefId,
        func: &Function,
    ) -> Rc<AbstractSelections> {
        if let Some(found) = self.abstract_selection_cache.borrow().get(&func.id) {
            return Rc::clone(found);
        }
        let walk = Scope {
            resolving_home: Some(self.home_module(func.id)),
            suppress_reference_recording: true,
            abstract_selections: Some(hashmap::IndexMap::default()),
            ..Scope::default()
        };
        let logger = self.logger;
        let _quiet = logger.quiet();
        let ((((), walked), _), _) = self.with_lent_semantics(|this| {
            util::replaced(
                this,
                |e| &mut e.infer_holes,
                InferHoleTable::default(),
                |this| {
                    util::replaced(
                        this,
                        |e| &mut e.annotate_ctx,
                        walk,
                        |this| {
                            this.restoring_decls(|this| {
                                this.walk_trait_body(trait_decl, func);
                            });
                        },
                    )
                },
            )
        });
        let selections = Rc::new(
            walked
                .abstract_selections
                .expect("the walk records into the table it was given"),
        );
        self.abstract_selection_cache
            .borrow_mut()
            .insert(func.id, Rc::clone(&selections));
        selections
    }

    /// Walk every body `trait_decl` declares, a default method or a contract
    /// holder, once with `Self` abstract. The trait answers for its bodies
    /// whether or not an impl inherits them: this walk is what the effect and
    /// purity checks and the language service read.
    ///
    /// Each walk also records what [`Self::abstract_selections`] would, so an
    /// impl walked after it reads that rather than walking the body again.
    pub(super) fn resolve_trait_bodies(&mut self, trait_decl: &ast::TraitDecl) {
        let def = self.tysys.def_at(trait_decl.id);
        let bodies: Vec<&Function> = trait_decl
            .methods
            .iter()
            .filter(|m| m.body.is_some())
            .collect();
        if bodies.is_empty() {
            return;
        }
        self.restoring_decls(|this| {
            for func in bodies {
                this.annotate_ctx.abstract_selections = Some(hashmap::IndexMap::default());
                let type_params = this.as_body(Some(BodyKey::Own(func.id)), |this| {
                    this.walk_trait_body(def, func)
                });
                // The declaration's own, checked here once for every impl and
                // outside the body, whose faults they are not.
                let types = &this.sem.types;
                let param_types = types.fn_param_types[&func.id].clone();
                let return_type = types.fn_return_types[&func.id];
                this.record_declared_attrs(func, &param_types, return_type);
                (this.sem.types.decl_type_params).insert(func.id, type_params);
                let selections = this
                    .annotate_ctx
                    .abstract_selections
                    .take()
                    .expect("the walk records into the table it was given");
                this.abstract_selection_cache
                    .borrow_mut()
                    .entry(func.id)
                    .or_insert_with(|| Rc::new(selections));
            }
        });
    }

    /// Run `walk` over trait bodies, every declaration of which is against the
    /// abstract `Self`, so none outlives it. An anonymous struct shape is the
    /// exception: it is interned in the shared type table, so the next sighting
    /// finds the type and mints nothing. So is a local item no impl's copy of
    /// the body declares: reify emits the body in the trait's frame too.
    fn restoring_decls(&mut self, walk: impl FnOnce(&mut Self)) {
        let decls = self.sem.decls.clone();
        walk(self);
        let walked_decls = std::mem::replace(&mut self.sem.decls, decls);
        self.sem.decls.anon_struct_fields = walked_decls.anon_struct_fields;
        self.sem.decls.pending_anonymous_structs = walked_decls.pending_anonymous_structs;
        let unclaimed: Vec<DefId> = (walked_decls.fn_local_defs.iter())
            .filter(|def| !self.sem.decls.fn_local_defs.contains(def))
            .copied()
            .collect();
        self.sem
            .decls
            .local
            .publish(&walked_decls.local, &unclaimed);
        self.sem.decls.fn_local_defs.extend(unclaimed);
    }

    /// Walk `func`, a body `trait_decl` declares, in the frame
    /// [`Self::resolve_trait_decl`] gives the trait's signatures, within
    /// [`Self::restoring_decls`]. Returns `func`'s type parameters in that frame.
    fn walk_trait_body(&mut self, trait_decl: DefId, func: &Function) -> Vec<TirTypeParam> {
        let header = self
            .tysys
            .trait_env
            .decl_header_of(&trait_decl)
            .expect("a trait supplying a body is declared");
        let (name, type_params) = (header.name.clone(), header.type_params.clone());
        let sig = self
            .tysys
            .trait_sig_of(&trait_decl)
            .and_then(|s| s.method(self.tysys.def_at(func.id)))
            .expect("a body is one of its trait's recorded methods")
            .sig
            .decl
            .clone();
        let trait_id = self.tysys.resolutions.defs().ast_id(trait_decl);
        let return_type = sig.written_return(&self.tysys.type_table);
        let (mut scope, _) = self.enter_trait_frame(trait_id, &name, &type_params);
        let method = scope.tysys.def_at(func.id);
        scope.register_generic_params(method, &func.type_params, 0);
        scope.sem.decls.clear_fn_local_items();
        let mut ctx = FunctionContext::new(return_type, func.name.clone());
        assert_eq!(sig.param_types.len(), func.params.len());
        // [`Self::resolve_trait_param_defaults`] walks the defaults.
        for (param, &ty) in func.params.iter().zip(&sig.param_types) {
            scope.bind_body_param(param, ty, &mut ctx);
        }
        scope.walk_fn_body(func, return_type, &mut ctx);
        scope.project_type_params(&func.type_params)
    }

    /// [`Self::resolve_operation_param_defaults`] for a `trait`'s methods, whose
    /// scope binds `Self` as a slot rather than a concrete type.
    pub(super) fn resolve_trait_param_defaults(&mut self, trait_decl: &ast::TraitDecl) {
        let methods = trait_methods_with_defaults(&trait_decl.methods);
        if methods.is_empty() {
            return;
        }
        let (mut scope, _) = self.enter_trait_scope(trait_decl);
        scope.sem.decls.clear_fn_local_items();
        for method in methods {
            let mut method_scope = scope.enter_inherited_type_param_scope();
            let method_def = method_scope.tysys.def_at(method.id);
            method_scope.register_generic_params(method_def, &method.type_params, 0);
            // Both frames are in scope for a default, so both supply the type
            // argument a caller gets by default, in declaration-slot order.
            let type_params: Vec<ast::GenericParam> = trait_decl
                .type_params
                .iter()
                .chain(&method.type_params)
                .cloned()
                .collect();
            method_scope.check_param_defaults(method, &type_params);
        }
    }

    /// Resolve a `trait` declaration in its own frame and record it.
    ///
    /// `Self` takes slot 0 and the trait's own type parameters follow, so a
    /// method signature naming `Self`, `Self::Assoc` or the trait's `T` is
    /// abstract over exactly those slots. An `impl` reads a method back by
    /// filling slot 0 with its target and the rest with its trait arguments
    /// — the same instantiation every other declaration uses, instead of
    /// re-resolving the trait's method AST in the impl's perspective.
    pub(super) fn resolve_trait_decl(&mut self, trait_decl: &ast::TraitDecl) {
        for assoc in &trait_decl.associated_types {
            self.reject_unsupported_assoc_params(&assoc.name, &assoc.type_params);
        }
        let (mut scope, self_slot) = self.enter_trait_scope(trait_decl);

        let decl_slots: Vec<(String, TypeId)> = std::iter::once(("Self".to_string(), self_slot))
            .chain(trait_decl.type_params.iter().filter_map(|tp| {
                scope
                    .annotate_ctx
                    .trait_ctx
                    .binder_of(&scope.tysys.resolutions, tp)
                    .map(|b| (tp.name.clone(), b.type_id))
            }))
            .collect();

        // The effect check reads a requirement's `with` off its sites; these
        // calls report and link them.
        if let ast::TraitHead::Fixed { effects, .. } = &trait_decl.head {
            scope.resolve_effects(effects);
        }
        // Read here for what the clauses owe and report; every reader takes
        // them from `supertrait_clauses`.
        scope.resolve_bounds(&trait_decl.supertraits);
        let mut methods: hashmap::IndexMap<DefId, TraitMethod> = hashmap::IndexMap::default();
        for method in &trait_decl.methods {
            scope.reject_declaration_attrs_on_requirement(&trait_decl.name, method);
            let mut method_scope = scope.enter_inherited_type_param_scope();
            // The head's names were resolved above, once for every method.
            if method.effects_source == ast::EffectsSource::Written {
                method_scope.resolve_effects(&method.effects);
            }
            let method_def = method_scope.tysys.def_at(method.id);
            method_scope.register_generic_params(method_def, &method.type_params, 0);
            // Only slot-consuming parameters, counted as an impl's are below.
            let method_slots: Vec<(String, TypeId)> = method
                .type_params
                .iter()
                .filter(|p| p.is_real_type_param())
                .filter_map(|tp| {
                    method_scope
                        .annotate_ctx
                        .trait_ctx
                        .binder_of(&method_scope.tysys.resolutions, tp)
                        .map(|b| (tp.name.clone(), b.type_id))
                })
                .collect();

            let param_types: Vec<TypeId> = method
                .params
                .iter()
                .map(|p| method_scope.resolve_param_type(p))
                .collect();
            let return_type = method
                .return_type
                .as_ref()
                .map(|t| method_scope.resolve_type(t));
            method_scope.reject_signature_annotations(&method.params, method.return_type.as_ref());

            let mut type_params = decl_slots.clone();
            type_params.extend(method_slots);

            let lends = method.written_lend();
            let return_type =
                call_type(return_type, lends, &method_scope.tysys.type_table.borrow());
            methods.insert(
                method_def,
                TraitMethod {
                    sig: MethodSig {
                        def: method_def,
                        decl: DeclSig {
                            type_params,
                            param_types,
                            return_type,
                            lends,
                            own_effects: own_effect_params(&method.type_params),
                        },
                        self_kind: method
                            .params
                            .first()
                            .map(|p| p.self_kind)
                            .unwrap_or(SelfKind::None),
                        params: method
                            .params
                            .iter()
                            .filter(|p| p.self_kind == SelfKind::None)
                            .map(|p| sig::Param {
                                name: p.name.clone(),
                                is_mut: p.is_mut,
                                default: p.default.clone(),
                            })
                            .collect(),
                        declaring_slot_count: decl_slots.len() as u32,
                        // A declaration numbers its own slots densely from
                        // zero, so the count is also one past its last.
                        declaring_slot_end: decl_slots.len() as u32,
                        declaring_impl: None,
                        trait_frame: TypeArgMap::default(),
                        own_params: own_params_of(&method.type_params),
                        cm_name: method.attrs.iter().find_map(Attribute::cm_identifier),
                        is_async: method.is_async,
                        defaults_module: method_scope.current_module_source.clone(),
                    },
                    default_body: method
                        .body
                        .as_ref()
                        .map(|_| std::rc::Rc::new(method.clone())),
                    is_reserved: (method_scope.tysys.resolutions.defs()).is_reserved(method_def),
                },
            );
        }

        let module = scope.current_module_source.clone();
        let trait_def = scope.tysys.def_at(trait_decl.id);
        scope
            .sem
            .decls
            .trait_sigs
            .insert(trait_def, TraitSig { module, methods });
    }

    /// The scope an `interface` / `resource` declaration's operations resolve
    /// in: its type parameters, and for a resource `Self` bound to the declaring
    /// resource. That `Self` type comes back too, because it is the receiver's.
    ///
    /// It is constructed after the type params are in scope, so a generic
    /// resource's `Self` can take its own `TypeParam`s as arguments (which
    /// gap-2 substitution then specialises per impl-block instantiation).
    fn enter_operation_scope(
        &mut self,
        owner: DefId,
        type_params: &[ast::GenericParam],
        resource_self: Option<DefId>,
    ) -> (TypeParamScope<'_, 'a, H>, Option<TypeId>) {
        let mut scope = self.enter_decl_params_scope(owner, type_params);
        let self_type: Option<TypeId> = resource_self.map(|def| {
            if type_params.iter().any(|p| !p.is_effect) {
                let type_arg_ids: Vec<TypeId> = type_params
                    .iter()
                    .filter(|p| !p.is_effect)
                    .map(|p| {
                        scope
                            .annotate_ctx
                            .trait_ctx
                            .binder_of(&scope.tysys.resolutions, p)
                            .map(|b| b.type_id)
                            .expect("type param registered by register_generic_params")
                    })
                    .collect();
                scope
                    .tysys
                    .type_table
                    .borrow_mut()
                    .make_generic_instance(def, type_arg_ids)
            } else {
                scope.tysys.type_table.borrow_mut().make_resource(def)
            }
        });
        if let Some(type_id) = self_type {
            // A resource declaration, so `Self` is the resource and no trait
            // declares names off it.
            scope.set_self_binding(SelfBinding::of_static(type_id, None));
        }
        (scope, self_type)
    }

    /// Lower an effect or resource declaration's method list to [`TirEffectOp`]s.
    /// `resource_self` marks a resource decl, whose `&self` shorthand becomes a
    /// real parameter at index 0 to match its `$cm_binding__*(self, args)`;
    /// an effect decl takes no receiver.
    pub(super) fn resolve_effect_ops(
        &mut self,
        owner: DefId,
        type_params: &[ast::GenericParam],
        methods: &[ast::Function],
        resource_self: Option<DefId>,
    ) -> Vec<TirEffectOp> {
        let (mut scope, self_type) = self.enter_operation_scope(owner, type_params, resource_self);

        let decl_slots: Vec<(String, TypeId)> = scope
            .annotate_ctx
            .trait_ctx
            .type_params
            .iter()
            .filter(|(_, b)| {
                let id = &b.type_id;
                let table = scope.tysys.type_table.borrow();
                matches!(
                    table.get(*id),
                    ResolvedType::TypeParam { .. } | ResolvedType::TypePack { .. }
                )
            })
            .map(|(name, b)| (name.clone(), b.type_id))
            .collect();

        let mut ops = Vec::with_capacity(methods.len());
        for method in methods {
            let mut params = Vec::with_capacity(method.params.len());
            let mut sig_params = Vec::with_capacity(method.params.len());
            let mut next_local: u32 = 0;
            for p in &method.params {
                // A resource method's receiver is its first regular parameter,
                // so the dispatch wrapper and the cm_binding adapter agree on
                // signature shape `(self, ...)`. An interface has no `Self`,
                // and the receiver its operation writes is refused.
                if p.self_kind != SelfKind::None && self_type.is_none() {
                    continue;
                }
                let type_id = scope.resolve_param_type(p);
                let name = if matches!(p.self_kind, SelfKind::None) {
                    sig_params.push(sig::Param {
                        name: p.name.clone(),
                        is_mut: p.is_mut,
                        default: p.default.clone(),
                    });
                    p.name.clone()
                } else {
                    // The AST `&self`/`&mut self` shorthand has an
                    // empty name field; give it a real name so
                    // downstream phases that key by parameter name
                    // (WIR `param_names`, the closure synthesis's
                    // `Local { name }` builder, ...) round-trip
                    // unambiguously.
                    "self".to_string()
                };
                params.push(TirParam {
                    name,
                    type_id,
                    local_index: next_local,
                    is_mut: p.is_mut,
                    span: p.span,
                });
                next_local += 1;
            }
            let return_type = method
                .return_type
                .as_ref()
                .map(|ty| scope.resolve_type(ty))
                .unwrap_or(TypeTable::UNIT);
            scope.reject_signature_annotations(&method.params, method.return_type.as_ref());
            // The bare `#[cm("...")]` payload, unsplit on `#`, recorded on the
            // signature so every call site reads the same one.
            let cm_name = method.attrs.iter().find_map(Attribute::cm_identifier);
            if cm_name.is_some() {
                for param in &params {
                    scope.check_import_param_closure(
                        &method.name,
                        &param.name,
                        param.type_id,
                        param.span,
                    );
                }
                if scope.type_contains_closure(return_type) {
                    let _ = scope.emit(TypeError::ClosureAtCmBoundary {
                        function: method.name.clone(),
                        position: "return type".to_string(),
                        span: method.span,
                    });
                }
            }
            if method.is_async
                && scope
                    .tysys
                    .type_table
                    .borrow()
                    .as_async_call(return_type)
                    .is_none()
            {
                let _ = scope.emit(TypeError::AsyncOpMustReturnAsyncCall {
                    op_name: method.name.clone(),
                    span: method.span,
                });
            }
            let self_kind = if self_type.is_some() {
                method
                    .params
                    .first()
                    .map_or(SelfKind::None, |p| p.self_kind)
            } else {
                SelfKind::None
            };
            let method_def = scope.tysys.def_at(method.id);
            let defaults_module = scope.current_module_source.clone();
            scope.sem.decls.method_sigs.insert(
                method_def,
                MethodSig {
                    def: method_def,
                    decl: DeclSig {
                        type_params: decl_slots.clone(),
                        param_types: params.iter().map(|p| p.type_id).collect(),
                        return_type: method.return_type.as_ref().map(|_| return_type),
                        // An operation is answered by `resume`, so it returns.
                        lends: None,
                        own_effects: own_effect_params(&method.type_params),
                    },
                    self_kind,
                    params: sig_params,
                    declaring_slot_count: decl_slots.len() as u32,
                    // A declaration numbers its own slots densely from zero, so
                    // the count is also one past its last.
                    declaring_slot_end: decl_slots.len() as u32,
                    declaring_impl: None,
                    trait_frame: TypeArgMap::default(),
                    // An `interface` / `resource` operation declares no type
                    // parameters of its own.
                    own_params: Vec::new(),
                    cm_name: cm_name.clone(),
                    is_async: method.is_async,
                    defaults_module,
                },
            );

            ops.push(TirEffectOp {
                def: method_def,
                name: method.name.clone(),
                params,
                return_type,
                span: method.span,
                cm_name,
                is_async: method.is_async,
                has_default: method.body.is_some(),
            });
        }
        ops
    }

    /// Reject what an operation declares that dispatch cannot honour, so a
    /// declaration says only what the language delivers. Each row pairs the
    /// offending shape with the message explaining why it cannot work.
    pub(super) fn reject_unsupported_operation_clauses(
        &self,
        owner: &str,
        methods: &[ast::Function],
        kind: OperationOwner,
    ) {
        let is_resource = matches!(kind, OperationOwner::Resource { .. });
        let host_resource = matches!(kind, OperationOwner::Resource { has_host: true, .. });
        let generic_resource = matches!(kind, OperationOwner::Resource { generic: true, .. });
        for method in methods {
            // An operation of a resource the host implements is a CM import in
            // every case; an effect operation only when it carries the
            // attribute.
            let cm_backed = host_resource || method.attrs.iter().any(|a| a.cm_boundary.is_some());
            // A resource method's `&self` becomes the CM adapter's first
            // parameter; an effect operation is called as `E::op(args)`.
            let receiver = (!is_resource)
                .then(|| {
                    method
                        .params
                        .iter()
                        .find(|p| p.self_kind != ast::SelfKind::None)
                })
                .flatten();
            let rejections: [(Option<Span>, &'static str); 7] = [
                (
                    method.body.as_ref().filter(|_| cm_backed).map(|b| b.span),
                    "cannot carry a default implementation: a Component Model import backs it, \
                     so it has no no-handler case for a default to serve",
                ),
                (
                    method
                        .body
                        .as_ref()
                        .filter(|_| generic_resource && !cm_backed)
                        .map(|b| b.span),
                    "cannot carry a default implementation: one on an operation of a generic \
                     resource is not supported yet",
                ),
                (
                    method
                        .body
                        .as_ref()
                        .filter(|_| is_resource && !cm_backed && method.releases_resource())
                        .map(|b| b.span),
                    "cannot carry a default implementation: one on `drop` is not supported yet",
                ),
                (
                    (method.is_async && method.body.is_some()).then_some(method.span),
                    "cannot carry a default implementation: an async operation's call site is \
                     typed as an `AsyncCall`, which a plain body does not produce",
                ),
                (
                    receiver.map(|p| p.span),
                    "cannot take a `self` receiver: an operation is called as \
                     `Effect::op(args)`, with no receiver to bind it to",
                ),
                (
                    (!method.effects.is_empty()).then_some(method.span),
                    "cannot declare effects: an operation's effects are not required at its \
                     call sites, so a default implementation must be performable wherever it \
                     is dispatched — reach for an `#[ambient]` function",
                ),
                (
                    method
                        .type_params
                        .iter()
                        .any(ast::GenericParam::is_real_type_param)
                        .then_some(method.span),
                    "cannot declare type parameters: dispatch holds one slot per operation, \
                     not one per instantiation",
                ),
            ];
            for (span, detail) in rejections {
                let Some(span) = span else {
                    continue;
                };
                let _ = self.emit(TypeError::OperationClauseNotAllowed {
                    owner: owner.to_string(),
                    operation: method.name.clone(),
                    detail,
                    span,
                });
            }
            self.reject_declaration_attrs_on_requirement(owner, method);
        }
    }

    /// Reject the body-less declaration attributes on a method requirement, in
    /// a `trait` as in an `interface`. A requirement is dispatched to an impl,
    /// and that impl is what answers each of them. A method with a default body
    /// is reported where its body's declaration attributes are recorded.
    pub(super) fn reject_declaration_attrs_on_requirement(
        &self,
        owner: &str,
        method: &ast::Function,
    ) {
        if method.body.is_some() {
            return;
        }
        for (attr, name, bodyless) in attribute::bodyless(&method.attrs) {
            let _ = self.emit(TypeError::AttributeOnRequirement {
                owner: owner.to_string(),
                operation: method.name.clone(),
                attribute: name,
                reason: bodyless.on_requirement,
                span: attr.span,
            });
        }
    }

    /// Check one method's parameter defaults against their parameter types, with
    /// the earlier parameters in scope and `type_params`' own defaults applied.
    /// The parameters are bound as the declaration's own, so the move check
    /// judges the defaults of a declaration without a body as it judges any.
    fn check_param_defaults(&mut self, method: &ast::Function, type_params: &[ast::GenericParam]) {
        let affine_params = self.annotate_ctx.trait_ctx.affine_params();
        self.sem
            .types
            .decl_affine_params
            .entry(method.id)
            .or_insert(affine_params);
        let mut ctx = FunctionContext::new(TypeTable::UNIT, method.name.clone());
        let decl = self.tysys.def_at(method.id);
        let mut earlier = Vec::new();
        for (index, param) in method.params.iter().enumerate() {
            let type_id = self.resolve_param_type(param);
            if let Some(default_ast) = &param.default {
                let of = DefaultOf { decl, index };
                self.check_param_default(default_ast, type_id, type_params, &earlier, of, &mut ctx);
            }
            self.bind_declared_param(param, type_id, &mut ctx);
            earlier.push((param.id, type_id));
        }
    }

    /// Walk each operation's parameter defaults in the declaring scope, the way
    /// [`Self::resolve_function`] walks a free function's. Each default's
    /// holder is emitted from the AST, and reads back what this walk records:
    /// the default's expression types, and the use→def edges that keep what it
    /// names alive.
    pub(super) fn resolve_operation_param_defaults(
        &mut self,
        owner: DefId,
        type_params: &[ast::GenericParam],
        methods: &[ast::Function],
        resource_self: Option<DefId>,
    ) {
        let methods = bodiless_with_defaults(methods);
        if methods.is_empty() {
            return;
        }
        let (mut scope, _) = self.enter_operation_scope(owner, type_params, resource_self);
        // A default names no function-local item, and the table holds whatever
        // the last body walked left behind.
        scope.sem.decls.clear_fn_local_items();
        for method in methods {
            scope.check_param_defaults(method, type_params);
        }
    }

    /// Resolve a global variable declaration for its fact-recording side
    /// effects. Reify (`reify_global`) is the sole producer of the `TirGlobal`,
    /// re-emitting the initializer from the AST + recorded per-`AstId`
    /// expression types, so the body walk builds no TIR here.
    pub(super) fn resolve_global(&mut self, global_decl: &GlobalDecl) {
        let ty = self.resolve_type(&global_decl.ty);

        // Global initialization has no locals; the context only carries the
        // `#function` label. Reify must reproduce it byte-for-byte so the
        // per-`AstId` expression types line up, so both route through
        // `global_name`.
        let mut ctx = FunctionContext::new(
            ty,
            global_name(&self.current_module_source, &global_decl.name),
        );

        let initializer_type = self.resolve_expr(&global_decl.initializer, &mut ctx, Some(ty));

        self.typecheck_value(&global_decl.initializer, initializer_type, ty);
        self.record_param_attr(global_decl);
    }

    /// Resolve a variant declaration
    pub(super) fn resolve_variant_decl(&mut self, variant_decl: &ast::VariantDecl) {
        self.record_decl_type_params(variant_decl.id, &variant_decl.type_params);
        let owner = self.tysys.def_at(variant_decl.id);
        let payloads: Vec<TypeId> = self.tysys.data.variant_cases[&owner]
            .cases
            .iter()
            .map(|case| case.payload)
            .collect();
        let scope = self.enter_decl_params_scope(owner, &variant_decl.type_params);
        for (case, payload) in variant_decl.cases.iter().zip(payloads) {
            scope.refuse_held_mut_ref(payload, Holder::Held("a variant payload"), case.name_span);
        }
    }

    /// Record a data declaration's type parameters, defaults resolved in its
    /// own scope, for reify to read back.
    pub(super) fn record_decl_type_params(
        &mut self,
        decl_id: ast::AstId,
        params: &[ast::GenericParam],
    ) {
        let owner = self.tysys.def_at(decl_id);
        let type_params = self
            .enter_decl_params_scope(owner, params)
            .project_type_params(params);
        self.sem.types.decl_type_params.insert(decl_id, type_params);
    }

    /// Resolve `func`'s canonical signature (see
    /// [`super::sem::decls::FunctionSig`]) and record its declared return
    /// type on `function_return_types`. The one signature resolution per
    /// function in the decl pass — the body walk re-resolves only to
    /// record per-node facts.
    pub(super) fn record_function_sig(&mut self, func: &Function) -> FunctionSig {
        let owner = self.tysys.def_at(func.id);
        let mut scope = self.enter_decl_params_scope(owner, &func.type_params);
        let real_type_params: Vec<(String, TypeId)> = func
            .type_params
            .iter()
            .filter(|p| p.is_real_type_param())
            .map(|p| {
                let binder = scope
                    .annotate_ctx
                    .trait_ctx
                    .binder_of(&scope.tysys.resolutions, p)
                    .expect("the frame binds each parameter the function declares");
                (p.name.clone(), binder.type_id)
            })
            .collect();
        let param_types: Vec<TypeId> = func
            .params
            .iter()
            .map(|p| scope.resolve_param_type(p))
            .collect();
        let return_type = func.return_type.as_ref().map(|t| scope.resolve_type(t));
        // The frame still holds this function's type parameters, so they are
        // not mistaken for unknown names.
        scope.reject_signature_annotations(&func.params, func.return_type.as_ref());
        let effects = scope.resolve_effects(&func.effects);
        drop(scope);
        self.sem
            .decls
            .function_return_types
            .insert(func.name.clone(), return_type.unwrap_or(TypeTable::UNIT));
        let lends = func.lends();
        let return_type = call_type(return_type, lends, &self.tysys.type_table.borrow());
        FunctionSig {
            decl: DeclSig {
                type_params: real_type_params,
                param_types,
                return_type,
                lends,
                own_effects: own_effect_params(&func.type_params),
            },
            params: func
                .params
                .iter()
                .map(|p| sig::Param {
                    name: p.name.clone(),
                    is_mut: p.is_mut,
                    default: p.default.clone(),
                })
                .collect(),
            effects,
        }
    }

    /// The return type `func`'s recorded [`super::sem::decls::FunctionSig`]
    /// declares, resolved in the signature's frame so a generic one's
    /// `TypeParam` ids match the body's. The decl pass records one for every
    /// free function.
    fn recorded_return_type(&self, func: &Function) -> Option<TypeId> {
        let def = self.tysys.resolutions.defs().of_ast_id(func.id)?;
        let sig = self.sem.decls.function_sigs.get(&def)?;
        Some(sig.decl.written_return(&self.tysys.type_table))
    }

    /// Resolve a function for its facts.
    pub(super) fn resolve_function(&mut self, func: &Function) {
        self.as_body(Some(BodyKey::Own(func.id)), |this| {
            this.resolve_function_with_self(func, None);
        });
    }

    /// [`Self::resolve_function`] on a resource operation's default, where
    /// `Self` is the resource of type `resource`.
    pub(super) fn resolve_resource_default(&mut self, func: &Function, resource: TypeId) {
        let binding = SelfBinding::of_static(resource, None);
        self.as_body(Some(BodyKey::Own(func.id)), |this| {
            this.resolve_function_with_self(func, Some(binding));
        });
    }

    fn resolve_function_with_self(&mut self, func: &Function, self_binding: Option<SelfBinding>) {
        let mut scope = self.enter_inherited_type_param_scope();
        if let Some(binding) = self_binding {
            scope.set_self_binding(binding);
        }
        scope.annotate_ctx.trait_ctx.clear_binders();
        scope.annotate_ctx.trait_ctx.clear_bounds();
        scope.sem.decls.clear_fn_local_items();

        scope.reject_second_effect_param(&func.type_params);

        let owner = scope.tysys.def_at(func.id);
        scope.register_generic_params(owner, &func.type_params, 0);

        // An interface operation's default body is walked as a function but
        // records no signature of its own; it declares no type parameters, so
        // resolving its return type here gives the ids the signature would.
        let return_type = match scope.recorded_return_type(func) {
            Some(return_type) => return_type,
            None => func
                .return_type
                .as_ref()
                .map(|t| scope.resolve_type(t))
                .unwrap_or(TypeTable::UNIT),
        };

        scope
            .sem
            .decls
            .function_return_types
            .insert(func.name.clone(), return_type);

        let mut ctx = FunctionContext::new(return_type, func.name.clone());
        if func.is_async {
            ctx.is_async = true;
            ctx.task_return_type = Some(return_type);
        }

        // Resolve parameters. A default expression resolves in the callee's
        // lexical scope with only the earlier parameters visible, so it reaches
        // the definition module's private items. An `export fn` takes no
        // parameter default, and nothing crossing the Component Model boundary
        // takes a closure: the ABI represents neither.
        let crosses_cm_boundary = func.is_export || func.is_cm_import();
        for target in &func.export_targets {
            let names_world = scope
                .tysys
                .resolutions
                .declared(target.world.id)
                .is_some_and(|def| scope.tysys.resolutions.defs().kind(def) == DefKind::World);
            if !names_world {
                let _ = scope.emit(TypeError::ExportTargetNotWorld {
                    world: target.world.name.clone(),
                    span: target.span,
                });
            }
        }

        let mut param_types = Vec::with_capacity(func.params.len());
        for param in &func.params {
            let type_id = scope.resolve_param_type(param);
            if func.is_export {
                scope.check_published(
                    func,
                    &format!("parameter '{}'", param.name),
                    type_id,
                    param.span,
                );
            }
            if func.is_cm_import() {
                scope.check_import_param_closure(&func.name, &param.name, type_id, param.span);
            } else if func.is_export && scope.type_contains_closure(type_id) {
                let _ = scope.emit(TypeError::ClosureAtCmBoundary {
                    function: func.name.clone(),
                    position: format!("parameter '{}'", param.name),
                    span: param.span,
                });
            }
            if func.is_export {
                scope.check_export_resources(
                    func,
                    format!("parameter '{}'", param.name),
                    type_id,
                    param.span,
                );
            }
            // A reference or a view has no CM representation. Rejecting it here keeps the
            // static "an `export` appears in WIT" guarantee: reaching
            // `wit_emit` instead drops the component-type section wholesale.
            // A synchronous import's `&ListView<T>` is the exception: it crosses
            // as the `list<T>` it views, read before the call returns.
            let lends_list = func.is_cm_import()
                && !func.is_async
                && scope
                    .tysys
                    .type_table
                    .borrow()
                    .list_view_ref_element(type_id)
                    .is_some();
            if crosses_cm_boundary
                && !lends_list
                && let Some(reference) = scope.cm_ref_within(type_id)
            {
                let _ = scope.emit(TypeError::RefAtCmBoundary {
                    function: func.name.clone(),
                    position: format!("parameter '{}'", param.name),
                    reference: scope.tysys.type_table.borrow().name(reference),
                    span: param.span,
                });
            }
            if func.is_export
                && let Some(default_ast) = &param.default
            {
                let _ = scope.emit(TypeError::DefaultInExportFn {
                    function: func.name.clone(),
                    param: param.name.clone(),
                    span: default_ast.span(),
                });
            }
            let earlier: Vec<(AstId, TypeId)> = (func.params.iter().map(|p| p.id))
                .zip(param_types.iter().copied())
                .collect();
            let decl = scope.tysys.def_at(func.id);
            scope.bind_fn_param(param, type_id, &func.type_params, &earlier, decl, &mut ctx);
            param_types.push(type_id);
        }

        // Closures cannot cross the CM boundary in return position either.
        if crosses_cm_boundary && scope.type_contains_closure(return_type) {
            let _ = scope.emit(TypeError::ClosureAtCmBoundary {
                function: func.name.clone(),
                position: "return type".to_string(),
                span: func.span,
            });
        }
        if func.is_export {
            scope.check_published(func, "return type", return_type, func.span);
            scope.check_export_resources(func, "return type".to_string(), return_type, func.span);
        }
        if crosses_cm_boundary && let Some(reference) = scope.cm_ref_within(return_type) {
            let _ = scope.emit(TypeError::RefAtCmBoundary {
                function: func.name.clone(),
                position: "return type".to_string(),
                reference: scope.tysys.type_table.borrow().name(reference),
                span: func.span,
            });
        }

        scope.walk_fn_body(func, return_type, &mut ctx);

        let type_params = scope.project_type_params(&func.type_params);

        // The decl pass records a signature's effects; an operation's default
        // body has no signature of its own.
        if !scope.sem.types.function_effects.contains_key(&func.id) {
            let effects = scope.resolve_effects(&func.effects);
            scope.sem.types.function_effects.insert(func.id, effects);
        }

        // Record what `task return` delivers, so reify can set
        // `task_return_type` for resource-store inference.
        if func.is_async {
            scope
                .sem
                .types
                .function_task_returns
                .insert(func.id, return_type);
        }

        drop(scope);

        self.record_declared_attrs(func, &param_types, return_type);
        let types = &mut self.sem.types;
        types.fn_param_types.entry(func.id).or_insert(param_types);
        types.fn_return_types.entry(func.id).or_insert(return_type);
        types.decl_type_params.insert(func.id, type_params);
    }

    /// Resolve a test declaration's body for its facts, under the name reify
    /// gives its function.
    pub(super) fn resolve_test_decl(
        &mut self,
        test_decl: &ast::TestDecl,
        test_index: usize,
        module_is_todo: bool,
    ) {
        let meta = test_decl.metadata(module_is_todo);
        let function_name = test_function_name(&meta, test_index, test_decl.name.as_deref());

        // Named as reify names it, so `#function` literals match.
        let mut ctx = FunctionContext::new(TypeTable::UNIT, function_name);

        self.sem.decls.clear_fn_local_items();

        self.settling_selections(Undecided::Report, |this| {
            this.resolve_block(&test_decl.body, &mut ctx, None);
        });
    }

    /// Resolve a method. Under `impl_is_concrete` the surrounding impl is a fully
    /// concrete instantiation, so its arguments are *not* registered as impl type
    /// params — there is no free parameter to keep aligned, unlike
    /// `impl TreeMap<String, V>`. The signature then resolves to `&List<u8>` and
    /// reify emits a standalone `List<u8>::method`.
    pub(super) fn resolve_method(
        &mut self,
        func: &Function,
        struct_name: &str,
        impl_type: &Type,
        trait_name: Option<&FqTraitName>,
        trait_type: Option<&Type>,
        impl_is_concrete: bool,
        impl_declared_params: &[ast::GenericParam],
        recorded_sig: Option<&MethodSig>,
        impl_def: DefId,
    ) {
        // `recorded_sig` is `None` for a trait's own default-bodied method,
        // which was written against the trait's `Self`, not this impl's.
        let abstract_selections = recorded_sig.is_none().then(|| {
            let trait_decl = trait_name
                .and_then(FqTraitName::canonical)
                .expect("a default body is synthesised from its trait's declaration");
            self.abstract_selections(trait_decl, func)
        });

        let mut scope = self.enter_inherited_type_param_scope();
        scope.annotate_ctx.trait_ctx.clear_binders();
        scope.sem.decls.clear_fn_local_items();

        let frame = scope.enter_impl_method_frame(
            impl_def,
            func,
            impl_type,
            trait_type,
            impl_is_concrete,
            impl_declared_params,
        );
        let impl_type_params = frame.impl_type_params;
        let type_param_list = frame.method_type_params;

        // Keyed by the method's globally-unique `AstId`; per-impl
        // `ModuleSemantics` snapshots disambiguate one trait default body
        // synthesised into several impls.
        let method_key = func.id;
        scope
            .sem
            .types
            .method_impl_type_params
            .insert(method_key, impl_type_params);

        // The receiver is named by the module that declares it — the written
        // name alone is not an identity. `display_name` below stays bare: it is
        // what diagnostics show, not what the registry keys on.
        let qualified_struct_name = scope.receiver_name_of_impl(impl_type, impl_declared_params);
        let mangled_name =
            LocalMethodName::format_local(&qualified_struct_name, trait_name, &func.name);

        // Diagnostics show the written name, not the registry key.
        let display_name =
            LocalMethodName::format_local(&FqTypeName::binder(struct_name), None, &func.name);

        // Publish the mangled + display
        // names for reify to read straight off `MethodNames` instead of
        // running `format_local` itself against the impl facts.
        if recorded_sig.is_none() {
            scope.sem.types.method_names.insert(
                func.id,
                MethodNames {
                    display: display_name.clone(),
                    mangled: mangled_name.clone(),
                },
            );
        }

        scope.annotate_ctx.trait_ctx.abstract_selections = abstract_selections;

        // From here on the method's own AST is read, which a trait's default
        // body wrote in the trait's module, whichever impl inherits it.
        let home = Some(scope.home_module(func.id));
        // `with_resolving_home` would hand the walk the bare `Elaborator`, and
        // the walk reads type parameters in this scope's frame.
        let ((method_resolved_param_types, return_type, param_types, type_params), _) =
            util::replaced(
                &mut scope,
                |s| &mut s.annotate_ctx.resolving_home,
                home,
                |scope| {
                    scope.walk_method_in_home(
                        func,
                        trait_name,
                        recorded_sig,
                        mangled_name.clone(),
                        display_name,
                    )
                },
            );

        drop(scope);

        // In `func.params` order, receiver included.
        self.record_declared_attrs(func, &param_types, return_type);
        if recorded_sig.is_none() {
            self.sem.types.fn_param_types.insert(func.id, param_types);
            self.sem.types.fn_return_types.insert(func.id, return_type);
        }
        self.sem.types.decl_type_params.insert(func.id, type_params);

        // Store type parameters for generic methods (for call site substitution)
        if !func.type_params.is_empty() {
            self.sem
                .decls
                .generic_method_params
                .insert(mangled_name.clone(), type_param_list);
            self.sem
                .decls
                .generic_method_resolved_param_types
                .insert(mangled_name, method_resolved_param_types);
        }
    }
}

impl<H: CompilerHost> TypeParamScope<'_, '_, H> {
    /// Walk a method's signature and body in the frame [`Elaborator::resolve_method`]
    /// entered, answering its resolved parameter types (the value ones, for a
    /// generic method), return type, parameter types, and type parameters.
    fn walk_method_in_home(
        &mut self,
        func: &Function,
        trait_name: Option<&FqTraitName>,
        recorded_sig: Option<&MethodSig>,
        mangled_name: String,
        display_name: String,
    ) -> (Vec<TypeId>, TypeId, Vec<TypeId>, Vec<TirTypeParam>) {
        // A method the impl block declares has its canonical signature from
        // the decl pass, resolved in this same frame; reading it back is what
        // keeps the two passes from drifting. A trait *default* method being
        // synthesised into this impl has no such entry: its signature is
        // canonical per impl, not per declaration, so it resolves here until
        // the trait-decl digest (S6) gives it a per-impl key.
        let return_type = match recorded_sig {
            Some(sig) => sig.decl.written_return(&self.tysys.type_table),
            None => func
                .return_type
                .as_ref()
                .map(|t| self.resolve_type(t))
                .unwrap_or(TypeTable::UNIT),
        };
        self.sem
            .decls
            .function_return_types
            .insert(mangled_name, return_type);

        let mut ctx = FunctionContext::new(return_type, display_name);
        // `resume` is valid only in a handler method body (WEP 2026-04-11).
        if let Some(handled) = trait_name.and_then(FqTraitName::canonical)
            && let kind = self.tysys.resolutions.defs().kind(handled)
            && kind.is_effect()
        {
            ctx.delivers = ReturnKeyword::Resume;
            let async_op = self
                .tysys
                .answered_operation_sig(handled, func.id)
                .filter(|op| op.is_async)
                .map(|op| op.cm_name.is_some());
            if async_op == Some(false) {
                let _ = self.emit(TypeError::AsyncUserEffectHandlerUnsupported {
                    interface_name: self.tysys.resolutions.defs().name(handled).to_string(),
                    op_name: func.name.clone(),
                    span: func.span,
                });
            }
        }

        // Parameter types come from the decl pass for a method the impl block
        // declares; a synthesised trait default resolves its own (S5a).
        let param_types: Vec<TypeId> = match recorded_sig {
            Some(sig) => sig.decl.param_types.clone(),
            None => func
                .params
                .iter()
                .map(|param| self.resolve_param_type(param))
                .collect(),
        };

        // Defaults are the trait's, value and type parameters alike (WEP
        // 2026-04-11), and the block restates the lists without one.
        // `recorded_sig` is `None` for a trait's own default-bodied method,
        // elaborated here once per implementing type: that one is the
        // declaration, so it may write both.
        if trait_name.is_some() && recorded_sig.is_some() {
            for type_param in &func.type_params {
                if let Some(default) = &type_param.default {
                    let _ = self.emit(TypeError::TypeParamDefaultInTraitImpl {
                        method: func.name.clone(),
                        param: type_param.name.clone(),
                        span: default.span(),
                    });
                }
            }
            for param in &func.params {
                if let Some(default) = &param.default {
                    let _ = self.emit(TypeError::DefaultInTraitImpl {
                        method: func.name.clone(),
                        param: param.name.clone(),
                        span: default.span(),
                    });
                }
            }
        }

        // Resolve parameters (including &self). Defaults are resolved in the
        // method's lexical scope with earlier parameters already bound.
        assert_eq!(param_types.len(), func.params.len());
        let decl = self.tysys.def_at(func.id);
        let mut earlier = Vec::new();
        for (param, &type_id) in func.params.iter().zip(param_types.iter()) {
            self.bind_fn_param(param, type_id, &func.type_params, &earlier, decl, &mut ctx);
            earlier.push((param.id, type_id));
        }

        self.walk_fn_body(func, return_type, &mut ctx);

        let type_params = self.project_type_params(&func.type_params);

        // Store resolved param types for generic methods (before restoring type params scope)
        // so TypeParams have the correct ids for later inference at call sites.
        let method_resolved_param_types: Vec<TypeId> = if func.type_params.is_empty() {
            vec![]
        } else {
            func.params
                .iter()
                .filter(|p| p.self_kind == SelfKind::None)
                .map(|p| self.resolve_type(&p.ty))
                .collect()
        };

        // The decl pass records a declared method's effects; a trait's default
        // body, walked once per impl, records into that impl's facts here.
        if recorded_sig.is_none() {
            let effects = self.resolve_effects(&func.effects);
            self.sem.types.function_effects.insert(func.id, effects);
        }

        (
            method_resolved_param_types,
            return_type,
            param_types,
            type_params,
        )
    }
}

impl TypeSystem {
    /// Whether `impl_ty` is a concrete instantiation (`impl List<u8>`, `impl Tag for
    /// [i32, i32]`): every target argument pins a position (`arg_pins`). A
    /// parameter the target never names (`S` in `impl<S> From<S> for
    /// Bx<i32>`) leaves the block generic, one instance per argument the trait
    /// reference takes.
    pub(super) fn impl_is_concrete_instantiation(
        &self,
        impl_ty: &ast::Type,
        type_params: &[ast::GenericParam],
    ) -> bool {
        let Some(args) = impl_target_args(impl_ty) else {
            return false;
        };
        !args.is_empty()
            && args.iter().all(|a| self.arg_pins(a))
            && type_params
                .iter()
                .filter(|param| param.is_real_type_param())
                .all(|param| args.iter().any(|a| a.mentions(&param.name)))
    }
}

/// The methods giving a parameter a default that no body walk reaches. A
/// method with a body walks its defaults in that body, and walking them again
/// would rewrite facts one body already settled from another.
pub(super) fn bodiless_with_defaults(methods: &[ast::Function]) -> Vec<&ast::Function> {
    methods
        .iter()
        .filter(|m| m.body.is_none() && has_default(m))
        .collect()
}

/// The trait methods giving a parameter a default, with a body or without. A
/// trait body is walked within [`Elaborator::restoring_decls`], which keeps
/// nothing a default declares, so the declaration walks them all. A clause
/// holder restates its method's parameters, defaults and all.
pub(super) fn trait_methods_with_defaults(methods: &[ast::Function]) -> Vec<&ast::Function> {
    methods
        .iter()
        .filter(|m| !m.is_contract_holder() && has_default(m))
        .collect()
}

fn has_default(method: &ast::Function) -> bool {
    method.params.iter().any(|p| p.default.is_some())
}

/// Which declaration an operation belongs to. A resource's operations take a
/// `&self` receiver, and are Component Model imports where the host implements
/// the resource; an effect's are neither.
#[derive(Clone, Copy)]
pub(super) enum OperationOwner {
    Interface,
    Resource { has_host: bool, generic: bool },
}

/// Every identifier an expression spells: its node, name and span.
#[derive(Default)]
struct SpelledIdents(Vec<(AstId, String, Span)>);

impl AstVisitor<'_> for SpelledIdents {
    fn visit_expr(&mut self, expr: &ast::Expr) {
        if let ast::Expr::Ident(ident) = expr {
            self.0.push((ident.id, ident.name.clone(), ident.span));
        }
        walk_expr(self, expr);
    }
}

/// A default's place: the declaration, and the parameter's or field's position
/// in it.
#[derive(Clone, Copy)]
struct DefaultOf {
    decl: DefId,
    index: usize,
}

/// Whether an expression may read the site's location: it writes a location
/// literal, or fills a parameter default of its own, which a call or a for-of
/// may. An operator, an index or a conversion reaches a trait method, whose
/// impl declares no default, and a struct literal fills field defaults, which
/// are not redirected.
#[derive(Default)]
struct ReachesLocation(bool);

impl AstVisitor<'_> for ReachesLocation {
    fn visit_stmt(&mut self, stmt: &ast::Stmt) {
        self.0 |= matches!(stmt, ast::Stmt::ForOf(_));
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &ast::Expr) {
        match expr {
            ast::Expr::Literal(literal) => {
                self.0 |= matches!(
                    literal.value,
                    ast::Literal::LocationFile
                        | ast::Literal::LocationLine
                        | ast::Literal::LocationFunction
                );
            }
            ast::Expr::Call(_)
            | ast::Expr::MethodCall(_)
            | ast::Expr::StaticMethodCall(_)
            | ast::Expr::TaggedTemplate(_) => self.0 = true,
            ast::Expr::Ident(_)
            | ast::Expr::StructLiteral(_)
            | ast::Expr::Binary(_)
            | ast::Expr::Unary(_)
            | ast::Expr::Assign(_)
            | ast::Expr::CompoundAssign(_)
            | ast::Expr::ComparisonChain(_)
            | ast::Expr::FieldAccess(_)
            | ast::Expr::Index(_)
            | ast::Expr::Block(_)
            | ast::Expr::If(_)
            | ast::Expr::Match(_)
            | ast::Expr::Matches(_)
            | ast::Expr::Closure(_)
            | ast::Expr::TemplateString(_)
            | ast::Expr::Cast(_)
            | ast::Expr::TupleLiteral(_)
            | ast::Expr::TupleComprehension(_)
            | ast::Expr::LabeledBlock(_)
            | ast::Expr::TryOp(_)
            | ast::Expr::Spread(..)
            | ast::Expr::Range(_)
            | ast::Expr::WithHandler(_)
            | ast::Expr::Error(_) => {}
        }
        walk_expr(self, expr);
    }
}

/// Whether `expr` may read the site's location, as [`ReachesLocation`] says.
pub(super) fn reaches_location(expr: &ast::Expr) -> bool {
    let mut reach = ReachesLocation::default();
    reach.visit_expr(expr);
    reach.0
}
