//! Whether each read a body evaluates takes ownership of its value (WEP:
//! Affine Types), decided over the body's TIR. A read of an affine place in a
//! position that takes ownership is wrapped in [`TirExprKind::Move`], and a
//! temporary a `let` keeps borrowed is marked `extended`. Drop elaboration and
//! the move check read these marks and nothing else.

use crate::tir::{
    Bound, FunctionRef, TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind, TirUnaryOp, TypeId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The position takes ownership: a `let`, an argument, an aggregate's
    /// element.
    Consume,
    /// The position references the value: `&x`, an operator's operand.
    Borrow,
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
    }
    .valued_block(body, Mode::Consume);
}

/// Mark `expr`, evaluated where no body is: a default, a global's initializer,
/// an associated constant.
pub(crate) fn mark_expr(expr: &mut TirExpr, facts: &Facts<'_>) {
    Walk {
        facts,
        labels: Vec::new(),
    }
    .expr(expr, Mode::Consume);
}

/// Whether `expr` names a place: a local, a capture or a global, whole or down
/// a path of field reads.
pub(crate) fn is_place(expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::Local { .. } | TirExprKind::Capture { .. } | TirExprKind::GlobalVarGet { .. } => {
            true
        }
        TirExprKind::FieldAccess { expr, .. } => is_place(expr),
        _ => false,
    }
}

struct Walk<'f, 't> {
    facts: &'f Facts<'t>,
    /// The labeled blocks around the walk, innermost last, each with the mode
    /// its value is evaluated in, which a `break` to it yields in.
    labels: Vec<(String, Mode)>,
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

    fn tail(&self, value: &TirExpr, mode: Mode) -> Mode {
        match mode {
            Mode::Borrow => self.expected(value),
            Mode::Consume => Mode::Consume,
        }
    }

    /// A block whose last statement is its value, evaluated in `mode`.
    fn valued_block(&mut self, block: &mut TirBlock, mode: Mode) {
        let Some((tail, init)) = block.stmts.split_last_mut() else {
            return;
        };
        for stmt in init {
            self.stmt(stmt);
        }
        match &mut tail.kind {
            TirStmtKind::Expr(e) => {
                let mode = self.tail(e, mode);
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
            // Only reify builds an unlabeled block in value position, around a
            // literal whose operands it binds first to keep their order.
            TirExprKind::Block(block) => {
                let (tail, init) = block
                    .stmts
                    .split_last_mut()
                    .expect("a valued block ends in its value");
                for stmt in init {
                    if let TirStmtKind::Let {
                        value: Some(value), ..
                    } = &mut stmt.kind
                    {
                        self.extend(value, false);
                    }
                }
                if let TirStmtKind::Expr(value) = &mut tail.kind {
                    self.extend(value, place);
                }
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
            if mode == Mode::Consume && self.affine(expr) {
                let read = std::mem::replace(
                    expr,
                    TirExpr::new(TirExprKind::Unit, expr.type_id, expr.span),
                );
                *expr = read.moved();
            }
            return;
        }
        let affine = self.affine(expr);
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
                let mode = if mode == Mode::Consume && affine {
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
            TirExprKind::Block(block) => self.valued_block(block, mode),
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.branches(condition, then_branch, else_branch.as_deref_mut(), mode),
            TirExprKind::Match { expr: scrutinee, arms } => {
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
            TirExprKind::Closure { body, .. } => self.expr(body, Mode::Consume),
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
    }
}

// TEMPORARY: compares the marks this pass makes with the ones reify made from
// the AST modes. Deleted once they agree everywhere.
pub(crate) mod differential {
    use super::{Facts, mark_body, mark_expr};
    use crate::tir::{TirBlock, TirExpr, TirExprKind};
    use crate::tir_visitor::{TirMutVisitor, TirRefVisitor};

    struct Signature<'f, 't> {
        facts: &'f Facts<'t>,
        seen: Vec<(&'static str, String)>,
    }

    impl TirRefVisitor for Signature<'_, '_> {
        fn visit_expr(&mut self, expr: &TirExpr) {
            let (node, moved, extended) = match &expr.kind {
                // Reify hands on a `&mut` it bound itself, which the pass
                // reborrows: either leaves the dead local as it is.
                TirExprKind::Move { expr: inner } => (
                    &**inner,
                    (self.facts.is_affine)(inner.type_id)
                        && !(matches!(&inner.kind, TirExprKind::Local { name, .. } if name.starts_with('$'))
                            && (self.facts.is_mut_ref)(inner.type_id)),
                    expr.marks().extended || inner.marks().extended,
                ),
                _ => (expr, false, expr.marks().extended),
            };
            let token = match (moved, extended) {
                (true, true) => "ME",
                (true, false) => "M",
                // A `let`'s value itself is no temporary, whatever reify marked.
                (false, true) if node.marks().bound.is_some() => ".",
                (false, true) => "E",
                (false, false) => ".",
            };
            let shown: String = format!(
                "{} {:?} {:?}",
                node.span.location(),
                node.marks(),
                node.kind
            )
                .chars()
                .take(300)
                .collect();
            self.seen.push((token, shown));
            self.walk_expr(node);
        }
    }

    struct Strip;

    impl TirMutVisitor for Strip {
        fn visit_expr(&mut self, expr: &mut TirExpr) {
            self.walk_expr(expr);
            let outer = expr.marks();
            if let TirExprKind::Move { expr: inner } = &mut expr.kind {
                let inner = std::mem::replace(
                    &mut **inner,
                    TirExpr::new(TirExprKind::Unit, expr.type_id, expr.span),
                );
                inner.mark(|marks| {
                    marks.bound = marks.bound.or(outer.bound);
                    marks.via_reference |= outer.via_reference;
                    marks.extended |= outer.extended;
                });
                *expr = inner;
            }
            expr.mark(|marks| marks.extended = false);
        }
    }

    fn enabled() -> bool {
        std::env::var_os("WADO_OWN_DIFF").is_some()
    }

    fn compare(what: &str, reified: &[(&'static str, String)], marked: &[(&'static str, String)]) {
        assert_eq!(reified.len(), marked.len(), "own-diff {what}: shapes differ");
        for (a, b) in reified.iter().zip(marked) {
            if a.0 != b.0 {
                crate::compiler_trace!(
                    "own-diff",
                    "{what}: reify `{}` pass `{}` at {}",
                    a.0,
                    b.0,
                    a.1
                );
            }
        }
    }

    pub(crate) fn block(what: &str, reified: &TirBlock, facts: &Facts<'_>) {
        if !enabled() {
            return;
        }
        let mut before = Signature { facts, seen: Vec::new() };
        before.visit_block(reified);
        let mut ours = reified.clone();
        Strip.visit_block(&mut ours);
        mark_body(&mut ours, facts);
        let mut after = Signature { facts, seen: Vec::new() };
        after.visit_block(&ours);
        compare(what, &before.seen, &after.seen);
    }

    pub(crate) fn expr(what: &str, reified: &TirExpr, facts: &Facts<'_>) {
        if !enabled() {
            return;
        }
        let mut before = Signature { facts, seen: Vec::new() };
        before.visit_expr(reified);
        let mut ours = reified.clone();
        Strip.visit_expr(&mut ours);
        mark_expr(&mut ours, facts);
        let mut after = Signature { facts, seen: Vec::new() };
        after.visit_expr(&ours);
        compare(what, &before.seen, &after.seen);
    }
}
