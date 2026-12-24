//! Runs the finish of each framed projection once the use of its call ends.
//!
//! A use runs from the call, out through the steps and borrows taken of the
//! place it lends, to what reads the place or takes the borrow. A read copies
//! the value out before the projection finishes.

use std::cell::RefCell;

use super::{Framed, FramedIndex, LENT_FIELD};
use crate::call_args::CallArgs;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::IndexSet;
use crate::logger::{Bail, ErrorSink};
use crate::name::minted_name;
use crate::synthesis::common::mut_ref_expr;
use crate::tir::{
    CallArg, FrameLocals, LetStorage, TirBlock, TirExpr, TirExprKind, TirFunction, TirMatchArm,
    TirStmt, TirStmtKind, TirUnaryOp, TypeId, field_access,
};
use crate::tir_place::{Step, past_reinterprets, step, step_mut};
use crate::tir_visitor::TirMutVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;

pub(super) fn finish_uses(
    function: &mut TirFunction,
    framed: &FramedIndex,
    table: &RefCell<TypeTable>,
    errors: &dyn ErrorSink,
) -> Result<(), Bail> {
    let Some(mut body) = function.body.take() else {
        return Ok(());
    };
    let mut uses = Uses {
        framed,
        table,
        locals: FrameLocals::Function {
            locals: &mut function.locals,
            local_count: &mut function.local_count,
        },
        address_taken: &mut function.address_taken_locals,
        open: Vec::new(),
        targets: Vec::new(),
        kept: None,
    };
    uses.block(&mut body, Tail::Sealed);
    let kept = uses.kept;
    function.body = Some(body);
    let Some(span) = kept else {
        return Ok(());
    };
    Err(errors.fatal_in(
        &function.module_source,
        Diagnostic {
            severity: Severity::Error,
            code: Code::ProjectionInvalid,
            message: "this borrow ends with the statement that takes it: the projection \
                      lending it has work left past its `yield`. Lend it where it is used"
                .to_string(),
            span: Some(DiagnosticSpan::from_span(&span, None)),
        },
    ))
}

/// A projection whose place is in use.
struct Open<'a> {
    framed: &'a Framed,
    /// The local holding its frame.
    local: u32,
    name: String,
}

/// What a `break` or a `continue` leaves, and how many projections were open
/// around it.
struct Target {
    /// `None` for a loop.
    label: Option<String>,
    open: usize,
}

/// What the value of a block's last statement may lend.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The place a projection lends, which what holds the block then uses.
    Lends,
    /// Nothing: the block may not run, or its value is dropped.
    Sealed,
}

struct Uses<'a, 'l> {
    framed: &'a FramedIndex,
    table: &'a RefCell<TypeTable>,
    locals: FrameLocals<'l>,
    address_taken: &'l mut IndexSet<u32>,
    /// Outermost first.
    open: Vec<Open<'a>>,
    targets: Vec<Target>,
    /// The first borrow kept past the use that lent it.
    kept: Option<Span>,
}

impl TirMutVisitor for Uses<'_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.value(expr);
    }
    fn visit_block(&mut self, block: &mut TirBlock) {
        self.block(block, Tail::Sealed);
    }
}

impl Uses<'_, '_> {
    /// `expr` as an operand: a value read, which ends its uses, or a borrow,
    /// which leaves them open for what takes it.
    fn value(&mut self, expr: &mut TirExpr) {
        let outer = self.open.len();
        self.place(expr);
        if self.open.len() > outer && !self.is_borrow(expr) {
            self.close(expr, outer);
        }
    }

    /// Whether `expr` hands on a reference taken of a place, rather than reads
    /// a value out of one.
    fn is_borrow(&self, expr: &TirExpr) -> bool {
        self.table.borrow().is_spelled_reference(expr.type_id)
            && matches!(
                step(past_reinterprets(expr)),
                None | Some((Step::Ref | Step::MutRef, _))
            )
    }

    /// Walk `expr`, leaving open the projections whose places it reaches.
    fn place(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::FieldAccess { expr: base, .. }
            | TirExprKind::VariantPayload { expr: base, .. }
            | TirExprKind::Reinterpret { expr: base }
            | TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef | TirUnaryOp::Deref,
                expr: base,
            } => self.place(base),
            TirExprKind::Index { expr: base, index } => {
                self.place(base);
                self.value(index);
            }
            TirExprKind::Block(block) => self.block(block, Tail::Lends),
            TirExprKind::LabeledBlock { label, block, .. } => {
                self.target(Some(label.clone()), block);
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.place(scrutinee);
                for arm in arms {
                    let TirMatchArm {
                        pattern,
                        guard,
                        body,
                        ..
                    } = arm;
                    self.visit_pattern(pattern);
                    if let Some(guard) = guard {
                        self.value(guard);
                    }
                    self.sealed(body);
                }
            }
            TirExprKind::Closure {
                params,
                body,
                address_taken_locals,
                body_locals,
                ..
            } => {
                let mut inner = Uses {
                    framed: self.framed,
                    table: self.table,
                    locals: FrameLocals::Closure {
                        params,
                        body_locals,
                    },
                    address_taken: address_taken_locals,
                    open: Vec::new(),
                    targets: Vec::new(),
                    kept: None,
                };
                inner.sealed(body);
                self.kept = self.kept.or(inner.kept);
            }
            TirExprKind::Assign { target, value } => {
                let outer = self.open.len();
                self.place(target);
                self.value(value);
                if self.open.len() > outer {
                    let mut ahead = Vec::new();
                    lay_blocks_ahead(target, &mut ahead);
                    let (type_id, span) = (expr.type_id, expr.span);
                    ahead.push(TirStmt::new(TirStmtKind::Expr(expr.take()), span));
                    let kind = TirExprKind::Block(TirBlock::new(ahead, span));
                    *expr = TirExpr::new(kind, type_id, span);
                }
            }
            TirExprKind::Call { .. } => {
                self.walk_expr(expr);
                self.open_call(expr);
            }
            _ => self.walk_expr(expr),
        }
    }

    /// Where `expr` calls a framed projection, open it and leave the reference
    /// it lends.
    fn open_call(&mut self, expr: &mut TirExpr) {
        let TirExprKind::Call { func, .. } = &expr.kind else {
            unreachable!("asked of a call")
        };
        let Some(framed) = self.framed.get(&func.function_id()) else {
            return;
        };
        let span = expr.span;
        let mut call = expr.take();
        call.type_id = framed.frame;
        let local = self.locals.next_index();
        let name = minted_name("lend", local);
        self.locals.alloc(name.clone(), framed.frame, false);
        let open = Open {
            framed,
            local,
            name,
        };
        let lent = field_access(
            open.frame(span),
            0,
            LENT_FIELD,
            framed.lent,
            span,
            &self.table.borrow(),
        );
        let stmts = vec![
            hold(local, open.name.clone(), call, LetStorage::Taken),
            TirStmt::new(TirStmtKind::Expr(lent), span),
        ];
        *expr = TirExpr::new(
            TirExprKind::Block(TirBlock::new(stmts, span)),
            framed.lent,
            span,
        );
        self.open.push(open);
    }

    /// `expr` where what it lends cannot be used past it.
    fn sealed(&mut self, expr: &mut TirExpr) {
        let outer = self.open.len();
        self.value(expr);
        if self.open.len() > outer {
            self.refuse_kept(expr);
            self.close(expr, outer);
        }
    }

    /// Refuse `expr`, a borrow some open projection lent, which would outlive
    /// the use: a write through it would be lost, and a read would see what
    /// the rest of the projection left.
    fn refuse_kept(&mut self, expr: &TirExpr) {
        if self.is_borrow(expr) {
            self.kept.get_or_insert(expr.span);
        }
    }

    /// End the uses opened past the first `outer` once `expr` has its value.
    fn close(&mut self, expr: &mut TirExpr, outer: usize) {
        let finishes = self.finishes(outer, expr.span);
        self.open.truncate(outer);
        let (type_id, span) = (expr.type_id, expr.span);
        if type_id == TypeTable::NEVER {
            return;
        }
        let value = expr.take();
        let mut stmts = Vec::new();
        if type_id == TypeTable::UNIT {
            stmts.push(TirStmt::new(TirStmtKind::Expr(value), span));
            stmts.extend(finishes);
        } else {
            let read = self.hold(value, &mut stmts);
            stmts.extend(finishes);
            stmts.push(TirStmt::new(TirStmtKind::Expr(read), span));
        }
        *expr = TirExpr::new(
            TirExprKind::Block(TirBlock::new(stmts, span)),
            type_id,
            span,
        );
    }

    /// Bind `value` to a local ahead of the finishes, and answer a read of it.
    fn hold(&mut self, value: TirExpr, stmts: &mut Vec<TirStmt>) -> TirExpr {
        let (type_id, span) = (value.type_id, value.span);
        let local = self.locals.next_index();
        let name = minted_name("lent_value", local);
        self.locals.alloc(name.clone(), type_id, false);
        stmts.push(hold(local, name.clone(), value, LetStorage::Planned));
        local_at(local, name, type_id, span)
    }

    /// The calls finishing the projections past the first `outer`, the last
    /// opened first.
    fn finishes(&mut self, outer: usize, span: Span) -> Vec<TirStmt> {
        let mut finishes = Vec::new();
        for open in self.open[outer..].iter().rev() {
            self.address_taken.insert(open.local);
            let frame_ref = self.table.borrow_mut().make_mut_ref(open.framed.frame);
            let frame = mut_ref_expr(open.frame(span), frame_ref, span);
            let call = TirExpr::new(
                TirExprKind::Call {
                    func: Box::new(open.framed.finish.clone()),
                    type_args: Vec::new(),
                    args: CallArgs::free(vec![CallArg::new(frame, false)]),
                },
                TypeTable::UNIT,
                span,
            );
            finishes.push(TirStmt::new(TirStmtKind::Expr(call), span));
        }
        finishes
    }

    /// Walk `block`, which ends what its own temporaries borrowed, unless its
    /// value lends that on.
    fn block(&mut self, block: &mut TirBlock, tail: Tail) {
        let outer = self.open.len();
        let stmts = std::mem::take(&mut block.stmts);
        let last = stmts.len().checked_sub(1);
        for (at, stmt) in stmts.into_iter().enumerate() {
            self.stmt(stmt, (Some(at) == last).then_some(tail), &mut block.stmts);
        }
        if self.open.len() == outer || tail == Tail::Lends {
            return;
        }
        match block.stmts.last_mut().map(|stmt| &mut stmt.kind) {
            Some(TirStmtKind::Expr(value)) => self.close(value, outer),
            Some(
                TirStmtKind::Return { .. } | TirStmtKind::Break { .. } | TirStmtKind::Continue,
            ) => {
                self.open.truncate(outer);
            }
            _ => {
                let finishes = self.finishes(outer, block.span);
                block.stmts.extend(finishes);
                self.open.truncate(outer);
            }
        }
    }

    /// The body of a loop, or of the block `label` names.
    fn target(&mut self, label: Option<String>, block: &mut TirBlock) {
        self.targets.push(Target {
            label,
            open: self.open.len(),
        });
        self.block(block, Tail::Sealed);
        self.targets.pop();
    }

    /// Append `stmt` to `out`, then the finishes of what it opened. `tail` is
    /// what it may lend as the last statement of its block.
    fn stmt(&mut self, mut stmt: TirStmt, tail: Option<Tail>, out: &mut Vec<TirStmt>) {
        let outer = self.open.len();
        let span = stmt.span;
        match &mut stmt.kind {
            TirStmtKind::Expr(expr) => match tail {
                Some(tail) if !matches!(expr.kind, TirExprKind::Assign { .. }) => {
                    match tail {
                        Tail::Lends => self.value(expr),
                        Tail::Sealed => self.sealed(expr),
                    }
                    out.push(stmt);
                    return;
                }
                _ => {
                    let stored = match &expr.kind {
                        TirExprKind::Assign { value, .. } if self.is_borrow(value) => {
                            Some(value.span)
                        }
                        _ => None,
                    };
                    self.place(expr);
                    if let Some(borrow) = stored
                        && self.open.len() > outer
                    {
                        if stmt.source.is_none() {
                            out.push(stmt);
                            return;
                        }
                        self.kept.get_or_insert(borrow);
                    }
                }
            },
            // A desugaring's temporary, here and above, stands for the borrow
            // in the statements after it.
            TirStmtKind::Let {
                value: Some(value), ..
            } if stmt.source.is_none() => {
                self.value(value);
                out.push(stmt);
                return;
            }
            TirStmtKind::Let { value, .. } => {
                if let Some(value) = value {
                    self.place(value);
                    if self.open.len() > outer {
                        self.refuse_kept(value);
                    }
                }
            }
            TirStmtKind::LetDestructure { value, .. } | TirStmtKind::Yield { value } => {
                self.place(value);
            }
            TirStmtKind::TaskReturn { value } => self.value(value),
            TirStmtKind::Return { value } => {
                self.leave(value, 0, span, out);
                self.open.truncate(outer);
            }
            TirStmtKind::Break { label, value } => {
                let around = self.open_around(|target| target.label == *label);
                self.leave(value, around, span, out);
                self.open.truncate(outer);
            }
            TirStmtKind::Continue => {
                let around = self.open_around(|target| target.label.is_none());
                self.leave(&mut None, around, span, out);
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.value(condition);
                self.block(then_block, Tail::Sealed);
                if let Some(else_block) = else_block {
                    self.block(else_block, Tail::Sealed);
                }
            }
            TirStmtKind::Loop { body } => self.target(None, body),
            TirStmtKind::LabeledBlock { label, block } => self.target(Some(label.clone()), block),
            TirStmtKind::VariadicForOf { .. } => {
                unreachable!("monomorphization expands a walk over a pack")
            }
        }
        out.push(stmt);
        out.extend(self.finishes(outer, span));
        self.open.truncate(outer);
    }

    /// How many projections were open around the target an exit leaves.
    fn open_around(&self, leaves: impl Fn(&Target) -> bool) -> usize {
        self.targets
            .iter()
            .rev()
            .find(|target| leaves(target))
            .expect("an exit names what it leaves")
            .open
    }

    /// Finish every projection past the first `around` ahead of an exit, whose
    /// `value` is read first.
    fn leave(
        &mut self,
        value: &mut Option<TirExpr>,
        around: usize,
        span: Span,
        out: &mut Vec<TirStmt>,
    ) {
        if let Some(value) = value {
            let outer = self.open.len();
            self.place(value);
            if self.open.len() > outer {
                self.refuse_kept(value);
            }
        }
        if self.open.len() == around {
            return;
        }
        if let Some(value) = value
            && value.type_id != TypeTable::NEVER
            && value.type_id != TypeTable::UNIT
        {
            let read = value.take();
            *value = self.hold(read, out);
        }
        out.extend(self.finishes(around, span));
    }
}

impl Open<'_> {
    fn frame(&self, span: Span) -> TirExpr {
        local_at(self.local, self.name.clone(), self.framed.frame, span)
    }
}

/// Move the statements of each block `place` is reached through to `ahead`, so
/// the place is a path of steps again.
fn lay_blocks_ahead(place: &mut TirExpr, ahead: &mut Vec<TirStmt>) {
    if let Some((_, base)) = step_mut(place) {
        lay_blocks_ahead(base, ahead);
        return;
    }
    let TirExprKind::Block(block) = &mut place.kind else {
        return;
    };
    let Some(TirStmt {
        kind: TirStmtKind::Expr(mut tail),
        ..
    }) = block.stmts.pop()
    else {
        unreachable!("a block that is a place ends in one")
    };
    ahead.append(&mut block.stmts);
    lay_blocks_ahead(&mut tail, ahead);
    *place = tail;
}

fn local_at(index: u32, name: String, type_id: TypeId, span: Span) -> TirExpr {
    TirExpr::new(TirExprKind::Local { index, name }, type_id, span)
}

fn hold(local_index: u32, name: String, value: TirExpr, storage: LetStorage) -> TirStmt {
    let (type_id, span) = (value.type_id, value.span);
    TirStmt::new(
        TirStmtKind::Let {
            name,
            local_index,
            is_mut: false,
            type_id,
            value: Some(value),
            storage,
        },
        span,
    )
}
