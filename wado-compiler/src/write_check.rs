//! The write check over the TIR reify emits: an assignment writes a place, and
//! nothing on the way to the place's storage forbids the write. A target that
//! is no place, a write that lands in a temporary, and one behind a `&` or an
//! immutable binding are refused. A bare name assigned is the binder's to
//! judge, with the rest of what a binding's initialization admits.

use crate::affine_move_check::{judged_bodies, sort_in_source_order};
use crate::ast::Item;
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::compiler_item::CompilerItems;
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::name::RefKind;
use crate::semantics::Semantics;
use crate::tir::{
    CallArg, CaptureSource, TirCapture, TirExpr, TirExprKind, TirFunction, TirLocal, TirModule,
    TirStmt, TirStmtKind,
};
use crate::tir_place::{Step, borrowed, is_index_accessor, step};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;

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
    let mut out = Vec::new();
    judged_bodies(sem, |module, function, twin, _| {
        check_function(sem, module, function, &mut out);
        if let Some(twin) = twin {
            check_function(sem, module, twin, &mut out);
        }
    });
    sort_in_source_order(sem, &mut out, |error| (&error.module, error.span));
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
    /// what a write into it meets, by [`Reach`]. Such a binding holds no place
    /// of its own, so a write into it is a write into the operand.
    operands: IndexMap<u32, [Option<Refusal>; 3]>,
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

    /// Refuse a write `refusal` names, at `span`.
    fn judge(&mut self, refusal: Option<Refusal>, span: Span) {
        if let Some(refusal) = refusal {
            self.refuse(refusal, span);
        }
    }

    /// How far a write into `reach` of a place reaches once it goes through
    /// `base`, where `base` may be a reference: through a `&` it is refused,
    /// and through a `&mut` it reaches the referent. A reference an index
    /// accessor hands out is to a part of its container, which the walk goes
    /// on to. A write landing past a `&mut` the element holds only reads the
    /// element, so the accessor reify chose for the read refuses nothing.
    /// Reached through, an accessor is never the place the write replaces
    /// whole.
    fn through(&self, base: &TirExpr, reach: Reach) -> Result<Reach, Refusal> {
        let accessor = is_accessor_call(base, self.sem.types.compiler_items());
        match self.sem.types.represented_ref_kind(base.type_id) {
            Some(RefKind::ImmutableReference) if accessor && matches!(reach, Reach::Referent) => {
                Ok(reach)
            }
            Some(RefKind::ImmutableReference) => Err(Refusal::ThroughSharedReference),
            Some(RefKind::Mut) if accessor => Ok(reach.into_part()),
            Some(RefKind::Mut) => Ok(Reach::Referent),
            None => Ok(reach),
        }
    }

    /// Why a write into a part of `base` is refused, if it is.
    fn refusal_in(&self, base: &TirExpr) -> Option<Refusal> {
        match self.through(base, Reach::Part) {
            Ok(reach) => self.refusal(base, reach),
            Err(refusal) => Some(refusal),
        }
    }

    /// Why a write into `reach` of `at` is refused, if it is. The walk follows
    /// the place toward its storage, base by base, through every reference
    /// ([`Self::through`]): a `&` anywhere on the way refuses the write, even
    /// past a `&mut`. The element an index accessor hands out is a part of its
    /// container.
    fn refusal(&self, mut at: &TirExpr, mut reach: Reach) -> Option<Refusal> {
        let items = self.sem.types.compiler_items();
        loop {
            let base = if let TirExprKind::Call { func, args, .. } = &at.kind
                && is_index_accessor(func, items)
            {
                // What an accessor returns is a temporary: the reference
                // replaced whole, or the element handed out by value.
                if matches!(reach, Reach::Whole)
                    || self.sem.types.represented_ref_kind(at.type_id).is_none()
                {
                    break;
                }
                reach = reach.into_part();
                container(args)
            } else if let Some((step_taken, base)) = step(at) {
                match step_taken {
                    Step::Field | Step::Payload | Step::Index => reach = reach.into_part(),
                    // A shared cell is written through a `&` and without
                    // `mut`, so nothing on the way to it refuses the write;
                    // a reference is judged below.
                    Step::Deref if self.sem.types.represented_ref_kind(base.type_id).is_none() => {
                        return None;
                    }
                    Step::Deref => {}
                    // A borrow on the way lends the place it is taken of,
                    // which its own check judges.
                    Step::Ref | Step::MutRef => return None,
                }
                base
            } else {
                break;
            };
            reach = match self.through(base, reach) {
                Ok(reach) => reach,
                Err(refusal) => return Some(refusal),
            };
            at = base;
        }
        let frame = self.frame();
        if let TirExprKind::Local { index, .. } = &at.kind
            && let Some(outcomes) = frame.operands.get(index)
        {
            return outcomes[reach as usize].clone();
        }
        let part = match reach {
            // A whole binding assigned is the binder's to judge.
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
        (part && !slot.is_mut).then(|| Refusal::ImmutableBinding(slot.name.clone()))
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

/// Whether `expr` is a call handing out an element of its container.
fn is_accessor_call(expr: &TirExpr, items: &CompilerItems) -> bool {
    matches!(&expr.kind, TirExprKind::Call { func, .. } if is_index_accessor(func, items))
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
            let outcomes = [
                self.refusal(value, Reach::Whole),
                self.refusal(value, Reach::Part),
                self.refusal(value, Reach::Referent),
            ];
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
            TirExprKind::Assign { target, .. } => {
                self.judge(self.refusal(target, Reach::Whole), target.span);
            }
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                ..
            } if !self.global_is_mut(module_source, name) => {
                self.refuse(Refusal::ImmutableGlobal(name.clone()), expr.span);
            }
            // The store spans the whole assignment; the target starts where
            // its container does.
            TirExprKind::Call { args, .. } if expr.marks().element_store => {
                let container = container(args);
                self.judge(self.refusal_in(container), container.span);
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
