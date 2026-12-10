//! Common utilities for TIR synthesis phases.
//!
//! Provides shared helpers for constructing synthetic TIR nodes:
//! - Synthetic span generation
//! - TIR expression and statement builders
//! - Synthetic function creation

use crate::call_args::CallArgs;
use crate::canonical::{CanonicalIntrinsic, CmCallTarget};
use crate::compiler_item::{CompilerItem, CompilerItems};
use crate::component_model::{CmFunctionInfo, peel_newtypes};
use crate::hashmap::IndexSet;

use std::cell::RefCell;

use crate::ast::{BinaryOp, HandleClasses, Visibility};
use crate::module_source::ModuleSource;
use crate::name::{FqTypeName, LocalMethodName, indexed_local_name};
use crate::rarity::Mark;
use crate::tir;
use crate::tir::{
    CallArg, FunctionKind, FunctionRef, InlineHint, LetStorage, MonomorphInfo, TemplateId,
    TirBinaryOp, TirBlock, TirExpr, TirExprKind, TirFunction, TirLocal, TirMatchArm, TirParam,
    TirPattern, TirStmt, TirStmtKind, TirStructField, TirUnaryOp, TypeId,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::token::Span;
use crate::type_table::TypeTable;

/// Synthetic span used for all generated code.
///
/// All synthesized TIR nodes share this span, making them identifiable
/// as compiler-generated rather than user-written code.
pub fn synth_span() -> Span {
    Span::new(0, 0, 1, 1)
}

/// `realloc(0, 0, align, size)`: the address of a fresh block of linear memory.
pub fn linear_alloc(align: TirExpr, size: TirExpr) -> TirExpr {
    builtin_call(
        "realloc",
        vec![i32_const(0), i32_const(0), align, size],
        TypeTable::I32,
    )
}

/// `realloc(ptr, size, align, 0)`, freeing the block `linear_alloc` gave.
pub fn linear_free(ptr: TirExpr, size: TirExpr, align: TirExpr) -> TirStmt {
    expr_stmt(builtin_call(
        "realloc",
        vec![ptr, size, align, i32_const(0)],
        TypeTable::I32,
    ))
}

/// Create a call to a builtin function (e.g., `builtin::i32_load`).
pub fn builtin_call(name: &str, args: Vec<TirExpr>, return_type: TypeId) -> TirExpr {
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: ModuleSource::builtin(),
                name: name.to_string(),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: vec![],
            args: CallArgs::free(args.into_iter().map(|e| CallArg::new(e, false)).collect()),
        },
        return_type,
        synth_span(),
    )
}

pub fn cold_path_stmt(span: Span) -> TirStmt {
    marker_stmt(Mark::ColdPath, span)
}

pub fn marker_stmt(mark: Mark, span: Span) -> TirStmt {
    TirStmt::new(
        TirStmtKind::Expr(builtin_call(mark.builtin(), Vec::new(), TypeTable::UNIT)),
        span,
    )
}

/// What `stmt` states, where it is a marker.
pub fn marker_stmt_mark(stmt: &TirStmt) -> Option<Mark> {
    match &stmt.kind {
        TirStmtKind::Expr(expr) => marker_mark(expr),
        _ => None,
    }
}

/// What `expr` states, where it is a call to a marker.
pub fn marker_mark(expr: &TirExpr) -> Option<Mark> {
    match &expr.kind {
        TirExprKind::Call { func, .. } => func.intrinsic().and_then(Mark::of_builtin),
        _ => None,
    }
}

/// Create a call to an internal function (e.g., `internal::cm_lower_string`).
pub fn internal_call(name: &str, args: Vec<TirExpr>, return_type: TypeId) -> TirExpr {
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: ModuleSource::rt(),
                name: name.to_string(),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: vec![],
            args: CallArgs::free(args.into_iter().map(|e| CallArg::new(e, false)).collect()),
        },
        return_type,
        synth_span(),
    )
}

/// Create a call to a synthesized function in the entry module.
pub fn entry_call(
    name: &str,
    args: Vec<TirExpr>,
    return_type: TypeId,
    entry_module_source: ModuleSource,
) -> TirExpr {
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: entry_module_source,
                name: name.to_string(),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: vec![],
            args: CallArgs::free(args.into_iter().map(|e| CallArg::new(e, false)).collect()),
        },
        return_type,
        synth_span(),
    )
}

/// Create an i32 literal expression.
pub fn i32_const(value: i32) -> TirExpr {
    TirExpr::new(
        TirExprKind::IntLiteral {
            value: value as u64,
            repr: value.to_string(),
        },
        TypeTable::I32,
        synth_span(),
    )
}

/// An `i32` literal at `span`.
pub fn int_literal(value: i64, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::IntLiteral {
            value: value.cast_unsigned(),
            repr: value.to_string(),
        },
        TypeTable::I32,
        span,
    )
}

/// Create an i64 literal expression.
pub fn i64_const(value: i64) -> TirExpr {
    TirExpr::new(
        TirExprKind::IntLiteral {
            value: value as u64,
            repr: value.to_string(),
        },
        TypeTable::I64,
        synth_span(),
    )
}

/// Create an f64 literal expression.
pub fn f64_const(value: f64) -> TirExpr {
    TirExpr::new(
        TirExprKind::FloatLiteral {
            value,
            repr: format!("{value:?}"),
        },
        TypeTable::F64,
        synth_span(),
    )
}

/// Create a local variable reference.
pub fn local_ref(index: u32, name: &str, type_id: TypeId) -> TirExpr {
    TirExpr::new(
        TirExprKind::Local {
            index,
            name: name.to_string(),
        },
        type_id,
        synth_span(),
    )
}

/// Create a binary expression.
pub fn binary(op: TirBinaryOp, left: TirExpr, right: TirExpr, ty: TypeId) -> TirExpr {
    TirExpr::new(
        TirExprKind::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        },
        ty,
        synth_span(),
    )
}

/// [`bare_cast`] at the synthetic span.
pub fn cast(type_table: &TypeTable, expr: TirExpr, target_type: TypeId) -> TirExpr {
    bare_cast(type_table, expr, target_type, synth_span())
}

/// `expr` converted between two numbers of different representations, at the
/// synthetic span.
pub fn convert(expr: TirExpr, to: TypeId) -> TirExpr {
    assert_ne!(expr.type_id, to, "a conversion changes the type");
    TirExpr::new(
        TirExprKind::Convert {
            expr: Box::new(expr),
            target_type: to,
        },
        to,
        synth_span(),
    )
}

/// `expr as to` as codegen takes it, one instruction or none: `expr` itself
/// where it already has the type, a reinterpretation where
/// [`TypeTable::reinterprets`] says the two share a representation, and a
/// conversion otherwise.
pub fn bare_cast(type_table: &TypeTable, expr: TirExpr, to: TypeId, span: Span) -> TirExpr {
    if type_table.reinterprets(expr.type_id, to) {
        return reinterpret(expr, to, span);
    }
    TirExpr::new(
        TirExprKind::Convert {
            expr: Box::new(expr),
            target_type: to,
        },
        to,
        span,
    )
}

/// `expr` read as `to`, a type of the same representation: `expr` itself
/// where it already has the type.
pub fn reinterpret(expr: TirExpr, to: TypeId, span: Span) -> TirExpr {
    if expr.type_id == to {
        return expr;
    }
    TirExpr::new(
        TirExprKind::Reinterpret {
            expr: Box::new(expr),
        },
        to,
        span,
    )
}

/// A call of `func` on the one argument `arg`.
pub fn unary_call(func: FunctionRef, arg: TirExpr, result_type: TypeId, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(func),
            type_args: vec![],
            args: CallArgs::free(vec![CallArg::new(arg, false)]),
        },
        result_type,
        span,
    )
}

/// A call of the `core:rt` function `item` on `arg`.
pub fn rt_call(
    type_table: &TypeTable,
    item: CompilerItem,
    arg: TirExpr,
    result_type: TypeId,
    span: Span,
) -> TirExpr {
    let (module_source, name) = type_table.compiler_items().require_function(item);
    let func = FunctionRef {
        module_source: module_source.clone(),
        name: name.to_string(),
        template: None,
        monomorph_info: None,
        method_info: None,
    };
    unary_call(func, arg, result_type, span)
}

/// Wrap an `Ord::cmp` call into a `bool` by comparing the returned `Ordering`
/// variant against the one that makes the operator true: `<` → `cmp == Less`,
/// `>` → `cmp == Greater`, `<=` → `cmp != Greater`, `>=` → `cmp != Less`.
pub fn ord_bool_from_cmp(
    cmp_call: TirExpr,
    op: BinaryOp,
    span: Span,
    type_table: &RefCell<TypeTable>,
) -> TirExpr {
    let ordering_type_id = type_table
        .borrow_mut()
        .make_compiler_enum(CompilerItem::Ordering);
    // Look up Ordering's `Less` / `Greater` cases through the `CompilerItem`
    // registry so a stdlib rename of either case flows here without touching
    // the operator-lowering path.
    let (less_name, less_index, greater_name, greater_index) = {
        let tt = type_table.borrow();
        let items = tt.compiler_items();
        let (_, _, less_name, less_index) = items.require_enum_case(CompilerItem::OrderingLess);
        let (_, _, greater_name, greater_index) =
            items.require_enum_case(CompilerItem::OrderingGreater);
        (
            less_name.to_string(),
            less_index,
            greater_name.to_string(),
            greater_index,
        )
    };
    let (compare_op, case_name, case_index): (TirBinaryOp, String, u32) = match op {
        BinaryOp::Lt => (TirBinaryOp::Eq, less_name, less_index),
        BinaryOp::Gt => (TirBinaryOp::Eq, greater_name, greater_index),
        BinaryOp::LtEq => (TirBinaryOp::NotEq, greater_name, greater_index),
        BinaryOp::GtEq => (TirBinaryOp::NotEq, less_name, less_index),
        _ => unreachable!(),
    };
    let ordering_variant = TirExpr::new(
        TirExprKind::EnumConstruct {
            enum_type: ordering_type_id,
            case_name,
            case_index,
        },
        ordering_type_id,
        span,
    );
    // The callee is `Ord::cmp` by construction, so it returns `Ordering`
    // whatever the dispatch recorded — a trait-bounded receiver leaves that
    // unresolved, and the comparison below would have no type to lower from.
    let mut cmp_call = cmp_call;
    cmp_call.type_id = ordering_type_id;
    TirExpr::new(
        TirExprKind::Binary {
            op: compare_op,
            left: Box::new(cmp_call),
            right: Box::new(ordering_variant),
        },
        TypeTable::BOOL,
        span,
    )
}

/// The class the extern handle `handle` carries.
pub fn handle_class(handle: TirExpr) -> TirExpr {
    internal_call(
        CompilerItem::HandleClass.attr_name(),
        vec![handle],
        TypeTable::I32,
    )
}

/// Whether the extern handles `a` and `b` are one object.
pub fn handle_eq(a: TirExpr, b: TirExpr) -> TirExpr {
    internal_call(
        CompilerItem::HandleEq.attr_name(),
        vec![a, b],
        TypeTable::BOOL,
    )
}

/// Whether `a` and `b`, each an extern handle or an `Option` of one, are one
/// object or both none.
pub fn handle_identical(a: TirExpr, b: TirExpr) -> TirExpr {
    internal_call(
        CompilerItem::HandleIdentical.attr_name(),
        vec![a, b],
        TypeTable::BOOL,
    )
}

/// Whether `class`, an `i32`, lies in `classes`: one unsigned comparison of
/// its distance from the lowest.
pub fn class_in(class: TirExpr, classes: HandleClasses) -> TirExpr {
    let span = class.span;
    let width = u64::from(classes.hi - classes.lo);
    let distance = convert(
        binary(
            TirBinaryOp::Sub,
            class,
            i32_const(i32::from(classes.lo)),
            TypeTable::I32,
        ),
        TypeTable::U32,
    );
    let width = TirExpr::new(
        TirExprKind::IntLiteral {
            value: width,
            repr: width.to_string(),
        },
        TypeTable::U32,
        span,
    );
    binary(TirBinaryOp::LtEq, distance, width, TypeTable::BOOL)
}

/// Whether `type_id` is an affine resource, or a reference to one.
pub fn is_affine_resource(tt: &TypeTable, type_id: TypeId) -> bool {
    tt.is_resource_object(peel_newtypes(tt, tt.peel_refs(type_id)))
}

/// The `i32` handle `value` holds where it is an affine resource, or a
/// reference to one; `value` itself otherwise. The cast is what reads the
/// handle out of the resource's object (WEP: Affine Types).
pub fn affine_handle(value: TirExpr, tt: &TypeTable) -> TirExpr {
    if is_affine_resource(tt, value.type_id) {
        cast(tt, value, TypeTable::I32)
    } else {
        value
    }
}

/// Whether `type_id` is an extern handle, or a reference to one.
pub fn is_extern_handle(tt: &TypeTable, type_id: TypeId) -> bool {
    tt.is_extern_handle(peel_newtypes(tt, tt.peel_refs(type_id)))
}

/// The `i32` a handle is in linear memory, or among the flat values of an
/// aggregate: the slot an extern handle is put in (WEP: Extern Handles), and
/// what [`affine_handle`] answers otherwise.
pub fn handle_in_memory(value: TirExpr, tt: &TypeTable) -> TirExpr {
    if is_extern_handle(tt, value.type_id) {
        internal_call(
            CompilerItem::ExternSlotPut.attr_name(),
            vec![value],
            TypeTable::I32,
        )
    } else {
        affine_handle(value, tt)
    }
}

/// Split a packed pointer/length `i64` — the `(ptr | len << 32)` encoding
/// `cm_lower_string` / `cm_lower_array_u8` return — into its `ptr` (low 32
/// bits) and `len` (high 32 bits) `i32` expressions. The one place the packing
/// convention is decoded, so every CM lowering site agrees with the runtime
/// helper. `packed` should be a cheap-to-clone local reference.
pub fn split_packed_ptr_len(packed: TirExpr) -> (TirExpr, TirExpr) {
    let ptr = convert(packed.clone(), TypeTable::I32);
    let len = convert(
        binary(TirBinaryOp::Shr, packed, i64_const(32), TypeTable::I64),
        TypeTable::I32,
    );
    (ptr, len)
}

/// Create a let statement.
pub fn let_stmt(name: &str, local_index: u32, type_id: TypeId, value: TirExpr) -> TirStmt {
    TirStmt::new(
        TirStmtKind::Let {
            name: name.to_string(),
            local_index,
            is_mut: false,
            type_id,
            value: Some(value),
            storage: LetStorage::Planned,
        },
        synth_span(),
    )
}

/// Create a mutable let statement.
pub fn let_mut_stmt(name: &str, local_index: u32, type_id: TypeId, value: TirExpr) -> TirStmt {
    TirStmt::new(
        TirStmtKind::Let {
            name: name.to_string(),
            local_index,
            is_mut: true,
            type_id,
            value: Some(value),
            storage: LetStorage::Planned,
        },
        synth_span(),
    )
}

/// Create an expression statement.
pub fn expr_stmt(expr: TirExpr) -> TirStmt {
    TirStmt::new(TirStmtKind::Expr(expr), synth_span())
}

/// The arm `case(binding) => { stmts }` of a statement `match` over
/// `enum_type`, whose case carries `payload_type`. `binding` names the local
/// the payload binds to, or is `None` where the arm leaves it unbound.
pub fn case_arm(
    enum_type: TypeId,
    case_name: String,
    case_index: u32,
    payload_type: TypeId,
    binding: Option<(String, u32)>,
    stmts: Vec<TirStmt>,
) -> TirMatchArm {
    let bindings = binding
        .map(|(name, local_index)| TirPattern::Binding {
            name,
            local_index,
            type_id: payload_type,
        })
        .into_iter()
        .collect();
    block_arm(
        TirPattern::Variant {
            enum_type,
            variant_name: case_name,
            case_index,
            bindings,
            payload_type,
        },
        stmts,
    )
}

/// The arm `pattern => { stmts }` of a statement `match`.
pub fn block_arm(pattern: TirPattern, stmts: Vec<TirStmt>) -> TirMatchArm {
    let span = synth_span();
    TirMatchArm {
        pattern,
        guard: None,
        body: TirExpr::new(
            TirExprKind::Block(TirBlock::new(stmts, span)),
            TypeTable::UNIT,
            span,
        ),
        span,
        consumes: true,
    }
}

/// `match scrutinee { arms }`, as a statement.
pub fn match_stmt(scrutinee: TirExpr, arms: Vec<TirMatchArm>) -> TirStmt {
    expr_stmt(TirExpr::new(
        TirExprKind::Match {
            expr: Box::new(scrutinee),
            arms,
        },
        TypeTable::UNIT,
        synth_span(),
    ))
}

/// Create a return statement.
pub fn return_stmt(value: Option<TirExpr>) -> TirStmt {
    TirStmt::new(TirStmtKind::Return { value }, synth_span())
}

/// Create an if statement.
pub fn if_stmt(condition: TirExpr, then_block: TirBlock, else_block: Option<TirBlock>) -> TirStmt {
    TirStmt::new(
        TirStmtKind::If {
            condition,
            then_block,
            else_block: else_block.map(Box::new),
        },
        synth_span(),
    )
}

/// Create a `panic(message)` call, which prints the message and traps.
pub fn panic_call(message: TirExpr, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: ModuleSource::rt(),
                name: "panic".to_string(),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: vec![],
            args: CallArgs::free(vec![CallArg::new(message, false)]),
        },
        TypeTable::NEVER,
        span,
    )
}

/// Create a `builtin::unreachable()` call typed as `result_type`, for an arm
/// no well-formed input reaches.
pub fn unreachable_call(result_type: TypeId, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source: ModuleSource::builtin(),
                name: "unreachable".to_string(),
                template: None,
                monomorph_info: None,
                method_info: None,
            }),
            type_args: vec![],
            args: CallArgs::free(vec![]),
        },
        result_type,
        span,
    )
}

/// Create a loop statement.
pub fn loop_stmt(body: TirBlock) -> TirStmt {
    TirStmt::new(TirStmtKind::Loop { body }, synth_span())
}

/// Create a break statement.
pub fn break_stmt() -> TirStmt {
    TirStmt::new(
        TirStmtKind::Break {
            label: None,
            value: None,
        },
        synth_span(),
    )
}

/// Create a local assignment expression.
pub fn assign(target: TirExpr, value: TirExpr) -> TirExpr {
    TirExpr::new(
        TirExprKind::Assign {
            target: Box::new(target),
            value: Box::new(value),
        },
        TypeTable::UNIT,
        synth_span(),
    )
}

/// Create a `CmRawCall` expression targeting the lowered import `func`.
pub fn cm_raw_call(func: &CmFunctionInfo, args: Vec<TirExpr>, return_type: TypeId) -> TirExpr {
    cm_target_call(
        CmCallTarget::Import(func.cm_identifier()),
        args,
        return_type,
    )
}

/// Create a `CmRawCall` expression targeting a Component Model canonical
/// built-in, so its payload type reaches WIR intact.
pub fn cm_canonical_call(
    intrinsic: CanonicalIntrinsic,
    args: Vec<TirExpr>,
    return_type: TypeId,
) -> TirExpr {
    cm_target_call(CmCallTarget::Canonical(intrinsic), args, return_type)
}

fn cm_target_call(target: CmCallTarget, args: Vec<TirExpr>, return_type: TypeId) -> TirExpr {
    TirExpr::new(
        TirExprKind::CmRawCall {
            target: Box::new(target),
            args,
        },
        return_type,
        synth_span(),
    )
}

/// A literal of the struct `name`, `fields` given in declaration order.
pub fn struct_literal<S: Into<String>>(
    struct_type: TypeId,
    name: impl Into<String>,
    fields: impl IntoIterator<Item = (S, TirExpr)>,
) -> TirExpr {
    let fields = fields
        .into_iter()
        .zip(0..)
        .map(|((name, value), field_index)| TirStructField {
            name: name.into(),
            value,
            field_index,
        })
        .collect();
    TirExpr::new(
        TirExprKind::StructLiteral {
            struct_type,
            struct_name: name.into(),
            fields,
        },
        struct_type,
        synth_span(),
    )
}

/// Create an `Option::Some(value)` expression.
///
/// Looks up the `Some` case name + index through the
/// [`CompilerItem::OptionSome`] anchor so stdlib renames flow through
/// without touching synthesis sites. See `compiler_item.rs` for the
/// design.
pub fn option_some(value: TirExpr, option_type_id: TypeId, items: &CompilerItems) -> TirExpr {
    let (_, _, case_name, case_index) = items.require_variant_case(CompilerItem::OptionSome);
    TirExpr::new(
        TirExprKind::VariantConstruct {
            variant_type: option_type_id,
            case_index,
            case_name: case_name.to_string(),
            payload: Some(Box::new(value)),
        },
        option_type_id,
        synth_span(),
    )
}

/// Create a `null` (`Option::None`) expression. See [`option_some`] for
/// the registry-lookup contract.
pub fn option_none(option_type_id: TypeId, items: &CompilerItems) -> TirExpr {
    let (_, _, case_name, case_index) = items.require_variant_case(CompilerItem::OptionNone);
    TirExpr::new(
        TirExprKind::VariantConstruct {
            variant_type: option_type_id,
            case_index,
            case_name: case_name.to_string(),
            payload: None,
        },
        option_type_id,
        synth_span(),
    )
}

/// The value of the arm whose tag `disc` equals, as an `if` chain yielding
/// `ty`: the last arm is the `else`, so its tag is never tested. Each arm ends
/// in an expression statement giving its value.
pub fn case_chain(disc: impl Fn() -> TirExpr, arms: Vec<(i32, TirBlock)>, ty: TypeId) -> TirExpr {
    let mut arms = arms.into_iter().rev();
    let (_, mut chain) = arms.next().expect("a case chain has at least one arm");
    for (tag, arm) in arms {
        let condition = binary(TirBinaryOp::Eq, disc(), i32_const(tag), TypeTable::BOOL);
        let value = TirExpr::new(
            TirExprKind::If {
                condition: Box::new(condition),
                then_branch: arm,
                else_branch: Some(Box::new(chain)),
            },
            ty,
            synth_span(),
        );
        chain = block(vec![expr_stmt(value)]);
    }
    TirExpr::new(TirExprKind::Block(chain), ty, synth_span())
}

/// Create a TIR block from statements.
pub fn block(stmts: Vec<TirStmt>) -> TirBlock {
    TirBlock {
        stmts,
        span: synth_span(),
    }
}

/// Allocate a local variable, returning its index. The synthesised local
/// is named `$local_N` (matching the codegen fallback convention) and
/// marked immutable; sites that need a more descriptive name should use
/// `alloc_named_local` instead.
pub fn alloc_local(next_local: &mut u32, locals: &mut Vec<TirLocal>, ty: TypeId) -> u32 {
    alloc_named_local(next_local, locals, None, ty, false)
}

/// Allocate a local with an explicit name and mutability. Pass `name = None`
/// to get the default `$local_N` synthesised name.
pub fn alloc_named_local(
    next_local: &mut u32,
    locals: &mut Vec<TirLocal>,
    name: Option<String>,
    ty: TypeId,
    is_mut: bool,
) -> u32 {
    let idx = *next_local;
    *next_local += 1;
    let name = name.unwrap_or_else(|| indexed_local_name(idx));
    locals.push(TirLocal {
        name,
        type_id: ty,
        is_mut,
        span: Span::default(),
    });
    idx
}

/// Seed a synthesised function's `locals` table from its parameter list.
/// The returned vector holds one `TirLocal` per param at indices `0..N`,
/// inheriting each param's name, type, and mutability so the parameter
/// slot's metadata matches the corresponding `TirParam`.
pub fn locals_from_params(params: &[TirParam]) -> Vec<TirLocal> {
    params
        .iter()
        .map(|p| TirLocal {
            name: p.name.clone(),
            type_id: p.type_id,
            is_mut: p.is_mut,
            span: Span::default(),
        })
        .collect()
}

/// An immutable parameter of a synthesized function.
pub fn synth_param(name: &str, local_index: u32, type_id: TypeId) -> TirParam {
    TirParam {
        name: name.to_string(),
        type_id,
        local_index,
        is_mut: false,
        span: synth_span(),
    }
}

/// The `TirLocal` a synthesized parameter's slot holds, for a function seeding
/// its `locals` with `vec![param_local(...), ...]`.
pub fn param_local(name: &str, type_id: TypeId, is_mut: bool) -> TirLocal {
    TirLocal {
        name: name.to_string(),
        type_id,
        is_mut,
        span: Span::default(),
    }
}

/// A static call to `template`, a method of a generic type such as
/// `List::<String>::with_capacity(n)`, instantiated at `type_args`.
pub fn generic_static_call(
    receiver: &FqTypeName,
    method_name: &str,
    module_source: ModuleSource,
    template: TemplateId,
    type_args: Vec<TypeId>,
    args: Vec<TirExpr>,
    return_type: TypeId,
) -> TirExpr {
    let info = LocalMethodName::new(receiver.clone(), None, method_name.to_string());
    let mangled_name = info.to_mangled_name();
    let monomorph_info = if type_args.is_empty() {
        None
    } else {
        Some(MonomorphInfo {
            generic_name: mangled_name.clone(),
            impl_type_args: type_args,
            method_type_args: vec![],
            is_blanket: false,
        })
    };
    TirExpr::new(
        TirExprKind::Call {
            func: Box::new(FunctionRef {
                module_source,
                name: mangled_name,
                template: Some(template),
                monomorph_info,
                method_info: Some(info),
            }),
            type_args: vec![],
            args: CallArgs::free(args.into_iter().map(|e| CallArg::new(e, false)).collect()),
        },
        return_type,
        synth_span(),
    )
}

/// A method call on a generic type such as `arr.push(elem)`; `receiver`
/// carries the concrete instance type, which the template is keyed at.
pub fn generic_method_call(
    receiver: TirExpr,
    head: &FqTypeName,
    method_name: &str,
    method_module_source: ModuleSource,
    template: TemplateId,
    args: Vec<TirExpr>,
    return_type: TypeId,
) -> TirExpr {
    let info = LocalMethodName::new(head.clone(), None, method_name.to_string());
    let mangled_name = info.to_mangled_name();
    TirExpr::new(
        TirExprKind::method_call(
            receiver,
            FunctionRef {
                module_source: method_module_source,
                name: mangled_name,
                template: Some(template),
                monomorph_info: None,
                method_info: Some(info),
            },
            vec![],
            args.into_iter().map(|e| CallArg::new(e, false)).collect(),
        ),
        return_type,
        synth_span(),
    )
}

/// [`generic_method_call`] carrying its impl arguments, for a method that only
/// a synthesized call reaches, so monomorphization still instantiates it.
pub fn generic_method_call_monomorphized(
    receiver: TirExpr,
    head: &FqTypeName,
    method_name: &str,
    method_module_source: ModuleSource,
    template: TemplateId,
    impl_type_args: Vec<TypeId>,
    args: Vec<TirExpr>,
    return_type: TypeId,
) -> TirExpr {
    let info = LocalMethodName::new(head.clone(), None, method_name.to_string());
    let mangled_name = info.to_mangled_name();
    TirExpr::new(
        TirExprKind::method_call(
            receiver,
            FunctionRef {
                module_source: method_module_source,
                name: mangled_name.clone(),
                template: Some(template),
                monomorph_info: Some(MonomorphInfo {
                    generic_name: mangled_name,
                    impl_type_args,
                    method_type_args: vec![],
                    is_blanket: false,
                }),
                method_info: Some(info),
            },
            vec![],
            args.into_iter().map(|e| CallArg::new(e, false)).collect(),
        ),
        return_type,
        synth_span(),
    )
}

/// Create a synthetic `TirFunction` for an auto-derived trait method.
pub fn make_synthetic_method(
    name: String,
    method_info: LocalMethodName,
    params: Vec<TirParam>,
    return_type: TypeId,
    body: TirBlock,
    locals: Vec<TirLocal>,
) -> TirFunction {
    let mut function = make_synthetic_free_function(name, params, return_type, body, locals);
    function.method_info = Some(method_info);
    function
}

/// Like [`make_synthetic_method`] but for a free synthetic function that is not
/// a trait/impl method, so `method_info` is `None`. Used for the reflect bridge
/// helpers (`$field_get$…`, `$case_extract$…`, `$case_construct$…`) whose
/// mangled names carry type args (`&Array<u8>`, `List<u8>`, …) and so must not
/// be forced through the method-name machinery, which rejects `<` in a base
/// struct name.
pub fn make_synthetic_free_function(
    name: String,
    params: Vec<TirParam>,
    return_type: TypeId,
    body: TirBlock,
    locals: Vec<TirLocal>,
) -> TirFunction {
    let local_count = locals.len() as u32;

    TirFunction {
        module_source: ModuleSource::default(),
        name,
        def_id: None,
        visibility: Visibility::Public,
        is_export: false,
        is_async: false,
        type_params: Vec::new(),
        impl_type_params: Vec::new(),
        effect_params: Vec::new(),
        impl_effect_params: Vec::new(),
        impl_origin: None,
        monomorph_info: None,
        method_info: None,
        params,
        return_type,
        task_return_type: None,
        effects: Vec::new(),
        immediates: vec![],
        declared: None,
        body: Some(body),
        span: synth_span(),
        local_count,
        locals,
        address_taken_locals: IndexSet::default(),
        is_cm_binding: false,
        is_dispatch_wrapper: false,
        is_cm_export: false,
        inline_hint: InlineHint::Auto,
        compiler_item: None,
        optimizer_callee: None,
        export_name: None,
        allocator_tag: None,
        kind: FunctionKind::Regular,

        return_abi: tir::ReturnAbi::default(),
    }
}

/// `Formatter::write_str`, as a synthesized body names and instantiates it.
#[derive(Clone, Debug)]
pub struct FormatterWriteStr {
    pub formatter: FqTypeName,
    pub template: TemplateId,
}

impl FormatterWriteStr {
    pub fn from_type_table(type_table: &TypeTable) -> Self {
        Self {
            formatter: type_table.compiler_struct_fq_name(CompilerItem::Formatter),
            template: type_table
                .compiler_items()
                .require_template(CompilerItem::FormatterWriteStr),
        }
    }
}

/// Build a `f.write_str::<String>("text")` statement. The named type argument
/// is what instantiates the `AsStrSlice` monomorph.
pub fn write_str_stmt(
    text: impl Into<String>,
    fmt: TirExpr,
    string_type: TypeId,
    span: Span,
    write_str: &FormatterWriteStr,
) -> TirStmt {
    let formatter_name = &write_str.formatter;
    let arg = TirExpr::new(TirExprKind::StringLiteral(text.into()), string_type, span);
    let call = TirExpr::new(
        TirExprKind::method_call(
            fmt,
            FunctionRef {
                module_source: ModuleSource::format(),
                name: format!("{formatter_name}::write_str"),
                template: Some(write_str.template.clone()),
                monomorph_info: None,
                method_info: Some(LocalMethodName::new(
                    formatter_name.clone(),
                    None,
                    "write_str".to_string(),
                )),
            },
            vec![string_type],
            vec![CallArg::new(arg, false)],
        ),
        TypeTable::UNIT,
        span,
    );
    TirStmt::new(TirStmtKind::Expr(call), span)
}

/// Create a logical negation: `!expr`.
pub fn not_expr(expr: TirExpr, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::Not,
            expr: Box::new(expr),
        },
        TypeTable::BOOL,
        span,
    )
}

/// Create a dereference expression: `*expr`.
pub fn deref_expr(expr: TirExpr, inner_type: TypeId, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: Box::new(expr),
        },
        inner_type,
        span,
    )
}

/// Create a reference expression: `&expr`.
pub fn ref_expr(expr: TirExpr, ref_type: TypeId, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::Ref,
            expr: Box::new(expr),
        },
        ref_type,
        span,
    )
}

/// Create a mutable reference expression: `&mut expr`.
pub fn mut_ref_expr(expr: TirExpr, ref_type: TypeId, span: Span) -> TirExpr {
    TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::MutRef,
            expr: Box::new(expr),
        },
        ref_type,
        span,
    )
}

/// Create a `bool` literal expression.
pub fn bool_lit(value: bool, span: Span) -> TirExpr {
    TirExpr::new(TirExprKind::BoolLiteral(value), TypeTable::BOOL, span)
}

/// Create a string literal expression.
pub fn string_lit(text: impl Into<String>, string_type: TypeId, span: Span) -> TirExpr {
    TirExpr::new(TirExprKind::StringLiteral(text.into()), string_type, span)
}

/// Create a field access expression: `expr.field_name`.
pub fn field_access(
    expr: TirExpr,
    field_index: u32,
    field_name: impl Into<String>,
    field_type: TypeId,
    span: Span,
) -> TirExpr {
    TirExpr::new(
        TirExprKind::FieldAccess {
            expr: Box::new(expr),
            field_index,
            field_name: field_name.into(),
        },
        field_type,
        span,
    )
}

/// Relocate the locals of an expression reified in another context — a struct
/// field's default — into the synthesized function embedding it. A default is
/// reified in a fresh `FunctionContext` numbered from 0, so its locals alias the
/// embedding function's parameters and produce a core-Wasm type mismatch. Each
/// `Let`-bound local is re-allocated fresh and every reference rewritten.
pub fn relocate_synthetic_locals(
    expr: &mut TirExpr,
    next_local: &mut u32,
    locals: &mut Vec<TirLocal>,
) {
    let mut lets: Vec<(u32, TypeId, String, bool)> = Vec::new();
    collect_let_bindings(expr, &mut lets);
    if lets.is_empty() {
        return;
    }
    let max_old = lets.iter().map(|(i, ..)| *i).max().unwrap_or(0);
    let mut remap: Vec<Option<u32>> = vec![None; max_old as usize + 1];
    for (old, ty, name, is_mut) in lets {
        let new = alloc_named_local(next_local, locals, Some(name), ty, is_mut);
        remap[old as usize] = Some(new);
    }
    RemapLocals { remap: &remap }.visit_expr(expr);
}

/// Collect every `Let`-bound local in `expr` (index, type, name, mutability),
/// not descending into nested closures (separate local scope).
fn collect_let_bindings(expr: &TirExpr, out: &mut Vec<(u32, TypeId, String, bool)>) {
    struct Collect<'a>(&'a mut Vec<(u32, TypeId, String, bool)>);
    impl TirRefVisitor for Collect<'_> {
        fn visit_expr(&mut self, expr: &TirExpr) {
            if matches!(expr.kind, TirExprKind::Closure { .. }) {
                return;
            }
            self.walk_expr(expr);
        }
        fn visit_stmt(&mut self, stmt: &TirStmt) {
            if let TirStmtKind::Let {
                local_index,
                type_id,
                name,
                is_mut,
                ..
            } = &stmt.kind
            {
                self.0.push((*local_index, *type_id, name.clone(), *is_mut));
            }
            self.walk_stmt(stmt);
        }
    }
    Collect(out).visit_expr(expr);
}

/// Rewrite local indices in place using `remap` (indexed by the old index).
/// Indices absent from `remap` are left untouched; nested closures are skipped.
struct RemapLocals<'a> {
    remap: &'a [Option<u32>],
}

impl RemapLocals<'_> {
    fn map(&self, idx: u32) -> u32 {
        self.remap
            .get(idx as usize)
            .copied()
            .flatten()
            .unwrap_or(idx)
    }
}

impl TirMutVisitor for RemapLocals<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Local { index, .. } => {
                *index = self.map(*index);
            }
            TirExprKind::VariadicTupleComprehension { binding_local, .. } => {
                *binding_local = self.map(*binding_local);
                self.walk_expr(expr);
            }
            TirExprKind::Closure { .. } => (),
            _ => self.walk_expr(expr),
        }
    }
    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        match &mut stmt.kind {
            TirStmtKind::Let { local_index, .. } => *local_index = self.map(*local_index),
            TirStmtKind::VariadicForOf { binding_local, .. } => {
                *binding_local = self.map(*binding_local);
            }
            _ => {}
        }
        self.walk_stmt(stmt);
    }
    fn visit_pattern(&mut self, pattern: &mut TirPattern) {
        if let Some(local_index) = pattern.declared_local_index_mut() {
            *local_index = self.map(*local_index);
        }
        self.walk_pattern(pattern);
    }
}
