//! Whether each expression a body evaluates takes ownership of its value
//! (WEP: Affine Types), decided over the AST for the move check. Drop
//! elaboration reads the marks `tir_ownership` decides over TIR instead, until
//! the move check reads them too.

use crate::ast::{
    AssignTarget, AstId, Block, CastExpr, Condition, ConditionElement, Expr, IdentExpr, Literal,
    MatchArm, Pattern, Stmt, UnaryOp,
};
use crate::hashmap::{IndexMap, IndexSet};
use crate::symbol::{Symbol, SymbolKind};

/// Whether `symbol` is a variable, a local or a global: what
/// [`BodyFacts::names_variable`] asks of the symbol an identifier names.
pub(crate) fn is_variable(symbol: &Symbol) -> bool {
    matches!(symbol.kind, SymbolKind::Variable(_) | SymbolKind::Global(_))
}

/// What the modes of a body read from its types.
pub(crate) trait BodyFacts {
    /// Whether the method call `call` takes its receiver by value.
    fn consumes_receiver(&self, call: AstId) -> bool;
    /// Whether `base[i]` subscripts a tuple, whose `t[0]` is its field `t.0`.
    fn indexes_tuple(&self, base: &Expr) -> bool;
    /// Whether the value of `expr` is move-only.
    fn is_affine(&self, expr: AstId) -> bool;
    /// Whether `expr` is a `&mut`. A `&mut` behind a `&` reads as a `&`, so
    /// one that is was reached through writable steps alone.
    fn is_mut_ref(&self, expr: AstId) -> bool;
    /// Whether `ident` names a variable, a local or a global, rather than a
    /// function or a case.
    fn names_variable(&self, ident: &IdentExpr) -> bool;
    /// Whether the `for` at `for_of` advances the iterator in its operand's
    /// place, which it then reaches through rather than takes.
    fn walks_in_place(&self, for_of: AstId) -> bool;
    /// Whether `cast` reinterprets its operand ([`TypeTable::reinterprets`]),
    /// so a cast of a place is that place.
    fn reinterprets(&self, cast: &CastExpr) -> bool;
}

/// The place `expr` names past the casts that reinterpret it.
pub(crate) fn past_reinterprets<'e>(mut expr: &'e Expr, facts: &impl BodyFacts) -> &'e Expr {
    while let Expr::Cast(cast) = expr
        && facts.reinterprets(cast)
    {
        expr = &cast.expr;
    }
    expr
}

/// A place a body reads: a binding and the field path into it (`h.f.g`).
pub(crate) struct PlacePath<'e> {
    pub(crate) root: &'e IdentExpr,
    pub(crate) fields: Vec<&'e str>,
}

impl PlacePath<'_> {
    pub(crate) fn owned_fields(&self) -> Vec<String> {
        self.fields.iter().map(|f| (*f).to_string()).collect()
    }
}

/// The place `expr` names, if it names one.
pub(crate) fn place_path<'e>(expr: &'e Expr, facts: &impl BodyFacts) -> Option<PlacePath<'e>> {
    let expr = past_reinterprets(expr, facts);
    if let Expr::Ident(root) = expr {
        return facts.names_variable(root).then(|| PlacePath {
            root,
            fields: Vec::new(),
        });
    }
    let (base, field) = field_step(expr, facts)?;
    let mut path = place_path(base, facts)?;
    path.fields.push(field);
    Some(path)
}

/// The aggregate `expr` reads a field of, and the field: `h.f`, or a tuple's
/// `t[0]`, which is its field `t.0`. The aggregate is past the casts that
/// reinterpret it.
pub(crate) fn field_step<'e>(
    expr: &'e Expr,
    facts: &impl BodyFacts,
) -> Option<(&'e Expr, &'e str)> {
    let (base, field) = written_field_step(expr, facts)?;
    Some((past_reinterprets(base, facts), field))
}

fn written_field_step<'e>(expr: &'e Expr, facts: &impl BodyFacts) -> Option<(&'e Expr, &'e str)> {
    match expr {
        Expr::FieldAccess(fa) => Some((&fa.expr, &fa.field)),
        Expr::Index(ix) if facts.indexes_tuple(&ix.expr) => {
            let Expr::Literal(lit) = &ix.index else {
                return None;
            };
            let Literal::Number(digits) = &lit.value else {
                return None;
            };
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // `t[00]` is `t.0` too.
            let unpadded = digits.trim_start_matches('0');
            let field = if unpadded.is_empty() {
                &digits[digits.len() - 1..]
            } else {
                unpadded
            };
            Some((&ix.expr, field))
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OperandMode {
    /// The position takes ownership: a `let`, an argument, an aggregate's
    /// element.
    Consume,
    /// The position references the value: `&x`, an operator's operand, a
    /// template hole.
    Borrow,
}

/// What an operand's position is, before its context is known.
#[derive(Clone, Copy)]
enum Position {
    Is(OperandMode),
    /// What the enclosing position is: a cast and a spread convert for free,
    /// so they move where their result moves.
    Inherit,
    /// A field's base: taking an affine field takes the aggregate holding it,
    /// and reading any other field copies it out.
    Projection,
    /// What the call's dispatch decides: a by-value `self` consumes, and
    /// reborrows a `&mut` as an [`Self::Expected`] position does.
    Receiver,
    /// A position whose type is stated: a parameter, a field, an assigned
    /// place, an annotated `let`, a `return`. A `&mut` is reborrowed there, so the
    /// original stays usable, as it is where a pattern or a loop reaches
    /// through it: a scrutinee, a `for`'s iterable.
    Expected,
}

/// The mode of every expression a body evaluates. A place is evaluated whole,
/// so what it projects from has no mode.
pub(crate) struct Modes {
    modes: IndexMap<AstId, OperandMode>,
    extended: IndexSet<AstId>,
}

impl Modes {
    /// Whether `expr` is a temporary a `let` keeps borrowed, which lives as
    /// long as the `let`'s scope rather than its statement: Rust's temporary
    /// lifetime extension. The move check scopes exactly these.
    pub(crate) fn extended(&self, expr: &Expr) -> bool {
        self.extended.contains(&expr.id())
    }

    /// The mode of `expr`, which the body these modes were taken of
    /// evaluates.
    pub(crate) fn of(&self, expr: &Expr) -> OperandMode {
        *self
            .modes
            .get(&expr.id())
            .expect("the body walk gives every expression a mode")
    }

    /// Whether `expr` is a place the body moves its affine value out of. The
    /// move check moves exactly these. `expr` may be one the body does not
    /// evaluate on its own: a projection's base, or no expression of this body.
    pub(crate) fn moves(&self, expr: &Expr, facts: &impl BodyFacts) -> bool {
        place_path(expr, facts).is_some() && self.takes(expr, facts)
    }

    /// Whether the body takes ownership of the affine value of `expr`, which
    /// a place holds or not.
    pub(crate) fn takes(&self, expr: &Expr, facts: &impl BodyFacts) -> bool {
        self.modes.get(&expr.id()) == Some(&OperandMode::Consume) && facts.is_affine(expr.id())
    }
}

/// The modes of `body`, a function's or a test's, closures included. An item
/// declared inside it has a body of its own.
pub(crate) fn body_modes(body: &Block, facts: &impl BodyFacts) -> Modes {
    let mut walk = ModeWalk {
        facts,
        modes: IndexMap::default(),
        extended: IndexSet::default(),
        labels: Vec::new(),
    };
    walk.block(body);
    Modes {
        modes: walk.modes,
        extended: walk.extended,
    }
}

/// The modes of a parameter's default, a position of the parameter's type: a
/// `&mut` reborrows. No `let` keeps a temporary it borrows, which drops as the
/// call's statement ends.
pub(crate) fn default_modes(default: &Expr, facts: &impl BodyFacts) -> Modes {
    expression_modes(facts, |walk| {
        let mode = walk.expected(default);
        walk.expr(default, mode);
    })
}

fn expression_modes<F: BodyFacts>(facts: &F, walk: impl FnOnce(&mut ModeWalk<'_, F>)) -> Modes {
    let mut modes = ModeWalk {
        facts,
        modes: IndexMap::default(),
        extended: IndexSet::default(),
        labels: Vec::new(),
    };
    walk(&mut modes);
    Modes {
        modes: modes.modes,
        extended: modes.extended,
    }
}

struct ModeWalk<'f, F> {
    facts: &'f F,
    modes: IndexMap<AstId, OperandMode>,
    extended: IndexSet<AstId>,
    /// The labeled blocks around the walk, innermost last, each with the mode
    /// its value is evaluated in, which a `break` to it yields in.
    labels: Vec<(String, OperandMode)>,
}

impl<F: BodyFacts> ModeWalk<'_, F> {
    fn block(&mut self, block: &Block) {
        self.valued_block(block, OperandMode::Consume);
    }

    fn labeled(&mut self, label: &str, block: &Block, mode: OperandMode) {
        self.labels.push((label.to_string(), mode));
        self.valued_block(block, mode);
        self.labels.pop();
    }

    /// A block whose last statement is its value, evaluated in `mode`: a `&mut`
    /// it yields where its enclosing expression is reborrowed is reborrowed
    /// too, as a branch of an `if` or a `match` is.
    fn valued_block(&mut self, block: &Block, mode: OperandMode) {
        let Some((tail, init)) = block.stmts.split_last() else {
            return;
        };
        for stmt in init {
            self.stmt(stmt);
        }
        match tail {
            Stmt::Expr(e) => self.expr(&e.expr, self.tail(&e.expr, mode)),
            Stmt::If(s) => {
                self.branches(&s.condition, &s.then_block, s.else_block.as_ref(), mode);
            }
            Stmt::Match(m) => self.match_arms(&m.expr, &m.arms, mode),
            Stmt::LabeledBlock(lb) => self.labeled(&lb.label, &lb.block, mode),
            _ => self.stmt(tail),
        }
    }

    fn tail(&self, value: &Expr, mode: OperandMode) -> OperandMode {
        match mode {
            OperandMode::Borrow => self.expected(value),
            OperandMode::Consume => OperandMode::Consume,
        }
    }

    fn stmt(&mut self, stmt: &Stmt) {
        use OperandMode::{Borrow, Consume};
        match stmt {
            Stmt::Let(l) => {
                if let Some(value) = &l.value {
                    self.extend(value, false);
                    // A pattern that binds no name to the whole value reaches
                    // through it, as a scrutinee does.
                    let binds_whole =
                        matches!(l.pattern, Pattern::Ident { .. } | Pattern::MutIdent { .. });
                    let mode = if l.ty.is_some() || !binds_whole {
                        self.expected(value)
                    } else {
                        Consume
                    };
                    self.expr(value, mode);
                }
                if let Some(eb) = &l.else_block {
                    self.block(eb);
                }
            }
            Stmt::Expr(e) => self.expr(&e.expr, Consume),
            Stmt::Return(r) => {
                if let Some(value) = &r.value {
                    self.expr(value, self.expected(value));
                }
            }
            Stmt::TaskReturn(t) => self.expr(&t.value, Consume),
            Stmt::Break(b) => {
                if let Some(value) = &b.value {
                    let target = self
                        .labels
                        .iter()
                        .rev()
                        .find(|(label, _)| Some(label) == b.label.as_ref())
                        .map_or(Consume, |&(_, mode)| mode);
                    self.expr(value, self.tail(value, target));
                }
            }
            Stmt::If(s) => {
                self.branches(&s.condition, &s.then_block, s.else_block.as_ref(), Consume);
            }
            Stmt::While(s) => {
                self.condition(&s.condition);
                self.block(&s.body);
            }
            Stmt::Loop(s) => self.block(&s.body),
            Stmt::For(s) => {
                if let Some(init) = &s.init {
                    self.stmt(init);
                }
                if let Some(condition) = &s.condition {
                    self.condition(condition);
                }
                if let Some(update) = &s.update {
                    self.expr(update, Borrow);
                }
                self.block(&s.body);
            }
            Stmt::ForOf(s) => {
                let mode = if self.facts.walks_in_place(s.id) {
                    Borrow
                } else {
                    self.expected(&s.iterable)
                };
                self.expr(&s.iterable, mode);
                self.block(&s.body);
            }
            Stmt::Match(m) => self.match_arms(&m.expr, &m.arms, Consume),
            Stmt::Assert(a) => {
                self.expr(&a.condition, Borrow);
                if let Some(message) = &a.message {
                    self.expr(message, Borrow);
                }
            }
            Stmt::LabeledBlock(lb) => self.labeled(&lb.label, &lb.block, Consume),
            Stmt::Continue(_) | Stmt::Item(_) | Stmt::Error(_) => {}
        }
    }

    /// Record the temporaries `expr`, a `let`'s initializer or an operand it
    /// keeps, borrows where the `let` keeps the borrow: the operand of a
    /// borrow, through a literal's operands and a cast, and what a field read
    /// or a dereference of a kept borrow's operand reads from. `place`: `expr`
    /// is a kept borrow's operand.
    fn extend(&mut self, expr: &Expr, place: bool) {
        match expr {
            Expr::Unary(u) if matches!(u.op, UnaryOp::Ref | UnaryOp::MutRef) => {
                self.extend(&u.expr, true);
            }
            Expr::Unary(u) if place && u.op == UnaryOp::Deref => self.extend(&u.expr, true),
            Expr::FieldAccess(fa) if place => self.extend(&fa.expr, true),
            Expr::Cast(c) => self.extend(&c.expr, place),
            Expr::StructLiteral(_) | Expr::TupleLiteral(_) => {
                if place {
                    self.extended.insert(expr.id());
                }
                for (operand, _) in positions(expr) {
                    self.extend(operand, false);
                }
            }
            // A constant index into a tuple is its field.
            Expr::Index(ix) if place && self.facts.indexes_tuple(&ix.expr) => {
                self.extend(&ix.expr, true);
            }
            // An element is a place in what it is read from, not a temporary.
            Expr::Index(_) => {}
            _ if place && place_path(expr, self.facts).is_none() => {
                self.extended.insert(expr.id());
            }
            _ => {}
        }
    }

    /// A `let` in a condition consumes its scrutinee on the path it matches.
    fn condition(&mut self, condition: &Condition) {
        match condition {
            Condition::Expr(e) => self.expr(e, OperandMode::Borrow),
            Condition::LetChain { elements, .. } => {
                for element in elements {
                    match element {
                        ConditionElement::Let { expr, .. } => self.expr(expr, self.expected(expr)),
                        ConditionElement::Expr(e) => self.expr(e, OperandMode::Borrow),
                    }
                }
            }
        }
    }

    fn branches(
        &mut self,
        condition: &Condition,
        then_block: &Block,
        else_block: Option<&Block>,
        mode: OperandMode,
    ) {
        self.condition(condition);
        self.valued_block(then_block, mode);
        if let Some(eb) = else_block {
            self.valued_block(eb, mode);
        }
    }

    /// A scrutinee is consumed as an arm is entered, and an arm's body is the
    /// match's value, evaluated in `mode`. A guard sees the arm's bindings by
    /// reference.
    fn match_arms(&mut self, scrutinee: &Expr, arms: &[MatchArm], mode: OperandMode) {
        self.expr(scrutinee, self.expected(scrutinee));
        for arm in arms {
            if let Some(guard) = &arm.guard {
                self.expr(guard, OperandMode::Borrow);
            }
            self.expr(&arm.body, self.tail(&arm.body, mode));
        }
    }

    fn expr(&mut self, expr: &Expr, mode: OperandMode) {
        self.modes.insert(expr.id(), mode);
        if place_path(expr, self.facts).is_some() {
            return;
        }
        match expr {
            Expr::Block(block) => self.valued_block(block, mode),
            Expr::LabeledBlock(lb) => self.labeled(&lb.label, &lb.block, mode),
            Expr::If(if_expr) => self.branches(
                &if_expr.condition,
                &if_expr.then_block,
                if_expr.else_block.as_ref(),
                mode,
            ),
            Expr::Match(m) => self.match_arms(&m.expr, &m.arms, mode),
            Expr::Closure(closure) => self.expr(&closure.body, OperandMode::Consume),
            Expr::WithHandler(w) => {
                self.operands(expr, mode);
                self.block(&w.body);
            }
            Expr::Call(_)
            | Expr::MethodCall(_)
            | Expr::StaticMethodCall(_)
            | Expr::Unary(_)
            | Expr::Binary(_)
            | Expr::CompoundAssign(_)
            | Expr::Assign(_)
            | Expr::ComparisonChain(_)
            | Expr::Index(_)
            | Expr::FieldAccess(_)
            | Expr::Cast(_)
            | Expr::Spread(..)
            | Expr::TryOp(_)
            | Expr::StructLiteral(_)
            | Expr::TupleLiteral(_)
            | Expr::TupleComprehension(_)
            | Expr::TemplateString(_)
            | Expr::TaggedTemplate(_)
            | Expr::Range(_)
            | Expr::Matches(_)
            | Expr::Ident(_)
            | Expr::Literal(_)
            | Expr::Error(_) => self.operands(expr, mode),
        }
    }

    fn expected(&self, operand: &Expr) -> OperandMode {
        if self.facts.is_mut_ref(operand.id()) {
            OperandMode::Borrow
        } else {
            OperandMode::Consume
        }
    }

    fn operands(&mut self, expr: &Expr, mode: OperandMode) {
        for (operand, position) in positions(expr) {
            let operand_mode = match position {
                Position::Is(operand_mode) => operand_mode,
                Position::Inherit => mode,
                Position::Projection
                    if mode == OperandMode::Consume && self.facts.is_affine(expr.id()) =>
                {
                    OperandMode::Consume
                }
                Position::Projection => OperandMode::Borrow,
                Position::Receiver if self.facts.consumes_receiver(expr.id()) => {
                    self.expected(operand)
                }
                Position::Receiver => OperandMode::Borrow,
                Position::Expected => self.expected(operand),
            };
            self.expr(operand, operand_mode);
        }
    }
}

/// The operands of `expr`, in evaluation order. A construct whose children are
/// bodies rather than operands (a block, a branch, a match arm, a closure)
/// has none: its walk is control flow.
pub(crate) fn operands(expr: &Expr) -> impl Iterator<Item = &Expr> {
    positions(expr).into_iter().map(|(operand, _)| operand)
}

fn positions(expr: &Expr) -> Vec<(&Expr, Position)> {
    use OperandMode::{Borrow, Consume};
    let consume = Position::Is(Consume);
    let borrow = Position::Is(Borrow);
    let expected = Position::Expected;
    match expr {
        Expr::Call(call) => std::iter::once((&call.callee, borrow))
            .chain(call.args.iter().map(|arg| (arg, expected)))
            .collect(),
        Expr::MethodCall(mc) => std::iter::once((&mc.receiver, Position::Receiver))
            .chain(mc.args.iter().map(|arg| (arg, expected)))
            .collect(),
        Expr::StaticMethodCall(smc) => smc.args.iter().map(|arg| (arg, expected)).collect(),
        // `unchecked` marks the call it wraps, and is that call's position.
        Expr::Unary(u) if u.op == UnaryOp::Unchecked => vec![(&u.expr, Position::Inherit)],
        Expr::Unary(u) => vec![(&u.expr, borrow)],
        Expr::Binary(b) => vec![(&b.left, borrow), (&b.right, borrow)],
        Expr::CompoundAssign(a) => vec![(&a.target, borrow), (&a.value, borrow)],
        Expr::Assign(a) => match &a.target {
            AssignTarget::Place(target) => vec![(target, borrow), (&a.value, expected)],
            AssignTarget::Destructuring { places, .. } => std::iter::once((&a.value, consume))
                .chain(places.iter().map(|place| (place, borrow)))
                .collect(),
        },
        Expr::ComparisonChain(c) => std::iter::once((&c.first, borrow))
            .chain(c.comparisons.iter().map(|cmp| (&cmp.right, borrow)))
            .collect(),
        Expr::Index(ix) => vec![(&ix.expr, borrow), (&ix.index, borrow)],
        Expr::FieldAccess(fa) => vec![(&fa.expr, Position::Projection)],
        Expr::Cast(c) => vec![(&c.expr, Position::Inherit)],
        Expr::Spread(inner, _) => vec![(&**inner, Position::Inherit)],
        Expr::TryOp(t) => vec![(&t.expr, consume)],
        Expr::StructLiteral(s) => s
            .spreads
            .iter()
            .map(|spread| (&*spread.expr, consume))
            .chain(s.fields.iter().map(|field| (&field.value, expected)))
            .collect(),
        Expr::TupleLiteral(t) => t.elements.iter().map(|el| (el, expected)).collect(),
        Expr::TupleComprehension(c) => vec![(&c.iterable, consume), (&c.body, consume)],
        Expr::TemplateString(ts) => ts.interpolations().map(|hole| (hole, borrow)).collect(),
        Expr::TaggedTemplate(t) => t
            .template
            .interpolations()
            .map(|hole| (hole, borrow))
            .collect(),
        Expr::Range(r) => vec![(&r.start, borrow), (&r.end, borrow)],
        Expr::Matches(m) => std::iter::once(&m.expr)
            .chain(&m.guard)
            .map(|operand| (operand, borrow))
            .collect(),
        Expr::WithHandler(w) => w.handlers.iter().map(|h| (&h.handler, consume)).collect(),
        Expr::Ident(_)
        | Expr::Literal(_)
        | Expr::Block(_)
        | Expr::LabeledBlock(_)
        | Expr::If(_)
        | Expr::Match(_)
        | Expr::Closure(_)
        | Expr::Error(_) => Vec::new(),
    }
}
