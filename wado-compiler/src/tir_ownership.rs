//! Whether each read a body evaluates takes ownership of its value (WEP:
//! Affine Types), decided over the TIR reify emits. A read of an affine place
//! in a position that takes ownership is wrapped in [`TirExprKind::Move`], and
//! a temporary a `let` keeps borrowed is marked `extended`.

use crate::hashmap::IndexMap;
use crate::intrinsic::Intrinsic;
use crate::tir::{TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind, TirUnaryOp, TypeId};
use crate::tir_place::{Step, field_root, past_deref, past_deref_mut, step, take_reborrowed};
use crate::tir_visitor::TirMutVisitor;
use crate::type_table::TypeTable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The position takes ownership: a `let`, an argument, an aggregate's
    /// element.
    Consume,
    /// A statement drops the value, taking it as [`Self::Consume`] does where
    /// the body owns it and leaving alone what another owner holds: a place a
    /// projection lent.
    Discard,
    /// The position references the value: `&x`, an operator's operand.
    Borrow,
}

/// What the tail of a block is to the position the block stands in.
#[derive(Clone, Copy)]
enum Yield {
    /// A new value: a labeled block's, or a branch's.
    Value,
    /// The operand itself, which reify wrapped in a block to bind what it
    /// reads first. Only reify writes an unlabeled block in value position.
    Operand,
}

/// What the position a lone expression stands in is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Root {
    /// It takes the value: a global's initializer.
    Takes,
    /// Its type is stated, so a `&mut` reborrows: a parameter's default.
    Stated,
}

/// What the marks of a body read from its types.
pub(crate) trait OwnershipFacts {
    /// Whether a value of `ty` is move-only in the body.
    fn affine(&self, ty: TypeId) -> bool;
    /// Whether a value of `ty` is a `&mut`.
    fn mut_ref(&self, ty: TypeId) -> bool;
    /// Whether a value of `ty` is a `&`.
    fn shared_ref(&self, ty: TypeId) -> bool;
    /// Whether `ty` is a template, whose literal borrows its holes.
    fn template(&self, ty: TypeId) -> bool;
}

/// Mark the moves and extended temporaries of `body`, a function's or a
/// test's, closures included.
pub(crate) fn mark_body(body: &mut TirBlock, facts: &impl OwnershipFacts) {
    Walk::new(facts).valued_block(body, Mode::Discard);
    Reborrows.visit_block(body);
}

/// Mark `expr`, evaluated where no body is: a parameter's default, a global's
/// initializer. A field's default and an associated constant are reified where
/// a body reads them, and marked with it.
pub(crate) fn mark_expr(expr: &mut TirExpr, root: Root, facts: &impl OwnershipFacts) {
    let mut walk = Walk::new(facts);
    let mode = match root {
        Root::Takes => Mode::Consume,
        Root::Stated => walk.expected(expr),
    };
    walk.expr(expr, mode);
    Reborrows.visit_expr(expr);
}

/// The reborrows `&*r` the source wrote, each folded to the `r` it names once
/// the marks have read it as a borrow. Lowering takes a `&mut *p` it meets for
/// a fresh box of `*p`, which a write through it is stored back from. The `r`
/// stands for the whole reborrow, so it spans it, and is the operand a binding
/// reify made holds where the reborrow was.
struct Reborrows;

impl TirMutVisitor for Reborrows {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.walk_expr(expr);
        let operand = expr.marks().operand;
        if let Some(reference) = take_reborrowed(expr) {
            let span = expr.span;
            *expr = reference;
            expr.span = span;
            expr.mark(|marks| marks.operand |= operand);
        }
    }
}

/// A local, a closure's capture, a global, or a field path into one.
fn is_place(expr: &TirExpr) -> bool {
    matches!(
        field_root(expr).kind,
        TirExprKind::Local { .. } | TirExprKind::Capture { .. } | TirExprKind::GlobalVarGet { .. }
    )
}

/// The mode a field read in `mode` reads its base in: taking an affine field
/// takes the aggregate holding it, and reading any other field copies it out.
fn field_base_mode(affine_field: bool, mode: Mode) -> Mode {
    match mode {
        Mode::Consume | Mode::Discard if affine_field => Mode::Consume,
        Mode::Consume | Mode::Discard | Mode::Borrow => Mode::Borrow,
    }
}

fn binds_operand(stmt: &TirStmt) -> bool {
    matches!(
        &stmt.kind,
        TirStmtKind::Let { value: Some(value), .. } if value.marks().operand
    )
}

/// What the reads of an operand's local ask of the operand bound to it.
#[derive(Default, Clone, Copy)]
struct Demand {
    /// `Consume` where any read takes it, `None` where nothing reads it.
    mode: Option<Mode>,
    /// Whether a kept borrow reaches a read, and with what `place`
    /// ([`Walk::extend`]).
    extended: Option<bool>,
}

struct Walk<'f, F> {
    facts: &'f F,
    /// The labeled blocks around the walk, innermost last, each with the mode
    /// its value is evaluated in, which a `break` to it yields in.
    labels: Vec<(String, Mode)>,
    /// What the reads walked so far ask of each operand's local, by index.
    demands: IndexMap<u32, Demand>,
}

impl<'f, F: OwnershipFacts> Walk<'f, F> {
    fn new(facts: &'f F) -> Self {
        Self {
            facts,
            labels: Vec::new(),
            demands: IndexMap::default(),
        }
    }

    fn affine(&self, expr: &TirExpr) -> bool {
        self.facts.affine(expr.type_id)
    }

    /// The mode of a position whose type is stated: a `&mut` is reborrowed
    /// there, so the original stays usable.
    fn expected(&self, operand: &TirExpr) -> Mode {
        if self.facts.mut_ref(operand.type_id) {
            Mode::Borrow
        } else {
            Mode::Consume
        }
    }

    /// Whether the field path `expr` passes through a `&`.
    fn through_shared(&self, expr: &TirExpr) -> bool {
        match &expr.kind {
            TirExprKind::FieldAccess { expr: base, .. } => {
                let base = past_deref(base);
                self.facts.shared_ref(base.type_id) || self.through_shared(base)
            }
            _ => false,
        }
    }

    fn tail(&self, value: &TirExpr, mode: Mode) -> Mode {
        match mode {
            Mode::Borrow => self.expected(value),
            Mode::Consume | Mode::Discard => mode,
        }
    }

    /// A block whose last statement is its value, evaluated in `mode`.
    fn valued_block(&mut self, block: &mut TirBlock, mode: Mode) {
        self.block(block, mode, Yield::Value);
    }

    fn block(&mut self, block: &mut TirBlock, mode: Mode, yields: Yield) {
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
        match &mut tail.kind {
            TirStmtKind::Expr(value) if !value.marks().kept => {
                let mode = match yields {
                    Yield::Value => self.tail(value, mode),
                    Yield::Operand => mode,
                };
                self.expr(value, mode);
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.branches(condition, then_block, else_block.as_deref_mut(), mode),
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block, mode),
            _ => self.stmt(tail),
        }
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
            Some(Mode::Consume | Mode::Discard) | None => self.expected(value),
        };
        self.expr(value, mode);
    }

    /// Record what reading `place` in `mode` asks of the local at its root, a
    /// field read asking of its base as [`Self::expr`] walks one.
    fn demand(&mut self, place: &TirExpr, mode: Mode) {
        match &place.kind {
            TirExprKind::Local { index, .. } => {
                let demand = self.demands.entry(*index).or_default();
                demand.mode = Some(match (demand.mode, mode) {
                    (None | Some(Mode::Borrow), Mode::Borrow) => Mode::Borrow,
                    _ => Mode::Consume,
                });
            }
            TirExprKind::FieldAccess { expr: base, .. } => {
                self.demand(past_deref(base), field_base_mode(self.affine(place), mode));
            }
            _ => {}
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
        if let Some(else_block) = else_block {
            self.valued_block(else_block, mode);
        }
    }

    fn stmt(&mut self, stmt: &mut TirStmt) {
        match &mut stmt.kind {
            TirStmtKind::Let { value, .. } => {
                if let Some(value) = value {
                    let mode = self.expected(value);
                    self.expr(value, mode);
                }
            }
            TirStmtKind::LetDestructure { value, .. } => {
                let mode = self.expected(value);
                self.expr(value, mode);
            }
            // `let _ = value` discards what a statement would take.
            TirStmtKind::Expr(value) => {
                let mode = if value.marks().kept {
                    self.expected(value)
                } else {
                    Mode::Discard
                };
                self.expr(value, mode);
            }
            TirStmtKind::Return { value } => {
                if let Some(value) = value {
                    let mode = self.expected(value);
                    self.expr(value, mode);
                }
            }
            TirStmtKind::Yield { value, leave } => {
                assert!(leave.stmts.is_empty(), "drops are elaborated after this");
                let mode = self.expected(value);
                self.expr(value, mode);
            }
            TirStmtKind::WalkLoop { call, body, .. } => {
                let mode = self.expected(call);
                self.expr(call, mode);
                self.valued_block(body, Mode::Discard);
            }
            TirStmtKind::LeaveWalk { .. } => unreachable!("drops are elaborated after this"),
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
                Mode::Discard,
            ),
            TirStmtKind::Loop { body } => self.valued_block(body, Mode::Discard),
            TirStmtKind::LabeledBlock { label, block } => self.labeled(label, block, Mode::Discard),
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                let mode = self.expected(iterable);
                self.expr(iterable, mode);
                self.valued_block(body, Mode::Discard);
            }
            TirStmtKind::Continue => {}
        }
    }

    /// Mark the temporaries `expr`, a `let`'s initializer or an operand it
    /// keeps, borrows where the `let` keeps the borrow. `place`: `expr` is a
    /// kept borrow's operand.
    fn extend(&mut self, expr: &mut TirExpr, place: bool) {
        if expr.marks().element {
            return;
        }
        let names_place = is_place(expr);
        let folded_literal = expr.marks().folded_literal;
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
            TirExprKind::Convert { expr: operand, .. }
            | TirExprKind::Reinterpret { expr: operand }
                if !self.facts.mut_ref(operand.type_id) =>
            {
                self.extend(operand, false);
                if place {
                    expr.mark(|marks| marks.extended = true);
                }
            }
            TirExprKind::Convert { expr: operand, .. }
            | TirExprKind::Reinterpret { expr: operand }
            | TirExprKind::Widen { value: operand } => {
                self.extend(operand, place);
            }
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
            // A sequence literal is a `from` over the array of its elements,
            // and only a literal builds an array.
            TirExprKind::Call { args, .. }
                if args
                    .iter()
                    .any(|arg| matches!(arg.expr.kind, TirExprKind::ArrayLiteral { .. })) =>
            {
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
            // Drop elaboration spills the block, not its tail, so a kept
            // borrow of a temporary the block yields marks the block too.
            TirExprKind::Block(block) => {
                if let Some(TirStmtKind::Expr(value)) =
                    block.stmts.last_mut().map(|tail| &mut tail.kind)
                {
                    let yields_temporary = place && !is_place(value);
                    self.extend(value, place);
                    if yields_temporary {
                        expr.mark(|marks| marks.extended = true);
                    }
                }
            }
            TirExprKind::LabeledBlock { block, .. } if folded_literal => {
                for stmt in &mut block.stmts {
                    match &mut stmt.kind {
                        TirStmtKind::Let {
                            value: Some(member),
                            ..
                        } => self.extend(member, false),
                        TirStmtKind::Expr(TirExpr {
                            kind: TirExprKind::Call { args, .. },
                            ..
                        }) => {
                            for member in args.split_mut().1 {
                                self.extend(&mut member.expr, false);
                            }
                        }
                        _ => {}
                    }
                }
                if place {
                    expr.mark(|marks| marks.extended = true);
                }
            }
            TirExprKind::Local { index, .. } => {
                let demand = self.demands.entry(*index).or_default();
                demand.extended = Some(demand.extended.unwrap_or(false) || place);
            }
            TirExprKind::Index { .. } => {}
            _ if place && !names_place => expr.mark(|marks| marks.extended = true),
            _ => {}
        }
    }

    fn expr(&mut self, expr: &mut TirExpr, mode: Mode) {
        if expr.marks().kept {
            self.extend(expr, false);
        }
        let marks = expr.marks();
        let mode = if self.facts.mut_ref(expr.type_id) && self.through_shared(expr) {
            // A `&mut` behind a `&` reads as a `&`, which nothing takes.
            Mode::Borrow
        } else if marks.taken {
            Mode::Consume
        } else {
            mode
        };
        if is_place(expr) {
            self.demand(expr, mode);
            if mode != Mode::Borrow && self.affine(expr) {
                wrap_moved(expr);
            }
            return;
        }
        let affine = self.affine(expr);
        if mode == Mode::Discard && held_elsewhere(expr) {
            self.operands(expr, Mode::Borrow, affine);
            return;
        }
        // The value stays with its owner, so the move check refuses the take.
        let casts_affine = self.casts_affine(expr);
        if (mode == Mode::Consume || casts_affine) && affine && held_elsewhere(expr) {
            match &mut expr.kind {
                TirExprKind::Convert { expr: operand, .. }
                | TirExprKind::Reinterpret { expr: operand }
                    if casts_affine =>
                {
                    self.expr(operand, Mode::Borrow);
                }
                _ => self.operands(expr, Mode::Borrow, affine),
            }
            wrap_moved(expr);
            return;
        }
        self.operands(expr, mode, affine);
    }

    /// Whether `expr` is a cast taking its affine operand: a cast makes a
    /// value of its own, and a `&mut` it passes on is reborrowed where its
    /// result is.
    fn casts_affine(&self, expr: &TirExpr) -> bool {
        match &expr.kind {
            TirExprKind::Convert { expr: operand, .. }
            | TirExprKind::Reinterpret { expr: operand } => {
                self.affine(operand) && !self.facts.mut_ref(operand.type_id)
            }
            _ => false,
        }
    }

    /// Walk the operands of `expr`, a value no place holds, read in `mode`.
    fn operands(&mut self, expr: &mut TirExpr, mode: Mode, affine: bool) {
        let casts_affine = self.casts_affine(expr);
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
            // Reify moves out of a binding of its own making, read once.
            TirExprKind::Move { .. } => {}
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
            TirExprKind::Convert { expr: operand, .. }
            | TirExprKind::Reinterpret { expr: operand }
                if casts_affine =>
            {
                self.expr(operand, Mode::Consume);
            }
            TirExprKind::Convert { expr: operand, .. }
            | TirExprKind::Reinterpret { expr: operand }
            | TirExprKind::TupleSpread { expr: operand }
            | TirExprKind::Widen { value: operand }
            | TirExprKind::VariantPayload { expr: operand, .. } => self.expr(operand, mode),
            // `is_moved` asks whether its place still holds a value.
            TirExprKind::Call { func, args, .. } => {
                let asks = func.is_intrinsic(Intrinsic::IsMoved);
                for arg in args.iter_mut() {
                    let mode = if asks {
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
                self.expr(past_deref_mut(base), field_base_mode(affine, mode));
            }
            TirExprKind::Index { expr: base, index } => {
                self.expr(base, Mode::Borrow);
                self.expr(index, Mode::Borrow);
            }
            TirExprKind::Block(block) => self.block(block, mode, Yield::Operand),
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branches(condition, then_branch, else_branch.as_deref_mut(), mode),
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                // A `matches` enters no arm that consumes.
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
                let holes = self.facts.template(*struct_type);
                for field in fields {
                    let mode = if holes {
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
            TirExprKind::TupleZip { expr: operand } => {
                let mode = self.expected(operand);
                self.expr(operand, mode);
            }
            TirExprKind::ListViewOf { value: operand, .. } => self.expr(operand, Mode::Borrow),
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
            TirExprKind::WithHandler { bindings, body, .. } => {
                for binding in bindings {
                    self.expr(&mut binding.handler, Mode::Consume);
                }
                let mode = match mode {
                    // Its body's value would outlive the handlers, and a lent
                    // place may not: the body ends in `()` instead.
                    Mode::Discard => {
                        if ![TypeTable::UNIT, TypeTable::NEVER].contains(&expr.type_id) {
                            expr.type_id = TypeTable::UNIT;
                            let unit = TirExprKind::Unit;
                            let unit = TirExpr::new(unit, TypeTable::UNIT, body.span);
                            let unit = TirStmtKind::Expr(unit);
                            body.stmts.push(TirStmt::new(unit, body.span));
                        }
                        Mode::Discard
                    }
                    Mode::Consume | Mode::Borrow => Mode::Consume,
                };
                self.valued_block(body, mode);
            }
            TirExprKind::ContextSlot { .. } | TirExprKind::WithContext { .. } => {
                unreachable!("effect dispatch mints a context after ownership is marked")
            }
        }
    }
}

/// Whether `expr`, no place of the body, reads what another owner holds: a
/// dereference, an element, or a field of either.
pub(crate) fn held_elsewhere(expr: &TirExpr) -> bool {
    if expr.marks().element {
        return true;
    }
    // A cast reads its operand where it stands.
    if let TirExprKind::Convert { expr: operand, .. } | TirExprKind::Reinterpret { expr: operand } =
        &expr.kind
    {
        return held_elsewhere(operand);
    }
    match step(expr) {
        Some((Step::Deref | Step::Index, _)) => true,
        Some((Step::Field, base)) => held_elsewhere(base),
        Some((Step::Payload | Step::Ref | Step::MutRef, _)) | None => false,
    }
}

fn wrap_moved(expr: &mut TirExpr) {
    let read = std::mem::replace(
        expr,
        TirExpr::new(TirExprKind::Unit, expr.type_id, expr.span),
    );
    *expr = read.moved();
    expr.mark(|marks| marks.unwritten = true);
}

#[cfg(test)]
mod tests {
    use super::{OwnershipFacts, mark_body};
    use crate::tir::{
        LetStorage, TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
    };
    use crate::token::Span;

    const INT: TypeId = TypeId(1);
    /// `affine struct Holder { r: &mut Int, n: i32 }`
    const HOLDER: TypeId = TypeId(2);
    const MUT_INT: TypeId = TypeId(3);
    const SHARED_HOLDER: TypeId = TypeId(4);

    struct Facts;

    impl OwnershipFacts for Facts {
        fn affine(&self, ty: TypeId) -> bool {
            ty == HOLDER || ty == MUT_INT
        }
        fn mut_ref(&self, ty: TypeId) -> bool {
            ty == MUT_INT
        }
        fn shared_ref(&self, ty: TypeId) -> bool {
            ty == SHARED_HOLDER
        }
        fn template(&self, _: TypeId) -> bool {
            false
        }
    }

    fn local(index: u32, type_id: TypeId) -> TirExpr {
        let name = format!("l{index}");
        TirExpr::new(TirExprKind::Local { index, name }, type_id, Span::default())
    }

    fn field(base: TirExpr, field_index: u32, type_id: TypeId) -> TirExpr {
        let kind = TirExprKind::FieldAccess {
            expr: Box::new(base),
            field_index,
        };
        TirExpr::new(kind, type_id, Span::default())
    }

    fn deref(reference: TirExpr, type_id: TypeId) -> TirExpr {
        let kind = TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: Box::new(reference),
        };
        TirExpr::new(kind, type_id, Span::default())
    }

    fn bind(local_index: u32, value: TirExpr) -> TirStmt {
        let type_id = value.type_id;
        let kind = TirStmtKind::Let {
            name: format!("l{local_index}"),
            local_index,
            value: Some(value),
            is_mut: false,
            type_id,
            storage: LetStorage::Planned,
        };
        TirStmt::new(kind, Span::default())
    }

    fn marked(stmts: Vec<TirStmt>) -> TirBlock {
        let mut body = TirBlock::new(stmts, Span::default());
        mark_body(&mut body, &Facts);
        body
    }

    fn bound_value(body: &TirBlock, at: usize) -> &TirExpr {
        let TirStmtKind::Let {
            value: Some(value), ..
        } = &body.stmts[at].kind
        else {
            panic!("statement {at} is a `let` with a value");
        };
        value
    }

    fn is_move(expr: &TirExpr) -> bool {
        matches!(expr.kind, TirExprKind::Move { .. })
    }

    /// `let y = h.r;` with `h: &Holder` copies the `&mut` out as a `&`.
    #[test]
    fn taken_mut_ref_behind_shared_ref_is_borrowed() {
        let read = field(deref(local(0, SHARED_HOLDER), HOLDER), 0, MUT_INT);
        read.mark(|marks| marks.taken = true);
        let body = marked(vec![bind(1, read)]);
        assert!(!is_move(bound_value(&body, 0)));
    }

    /// `let $op = h; let n = $op.n;` reads a copy out of the operand's
    /// binding, which borrows the operand.
    #[test]
    fn field_read_of_operand_binding_borrows_operand() {
        let operand = local(0, HOLDER);
        operand.mark(|marks| marks.operand = true);
        let body = marked(vec![
            bind(1, operand),
            bind(2, field(local(1, HOLDER), 1, INT)),
        ]);
        assert!(!is_move(bound_value(&body, 0)));
    }
}
