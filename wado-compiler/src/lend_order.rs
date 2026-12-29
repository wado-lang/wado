//! Starts a call's lends once every argument is evaluated.
//!
//! `f(&mut x.v, x.next())` lends the `v` that `x` holds after `next` ran, while
//! the arguments compile in the order written. So where an argument may put
//! another value in a place an earlier one lends, the arguments up to it are
//! bound to locals ahead of the call, the subscripts of the lent places among
//! them, and only the places stay in the call.

use crate::flat_package::FlatPackage;
use crate::name::minted_name;
use crate::tir::{
    FrameLocals, LetStorage, TirBlock, TirExpr, TirExprKind, TirFunction, TirStmt, TirStmtKind,
    TirUnaryOp,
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
        let Some(mut args) = arguments_mut(expr) else {
            return;
        };
        let Some(last) = last_disturbing(&args, self.table) else {
            return;
        };
        if args[..=last]
            .iter()
            .any(|arg| arg.type_id == TypeTable::NEVER)
        {
            return;
        }
        let mut ahead = Vec::new();
        for arg in &mut args[..=last] {
            self.settle(arg, &mut ahead);
        }
        let (type_id, span) = (expr.type_id, expr.span);
        ahead.push(TirStmt::new(TirStmtKind::Expr(expr.take()), span));
        *expr = TirExpr::new(
            TirExprKind::Block(TirBlock::new(ahead, span)),
            type_id,
            span,
        );
    }
}

impl Order<'_, '_> {
    /// Leave in `arg` what evaluating it later reads the same: the place it
    /// lends, or a local bound in `ahead` to its value.
    fn settle(&mut self, arg: &mut TirExpr, ahead: &mut Vec<TirStmt>) {
        if self.table.is_reference(arg.type_id) {
            self.settle_place(arg, ahead);
        } else {
            self.bind(arg, ahead);
        }
    }

    fn settle_place(&mut self, place: &mut TirExpr, ahead: &mut Vec<TirStmt>) {
        match &mut place.kind {
            TirExprKind::FieldAccess { expr: base, .. }
            | TirExprKind::VariantPayload { expr: base, .. }
            | TirExprKind::Reinterpret { expr: base }
            | TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef | TirUnaryOp::Deref,
                expr: base,
            } => self.settle_place(base, ahead),
            TirExprKind::Index { expr: base, index } => {
                self.settle_place(base, ahead);
                self.bind(index, ahead);
            }
            TirExprKind::Call { .. } if self.table.is_reference(place.type_id) => {
                for arg in arguments_mut(place).expect("a call has arguments") {
                    self.settle(arg, ahead);
                }
            }
            _ => {
                if !self.table.is_reference(place.type_id) && !is_root(place) {
                    self.bind(place, ahead);
                }
            }
        }
    }

    fn bind(&mut self, value: &mut TirExpr, ahead: &mut Vec<TirStmt>) {
        if is_literal(value) || matches!(value.kind, TirExprKind::FuncRef { .. }) {
            return;
        }
        let (type_id, span) = (value.type_id, value.span);
        if type_id == TypeTable::UNIT {
            let unit = TirExpr::new(TirExprKind::Unit, type_id, span);
            let run = std::mem::replace(value, unit);
            ahead.push(TirStmt::new(TirStmtKind::Expr(run), span));
            return;
        }
        let index = self.locals.next_index();
        let name = minted_name("arg", index);
        self.locals.alloc(name.clone(), type_id, false);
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
}

fn arguments_mut(call: &mut TirExpr) -> Option<Vec<&mut TirExpr>> {
    match &mut call.kind {
        TirExprKind::Call { args, .. } => Some(args.iter_mut().map(|arg| &mut arg.expr).collect()),
        TirExprKind::IndirectCall { args, .. } => Some(args.iter_mut().collect()),
        _ => None,
    }
}

/// The last of `args` that may put another value in a place one before it
/// lends.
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

#[derive(Clone, Copy)]
struct Lend {
    root: Root,
    /// Whether the lend reaches one object for as long as nothing assigns the
    /// root itself: it lends the root whole, and a value of its type is written
    /// in place.
    in_place: bool,
}

/// The places `arg`, a reference, is lent from, added to `out`.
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
                });
                return;
            }
        }
        at = base;
    }
    // What a reference reaches stays where it is, whatever its type.
    let in_place =
        whole && (table.is_reference(at.type_id) || !table.is_boxed_reference_target(at.type_id));
    let root = match &at.kind {
        TirExprKind::Local { index, .. } => Root::Local(*index),
        TirExprKind::Capture { index, .. } => Root::Capture(*index),
        TirExprKind::GlobalVarGet { .. } => Root::Anywhere,
        TirExprKind::Call { args, .. } if table.is_reference(at.type_id) => {
            for arg in args
                .iter()
                .filter(|arg| table.is_reference(arg.expr.type_id))
            {
                let from = out.len();
                lends(&arg.expr, table, out);
                for lend in &mut out[from..] {
                    lend.in_place = false;
                }
            }
            return;
        }
        _ => return,
    };
    out.push(Lend { root, in_place });
}

/// Whether evaluating `arg` may put another value in the place `lend` lends.
fn disturbs(arg: &TirExpr, lend: Lend, table: &TypeTable) -> bool {
    struct Disturbs<'a> {
        lend: Lend,
        table: &'a TypeTable,
        found: bool,
    }
    impl Disturbs<'_> {
        /// An argument of a call. Lending a place writes nothing yet, so one
        /// that is lent is only the values it is found by.
        fn argument(&mut self, arg: &TirExpr) {
            if !self.table.is_reference(arg.type_id) {
                self.visit_expr(arg);
                return;
            }
            let mut at = past_reinterprets(arg);
            while let Some((_, base)) = step(at) {
                if let TirExprKind::Index { index, .. } = &at.kind {
                    self.visit_expr(index);
                }
                at = past_reinterprets(base);
            }
            match &at.kind {
                TirExprKind::Call { args, .. } if self.table.is_reference(at.type_id) => {
                    for arg in args {
                        self.argument(&arg.expr);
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
                } if matches!(
                    past_reinterprets(reference).kind,
                    TirExprKind::Local { .. } | TirExprKind::Capture { .. }
                ) =>
                {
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
    disturbs.argument(arg);
    disturbs.found
}
