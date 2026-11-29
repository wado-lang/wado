//! Two string-append rewrites over the shared peephole session:
//! [`ConstAsciiPushRule`] retargets a constant-ASCII `push` to
//! `push_ascii_byte`, and [`AppendFuseRule`] collapses a run of adjacent
//! appends into one reservation. Both must run *before* `inline`, which
//! replaces the call node they match.

use crate::compiler_item::{CompilerItem, SeqField};
use crate::hashmap::IndexSet;
use crate::nir::{FuncId, NirBinaryOp, NirFunction, NirUnaryOp};
use crate::nir_arena::{ArenaCallArg, BlockId, Body, ExprId, ExprKind, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueKind;
use crate::pgo::Heat;
use crate::tir;
use crate::tir::ResolvedType;
use crate::token::Span;
use crate::type_table::TypeTable;

/// Resolve the whole-package context for the append rules, or `None` when the
/// `String::push_str` / `push` markers are absent.
pub(super) fn resolve_ctx(project: &NirPackage) -> Option<Ctx> {
    Ctx::resolve(project)
}

pub(super) struct Ctx {
    /// The `push_str` monomorphs a fused run absorbs: those appending a whole
    /// `String`, since `write_str_at` copies from byte 0 and a view starts past it.
    push_str_ids: IndexSet<FuncId>,
    /// `FuncId` of `push_char`, the call [`ConstAsciiPushRule`] retargets.
    push_char_id: FuncId,
    /// `FuncId` of `push_ascii_byte`: what [`ConstAsciiPushRule`] retargets
    /// a constant-ASCII `push` to, and the byte piece [`AppendFuseRule`]
    /// recognises. Absent once DCE dropped it, which disables the first and
    /// leaves the second no byte piece to find.
    push_ascii_id: Option<FuncId>,
    /// The four `String` primitives [`AppendFuseRule`] writes a fused run in
    /// terms of. All four or none: a missing one only disables that rule.
    fused: Option<FusedIds>,
}

/// The `String` primitives a fused append run is written with.
#[derive(Clone, Copy)]
pub(super) struct FusedIds {
    len: FuncId,
    reserve_uninit: FuncId,
    set_byte: FuncId,
    write_str_at: FuncId,
}

impl Ctx {
    fn resolve(project: &NirPackage) -> Option<Self> {
        let mut push_str_ids = IndexSet::default();
        let mut push_char_id: Option<FuncId> = None;
        let type_table = project.type_table.borrow();
        // The `String` itself or one reference to it, which is what
        // `internal_write_str_at` and `len` take: a reference to a reference is
        // a `$Cell` around the `&String`.
        let appends_a_string = |f: &NirFunction| {
            let [_receiver, text] = f.params.as_slice() else {
                return false;
            };
            let text = match type_table.get_pruned(text.type_id) {
                Some(ResolvedType::Ref(inner) | ResolvedType::MutRef(inner)) => *inner,
                Some(_) | None => text.type_id,
            };
            // `is_string` peels references of its own.
            let still_a_ref = matches!(
                type_table.get_pruned(text),
                Some(ResolvedType::Ref(_) | ResolvedType::MutRef(_))
            );
            !still_a_ref && type_table.is_string(text)
        };
        for func_rc in &project.functions {
            let f = func_rc.borrow();
            match f.compiler_item {
                Some(CompilerItem::StringPushStr) if appends_a_string(&f) => {
                    push_str_ids.insert(f.id.expect("func_id assigned at lower"));
                }
                Some(CompilerItem::StringPushChar) => {
                    push_char_id = Some(f.id.expect("func_id assigned at lower"));
                }
                Some(_) | None => {}
            }
        }
        let targets = project.rewrite_targets();
        let target = |item| targets.get(&item).copied();
        let fused = (|| {
            Some(FusedIds {
                len: target(CompilerItem::StringLen)?,
                reserve_uninit: target(CompilerItem::StringReserveUninit)?,
                set_byte: target(CompilerItem::StringSetByteUnchecked)?,
                write_str_at: target(CompilerItem::StringWriteStrAt)?,
            })
        })();
        Some(Self {
            push_str_ids,
            push_char_id: push_char_id?,
            push_ascii_id: target(CompilerItem::StringPushAscii),
            fused,
        })
    }
}

/// Retarget a one-byte constant append, `buf.push(<const char < 0x80>)` or
/// `buf.push_str(<one-byte literal>)`, to `buf.push_ascii_byte(<byte>)`. A
/// constant ASCII scalar is always one byte, so `encode_char`'s UTF-8 width
/// dispatch goes, and the literal's byte is stored rather than copied. The
/// rewrite is an in-place call edit: swap the callee, pass the `u8`.
pub(super) struct ConstAsciiPushRule {
    push_char_id: FuncId,
    push_str_ids: IndexSet<FuncId>,
    push_ascii_id: FuncId,
}

impl ConstAsciiPushRule {
    /// `None` when the `push_ascii_byte` marker is absent — the rule has no
    /// retarget to point at, so it is simply not built.
    pub(super) fn new(ctx: &Ctx) -> Option<Self> {
        Some(Self {
            push_char_id: ctx.push_char_id,
            push_str_ids: ctx.push_str_ids.clone(),
            push_ascii_id: ctx.push_ascii_id?,
        })
    }

    /// The byte the append `func_id(_, arg)` writes, where it is one constant
    /// ASCII byte.
    fn const_byte(&self, body: &Body, func_id: FuncId, arg: Operand) -> Option<u8> {
        if func_id == self.push_char_id {
            return u8::try_from(u32::from(body.operand_const_char(arg)?))
                .ok()
                .filter(u8::is_ascii);
        }
        if !self.push_str_ids.contains(&func_id) {
            return None;
        }
        match const_str_bytes(body, arg.as_expr()?)? {
            &[byte] => Some(byte),
            _ => None,
        }
    }
}

impl Rule for ConstAsciiPushRule {
    fn apply_expr(&self, engine: &mut Engine, id: ExprId) -> bool {
        let (receiver, byte, ceiling) = {
            let body = &*engine.body;
            let ExprKind::Call {
                func_id,
                args,
                type_args,
                ceiling,
            } = &body.exprs[id].kind
            else {
                return false;
            };
            let (Some(receiver), [arg0]) = args.split() else {
                return false;
            };
            if !type_args.is_empty() {
                return false;
            }
            let Some(byte) = self.const_byte(body, *func_id, arg0.expr) else {
                return false;
            };
            (receiver.expr, byte, *ceiling)
        };
        let byte_arg = engine.const_operand(
            ValueKind::Int(u64::from(byte), TypeTable::U8),
            TypeTable::U8,
        );
        engine.replace_expr_kind(
            id,
            ExprKind::method_call(
                self.push_ascii_id,
                receiver,
                true,
                vec![ArenaCallArg {
                    expr: byte_arg,
                    is_mut: false,
                }],
            )
            .under(ceiling),
        );
        true
    }
}

/// Receivers safe to clone N times: deliberately narrow, admitting nothing that
/// may allocate, trap, or be observably stateful.
fn is_duplicable_receiver(body: &Body, id: ExprId) -> bool {
    match &body.exprs[id].kind {
        ExprKind::Local { .. } | ExprKind::GlobalVarGet { .. } => true,
        ExprKind::FieldAccess { expr: inner, .. } => inner
            .as_expr()
            .is_some_and(|e| is_duplicable_receiver(body, e)),
        ExprKind::Unary {
            op: NirUnaryOp::Deref | NirUnaryOp::Ref | NirUnaryOp::MutRef,
            expr: inner,
        } => inner
            .as_expr()
            .is_some_and(|e| is_duplicable_receiver(body, e)),
        _ => false,
    }
}

/// Cap on the pieces one fused run absorbs. What follows the cap simply opens
/// the next run, so this bounds the offset expression each write carries rather
/// than the fusion's reach.
const MAX_FUSED_PIECES: usize = 16;

/// One append in a fused run.
enum Piece {
    /// A constant ASCII byte, from `push_ascii_byte` or a one-byte literal.
    Byte(u8),
    /// A `push_str` argument, with its length when the argument is a literal.
    Str { arg: ExprId, const_len: Option<i32> },
}

/// A term of a running byte offset: the constants collapse into one summand,
/// each dynamic length keeps the local it was bound to.
enum LenTerm {
    Const(i32),
    Local(u32),
}

/// Collapse a run of adjacent appends on one buffer into one
/// `internal_reserve_uninit` and raw writes, sparing each its capacity check.
///
/// A source may be the buffer itself (`buf.push_str(&buf)`), so a run-time
/// length is read at the start of its own group: hoisting it over an earlier
/// write in the same run would measure a buffer the run itself grew.
pub(super) struct AppendFuseRule {
    push_str_ids: IndexSet<FuncId>,
    push_ascii_id: Option<FuncId>,
    ids: FusedIds,
}

impl AppendFuseRule {
    /// `None` unless every primitive the fused form is written with resolved.
    pub(super) fn new(ctx: &Ctx) -> Option<Self> {
        Some(Self {
            push_str_ids: ctx.push_str_ids.clone(),
            push_ascii_id: ctx.push_ascii_id,
            ids: ctx.fused?,
        })
    }

    /// The append `stmt` performs, with the buffer it appends to.
    fn piece_of(&self, body: &Body, stmt: StmtId) -> Option<(ExprId, Piece)> {
        let StmtKind::Expr(Operand::Expr(expr_id)) = body.stmts[stmt].kind else {
            return None;
        };
        let (receiver, func_id, args) = body.exprs[expr_id].kind.as_method_call()?;
        let recv = receiver.as_expr()?;
        if !is_duplicable_receiver(body, recv) {
            return None;
        }
        let [arg] = args else {
            return None;
        };
        if Some(func_id) == self.push_ascii_id {
            let byte = u8::try_from(body.operand_const_int(arg.expr)?).ok()?;
            return Some((recv, Piece::Byte(byte)));
        }
        if !self.push_str_ids.contains(&func_id) {
            return None;
        }
        let arg = arg.expr.as_expr()?;
        // A literal argument keeps its byte length, so it does not open a group
        // — and fusing it leaves the literal's `repr` as the bare packed array
        // `const_object_globalization` hoists into a module global. One byte is
        // stored rather than copied out of that global.
        let const_len = match const_str_bytes(body, arg) {
            Some(&[byte]) => return Some((recv, Piece::Byte(byte))),
            Some(bytes) => Some(i32::try_from(bytes.len()).ok()?),
            None if is_duplicable_receiver(body, arg) => None,
            None => return None,
        };
        Some((recv, Piece::Str { arg, const_len }))
    }

    /// Build the fused statements for `run`, all appending to `recv`.
    fn emit(
        &self,
        engine: &mut Engine,
        recv: ExprId,
        run: Vec<Piece>,
        origin: Origin,
    ) -> Vec<StmtId> {
        let span = origin.span;
        let mut stmts = Vec::with_capacity(run.len() + 2);
        let mut terms: Vec<LenTerm> = Vec::with_capacity(run.len());
        for piece in &run {
            terms.push(match piece {
                Piece::Byte(_) => LenTerm::Const(1),
                Piece::Str {
                    const_len: Some(n), ..
                } => LenTerm::Const(*n),
                Piece::Str { arg, .. } => {
                    LenTerm::Local(self.bind_len(engine, *arg, origin, &mut stmts))
                }
            });
        }

        let total = self.sum_expr(engine, &terms, span);
        let at = engine.alloc_minted_local("fuse_at", TypeTable::I32, /* is_mut */ false);
        let reserve = self.call(
            engine,
            self.ids.reserve_uninit,
            recv,
            true,
            vec![total],
            TypeTable::I32,
            origin,
        );
        stmts.push(let_stmt(engine, at, TypeTable::I32, reserve, span));

        for (i, piece) in run.iter().enumerate() {
            let offset = self.offset_expr(engine, at, &terms[..i], span);
            match piece {
                Piece::Byte(byte) => {
                    let value = engine.const_operand(
                        ValueKind::Int(u64::from(*byte), TypeTable::U8),
                        TypeTable::U8,
                    );
                    let call = self.call(
                        engine,
                        self.ids.set_byte,
                        recv,
                        true,
                        vec![offset, value],
                        TypeTable::UNIT,
                        origin,
                    );
                    stmts.push(engine.alloc_stmt(StmtKind::Expr(call), span));
                }
                Piece::Str { arg, .. } => {
                    let len = self.term_operand(engine, &terms[i], span);
                    let source = Operand::Expr(engine.clone_expr(*arg));
                    let call = self.call(
                        engine,
                        self.ids.write_str_at,
                        recv,
                        true,
                        vec![offset, source, len],
                        TypeTable::UNIT,
                        origin,
                    );
                    stmts.push(engine.alloc_stmt(StmtKind::Expr(call), span));
                }
            }
        }
        stmts
    }

    /// Bind `arg.len()` to a fresh local, read before the reservation runs.
    fn bind_len(
        &self,
        engine: &mut Engine,
        arg: ExprId,
        at: Origin,
        stmts: &mut Vec<StmtId>,
    ) -> u32 {
        let local = engine.alloc_minted_local("fuse_len", TypeTable::I32, /* is_mut */ false);
        let source = engine.clone_expr(arg);
        let call = engine.alloc_expr(
            ExprKind::method_call(self.ids.len, Operand::Expr(source), false, vec![])
                .under(at.ceiling),
            TypeTable::I32,
            at.span,
        );
        stmts.push(let_stmt(
            engine,
            local,
            TypeTable::I32,
            Operand::Expr(call),
            at.span,
        ));
        local
    }

    /// `Σ terms`, with the constant terms collapsed into one summand. A zero
    /// constant is dropped rather than added, so an offset built only from
    /// run-time lengths reads as those lengths.
    fn sum_expr(&self, engine: &mut Engine, terms: &[LenTerm], span: Span) -> Operand {
        let constant: i32 = terms
            .iter()
            .filter_map(|t| match t {
                LenTerm::Const(n) => Some(*n),
                LenTerm::Local(_) => None,
            })
            .sum();
        let locals: Vec<u32> = terms
            .iter()
            .filter_map(|t| match t {
                LenTerm::Local(local) => Some(*local),
                LenTerm::Const(_) => None,
            })
            .collect();
        let mut acc = (constant != 0 || locals.is_empty()).then(|| {
            engine.const_operand(
                ValueKind::Int(i64::from(constant) as u64, TypeTable::I32),
                TypeTable::I32,
            )
        });
        for local in locals {
            let rhs = local_operand(engine, local, span);
            acc = Some(match acc {
                Some(left) => Operand::Expr(engine.alloc_expr(
                    ExprKind::Binary {
                        left,
                        op: NirBinaryOp::Add,
                        right: rhs,
                    },
                    TypeTable::I32,
                    span,
                )),
                None => rhs,
            });
        }
        acc.expect("a constant summand stands in for an empty term list")
    }

    /// The write offset after `before` — the reservation's start plus the
    /// lengths of the pieces already written.
    fn offset_expr(&self, engine: &mut Engine, at: u32, before: &[LenTerm], span: Span) -> Operand {
        let start = local_operand(engine, at, span);
        if before.is_empty() {
            return start;
        }
        let rest = self.sum_expr(engine, before, span);
        Operand::Expr(engine.alloc_expr(
            ExprKind::Binary {
                left: start,
                op: NirBinaryOp::Add,
                right: rest,
            },
            TypeTable::I32,
            span,
        ))
    }

    /// One length term as an operand.
    fn term_operand(&self, engine: &mut Engine, term: &LenTerm, span: Span) -> Operand {
        match term {
            LenTerm::Const(n) => engine.const_operand(
                ValueKind::Int(i64::from(*n) as u64, TypeTable::I32),
                TypeTable::I32,
            ),
            LenTerm::Local(local) => local_operand(engine, *local, span),
        }
    }

    /// A method call on a fresh clone of `recv`.
    fn call(
        &self,
        engine: &mut Engine,
        func_id: FuncId,
        recv: ExprId,
        receiver_is_mut: bool,
        args: Vec<Operand>,
        type_id: tir::TypeId,
        at: Origin,
    ) -> Operand {
        let receiver = engine.clone_expr(recv);
        let args = args
            .into_iter()
            .map(|expr| ArenaCallArg {
                expr,
                is_mut: false,
            })
            .collect();
        Operand::Expr(
            engine.alloc_expr(
                ExprKind::method_call(func_id, Operand::Expr(receiver), receiver_is_mut, args)
                    .under(at.ceiling),
                type_id,
                at.span,
            ),
        )
    }
}

impl Rule for AppendFuseRule {
    fn apply_block(&self, engine: &mut Engine, id: BlockId) -> bool {
        let stmts = engine.body.blocks[id].stmts.clone();
        let mut out: Vec<StmtId> = Vec::with_capacity(stmts.len());
        let mut changed = false;
        let mut i = 0;
        while i < stmts.len() {
            let Some((recv, piece)) = self.piece_of(&*engine.body, stmts[i]) else {
                out.push(stmts[i]);
                i += 1;
                continue;
            };
            let mut run = vec![(stmts[i], piece)];
            let mut j = i + 1;
            while run.len() < MAX_FUSED_PIECES && j < stmts.len() {
                match self.piece_of(&*engine.body, stmts[j]) {
                    Some((next_recv, next)) if same_place(&*engine.body, recv, next_recv) => {
                        run.push((stmts[j], next));
                        j += 1;
                    }
                    Some(_) | None => break,
                }
            }
            for group in groups(run) {
                if group.len() < 2 {
                    out.extend(group.into_iter().map(|(stmt, _)| stmt));
                    continue;
                }
                let at = Origin {
                    span: engine.body.stmts[group[0].0].span,
                    // The appends run together, so each one's ceiling bounds them all.
                    ceiling: group
                        .iter()
                        .map(|&(stmt, _)| append_ceiling(engine.body, stmt))
                        .min()
                        .expect("a fused group holds two appends"),
                };
                let group = group.into_iter().map(|(_, piece)| piece).collect();
                out.extend(self.emit(engine, recv, group, at));
                changed = true;
            }
            i = j;
        }
        if changed {
            engine.set_block_stmts(id, out);
        }
        changed
    }
}

/// The ceiling of the append call `stmt` makes.
fn append_ceiling(body: &Body, stmt: StmtId) -> Heat {
    let StmtKind::Expr(Operand::Expr(call)) = body.stmts[stmt].kind else {
        unreachable!("an append is a call statement");
    };
    body.exprs[call].kind.ceiling()
}

/// Where a fused run's statements go, and the ceiling its calls take.
#[derive(Clone, Copy)]
struct Origin {
    span: Span,
    ceiling: Heat,
}

/// Split a run into groups one reservation each can cover. A piece whose
/// length is only known at run time opens a group, so its length is read
/// before any of that group's writes and after every earlier one.
fn groups(run: Vec<(StmtId, Piece)>) -> Vec<Vec<(StmtId, Piece)>> {
    let mut out: Vec<Vec<(StmtId, Piece)>> = Vec::new();
    for item in run {
        let opens = matches!(
            item.1,
            Piece::Str {
                const_len: None,
                ..
            }
        );
        match out.last_mut() {
            Some(group) if !opens => group.push(item),
            Some(_) | None => out.push(vec![item]),
        }
    }
    out
}

/// A `Let` binding `local` to `value`.
fn let_stmt(
    engine: &mut Engine,
    local: u32,
    type_id: tir::TypeId,
    value: Operand,
    span: Span,
) -> StmtId {
    let name = engine.local_name(local);
    engine.alloc_stmt(
        StmtKind::Let {
            name,
            local_index: local,
            is_mut: false,
            type_id,
            value: Some(value),
            skip_value_copy: true,
        },
        span,
    )
}

fn local_operand(engine: &mut Engine, local: u32, span: Span) -> Operand {
    let name = engine.local_name(local);
    Operand::Expr(engine.alloc_expr(ExprKind::Local { index: local, name }, TypeTable::I32, span))
}

/// The bytes of a string literal argument, bare or behind one `Ref`, or `None`
/// when the argument is not one.
fn const_str_bytes(body: &Body, arg: ExprId) -> Option<&[u8]> {
    let literal = match &body.exprs[arg].kind {
        ExprKind::Unary {
            op: NirUnaryOp::Ref,
            expr: inner,
        } => inner.as_expr()?,
        _ => arg,
    };
    let ExprKind::StructLiteral { fields, .. } = &body.exprs[literal].kind else {
        return None;
    };
    let field = |which: SeqField| {
        fields
            .iter()
            .find(|f| f.name == which.field_name())
            .map(|f| f.value)
    };
    let repr = field(SeqField::Backing)?;
    let ExprKind::PackedArray(data) = &body.exprs[repr.as_expr()?].kind else {
        return None;
    };
    let bytes = data.as_bytes()?;
    let len = field(SeqField::Len)
        .and_then(|op| body.operand_const_int(op))
        .expect("a packed-array literal carries a constant length");
    assert_eq!(
        usize::try_from(len).ok(),
        Some(bytes.len()),
        "[NIR] string_push: literal length disagrees with its backing array"
    );
    Some(bytes)
}

/// Whether two duplicable receiver expressions name the same place.
fn same_place(body: &Body, a: ExprId, b: ExprId) -> bool {
    match (&body.exprs[a].kind, &body.exprs[b].kind) {
        (ExprKind::Local { index: x, .. }, ExprKind::Local { index: y, .. }) => x == y,
        (
            ExprKind::GlobalVarGet {
                module_source: ms_a,
                name: na,
            },
            ExprKind::GlobalVarGet {
                module_source: ms_b,
                name: nb,
            },
        ) => ms_a == ms_b && na == nb,
        (
            ExprKind::FieldAccess {
                expr: ia,
                field_index: fa,
                ..
            },
            ExprKind::FieldAccess {
                expr: ib,
                field_index: fb,
                ..
            },
        ) => fa == fb && same_operand(body, *ia, *ib),
        (ExprKind::Unary { op: oa, expr: ia }, ExprKind::Unary { op: ob, expr: ib }) => {
            oa == ob && same_operand(body, *ia, *ib)
        }
        _ => false,
    }
}

/// [`same_place`] for the operand a place expression is built over. A promoted
/// operand has no place to compare, so it never matches.
fn same_operand(body: &Body, a: Operand, b: Operand) -> bool {
    match (a.as_expr(), b.as_expr()) {
        (Some(x), Some(y)) => same_place(body, x, y),
        _ => false,
    }
}
