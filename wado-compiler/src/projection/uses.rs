//! Runs the finish of each framed projection once the use of its call ends.
//!
//! A use runs from the call, out through the steps and borrows taken of the
//! place it lends, to what reads the place or takes the borrow. A read copies
//! the value out before the projection finishes.

use std::cell::RefCell;

use super::{CheckedIndex, Framed, FramedIndex, bind_local};
use crate::call_args::CallArgs;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::{Bail, ErrorSink};
use crate::lower::plan::value_copy::reach::ClosureCaptures;
use crate::lower::plan::value_copy::retention::RefCarrying;
use crate::name::{FunctionId, minted_name};
use crate::synthesis::affine_drop::dropped_local;
use crate::synthesis::common::{assign, ref_expr};
use crate::tir::{
    CallArg, FrameLocals, LetStorage, TirBlock, TirExpr, TirExprKind, TirFunction, TirMatchArm,
    TirPattern, TirStmt, TirStmtKind, TirUnaryOp, TypeId, field_access, hoist_block,
};
use crate::tir_place::{Step, is_literal, past_reinterprets, step, take_reborrowed};
use crate::tir_visitor::TirMutVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;

/// The calls that return a frame.
#[derive(Clone, Copy)]
pub(super) struct FramedCalls<'a> {
    pub(super) framed: &'a FramedIndex,
    pub(super) checked: &'a CheckedIndex,
    /// What a `fn` value may hold.
    pub(super) captures: &'a ClosureCaptures,
}

impl<'a> FramedCalls<'a> {
    /// The projection a call of `function` runs, where it returns a frame.
    fn get(self, function: &FunctionId) -> Option<&'a Framed> {
        self.framed
            .get(self.checked.get(function).unwrap_or(function))
    }
}

pub(super) fn finish_uses(
    function: &mut TirFunction,
    framed: FramedCalls<'_>,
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
        declared: IndexSet::default(),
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
    /// How many locals were declared by the time it opened.
    declared: usize,
    /// Whether its finish has run on the way to the statement at hand.
    finished: bool,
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
    framed: FramedCalls<'a>,
    table: &'a RefCell<TypeTable>,
    locals: FrameLocals<'l>,
    address_taken: &'l mut IndexSet<u32>,
    /// Outermost first.
    open: Vec<Open<'a>>,
    /// The locals declared so far, but for the parameters.
    declared: IndexSet<u32>,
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
    fn visit_pattern(&mut self, pattern: &mut TirPattern) {
        (self.declared).extend(pattern.declared_local().map(|(local, _)| local));
        self.walk_pattern(pattern);
    }
}

impl Uses<'_, '_> {
    /// `expr` as an operand: a value read, which ends its uses, or a borrow,
    /// which leaves them open for what takes it.
    fn value(&mut self, expr: &mut TirExpr) {
        let outer = self.open.len();
        self.place(expr);
        if self.open.len() > outer && !self.is_borrow(expr, outer) {
            self.close(expr, outer);
        }
    }

    /// Whether `expr` hands on a reference into a place lent past the first
    /// `outer`, rather than reads a value out of one.
    fn is_borrow(&self, expr: &TirExpr, outer: usize) -> bool {
        is_handed_on(expr) && self.may_borrow(expr.type_id, outer)
    }

    /// Whether a value of `type_id` may hold a reference into a place lent past
    /// the first `outer`. One that is a reference is taken to.
    fn may_borrow(&self, type_id: TypeId, outer: usize) -> bool {
        let table = self.table.borrow();
        if table.is_reference(type_id) {
            return true;
        }
        let carrying = RefCarrying::new(&table, self.framed.captures);
        self.open[outer..].iter().any(|open| {
            let place = (table.referent(open.framed.lent)).expect("a projection lends a reference");
            carrying.holds_a_borrow_of(type_id, place)
        })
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
            } => {
                let outer = self.open.len();
                self.place(base);
                // The block reading the frame hands the reference on as it is.
                if self.open.len() > outer
                    && let Some(lent) = take_reborrowed(expr)
                {
                    expr.rewrite(lent);
                }
            }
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
                    declared: IndexSet::default(),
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
                    self.lay_ahead(target, &mut ahead);
                    *expr = hoist_block(expr.take(), ahead);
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
            declared: self.declared.len(),
            finished: false,
        };
        let lent = field_access(open.frame(span), 0, framed.lent, span, &self.table.borrow());
        let stmts = vec![
            bind_local(local, open.name.clone(), call, false, LetStorage::Taken),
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
            self.refuse_kept(expr, outer);
            self.close(expr, outer);
        }
    }

    /// Refuse `expr`, a borrow a projection past the first `outer` lent, which
    /// would outlive the use: a write through it would be lost, and a read
    /// would see what the rest of the projection left.
    fn refuse_kept(&mut self, expr: &TirExpr, outer: usize) {
        if self.is_borrow(expr, outer) {
            self.kept.get_or_insert(expr.span);
        }
    }

    /// End the uses opened past the first `outer` once `expr` has its value.
    fn close(&mut self, expr: &mut TirExpr, outer: usize) {
        let (type_id, span) = (expr.type_id, expr.span);
        let mut stmts = Vec::new();
        self.close_tail(expr.take(), outer, &mut stmts);
        self.end(outer, &mut stmts, 0);
        *expr = TirExpr::new(
            TirExprKind::Block(TirBlock::new(stmts, span)),
            type_id,
            span,
        );
    }

    /// Append `value` to `stmts` as the value of the block they are, read
    /// ahead of the finishes past the first `outer`.
    fn close_tail(&mut self, mut value: TirExpr, outer: usize, stmts: &mut Vec<TirStmt>) {
        let span = value.span;
        let tail = |value| TirStmt::new(TirStmtKind::Expr(value), span);
        if value.type_id == TypeTable::NEVER {
            stmts.push(tail(value));
        } else if value.type_id == TypeTable::UNIT {
            self.lay_ahead(&mut value, stmts);
            stmts.push(tail(value));
            stmts.extend(self.finishes(outer, span));
        } else {
            let read = self.hold(value, stmts);
            stmts.extend(self.finishes(outer, span));
            stmts.push(tail(read));
        }
    }

    /// End the uses past the first `outer`, whose finishes stand in
    /// `stmts[from..]`. A frame is declared where its finish can read it, so
    /// one bound in a block deeper than that is declared ahead and assigned
    /// there.
    fn end(&mut self, outer: usize, stmts: &mut Vec<TirStmt>, from: usize) {
        let mut nested: IndexMap<u32, Open<'_>> = self
            .open
            .drain(outer..)
            .map(|open| (open.local, open))
            .collect();
        for stmt in &stmts[from..] {
            if let TirStmtKind::Let { local_index, .. } = &stmt.kind {
                nested.shift_remove(local_index);
            }
        }
        if nested.is_empty() {
            return;
        }
        let mut assigned = AssignFrames(&nested);
        for stmt in &mut stmts[from..] {
            assigned.visit_stmt(stmt);
        }
        for &local in nested.keys() {
            self.locals.make_mut(local);
        }
        let span = stmts[from].span;
        let declared = nested.into_values().map(|open| {
            TirStmt::new(
                TirStmtKind::Let {
                    name: open.name,
                    local_index: open.local,
                    is_mut: true,
                    type_id: open.framed.frame,
                    value: None,
                    storage: LetStorage::Taken,
                },
                span,
            )
        });
        stmts.splice(from..from, declared);
    }

    /// Move to `ahead` the statements of the blocks `expr` evaluates before
    /// anything they could change. Answers whether `expr` is left with nothing
    /// a later statement could change either.
    fn lay_ahead(&self, expr: &mut TirExpr, ahead: &mut Vec<TirStmt>) -> bool {
        match &mut expr.kind {
            TirExprKind::Local { index, .. } => !self.locals.is_mut(*index),
            TirExprKind::FieldAccess { expr: base, .. } => {
                let settled = self.lay_ahead(base, ahead);
                settled && !self.table.borrow().names_elsewhere(base.type_id)
            }
            TirExprKind::Reinterpret { expr: base } => self.lay_ahead(base, ahead),
            TirExprKind::VariantPayload { expr: base, .. }
            | TirExprKind::Unary { expr: base, .. }
            | TirExprKind::Binary { left: base, .. }
            | TirExprKind::Match { expr: base, .. } => {
                self.lay_ahead(base, ahead);
                false
            }
            TirExprKind::Index { expr: base, index } => {
                if self.lay_ahead(base, ahead) {
                    self.lay_ahead(index, ahead);
                }
                false
            }
            TirExprKind::Call { args, .. } => {
                for arg in args {
                    if !self.lay_ahead(&mut arg.expr, ahead) {
                        break;
                    }
                }
                false
            }
            TirExprKind::Block(block) => {
                let Some(last) = block.stmts.pop() else {
                    return false;
                };
                match last {
                    TirStmt {
                        kind: TirStmtKind::Expr(tail),
                        ..
                    } => {
                        ahead.append(&mut block.stmts);
                        *expr = tail;
                        self.lay_ahead(expr, ahead)
                    }
                    last => {
                        block.stmts.push(last);
                        false
                    }
                }
            }
            _ => is_literal(expr),
        }
    }

    /// Bind `value` to a local ahead of the finishes, and answer a read of it.
    fn hold(&mut self, mut value: TirExpr, stmts: &mut Vec<TirStmt>) -> TirExpr {
        self.lay_ahead(&mut value, stmts);
        let (type_id, span) = (value.type_id, value.span);
        let local = self.locals.next_index();
        let name = minted_name("lent_value", local);
        self.locals.alloc(name.clone(), type_id, false);
        let held = bind_local(local, name.clone(), value, false, LetStorage::Planned);
        stmts.push(held);
        local_at(local, name, type_id, span)
    }

    /// Finish ahead of the drop of `local` each projection opened since `local`
    /// was declared: one may be lent it, and was lent nothing declared later.
    fn finish_before_drop(&mut self, local: u32, span: Span, out: &mut Vec<TirStmt>) {
        let since = self.declared.get_index_of(&local);
        let outer = (self.open).partition_point(|open| since.is_some_and(|at| open.declared <= at));
        out.extend(self.finishes(outer, span));
        for open in &mut self.open[outer..] {
            open.finished = true;
        }
    }

    /// The calls finishing the projections past the first `outer` not finished
    /// yet, the last opened first.
    fn finishes(&mut self, outer: usize, span: Span) -> Vec<TirStmt> {
        let mut finishes = Vec::new();
        for open in self.open[outer..]
            .iter()
            .rev()
            .filter(|open| !open.finished)
        {
            self.address_taken.insert(open.local);
            let frame_ref = self.table.borrow_mut().make_ref(open.framed.frame);
            let frame = ref_expr(open.frame(span), frame_ref, span);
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
        let finished: Vec<bool> = self.open.iter().map(|open| open.finished).collect();
        self.block_stmts(block, tail);
        for (open, finished) in self.open.iter_mut().zip(finished) {
            open.finished = finished;
        }
    }

    fn block_stmts(&mut self, block: &mut TirBlock, tail: Tail) {
        let outer = self.open.len();
        let stmts = std::mem::take(&mut block.stmts);
        let last = stmts.len().checked_sub(1);
        for (at, stmt) in stmts.into_iter().enumerate() {
            self.stmt(stmt, (Some(at) == last).then_some(tail), &mut block.stmts);
        }
        if self.open.len() == outer || tail == Tail::Lends {
            return;
        }
        match block.stmts.pop() {
            Some(TirStmt {
                kind: TirStmtKind::Expr(value),
                ..
            }) => self.close_tail(value, outer, &mut block.stmts),
            last => {
                let leaves = matches!(
                    last.as_ref().map(|stmt| &stmt.kind),
                    Some(
                        TirStmtKind::Return { .. }
                            | TirStmtKind::Break { .. }
                            | TirStmtKind::Continue
                    )
                );
                block.stmts.extend(last);
                if !leaves {
                    block.stmts.extend(self.finishes(outer, block.span));
                }
            }
        }
        self.end(outer, &mut block.stmts, 0);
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
        let from = out.len();
        let span = stmt.span;
        if let Some(local) = dropped_local(&stmt) {
            self.finish_before_drop(local, span, out);
        }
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
                        TirExprKind::Assign { value, .. } if is_handed_on(value) => {
                            Some((value.type_id, value.span))
                        }
                        _ => None,
                    };
                    self.place(expr);
                    if self.open.len() > outer {
                        self.lay_ahead(expr, out);
                        if let Some((type_id, borrow)) = stored
                            && self.may_borrow(type_id, outer)
                        {
                            if !stmt.written {
                                out.push(stmt);
                                return;
                            }
                            self.kept.get_or_insert(borrow);
                        }
                    }
                }
            },
            // A desugaring's temporary, here and above, stands for the borrow
            // in the statements after it.
            TirStmtKind::Let {
<<<<<<< HEAD
                value: Some(value),
                local_index,
                ..
            } if stmt.source.is_none() => {
||||||| f216053bd991
                value: Some(value), ..
            } if stmt.source.is_none() => {
=======
                value: Some(value), ..
            } if !stmt.written => {
>>>>>>> origin/main
                self.value(value);
                self.declared.insert(*local_index);
                if self.open.len() > outer {
                    self.lay_ahead(value, out);
                }
                out.push(stmt);
                return;
            }
            TirStmtKind::Let {
                value, local_index, ..
            } => {
                if let Some(value) = value {
                    self.place(value);
                    if self.open.len() > outer {
                        self.refuse_kept(value, outer);
                        self.lay_ahead(value, out);
                    }
                }
                self.declared.insert(*local_index);
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                self.place(value);
                if self.open.len() > outer {
                    self.lay_ahead(value, out);
                }
                self.visit_pattern(pattern);
            }
            TirStmtKind::Yield { value, .. } => {
                self.place(value);
                if self.open.len() > outer {
                    self.lay_ahead(value, out);
                }
            }
            TirStmtKind::TaskReturn { value } => self.value(value),
            TirStmtKind::Return { value } => {
                self.leave(value, 0, span, out);
                out.push(stmt);
                self.end(outer, out, from);
                return;
            }
            TirStmtKind::Break { label, value } => {
                let around = self.open_around(|target| target.label == *label);
                self.leave(value, around, span, out);
                out.push(stmt);
                self.end(outer, out, from);
                return;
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
            TirStmtKind::WalkLoop { .. } | TirStmtKind::LeaveWalk { .. } => {
                unreachable!("`walk` runs before this phase")
            }
        }
        out.push(stmt);
        out.extend(self.finishes(outer, span));
        self.end(outer, out, from);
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
                self.refuse_kept(value, outer);
            }
        }
        if self.open.len() == around {
            return;
        }
        if let Some(value) = value
            && value.type_id != TypeTable::NEVER
        {
            let mut read = value.take();
            *value = if read.type_id == TypeTable::UNIT {
                self.lay_ahead(&mut read, out);
                out.push(TirStmt::new(TirStmtKind::Expr(read), span));
                TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, span)
            } else {
                self.hold(read, out)
            };
        }
        out.extend(self.finishes(around, span));
    }
}

impl Open<'_> {
    fn frame(&self, span: Span) -> TirExpr {
        local_at(self.local, self.name.clone(), self.framed.frame, span)
    }
}

/// Assigns each of these frames, declared ahead, where its `let` bound it.
struct AssignFrames<'a>(&'a IndexMap<u32, Open<'a>>);

impl TirMutVisitor for AssignFrames<'_> {
    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        self.walk_stmt(stmt);
        if let TirStmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &mut stmt.kind
            && let Some(open) = self.0.get(local_index)
        {
            let frame = open.frame(stmt.span);
            stmt.kind = TirStmtKind::Expr(assign(frame, value.take()));
        }
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) {
        // A closure's body numbers its locals apart.
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
        }
    }
}

/// Whether `expr` hands on a value it was given or made, rather than reads one
/// out of a place.
fn is_handed_on(expr: &TirExpr) -> bool {
    matches!(
        step(past_reinterprets(expr)),
        None | Some((Step::Ref | Step::MutRef, _))
    )
}

fn local_at(index: u32, name: String, type_id: TypeId, span: Span) -> TirExpr {
    TirExpr::new(TirExprKind::Local { index, name }, type_id, span)
}
