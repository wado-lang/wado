//! Type registration: the WIR type each Wado type lowers to.
//!
//! Every concrete Wado type is given its WIR type before any is defined, so a
//! field may name a type defined after it, its own included: the GC types are
//! emitted as one rec group, where any reference among them is valid.

use crate::defs::DefId;
use crate::module_source::ModuleSource;
use crate::nir::{NirEnum, NirStruct};
use crate::nir_package::NirPackage;
use crate::tir::{ResolvedType, TypeId};
use crate::type_table::TypeTable;
use crate::wir::{
    WirAbstractHeapType, WirArrayType, WirCaseOf, WirEnumCase, WirEnumType, WirField, WirFieldIdx,
    WirGenericOrigin, WirInstr, WirMeta, WirName, WirStructType, WirType, WirTypeDef, WirTypeId,
    WirVariantCase, WirVariantRepr, WirVariantType,
};

use crate::hashmap::{IndexMap, IndexSet};

use super::context::WirContext;
use crate::name::{
    BACKED_HANDLE_CLASS_FIELD, BACKED_HANDLE_STRUCT, BACKED_HANDLE_VALUE_FIELD, CELL_FIELD,
    RESOURCE_BACKING_FIELD, RESOURCE_HANDLE_FIELD, RESOURCE_OBJECT_STRUCT,
    VARIANT_DISCRIMINANT_FIELD, mangle_builtin_array_type, mangle_generic_name,
    variant_payload_field, wir_enum_type_key, wir_tuple_type_key, wir_type_key,
    wir_variant_case_key,
};

/// What a concrete Wado type's WIR type is built from.
enum Shape<'a> {
    Struct(&'a NirStruct),
    Tuple(Vec<TypeId>),
    /// Each case's name and payload at the instance's arguments.
    Variant {
        module_source: ModuleSource,
        cases: Vec<(String, TypeId)>,
    },
    Enum(&'a NirEnum),
    Array(TypeId),
}

/// Register the WIR type of every concrete Wado type, then the canonical
/// closure types their function values take.
pub fn register_types(ctx: &mut WirContext<'_>) {
    ctx.handle_box = Some(register_resource_object(ctx));
    ctx.backed_handle = Some(register_backed_handle(ctx));
    let package = ctx.package;
    let shapes: Vec<(WirTypeId, Shape<'_>)> = wado_types(package)
        .into_iter()
        .map(|(type_id, fq, shape)| (ctx.reserve_wado_type(type_id, fq), shape))
        .collect();
    let cells: Vec<(WirTypeId, TypeId)> = cell_payloads(&package.type_table.borrow(), |t| {
        ctx.wado_types.contains_key(&t)
    })
    .into_iter()
    .map(|(name, payload)| {
        let id = ctx.reserve_type(wir_type_key(&ModuleSource::prelude(), &name));
        ctx.cell_type_map.insert(name, id.clone());
        (id, payload)
    })
    .collect();

    let type_table = &*package.type_table.borrow();
    // Before the types that hold a function value, which name its closure.
    register_canonical_closure_types(ctx, type_table);
    for (id, shape) in shapes {
        define_wado_type(ctx, type_table, &id, shape);
    }
    for (id, payload) in cells {
        let field = WirField {
            name: CELL_FIELD.to_string(),
            ty: cell_field_type(ctx, type_table, payload),
            mutable: true,
        };
        let cell = struct_type(&id, vec![field], Some(ModuleSource::prelude()));
        ctx.define_type(&id, WirTypeDef::Struct(cell));
    }
}

/// Each concrete Wado type a value can have, with the WIR name it lowers to
/// and what its WIR type is built from. The structural types and the variant
/// instances, which only the type table lists, are in name order: a `TypeId`
/// depends on which modules a snapshot served.
fn wado_types(package: &NirPackage) -> Vec<(TypeId, String, Shape<'_>)> {
    let mut found: IndexMap<TypeId, (String, Shape<'_>)> = IndexMap::default();
    let mut unlisted: Vec<(TypeId, String, Shape<'_>)> = Vec::new();
    let mut variants: Vec<(TypeId, String, DefId, Vec<TypeId>)> = Vec::new();
    {
        let tt = &*package.type_table.borrow();
        for s in &package.structs {
            let Some((def, args)) = s.instance() else {
                continue;
            };
            let type_id = tt
                .find_struct_instance(def, &args)
                .expect("a concrete struct declaration's type is interned");
            let fq = wir_type_key(&s.module_source, &s.name);
            let previous = found.insert(type_id, (fq, Shape::Struct(s)));
            assert!(previous.is_none(), "one struct type has one declaration");
        }
        for e in &package.enums {
            let type_id = tt
                .find_enum_type(e.def)
                .expect("an enum declaration's type is interned");
            let fq = wir_enum_type_key(&e.module_source, &e.name);
            let previous = found.insert(type_id, (fq, Shape::Enum(e)));
            assert!(previous.is_none(), "one enum type has one declaration");
        }
        for type_id in tt.iter_type_ids().filter(|&t| tt.is_concrete(t)) {
            match tt.get(type_id) {
                ResolvedType::Tuple(elems) => {
                    let names: Vec<String> = elems
                        .iter()
                        .map(|&e| tt.mangle_type_arg_solved(e))
                        .collect();
                    let shape = Shape::Tuple(elems.clone());
                    unlisted.push((type_id, wir_tuple_type_key(&names), shape));
                }
                ResolvedType::BuiltinArray(elem) => {
                    let fq = mangle_builtin_array_type(&tt.mangle_type_arg_solved(*elem));
                    unlisted.push((type_id, fq, Shape::Array(*elem)));
                }
                ResolvedType::Variant { def, type_args }
                    if is_variant_instance(package, *def, type_args) =>
                {
                    let fq = variant_type_key(tt, *def, type_args);
                    variants.push((type_id, fq, *def, type_args.clone()));
                }
                _ => {}
            }
        }
    }
    for (type_id, fq, def, args) in variants {
        let cases = package
            .variant_cases(def, &args)
            .expect("filtered to declared variants");
        let module_source = package
            .find_variant(def)
            .expect("declared")
            .module_source
            .clone();
        let shape = Shape::Variant {
            module_source,
            cases,
        };
        unlisted.push((type_id, fq, shape));
    }
    unlisted.sort_by(|(_, a, _), (_, b, _)| a.cmp(b));
    found.extend(
        unlisted
            .into_iter()
            .map(|(type_id, fq, shape)| (type_id, (fq, shape))),
    );
    drop_unbuildable(&mut found, &package.type_table.borrow());
    found
        .into_iter()
        .map(|(type_id, (fq, shape))| (type_id, fq, shape))
        .collect()
}

/// Drop each tuple, array and variant with a part no WIR type lowers, until
/// none is left. No value of such a type is ever built: it reaches the table
/// only as a type argument a mangled name spells, like `ReflectEnum::Members`
/// at a blanket call that inlining did not remove, and no declaration lowers
/// its struct instances.
fn drop_unbuildable(found: &mut IndexMap<TypeId, (String, Shape<'_>)>, tt: &TypeTable) {
    loop {
        let unbuildable: Vec<TypeId> = found
            .iter()
            .filter(|(_, (_, shape))| {
                let parts: Vec<TypeId> = match shape {
                    Shape::Struct(_) | Shape::Enum(_) => Vec::new(),
                    Shape::Tuple(elems) => elems.clone(),
                    Shape::Array(elem) => vec![*elem],
                    Shape::Variant { cases, .. } => cases.iter().map(|&(_, p)| p).collect(),
                };
                !parts
                    .into_iter()
                    .all(|p| buildable(tt, p, |t| found.contains_key(&t)))
            })
            .map(|(&type_id, _)| type_id)
            .collect();
        if unbuildable.is_empty() {
            return;
        }
        for type_id in unbuildable {
            found.shift_remove(&type_id);
        }
    }
}

/// Whether a value of `ty` can be built, given which nominal and composite
/// types have a WIR type.
fn buildable(tt: &TypeTable, ty: TypeId, registered: impl Fn(TypeId) -> bool + Copy) -> bool {
    match tt.get(ty) {
        ResolvedType::Struct { .. }
        | ResolvedType::Tuple(_)
        | ResolvedType::BuiltinArray(_)
        | ResolvedType::Variant { .. }
        | ResolvedType::Enum { .. } => registered(ty),
        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => buildable(tt, *inner, registered),
        _ => true,
    }
}

/// Whether `def` applied to `type_args` is an instance of a variant the
/// package declares, rather than the declaration of a generic one.
fn is_variant_instance(package: &NirPackage, def: DefId, type_args: &[TypeId]) -> bool {
    package
        .find_variant(def)
        .is_some_and(|v| v.type_arity() == type_args.len())
}

/// Each concrete cell's WIR struct name, with the payload it holds. Cells of
/// one payload representation share the struct.
fn cell_payloads(
    type_table: &TypeTable,
    registered: impl Fn(TypeId) -> bool + Copy,
) -> IndexMap<String, TypeId> {
    let mut cells: IndexMap<String, TypeId> = IndexMap::default();
    for cell in type_table.iter_type_ids() {
        if let Some(payload) = type_table.cell_payload(cell)
            && type_table.is_concrete(cell)
            && buildable(type_table, payload, registered)
        {
            cells
                .entry(type_table.cell_struct_name(cell))
                .or_insert(payload);
        }
    }
    cells.sort_unstable_keys();
    cells
}

fn define_wado_type(
    ctx: &mut WirContext<'_>,
    type_table: &TypeTable,
    id: &WirTypeId,
    shape: Shape<'_>,
) {
    let def = match shape {
        Shape::Struct(s) => {
            let fields = s.fields.iter().map(|f| (f.name.clone(), f.type_id));
            let fields = slot_fields(ctx, type_table, id, fields);
            WirTypeDef::Struct(WirStructType {
                generic_origin: s.monomorph_info.as_ref().map(|info| WirGenericOrigin {
                    base_name: info.generic_name.clone(),
                    type_args: info
                        .impl_type_args
                        .iter()
                        .map(|&ta| type_table.mangle_type_name(ta))
                        .collect(),
                }),
                ..struct_type(id, fields, Some(s.module_source.clone()))
            })
        }
        Shape::Tuple(elems) => {
            let fields = elems.iter().enumerate().map(|(i, &e)| (i.to_string(), e));
            let fields = slot_fields(ctx, type_table, id, fields);
            WirTypeDef::Struct(struct_type(id, fields, None))
        }
        Shape::Variant {
            module_source,
            cases,
        } => {
            let mut cases: Vec<WirVariantCase> = cases
                .into_iter()
                .enumerate()
                .map(|(i, (name, payload))| WirVariantCase {
                    name,
                    index: u32::try_from(i).expect("too many variant cases"),
                    payload: if matches!(type_table.get(payload), ResolvedType::Unit) {
                        Vec::new()
                    } else {
                        let ty = ctx.type_id_to_wir_type(type_table, payload);
                        vec![ctx.boxed_slot_type(type_table, payload, ty)]
                    },
                    case_type: None,
                })
                .collect();
            register_case_structs(ctx, id, &mut cases);
            WirTypeDef::Variant(WirVariantType {
                name: WirName {
                    fq: id.fq().to_string(),
                },
                cases,
                repr: WirVariantRepr::default(),
                meta: WirMeta {
                    module_source: Some(module_source),
                    ..WirMeta::default()
                },
                generic_origin: None,
                newtype_origin: None,
            })
        }
        Shape::Enum(e) => WirTypeDef::Enum(WirEnumType {
            name: WirName {
                fq: id.fq().to_string(),
            },
            cases: e
                .cases
                .iter()
                .enumerate()
                .map(|(i, case)| WirEnumCase {
                    name: case.name.clone(),
                    discriminant: i32::try_from(i).expect("too many enum cases"),
                })
                .collect(),
            meta: WirMeta {
                module_source: Some(e.module_source.clone()),
                ..WirMeta::default()
            },
        }),
        Shape::Array(elem) => {
            let ty = ctx.type_id_to_wir_type(type_table, elem);
            WirTypeDef::Array(WirArrayType {
                name: WirName {
                    fq: id.fq().to_string(),
                },
                element_type: ctx.boxed_slot_type(type_table, elem, ty),
                mutable: true,
                meta: WirMeta::default(),
                generic_origin: None,
            })
        }
    };
    ctx.define_type(id, def);
}

/// The WIR fields of struct `id` holding `fields`, less the `()` ones, which
/// have no Wasm representation. Leaving one out records where each NIR field
/// is, since a NIR field index counts it.
fn slot_fields(
    ctx: &mut WirContext<'_>,
    type_table: &TypeTable,
    id: &WirTypeId,
    fields: impl Iterator<Item = (String, TypeId)>,
) -> Vec<WirField> {
    let mut places = Vec::new();
    let mut wir_fields = Vec::new();
    for (name, type_id) in fields {
        let ty = ctx.type_id_to_wir_type(type_table, type_id);
        if matches!(ty, WirType::Unit) {
            places.push(None);
            continue;
        }
        let at = u32::try_from(wir_fields.len()).expect("a struct's fields fit a u32");
        places.push(Some(WirFieldIdx::new(at)));
        wir_fields.push(WirField {
            name,
            ty: ctx.slot_type(type_table, type_id, ty),
            mutable: true,
        });
    }
    if wir_fields.len() != places.len() {
        ctx.nir_field_places.insert(id.index(), places);
    }
    wir_fields
}

fn struct_type(
    id: &WirTypeId,
    fields: Vec<WirField>,
    module: Option<ModuleSource>,
) -> WirStructType {
    WirStructType::new(
        id.fq().to_string(),
        fields,
        WirMeta {
            module_source: module,
            ..WirMeta::default()
        },
    )
}

/// The struct each payload case of variant `variant` is, which the emitter
/// places in the variant's subtype hierarchy. A unit case shares the variant's
/// own struct.
fn register_case_structs(
    ctx: &mut WirContext<'_>,
    variant: &WirTypeId,
    cases: &mut [WirVariantCase],
) {
    for case in cases.iter_mut().filter(|c| !c.payload.is_empty()) {
        let mut fields = vec![WirField {
            name: VARIANT_DISCRIMINANT_FIELD.to_string(),
            ty: WirType::I32,
            mutable: false,
        }];
        fields.extend(case.payload.iter().enumerate().map(|(j, ty)| WirField {
            name: variant_payload_field(j),
            ty: ty.clone(),
            mutable: false,
        }));
        let case_id = ctx.reserve_type(wir_variant_case_key(variant.fq(), &case.name));
        ctx.define_type(
            &case_id,
            WirTypeDef::Struct(WirStructType {
                case_of: Some(WirCaseOf {
                    variant: variant.clone(),
                    case: case.index,
                }),
                ..struct_type(&case_id, fields, None)
            }),
        );
        case.case_type = Some(case_id);
    }
}

/// The WIR type a cell's `value` holds a `payload` as: the payload itself,
/// never in a slot's own cell.
fn cell_field_type(ctx: &WirContext<'_>, type_table: &TypeTable, payload: TypeId) -> WirType {
    let ty = ctx.type_id_to_wir_type(type_table, payload);
    ctx.unboxed_slot_type(type_table, payload, ty)
}

/// A field of `$Resource`, the struct an affine resource is. Each is mutable,
/// since a store through a reference to the resource writes into the object.
#[derive(Clone, Copy)]
pub(crate) enum ResourceField {
    /// The host's handle, 0 where there is none.
    Handle,
    /// The guest value backing the resource, null for the host's object.
    Backing,
}

impl ResourceField {
    /// The fields in the order the struct lays them out.
    pub(super) const ALL: [Self; 2] = [Self::Handle, Self::Backing];

    pub(crate) fn index(self) -> WirFieldIdx {
        WirFieldIdx::new(self as u32)
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Handle => RESOURCE_HANDLE_FIELD,
            Self::Backing => RESOURCE_BACKING_FIELD,
        }
    }

    pub(super) fn ty(self) -> WirType {
        match self {
            Self::Handle => WirType::I32,
            Self::Backing => WirType::AbstractRef {
                heap_type: WirAbstractHeapType::Eq,
                nullable: true,
            },
        }
    }

    /// What the field holds in a box holding nothing.
    pub(super) fn empty(self) -> WirInstr {
        match self {
            Self::Handle => WirInstr::I32Const(0),
            Self::Backing => WirInstr::RefNull {
                heap_type: WirAbstractHeapType::Eq,
            },
        }
    }
}

/// The struct an affine resource is (WEP: Affine Types).
fn register_resource_object(ctx: &mut WirContext<'_>) -> WirTypeId {
    let module_source = ModuleSource::prelude();
    let fq = wir_type_key(&module_source, RESOURCE_OBJECT_STRUCT);
    ctx.register_type(
        fq.clone(),
        WirTypeDef::Struct(WirStructType::new(
            fq,
            ResourceField::ALL
                .into_iter()
                .map(|field| WirField {
                    name: field.name().to_string(),
                    ty: field.ty(),
                    mutable: true,
                })
                .collect(),
            WirMeta {
                module_source: Some(module_source),
                ..WirMeta::default()
            },
        )),
    )
}

/// A field of `$BackedHandle`, the struct behind an extern handle a guest value
/// backs.
#[derive(Clone, Copy)]
pub(super) enum BackedHandleField {
    Class,
    Value,
}

impl BackedHandleField {
    /// The fields in the order the struct lays them out.
    const ALL: [Self; 2] = [Self::Class, Self::Value];

    pub(super) fn index(self) -> WirFieldIdx {
        WirFieldIdx::new(self as u32)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Class => BACKED_HANDLE_CLASS_FIELD,
            Self::Value => BACKED_HANDLE_VALUE_FIELD,
        }
    }

    fn ty(self) -> WirType {
        match self {
            Self::Class => WirType::I32,
            Self::Value => WirType::AbstractRef {
                heap_type: WirAbstractHeapType::Eq,
                nullable: false,
            },
        }
    }
}

/// The struct behind an extern handle a guest value backs (WEP: Extern Handles).
fn register_backed_handle(ctx: &mut WirContext<'_>) -> WirTypeId {
    let module_source = ModuleSource::prelude();
    let fq = wir_type_key(&module_source, BACKED_HANDLE_STRUCT);
    ctx.register_type(
        fq.clone(),
        WirTypeDef::Struct(WirStructType::new(
            fq,
            BackedHandleField::ALL
                .into_iter()
                .map(|field| WirField {
                    name: field.name().to_string(),
                    ty: field.ty(),
                    mutable: false,
                })
                .collect(),
            WirMeta {
                module_source: Some(module_source),
                ..WirMeta::default()
            },
        )),
    )
}

/// Register a canonical closure type for every `Function` type in the type
/// table, the type a value of it lowers to. Each unique function signature
/// `fn(P1, P2, ...) -> R` gets:
/// - A canonical func type: `(ref struct, P1, P2, ...) -> R`
/// - A canonical closure struct: `{ env: ref struct, func: ref $func_type }`
fn register_canonical_closure_types(ctx: &mut WirContext<'_>, type_table: &TypeTable) {
    // In name order, as `wado_types` says.
    let mut functions: Vec<TypeId> = type_table
        .iter_type_ids()
        .filter(|&id| matches!(type_table.get(id), ResolvedType::Function { .. }))
        .collect();
    functions.sort_by_cached_key(|&id| type_table.mangle_type_arg_solved(id));
    let mut visited = IndexSet::default();
    for type_id in functions {
        register_fn_closure(ctx, type_table, &mut visited, type_id);
    }
}

/// Register the `CanonicalClosure_K` function type `type_id` lowers to, after
/// those of the function types its signature names: their closure types are
/// part of its key. A signature over a type parameter, or over a type no value
/// has, types no closure. The first function type of a key decides whether its
/// struct takes the inspectable `{ env, inspect, func }` schema, by whether a
/// `fn(..)^Inspect` for its `(arity, return_type)` survived DCE.
fn register_fn_closure(
    ctx: &mut WirContext<'_>,
    type_table: &TypeTable,
    visited: &mut IndexSet<TypeId>,
    type_id: TypeId,
) {
    let ResolvedType::Function {
        params,
        return_type,
        ..
    } = type_table.get(type_id)
    else {
        return;
    };
    if !visited.insert(type_id) {
        return;
    }
    let registered = |t| ctx.wado_types.contains_key(&t);
    if params
        .iter()
        .chain([return_type])
        .any(|&p| type_table.contains_type_param(p) || !buildable(type_table, p, registered))
    {
        return;
    }
    for &part in params.iter().chain([return_type]) {
        register_fn_closure(
            ctx,
            type_table,
            visited,
            type_table.representation_head(part),
        );
    }

    let (param_wirs, result_wirs) = ctx.canonical_signature(type_table, params, *return_type);
    let is_inspectable = ctx
        .inspectable_fn_dispatch
        .contains(&(params.len(), *return_type));
    let (_, closure) =
        ctx.get_or_create_canonical_closure_type(param_wirs, result_wirs, is_inspectable);
    ctx.fn_closure_types.insert(type_id, closure);
}

/// The WIR name of variant `def` at `type_args` (none for a plain variant):
/// module-qualified arguments keep two same-named ones apart.
fn variant_type_key(type_table: &TypeTable, def: DefId, type_args: &[TypeId]) -> String {
    let args: Vec<String> = type_args
        .iter()
        .map(|&t| type_table.mangle_type_arg_solved(t))
        .collect();
    let name = mangle_generic_name(type_table.decl_name(def), &args);
    wir_type_key(type_table.def_module(def), &name)
}
