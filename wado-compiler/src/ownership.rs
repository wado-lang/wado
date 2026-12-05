//! Whether each expression a body evaluates takes ownership of its value
//! (WEP: Affine Types). [`tir_modes`] decides it over the reified body: drop
//! elaboration reads the moves it marks, and the move check where it takes a
//! value.

use crate::ast::{
    AssignTarget, AstId, AstVisitor, Block, Expr, IdentExpr, Literal, MethodCallExpr, Stmt,
    UnaryOp,
};
use crate::hashmap::IndexSet;
use crate::symbol::{Symbol, SymbolKind};

pub(crate) mod tir_modes;

/// Whether `call` is spelled as a tuple's `zip()`, which transposes the
/// receiver from its elements; its receiver's type decides whether it is one.
pub(crate) fn is_zip(call: &MethodCallExpr) -> bool {
    call.method == "zip" && call.args.is_empty()
}

/// Whether `symbol` is a variable, a local or a global: what
/// [`BodyFacts::names_variable`] asks of the symbol an identifier names.
pub(crate) fn is_variable(symbol: &Symbol) -> bool {
    matches!(symbol.kind, SymbolKind::Variable(_) | SymbolKind::Global(_))
}

/// What the places of a body read from its types.
pub(crate) trait BodyFacts {
    /// Whether `base` is a tuple, behind any references: its `t[0]` is its
    /// field `t.0`.
    fn indexes_tuple(&self, base: &Expr) -> bool;
    /// Whether `ident` names a variable, a local or a global, rather than a
    /// function or a case.
    fn names_variable(&self, ident: &IdentExpr) -> bool;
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
/// `t[0]`, which is its field `t.0`.
pub(crate) fn field_step<'e>(
    expr: &'e Expr,
    facts: &impl BodyFacts,
) -> Option<(&'e Expr, &'e str)> {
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

/// The temporaries `value`, a `let`'s initializer, borrows where the `let`
/// keeps the borrow, which live as long as the `let`'s scope rather than its
/// statement: Rust's temporary lifetime extension, a rule of the syntax.
pub(crate) fn extended_temporaries(value: &Expr, facts: &impl BodyFacts) -> IndexSet<AstId> {
    let mut found = IndexSet::default();
    extend(value, false, facts, &mut found);
    found
}

/// [`extended_temporaries`] of every `let` in `body`, closures included.
pub(crate) fn body_extended_temporaries(body: &Block, facts: &impl BodyFacts) -> IndexSet<AstId> {
    struct Lets<'f, F> {
        facts: &'f F,
        found: IndexSet<AstId>,
    }
    impl<'ast, F: BodyFacts> AstVisitor<'ast> for Lets<'_, F> {
        fn visit_stmt(&mut self, stmt: &'ast Stmt) {
            if let Stmt::Let(l) = stmt
                && let Some(value) = &l.value
            {
                extend(value, false, self.facts, &mut self.found);
            }
            crate::ast::walk_stmt(self, stmt);
        }
    }
    let mut lets = Lets {
        facts,
        found: IndexSet::default(),
    };
    lets.visit_block(body);
    lets.found
}

/// Record the temporaries `expr`, a `let`'s initializer or an operand it
/// keeps, borrows where the `let` keeps the borrow: the operand of a borrow,
/// through a literal's operands and a cast, and what a field read or a
/// dereference of a kept borrow's operand reads from. `place`: `expr` is a
/// kept borrow's operand.
fn extend(expr: &Expr, place: bool, facts: &impl BodyFacts, found: &mut IndexSet<AstId>) {
    match expr {
        Expr::Unary(u) if matches!(u.op, UnaryOp::Ref | UnaryOp::MutRef) => {
            extend(&u.expr, true, facts, found);
        }
        Expr::Unary(u) if place && u.op == UnaryOp::Deref => extend(&u.expr, true, facts, found),
        Expr::FieldAccess(fa) if place => extend(&fa.expr, true, facts, found),
        Expr::Cast(c) => extend(&c.expr, place, facts, found),
        Expr::StructLiteral(_) | Expr::TupleLiteral(_) => {
            if place {
                found.insert(expr.id());
            }
            for operand in operands(expr) {
                extend(operand, false, facts, found);
            }
        }
        // A constant index into a tuple is its field.
        Expr::Index(ix) if place && facts.indexes_tuple(&ix.expr) => {
            extend(&ix.expr, true, facts, found);
        }
        // An element is a place in what it is read from, not a temporary.
        Expr::Index(_) => {}
        _ if place && place_path(expr, facts).is_none() => {
            found.insert(expr.id());
        }
        _ => {}
    }
}

/// The operands of `expr`, in evaluation order. A construct whose children are
/// bodies rather than operands (a block, a branch, a match arm, a closure)
/// has none: its walk is control flow.
pub(crate) fn operands(expr: &Expr) -> Vec<&Expr> {
    match expr {
        Expr::Call(call) => std::iter::once(&call.callee).chain(&call.args).collect(),
        Expr::MethodCall(mc) => std::iter::once(&mc.receiver).chain(&mc.args).collect(),
        Expr::StaticMethodCall(smc) => smc.args.iter().collect(),
        Expr::Unary(u) => vec![&u.expr],
        Expr::Binary(b) => vec![&b.left, &b.right],
        Expr::CompoundAssign(a) => vec![&a.target, &a.value],
        Expr::Assign(a) => match &a.target {
            AssignTarget::Place(target) => vec![target, &a.value],
            AssignTarget::Destructuring { places, .. } => {
                std::iter::once(&a.value).chain(places).collect()
            }
        },
        Expr::ComparisonChain(c) => std::iter::once(&c.first)
            .chain(c.comparisons.iter().map(|cmp| &cmp.right))
            .collect(),
        Expr::Index(ix) => vec![&ix.expr, &ix.index],
        Expr::FieldAccess(fa) => vec![&fa.expr],
        Expr::Cast(c) => vec![&c.expr],
        Expr::Spread(inner, _) => vec![&**inner],
        Expr::TryOp(t) => vec![&t.expr],
        Expr::StructLiteral(s) => s
            .spreads
            .iter()
            .map(|spread| &*spread.expr)
            .chain(s.fields.iter().map(|field| &field.value))
            .collect(),
        Expr::TupleLiteral(t) => t.elements.iter().collect(),
        Expr::TupleComprehension(c) => vec![&c.iterable, &c.body],
        Expr::TemplateString(ts) => ts.interpolations().collect(),
        Expr::TaggedTemplate(t) => t.template.interpolations().collect(),
        Expr::Range(r) => vec![&r.start, &r.end],
        Expr::Matches(m) => std::iter::once(&m.expr).chain(&m.guard).collect(),
        Expr::WithHandler(w) => w.handlers.iter().map(|h| &h.handler).collect(),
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
