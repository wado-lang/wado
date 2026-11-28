//! The writes a scoped `&mut` stores back over. A `&mut` of a type replaced on
//! assignment lasts for a scope: a call, a pattern's arm, or a turn of
//! `for let v of &mut xs`. Its end stores the value back to the place, over
//! whatever the place then holds. A write the syntax places in the scope is an
//! error; one it cannot place warns under `lost_write`, and a read of the place
//! after a write through the binding warns under `stale_reference`. See
//! `docs/wep-2026-11-27-writable-references.md`.

use crate::Lints;
use crate::ast::{
    AstId, AstVisitor, Attribute, Block, Condition, ConditionElement, Expr, Function, IfExpr,
    MatchExpr, Pattern, Stmt, UnaryOp, attrs_allow, inner_attrs_allow, lint, walk_block,
    walk_expr, walk_function, walk_pattern, walk_stmt,
};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::tir::{ResolvedType, TypeId};
use crate::token::Span;
use crate::unparse::unparse_expr_source;

/// Every error the scoped forms of `sem` admit, and the warnings of the modules
/// `lints` reports in.
pub fn scoped_place_diagnostics(sem: &Semantics, lints: Lints) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (src, module) in &sem.modules {
        let reports = lints.reports_in(src, module);
        let mut checker = Checker {
            sem,
            src,
            affine_params: Vec::new(),
            scopes: Vec::new(),
            depth: 0,
            lost_write: reports && !inner_attrs_allow(&module.inner_attributes, lint::LOST_WRITE),
            stale_reference: reports
                && !inner_attrs_allow(&module.inner_attributes, lint::STALE_REFERENCE),
            out: &mut out,
        };
        for item in &module.items {
            checker.visit_item(item);
        }
    }
    out
}

/// One step from a place to a part of it. A dereference is no step: a field of
/// a reference names the field of what it refers to.
#[derive(Clone, PartialEq)]
enum Step {
    Field(String),
    Index(String),
}

/// A place the syntax names: a binding and the steps under it.
#[derive(Clone)]
struct Place {
    root: AstId,
    steps: Vec<Step>,
    spelled: String,
}

/// How a write's place relates to a scope's.
#[derive(PartialEq)]
enum Overlap {
    None,
    /// The write lands on the scope's place, on a place holding it, or on a
    /// part of it.
    Certain,
    /// It lands there when two indexes the syntax cannot compare agree.
    Maybe,
}

impl Place {
    fn overlap(&self, other: &Self) -> Overlap {
        if self.root != other.root {
            return Overlap::None;
        }
        let mut overlap = Overlap::Certain;
        for (a, b) in self.steps.iter().zip(&other.steps) {
            match (a, b) {
                (Step::Field(a), Step::Field(b)) if a != b => return Overlap::None,
                (Step::Index(a), Step::Index(b)) if a != b => overlap = Overlap::Maybe,
                _ => {}
            }
        }
        overlap
    }

    /// Whether `self` is `other` or holds it.
    fn holds(&self, other: &Self) -> bool {
        self.root == other.root
            && self.steps.len() <= other.steps.len()
            && self.steps.iter().zip(&other.steps).all(|(a, b)| a == b)
    }
}

enum ScopeKind {
    /// An arm holding `holders` for itself, which its end stores back.
    Arm { holders: Vec<AstId> },
    /// A turn of `for let v of &mut xs`, which stores the element back by index.
    Turn,
    /// A call `&mut place` is lent to, which stores it back when it returns.
    Call,
}

struct Scope {
    place: Place,
    kind: ScopeKind,
    /// The block depth of the scope's body.
    depth: usize,
    /// The write through a holder that a statement of the body made, after
    /// which a read of the place is stale.
    written: Option<Span>,
    /// Whether a stale read was reported, so one scope warns once.
    reported: bool,
}

struct Checker<'a> {
    sem: &'a Semantics,
    src: &'a ModuleSource,
    affine_params: Vec<TypeId>,
    scopes: Vec<Scope>,
    depth: usize,
    lost_write: bool,
    stale_reference: bool,
    out: &'a mut Vec<Diagnostic>,
}

impl Checker<'_> {
    fn report(&mut self, severity: Severity, code: Code, message: String, span: Span) {
        self.out.push(Diagnostic {
            severity,
            code,
            message,
            span: Some(DiagnosticSpan::from_span(
                &span,
                Some(self.src.source_path().as_str()),
            )),
        });
    }

    fn error(&mut self, message: String, span: Span) {
        self.report(Severity::Error, Code::ScopedPlaceWrite, message, span);
    }

    fn lost_write(&mut self, message: String, span: Span) {
        if self.lost_write {
            let message = format!("{message}; `#[allow(lost_write)]` waives this");
            self.report(Severity::Warning, Code::LostWrite, message, span);
        }
    }

    /// The place `expr` names, if the syntax names one.
    fn place(&self, expr: &Expr) -> Option<Place> {
        match expr {
            Expr::Ident(ident) => Some(Place {
                root: self.sem.referenced_symbol(ident.id)?,
                steps: Vec::new(),
                spelled: ident.name.clone(),
            }),
            Expr::FieldAccess(access) => {
                let mut place = self.place(&access.expr)?;
                place.steps.push(Step::Field(access.field.clone()));
                place.spelled = format!("{}.{}", place.spelled, access.field);
                Some(place)
            }
            Expr::Index(index) => {
                let mut place = self.place(&index.expr)?;
                let at = unparse_expr_source(&index.index);
                place.spelled = format!("{}[{at}]", place.spelled);
                place.steps.push(Step::Index(at));
                Some(place)
            }
            Expr::Unary(unary) if unary.op == UnaryOp::Deref => self.place(&unary.expr),
            _ => None,
        }
    }

    /// Whether a `&mut` of a value of `ty` lasts for a scope that stores it
    /// back: the type is replaced on assignment, or may be once instantiated,
    /// and is not affine.
    fn stores_back(&self, ty: TypeId) -> bool {
        let types = &self.sem.types;
        (types.is_boxed_reference_target(ty)
            || matches!(types.get(ty), ResolvedType::TypeParam { .. }))
            && !self.sem.is_affine(ty, &self.affine_params)
    }

    /// The place a scrutinee lends its arms: `&mut place`, or a `&mut` the
    /// scrutinee names.
    fn lent_place(&self, scrutinee: &Expr) -> Option<Place> {
        if let Expr::Unary(unary) = scrutinee
            && unary.op == UnaryOp::MutRef
        {
            return self.place(&unary.expr);
        }
        let ty = self.sem.expression_type(scrutinee.id())?;
        self.sem.types.is_mut_ref(ty).then(|| self.place(scrutinee))?
    }

    /// The bindings of `pattern` an arm holds and stores back.
    fn holders(&self, pattern: &Pattern) -> Vec<AstId> {
        struct Bindings<'s, 'a>(&'s Checker<'a>, Vec<AstId>);
        impl AstVisitor<'_> for Bindings<'_, '_> {
            fn visit_pattern(&mut self, pat: &Pattern) {
                if let Pattern::Ident { id, .. } | Pattern::MutIdent { id, .. } = pat
                    && let Some(ty) = self.0.sem.local_type(*id)
                    && let ResolvedType::MutRef(value) = *self.0.sem.types.get(ty)
                    && self.0.stores_back(value)
                {
                    self.1.push(*id);
                }
                walk_pattern(self, pat);
            }
        }
        let mut bindings = Bindings(self, Vec::new());
        bindings.visit_pattern(pattern);
        bindings.1
    }

    fn open(&mut self, place: Place, kind: ScopeKind) {
        self.scopes.push(Scope {
            place,
            kind,
            depth: self.depth + 1,
            written: None,
            reported: false,
        });
    }

    /// Open the arm `pattern` holds over `scrutinee`'s place, if it holds one.
    /// Answers whether it opened one.
    fn open_arm(&mut self, scrutinee: &Expr, pattern: &Pattern) -> bool {
        let Some(place) = self.lent_place(scrutinee) else {
            return false;
        };
        let holders = self.holders(pattern);
        if holders.is_empty() {
            return false;
        }
        self.open(place, ScopeKind::Arm { holders });
        true
    }

    /// An assignment to `target`, at `span`.
    fn assigned(&mut self, target: &Expr, span: Span) {
        // Rebinding a reference writes nothing it refers to.
        if let Expr::Ident(ident) = target
            && self
                .sem
                .expression_type(ident.id)
                .is_some_and(|ty| self.sem.types.is_reference(ty))
        {
            return;
        }
        let Some(written) = self.place(target) else {
            return;
        };
        let mut found = None;
        for scope in self.scopes.iter().rev() {
            match &scope.kind {
                ScopeKind::Arm { holders } => {
                    if holders.contains(&written.root) {
                        break;
                    }
                    match written.overlap(&scope.place) {
                        Overlap::Certain => {
                            found = Some(Found::Error(format!(
                                "`{}` is assigned inside the arm that holds it, whose end \
                                 stores the binding back over the assignment; assign through \
                                 the binding, or match `{}` by value",
                                written.spelled, scope.place.spelled
                            )));
                        }
                        Overlap::Maybe => {
                            found = Some(Found::Lost(format!(
                                "`{}` may be `{}`, which the arm holding it stores back over \
                                 at its end",
                                written.spelled, scope.place.spelled
                            )));
                        }
                        Overlap::None => continue,
                    }
                }
                ScopeKind::Call => match written.overlap(&scope.place) {
                    Overlap::Certain => {
                        found = Some(Found::Error(format!(
                            "`{}` is assigned while `&mut {}` is lent to the call around it, \
                             which stores it back over the assignment when it returns; assign \
                             before the call",
                            written.spelled, scope.place.spelled
                        )));
                    }
                    Overlap::Maybe => {
                        found = Some(Found::Lost(format!(
                            "`{}` may be `{}`, which the call it is lent to stores back over",
                            written.spelled, scope.place.spelled
                        )));
                    }
                    Overlap::None => continue,
                },
                ScopeKind::Turn => {
                    if written.holds(&scope.place) {
                        found = Some(Found::Error(format!(
                            "`{}` is assigned inside `for let … of &mut {}`, whose turn stores \
                             its element back by index; loop over the indices instead",
                            written.spelled, scope.place.spelled
                        )));
                    } else if scope.place.holds(&written) {
                        found = Some(Found::Lost(format!(
                            "`{}` may be the element `for let … of &mut {}` stores back at the \
                             end of the turn",
                            written.spelled, scope.place.spelled
                        )));
                    } else {
                        continue;
                    }
                }
            }
            break;
        }
        self.found(found, span);
    }

    /// A call at `span` that may write `lent`, a `&mut` operand or a receiver
    /// taken by `&mut self`.
    fn lent(&mut self, lent: &Expr, receiver: bool, span: Span) {
        let Some(lent) = self.place(lent) else {
            return;
        };
        let mut found = None;
        for scope in self.scopes.iter().rev() {
            if let ScopeKind::Arm { holders } = &scope.kind
                && holders.contains(&lent.root)
            {
                break;
            }
            if lent.overlap(&scope.place) == Overlap::None {
                continue;
            }
            found = Some(match scope.kind {
                ScopeKind::Turn if receiver && lent.steps == scope.place.steps => {
                    Found::Error(format!(
                        "a `&mut self` method of `{}` is called inside `for let … of &mut {}`, \
                         whose turn stores its element back by index and may land on another \
                         element; loop over the indices instead",
                        lent.spelled, scope.place.spelled
                    ))
                }
                _ => Found::Lost(format!(
                    "the call may write `{}`, which the scope of `&mut {}` stores back over at \
                     its end",
                    lent.spelled, scope.place.spelled
                )),
            });
            break;
        }
        self.found(found, span);
    }

    fn found(&mut self, found: Option<Found>, span: Span) {
        match found {
            Some(Found::Error(message)) => self.error(message, span),
            Some(Found::Lost(message)) => self.lost_write(message, span),
            None => {}
        }
    }

    /// The places of a type replaced on assignment that `args` lend by `&mut`.
    fn scoped_operands(&self, args: &[Expr]) -> Vec<(Place, Span)> {
        args.iter()
            .filter_map(|arg| {
                let Expr::Unary(unary) = arg else {
                    return None;
                };
                let ty = self.sem.expression_type(unary.expr.id())?;
                (unary.op == UnaryOp::MutRef && self.sem.types.is_boxed_reference_target(ty))
                    .then(|| Some((self.place(&unary.expr)?, arg.span())))?
            })
            .collect()
    }

    /// A call lending `args`: what they write while the call holds a scoped
    /// `&mut` is lost when it returns, each `&mut` operand may write what it
    /// lends, and two of one place store back to it twice.
    fn call(&mut self, args: &[Expr], span: Span, walk: impl FnOnce(&mut Self)) {
        let scoped = self.scoped_operands(args);
        let open = self.scopes.len();
        for (place, _) in &scoped {
            self.open(place.clone(), ScopeKind::Call);
        }
        walk(self);
        self.scopes.truncate(open);
        for arg in args {
            if let Expr::Unary(unary) = arg
                && unary.op == UnaryOp::MutRef
            {
                self.lent(&unary.expr, false, span);
            }
        }
        for (i, (place, at)) in scoped.iter().enumerate() {
            if let Some((other, _)) = scoped[..i]
                .iter()
                .find(|(other, _)| other.overlap(place) == Overlap::Certain)
            {
                let message = format!(
                    "`&mut {}` and `&mut {}` are lent to one call, and each stores back to the \
                     same place with no order between them; lend one, or pass a value",
                    other.spelled, place.spelled
                );
                self.error(message, *at);
            }
        }
    }

    /// A statement of a scope's body writing through a holder makes later
    /// reads of the place stale.
    fn note_write_through(&mut self, stmt: &Stmt) {
        let Stmt::Expr(stmt) = stmt else { return };
        let target = match &stmt.expr {
            Expr::Assign(assign) => assign.places().first(),
            Expr::CompoundAssign(assign) => Some(&assign.target),
            _ => None,
        };
        let Some(root) = target.and_then(|target| self.place(target)).map(|p| p.root) else {
            return;
        };
        let depth = self.depth;
        for scope in &mut self.scopes {
            if let ScopeKind::Arm { holders } = &scope.kind
                && scope.depth == depth
                && scope.written.is_none()
                && holders.contains(&root)
            {
                scope.written = Some(stmt.expr.span());
            }
        }
    }

    /// A read of `expr`, a place, after a write through a holder of its scope.
    fn read(&mut self, expr: &Expr) -> bool {
        if !self.stale_reference || self.scopes.iter().all(|s| s.written.is_none()) {
            return false;
        }
        let Some(read) = self.place(expr) else {
            return false;
        };
        let Some(scope) = self.scopes.iter_mut().rev().find(|scope| {
            scope.written.is_some() && !scope.reported && read.overlap(&scope.place) != Overlap::None
        }) else {
            return false;
        };
        scope.reported = true;
        let written = scope.written.unwrap();
        let message = format!(
            "`{}` reads the value from before the write at {}:{}, which the binding holds \
             until the arm ends; `#[allow(stale_reference)]` waives this",
            read.spelled, written.line, written.column
        );
        self.report(Severity::Warning, Code::StaleReference, message, expr.span());
        true
    }

    /// `if` / `while` over `condition`: each `let` holding a binding of a
    /// `&mut` scrutinee opens an arm over what follows it and `body`.
    fn conditional(&mut self, condition: &Condition, body: &Block, else_block: Option<&Block>) {
        let open = self.scopes.len();
        match condition {
            Condition::Expr(expr) => self.visit_expr(expr),
            Condition::LetChain { elements, .. } => {
                for element in elements {
                    match element {
                        ConditionElement::Let { pattern, expr, .. } => {
                            self.visit_expr(expr);
                            self.visit_pattern(pattern);
                            self.open_arm(expr, pattern);
                        }
                        ConditionElement::Expr(expr) => self.visit_expr(expr),
                    }
                }
            }
        }
        self.visit_block(body);
        self.scopes.truncate(open);
        if let Some(else_block) = else_block {
            self.visit_block(else_block);
        }
    }

    fn if_expr(&mut self, e: &IfExpr) {
        self.conditional(&e.condition, &e.then_block, e.else_block.as_ref());
    }
}

enum Found {
    Error(String),
    Lost(String),
}

impl AstVisitor<'_> for Checker<'_> {
    fn visit_attributed(&mut self, attrs: &[Attribute], body: impl FnOnce(&mut Self)) {
        let (lost_write, stale_reference) = (self.lost_write, self.stale_reference);
        self.lost_write &= !attrs_allow(attrs, lint::LOST_WRITE);
        self.stale_reference &= !attrs_allow(attrs, lint::STALE_REFERENCE);
        body(self);
        (self.lost_write, self.stale_reference) = (lost_write, stale_reference);
    }

    fn visit_function(&mut self, func: &Function) {
        let affine_params = self
            .sem
            .affine_params(func.id)
            .map(<[TypeId]>::to_vec)
            .unwrap_or_default();
        let outer = std::mem::replace(&mut self.affine_params, affine_params);
        let scopes = std::mem::take(&mut self.scopes);
        walk_function(self, func);
        self.scopes = scopes;
        self.affine_params = outer;
    }

    fn visit_block(&mut self, block: &Block) {
        self.depth += 1;
        walk_block(self, block);
        self.depth -= 1;
    }

    fn visit_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::If(e) => self.if_expr(e),
            Stmt::While(s) => self.conditional(&s.condition, &s.body, None),
            Stmt::ForOf(s) => {
                self.visit_expr(&s.iterable);
                self.visit_pattern(&s.binding);
                let open = self.scopes.len();
                if let Some(place) = self.lent_place(&s.iterable)
                    && let Pattern::Ident { id, .. } | Pattern::MutIdent { id, .. } = &s.binding
                    && let Some(ty) = self.sem.local_type(*id)
                    && let ResolvedType::MutRef(element) = *self.sem.types.get(ty)
                    && self.sem.types.is_boxed_reference_target(element)
                    && !self.sem.is_affine(element, &self.affine_params)
                {
                    self.open(place, ScopeKind::Turn);
                }
                self.visit_block(&s.body);
                self.scopes.truncate(open);
            }
            _ => {
                walk_stmt(self, stmt);
                self.note_write_through(stmt);
            }
        }
    }

    fn visit_match_expr(&mut self, m: &MatchExpr) {
        self.visit_expr(&m.expr);
        for arm in &m.arms {
            self.visit_pattern(&arm.pattern);
            let opened = self.open_arm(&m.expr, &arm.pattern);
            if let Some(guard) = &arm.guard {
                self.visit_expr(guard);
            }
            self.visit_expr(&arm.body);
            if opened {
                self.scopes.pop();
            }
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::If(e) => self.if_expr(e),
            Expr::Closure(_) => {
                let scopes = std::mem::take(&mut self.scopes);
                walk_expr(self, expr);
                self.scopes = scopes;
            }
            Expr::Assign(assign) => {
                self.visit_expr(&assign.value);
                for place in assign.places() {
                    self.assigned(place, assign.span);
                }
            }
            Expr::CompoundAssign(assign) => {
                self.visit_expr(&assign.value);
                self.assigned(&assign.target, assign.span);
            }
            Expr::Call(call) => self.call(&call.args, call.span, |this| walk_expr(this, expr)),
            Expr::MethodCall(call) => {
                self.call(&call.args, call.span, |this| walk_expr(this, expr));
                if self.sem.method_call_takes_mut_receiver(call.id) {
                    self.lent(&call.receiver, true, call.span);
                }
            }
            Expr::StaticMethodCall(call) => {
                self.call(&call.args, call.span, |this| walk_expr(this, expr));
            }
            Expr::Ident(_) | Expr::FieldAccess(_) | Expr::Index(_) if self.read(expr) => {}
            _ => walk_expr(self, expr),
        }
    }
}
