//! CM ABI lift: load a Wado value from linear memory.
//!
//! [`synthesize_lift`] produces TIR that materialises a Wado value at a given
//! linear-memory address. Composite types (lists, options, results, tuples,
//! WASI variants/enums/records) materialise into mutable locals; primitives
//! stay as plain `*_load` builtins. Every lift frees the buffer it reads
//! from, a string's bytes and a list's elements alike, so callers don't need
//! to clean up after a lift beyond the area they passed in.

use crate::ast::{NamedType, Type};
use crate::cm_abi;
use crate::component_model::{CmVariantCase, EMPTY_TUPLE_AT_BOUNDARY};
use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::optimize::pass_dump;
use crate::tir::{TirBinaryOp, TirExpr, TirExprKind, TirLocal, TirStmt, TypeId};
use crate::type_table::TypeTable;

use crate::synthesis::common::{
    alloc_local, assign, binary, block, break_stmt, builtin_call, case_chain, cast, expr_stmt,
    generic_method_call, generic_static_call, i32_const, if_stmt, internal_call, let_mut_stmt,
    let_stmt, linear_free, local_ref, loop_stmt, option_none, option_some, struct_literal,
    synth_span,
};

use super::types::{
    LiftContext, OPTION_OR_RESULT_CASES, binary_add, cm_discriminant_byte_size, cm_flags_byte_size,
    cm_type_to_type_id, disc_load_op, handle_load_op, kebab_to_pascal,
};
use crate::compiler_item::{BORROW_HANDLE_FIELD, CompilerItem};
use crate::component_model::cm_layout_with_registry;
use crate::name::{FqTypeName, LocalMethodName, UNIT_TYPE_NAME, minted_name};
use crate::tir::CallArg;
use crate::tir::FunctionRef;
use crate::tir::StructDef;

/// The binder `impl<K: Hash, V> IndexAssign<K> for HashMap<K, V>` declares, which is
/// what the mangled `index_assign` carries — the concrete key is on the receiver.
const HASH_MAP_KEY_BINDER: &str = "K";

/// Synthesize a TIR expression that loads a CM value from linear memory.
///
/// For primitives, returns a single expression (no setup statements).
/// For composites (list, option, result), emits setup statements into `stmts`
/// and returns a local reference to the lifted value. The CM/WASI registry on
/// `ctx` is used to resolve named struct/variant/enum/flags types and to
/// compute their canonical-ABI layout.
///
/// `next_local` / `locals` track local variable allocation.
pub fn synthesize_lift(
    ty: &Type,
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    synthesize_lift_inner(ty, addr, next_local, stmts, locals, ctx)
}

/// [`synthesize_lift`] into `target`, the Wado type the value is handed to: a
/// list or map is built as that exact type, not one rebuilt from `ty` (a
/// shared stdlib element type such as `InputFile` would resolve to a second GC
/// `TypeId`).
pub(super) fn synthesize_lift_into(
    ty: &Type,
    addr: TirExpr,
    target: TypeId,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    let base = ctx.type_table.borrow().get_newtype_base(target);
    if let Some(base) = base {
        return synthesize_lift_into(ty, addr, base, next_local, stmts, locals, ctx);
    }
    let value_type = ctx.cm_interface_registry.value_type(ty);
    match (
        ctx.cm_interface_registry.type_decls().item_of(&value_type),
        value_type,
    ) {
        (Some(CompilerItem::List), Type::Generic(g)) => synthesize_lift_list(
            &g.args[0],
            addr,
            Some(target),
            next_local,
            stmts,
            locals,
            ctx,
        ),
        (Some(CompilerItem::HashMap), Type::Generic(g)) => synthesize_lift_map(
            &g.args[0],
            &g.args[1],
            addr,
            Some(target),
            next_local,
            stmts,
            locals,
            ctx,
        ),
        _ if ctx.type_table.borrow().is_extern_handle(target) => take_extern_slot(addr, target),
        _ => synthesize_lift(ty, addr, next_local, stmts, locals, ctx),
    }
}

/// The extern handle of type `handle` in the slot whose index is at `addr`.
/// Taking it frees the slot (WEP: Extern Handles).
fn take_extern_slot(addr: TirExpr, handle: TypeId) -> TirExpr {
    internal_call(
        CompilerItem::ExternSlotTake.attr_name(),
        vec![builtin_call(Intrinsic::I32Load, vec![addr], TypeTable::I32)],
        handle,
    )
}

/// The string whose `len` bytes sit at `ptr`, copied onto the GC heap as
/// `string_type_id`, and the bytes released: wherever a lifted string sits, it
/// is the guest's to free. `ptr` and `len` are read more than once.
pub(super) fn lift_string_and_free(
    ptr: TirExpr,
    len: TirExpr,
    string_type_id: TypeId,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
) -> TirExpr {
    let string_local = alloc_local(next_local, locals, string_type_id);
    stmts.push(let_stmt(
        "$lifted_string",
        string_local,
        string_type_id,
        internal_call(
            CompilerItem::MemoryToGcString.attr_name(),
            vec![ptr.clone(), len.clone()],
            string_type_id,
        ),
    ));
    // The lowering side allocates nothing for an empty string.
    stmts.push(if_stmt(
        binary(TirBinaryOp::Gt, len.clone(), i32_const(0), TypeTable::BOOL),
        block(vec![linear_free(ptr, len, i32_const(1))]),
        None,
    ));
    local_ref(string_local, "$lifted_string", string_type_id)
}

/// Ensure a lifted expression is evaluated before subsequent memory operations.
///
/// If the expression is already a local reference or unit value, it is returned as-is.
/// Otherwise, it is materialized into a local variable. This prevents use-after-free
/// when the outptr buffer is freed after lifting but the lifted expression still
/// contains a bare memory load (e.g., `i32.load(outptr)`).
///
/// For complex types (structs, arrays, variants), `synthesize_lift` already materializes
/// intermediate results into locals, so those expressions are already safe.
pub(super) fn materialize_if_needed(
    expr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
) -> TirExpr {
    if matches!(
        expr.kind,
        TirExprKind::Local { .. } | TirExprKind::Unit | TirExprKind::TupleLiteral { .. }
    ) {
        // Local and Unit are already evaluated. Tuple-literal elements
        // (heap or multi-value form) are individually materialised in
        // synthesize_lift_tuple, so the whole expression is safe to evaluate
        // after freeing.
        return expr;
    }
    // For non-local expressions, check if they reference memory by looking at
    // the expression tree. Builtins like i32_load, i32_load8_u, etc. read from
    // linear memory and must be materialized before any free.
    // Use the expression's own type_id for the local, which is correct for
    // primitive types and handles (i32, i64, f32, f64, u8, u16, bool, char).
    let type_id = expr.type_id;
    let local = alloc_local(next_local, locals, type_id);
    let name = minted_name("lifted_result", local);
    stmts.push(let_stmt(&name, local, type_id, expr));
    local_ref(local, &name, type_id)
}

fn synthesize_lift_inner(
    ty: &Type,
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    // Unwrap newtype aliases (e.g. `type Ipv4Address = [u8, u8, u8, u8]`)
    // before dispatching, so the CM-lift logic sees the underlying shape
    // rather than treating an unknown name as an i32 handle. Other type
    // shapes pass through `resolve_type` unchanged.
    let resolved = ctx.cm_interface_registry.value_type(ty);
    let ty = &resolved;
    let item = ctx.cm_interface_registry.type_decls().item_of(ty);
    match ty {
        Type::Named(named) => {
            let named_name = named.name.as_str();
            if item == Some(CompilerItem::String) {
                let [ptr_local, len_local] =
                    load_ptr_len(&addr, ["$str_ptr", "$str_len"], next_local, stmts, locals);
                let string_type_id = ctx
                    .type_table
                    .borrow_mut()
                    .make_compiler_struct(CompilerItem::String);
                return lift_string_and_free(
                    local_ref(ptr_local, "$str_ptr", TypeTable::I32),
                    local_ref(len_local, "$str_len", TypeTable::I32),
                    string_type_id,
                    next_local,
                    stmts,
                    locals,
                );
            }
            match named_name {
                "i32" | "u32" => builtin_call(Intrinsic::I32Load, vec![addr], TypeTable::I32),
                "i64" | "u64" => builtin_call(Intrinsic::I64Load, vec![addr], TypeTable::I64),
                "f32" => builtin_call(Intrinsic::F32Load, vec![addr], TypeTable::F32),
                "f64" => builtin_call(Intrinsic::F64Load, vec![addr], TypeTable::F64),
                // Signed 8/16-bit CM values (`s8`/`s16`) must sign-extend on
                // load; using the unsigned load would turn a foreign `-1`
                // into `255`. Keep the result type matching the signedness.
                "i8" => builtin_call(Intrinsic::I32Load8S, vec![addr], TypeTable::I8),
                "u8" => builtin_call(Intrinsic::I32Load8U, vec![addr], TypeTable::U8),
                "i16" => builtin_call(Intrinsic::I32Load16S, vec![addr], TypeTable::I16),
                "u16" => builtin_call(Intrinsic::I32Load16U, vec![addr], TypeTable::U16),
                "bool" => {
                    let raw = builtin_call(Intrinsic::I32Load8U, vec![addr], TypeTable::U8);
                    binary(TirBinaryOp::NotEq, raw, i32_const(0), TypeTable::BOOL)
                }
                "char" => builtin_call(Intrinsic::I32Load, vec![addr], TypeTable::CHAR),
                // Unit occupies no memory, so there is nothing to load.
                UNIT_TYPE_NAME => TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, synth_span()),
                _ => {
                    // A non-CM reference falls through to the i32-handle default.
                    if let Some(source) = ctx.cm_interface_registry.source_interface(named) {
                        let source = source.as_str();
                        if let Some(lifted) = try_lift_wasi_variant_or_enum(
                            named,
                            source,
                            addr.clone(),
                            next_local,
                            stmts,
                            locals,
                            ctx,
                        ) {
                            return lifted;
                        }
                        if let Some(lifted) = try_lift_wasi_struct(
                            named,
                            source,
                            addr.clone(),
                            next_local,
                            stmts,
                            locals,
                            ctx,
                        ) {
                            return lifted;
                        }
                        if let Some(members) = ctx
                            .cm_interface_registry
                            .get_flags_members_by_source(source, &named.name)
                        {
                            let load_name = match cm_flags_byte_size(members.len()) {
                                0 => return i32_const(0),
                                size @ (1 | 2 | 4) => disc_load_op(size),
                                size => panic!(
                                    "flags `{}` with {} members ({size} bytes) exceeds the single-i32 lift",
                                    named.name,
                                    members.len()
                                ),
                            };
                            return builtin_call(load_name, vec![addr], TypeTable::I32);
                        }
                        if let Some(variants) = ctx
                            .cm_interface_registry
                            .get_enum_variants_by_source(source, &named.name)
                        {
                            let load_name = disc_load_op(cm_discriminant_byte_size(variants.len()));
                            return builtin_call(load_name, vec![addr], TypeTable::I32);
                        }
                        if ctx
                            .cm_interface_registry
                            .get_resource_cm_name_by_source(source, &named.name)
                            .is_some()
                        {
                            return lift_handle(ty, addr, ctx);
                        }
                    }
                    if ctx.cm_interface_registry.extern_handle(ty).is_some() {
                        return lift_handle(ty, addr, ctx);
                    }
                    // The test world drops a library's exports before their
                    // types register, yet still synthesizes the bindings their
                    // bodies reach; those bindings are never called.
                    builtin_call(Intrinsic::I32Load, vec![addr], TypeTable::I32)
                }
            }
        }
        Type::Generic(g) => match item {
            Some(CompilerItem::List) => {
                synthesize_lift_list(&g.args[0], addr, None, next_local, stmts, locals, ctx)
            }
            Some(CompilerItem::Option) => {
                synthesize_lift_option_inner(&g.args[0], addr, next_local, stmts, locals, ctx)
            }
            Some(CompilerItem::Result) => synthesize_lift_result_inner(
                &g.args[0], &g.args[1], addr, next_local, stmts, locals, ctx,
            ),
            Some(CompilerItem::HashMap) => synthesize_lift_map(
                &g.args[0], &g.args[1], addr, None, next_local, stmts, locals, ctx,
            ),
            Some(CompilerItem::Stream | CompilerItem::Future) => lift_handle(ty, addr, ctx),
            Some(CompilerItem::Borrow) => {
                let borrow_type = ctx.cm_type_id(ty, &mut ctx.type_table.borrow_mut());
                let handle = builtin_call(Intrinsic::I32Load, vec![addr], TypeTable::I32);
                borrow_of_handle(borrow_type, handle)
            }
            _ => panic!("unsupported generic type for CM lift: {}", g.name),
        },
        Type::Tuple(elems) if elems.is_empty() => unreachable!("{EMPTY_TUPLE_AT_BOUNDARY}"),
        Type::Tuple(elems) => synthesize_lift_tuple(elems, addr, next_local, stmts, locals, ctx),
        Type::Reference(_) | Type::MutReference(_) => lift_handle(ty, addr, ctx),
        other => panic!("unsupported type for CM lift: {other:?}"),
    }
}

/// The `Borrow<R>` holding `handle`.
pub(super) fn borrow_of_handle(borrow_type: TypeId, handle: TirExpr) -> TirExpr {
    let name = CompilerItem::Borrow.attr_name();
    struct_literal(borrow_type, name, vec![(BORROW_HANDLE_FIELD, handle)])
}

/// The resource `ty` names, lifted from the handle at `addr`. The cast is what
/// makes the handle the resource's object (WEP: Affine Types).
fn lift_handle(ty: &Type, addr: TirExpr, ctx: &LiftContext<'_>) -> TirExpr {
    let resource = cm_type_to_type_id(
        ty,
        &mut ctx.type_table.borrow_mut(),
        ctx.cm_interface_registry,
    );
    if ctx.cm_interface_registry.extern_handle(ty).is_some() {
        return take_extern_slot(addr, resource);
    }
    let (load, loaded) = handle_load_op(ty, ctx.cm_interface_registry);
    cast(
        &ctx.type_table.borrow(),
        builtin_call(load, vec![addr], loaded),
        resource,
    )
}

/// Try to lift a WASI variant or enum type from linear memory into a GC
/// struct. Returns `None` if `(source, named.name)` is not a variant or
/// enum in the registry.
pub(super) fn try_lift_wasi_variant_or_enum(
    named: &NamedType,
    source: &str,
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> Option<TirExpr> {
    // Resolve via the source's `ModuleSource` provenance, not the cm-package
    // prefix scan, so component-imported and `--lib` types resolve.
    if let Some(cases) = ctx
        .cm_interface_registry
        .get_variant_cases_by_source(source, &named.name)
    {
        let cases = cases.to_vec();
        let variant_type = {
            let def = ctx.cm_decl(named);
            ctx.type_table.borrow_mut().make_variant(def)
        };
        return Some(synthesize_lift_wasi_variant(
            variant_type,
            &cases,
            addr,
            next_local,
            stmts,
            locals,
            ctx,
        ));
    }
    if let Some(case_names) = ctx
        .cm_interface_registry
        .get_enum_variants_by_source(source, &named.name)
    {
        let case_names = case_names.to_vec();
        let enum_type = {
            let def = ctx.cm_decl(named);
            ctx.type_table.borrow_mut().make_enum(def)
        };
        return Some(synthesize_lift_wasi_enum(
            enum_type,
            &case_names,
            addr,
            next_local,
            stmts,
            locals,
        ));
    }
    None
}

/// Try to lift a WASI struct (record) type from linear memory into a GC
/// struct. Returns `None` if `(source, named.name)` is not a registered
/// struct.
fn try_lift_wasi_struct(
    named: &NamedType,
    source: &str,
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> Option<TirExpr> {
    let fields = ctx
        .cm_interface_registry
        .get_struct_fields_by_source(source, &named.name)?;
    let fields = fields.to_vec();

    // Resolve field types through newtypes and compute the record layout
    let resolved_fields: Vec<(String, Type)> = fields
        .iter()
        .map(|(fname, fty)| (fname.clone(), ctx.cm_interface_registry.value_type(fty)))
        .collect();
    let offsets = cm_abi::layout_fields_with_registry(
        resolved_fields.iter().map(|(_, ty)| ty),
        ctx.cm_interface_registry,
    )
    .offsets;

    // Create the struct type in the type table using the exact source
    // interface — no scan across packages. Covers both `wasi:*` and
    // `core:kiln/*` so that nested struct lifts (e.g. `InputFile` inside
    // `List<InputFile>`) hit the same `StructName` that
    // `wir_build::types::register_struct` registered.
    let struct_type_id = {
        let def = ctx.cm_decl(named);
        ctx.type_table
            .borrow_mut()
            .make_struct(StructDef::Decl(def))
    };

    // Lift each field — Wado field names come directly from this interface's
    // registration, which must exist since we just proved the struct does.
    let wado_fields: Vec<String> = ctx
        .cm_interface_registry
        .get_struct_fields_with_wado_names_by_source(source, &named.name)
        .expect("struct fields_with_wado_names present when fields are")
        .iter()
        .map(|(wn, _, _)| wn.clone())
        .collect();
    let mut tir_fields = Vec::with_capacity(resolved_fields.len());
    for (i, (_, field_ty)) in resolved_fields.iter().enumerate() {
        let field_addr = if offsets[i] == 0 {
            addr.clone()
        } else {
            binary_add(addr.clone(), i32_const(offsets[i] as i32))
        };
        let lifted_field =
            synthesize_lift_inner(field_ty, field_addr, next_local, stmts, locals, ctx);
        let lifted_field = materialize_if_needed(lifted_field, next_local, stmts, locals);
        tir_fields.push((wado_fields[i].as_str(), lifted_field));
    }

    let struct_expr = struct_literal(struct_type_id, named.name.as_str(), tir_fields);

    // Materialize the struct into a local
    let result_local = alloc_local(next_local, locals, struct_type_id);
    stmts.push(let_stmt(
        "$struct_result",
        result_local,
        struct_type_id,
        struct_expr,
    ));

    Some(local_ref(result_local, "$struct_result", struct_type_id))
}

/// Lift a WASI variant type (e.g., `Method`) from linear memory.
///
/// CM variant layout:
/// - discriminant: 1 byte (u8) at offset 0 (for variants with ≤ 256 cases)
/// - payload: at `align_to(1, max_payload_align)` (only for payload cases)
///
/// Generates an if/else chain: disc==0 → Case0, disc==1 → Case1, ...
/// Payload cases lift the payload from the appropriate memory offset.
fn synthesize_lift_wasi_variant(
    variant_type: TypeId,
    cases: &[CmVariantCase],
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    let load = disc_load_op(cm_discriminant_byte_size(cases.len()));
    let disc = builtin_call(load, vec![addr.clone()], TypeTable::I32);
    lift_variant_from_disc(
        variant_type,
        cases,
        disc,
        Some(addr),
        next_local,
        stmts,
        locals,
        ctx,
    )
}

/// Build a CM variant's GC value from its discriminant. `payload_base` is the
/// address the payloads sit after, absent only where no case carries one.
pub(super) fn lift_variant_from_disc(
    variant_type: TypeId,
    cases: &[CmVariantCase],
    disc: TirExpr,
    payload_base: Option<TirExpr>,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    assert!(
        payload_base.is_some() || cases.iter().all(|case| case.payload.is_none()),
        "a variant carrying a payload needs the address to read it from"
    );
    let disc_local = alloc_local(next_local, locals, TypeTable::I32);
    stmts.push(let_stmt("$vdisc", disc_local, TypeTable::I32, disc));

    let result_local = alloc_local(next_local, locals, variant_type);

    let payload_offset = cm_abi::variant_payload_offset_with_registry(
        cases.len(),
        cases.iter().filter_map(|case| case.payload.as_ref()),
        ctx.cm_interface_registry,
    );

    let mut arms = Vec::with_capacity(cases.len());
    for (i, case) in cases.iter().enumerate() {
        let case_name = case.wado_name.clone();
        let payload_type = case.payload.as_ref();

        // Lift payload if present
        let mut case_stmts: Vec<TirStmt> = Vec::new();
        let payload_box = if let Some(payload_ty) = payload_type {
            let base = payload_base
                .clone()
                .expect("the assertion above admits no payload without a base");
            let payload_addr = binary_add(base, i32_const(payload_offset as i32));
            let lifted = synthesize_lift_inner(
                payload_ty,
                payload_addr,
                next_local,
                &mut case_stmts,
                locals,
                ctx,
            );
            Some(Box::new(lifted))
        } else {
            None
        };

        let construct = TirExpr::new(
            TirExprKind::VariantConstruct {
                variant_type,
                case_index: i as u32,
                case_name,
                payload: payload_box,
            },
            variant_type,
            synth_span(),
        );
        case_stmts.push(expr_stmt(construct));
        arms.push((i as i32, block(case_stmts)));
    }

    let value = case_chain(
        || local_ref(disc_local, "$vdisc", TypeTable::I32),
        arms,
        variant_type,
    );
    stmts.push(let_stmt("$vresult", result_local, variant_type, value));
    local_ref(result_local, "$vresult", variant_type)
}

/// Lift a WASI enum type from an i32 discriminant.
/// Same pattern as variant but uses `EnumConstruct`.
fn synthesize_lift_wasi_enum(
    enum_type: TypeId,
    case_names: &[String],
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
) -> TirExpr {
    let disc_local = alloc_local(next_local, locals, TypeTable::I32);
    let load_name = disc_load_op(cm_discriminant_byte_size(case_names.len()));
    stmts.push(let_stmt(
        "$edisc",
        disc_local,
        TypeTable::I32,
        builtin_call(load_name, vec![addr], TypeTable::I32),
    ));

    let result_local = alloc_local(next_local, locals, enum_type);
    let arms = case_names
        .iter()
        .enumerate()
        .map(|(i, cm_case_name)| {
            let construct = TirExpr::new(
                TirExprKind::EnumConstruct {
                    enum_type,
                    case_index: i as u32,
                    case_name: kebab_to_pascal(cm_case_name),
                },
                enum_type,
                synth_span(),
            );
            (i as i32, block(vec![expr_stmt(construct)]))
        })
        .collect();
    let value = case_chain(
        || local_ref(disc_local, "$edisc", TypeTable::I32),
        arms,
        enum_type,
    );
    stmts.push(let_stmt("$eresult", result_local, enum_type, value));
    local_ref(result_local, "$eresult", enum_type)
}

/// Read the pointer and the length stored at `addr` into fresh `i32` locals
/// called `names`, answering their indices.
fn load_ptr_len(
    addr: &TirExpr,
    names: [&str; 2],
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
) -> [u32; 2] {
    let words = [addr.clone(), binary_add(addr.clone(), i32_const(4))];
    let [ptr, len] = words.map(|at| builtin_call(Intrinsic::I32Load, vec![at], TypeTable::I32));
    [(names[0], ptr), (names[1], len)].map(|(name, word)| {
        let local = alloc_local(next_local, locals, TypeTable::I32);
        stmts.push(let_stmt(name, local, TypeTable::I32, word));
        local
    })
}

/// The `(ptr, count)` pair a CM `list` — and the `map` that despecializes to
/// one — stores at its address, with the stride its elements sit at.
struct CmBuffer {
    base: u32,
    count: u32,
    elem_size: u32,
    elem_align: u32,
}

impl CmBuffer {
    /// Read the pair at `addr` into fresh locals.
    fn read(
        addr: &TirExpr,
        elem_size: u32,
        elem_align: u32,
        next_local: &mut u32,
        stmts: &mut Vec<TirStmt>,
        locals: &mut Vec<TirLocal>,
    ) -> Self {
        let [base, count] = load_ptr_len(addr, ["$base", "$count"], next_local, stmts, locals);
        Self {
            base,
            count,
            elem_size,
            elem_align,
        }
    }

    fn base_ref(&self) -> TirExpr {
        local_ref(self.base, "$base", TypeTable::I32)
    }

    fn count_ref(&self) -> TirExpr {
        local_ref(self.count, "$count", TypeTable::I32)
    }

    /// `if $i >= $count { break }`, the walk's bound.
    fn break_when_done(&self, i_local: u32) -> TirStmt {
        if_stmt(
            binary(
                TirBinaryOp::GtEq,
                local_ref(i_local, "$i", TypeTable::I32),
                self.count_ref(),
                TypeTable::BOOL,
            ),
            block(vec![break_stmt()]),
            None,
        )
    }

    /// Bind `$base + $i * elem_size` and return its local.
    fn element_addr(
        &self,
        i_local: u32,
        next_local: &mut u32,
        stmts: &mut Vec<TirStmt>,
        locals: &mut Vec<TirLocal>,
    ) -> u32 {
        let addr = alloc_local(next_local, locals, TypeTable::I32);
        stmts.push(let_stmt(
            "$elem_addr",
            addr,
            TypeTable::I32,
            binary_add(
                self.base_ref(),
                binary(
                    TirBinaryOp::Mul,
                    local_ref(i_local, "$i", TypeTable::I32),
                    i32_const(self.elem_size as i32),
                    TypeTable::I32,
                ),
            ),
        ));
        addr
    }

    /// `$i += 1`.
    fn advance(i_local: u32) -> TirStmt {
        expr_stmt(assign(
            local_ref(i_local, "$i", TypeTable::I32),
            binary_add(local_ref(i_local, "$i", TypeTable::I32), i32_const(1)),
        ))
    }

    /// Release the element buffer once the walk has read it.
    fn free(&self, stmts: &mut Vec<TirStmt>) {
        stmts.push(if_stmt(
            binary(
                TirBinaryOp::Gt,
                self.count_ref(),
                i32_const(0),
                TypeTable::BOOL,
            ),
            block(vec![linear_free(
                self.base_ref(),
                binary(
                    TirBinaryOp::Mul,
                    self.count_ref(),
                    i32_const(self.elem_size as i32),
                    TypeTable::I32,
                ),
                i32_const(self.elem_align as i32),
            )]),
            None,
        ));
    }
}

/// The name of `ty` where it is a number type: a `list` of one lies in linear
/// memory as the elements themselves, so one copy lifts it. `bool` is not one,
/// since any nonzero byte is `true`.
fn number_name(ty: &Type) -> Option<&str> {
    let Type::Named(named) = ty else {
        return None;
    };
    let name = named.name.as_str();
    matches!(
        name,
        "i8" | "u8" | "i16" | "u16" | "i32" | "u32" | "i64" | "u64" | "f32" | "f64"
    )
    .then_some(name)
}

/// Lift a `list<T>` from linear memory at `addr`.
///
/// Layout: `[base_ptr: i32, count: i32]` at addr.
/// Elements at `base_ptr + i * cm_size(T)`. The element stride and the
/// alignment passed to `realloc` are computed via the registry so that
/// named WASI types (records / variants / enums / flags) walk the buffer
/// at their true canonical-ABI size and align rather than the i32-handle
/// fallback baked into `cm_abi::cm_size` / `cm_abi::cm_align`.
fn synthesize_lift_list(
    elem_ty: &Type,
    addr: TirExpr,
    override_list_ty: Option<TypeId>,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    let (elem_size, elem_align) = cm_layout_with_registry(elem_ty, ctx.cm_interface_registry);

    // Resolve TypeIds for `List<ElemType>` and its element, needed to
    // instantiate `List::with_capacity` / `.push()`. When the caller knows the
    // exact target list type (an export param's `List<T>` from the user
    // signature), use it directly so the lifted list shares the GC type the
    // user function expects — `cm_type_id` can otherwise resolve the element to
    // a second `TypeId` for shared stdlib records, producing a mismatched
    // `List<T>`. Otherwise (nested lists) fall back to rebuilding from the
    // element type.
    let (elem_type_id, array_type_id, list_head, with_capacity, push, loaded) = {
        let mut tt = ctx.type_table.borrow_mut();
        let (list_tid, elem_tid) = if let Some(pair) =
            override_list_ty.and_then(|lt| tt.as_list(lt).map(|elem| (lt, elem)))
        {
            pair
        } else {
            let elem = ctx.cm_type_id(elem_ty, &mut tt);
            let lt = tt.make_list(elem);
            (lt, elem)
        };
        let list_head = tt.compiler_struct_fq_name(CompilerItem::List);
        let items = tt.compiler_items();
        (
            elem_tid,
            list_tid,
            list_head,
            items.require_template(CompilerItem::ListWithCapacity),
            items.require_template(CompilerItem::ListPush),
            items.require_template(CompilerItem::ListLoaded),
        )
    };

    let buffer = CmBuffer::read(&addr, elem_size, elem_align, next_local, stmts, locals);

    let result_local = alloc_local(next_local, locals, array_type_id);
    if let Some(number) = number_name(elem_ty)
        && pass_dump::decides("synthesis/cm_lift_bulk")
    {
        let copied = if number == "u8" {
            internal_call(
                CompilerItem::MemoryToByteList.attr_name(),
                vec![buffer.base_ref(), buffer.count_ref()],
                array_type_id,
            )
        } else {
            generic_static_call(
                &list_head,
                "internal_loaded",
                ModuleSource::list(),
                loaded,
                vec![elem_type_id],
                vec![buffer.base_ref(), buffer.count_ref()],
                array_type_id,
            )
        };
        stmts.push(let_stmt("$result", result_local, array_type_id, copied));
        buffer.free(stmts);
        return local_ref(result_local, "$result", array_type_id);
    }
    stmts.push(let_mut_stmt(
        "$result",
        result_local,
        array_type_id,
        generic_static_call(
            &list_head,
            "with_capacity",
            ModuleSource::list(),
            with_capacity,
            vec![elem_type_id],
            vec![buffer.count_ref()],
            array_type_id,
        ),
    ));

    let i_local = alloc_local(next_local, locals, TypeTable::I32);
    stmts.push(let_mut_stmt("$i", i_local, TypeTable::I32, i32_const(0)));

    // Build loop body
    let mut loop_stmts: Vec<TirStmt> = Vec::new();

    loop_stmts.push(buffer.break_when_done(i_local));
    let elem_addr_local = buffer.element_addr(i_local, next_local, &mut loop_stmts, locals);

    // Lift element (recursive: inner lists, options, etc. will also get proper types)
    let mut elem_lift_stmts: Vec<TirStmt> = Vec::new();
    let lifted_elem = synthesize_lift_inner(
        elem_ty,
        local_ref(elem_addr_local, "$elem_addr", TypeTable::I32),
        next_local,
        &mut elem_lift_stmts,
        locals,
        ctx,
    );
    loop_stmts.extend(elem_lift_stmts);

    // $result.push(lifted_elem)
    loop_stmts.push(expr_stmt(generic_method_call(
        local_ref(result_local, "$result", array_type_id),
        &list_head,
        "push",
        ModuleSource::list(),
        push,
        vec![lifted_elem],
        TypeTable::UNIT,
    )));

    loop_stmts.push(CmBuffer::advance(i_local));
    stmts.push(loop_stmt(block(loop_stmts)));
    buffer.free(stmts);

    local_ref(result_local, "$result", array_type_id)
}

/// Lift a `map<K, V>` at `addr` into `override_map_ty`, or a fresh `HashMap`.
/// `map[k] = v` keeps the last pair for a repeated key, as the CM requires.
fn synthesize_lift_map(
    key_ty: &Type,
    value_ty: &Type,
    addr: TirExpr,
    override_map_ty: Option<TypeId>,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    let pair = [key_ty.clone(), value_ty.clone()];
    let layout = cm_abi::layout_tuple_with_registry(&pair, ctx.cm_interface_registry);
    let pair_size = layout.size;
    let pair_align = layout.align;

    let (map_type_id, key_tid, value_tid, map_head, map_source, index_assign, templates) = {
        let mut tt = ctx.type_table.borrow_mut();
        let (map_type_id, key_tid, value_tid) = if let Some(tid) = override_map_ty
            && let Some((key_tid, value_tid)) = tt.as_hash_map(tid)
        {
            (tid, key_tid, value_tid)
        } else {
            let key_tid = ctx.cm_type_id(key_ty, &mut tt);
            let value_tid = ctx.cm_type_id(value_ty, &mut tt);
            (tt.make_hash_map(key_tid, value_tid), key_tid, value_tid)
        };
        let map_head = tt.compiler_struct_fq_name(CompilerItem::HashMap);
        let items = tt.compiler_items();
        let map_source = items.require_struct(CompilerItem::HashMap).0.clone();
        let index_assign = items
            .trait_fq(CompilerItem::IndexAssign)
            .with_args(vec![FqTypeName::binder(HASH_MAP_KEY_BINDER)]);
        let method = items
            .method_name(CompilerItem::HashMapIndexAssign)
            .to_string();
        let templates = (
            items.require_template(CompilerItem::HashMapNew),
            items.require_template(CompilerItem::HashMapIndexAssign),
        );
        (
            map_type_id,
            key_tid,
            value_tid,
            map_head,
            map_source,
            (index_assign, method),
            templates,
        )
    };
    let (new_template, index_assign_template) = templates;

    let buffer = CmBuffer::read(&addr, pair_size, pair_align, next_local, stmts, locals);

    let result_local = alloc_local(next_local, locals, map_type_id);
    stmts.push(let_mut_stmt(
        "$map",
        result_local,
        map_type_id,
        generic_static_call(
            &map_head,
            "new",
            map_source.clone(),
            new_template,
            vec![key_tid, value_tid],
            vec![],
            map_type_id,
        ),
    ));

    let i_local = alloc_local(next_local, locals, TypeTable::I32);
    stmts.push(let_mut_stmt("$i", i_local, TypeTable::I32, i32_const(0)));

    let mut loop_stmts: Vec<TirStmt> = vec![buffer.break_when_done(i_local)];
    let pair_addr_local = buffer.element_addr(i_local, next_local, &mut loop_stmts, locals);

    let mut lifted = Vec::new();
    for (slot, slot_ty) in pair.iter().enumerate() {
        let slot_addr = binary_add(
            local_ref(pair_addr_local, "$elem_addr", TypeTable::I32),
            i32_const(layout.offsets[slot] as i32),
        );
        let mut slot_stmts: Vec<TirStmt> = Vec::new();
        let value =
            synthesize_lift_inner(slot_ty, slot_addr, next_local, &mut slot_stmts, locals, ctx);
        loop_stmts.extend(slot_stmts);
        let value = materialize_if_needed(value, next_local, &mut loop_stmts, locals);
        lifted.push(value);
    }
    let [key, value] = <[TirExpr; 2]>::try_from(lifted)
        .unwrap_or_else(|_| panic!("a map pair lifts exactly a key and a value"));

    let (index_assign_trait, index_assign_method) = index_assign;
    let info = LocalMethodName::new(map_head, Some(index_assign_trait), index_assign_method);
    let mangled = info.to_mangled_name();
    loop_stmts.push(expr_stmt(TirExpr::new(
        TirExprKind::method_call(
            local_ref(result_local, "$map", map_type_id),
            FunctionRef {
                module_source: map_source,
                name: mangled,
                template: Some(index_assign_template),
                monomorph_info: None,
                method_info: Some(info),
            },
            vec![],
            vec![CallArg::new(key, false), CallArg::new(value, false)],
        ),
        TypeTable::UNIT,
        synth_span(),
    )));

    loop_stmts.push(CmBuffer::advance(i_local));

    stmts.push(loop_stmt(block(loop_stmts)));
    buffer.free(stmts);

    local_ref(result_local, "$map", map_type_id)
}

/// Lift an `option<T>` from linear memory at `addr`.
///
/// Layout: discriminant byte at offset 0, payload at `align_to(1, align(T))`.
fn synthesize_lift_option_inner(
    inner_ty: &Type,
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    let layout = cm_abi::layout_option_with_registry(inner_ty, ctx.cm_interface_registry);
    let payload_offset = layout.payload_offset();

    // Resolve the concrete Option<T> TypeId so the local and null/some exprs
    // use the correct GC reference type.
    let option_type_id = {
        let mut tt = ctx.type_table.borrow_mut();
        let inner_type_id = cm_type_to_type_id(inner_ty, &mut tt, ctx.cm_interface_registry);
        tt.make_option(inner_type_id)
    };

    let disc_local = alloc_local(next_local, locals, TypeTable::I32);
    stmts.push(let_stmt(
        "$disc",
        disc_local,
        TypeTable::I32,
        builtin_call(
            disc_load_op(cm_discriminant_byte_size(OPTION_OR_RESULT_CASES)),
            vec![addr.clone()],
            TypeTable::I32,
        ),
    ));

    let result_local = alloc_local(next_local, locals, option_type_id);
    let none_init = {
        let tt = ctx.type_table.borrow();
        option_none(option_type_id, tt.compiler_items())
    };
    stmts.push(let_mut_stmt(
        "$option_result",
        result_local,
        option_type_id,
        none_init,
    ));

    // if $disc != 0 { $option_result = Some(lift(inner, addr + offset)); }
    let mut then_stmts: Vec<TirStmt> = Vec::new();
    let payload_addr = binary_add(addr, i32_const(payload_offset as i32));
    let lifted = synthesize_lift_inner(
        inner_ty,
        payload_addr,
        next_local,
        &mut then_stmts,
        locals,
        ctx,
    );
    let some_expr = {
        let tt = ctx.type_table.borrow();
        option_some(lifted, option_type_id, tt.compiler_items())
    };
    then_stmts.push(expr_stmt(assign(
        local_ref(result_local, "$option_result", option_type_id),
        some_expr,
    )));

    stmts.push(if_stmt(
        binary(
            TirBinaryOp::NotEq,
            local_ref(disc_local, "$disc", TypeTable::I32),
            i32_const(0),
            TypeTable::BOOL,
        ),
        block(then_stmts),
        None,
    ));

    local_ref(result_local, "$option_result", option_type_id)
}

/// Lift a `result<T, E>` from linear memory at `addr`.
///
/// Layout: discriminant i32 at offset 0, payload at aligned offset.
fn synthesize_lift_result_inner(
    ok_ty: &Type,
    err_ty: &Type,
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    let layout = cm_abi::layout_result_with_registry(ok_ty, err_ty, ctx.cm_interface_registry);
    let payload_offset = layout.payload_offset();

    let disc_local = alloc_local(next_local, locals, TypeTable::I32);
    stmts.push(let_stmt(
        "$disc",
        disc_local,
        TypeTable::I32,
        builtin_call(
            disc_load_op(cm_discriminant_byte_size(OPTION_OR_RESULT_CASES)),
            vec![addr.clone()],
            TypeTable::I32,
        ),
    ));

    let result_type_id = {
        let mut tt = ctx.type_table.borrow_mut();
        let ok_type_id = cm_type_to_type_id(ok_ty, &mut tt, ctx.cm_interface_registry);
        let err_type_id = cm_type_to_type_id(err_ty, &mut tt, ctx.cm_interface_registry);
        tt.make_result(ok_type_id, err_type_id)
    };

    let result_local = alloc_local(next_local, locals, result_type_id);
    let payload_addr = binary_add(addr, i32_const(payload_offset as i32));

    let mut arm = |item, payload_ty: &Type| {
        let (case_name, case_index) = {
            let tt = ctx.type_table.borrow();
            let (_, _, name, index) = tt.compiler_items().require_variant_case(item);
            (name.to_string(), index)
        };
        let mut arm_stmts: Vec<TirStmt> = Vec::new();
        let payload = (!payload_ty.is_unit()).then(|| {
            Box::new(synthesize_lift_inner(
                payload_ty,
                payload_addr.clone(),
                next_local,
                &mut arm_stmts,
                locals,
                ctx,
            ))
        });
        arm_stmts.push(expr_stmt(TirExpr::new(
            TirExprKind::VariantConstruct {
                variant_type: result_type_id,
                case_index,
                case_name,
                payload,
            },
            result_type_id,
            synth_span(),
        )));
        block(arm_stmts)
    };
    let arms = vec![
        (0, arm(CompilerItem::ResultOk, ok_ty)),
        (1, arm(CompilerItem::ResultErr, err_ty)),
    ];
    let value = case_chain(
        || local_ref(disc_local, "$disc", TypeTable::I32),
        arms,
        result_type_id,
    );
    stmts.push(let_stmt("$result_val", result_local, result_type_id, value));
    local_ref(result_local, "$result_val", result_type_id)
}

/// Lift a tuple from linear memory at `addr`.
fn synthesize_lift_tuple(
    elems: &[Type],
    addr: TirExpr,
    next_local: &mut u32,
    stmts: &mut Vec<TirStmt>,
    locals: &mut Vec<TirLocal>,
    ctx: &LiftContext<'_>,
) -> TirExpr {
    let layout = cm_abi::layout_tuple_with_registry(elems, ctx.cm_interface_registry);
    let mut elem_exprs = Vec::new();
    for (i, elem_ty) in elems.iter().enumerate() {
        let elem_addr = binary_add(addr.clone(), i32_const(layout.offsets[i] as i32));
        let lifted = synthesize_lift_inner(elem_ty, elem_addr, next_local, stmts, locals, ctx);
        // Materialize each element to ensure memory loads are evaluated before
        // the outptr buffer is freed (prevents use-after-free with debug allocator).
        let lifted = materialize_if_needed(lifted, next_local, stmts, locals);
        elem_exprs.push(lifted);
    }
    let tuple_type_id = {
        let mut tt = ctx.type_table.borrow_mut();
        let elem_type_ids: Vec<TypeId> = elems.iter().map(|t| ctx.cm_type_id(t, &mut tt)).collect();
        tt.make_tuple(elem_type_ids)
    };
    // CM lift bindings synthesise tuple values that flow across the
    // linear-memory ↔ GC boundary; downstream consumers (CM record
    // fields, list elements, result wrappers) all expect a heap struct
    // ref. The multi-value-return ABI classifier in
    // `optimize::multi_value_return` deliberately rejects CM-binding
    // functions, so this `TupleLiteral` always materialises as a single
    // `struct.new` rather than being unwrapped to a stack-only
    // sequence.
    TirExpr::new(
        TirExprKind::TupleLiteral {
            elements: elem_exprs,
        },
        tuple_type_id,
        synth_span(),
    )
}
