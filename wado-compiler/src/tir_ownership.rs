//! Whether each read a body evaluates takes ownership of its value (WEP:
//! Affine Types), decided over the body's TIR. A read of an affine place in a
//! position that takes ownership is wrapped in [`TirExprKind::Move`], and a
//! temporary a `let` keeps borrowed is marked `extended`. Drop elaboration and
//! the move check read these marks and nothing else.

use crate::hashmap::IndexMap;
use crate::tir::{
    Bound, CallArg, FunctionRef, TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind, TirUnaryOp,
    TypeId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The position takes ownership: a `let`, an argument, an aggregate's
    /// element.
    Consume,
    /// The position references the value: `&x`, an operator's operand.
    Borrow,
}

/// What the tail of a block is to the position the block stands in.
#[derive(Clone, Copy)]
enum Yield {
    /// A new value: a labeled block's, or a branch's.
    Value,
    /// The operand itself, which reify wrapped in a block to bind what it
    /// reads first or to record that it ran. Only reify writes an unlabeled
    /// block in value position; a body a match arm or a closure has is
    /// reached in the mode its value already takes.
    Operand,
}

/// What the marks of a body read from its types.
pub(crate) struct Facts<'t> {
    /// Whether a literal of the struct type borrows its fields: a template,
    /// whose holes it references where they stand.
    pub(crate) borrows_fields: &'t dyn Fn(TypeId) -> bool,
    /// Whether the callee is what `a[i]` dispatches to.
    pub(crate) is_index: &'t dyn Fn(&FunctionRef) -> bool,
    /// Whether a value of the type is a `&mut`.
    pub(crate) is_mut_ref: &'t dyn Fn(TypeId) -> bool,
    /// Whether a value of the type is a `&`.
    pub(crate) is_shared_ref: &'t dyn Fn(TypeId) -> bool,
    /// Whether a value of the type is move-only in the body.
    pub(crate) is_affine: &'t dyn Fn(TypeId) -> bool,
}

/// Mark the moves and extended temporaries of `body`, a function's or a
/// test's, closures included.
pub(crate) fn mark_body(body: &mut TirBlock, facts: &Facts<'_>) {
    Walk {
        facts,
        labels: Vec::new(),
        demands: IndexMap::default(),
    }
    .valued_block(body, Mode::Consume);
}

/// Mark `expr`, evaluated where no body is: a default, a global's initializer,
/// an associated constant.
pub(crate) fn mark_expr(expr: &mut TirExpr, facts: &Facts<'_>) {
    Walk {
        facts,
        labels: Vec::new(),
        demands: IndexMap::default(),
    }
    .expr(expr, Mode::Consume);
}

/// Whether `expr` names a place: a local, a capture or a global, whole or down
/// a path of field reads.
fn is_place(expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::Local { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::GlobalVarGet { .. } => true,
        TirExprKind::FieldAccess { expr, .. } => is_place(expr),
        _ => false,
    }
}

/// Whether a call's `args` build a sequence literal: a `from` over the array
/// of its elements, and only a literal builds an array.
fn builds_sequence(args: &[CallArg]) -> bool {
    args.iter()
        .any(|arg| matches!(arg.expr.kind, TirExprKind::ArrayLiteral { .. }))
}

fn binds_operand(stmt: &TirStmt) -> bool {
    matches!(
        &stmt.kind,
        TirStmtKind::Let { value: Some(value), .. } if value.marks().bound == Some(Bound::Operand)
    )
}

/// What the reads of a [`Bound::Operand`] local ask of the operand bound to it.
#[derive(Default, Clone, Copy)]
struct Demand {
    /// The mode the reads take it in: `Consume` where any read does, `None`
    /// where nothing reads it.
    mode: Option<Mode>,
    /// Whether a kept borrow reaches a read, and with what `place`
    /// ([`Walk::extend`]).
    extended: Option<bool>,
}

struct Walk<'f, 't> {
    facts: &'f Facts<'t>,
    /// The labeled blocks around the walk, innermost last, each with the mode
    /// its value is evaluated in, which a `break` to it yields in.
    labels: Vec<(String, Mode)>,
    /// What the reads walked so far ask of each local of the body, by index,
    /// which the operand bound to it is then walked by.
    demands: IndexMap<u32, Demand>,
}

impl Walk<'_, '_> {
    fn affine(&self, expr: &TirExpr) -> bool {
        (self.facts.is_affine)(expr.type_id)
    }

    /// The mode of a position whose type is stated: a `&mut` is reborrowed
    /// there, so the original stays usable.
    fn expected(&self, operand: &TirExpr) -> Mode {
        if (self.facts.is_mut_ref)(operand.type_id) {
            Mode::Borrow
        } else {
            Mode::Consume
        }
    }

    /// Whether the place `expr` is reached through a `&`.
    fn through_shared(&self, expr: &TirExpr) -> bool {
        match &expr.kind {
            TirExprKind::FieldAccess { expr: base, .. } => {
                (self.facts.is_shared_ref)(base.type_id) || self.through_shared(base)
            }
            _ => false,
        }
    }

    /// Whether `expr` reads a value an owner other than the body keeps: what a
    /// reference points to, or an element its container holds.
    fn kept_elsewhere(&self, expr: &TirExpr) -> bool {
        match &expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                ..
            }
            | TirExprKind::Index { .. } => true,
            // An accessor lending the element hands out a fresh reference.
            TirExprKind::Call { func, .. } => {
                (self.facts.is_index)(func)
                    && !(self.facts.is_shared_ref)(expr.type_id)
                    && !(self.facts.is_mut_ref)(expr.type_id)
            }
            TirExprKind::FieldAccess { expr: base, .. } => {
                (self.facts.is_shared_ref)(base.type_id)
                    || (self.facts.is_mut_ref)(base.type_id)
                    || self.kept_elsewhere(base)
            }
            _ => false,
        }
    }

    fn tail(&self, value: &TirExpr, mode: Mode) -> Mode {
        match mode {
            Mode::Borrow => self.expected(value),
            Mode::Consume => Mode::Consume,
        }
    }

    /// A block whose last statement is its value, evaluated in `mode`.
    fn valued_block(&mut self, block: &mut TirBlock, mode: Mode) {
        self.block_yielding(block, mode, Yield::Value);
    }

    fn block_yielding(&mut self, block: &mut TirBlock, mode: Mode, yields: Yield) {
        let Some((tail, init)) = block.stmts.split_last_mut() else {
            return;
        };
        // An operand is walked once every read of its local is, last first,
        // as a later operand may read an earlier one.
        let mut operands = Vec::new();
        for (at, stmt) in init.iter_mut().enumerate() {
            if binds_operand(stmt) {
                operands.push(at);
            } else {
                self.stmt(stmt);
            }
        }
        self.block_tail(tail, mode, yields);
        for at in operands.into_iter().rev() {
            self.operand(&mut init[at]);
        }
    }

    /// The `let` binding an operand where it stood, walked as its reads ask.
    fn operand(&mut self, stmt: &mut TirStmt) {
        let TirStmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &mut stmt.kind
        else {
            unreachable!("`binds_operand` holds")
        };
        let demand = self.demands.swap_remove(local_index).unwrap_or_default();
        if let Some(place) = demand.extended {
            self.extend(value, place);
        }
        let mode = match demand.mode {
            Some(Mode::Borrow) => Mode::Borrow,
            Some(Mode::Consume) | None => self.expected(value),
        };
        assert!(
            !(mode == Mode::Borrow
                && is_place(value)
                && self.affine(value)
                && !(self.facts.is_mut_ref)(value.type_id)),
            "an operand binding of an affine place must not be read where it is borrowed"
        );
        self.expr(value, mode);
    }

    fn block_tail(&mut self, tail: &mut TirStmt, mode: Mode, yields: Yield) {
        match &mut tail.kind {
            TirStmtKind::Expr(e) => {
                let mode = match yields {
                    Yield::Value => self.tail(e, mode),
                    Yield::Operand => mode,
                };
                self.expr(e, mode);
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branches(condition, then_block, else_block.as_deref_mut(), mode),
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block, mode),
            _ => self.stmt(tail),
        }
    }

    fn labeled(&mut self, label: &str, block: &mut TirBlock, mode: Mode) {
        self.labels.push((label.to_string(), mode));
        self.valued_block(block, mode);
        self.labels.pop();
    }

    fn branches(
        &mut self,
        condition: &mut TirExpr,
        then_block: &mut TirBlock,
        else_block: Option<&mut TirBlock>,
        mode: Mode,
    ) {
        self.expr(condition, Mode::Borrow);
        self.valued_block(then_block, mode);
        if let Some(eb) = else_block {
            self.valued_block(eb, mode);
        }
    }

    fn stmt(&mut self, stmt: &mut TirStmt) {
        match &mut stmt.kind {
            TirStmtKind::Let { value, .. } => {
                if let Some(value) = value {
                    self.expr(value, Mode::Consume);
                }
            }
            TirStmtKind::LetDestructure { value, .. } => self.expr(value, Mode::Consume),
            TirStmtKind::Expr(e) => self.expr(e, Mode::Consume),
            TirStmtKind::Return { value } => {
                if let Some(value) = value {
                    let mode = self.expected(value);
                    self.expr(value, mode);
                }
            }
            TirStmtKind::TaskReturn { value } => self.expr(value, Mode::Consume),
            TirStmtKind::Break { label, value } => {
                if let Some(value) = value {
                    let target = self
                        .labels
                        .iter()
                        .rev()
                        .find(|(name, _)| Some(name) == label.as_ref())
                        .map_or(Mode::Consume, |&(_, mode)| mode);
                    let mode = self.tail(value, target);
                    self.expr(value, mode);
                }
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branches(
                condition,
                then_block,
                else_block.as_deref_mut(),
                Mode::Consume,
            ),
            TirStmtKind::Loop { body } => self.valued_block(body, Mode::Consume),
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block, Mode::Consume),
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                let mode = self.expected(iterable);
                self.expr(iterable, mode);
                self.valued_block(body, Mode::Consume);
            }
            TirStmtKind::Continue => {}
        }
    }

    /// Mark the temporaries `expr`, a `let`'s initializer or an operand it
    /// keeps, borrows where the `let` keeps the borrow. `place`: `expr` is a
    /// kept borrow's operand.
    fn extend(&mut self, expr: &mut TirExpr, place: bool) {
        let names_place = is_place(expr);
        match &mut expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: operand,
            } => self.extend(operand, true),
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: operand,
            } if place => self.extend(operand, true),
            TirExprKind::FieldAccess { expr: base, .. } if place => self.extend(base, true),
            TirExprKind::Cast { expr: operand, .. } => self.extend(operand, place),
            TirExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    self.extend(&mut field.value, false);
                }
                if place {
                    expr.mark(|marks| marks.extended = true);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    self.extend(element, false);
                }
                if place {
                    expr.mark(|marks| marks.extended = true);
                }
            }
            TirExprKind::Call { args, .. } if builds_sequence(args) => {
                for arg in args.iter_mut() {
                    self.extend(&mut arg.expr, false);
                }
                if place {
                    expr.mark(|marks| marks.extended = true);
                }
            }
            // Only reify builds an unlabeled block in value position, around
            // an operand whose own operands it binds first; a kept borrow
            // reaches those through the reads of their locals.
            TirExprKind::Block(block) => {
                let tail = block
                    .stmts
                    .last_mut()
                    .expect("a valued block ends in its value");
                if let TirStmtKind::Expr(value) = &mut tail.kind {
                    self.extend(value, place);
                }
            }
            TirExprKind::Local { index, .. } => {
                let demand = self.demands.entry(*index).or_default();
                demand.extended = Some(demand.extended.unwrap_or(false) || place);
            }
            // An element is a place in what it is read from, not a temporary.
            TirExprKind::Index { .. } => {}
            TirExprKind::Call { func, .. } if (self.facts.is_index)(func) => {}
            _ if place && !names_place => expr.mark(|marks| marks.extended = true),
            _ => {}
        }
    }

    fn expr(&mut self, expr: &mut TirExpr, mode: Mode) {
        let marks = expr.marks();
        let mode = match marks.bound {
            None => mode,
            Some(Bound::Whole) => {
                self.extend(expr, false);
                Mode::Consume
            }
            Some(Bound::Through) => {
                self.extend(expr, false);
                self.expected(expr)
            }
            Some(Bound::Held) => self.expected(expr),
            Some(Bound::Operand) => mode,
        };
        // A `&mut` reached through a reference is reborrowed, or read as a `&`.
        // Anything else affine read there still moves, which the move check
        // refuses as taken out of a reference.
        let mode = if (marks.via_reference || self.through_shared(expr))
            && (self.facts.is_mut_ref)(expr.type_id)
        {
            Mode::Borrow
        } else {
            mode
        };
        if is_place(expr) {
            if let TirExprKind::Local { index, .. } = expr.kind {
                let demand = self.demands.entry(index).or_default();
                demand.mode = Some(match (demand.mode, mode) {
                    (Some(Mode::Consume), _) | (_, Mode::Consume) => Mode::Consume,
                    _ => Mode::Borrow,
                });
            }
            if mode == Mode::Consume && self.affine(expr) {
                wrap_moved(expr);
            }
            return;
        }
        let affine = self.affine(expr);
        let taken_from_owner = mode == Mode::Consume && affine && self.kept_elsewhere(expr);
        match &mut expr.kind {
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::FuncRef { .. }
            | TirExprKind::EnumConstruct { .. }
            | TirExprKind::Local { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::GlobalVarGet { .. } => {}
            TirExprKind::Move { .. } => unreachable!("only this pass marks a move"),
            TirExprKind::GlobalVarSet { value, .. } => {
                let mode = self.expected(value);
                self.expr(value, mode);
            }
            TirExprKind::Binary { left, right, .. } => {
                self.expr(left, Mode::Borrow);
                self.expr(right, Mode::Borrow);
            }
            TirExprKind::Unary { expr: operand, .. }
            | TirExprKind::TupleLen { expr: operand }
            | TirExprKind::VariantTag { expr: operand }
            | TirExprKind::VariantTest { expr: operand, .. } => self.expr(operand, Mode::Borrow),
            TirExprKind::Assign { target, value } => {
                self.expr(target, Mode::Borrow);
                let mode = self.expected(value);
                self.expr(value, mode);
            }
            TirExprKind::Cast { expr: operand, .. }
            | TirExprKind::TupleSpread { expr: operand }
            | TirExprKind::Widen { value: operand } => self.expr(operand, mode),
            TirExprKind::Call { func, args, .. } => {
                let borrows = func.borrows_args();
                for arg in args.iter_mut() {
                    let mode = if borrows {
                        Mode::Borrow
                    } else {
                        self.expected(&arg.expr)
                    };
                    self.expr(&mut arg.expr, mode);
                }
            }
            TirExprKind::CmRawCall { args, .. } => {
                for arg in args {
                    let mode = self.expected(arg);
                    self.expr(arg, mode);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.expr(callee, Mode::Borrow);
                for arg in args {
                    let mode = self.expected(arg);
                    self.expr(arg, mode);
                }
            }
            TirExprKind::FieldAccess { expr: base, .. } => {
                // Taking an affine field takes the aggregate holding it, and
                // reading any other field copies it out.
                let mode = if mode == Mode::Consume && affine && !taken_from_owner {
                    Mode::Consume
                } else {
                    Mode::Borrow
                };
                self.expr(base, mode);
            }
            TirExprKind::Index { expr: base, index } => {
                self.expr(base, Mode::Borrow);
                self.expr(index, Mode::Borrow);
            }
            TirExprKind::Block(block) => self.block_yielding(block, mode, Yield::Operand),
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branches(condition, then_branch, else_branch.as_deref_mut(), mode),
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                let scrutinee_mode = if arms.iter().any(|arm| arm.consumes) {
                    self.expected(scrutinee)
                } else {
                    Mode::Borrow
                };
                self.expr(scrutinee, scrutinee_mode);
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        self.expr(guard, Mode::Borrow);
                    }
                    let body_mode = self.tail(&arm.body, mode);
                    self.expr(&mut arm.body, body_mode);
                }
            }
            TirExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } => {
                let borrows = (self.facts.borrows_fields)(*struct_type);
                for field in fields {
                    let mode = if borrows {
                        Mode::Borrow
                    } else {
                        self.expected(&field.value)
                    };
                    self.expr(&mut field.value, mode);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    let mode = self.expected(element);
                    self.expr(element, mode);
                }
            }
            TirExprKind::TupleZip { expr: operand }
            | TirExprKind::ListViewOf { value: operand, .. } => {
                let mode = self.expected(operand);
                self.expr(operand, mode);
            }
            TirExprKind::TypePackExpansion { call_expr, .. } => {
                self.expr(call_expr, Mode::Consume);
            }
            TirExprKind::VariadicTupleComprehension { iterable, body, .. } => {
                self.expr(iterable, Mode::Consume);
                self.expr(body, Mode::Consume);
            }
            // A closure body numbers its own locals.
            TirExprKind::Closure { body, .. } => {
                let outer = std::mem::take(&mut self.demands);
                self.expr(body, Mode::Consume);
                self.demands = outer;
            }
            TirExprKind::VariantConstruct { payload, .. } => {
                if let Some(payload) = payload {
                    let mode = self.expected(payload);
                    self.expr(payload, mode);
                }
            }
            TirExprKind::LabeledBlock { label, block, .. } => self.labeled(label, block, mode),
            TirExprKind::VariantPayload { expr: operand, .. } => self.expr(operand, mode),
            TirExprKind::WithHandler { bindings, body, .. } => {
                for binding in bindings {
                    self.expr(&mut binding.handler, Mode::Consume);
                }
                self.valued_block(body, Mode::Consume);
            }
        }
        // Taking it leaves its owner holding it too, which the move check
        // refuses as a move out of a reference.
        if taken_from_owner {
            wrap_moved(expr);
        }
    }
}

fn wrap_moved(expr: &mut TirExpr) {
    let read = std::mem::replace(
        expr,
        TirExpr::new(TirExprKind::Unit, expr.type_id, expr.span),
    );
    *expr = read.moved();
}
