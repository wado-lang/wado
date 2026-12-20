//! The write check over the TIR reify emits: an assignment writes a place, and
//! nothing on the way to the place's storage forbids the write. A target that
//! is no place, a write that lands in a temporary, and one behind a `&` or an
//! immutable binding are refused. A bare name assigned is the binder's to
//! judge, with the rest of what a binding's initialization admits.

use crate::affine_move_check::judged_bodies;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::compiler_item::CompilerItems;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::name::RefKind;
use crate::semantics::Semantics;
use crate::tir::{
    CallArg, CaptureSource, TirCapture, TirExpr, TirExprKind, TirFunction, TirLocal, TirModule,
    TirStmt, TirStmtKind, TirUnaryOp,
};
use crate::tir_place::{Step, borrowed, is_index_accessor, step};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;

/// A write the check refuses, and where its target is.
#[derive(Debug, Clone)]
pub struct WriteError {
    refusal: Refusal,
    span: Span,
    module: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Refusal {
    /// The target names no storage at all.
    NotAPlace,
    /// The target is a part of a value no variable holds.
    Temporary,
    /// A `&` stands between the target and its storage.
    ThroughSharedReference,
    /// The target is a part of a binding not declared `mut`.
    ImmutableBinding(String),
    /// The target is a global not declared `mut`.
    ImmutableGlobal(String),
}

impl From<WriteError> for Diagnostic {
    fn from(e: WriteError) -> Self {
        let message = match e.refusal {
            Refusal::NotAPlace => "cannot assign to an expression that is not a place".to_string(),
            Refusal::Temporary => {
                "cannot assign into a temporary; the write would be discarded".to_string()
            }
            Refusal::ThroughSharedReference => {
                "cannot assign through immutable reference".to_string()
            }
            Refusal::ImmutableBinding(name) => format!("cannot assign into immutable '{name}'"),
            Refusal::ImmutableGlobal(name) => {
                format!("cannot assign to immutable global variable '{name}'")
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
    let module_order: IndexMap<String, usize> = sem
        .modules
        .keys()
        .enumerate()
        .map(|(order, source)| (source.source_path(), order))
        .collect();
    let mut out = Vec::new();
    judged_bodies(sem, |module, function, twin, _| {
        check_function(sem, module, function, &mut out);
        if let Some(twin) = twin {
            check_function(sem, module, twin, &mut out);
        }
    });
    out.sort_by_key(|error| (module_order[&error.module], error.span.start));
    out.dedup_by(|a, b| a.span == b.span && a.refusal == b.refusal);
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
        type_table: &sem.types,
        items: sem.types.compiler_items(),
        module: &module.module_source,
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
}

impl Slot {
    fn of(local: &TirLocal) -> Slot {
        Slot {
            name: local.name.clone(),
            is_mut: local.is_mut,
        }
    }
}

/// A frame's slots, and the binding of an enclosing frame each capture reads.
struct Frame {
    slots: Vec<Slot>,
    captures: Vec<Slot>,
    /// The bindings reify made to read an operand once, by slot, each with
    /// what a write into it meets: the refusal of a write into the operand
    /// itself, then into a part of it. Such a binding holds no place of its
    /// own, so a write into it is a write into the operand.
    operands: IndexMap<u32, [Option<Refusal>; 2]>,
}

struct Checker<'s, 'o> {
    sem: &'s Semantics,
    type_table: &'s TypeTable,
    items: &'s CompilerItems,
    module: &'s ModuleSource,
    frames: Vec<Frame>,
    out: &'o mut Vec<WriteError>,
}

impl Checker<'_, '_> {
    fn frame(&self) -> &Frame {
        self.frames.last().expect("a body is walked in its frame")
    }

    fn refuse(&mut self, refusal: Refusal, span: Span) {
        self.out.push(WriteError {
            refusal,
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

    /// Judge a write into `target`.
    fn judge(&mut self, target: &TirExpr) {
        if let Some(refusal) = self.refusal(target) {
            self.refuse(refusal, target.span);
        }
    }

    /// Why a write into `target` is refused, if it is. The walk follows the
    /// place toward its storage. A dereference ends the binding's say in it,
    /// since the storage is the referent's, but a `&` anywhere on the way
    /// still refuses. The element an index accessor hands out is a part of
    /// its container.
    fn refusal(&self, target: &TirExpr) -> Option<Refusal> {
        self.refusal_of(target, false)
    }

    /// [`Self::refusal`] of a write into a part of `at` where `projected`.
    fn refusal_of(&self, mut at: &TirExpr, mut projected: bool) -> Option<Refusal> {
        let mut dereferenced = false;
        loop {
            if let TirExprKind::Call { func, args, .. } = &at.kind
                && is_index_accessor(func, self.items)
            {
                projected = true;
                at = container(args);
                continue;
            }
            let Some((step_taken, base)) = step(at) else {
                break;
            };
            match step_taken {
                Step::Field | Step::Payload | Step::Index => projected = true,
                Step::Deref => {
                    let TirExprKind::Unary {
                        op: TirUnaryOp::Deref,
                        expr: reference,
                    } = &at.kind
                    else {
                        unreachable!("a dereference step is a `Deref`")
                    };
                    let accessor = matches!(
                        &reference.kind,
                        TirExprKind::Call { func, .. } if is_index_accessor(func, self.items)
                    );
                    if self.type_table.represented_ref_kind(reference.type_id)
                        == Some(RefKind::ImmutableReference)
                    {
                        return Some(Refusal::ThroughSharedReference);
                    }
                    if !accessor {
                        dereferenced = true;
                    }
                }
                // A borrow on the way lends the place it is taken of, which
                // its own check judges.
                Step::Ref | Step::MutRef => return None,
            }
            at = base;
        }
        if dereferenced {
            return None;
        }
        match &at.kind {
            TirExprKind::Local { index, .. } => {
                if let Some(outcomes) = self.frame().operands.get(index) {
                    return outcomes[usize::from(projected)].clone();
                }
                let slot = &self.frame().slots[*index as usize];
                (projected && !slot.is_mut).then(|| Refusal::ImmutableBinding(slot.name.clone()))
            }
            TirExprKind::Capture { index, .. } => {
                let slot = &self.frame().captures[*index as usize];
                (projected && !slot.is_mut).then(|| Refusal::ImmutableBinding(slot.name.clone()))
            }
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => (!self.global_is_mut(module_source, name))
                .then(|| Refusal::ImmutableGlobal(name.clone())),
            _ if projected => Some(Refusal::Temporary),
            _ => Some(Refusal::NotAPlace),
        }
    }

    fn global_is_mut(&self, module_source: &ModuleSource, name: &str) -> bool {
        self.sem.tir_modules[module_source]
            .globals
            .iter()
            .find(|global| global.name == name)
            .expect("a global read names a global of its module")
            .wado_mutable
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
            value: Some(value),
            ..
        } = &stmt.kind
            && value.marks().operand
        {
            let outcomes = [self.refusal_of(value, false), self.refusal_of(value, true)];
            self.frames
                .last_mut()
                .expect("a body is walked in its frame")
                .operands
                .insert(*local_index, outcomes);
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target, .. } => self.judge(target),
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                ..
            } if !self.global_is_mut(module_source, name) => {
                self.refuse(Refusal::ImmutableGlobal(name.clone()), expr.span);
            }
            // The store spans the whole assignment, a destructuring one's
            // included; the target starts where its container does.
            TirExprKind::Call { args, .. } if expr.marks().element_store => {
                let container = container(args);
                if let Some(refusal) = self.refusal_of(container, true) {
                    self.refuse(refusal, container.span);
                }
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
