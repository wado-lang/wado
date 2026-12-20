//! The writes a scoped `&mut` stores back over. A `&mut` of a type replaced on
//! assignment lasts for a scope: a call, a pattern's arm, or a turn of
//! `for let v of &mut xs`. A write to an element that holds a copy of it,
//! which `IndexAssign` stores back whole, lasts for its call, assignment or
//! arm the same way. Its end stores the value back to the place, over
//! whatever the place then holds. A write the syntax places in the scope is an
//! error; one it cannot place warns under `lost_write`, and a read of the place
//! after a write through the binding warns under `stale_reference`. See
//! `docs/wep-2026-11-27-writable-references.md`.

use crate::Lints;
use crate::ast::{
    AssignTarget, AstId, AstVisitor, Attribute, Block, Condition, ConditionElement, Expr, Function,
    IfExpr, IndexExpr, Literal, LiteralExpr, MatchExpr, Pattern, Stmt, UnaryOp, attrs_allow,
    inner_attrs_allow, lint, walk_block, walk_expr, walk_function, walk_pattern, walk_stmt,
};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::elaborator::util::literal_subscript;
use crate::module_source::ModuleSource;
use crate::semantics::Semantics;
use crate::source_place::{self, Write, landing_subscripts};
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
            closures: 0,
            guarded: Vec::new(),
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
#[derive(Clone)]
enum Step {
    /// A field, or a tuple's element: `t[1]` is `t.1`.
    Field(String),
    /// An element at a literal index, by its value and the key's type: one
    /// value of two key types may be two elements, each impl keying its own.
    At(usize, Option<TypeId>),
    /// An element at an index the syntax computes from `reads`. It names one
    /// element while none of them is assigned: `fixed` turns false once one is.
    Index {
        spelled: String,
        reads: Vec<AstId>,
        fixed: bool,
    },
}

impl Step {
    fn overlap(&self, other: &Self) -> Overlap {
        let exact = |same| {
            if same {
                Overlap::Certain
            } else {
                Overlap::None
            }
        };
        match (self, other) {
            (Step::Field(a), Step::Field(b)) => exact(a == b),
            (Step::At(a, key), Step::At(b, other)) if key == other => exact(a == b),
            (
                Step::Index {
                    spelled: a,
                    fixed: true,
                    ..
                },
                Step::Index {
                    spelled: b,
                    fixed: true,
                    ..
                },
            ) if a == b => Overlap::Certain,
            _ => Overlap::Maybe,
        }
    }
}

/// A place the syntax names: a binding and the steps under it.
#[derive(Clone)]
struct Place {
    root: AstId,
    steps: Vec<Step>,
    spelled: String,
}

/// How a write's place relates to a scope's.
#[derive(Clone, Copy, PartialEq)]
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
            match a.overlap(b) {
                Overlap::None => return Overlap::None,
                Overlap::Maybe => overlap = Overlap::Maybe,
                Overlap::Certain => {}
            }
        }
        overlap
    }

    /// Whether `self` is `other` or holds it.
    fn holds(&self, other: &Self) -> bool {
        self.steps.len() <= other.steps.len() && self.overlap(other) == Overlap::Certain
    }

    /// Note that `var` was assigned: an index reading it may name another
    /// element now.
    fn shift(&mut self, var: AstId) {
        for step in &mut self.steps {
            if let Step::Index { reads, fixed, .. } = step
                && reads.contains(&var)
            {
                *fixed = false;
            }
        }
    }
}

enum ScopeKind {
    /// An arm holding `holders` for itself, which its end stores back.
    Arm { holders: Vec<AstId> },
    /// A turn of `for let v of &mut xs`, which stores the element back by index.
    Turn,
    /// A call `&mut place` is lent to, which stores it back when it returns.
    Call,
    /// An assignment's target, or a match's `&mut` scrutinee, holding a copy
    /// of the element `place`, which it stores back when the assignment or
    /// the arm ends.
    Held,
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
    /// The container and key of a held element. The scope reads its copy once
    /// they have run, so nothing that runs up to their end, operands before
    /// them included, is lost to its store.
    held_after: Option<Span>,
    /// The closures enclosing the scope, past which a body may run at any time.
    closures: usize,
}

struct Checker<'a> {
    sem: &'a Semantics,
    src: &'a ModuleSource,
    affine_params: Vec<TypeId>,
    scopes: Vec<Scope>,
    depth: usize,
    /// The closures enclosing the walk, whose body may run inside a scope or
    /// after it ends.
    closures: usize,
    /// The bindings held by each arm whose guard encloses the walk.
    guarded: Vec<AstId>,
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
            Expr::Index(index) => self.index_place(index),
            Expr::Unary(unary) if unary.op == UnaryOp::Deref => self.place(&unary.expr),
            _ => None,
        }
    }

    /// The element `index` names, as [`Self::place`] reads one.
    fn index_place(&self, index: &IndexExpr) -> Option<Place> {
        let mut place = self.place(&index.expr)?;
        let spelled = unparse_expr_source(&index.index);
        place.spelled = format!("{}[{spelled}]", place.spelled);
        let constant = match index.index.past_casts() {
            Expr::Literal(LiteralExpr {
                value: Literal::Number(repr),
                ..
            }) => literal_subscript(repr),
            _ => None,
        };
        let key = self.sem.expression_type(index.index.id());
        let tuple = self.sem.expression_type(index.expr.id()).is_some_and(|ty| {
            let types = &self.sem.types;
            types.is_tuple(types.peel_spelled_refs(ty))
        });
        place.steps.push(match constant {
            Some(n) if tuple => Step::Field(n.to_string()),
            Some(n) => Step::At(n, key),
            None => {
                let (reads, calls) = self.reads(&index.index);
                Step::Index {
                    reads,
                    spelled,
                    fixed: !calls,
                }
            }
        });
        Some(place)
    }

    /// The variables `expr` reads, and whether it calls anything, which may
    /// answer differently each time it runs.
    fn reads(&self, expr: &Expr) -> (Vec<AstId>, bool) {
        struct Reads<'s, 'a>(&'s Checker<'a>, Vec<AstId>, bool);
        impl AstVisitor<'_> for Reads<'_, '_> {
            fn visit_expr(&mut self, expr: &Expr) {
                match expr {
                    Expr::Ident(ident) => self.1.extend(self.0.sem.referenced_symbol(ident.id)),
                    Expr::Call(_) | Expr::MethodCall(_) | Expr::StaticMethodCall(_) => {
                        self.2 = true;
                    }
                    _ => {}
                }
                walk_expr(self, expr);
            }
        }
        let mut reads = Reads(self, Vec::new(), false);
        reads.visit_expr(expr);
        (reads.1, reads.2)
    }

    /// The subscripts of the place `expr`, which a read of the place
    /// evaluates.
    fn visit_subscripts(&mut self, expr: &Expr) {
        let Some(base) = source_place::toward_storage(expr) else {
            return;
        };
        self.visit_subscripts(base);
        if let Expr::Index(index) = expr {
            self.visit_expr(&index.index);
        }
    }

    /// A write to `target`: where it is a variable an open scope's index
    /// reads, that index may name another element from here on.
    fn shift_scopes(&mut self, target: &Expr) {
        if let Expr::Ident(ident) = source_place::root(target)
            && let Some(var) = self.sem.referenced_symbol(ident.id)
        {
            for scope in &mut self.scopes {
                scope.place.shift(var);
            }
        }
    }

    /// Whether a `&mut` of a value of `ty` lasts for a scope that stores it
    /// back.
    fn stores_back(&self, ty: TypeId) -> bool {
        self.sem.types.may_replace_on_assign(ty) && !self.sem.is_affine(ty, &self.affine_params)
    }

    /// The place a scrutinee lends its arms: `&mut place`, or a `&mut` the
    /// scrutinee names. A held element comes with the span its scope reads
    /// the copy after.
    fn lent_place(&self, scrutinee: &Expr) -> Option<(Place, Option<Span>)> {
        if let Some(lent) = source_place::lent(scrutinee) {
            return match self.held_element(Write::Lend(lent)) {
                Some((element, held_after)) => Some((element, Some(held_after))),
                None => Some((self.place(lent)?, None)),
            };
        }
        let ty = self.sem.expression_type(scrutinee.id())?;
        self.sem
            .types
            .is_spelled_mut_ref(ty)
            .then(|| Some((self.place(scrutinee)?, None)))?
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

    fn open(&mut self, place: Place, kind: ScopeKind, held_after: Option<Span>) {
        self.scopes.push(Scope {
            place,
            kind,
            depth: self.depth + 1,
            written: None,
            reported: false,
            held_after,
            closures: self.closures,
        });
    }

    /// Open the scope `kind` over `place`, refusing an element `held_after`
    /// names that a scope around it holds too. Answers whether it refused it.
    fn hold(&mut self, place: Place, kind: ScopeKind, held_after: Option<Span>, at: Span) -> bool {
        let refused = held_after.is_some() && self.refuse_nested_hold(&place, at);
        self.open(place, kind, held_after);
        refused
    }

    /// Open the scopes an arm over `scrutinee` holds: the element the
    /// scrutinee holds a copy of, which it stores back after the arm whatever
    /// the pattern binds, and the bindings of `pattern` holding a place of it.
    fn open_arm(&mut self, scrutinee: &Expr, pattern: &Pattern) {
        let Some((place, held_after)) = self.lent_place(scrutinee) else {
            return;
        };
        if held_after.is_some() {
            self.hold(place.clone(), ScopeKind::Held, held_after, scrutinee.span());
        }
        let holders = self.holders(pattern);
        if !holders.is_empty() {
            self.open(place, ScopeKind::Arm { holders }, None);
        }
    }

    /// An assignment to `target`, at `span`.
    fn assigned(&mut self, target: &Expr, span: Span) {
        self.shift_scopes(target);
        // Rebinding a reference writes nothing it refers to.
        if let Expr::Ident(ident) = target
            && self
                .sem
                .expression_type(ident.id)
                .is_some_and(|ty| self.sem.types.is_spelled_reference(ty))
        {
            return;
        }
        let Some(written) = self.place(target) else {
            return;
        };
        if self.written_in_guard(&written, span) {
            return;
        }
        let found = self.innermost(written.root, span, |scope| {
            let (w, p) = (&written.spelled, &scope.place.spelled);
            match (&scope.kind, written.overlap(&scope.place)) {
                (ScopeKind::Arm { .. }, Overlap::Certain) => Some(Found::Error(format!(
                    "`{w}` is assigned inside the arm that holds it, whose end stores the \
                     binding back over the assignment; assign through the binding, or match \
                     `{p}` by value"
                ))),
                (ScopeKind::Call, Overlap::Certain) => Some(Found::Error(format!(
                    "`{w}` is assigned while `&mut {p}` is lent to the call around it, which \
                     stores it back over the assignment when it returns; assign before the call"
                ))),
                (ScopeKind::Held, Overlap::Certain) => Some(Found::Error(format!(
                    "`{w}` is assigned while a copy of `{p}` is held around it, which is \
                     stored back over the assignment; assign before the hold"
                ))),
                (ScopeKind::Arm { .. } | ScopeKind::Call | ScopeKind::Held, Overlap::Maybe)
                    if w == p =>
                {
                    Some(Found::Lost(format!(
                        "`{w}` may still name the place a scope took when its index differed, \
                         which the scope stores back over at its end"
                    )))
                }
                (ScopeKind::Arm { .. } | ScopeKind::Call | ScopeKind::Held, Overlap::Maybe) => {
                    Some(Found::Lost(format!(
                        "`{w}` may be the place a scope took as `{p}`, which it stores back over \
                         at its end"
                    )))
                }
                (ScopeKind::Turn, _) if written.holds(&scope.place) => Some(Found::Error(format!(
                    "`{w}` is assigned inside `for let … of &mut {p}`, whose turn stores its \
                     element back by index; loop over the indices instead"
                ))),
                (ScopeKind::Turn, _) if scope.place.holds(&written) => Some(Found::Lost(format!(
                    "`{w}` may be the element `for let … of &mut {p}` stores back at the end of \
                     the turn"
                ))),
                _ => None,
            }
        });
        let found = found.or_else(|| self.aliased(&written, span));
        self.found(found, span);
    }

    /// A call at `span` that may write `lent`, a `&mut` operand or a receiver
    /// taken by `&mut self`.
    fn lent(&mut self, lent: &Expr, span: Span) {
        self.shift_scopes(lent);
        let Some(lent) = self.place(lent) else {
            return;
        };
        if self.written_in_guard(&lent, span) {
            return;
        }
        let found = self.innermost(lent.root, span, |scope| {
            let (l, p) = (&lent.spelled, &scope.place.spelled);
            match scope.kind {
                _ if lent.overlap(&scope.place) == Overlap::None => None,
                // The call may change the walked list's length, so the turn's
                // store may land on another element or past the end.
                ScopeKind::Turn if lent.holds(&scope.place) => Some(Found::Error(format!(
                    "`{l}` is lent by `&mut` inside `for let … of &mut {p}`, whose turn stores \
                     its element back by index and may land on another element; loop over the \
                     indices instead"
                ))),
                _ => Some(Found::Lost(format!(
                    "the call may write `{l}`, which the scope of `&mut {p}` stores back over at \
                     its end"
                ))),
            }
        });
        let found = found.or_else(|| self.aliased(&lent, span));
        self.found(found, span);
    }

    /// Whether `written` is a binding the guard being walked tests, which no
    /// guard may write: a guard that fails leaves the next arm matching what
    /// the place held before it ran.
    fn written_in_guard(&mut self, written: &Place, span: Span) -> bool {
        if !self.guarded.contains(&written.root) {
            return false;
        }
        self.error(
            format!(
                "`{}` is written in a guard, which only tests the arm; write it in the arm's body",
                written.spelled
            ),
            span,
        );
        true
    }

    /// A write to `written`, at `at`, through a reference that may name a
    /// scope's root: one of the root's type, reaching the scope's place along
    /// the same steps.
    fn aliased(&self, written: &Place, at: Span) -> Option<Found> {
        let types = &self.sem.types;
        let pointee = |root: AstId| {
            self.sem
                .local_type(root)
                .map(|ty| types.peel_spelled_refs(ty))
        };
        let through = self.sem.local_type(written.root)?;
        let holds_an_arm = self.scopes.iter().any(
            |scope| matches!(&scope.kind, ScopeKind::Arm { holders } if holders.contains(&written.root)),
        );
        if !types.is_spelled_reference(through) || holds_an_arm {
            return None;
        }
        self.around(at).find_map(|scope| {
            let mut as_scope = written.clone();
            as_scope.root = scope.place.root;
            (written.root != scope.place.root
                && pointee(written.root) == pointee(scope.place.root)
                && as_scope.overlap(&scope.place) != Overlap::None)
                .then(|| {
                    Found::Lost(format!(
                        "`{}` writes through a reference that may name `{}`, which its scope \
                         stores back over at its end",
                        written.spelled, scope.place.spelled
                    ))
                })
        })
    }

    /// The open scopes a write at `at` runs inside, innermost first. Operands
    /// run in source order, so a write ending by a held element's container
    /// and key runs before its scope holds it, unless a closure the scope
    /// does not enclose may run it later.
    fn around(&self, at: Span) -> impl Iterator<Item = &Scope> {
        let closures = self.closures;
        self.scopes.iter().rev().filter(move |scope| {
            !scope.held_after.is_some_and(|held_after| {
                scope.closures == closures
                    && held_after.space == at.space
                    && at.end <= held_after.end
            })
        })
    }

    /// The verdict of the innermost scope around a write at `at` that
    /// `verdict` answers for. An arm whose binding `root` is ends the search:
    /// a write through it is the arm's own.
    fn innermost(
        &self,
        root: AstId,
        at: Span,
        verdict: impl Fn(&Scope) -> Option<Found>,
    ) -> Option<Found> {
        self.around(at)
            .take_while(
                |scope| !matches!(&scope.kind, ScopeKind::Arm { holders } if holders.contains(&root)),
            )
            .find_map(verdict)
    }

    fn found(&mut self, found: Option<Found>, span: Span) {
        match found {
            Some(Found::Error(message)) if self.closures > 0 => {
                self.lost_write(
                    format!("where the closure runs inside the scope, {message}"),
                    span,
                );
            }
            Some(Found::Error(message)) => self.error(message, span),
            Some(Found::Lost(message)) => self.lost_write(message, span),
            None => {}
        }
    }

    /// The outermost element `write` holds a copy of, which `IndexAssign`
    /// stores back whole when the hold ends, spelled as `write` names it, and
    /// the span of its container and key.
    fn held_element(&self, write: Write<'_>) -> Option<(Place, Span)> {
        let element = landing_subscripts(write, &self.sem.types, |id| self.sem.expression_type(id))
            .into_iter()
            .rfind(|index| self.sem.stores_element_back(index.id))?;
        let place = Place {
            spelled: unparse_expr_source(write.place()),
            ..self.index_place(element)?
        };
        Some((place, element.span))
    }

    /// The places a call stores back to when it returns: the element a
    /// `&mut self` `receiver` or a `&mut` argument holds a copy of, or a place
    /// of a type replaced on assignment an argument lends. Each is paired with
    /// its operand's span and, for a held element, the span of its container
    /// and key.
    fn scoped_operands(
        &self,
        receiver: Option<&Expr>,
        args: &[Expr],
    ) -> Vec<(Place, Span, Option<Span>)> {
        let held_receiver = receiver.and_then(|receiver| {
            let (element, held_after) = self.held_element(Write::Receiver(receiver))?;
            Some((element, receiver.span(), Some(held_after)))
        });
        let lent = args.iter().filter_map(|arg| {
            let lent = source_place::lent(arg)?;
            if let Some((element, held_after)) = self.held_element(Write::Lend(lent)) {
                return Some((element, arg.span(), Some(held_after)));
            }
            let ty = self.sem.expression_type(lent.id())?;
            self.stores_back(ty)
                .then(|| Some((self.place(lent)?, arg.span(), None)))?
        });
        held_receiver.into_iter().chain(lent).collect()
    }

    /// Refuse the held element `held`, at `at`, where a scope around it holds
    /// it too: both store the element back whole, so the outer store writes
    /// over the inner one. Answers whether it refused it.
    fn refuse_nested_hold(&mut self, held: &Place, at: Span) -> bool {
        let Some(outer) = self
            .around(at)
            .find(|scope| scope.place.overlap(held) == Overlap::Certain)
        else {
            return false;
        };
        let message = format!(
            "`{}` stores its element back inside the scope of `{}`, which holds a copy of the \
             same element and stores it back over this write; write one of them first",
            held.spelled, outer.place.spelled
        );
        self.error(message, at);
        true
    }

    /// A call lending `receiver` and `args`: what they write while the call
    /// holds a scoped `&mut` is lost when it returns, each `&mut` operand may
    /// write what it lends, and two of one place store back to it twice.
    /// Answers where the held operands [`Self::refuse_nested_hold`] refused
    /// are.
    fn call(
        &mut self,
        receiver: Option<&Expr>,
        args: &[Expr],
        span: Span,
        walk: impl FnOnce(&mut Self),
    ) -> Vec<Span> {
        let scoped = self.scoped_operands(receiver, args);
        let refused: Vec<Span> = scoped
            .iter()
            .filter(|&&(ref place, at, held_after)| {
                held_after.is_some() && self.refuse_nested_hold(place, at)
            })
            .map(|&(_, at, _)| at)
            .collect();
        let open = self.scopes.len();
        for &(ref place, _, held_after) in &scoped {
            self.open(place.clone(), ScopeKind::Call, held_after);
        }
        walk(self);
        self.scopes.truncate(open);
        for arg in args {
            if let Some(lent) = source_place::lent(arg) {
                if !refused.contains(&arg.span()) {
                    self.lent(lent, span);
                }
            } else if let Some(handed) = self.place(arg)
                && self
                    .sem
                    .expression_type(arg.id())
                    .is_some_and(|ty| self.sem.types.is_spelled_mut_ref(ty))
            {
                self.written_in_guard(&handed, span);
            }
        }
        for (i, (place, at, _)) in scoped.iter().enumerate() {
            let overlaps = scoped[..i]
                .iter()
                .map(|(other, _, _)| (other, other.overlap(place)));
            let Some((other, overlap)) = overlaps
                .filter(|(_, overlap)| *overlap != Overlap::None)
                .max_by_key(|(_, overlap)| *overlap == Overlap::Certain)
            else {
                continue;
            };
            let (o, p) = (&other.spelled, &place.spelled);
            if overlap == Overlap::Certain {
                self.error(
                    format!(
                        "`&mut {o}` and `&mut {p}` are lent to one call, and each stores back to \
                         the same place with no order between them; lend one, or pass a value"
                    ),
                    *at,
                );
            } else {
                self.lost_write(
                    format!(
                        "`&mut {o}` and `&mut {p}` may be one place, which each stores back to \
                         when the call returns, so one write is lost"
                    ),
                    *at,
                );
            }
        }
        refused
    }

    /// `assignment` writing `value`. `=` and `op=` read the target's held
    /// element, then run the value and the target's subscripts, then write
    /// and store the element back.
    fn assignment(&mut self, assignment: &Expr, value: &Expr) {
        // Destructuring runs the value first, then writes each target in
        // turn, its element held only for its own write.
        let destructuring = matches!(
            assignment,
            Expr::Assign(assign) if matches!(assign.target, AssignTarget::Destructuring { .. })
        );
        if destructuring {
            self.visit_expr(value);
            for target in assignment.assigned_places() {
                self.write_target(target, assignment.span(), |_| {});
            }
        } else {
            let [target] = assignment.assigned_places() else {
                unreachable!("`=` and `op=` write one place")
            };
            self.write_target(target, assignment.span(), |this| this.visit_expr(value));
        }
    }

    /// The write to `target`, whose held element `value_walk` runs inside.
    fn write_target(&mut self, target: &Expr, span: Span, value_walk: impl FnOnce(&mut Self)) {
        let open = self.scopes.len();
        let refused =
            self.held_element(Write::Assign(target))
                .is_some_and(|(element, held_after)| {
                    self.hold(element, ScopeKind::Held, Some(held_after), target.span())
                });
        value_walk(self);
        self.visit_subscripts(target);
        self.scopes.truncate(open);
        if refused {
            self.shift_scopes(target);
        } else {
            self.assigned(target, span);
        }
    }

    /// A statement of a scope's body writing through a holder makes later
    /// reads of the place stale.
    fn note_write_through(&mut self, stmt: &Stmt) {
        let Stmt::Expr(stmt) = stmt else { return };
        let roots: Vec<AstId> = stmt
            .expr
            .assigned_places()
            .iter()
            .filter_map(|target| Some(self.place(target)?.root))
            .collect();
        let depth = self.depth;
        for scope in &mut self.scopes {
            if let ScopeKind::Arm { holders } = &scope.kind
                && scope.depth == depth
                && scope.written.is_none()
                && roots.iter().any(|root| holders.contains(root))
            {
                scope.written = Some(stmt.expr.span());
            }
        }
    }

    /// A read of `read`, which `expr` names, after a write through a holder of
    /// its scope.
    fn read(&mut self, read: &Place, expr: &Expr) {
        if !self.stale_reference {
            return;
        }
        let Some(scope) = self.scopes.iter_mut().rev().find(|scope| {
            scope.written.is_some()
                && !scope.reported
                && read.overlap(&scope.place) != Overlap::None
        }) else {
            return;
        };
        scope.reported = true;
        let written = scope.written.unwrap();
        let message = format!(
            "`{}` reads the value from before the write at {}:{}, which the binding holds \
             until the arm ends; `#[allow(stale_reference)]` waives this",
            read.spelled, written.line, written.column
        );
        self.report(
            Severity::Warning,
            Code::StaleReference,
            message,
            expr.span(),
        );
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

    /// One arm over `scrutinee`, already walked: a `match` arm, or the one
    /// arm of `matches`, which has no body.
    fn arm(
        &mut self,
        scrutinee: &Expr,
        pattern: &Pattern,
        guard: Option<&Expr>,
        body: Option<&Expr>,
    ) {
        self.visit_pattern(pattern);
        let open = self.scopes.len();
        self.open_arm(scrutinee, pattern);
        if let Some(guard) = guard {
            // A guard may nest in an enclosing arm's guard, whose bindings
            // stay guarded inside it.
            let enclosing = self.guarded.len();
            if let Some(Scope {
                kind: ScopeKind::Arm { holders },
                ..
            }) = self.scopes[open..].last()
            {
                self.guarded.extend(holders);
            }
            self.visit_expr(guard);
            self.guarded.truncate(enclosing);
        }
        if let Some(body) = body {
            self.visit_expr(body);
        }
        self.scopes.truncate(open);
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
                // Every walk by index stores its element back, whatever its
                // type and however the binding destructures it.
                if self.sem.walks_by_index(s.id)
                    && let Some((place, held_after)) = self.lent_place(&s.iterable)
                {
                    self.hold(place, ScopeKind::Turn, held_after, s.iterable.span());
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
            self.arm(&m.expr, &arm.pattern, arm.guard.as_ref(), Some(&arm.body));
        }
    }

    fn visit_expr(&mut self, expr: &Expr) {
        match expr {
            Expr::If(e) => self.if_expr(e),
            Expr::Matches(m) => {
                self.visit_expr(&m.expr);
                self.arm(&m.expr, &m.pattern, m.guard.as_ref(), None);
            }
            Expr::Closure(_) => {
                self.closures += 1;
                walk_expr(self, expr);
                self.closures -= 1;
            }
            Expr::Assign(assign) => self.assignment(expr, &assign.value),
            Expr::CompoundAssign(assign) => self.assignment(expr, &assign.value),
            Expr::Call(call) => {
                self.call(None, &call.args, call.span, |this| walk_expr(this, expr));
            }
            Expr::MethodCall(call) => {
                let writes = self.sem.method_call_takes_mut_receiver(call.id);
                let receiver = writes.then_some(&call.receiver);
                let refused = self.call(receiver, &call.args, call.span, |this| {
                    walk_expr(this, expr);
                });
                if writes && !refused.contains(&call.receiver.span()) {
                    self.lent(&call.receiver, call.span);
                }
            }
            Expr::StaticMethodCall(call) => {
                self.call(None, &call.args, call.span, |this| walk_expr(this, expr));
            }
            // A place is read whole: its base is no read of its own.
            Expr::Ident(_) | Expr::FieldAccess(_) | Expr::Index(_)
                if let Some(read) = self.place(expr) =>
            {
                self.read(&read, expr);
                self.visit_subscripts(expr);
            }
            _ => walk_expr(self, expr),
        }
    }
}
