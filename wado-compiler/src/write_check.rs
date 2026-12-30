//! The write check over the TIR reify emits: an assignment writes a place, a
//! `&mut` lends one for writing, and nothing on the way to the place's storage
//! forbids the write. A target that is no place, a write that lands in a
//! temporary, and one behind a `&` or an immutable binding are refused. A name
//! declared without an initializer is the binder's to judge where it is
//! assigned. A `&mut` of a temporary is no write anyone reads, so it is never
//! refused.
//!
//! A lend is a `&mut`, or a call of `IndexMut` lending an element of its
//! container. One a `&mut self` method takes as its receiver is judged at the
//! call, and every other one where it is evaluated. A write's walk toward its
//! storage stops at a lend on the way, which that lend's judgment covers; only
//! a subscript's accessor is the subscript's, judged with the write.

use std::ptr::from_ref;

use crate::affine_move_check::{judged_bodies, sort_in_source_order};
use crate::ast::Item;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::RefKind;
use crate::semantics::Semantics;
use crate::tir::{
    CallArg, CaptureSource, TirCapture, TirExpr, TirExprKind, TirFunction, TirLocal, TirModule,
    TirStmt, TirStmtKind, TirUnaryOp, TypeId,
};
use crate::tir_place::{
    Step, borrowed, is_accessor_call, is_index_accessor, lends_element, past_reinterprets, step,
};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;

/// A write the check refuses, and where its target is.
#[derive(Debug, Clone)]
pub struct WriteError {
    refusal: Refusal,
    site: Site,
    span: Span,
    module: String,
}

/// What writes the place, which words the refusal.
#[derive(Debug, Clone, PartialEq)]
enum Site {
    Assignment,
    /// A `&mut` written in the source.
    Lend,
    /// The receiver of the `&mut self` method of this name.
    Receiver(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Refusal {
    /// The target names no storage at all.
    NotAPlace,
    /// The target is a part of a value no variable holds.
    Temporary,
    /// A `&` stands between the target and its storage.
    ThroughSharedReference,
    /// The target is a binding not declared `mut`, replaced whole.
    ImmutableName(String),
    /// The target is a part of a binding not declared `mut`.
    ImmutableBinding(String),
    /// The target is a global not declared `mut`.
    ImmutableGlobal(String),
}

impl From<WriteError> for Diagnostic {
    fn from(e: WriteError) -> Self {
        let message = match (e.site, e.refusal) {
            (Site::Assignment, Refusal::NotAPlace) => {
                "cannot assign to an expression that is not a place".to_string()
            }
            (Site::Assignment, Refusal::Temporary) => {
                "cannot assign into a temporary; the write would be discarded".to_string()
            }
            (Site::Assignment, Refusal::ThroughSharedReference) => {
                "cannot assign through immutable reference".to_string()
            }
            (Site::Assignment, Refusal::ImmutableName(name)) => {
                format!("cannot assign to immutable variable '{name}'")
            }
            (Site::Assignment, Refusal::ImmutableBinding(name)) => {
                format!("cannot assign into immutable '{name}'")
            }
            (Site::Assignment, Refusal::ImmutableGlobal(name)) => {
                format!("cannot assign to immutable global variable '{name}'")
            }
            (Site::Lend, Refusal::ThroughSharedReference) => {
                "cannot take &mut through immutable reference".to_string()
            }
            (Site::Lend, Refusal::ImmutableBinding(name) | Refusal::ImmutableGlobal(name)) => {
                format!("cannot take &mut of immutable variable '{name}'")
            }
            (Site::Receiver(method), Refusal::ThroughSharedReference) => {
                format!("cannot call `&mut self` method `{method}` through immutable reference")
            }
            (
                Site::Receiver(method),
                Refusal::ImmutableBinding(name) | Refusal::ImmutableGlobal(name),
            ) => format!("cannot call `&mut self` method `{method}` on immutable '{name}'"),
            (Site::Lend | Site::Receiver(_), Refusal::NotAPlace | Refusal::Temporary) => {
                unreachable!("a lend of a temporary is never refused")
            }
            (Site::Lend | Site::Receiver(_), Refusal::ImmutableName(_)) => {
                unreachable!("a lend replaces no binding whole")
            }
        };
        Diagnostic {
            severity: Severity::Error,
            code: Code::ImmutableAssignment,
            message,
            span: Some(DiagnosticSpan::from_span(&e.span, Some(&e.module))),
        }
    }
}

/// The refused writes of every body the checks judge, in source order.
pub fn check_writes(sem: &Semantics) -> Vec<WriteError> {
    let mut out = Vec::new();
    judged_bodies(sem, |module, function, twin, _| {
        check_function(sem, module, function, &mut out);
        if let Some(twin) = twin {
            check_function(sem, module, twin, &mut out);
        }
    });
    sort_in_source_order(sem, &mut out, |error| (&error.module, error.span));
    out.dedup_by(|a, b| a.span == b.span && a.refusal == b.refusal && a.site == b.site);
    out
}

fn check_function(
    sem: &Semantics,
    module: &TirModule,
    function: &TirFunction,
    out: &mut Vec<WriteError>,
) {
    let Some(body) = &function.body else {
        return;
    };
    let mut checker = Checker {
        sem,
        module: &module.module_source,
        judged: IndexSet::default(),
        frames: vec![Frame {
            slots: function.locals.iter().map(Slot::of).collect(),
            captures: Vec::new(),
            operands: IndexMap::default(),
        }],
        out,
    };
    checker.visit_block(body);
}

/// What a write rooted at a slot needs to know of it.
#[derive(Clone)]
struct Slot {
    name: String,
    is_mut: bool,
    /// Whether it is declared without an initializer, so that the binder
    /// judges each assignment of it.
    uninitialized: bool,
}

impl Slot {
    fn of(local: &TirLocal) -> Slot {
        Slot {
            name: local.name.clone(),
            is_mut: local.is_mut,
            uninitialized: false,
        }
    }
}

/// A frame's slots, and the binding of an enclosing frame each capture reads.
struct Frame {
    slots: Vec<Slot>,
    captures: Vec<Slot>,
    /// The bindings reify made to read an operand once, by slot. Such a
    /// binding holds no place of its own, so a write into it is a write into
    /// the operand.
    operands: IndexMap<u32, Operand>,
}

/// A binding reify made to read an operand once.
struct Operand {
    /// What a write into it meets, by [`Reach`].
    outcomes: [Option<Refusal>; 3],
    /// Whether it holds the element a subscript's accessor lends, which a
    /// write through it reaches as the subscript's.
    subscript: bool,
}

/// What of a place a write replaces.
#[derive(Clone, Copy)]
enum Reach {
    /// The place itself.
    Whole,
    /// A part of it.
    Part,
    /// What a `&mut` on the way refers to.
    Referent,
}

impl Reach {
    /// The reach of a write into a part of what `self` reaches.
    fn into_part(self) -> Reach {
        match self {
            Reach::Whole | Reach::Part => Reach::Part,
            Reach::Referent => Reach::Referent,
        }
    }
}

struct Checker<'s, 'o> {
    sem: &'s Semantics,
    module: &'s ModuleSource,
    /// The lends already judged, by node: each is judged once.
    judged: IndexSet<*const TirExpr>,
    frames: Vec<Frame>,
    out: &'o mut Vec<WriteError>,
}

impl Checker<'_, '_> {
    fn frame(&self) -> &Frame {
        self.frames.last().expect("a body is walked in its frame")
    }

    fn refuse(&mut self, refusal: Refusal, site: Site, span: Span) {
        self.out.push(WriteError {
            refusal,
            site,
            span,
            module: self.module.source_path(),
        });
    }

    /// The binding the capture `capture` of a closure built in the current
    /// frame reads.
    fn captured(&self, capture: &TirCapture) -> Slot {
        let frame = self.frame();
        match capture.source {
            CaptureSource::Local(index) => frame.slots[index as usize].clone(),
            CaptureSource::Capture(slot) => frame.captures[slot as usize].clone(),
        }
    }

    /// Judge `site`'s write into `reach` of `place`, reported at `span`.
    fn judge(&mut self, site: Site, place: &TirExpr, reach: Reach, span: Span) {
        let refusal = match (&site, self.refusal(place, reach)) {
            (_, None) | (Site::Lend | Site::Receiver(_), Some(Refusal::Temporary)) => return,
            (_, Some(refusal)) => refusal,
        };
        self.refuse(refusal, site, span);
    }

    /// Judge the lend `lend` as `site`, reported at `span`: the place a
    /// `&mut` borrows, or the element an accessor lends. Any other `&mut` is
    /// one handed on, which reaches no further than the place it was read
    /// from lets it. A cast reinterpreting a reference reaches what it does.
    fn judge_lend(&mut self, site: Site, lend: &TirExpr, span: Span) {
        let reference = past_reinterprets(lend);
        if !self.judged.insert(from_ref(lend)) {
            return;
        }
        self.judged.insert(from_ref(reference));
        if let TirExprKind::Unary {
            op: TirUnaryOp::MutRef,
            expr: place,
        } = &reference.kind
        {
            self.judge(site, place, self.lent_reach(place.type_id), span);
        } else if lends_element(&self.sem.types, reference) || self.holds_subscript(reference) {
            if let TirExprKind::Call { args, .. } = &reference.kind {
                // The borrow of the container is this lend's own.
                self.judged.insert(from_ref(&args[0].expr));
            }
            let element = self
                .sem
                .types
                .referent(reference.type_id)
                .expect("an accessor lends a reference");
            self.judge(site, reference, self.lent_reach(element), span);
        } else {
            match self.sem.types.ref_kind(reference.type_id) {
                Some(RefKind::Mut) => self.judge(site, reference, Reach::Referent, span),
                // A `&mut self` receiver handed a `&`.
                Some(RefKind::ImmutableReference) => {
                    self.refuse(Refusal::ThroughSharedReference, site, span);
                }
                None => {}
            }
        }
    }

    fn is_cell_or_reference_to_one(&self, expr: &TirExpr) -> bool {
        let types = &self.sem.types;
        types.is_cell(types.peel_refs(expr.type_id))
    }

    /// What a lend of a place of type `lent` writes: a place holding a
    /// reference is written in what it names, which no binding's `mut`
    /// governs.
    fn lent_reach(&self, lent: TypeId) -> Reach {
        if self.sem.types.is_reference(lent) {
            Reach::Referent
        } else {
            Reach::Part
        }
    }

    /// How far a write into `reach` of `at` reaches once it goes through its
    /// base `base`, where `base` may be a reference: through a `&` it is
    /// refused, and through a `&mut` it reaches the referent. A reference an
    /// index accessor hands out is to a part of its container, which the walk
    /// goes on to. How a write into a part of a subscript's element reaches
    /// the container the elaborator settled, so which accessor reify chose
    /// refuses nothing; only the element replaced whole through a `&` is
    /// refused. Reached through, an accessor is never the place the write
    /// replaces whole.
    fn through(&self, at: &TirExpr, base: &TirExpr, reach: Reach) -> Result<Reach, Refusal> {
        let types = &self.sem.types;
        let kind = types.ref_kind(base.type_id);
        if is_accessor_call(base, types) || self.holds_subscript(base) {
            let settled = !matches!(reach, Reach::Whole) && subscript_accessor(at, types).is_some();
            return match kind {
                Some(RefKind::ImmutableReference) if !settled => {
                    Err(Refusal::ThroughSharedReference)
                }
                _ => Ok(reach.into_part()),
            };
        }
        match kind {
            Some(RefKind::ImmutableReference) => Err(Refusal::ThroughSharedReference),
            Some(RefKind::Mut) => Ok(Reach::Referent),
            None => Ok(reach),
        }
    }

    /// Why a write into `reach` of `at` is refused, if it is. The walk follows
    /// the place toward its storage, base by base, through every reference
    /// ([`Self::through`]): a `&` anywhere on the way refuses the write, even
    /// past a `&mut`. The element a subscript's accessor hands out is a part
    /// of its container. Any other lend on the way is judged on its own, so
    /// the walk stops there.
    fn refusal(&self, mut at: &TirExpr, mut reach: Reach) -> Option<Refusal> {
        let types = &self.sem.types;
        loop {
            let base = if let TirExprKind::Call { func, args, .. } = &at.kind
                && is_index_accessor(func, types)
            {
                // What an accessor returns is a temporary: the reference
                // replaced whole, or the element handed out by value.
                if matches!(reach, Reach::Whole) || self.sem.types.ref_kind(at.type_id).is_none() {
                    break;
                }
                reach = reach.into_part();
                container(args)
            } else if let Some((step_taken, base)) = step(at) {
                match step_taken {
                    // What a cell holds is written through a `&` and without
                    // `mut`, so nothing on the way to it refuses the write.
                    Step::Field if self.is_cell_or_reference_to_one(base) => return None,
                    Step::Field | Step::Payload | Step::Index => reach = reach.into_part(),
                    // The reference is judged below.
                    Step::Deref => {}
                    // A borrow on the way lends the place it is taken of,
                    // which its own check judges.
                    Step::Ref | Step::MutRef => return None,
                }
                base
            } else {
                break;
            };
            if lends_element(types, base) && subscript_accessor(at, types).is_none() {
                return None;
            }
            reach = match self.through(at, base, reach) {
                Ok(reach) => reach,
                Err(refusal) => return Some(refusal),
            };
            at = base;
        }
        let frame = self.frame();
        if let TirExprKind::Local { index, .. } = &at.kind
            && let Some(operand) = frame.operands.get(index)
        {
            return operand.outcomes[reach as usize].clone();
        }
        let part = match reach {
            Reach::Whole => false,
            Reach::Part => true,
            // The referent's storage is no binding's or temporary's.
            Reach::Referent => return None,
        };
        let slot = match &at.kind {
            TirExprKind::Local { index, .. } => &frame.slots[*index as usize],
            TirExprKind::Capture { index, .. } => &frame.captures[*index as usize],
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => {
                return (!self.global_is_mut(module_source, name))
                    .then(|| Refusal::ImmutableGlobal(name.clone()));
            }
            _ => {
                return Some(if part {
                    Refusal::Temporary
                } else {
                    Refusal::NotAPlace
                });
            }
        };
        if slot.is_mut {
            None
        } else if part {
            Some(Refusal::ImmutableBinding(slot.name.clone()))
        } else {
            (!slot.uninitialized).then(|| Refusal::ImmutableName(slot.name.clone()))
        }
    }

    /// Whether `expr` reads a binding holding a subscript's element, which
    /// its accessor lent.
    fn holds_subscript(&self, expr: &TirExpr) -> bool {
        matches!(&expr.kind, TirExprKind::Local { index, .. }
            if self.frame().operands.get(index).is_some_and(|operand| operand.subscript))
    }

    /// Visit what a subscript's accessor `accessor` reads: the container,
    /// past the borrow the accessor takes it by, and the subscripts. The
    /// accessor's lend is the subscript's, judged with the write.
    fn visit_subscript(&mut self, accessor: &TirExpr) {
        let TirExprKind::Call { args, .. } = &accessor.kind else {
            unreachable!("an accessor is a call");
        };
        self.visit_expr(container(args));
        for arg in &args[1..] {
            self.visit_expr(&arg.expr);
        }
    }

    /// Whether the global is declared `mut`, from its declaration: a partial
    /// [`Semantics`] may leave its module's TIR out.
    fn global_is_mut(&self, module_source: &ModuleSource, name: &str) -> bool {
        self.sem.modules[module_source]
            .items
            .iter()
            .find_map(|item| match item {
                Item::Global(global) if global.name == name => Some(global.mutable),
                _ => None,
            })
            .expect("a global read names a global its module declares")
    }
}

/// The accessor a subscript reads its element through, where `expr` is that
/// element: no lend the source wrote, but the subscript's, which a write
/// reaching it judges.
fn subscript_accessor<'t>(expr: &'t TirExpr, types: &TypeTable) -> Option<&'t TirExpr> {
    match &expr.kind {
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: accessor,
        } if expr.marks().element && is_accessor_call(accessor, types) => Some(accessor),
        _ => None,
    }
}

/// The place a call reaching an element writes a part of: the container it
/// takes first, past the borrow its receiver is taken by.
fn container(args: &[CallArg]) -> &TirExpr {
    let receiver = &args
        .first()
        .expect("an element's accessor takes its container first")
        .expr;
    borrowed(receiver).unwrap_or(receiver)
}

impl TirRefVisitor for Checker<'_, '_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let {
            local_index,
            value: None,
            ..
        } = &stmt.kind
        {
            let frame = self.frames.last_mut();
            frame.expect("a body is walked in its frame").slots[*local_index as usize]
                .uninitialized = true;
        }
        if let TirStmtKind::Let {
            local_index,
            value: Some(value),
            ..
        } = &stmt.kind
            && value.marks().operand
        {
            // A write through the operand meets what a write into its value
            // would.
            let operand = Operand {
                outcomes: [Reach::Whole, Reach::Part, Reach::Referent]
                    .map(|reach| self.refusal(value, reach)),
                subscript: value.marks().subscript,
            };
            self.frames
                .last_mut()
                .expect("a body is walked in its frame")
                .operands
                .insert(*local_index, operand);
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target, .. } => {
                self.judge(Site::Assignment, target, Reach::Whole, target.span);
            }
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                ..
            } if !self.global_is_mut(module_source, name) => {
                self.refuse(
                    Refusal::ImmutableGlobal(name.clone()),
                    Site::Assignment,
                    expr.span,
                );
            }
            // The store spans the whole assignment; the target starts where
            // its container does.
            TirExprKind::Call { args, .. } if expr.marks().element_store => {
                self.judge_lend(Site::Assignment, &args[0].expr, container(args).span);
            }
            TirExprKind::Call { .. } if expr.marks().subscript => {
                self.visit_subscript(expr);
                return;
            }
            TirExprKind::Call { func, .. } if lends_element(&self.sem.types, expr) => {
                // `&mut xs[i]` lends the element; a call spelled out names
                // the method.
                let site = match &func.method_info {
                    Some(method) if !expr.marks().element => {
                        Site::Receiver(method.method_name.clone())
                    }
                    _ => Site::Lend,
                };
                self.judge_lend(site, expr, expr.span);
            }
            TirExprKind::Call { .. } => {
                if let Some((receiver, func, _)) = expr.kind.as_method_call()
                    && self.sem.takes_mut_receiver(func, receiver.type_id)
                {
                    let method = func
                        .method_info
                        .as_ref()
                        .expect("a call with a receiver calls a method");
                    self.judge_lend(
                        Site::Receiver(method.method_name.clone()),
                        receiver,
                        expr.span,
                    );
                }
            }
            TirExprKind::Unary { .. }
                if let Some(accessor) = subscript_accessor(expr, &self.sem.types) =>
            {
                self.visit_subscript(accessor);
                return;
            }
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                ..
            } if !expr.marks().capture_box => {
                self.judge_lend(Site::Lend, expr, expr.span);
            }
            TirExprKind::Closure {
                params,
                body,
                captures,
                body_locals,
                ..
            } => {
                let frame = Frame {
                    slots: params.iter().chain(body_locals).map(Slot::of).collect(),
                    captures: captures.iter().map(|c| self.captured(c)).collect(),
                    operands: IndexMap::default(),
                };
                self.frames.push(frame);
                self.visit_expr(body);
                self.frames.pop();
                return;
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}
