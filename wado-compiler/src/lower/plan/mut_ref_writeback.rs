//! Take a `&mut` to a field of a replace-on-assign type through a temp and
//! store it back after the call: a `variant`'s, or any other a generic body
//! hid from the reference site. See
//! `docs/wep-2026-06-13-reference-representation.md`.

use super::value_copy::analyze::{Slot, for_each_pattern_binding_in};
use super::value_copy::callgraph::CallGraph;
use super::value_copy::place::PlaceKind;
use super::value_copy::reach::ClosureCaptures;
use super::value_copy::retention::{CallRetention, FunctorRows, RESULT, RefCarrying, Retained};
use super::whole_value_writes::{self, WholeValueWrites};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::flat_package::FlatPackage;
use crate::hashmap::IndexSet;
use crate::logger::{Bail, ErrorSink};
use crate::name::minted_name;
use crate::synthesis::common::{handle_identical, not_expr};
use crate::tir::{
    LetStorage, ResolvedType, TirBinaryOp, TirBlock, TirExpr, TirExprKind, TirLocal, TirPattern,
    TirStmt, TirStmtKind, TirUnaryOp, TypeId, capture_source_locals,
};
use crate::tir_visitor::{TirOptVisitor, TirRefVisitor, opt_walk_expr, opt_walk_stmt};
use crate::token::Span;
use crate::type_table::TypeTable;

pub fn insert_write_backs(
    flat: &mut FlatPackage,
    call_graph: &CallGraph,
    calls: &CallRetention,
    functor_rows: &FunctorRows,
    closure_captures: &ClosureCaptures,
    errors: &dyn ErrorSink,
) -> Result<(), Bail> {
    let type_table = flat.type_table.clone();
    let type_table = type_table.borrow();
    let carrying = RefCarrying::new(&type_table, closure_captures);
    let replaced = whole_value_writes::compute(flat, call_graph, &carrying);
    for func_rc in &flat.functions {
        let mut func = func_rc.borrow_mut();
        let local_count = func.local_count;
        let locals = std::mem::take(&mut func.locals);
        let replaced_locals = func
            .body
            .as_ref()
            .map(|body| {
                whole_value_writes::replaced_locals(
                    whole_value_writes::Body::Block(body),
                    &replaced,
                    &carrying,
                )
            })
            .unwrap_or_default();
        let lent_to_scopes = func
            .body
            .as_ref()
            .map(|body| lent_only_to_scopes(&type_table, whole_value_writes::Body::Block(body)))
            .unwrap_or_default();
        let mut pass = WriteBack {
            type_table: &type_table,
            carrying: &carrying,
            calls,
            functor_rows,
            replaced: &replaced,
            replaced_locals,
            local_count,
            local_base: 0,
            locals,
            detached_locals: IndexSet::default(),
            referenced_locals: func.address_taken_locals.clone(),
            lent_to_scopes,
            stand_ins: IndexSet::default(),
            lent_locals: IndexSet::default(),
            ref_temps: Vec::new(),
            refused: None,
        };
        if let Some(body) = func.body.as_mut() {
            pass.hold_pattern_bindings(whole_value_writes::Body::Block(body));
            pass.visit_block(body);
        }
        func.local_count = pass.local_count;
        func.locals = pass.locals;
        // `reify` marks the address-taken locals before this pass runs, and that
        // mark is what makes `boxing` promote a slot to the box a reference needs.
        for temp in pass.ref_temps {
            func.address_taken_locals.insert(temp);
        }
        if let Some((span, reason)) = &pass.refused {
            return Err(errors.fatal_in(
                &func.module_source,
                Diagnostic {
                    severity: Severity::Error,
                    code: Code::ImmutableAssignment,
                    message: format!(
                        "a mutable reference to a field or element of a replace-on-assign \
                         type is a detached copy, so a whole-value write through it would be \
                         lost: {reason}"
                    ),
                    span: Some(DiagnosticSpan::from_span(span, None)),
                },
            ));
        }
    }
    Ok(())
}

/// The `&mut` of a local of a replace type `expr` is, if it is one.
fn mut_ref_of_local(type_table: &TypeTable, expr: &TirExpr) -> Option<u32> {
    if let TirExprKind::Unary {
        op: TirUnaryOp::MutRef,
        expr: place,
    } = &expr.kind
        && let TirExprKind::Local { index, .. } = place.kind
        && type_table.is_boxed_reference_target(place.type_id)
    {
        return Some(index);
    }
    None
}

/// The locals of a replace type that nothing but a scoped form takes a
/// reference to: a call argument, or a pattern's scrutinee, whose arms store
/// back to the local by name. Each lends a temp, so the local itself needs no
/// cell (WEP: Writable References).
fn lent_only_to_scopes(
    type_table: &TypeTable,
    body: whole_value_writes::Body<'_>,
) -> IndexSet<u32> {
    struct Lending<'a> {
        type_table: &'a TypeTable,
        lent: IndexSet<u32>,
        referenced: IndexSet<u32>,
    }
    impl Lending<'_> {
        fn lend(&mut self, expr: &TirExpr) {
            if let Some(local) = mut_ref_of_local(self.type_table, expr) {
                self.lent.insert(local);
            } else {
                self.visit_expr(expr);
            }
        }
    }
    impl TirRefVisitor for Lending<'_> {
        fn visit_expr(&mut self, expr: &TirExpr) {
            match &expr.kind {
                TirExprKind::Call { args, .. } => {
                    for arg in args {
                        self.lend(&arg.expr);
                    }
                }
                TirExprKind::IndirectCall { callee, args } => {
                    self.visit_expr(callee);
                    for arg in args {
                        self.lend(arg);
                    }
                }
                TirExprKind::Match { expr, arms } => {
                    self.lend(expr);
                    for arm in arms {
                        self.visit_pattern(&arm.pattern);
                        if let Some(guard) = &arm.guard {
                            self.visit_expr(guard);
                        }
                        self.visit_expr(&arm.body);
                    }
                }
                TirExprKind::Unary {
                    op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                    expr: place,
                } if let TirExprKind::Local { index, .. } = place.kind => {
                    if !self.type_table.ref_is_copy(expr.type_id) {
                        self.referenced.insert(index);
                    }
                }
                TirExprKind::Closure { captures, .. } => {
                    self.referenced
                        .extend(captures.iter().filter_map(|capture| capture.source.local()));
                }
                _ => self.walk_expr_in_frame(expr),
            }
        }
    }
    let mut lending = Lending {
        type_table,
        lent: IndexSet::default(),
        referenced: IndexSet::default(),
    };
    match body {
        whole_value_writes::Body::Block(block) => lending.visit_block(block),
        whole_value_writes::Body::Expr(expr) => lending.visit_expr(expr),
    }
    lending
        .lent
        .into_iter()
        .filter(|local| !lending.referenced.contains(local))
        .collect()
}

/// Whether `expr` is a `&mut` of one of `stand_ins`, a local of `lent_locals`
/// holding one, or a closure capturing either: a write it makes after the
/// scope's store back reaches no place.
fn lends(stand_ins: &IndexSet<u32>, lent_locals: &IndexSet<u32>, expr: &TirExpr) -> bool {
    match &expr.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::MutRef,
            expr,
        } => matches!(expr.kind, TirExprKind::Local { index, .. } if stand_ins.contains(&index)),
        TirExprKind::Local { index, .. } => lent_locals.contains(index),
        TirExprKind::Closure { captures, .. } => capture_source_locals(captures)
            .any(|local| stand_ins.contains(&local) || lent_locals.contains(&local)),
        _ => false,
    }
}

/// The `&mut` of a stand-in `expr` yields, through the values it yields.
fn lent_in(stand_ins: &IndexSet<u32>, lent_locals: &IndexSet<u32>, expr: &TirExpr) -> Option<Span> {
    yielded(expr, &|expr| {
        lends(stand_ins, lent_locals, expr).then_some(expr.span)
    })
}

/// What `leaf` answers for `expr`, or for a value it yields through a block's
/// tail or a branch.
fn yielded(expr: &TirExpr, leaf: &dyn Fn(&TirExpr) -> Option<Span>) -> Option<Span> {
    if let Some(span) = leaf(expr) {
        return Some(span);
    }
    match &expr.kind {
        TirExprKind::Block(block) | TirExprKind::LabeledBlock { block, .. } => {
            block.tail_expr().and_then(|value| yielded(value, leaf))
        }
        TirExprKind::If {
            then_branch,
            else_branch,
            ..
        } => std::iter::once(then_branch)
            .chain(else_branch.as_deref())
            .filter_map(TirBlock::tail_expr)
            .find_map(|value| yielded(value, leaf)),
        TirExprKind::Match { arms, .. } => arms.iter().find_map(|arm| yielded(&arm.body, leaf)),
        _ => None,
    }
}

struct WriteBack<'a> {
    type_table: &'a TypeTable,
    carrying: &'a RefCarrying<'a>,
    /// What a direct call keeps of its arguments.
    calls: &'a CallRetention,
    /// What a call through a function value of each functor type keeps. Read
    /// where no callee name is available, so an indirect call is refused on the
    /// same ground a direct one is rather than on a different reading.
    functor_rows: &'a FunctorRows,
    /// Positions a callee replaces outright — what a lost write-back costs.
    replaced: &'a WholeValueWrites,
    /// Local slots this body replaces through, so a binding used only to mutate
    /// a payload is not refused.
    replaced_locals: IndexSet<u32>,
    local_count: u32,
    /// Locals from `local_base` up. A function owns its parameters' slots too,
    /// so its base is 0; a closure keeps parameters outside `body_locals`.
    local_base: u32,
    locals: Vec<TirLocal>,
    /// Local slots this body bound a detached reference to. Reading one yields
    /// that reference, so a sink reached through the variable is the same escape
    /// as spelling the reference there.
    detached_locals: IndexSet<u32>,
    /// Locals this body references somewhere, which a reference value may name.
    referenced_locals: IndexSet<u32>,
    /// Locals of a replace type only a scoped form takes `&mut` of, each lent
    /// through a temp, so no reference value names one.
    lent_to_scopes: IndexSet<u32>,
    /// Mutable locals bound `Aliased` to a value of a replace type: each holds
    /// a copy that stands in for storage elsewhere until its scope stores it
    /// back, as `reify` reads a scoped `&mut xs[i]`.
    stand_ins: IndexSet<u32>,
    /// Locals bound to a `&mut` of a stand-in, such as a binding a scope lends.
    lent_locals: IndexSet<u32>,
    ref_temps: Vec<u32>,
    /// The first detached reference with no write-back point, and why.
    refused: Option<(Span, String)>,
}

/// A local this pass planted, and the reads of it the rewrite needs.
struct Temp {
    index: u32,
    name: String,
    type_id: TypeId,
    span: Span,
}

impl Temp {
    fn read(&self) -> TirExpr {
        TirExpr::new(
            TirExprKind::Local {
                index: self.index,
                name: self.name.clone(),
            },
            self.type_id,
            self.span,
        )
    }
}

impl WriteBack<'_> {
    /// Bind `value` to a fresh local. A temp standing in for storage the
    /// caller still owns — a place, or a reference to one — is `Aliased`. A
    /// by-value argument and a call's result are `Planned`: value semantics
    /// still owe the one its copy, and the other may be a projection of the
    /// temp.
    fn bind(
        &mut self,
        prefix: &mut Vec<TirStmt>,
        what: &str,
        value: TirExpr,
        is_mut: bool,
        storage: LetStorage,
    ) -> Temp {
        assert_eq!(
            u32::try_from(self.locals.len()).unwrap() + self.local_base,
            self.local_count
        );
        let (type_id, span) = (value.type_id, value.span);
        let index = self.local_count;
        self.local_count += 1;
        self.locals.push(TirLocal::synth(index, type_id, is_mut));
        let name = minted_name(what, index);
        prefix.push(TirStmt::new(
            TirStmtKind::Let {
                name: name.clone(),
                local_index: index,
                is_mut,
                type_id,
                value: Some(value),
                storage,
            },
            span,
        ));
        Temp {
            index,
            name,
            type_id,
            span,
        }
    }

    fn refuse(&mut self, span: Span, reason: String) {
        self.refused.get_or_insert((span, reason));
    }

    /// Refuse a detached reference put into storage outliving the expression
    /// that took it, which no point in this body is late enough to write back.
    /// So is a `&mut` of a [`Self::stand_ins`] local, which its scope stores
    /// back.
    fn refuse_stored(&mut self, expr: &TirExpr, sink: &str) {
        if let Some(place) = self
            .detached_in_value_position(expr)
            .or_else(|| self.lent_in_value_position(expr))
        {
            self.refuse(place, format!("{sink} holds it past the reference"));
        }
    }

    /// A detached reference `expr` can yield, following the value positions one
    /// reaches storage through. The first is the whole answer, since only the
    /// first refusal is reported.
    fn detached_in_value_position(&self, expr: &TirExpr) -> Option<Span> {
        yielded(expr, &|expr| {
            if let Some(place) = self.detached_ref(expr) {
                return Some(place.span);
            }
            match &expr.kind {
                TirExprKind::Local { index, .. } => {
                    self.detached_locals.contains(index).then_some(expr.span)
                }
                _ => None,
            }
        })
    }

    /// A `&mut` of a stand-in `expr` can yield, as
    /// [`Self::detached_in_value_position`] follows the value positions.
    fn lent_in_value_position(&self, expr: &TirExpr) -> Option<Span> {
        lent_in(&self.stand_ins, &self.lent_locals, expr)
    }

    /// Note that `local` holds a detached reference. Only a binding something
    /// replaces through loses a write: one used to mutate a payload lands
    /// through the box either way. Reading the binding hands the same
    /// reference on, so a later sink is the same escape.
    fn hold_detached(&mut self, local: u32, span: Span, holder: &str) {
        if self.replaced_locals.contains(&local) {
            self.refuse(span, format!("{holder} holds it past the reference"));
        }
        self.detached_locals.insert(local);
    }

    /// Note every pattern binding of `body` that holds a detached reference,
    /// and every stand-in and local lent one, ahead of the walk: a sink is
    /// asked before the walk reaches a `match` inside the value it holds.
    fn hold_pattern_bindings(&mut self, body: whole_value_writes::Body<'_>) {
        let mut bindings = PatternBindings {
            type_table: self.type_table,
            carrying: self.carrying,
            detached: Vec::new(),
            stand_ins: IndexSet::default(),
            lent_locals: IndexSet::default(),
        };
        match body {
            whole_value_writes::Body::Block(block) => bindings.visit_block(block),
            whole_value_writes::Body::Expr(expr) => bindings.visit_expr(expr),
        }
        for (local, span) in bindings.detached {
            self.hold_detached(local, span, "a pattern binding");
        }
        self.stand_ins = bindings.stand_ins;
        self.lent_locals = bindings.lent_locals;
        // A stand-in's own scope stores it back, and lending it keeps to that.
        self.lent_to_scopes
            .retain(|local| !self.stand_ins.contains(local));
        self.referenced_locals
            .retain(|local| !self.lent_to_scopes.contains(local));
    }

    /// Walk a closure body against its own local namespace, seeding its own
    /// address-taken set — which is what `boxing` reads on the way in.
    fn visit_closure(
        &mut self,
        param_count: usize,
        body: &mut TirExpr,
        address_taken_locals: &mut IndexSet<u32>,
        body_locals: &mut Vec<TirLocal>,
    ) -> bool {
        let local_base = u32::try_from(param_count).unwrap();
        let mut inner = WriteBack {
            type_table: self.type_table,
            carrying: self.carrying,
            calls: self.calls,
            functor_rows: self.functor_rows,
            replaced: self.replaced,
            // A closure body's slots are its own, so what it replaces through
            // is its own question too.
            replaced_locals: whole_value_writes::replaced_locals(
                whole_value_writes::Body::Expr(body),
                self.replaced,
                self.carrying,
            ),
            local_count: local_base + u32::try_from(body_locals.len()).unwrap(),
            local_base,
            locals: std::mem::take(body_locals),
            detached_locals: IndexSet::default(),
            referenced_locals: address_taken_locals.clone(),
            lent_to_scopes: lent_only_to_scopes(
                self.type_table,
                whole_value_writes::Body::Expr(body),
            ),
            stand_ins: IndexSet::default(),
            lent_locals: IndexSet::default(),
            ref_temps: Vec::new(),
            refused: None,
        };
        inner.hold_pattern_bindings(whole_value_writes::Body::Expr(body));
        // An expression-bodied closure yields its body; a block-bodied one must
        // spell `return`, which `visit_stmt` catches.
        inner.refuse_stored(body, "the returned value");
        let changed = inner.visit_expr(body);
        *body_locals = inner.locals;
        address_taken_locals.extend(inner.ref_temps);
        if let Some((span, reason)) = inner.refused {
            self.refuse(span, reason);
        }
        changed
    }

    /// Whether a `&mut` to `place` is a detached box: a replace type's. Only a
    /// `variant` is written so, and only a generic body hides the rest — the
    /// reference site refuses theirs where it can read the type. A field or an
    /// element boxed by [`TypeTable::boxes_slot`] is its own box, which `*r`
    /// reaches.
    fn detaches(&self, place: &TirExpr) -> bool {
        self.type_table.is_boxed_reference_target(place.type_id)
            && !(matches!(
                place.kind,
                TirExprKind::FieldAccess { .. }
                    | TirExprKind::Unary {
                        op: TirUnaryOp::Deref,
                        ..
                    }
            ) && self.type_table.boxes_slot(place.type_id))
    }

    /// Whether `arg` *takes* a detached reference, by any route. Forwarding one it
    /// was already handed is not taking one — the box is the caller's, and
    /// whether that detached is the caller's question. This is the safety test;
    /// the shape tests below only decide whether a write-back can be emitted.
    fn takes_a_detached_ref(&self, arg: &TirExpr) -> bool {
        self.detached_in_value_position(arg).is_some()
    }

    /// The positions whose referent the call can keep a reference to past its
    /// end. Keeping only values read out of one keeps nothing that points at
    /// the temp standing in for it: `Option::take` hands back what the slot
    /// held, a reference among it, and the slot is stored back all the same.
    fn keeps_the_referent(
        &self,
        retained: &Retained,
        result: TypeId,
        args: &[&mut TirExpr],
    ) -> IndexSet<u32> {
        let into =
            |held: TypeId, referent: TypeId| self.carrying.holds_a_reference_into(held, referent);
        let lands_in = |landing: u32, referent: TypeId| match landing {
            RESULT => into(result, referent),
            param => into(args[param as usize].type_id, referent),
        };
        retained
            .positions()
            .into_iter()
            .filter(|&position| {
                let (ResolvedType::Ref(referent) | ResolvedType::MutRef(referent)) =
                    *self.type_table.get(args[position as usize].type_id)
                else {
                    return true;
                };
                if let Some(escape) = retained.escape(position) {
                    return escape
                        .types
                        .as_ref()
                        .is_none_or(|types| types.iter().any(|&t| into(t, referent)))
                        || escape.landings.iter().any(|&l| lands_in(l, referent));
                }
                retained
                    .destinations(position)
                    .is_none_or(|landings| landings.iter().any(|&l| lands_in(l, referent)))
            })
            .collect()
    }

    /// Whether `arg` is `&mut` of a [`Self::stand_ins`] local, which its scope
    /// stores back once the call returns, or a local holding one: a reference
    /// the callee keeps would write a copy no store reaches.
    fn lends_a_stand_in(&self, arg: &TirExpr) -> bool {
        lends(&self.stand_ins, &self.lent_locals, arg)
    }

    /// The place a detached `&mut` references, if `arg` is one. Of the places only
    /// `&mut local` is undetached — [`super::boxing`] collapses it to the
    /// local's own slot, so that box *is* the storage. Every other one, a
    /// capture and a deref alike, is wrapped in a fresh box nothing else can
    /// see: `&mut *p` re-boxes what `p` points at, whatever `p` is. `&mut xs[i]`
    /// arrives here as `&mut *xs.index_ref(i)`, hence the deref.
    fn detached_ref<'e>(&self, arg: &'e TirExpr) -> Option<&'e TirExpr> {
        let TirExprKind::Unary {
            op: TirUnaryOp::MutRef,
            expr: place,
        } = &arg.kind
        else {
            return None;
        };
        let detached = match place.kind {
            TirExprKind::FieldAccess { .. }
            | TirExprKind::Index { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                ..
            } => true,
            TirExprKind::Local { index, .. } => self.lent_to_scopes.contains(&index),
            _ => false,
        };
        (detached && self.detaches(place)).then_some(place.as_ref())
    }

    /// The subset [`Self::wrap`] can also store back to: a place whose
    /// assignment reaches the storage the temp was read from. A projection
    /// always does — it lands on whatever object the base evaluated to, which
    /// is the one the read came from. A whole `*p` does only when `p` names a
    /// slot: a source `xs[i]` reaches here as `*xs.index_ref(i)`, whose box is
    /// already detached from the element, so storing back through it needs an
    /// `index_assign` the pass cannot synthesise. The `Index` arm is for a
    /// tuple's positional field. A whole capture is out for the same reason a
    /// list element is: assigning it lands in the closure's environment, which
    /// closure lowering filled with a copy of the enclosing slot before this
    /// pass ran, so the store would be silently dropped. A projection *through*
    /// a capture stays in — it lands on the object the capture copied.
    fn detached_place<'e>(&self, arg: &'e TirExpr) -> Option<&'e TirExpr> {
        let place = self.detached_ref(arg)?;
        match &place.kind {
            TirExprKind::Local { .. }
            | TirExprKind::FieldAccess { .. }
            | TirExprKind::Index { .. } => Some(place),
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => place_root(inner).is_some().then_some(place),
            _ => None,
        }
    }

    /// Whether the callee can reach the storage `place` names through `sibling`,
    /// a reference to its root or a reference that may alias that root.
    fn reaches(&self, sibling: &TirExpr, place: &TirExpr) -> bool {
        let Some(root) = place_root(place) else {
            return false;
        };
        if let TirExprKind::Unary {
            op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
            expr: referent,
        } = &sibling.kind
            && place_root(referent) == Some(root)
        {
            return !disjoint(referent, place);
        }
        if !self.type_table.is_reference(sibling.type_id) {
            return false;
        }
        place_root(sibling) == Some(root)
            || matches!(root, Root::Local(index) if self.referenced_locals.contains(&index))
    }

    /// Read every step of `place` that is not already a slot into a temp, so
    /// spelling the place a second time re-runs no side effect.
    fn hoist_place(&mut self, place: &mut TirExpr, prefix: &mut Vec<TirStmt>) {
        match &mut place.kind {
            TirExprKind::FieldAccess { expr, .. }
            | TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr,
            } => self.hoist_place(expr, prefix),
            TirExprKind::Index { expr, index } => {
                self.hoist_place(expr, prefix);
                self.hoist_operand(index, prefix);
            }
            _ => self.hoist_operand(place, prefix),
        }
    }

    /// Bind a step of a place, which stands in for the place's own storage, to
    /// a temp and leave a read of it behind — unless re-reading it costs
    /// nothing and still names the same thing: a slot, which the place's own
    /// assignment re-reads the same way.
    fn hoist_operand(&mut self, expr: &mut TirExpr, prefix: &mut Vec<TirStmt>) {
        if matches!(
            expr.kind,
            TirExprKind::Local { .. } | TirExprKind::Capture { .. }
        ) {
            return;
        }
        self.hoist_argument(expr, prefix, LetStorage::Aliased);
    }

    /// The same for an argument moved ahead of the call, where a slot is *not*
    /// free to re-read: a place this loop reads after it can write that slot —
    /// `f(n, &mut xs[bump(&mut n)].item)` reads `n` before `bump`. Only a
    /// literal, which no prefix statement can move, stays in the call.
    fn hoist_argument(
        &mut self,
        expr: &mut TirExpr,
        prefix: &mut Vec<TirStmt>,
        storage: LetStorage,
    ) {
        if matches!(
            expr.kind,
            TirExprKind::IntLiteral { .. }
                | TirExprKind::FloatLiteral { .. }
                | TirExprKind::BoolLiteral(_)
                | TirExprKind::CharLiteral(_)
                | TirExprKind::StringLiteral(_)
                | TirExprKind::Unit
                | TirExprKind::Null
        ) {
            return;
        }
        let placeholder = TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, expr.span);
        let value = std::mem::replace(expr, placeholder);
        *expr = self
            .bind(prefix, "write_back_place", value, false, storage)
            .read();
    }

    /// `{ let t = local; match &mut t { … } }`: the arms store back to the
    /// local by name, so the scrutinee lends a temp.
    fn lend_scrutinee(&mut self, matched: &mut TirExpr) {
        let TirExprKind::Match {
            expr: scrutinee, ..
        } = &mut matched.kind
        else {
            return;
        };
        let Some(local) = mut_ref_of_local(self.type_table, scrutinee) else {
            return;
        };
        if !self.lent_to_scopes.contains(&local) {
            return;
        }
        let TirExprKind::Unary { expr: place, .. } = &scrutinee.kind else {
            unreachable!("`mut_ref_of_local` answers a `&mut`")
        };
        let place = (**place).clone();
        let (ref_type, span) = (scrutinee.type_id, scrutinee.span);
        let mut stmts = Vec::new();
        let temp = self.bind(&mut stmts, "write_back", place, true, LetStorage::Aliased);
        self.ref_temps.push(temp.index);
        **scrutinee = TirExpr::new(
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: Box::new(temp.read()),
            },
            ref_type,
            span,
        );
        let (match_type, span) = (matched.type_id, matched.span);
        let placeholder = TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, span);
        let original = std::mem::replace(matched, placeholder);
        stmts.push(TirStmt::new(TirStmtKind::Expr(original), span));
        *matched = TirExpr::new(
            TirExprKind::Block(TirBlock { stmts, span }),
            match_type,
            span,
        );
    }

    /// `{ let t = place; let b = t; let r = f(&mut t); if t !== b { let m = t; place = m }; r }`
    /// — the call keeps its position, so a `?` on it still sees the write-back
    /// run first.
    fn wrap(&mut self, call: &mut TirExpr) {
        // Every call node in the program reaches here, so nothing is allocated
        // until an argument is one of the few this pass has anything to say
        // about.
        let touched = match &call.kind {
            TirExprKind::Call { args, .. } => args.iter().any(|arg| {
                self.takes_a_detached_ref(&arg.expr) || self.lends_a_stand_in(&arg.expr)
            }),
            TirExprKind::IndirectCall { args, .. } => args
                .iter()
                .any(|arg| self.takes_a_detached_ref(arg) || self.lends_a_stand_in(arg)),
            _ => return,
        };
        if !touched {
            return;
        }
        let mut prefix: Vec<TirStmt> = Vec::new();
        // An indirect callee is an expression, and it runs before the
        // arguments, so it has to reach the prefix before any place does — a
        // slot no more freely than anything else, since a place read after it
        // can write that slot: `g(&mut xs[swap(&mut g)].item)` calls the `g` it
        // was before `swap`.
        if let TirExprKind::IndirectCall { callee, args } = &mut call.kind
            && args.iter().any(|arg| self.detached_place(arg).is_some())
        {
            self.hoist_argument(callee, &mut prefix, LetStorage::Aliased);
        }
        // A direct callee declares the positions it keeps a reference past the
        // call; an indirect one carries them on its function type.
        let (callee, retained, replaced, has_receiver, args): (_, _, _, _, Vec<&mut TirExpr>) =
            match &mut call.kind {
                TirExprKind::Call { func, args, .. } => (
                    func.name.clone(),
                    self.calls
                        .of_call(func, args.len(), self.carrying.holds(call.type_id)),
                    self.replaced
                        .get(&func.module_source, &func.name)
                        .cloned()
                        .unwrap_or_default(),
                    args.receiver().is_some(),
                    args.iter_mut().map(|a| &mut a.expr).collect(),
                ),
                TirExprKind::IndirectCall { callee, args } => {
                    // Nothing here names the body that will run, so what it
                    // keeps is the join over every function value of the
                    // callee's type — the same reading the copy analysis takes,
                    // so the two no longer disagree. What it replaces is still
                    // unknown, and over-approximating that only costs a store.
                    let stores = self.functor_rows.retained(callee, args.len());
                    let replaced: IndexSet<u32> = (0..u32::try_from(args.len()).unwrap()).collect();
                    (
                        "a function value".to_string(),
                        stores,
                        replaced,
                        false,
                        args.iter_mut().collect(),
                    )
                }
                _ => return,
            };
        let escaping = self.keeps_the_referent(&retained, call.type_id, &args);
        // What is at risk is decided by the argument's *type* and what the
        // callee does with it, never by the shape of the expression: a shape
        // this pass fails to recognise then costs a refusal, not a lost write.
        let at_risk: Vec<bool> = args
            .iter()
            .enumerate()
            .map(|(position, arg)| {
                let position = u32::try_from(position).unwrap();
                (self.takes_a_detached_ref(arg)
                    && (escaping.contains(&position) || replaced.contains(&position)))
                    || (self.lends_a_stand_in(arg) && escaping.contains(&position))
            })
            .collect();
        // Only a position the callee can replace has anything to store back.
        // `replaced` over-approximates, so gating on it never hides a write:
        // saying "replaces" where it does not costs a redundant store, and the
        // analysis has no path that says "does not" where it does.
        // A local lent to a call is lent through its temp whatever the callee
        // does, so the local needs no cell; only a replacement is stored back.
        let detached: Vec<bool> = args
            .iter()
            .enumerate()
            .map(|(position, arg)| {
                self.detached_place(arg).is_some_and(|place| {
                    replaced.contains(&u32::try_from(position).unwrap())
                        || matches!(place.kind, TirExprKind::Local { .. })
                })
            })
            .collect();
        // Until the store back the new value is in the temp alone, so a sibling
        // on the same storage reads the old one and has its own write undone.
        let shared: Vec<bool> = args
            .iter()
            .enumerate()
            .map(|(position, arg)| {
                detached[position]
                    && self.detached_place(arg).is_some_and(|place| {
                        args.iter().enumerate().any(|(other, sibling)| {
                            other != position && self.reaches(sibling, place)
                        })
                    })
            })
            .collect();
        // Everything up to the last place moves to the prefix; what follows it
        // already evaluates after that place, so it stays in the call.
        let last_place = detached.iter().rposition(|&d| d);
        if last_place.is_none() && !at_risk.iter().any(|&r| r) {
            return;
        }
        let last_place = last_place.unwrap_or(0);
        let mut write_backs: Vec<TirStmt> = Vec::new();
        for (position, arg) in args.into_iter().enumerate() {
            if !detached[position] {
                // No write-back is possible for this shape. It only matters if
                // the callee would actually replace what it names.
                if at_risk[position] {
                    // Why there is no write-back point differs: a stored reference
                    // outlives every point in this body, where a replaced one
                    // has a point but no place this pass can spell.
                    let why = if escaping.contains(&u32::try_from(position).unwrap()) {
                        "retains it, so it outlives the call"
                    } else {
                        "replaces it, and no place here can be stored back to"
                    };
                    self.refuse(arg.span, format!("'{callee}' {why}"));
                    continue;
                }
                // The prefix runs ahead of the call, so an argument left in the
                // call would evaluate after a place this loop already read.
                // Reading it here keeps the arguments in source order — as the
                // call's own argument, so value semantics still copy it. A
                // receiver is the exception: `lower` never copies one, so its
                // temp stands in for the caller's storage rather than a
                // snapshot of it.
                if position < last_place {
                    let storage = if has_receiver && position == 0 {
                        LetStorage::Aliased
                    } else {
                        LetStorage::Planned
                    };
                    self.hoist_argument(arg, &mut prefix, storage);
                }
                continue;
            }
            let place = self.detached_place(arg).expect("detached above");
            // A local the callee keeps, or a sibling reaches, stays its own cell
            // for this call, which every route then shares.
            if matches!(place.kind, TirExprKind::Local { .. })
                && (escaping.contains(&u32::try_from(position).unwrap()) || shared[position])
            {
                continue;
            }
            if escaping.contains(&u32::try_from(position).unwrap()) {
                self.refuse(
                    arg.span,
                    format!("'{callee}' retains it, so it outlives the call"),
                );
                continue;
            }
            if shared[position] {
                self.refuse(
                    arg.span,
                    format!(
                        "'{callee}' replaces it, and another argument reaches the same storage, \
                         which would read the old value and have its own write undone"
                    ),
                );
                continue;
            }
            let span = arg.span;
            let mut place = place.clone();
            // The place is spelled twice — read before the call, assigned
            // after — so anything in it that is not a plain slot is read once
            // into a temp first.
            self.hoist_place(&mut place, &mut prefix);
            // The temp aliases the place, so payload mutation through it lands
            // without any store back.
            let temp = self.bind(
                &mut prefix,
                "write_back",
                place.clone(),
                true,
                LetStorage::Aliased,
            );
            self.ref_temps.push(temp.index);
            let lent_to = TirExpr::new(
                TirExprKind::Unary {
                    op: TirUnaryOp::MutRef,
                    expr: Box::new(temp.read()),
                },
                arg.type_id,
                span,
            );
            if !replaced.contains(&u32::try_from(position).unwrap()) {
                *arg = lent_to;
                continue;
            }
            // The store is the temp's last read, so it hands the storage over
            // rather than copying the whole payload.
            let mut store_back: Vec<TirStmt> = Vec::new();
            let lent_local = matches!(place.kind, TirExprKind::Local { .. });
            let moved = self.bind(
                &mut store_back,
                "moved_",
                temp.read(),
                false,
                LetStorage::Taken,
            );
            store_back.push(TirStmt::new(
                TirStmtKind::Expr(TirExpr::new(
                    TirExprKind::Assign {
                        target: Box::new(place),
                        value: Box::new(moved.read()),
                    },
                    TypeTable::UNIT,
                    span,
                )),
                span,
            ));
            // Nothing but the temp reaches a lent local, so its store needs no
            // witness.
            if lent_local {
                write_backs.append(&mut store_back);
                *arg = lent_to;
                continue;
            }
            // Store back only what the callee replaced. An unconditional store
            // would also undo a write the callee made through another route to
            // the same place — `self`, or a sibling `&mut` argument. The witness
            // aliases what the temp held, never copies it: a copy would make
            // every call look like a whole-value write.
            let before = self.bind(
                &mut prefix,
                "before_",
                temp.read(),
                false,
                LetStorage::Aliased,
            );
            // An `externref` has no `ref.eq`: its identity is the host's to
            // answer, unless a guest value backs it.
            let replaced = if self.type_table.is_externref(temp.type_id) {
                not_expr(handle_identical(temp.read(), before.read()), span)
            } else {
                TirExpr::new(
                    TirExprKind::Binary {
                        left: Box::new(temp.read()),
                        op: TirBinaryOp::NotIdentical,
                        right: Box::new(before.read()),
                    },
                    TypeTable::BOOL,
                    span,
                )
            };
            write_backs.push(TirStmt::new(
                TirStmtKind::If {
                    condition: replaced,
                    then_block: TirBlock {
                        stmts: store_back,
                        span,
                    },
                    else_block: None,
                },
                span,
            ));
            *arg = lent_to;
        }
        if prefix.is_empty() {
            return;
        }

        let span = call.span;
        let result_type = call.type_id;
        let placeholder = TirExpr::new(TirExprKind::Unit, TypeTable::UNIT, span);
        let original = std::mem::replace(call, placeholder);
        let mut stmts = prefix;
        // The result may be a projection of the temp, which the place is about
        // to take over, so whether it needs a copy is the value-copy analysis'
        // call, as it would be at the call's own use site.
        let result = self.bind(
            &mut stmts,
            "write_back_result",
            original,
            false,
            LetStorage::Planned,
        );
        stmts.append(&mut write_backs);
        stmts.push(TirStmt::new(TirStmtKind::Expr(result.read()), span));
        *call = TirExpr::new(
            TirExprKind::Block(TirBlock { stmts, span }),
            result_type,
            span,
        );
    }
}

/// The slot a projection chain is rooted at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Root {
    Local(u32),
    Capture(u32),
}

/// Whether places `a` and `b` of one root are disjoint: some field steps
/// apart where every step above it may agree.
fn disjoint(a: &TirExpr, b: &TirExpr) -> bool {
    /// The field taken at each step from the root, `None` at an element. A
    /// dereference is no step: a field of a reference is the field of what it
    /// refers to.
    fn fields(expr: &TirExpr, out: &mut Vec<Option<u32>>) {
        match &expr.kind {
            TirExprKind::FieldAccess {
                expr, field_index, ..
            } => {
                fields(expr, out);
                out.push(Some(*field_index));
            }
            TirExprKind::Index { expr, .. } => {
                fields(expr, out);
                out.push(None);
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr,
            } => fields(expr, out),
            _ => {}
        }
    }
    let (mut a_fields, mut b_fields) = (Vec::new(), Vec::new());
    fields(a, &mut a_fields);
    fields(b, &mut b_fields);
    a_fields
        .iter()
        .zip(&b_fields)
        .any(|pair| matches!(pair, (Some(x), Some(y)) if x != y))
}

/// The slot `expr` reads storage out of, where it names storage this body can
/// spell again rather than a value a call produced.
fn place_root(expr: &TirExpr) -> Option<Root> {
    match &expr.kind {
        TirExprKind::Local { index, .. } => Some(Root::Local(*index)),
        TirExprKind::Capture { index, .. } => Some(Root::Capture(*index)),
        TirExprKind::FieldAccess { expr, .. }
        | TirExprKind::Index { expr, .. }
        | TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr,
        } => place_root(expr),
        _ => None,
    }
}

/// The pattern bindings of one body that hold a detached reference, each with
/// the span of the statement or arm that binds it. A `&mut` scrutinee binds what
/// it names by reference, the whole as well as each field, element and payload,
/// and a value of a replace type is read into a fresh box. A field, element or
/// payload [`TypeTable::boxes_slot`] boxes is its own box, which the binding
/// reaches; the whole never is. A binding whose slot already holds a `&mut`
/// binds that reference by value.
struct PatternBindings<'a> {
    type_table: &'a TypeTable,
    carrying: &'a RefCarrying<'a>,
    detached: Vec<(u32, Span)>,
    stand_ins: IndexSet<u32>,
    lent_locals: IndexSet<u32>,
}

impl PatternBindings<'_> {
    fn bind(&mut self, pattern: &TirPattern, scrutinee: &TirExpr, span: Span) {
        let type_table = self.type_table;
        let whole = Slot {
            ty: Some(type_table.reference_path(scrutinee.type_id).1),
            kind: PlaceKind::Storage,
        };
        let detached = &mut self.detached;
        for_each_pattern_binding_in(
            pattern,
            whole,
            self.carrying,
            &mut |local, type_id, slot| {
                if let ResolvedType::MutRef(pointee) = type_table.get(type_id)
                    && slot.ty.is_none_or(|held| held == *pointee)
                    && type_table.is_boxed_reference_target(*pointee)
                    && (slot.kind == PlaceKind::Storage || !type_table.boxes_slot(*pointee))
                {
                    detached.push((local, span));
                }
            },
        );
    }
}

impl TirRefVisitor for PatternBindings<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        // A value's own `let`s first, so a value yielding a local they lend
        // to is known to lend.
        self.walk_stmt(stmt);
        match &stmt.kind {
            TirStmtKind::LetDestructure { pattern, value } => {
                self.bind(pattern, value, stmt.span);
            }
            TirStmtKind::Let {
                value: Some(value),
                local_index,
                is_mut,
                storage,
                type_id,
                ..
            } => {
                if *is_mut
                    && *storage == LetStorage::Aliased
                    && self.type_table.is_boxed_reference_target(*type_id)
                {
                    self.stand_ins.insert(*local_index);
                }
                if lent_in(&self.stand_ins, &self.lent_locals, value).is_some() {
                    self.lent_locals.insert(*local_index);
                }
            }
            _ => {}
        }
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Match {
            expr: scrutinee,
            arms,
        } = &expr.kind
        {
            for arm in arms {
                self.bind(&arm.pattern, scrutinee, arm.span);
            }
        }
        self.walk_expr_in_frame(expr);
    }
}

impl TirOptVisitor for WriteBack<'_> {
    fn visit_stmt(&mut self, stmt: &mut TirStmt) -> bool {
        match &stmt.kind {
            // A TIR `Let` is a single binding; a destructuring `let` is a
            // pattern, whose bindings were noted ahead of the walk.
            TirStmtKind::Let {
                value: Some(value),
                local_index,
                ..
            } => {
                if let Some(place) = self.detached_in_value_position(value) {
                    self.hold_detached(*local_index, place, "a variable");
                }
            }
            TirStmtKind::Return { value: Some(value) } => {
                self.refuse_stored(value, "the returned value");
            }
            // A labeled block yields through its breaks as well as its tail,
            // which `detached_in_value_position` reads.
            TirStmtKind::Break {
                value: Some(value), ..
            } => self.refuse_stored(value, "the block's value"),
            _ => {}
        }
        opt_walk_stmt(self, stmt)
    }

    fn visit_expr(&mut self, expr: &mut TirExpr) -> bool {
        if let TirExprKind::Closure {
            params,
            body,
            address_taken_locals,
            body_locals,
            ..
        } = &mut expr.kind
        {
            return self.visit_closure(params.len(), body, address_taken_locals, body_locals);
        }
        match &expr.kind {
            TirExprKind::VariantConstruct {
                payload: Some(payload),
                ..
            } => self.refuse_stored(payload, "a variant payload"),
            TirExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    self.refuse_stored(&field.value, "a struct field");
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    self.refuse_stored(element, "an element");
                }
            }
            TirExprKind::Assign { value, .. } => self.refuse_stored(value, "a place"),
            _ => {}
        }
        let changed = opt_walk_expr(self, expr);
        let planted = self.ref_temps.len();
        self.wrap(expr);
        self.lend_scrutinee(expr);
        changed || self.ref_temps.len() != planted
    }
}
