//! Whether each read a body evaluates takes ownership of its value (WEP:
//! Affine Types), decided over the TIR reify emits. A read of an affine place
//! in a position that takes ownership is wrapped in [`TirExprKind::Move`], and
//! a temporary a `let` keeps borrowed is marked `extended`.

use crate::hashmap::IndexMap;
use crate::tir::{TirBlock, TirExpr, TirExprKind, TirStmt, TirStmtKind, TirUnaryOp, TypeId};
use crate::tir_visitor::TirMutVisitor;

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
    /// reads first. Only reify writes an unlabeled block in value position.
    Operand,
}

/// What the position a lone expression stands in is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Root {
    /// It takes the value: a global's initializer, a field's default.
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
    Walk::new(facts).valued_block(body, Mode::Consume);
}

/// Mark `expr`, evaluated where no body is: a default, a global's initializer,
/// an associated constant.
pub(crate) fn mark_expr(expr: &mut TirExpr, root: Root, facts: &impl OwnershipFacts) {
    let mut walk = Walk::new(facts);
    let mode = match root {
        Root::Takes => Mode::Consume,
        Root::Stated => walk.expected(expr),
    };
    walk.expr(expr, mode);
}

/// A local, a closure's capture, a global, or a field path into one.
fn is_place(expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::Local { .. }
        | TirExprKind::Capture { .. }
        | TirExprKind::GlobalVarGet { .. } => true,
        TirExprKind::FieldAccess { expr: base, .. } => is_place(base),
        _ => false,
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
                self.facts.shared_ref(base.type_id) || self.through_shared(base)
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
            Some(Mode::Consume) | None => self.expected(value),
        };
        self.expr(value, mode);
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
                    Mode::Consume
                };
                self.expr(value, mode);
            }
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
        if expr.marks().element {
            return;
        }
        // A borrow reify left out of the tree is still a borrow's operand.
        let place = place || expr.marks().via_reference;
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
            // Only reify builds an unlabeled block in value position, around
            // an operand whose own operands it binds first; a kept borrow
            // reaches those through the reads of their locals.
            TirExprKind::Block(block) => {
                if let Some(TirStmtKind::Expr(value)) =
                    block.stmts.last_mut().map(|tail| &mut tail.kind)
                {
                    self.extend(value, place);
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
        let mode = if marks.via_reference {
            // What a reference refers to is borrowed through it.
            Mode::Borrow
        } else if marks.taken {
            Mode::Consume
        } else if self.facts.mut_ref(expr.type_id) && self.through_shared(expr) {
            // A `&mut` behind a `&` reads as a `&`.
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
            TirExprKind::Move { .. } => unreachable!("only this walk marks a move"),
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
            | TirExprKind::Widen { value: operand }
            | TirExprKind::VariantPayload { expr: operand, .. } => self.expr(operand, mode),
            // `is_moved` asks whether its place still holds a value.
            TirExprKind::Call { func, args, .. } => {
                let asks = func.is_builtin_named("is_moved");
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
            // Taking an affine field takes the aggregate holding it, and
            // reading any other field copies it out.
            TirExprKind::FieldAccess { expr: base, .. } => {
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
            TirExprKind::WithHandler { bindings, body, .. } => {
                for binding in bindings {
                    self.expr(&mut binding.handler, Mode::Consume);
                }
                self.valued_block(body, Mode::Consume);
            }
        }
    }
}

/// `Move`s taken off, their marks pushed onto what they move. `keep` keeps
/// the moves of an affine value, which the walk would mark too; without it,
/// every move and `extended` mark is taken off, as the walk finds the body.
struct Unwrap<'f, F> {
    keep: Option<&'f F>,
}

impl<F: OwnershipFacts> TirMutVisitor for Unwrap<'_, F> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        let outer = expr.marks();
        if let TirExprKind::Move { expr: inner } = &mut expr.kind {
            inner.mark(|marks| {
                marks.kept |= outer.kept;
                marks.taken |= outer.taken;
                marks.operand |= outer.operand;
            });
            // A `&mut` drops nothing, so whether one moves is the move check's
            // to compare, not drop elaboration's.
            let kept = self
                .keep
                .is_some_and(|facts| facts.affine(inner.type_id) && !facts.mut_ref(inner.type_id));
            if kept {
                expr.mark(|marks| *marks = crate::tir::ExprMarks::default());
            } else {
                let inner = std::mem::replace(
                    &mut **inner,
                    TirExpr::new(TirExprKind::Unit, expr.type_id, expr.span),
                );
                *expr = inner;
                self.visit_expr(expr);
                return;
            }
        }
        if self.keep.is_none() {
            expr.mark(|marks| marks.extended = false);
        }
        self.walk_expr(expr);
    }
}

fn canon_block(block: &TirBlock, facts: &impl OwnershipFacts) -> String {
    let mut block = block.clone();
    Unwrap { keep: Some(facts) }.visit_block(&mut block);
    format!("{block:?}")
}

fn canon_expr(expr: &TirExpr, facts: &impl OwnershipFacts) -> String {
    let mut expr = expr.clone();
    Unwrap { keep: Some(facts) }.visit_expr(&mut expr);
    format!("{expr:?}")
}

fn first_difference(reified: &str, walked: &str) -> String {
    let at = reified
        .bytes()
        .zip(walked.bytes())
        .position(|(a, b)| a != b)
        .unwrap_or(reified.len().min(walked.len()));
    let line = reified[..at]
        .rfind("line: ")
        .map_or("?", |i| &reified[i..(i + 24).min(at)]);
    let from = reified[..at]
        .char_indices()
        .rev()
        .nth(500)
        .map_or(0, |(i, _)| i);
    let window = |s: &str| {
        s.get(from..(at + 200).min(s.len()))
            .unwrap_or("")
            .to_string()
    };
    format!(
        "near {line}\n--- reify\n{}\n--- walk\n{}",
        window(reified),
        window(walked)
    )
}

fn report(reified: &str, walked: &str, site: &str) {
    assert!(
        reified == walked,
        "tir_ownership differs in {site}: {}",
        first_difference(reified, walked)
    );
}

/// Trace where the walk over `body`, with reify's marks stripped, marks it
/// otherwise than reify did.
pub(crate) fn check_body<F: OwnershipFacts>(body: &TirBlock, facts: &F, site: &str) {
    let mut stripped = body.clone();
    Unwrap::<F> { keep: None }.visit_block(&mut stripped);
    mark_body(&mut stripped, facts);
    report(
        &canon_block(body, facts),
        &canon_block(&stripped, facts),
        site,
    );
}

/// [`check_body`] for a lone expression.
pub(crate) fn check_expr<F: OwnershipFacts>(expr: &TirExpr, root: Root, facts: &F, site: &str) {
    let mut stripped = expr.clone();
    Unwrap::<F> { keep: None }.visit_expr(&mut stripped);
    mark_expr(&mut stripped, root, facts);
    report(
        &canon_expr(expr, facts),
        &canon_expr(&stripped, facts),
        site,
    );
}

fn wrap_moved(expr: &mut TirExpr) {
    let read = std::mem::replace(
        expr,
        TirExpr::new(TirExprKind::Unit, expr.type_id, expr.span),
    );
    *expr = read.moved();
}
