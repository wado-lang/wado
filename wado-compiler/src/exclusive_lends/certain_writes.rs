//! What a call certainly writes: the places its callee writes on every path that
//! returns, through the calls that one makes too.

use super::place::{Named, Place, Storage, named, names_one_cell};
use crate::ast::{
    AstId, AstVisitor, BinaryExpr, Condition, Expr, Function, IfExpr, MatchExpr, Param, SelfKind,
    Stmt, UnaryOp, walk_expr, walk_stmt,
};
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::RefKind;
use crate::semantics::Semantics;
use crate::source_place;
use crate::type_table::TypeTable;
use std::rc::Rc;

pub(super) struct CertainWrites<'a> {
    sem: &'a Semantics,
    /// By function, the places it writes, each rooted at a parameter or a
    /// `global`. A function still being read has none, so a recursive call
    /// adds nothing.
    of: IndexMap<AstId, Rc<IndexSet<Place>>>,
}

/// A place a call writes, as the caller names it.
pub(super) struct Written {
    pub(super) place: Place,
    /// The expression lent to the call that it writes through, or `None` for a
    /// route of the callee's own.
    pub(super) through: Option<AstId>,
}

impl<'a> CertainWrites<'a> {
    pub(super) fn new(sem: &'a Semantics) -> Self {
        Self {
            sem,
            of: IndexMap::default(),
        }
    }

    /// The places `call` writes.
    pub(super) fn written(&mut self, call: &'a Expr) -> Vec<Written> {
        let Some(callee) = self.sem.callee_body_at(call) else {
            return Vec::new();
        };
        let args: Vec<&Expr> = match call {
            Expr::Call(call) => call.args.iter().collect(),
            Expr::StaticMethodCall(call) => call.args.iter().collect(),
            Expr::MethodCall(call) => std::iter::once(&call.receiver).chain(&call.args).collect(),
            _ => unreachable!("only a call has a callee"),
        };
        let places = self.of(callee);
        places
            .iter()
            .filter_map(|place| {
                let param = (callee.params.iter()).position(|param| param.id == place.root);
                match param {
                    Some(param) => through_argument(self.sem, args.get(param)?, place),
                    None => Some(Written {
                        place: place.clone(),
                        through: None,
                    }),
                }
            })
            .collect()
    }

    fn of(&mut self, function: &'a Function) -> Rc<IndexSet<Place>> {
        if let Some(places) = self.of.get(&function.id) {
            return Rc::clone(places);
        }
        self.of.insert(function.id, Rc::default());
        let Some(body) = &function.body else {
            return Rc::default();
        };
        let mut walk = Walk {
            params: &function.params,
            writes: self,
            reach: Reach::Certain,
            places: IndexSet::default(),
        };
        walk.visit_block(body);
        let places = Rc::new(walk.places);
        self.of.insert(function.id, Rc::clone(&places));
        places
    }
}

/// `place`, rooted at a parameter given `arg`, as the caller names it.
fn through_argument(sem: &Semantics, arg: &Expr, place: &Place) -> Option<Written> {
    let given = match arg {
        Expr::Unary(unary) if unary.op == UnaryOp::Move => &unary.expr,
        _ => source_place::lent(arg).map_or(arg, |(_, lent)| lent),
    };
    let named = named(sem, given)?;
    match (place.storage, named) {
        (Storage::Variable, Named::Variable(base)) => Some(Written {
            place: base.holding(place),
            through: Some(given.id()),
        }),
        (Storage::Variable, Named::Held { held, .. }) => Some(Written {
            place: held?.holding(place),
            through: Some(given.id()),
        }),
        (Storage::Cell, Named::Variable(base)) => {
            names_one_cell(sem, given, &base).then(|| Written {
                place: Place {
                    storage: Storage::Cell,
                    ..base
                }
                .holding(place),
                through: None,
            })
        }
        // A cell inside a cell may have been replaced.
        (Storage::Cell, Named::Held { .. }) => None,
    }
}

/// Whether what the walk is at runs whenever the function returns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    Certain,
    /// In a branch, a loop's body, or what another operand may skip.
    Branch,
    /// Past a point some path leaves the function at.
    Left,
}

struct Walk<'w, 'a> {
    params: &'a [Param],
    writes: &'w mut CertainWrites<'a>,
    reach: Reach,
    places: IndexSet<Place>,
}

impl<'a> Walk<'_, 'a> {
    /// Walk what may not run. A path that leaves from inside it leaves out what
    /// follows.
    fn branch(&mut self, walk: impl FnOnce(&mut Self)) {
        let outer = self.reach;
        self.reach = match outer {
            Reach::Certain | Reach::Branch => Reach::Branch,
            Reach::Left => Reach::Left,
        };
        walk(self);
        if self.reach != Reach::Left {
            self.reach = outer;
        }
    }

    /// Record `place`, where the function's caller can name it.
    fn write(&mut self, place: Place) {
        if self.reach != Reach::Certain {
            return;
        }
        let param = self.params.iter().find(|param| param.id == place.root);
        let named_by_caller = match param {
            // What a by-value parameter holds itself is the callee's.
            Some(param) => place.storage == Storage::Cell || is_lent_mut(param),
            None => place.is_in_global(self.writes.sem),
        };
        if named_by_caller {
            self.places.insert(place);
        }
    }

    fn if_expr(&mut self, e: &'a IfExpr) {
        self.visit_condition(&e.condition);
        self.branch(|walk| walk.visit_block(&e.then_block));
        if let Some(else_block) = &e.else_block {
            self.branch(|walk| walk.visit_block(else_block));
        }
    }

    fn short_circuit(&mut self, e: &'a BinaryExpr) {
        self.visit_expr(&e.left);
        self.branch(|walk| walk.visit_expr(&e.right));
    }
}

fn is_lent_mut(param: &Param) -> bool {
    param.self_kind == SelfKind::MutRef || RefKind::from_ast(&param.ty) == Some(RefKind::Mut)
}

impl<'a> AstVisitor<'a> for Walk<'_, 'a> {
    fn visit_condition(&mut self, condition: &'a Condition) {
        match condition {
            Condition::Expr(expr) => self.visit_expr(expr),
            Condition::LetChain { elements, .. } => {
                let (first, rest) = elements.split_first().expect("a chain has an element");
                self.visit_expr(first.expr());
                self.branch(|walk| {
                    for element in rest {
                        walk.visit_expr(element.expr());
                    }
                });
            }
        }
    }

    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::If(e) => self.if_expr(e),
            Stmt::While(s) => {
                self.visit_condition(&s.condition);
                self.branch(|walk| walk.visit_block(&s.body));
            }
            Stmt::For(s) => {
                if let Some(init) = &s.init {
                    self.visit_stmt(init);
                }
                if let Some(condition) = &s.condition {
                    self.visit_condition(condition);
                }
                self.branch(|walk| {
                    walk.visit_block(&s.body);
                    if let Some(update) = &s.update {
                        walk.visit_expr(update);
                    }
                });
            }
            Stmt::ForOf(s) => {
                self.visit_expr(&s.iterable);
                self.branch(|walk| walk.visit_block(&s.body));
            }
            Stmt::Loop(s) => self.branch(|walk| walk.visit_block(&s.body)),
            Stmt::Let(s) => {
                if let Some(value) = &s.value {
                    self.visit_expr(value);
                }
                if let Some(else_block) = &s.else_block {
                    self.branch(|walk| walk.visit_block(else_block));
                }
            }
            Stmt::Return(_) => {
                walk_stmt(self, stmt);
                self.reach = Reach::Left;
            }
            Stmt::Break(s) => {
                walk_stmt(self, stmt);
                // An unlabeled one leaves a loop, whose body is a branch.
                if s.label.is_some() {
                    self.reach = Reach::Left;
                }
            }
            Stmt::Assert(s) => {
                self.visit_expr(&s.condition);
                if let Some(message) = &s.message {
                    self.branch(|walk| walk.visit_expr(message));
                }
            }
            Stmt::Item(_) => {}
            Stmt::Expr(_)
            | Stmt::TaskReturn(_)
            | Stmt::Match(_)
            | Stmt::Continue(_)
            | Stmt::LabeledBlock(_)
            | Stmt::Error(_) => walk_stmt(self, stmt),
        }
    }

    fn visit_match_expr(&mut self, m: &'a MatchExpr) {
        self.visit_expr(&m.expr);
        for arm in &m.arms {
            self.branch(|walk| {
                if let Some(guard) = &arm.guard {
                    walk.visit_expr(guard);
                }
                walk.visit_expr(&arm.body);
            });
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::If(e) => self.if_expr(e),
            Expr::Binary(e) if e.op.is_short_circuit() => self.short_circuit(e),
            Expr::Matches(e) => {
                self.visit_expr(&e.expr);
                if let Some(guard) = &e.guard {
                    self.branch(|walk| walk.visit_expr(guard));
                }
            }
            Expr::TupleComprehension(e) => {
                self.visit_expr(&e.iterable);
                self.branch(|walk| walk.visit_expr(&e.body));
            }
            Expr::Closure(_) => {}
            Expr::TryOp(_) => {
                walk_expr(self, expr);
                self.reach = Reach::Left;
            }
            Expr::Assign(_) | Expr::CompoundAssign(_) => {
                walk_expr(self, expr);
                for target in expr.assigned_places() {
                    match named(self.writes.sem, target) {
                        Some(
                            Named::Variable(place)
                            | Named::Held {
                                held: Some(place), ..
                            },
                        ) => self.write(place),
                        Some(Named::Held { held: None, .. }) | None => {}
                    }
                }
            }
            Expr::Call(_) | Expr::MethodCall(_) | Expr::StaticMethodCall(_) => {
                walk_expr(self, expr);
                if self.reach != Reach::Certain {
                    return;
                }
                if self.writes.sem.expression_type(expr.id()) == Some(TypeTable::NEVER) {
                    self.reach = Reach::Left;
                    return;
                }
                for written in self.writes.written(expr) {
                    self.write(written.place);
                }
            }
            _ => walk_expr(self, expr),
        }
    }
}
