//! Starts a lend once what stands beside it is evaluated.
//!
//! `f(&mut x.v, x.next())` lends the `v` that `x` holds after `next` ran, and
//! `x.v.n = x.next()` writes to that one, while both compile in the order
//! written. So where an operand may put another value in a place an earlier one
//! lends, or reads what finding that place changes, the operands up to it are
//! bound to locals ahead, the subscripts of the lent places among them, and only
//! the places stay.

use crate::flat_package::FlatPackage;
use crate::name::minted_name;
use crate::tir::{
    FrameLocals, LetStorage, TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt, TirStmtKind,
    TirUnaryOp, hoist_block, walk_loop,
};
use crate::tir_place::{is_literal, past_reinterprets, step};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};
use crate::type_table::TypeTable;

pub fn order_lends(flat: &mut FlatPackage) {
    let table = flat.type_table.borrow();
    for function in &flat.functions {
        let TirFunction {
            body,
            locals,
            local_count,
            ..
        } = &mut *function.borrow_mut();
        if let Some(body) = body {
            let locals = FrameLocals::Function {
                locals,
                local_count,
            };
            Order {
                table: &table,
                locals,
            }
            .visit_block(body);
        }
    }
}

struct Order<'a, 'l> {
    table: &'a TypeTable,
    locals: FrameLocals<'l>,
}

impl TirMutVisitor for Order<'_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Closure {
            params,
            body,
            body_locals,
            ..
        } = &mut expr.kind
        {
            let locals = FrameLocals::Closure {
                params,
                body_locals,
            };
            Order {
                table: self.table,
                locals,
            }
            .visit_expr(body);
            return;
        }
        self.walk_expr(expr);
        let ahead = match &mut expr.kind {
            TirExprKind::Assign { target, value } => self.settle_assignment(target, value),
            _ => arguments_mut(expr).map_or_else(Vec::new, |args| self.settle_arguments(args)),
        };
        *expr = hoist_block(expr.take(), ahead);
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        self.walk_stmt(stmt);
        if let TirStmtKind::WalkLoop { call, lent, body } = &mut stmt.kind {
            let body = std::mem::replace(body, Box::new(TirBlock::empty(stmt.span)));
            stmt.kind = walk_loop(call.take(), *lent, body);
        }
    }
}

impl Order<'_, '_> {
    /// What to run ahead of a call of `args`.
    fn settle_arguments(&mut self, mut args: Vec<&mut TirExpr>) -> Vec<TirStmt> {
        let mut ahead = Vec::new();
        let Some(last) = last_disturbing(&args, self.table) else {
            return ahead;
        };
        let evaluated = &mut args[..=last];
        if evaluated.iter().any(|arg| arg.type_id == TypeTable::NEVER) {
            return ahead;
        }
        for arg in evaluated {
            settle(self.table, arg, &mut |part| {
                bind(&mut self.locals, part, &mut ahead);
            });
        }
        ahead
    }

    /// What to run ahead of `target = value`. What the target is a part of is
    /// lent to the write.
    fn settle_assignment(&mut self, target: &mut TirExpr, value: &mut TirExpr) -> Vec<TirStmt> {
        let mut ahead = Vec::new();
        let Some((_, holder)) = step(past_reinterprets(target)) else {
            return ahead;
        };
        if value.type_id == TypeTable::NEVER || !disturbs_place(value, holder, self.table) {
            return ahead;
        }
        let bind = &mut |part: &mut TirExpr| bind(&mut self.locals, part, &mut ahead);
        settle_place(self.table, target, bind);
        settle(self.table, value, bind);
        ahead
    }
}

/// Leave in `operand` what evaluating it later reads the same: the place it
/// lends, or what `bind` puts in the place of its value.
fn settle(table: &TypeTable, operand: &mut TirExpr, bind: &mut dyn FnMut(&mut TirExpr)) {
    if table.is_reference(operand.type_id) {
        settle_place(table, operand, bind);
    } else {
        settle_value(operand, bind);
    }
}

fn settle_value(value: &mut TirExpr, bind: &mut dyn FnMut(&mut TirExpr)) {
    if !is_literal(value) && !matches!(value.kind, TirExprKind::FuncRef { .. }) {
        bind(value);
    }
}

/// Hand `bind` each value `place` is found by, in the order they are evaluated.
pub fn settle_place(table: &TypeTable, place: &mut TirExpr, bind: &mut dyn FnMut(&mut TirExpr)) {
    match &mut place.kind {
        TirExprKind::FieldAccess { expr: base, .. }
        | TirExprKind::VariantPayload { expr: base, .. }
        | TirExprKind::Reinterpret { expr: base }
        | TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef | TirUnaryOp::Deref,
            expr: base,
        } => settle_place(table, base, bind),
        TirExprKind::Index { expr: base, index } => {
            settle_place(table, base, bind);
            settle_value(index, bind);
        }
        TirExprKind::Call { .. } if table.is_reference(place.type_id) => {
            for arg in arguments_mut(place).expect("a call has arguments") {
                settle(table, arg, bind);
            }
        }
        _ => {
            if !table.is_reference(place.type_id) && !is_root(place) {
                settle_value(place, bind);
            }
        }
    }
}

fn bind(locals: &mut FrameLocals<'_>, value: &mut TirExpr, ahead: &mut Vec<TirStmt>) {
    let (type_id, span) = (value.type_id, value.span);
    if type_id == TypeTable::UNIT {
        let unit = TirExpr::new(TirExprKind::Unit, type_id, span);
        let run = std::mem::replace(value, unit);
        ahead.push(TirStmt::new(TirStmtKind::Expr(run), span));
        return;
    }
    let index = locals.next_index();
    let name = minted_name("arg", index);
    locals.alloc(name.clone(), type_id, false);
    let kind = TirExprKind::Local {
        index,
        name: name.clone(),
    };
    let evaluated = std::mem::replace(value, TirExpr::new(kind, type_id, span));
    ahead.push(TirStmt::new(
        TirStmtKind::Let {
            name,
            local_index: index,
            is_mut: false,
            type_id,
            value: Some(evaluated),
            storage: LetStorage::Planned,
        },
        span,
    ));
}

fn arguments_mut(call: &mut TirExpr) -> Option<Vec<&mut TirExpr>> {
    match &mut call.kind {
        TirExprKind::Call { args, .. } => Some(args.iter_mut().map(|arg| &mut arg.expr).collect()),
        TirExprKind::IndirectCall { args, .. } => Some(args.iter_mut().collect()),
        _ => None,
    }
}

/// The last of `args` that [`disturbs`] a place one before it lends.
fn last_disturbing(args: &[&mut TirExpr], table: &TypeTable) -> Option<usize> {
    let mut lent = Vec::new();
    let mut last = None;
    for (at, arg) in args.iter().enumerate() {
        if lent.iter().any(|lend| disturbs(arg, *lend, table)) {
            last = Some(at);
        }
        if table.is_reference(arg.type_id) {
            lends(arg, table, &mut lent);
        }
    }
    last
}

/// Whether `value`, evaluated beside a lend of `place`, [`disturbs`] it.
pub fn disturbs_place(value: &TirExpr, place: &TirExpr, table: &TypeTable) -> bool {
    let mut lent = Vec::new();
    lends(place, table, &mut lent);
    lent.iter().any(|lend| disturbs(value, *lend, table))
}

/// Whether `place` names what a place is reached from, evaluating nothing.
fn is_root(place: &TirExpr) -> bool {
    matches!(
        place.kind,
        TirExprKind::Local { .. } | TirExprKind::Capture { .. } | TirExprKind::GlobalVarGet { .. }
    )
}

/// What a lent place is reached from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Root {
    Local(u32),
    Capture(u32),
    /// A global, or a cell, which any call may write.
    Anywhere,
}

impl Root {
    fn of(expr: &TirExpr) -> Option<Self> {
        match expr.kind {
            TirExprKind::Local { index, .. } => Some(Self::Local(index)),
            TirExprKind::Capture { index, .. } => Some(Self::Capture(index)),
            TirExprKind::GlobalVarGet { .. } => Some(Self::Anywhere),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
struct Lend {
    root: Root,
    /// Whether the lend reaches one object for as long as nothing assigns the
    /// root itself: it lends the root whole, and a value of its type is written
    /// in place.
    in_place: bool,
    /// Whether finding the place runs a projection that is lent the root by
    /// `&mut`, and so may write it.
    writes: bool,
}

/// The places `arg`, a reference or a place, is lent from, added to `out`.
fn lends(arg: &TirExpr, table: &TypeTable, out: &mut Vec<Lend>) {
    let mut at = past_reinterprets(arg);
    let mut whole = true;
    while let Some((taken, base)) = step(at) {
        let base = past_reinterprets(base);
        if !taken.is_reference() {
            whole = false;
            if table.is_cell(table.peel_refs(base.type_id)) {
                out.push(Lend {
                    root: Root::Anywhere,
                    in_place: false,
                    writes: false,
                });
            }
        }
        at = base;
    }
    if let TirExprKind::Call { args, .. } = &at.kind
        && table.is_reference(at.type_id)
    {
        for arg in args
            .iter()
            .filter(|arg| table.is_reference(arg.expr.type_id))
        {
            let from = out.len();
            lends(&arg.expr, table, out);
            for lend in &mut out[from..] {
                lend.in_place = false;
                lend.writes |= table.is_mut_ref(arg.expr.type_id);
            }
        }
        return;
    }
    let Some(root) = Root::of(at) else {
        return;
    };
    // What a reference reaches stays where it is, whatever its type.
    let in_place =
        whole && (table.is_reference(at.type_id) || !table.is_boxed_reference_target(at.type_id));
    out.push(Lend {
        root,
        in_place,
        writes: false,
    });
}

/// Whether evaluating `operand` may put another value in the place `lend`
/// lends, or reads what finding that place may write.
fn disturbs(operand: &TirExpr, lend: Lend, table: &TypeTable) -> bool {
    struct Disturbs<'a> {
        lend: Lend,
        table: &'a TypeTable,
        found: bool,
    }
    impl Disturbs<'_> {
        /// An operand. Lending a place writes nothing yet, so one that is lent
        /// is only the values it is found by.
        fn operand(&mut self, operand: &TirExpr) {
            if !self.table.is_reference(operand.type_id) {
                self.visit_expr(operand);
                return;
            }
            let mut at = past_reinterprets(operand);
            while let Some((_, base)) = step(at) {
                if let TirExprKind::Index { index, .. } = &at.kind {
                    self.visit_expr(index);
                }
                at = past_reinterprets(base);
            }
            match &at.kind {
                TirExprKind::Call { args, .. } if self.table.is_reference(at.type_id) => {
                    for arg in args {
                        self.operand(&arg.expr);
                    }
                }
                _ if is_root(at) => {}
                _ => self.visit_expr(at),
            }
        }

        /// A write to the place `place`, or to what it reaches.
        fn written(&mut self, place: &TirExpr) {
            let mut reached = Vec::new();
            lends(place, self.table, &mut reached);
            self.found |= reached.iter().any(|lend| lend.root == self.lend.root);
        }
    }
    impl TirRefVisitor for Disturbs<'_> {
        fn visit_expr(&mut self, expr: &TirExpr) {
            self.found |= self.lend.writes && Root::of(expr) == Some(self.lend.root);
            match &expr.kind {
                TirExprKind::Assign { target, .. } => {
                    let whole = !matches!(step(target), Some((taken, _)) if !taken.is_reference());
                    if whole || !self.lend.in_place {
                        self.written(target);
                    }
                }
                TirExprKind::Unary {
                    op: TirUnaryOp::MutRef,
                    expr: place,
                } if !self.lend.in_place => self.written(place),
                // A read through a reference, which hands none on.
                TirExprKind::Unary {
                    op: TirUnaryOp::Deref,
                    expr: reference,
                } if let Some(root) = Root::of(past_reinterprets(reference))
                    && root != Root::Anywhere =>
                {
                    self.found |= self.lend.writes && root == self.lend.root;
                    return;
                }
                TirExprKind::Local { .. } | TirExprKind::Capture { .. }
                    if !self.lend.in_place && self.table.is_mut_ref(expr.type_id) =>
                {
                    self.written(expr);
                }
                // The literal alone runs nothing, and what it is lent stands
                // ahead of it as a `&mut` of its own.
                TirExprKind::Closure { .. } => return,
                TirExprKind::IndirectCall { .. } => self.found = true,
                TirExprKind::Call { .. } | TirExprKind::GlobalVarSet { .. }
                    if self.lend.root == Root::Anywhere =>
                {
                    self.found = true;
                }
                _ => {}
            }
            self.walk_expr(expr);
        }
    }
    let mut disturbs = Disturbs {
        lend,
        table,
        found: false,
    };
    disturbs.operand(operand);
    disturbs.found
}
