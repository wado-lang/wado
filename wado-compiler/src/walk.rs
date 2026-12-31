//! Puts the body of a walk where a loop calls it.
//!
//! A `for` over a walk reaches here as a [`TirStmtKind::WalkLoop`]. The loop
//! becomes the walk's own body, with `{ let v = place; body }` where it yields
//! `place`:
//!
//! ```text
//! $walk: { let params = args; …; $turn: { let v = place; body }; … }
//! ```
//!
//! A `break` of the loop breaks `$walk`, a `continue` breaks `$turn`, and a
//! `return` of the walk breaks `$walk`. Ahead of a jump out of the loop, a
//! [`TirStmtKind::LeaveWalk`] becomes the drops the `yield` lists. A walk looping
//! over another is expanded first, so a chain of them ends up as one loop.

use std::cell::RefCell;
use std::rc::Rc;

use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::logger::{Bail, ErrorSink};
use crate::module_source::ModuleSource;
use crate::name::{FunctionId, minted_name};
use crate::tir::{
    FrameLocals, LetStorage, TirBlock, TirExpr, TirExprKind, TirFunction, TirPattern, TirStmt,
    TirStmtKind,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor, remap_block_locals};
use crate::token::Span;

/// The walks whose own loops are expanded, by id.
type Walks = IndexMap<FunctionId, TirFunction>;

pub fn expand_walks(flat: &mut FlatPackage, errors: &dyn ErrorSink) -> Result<(), Bail> {
    let declared: IndexMap<FunctionId, Rc<RefCell<TirFunction>>> = flat
        .functions
        .iter()
        .filter(|function| function.borrow().walks)
        .map(|function| {
            let walk = function.borrow();
            let id = FunctionId::from_module_source(&walk.module_source, &walk.name);
            (id, Rc::clone(function))
        })
        .collect();
    if declared.is_empty() {
        return Ok(());
    }
    let mut serial = 0;
    let mut walks = Walks::default();
    for id in declared.keys() {
        settle(
            id,
            &declared,
            &mut IndexSet::default(),
            &mut walks,
            &mut serial,
            errors,
        )?;
    }
    flat.functions.retain(|function| !function.borrow().walks);
    for function in &flat.functions {
        let mut function = function.borrow_mut();
        expand(&mut function, &walks, &mut serial);
        let mut calls = Calls::to(&declared);
        if let Some(body) = &function.body {
            calls.visit_block(body);
        }
        if let Some((_, span)) = calls.found.first() {
            return Err(refuse(
                "a walk is called where a `for` walks it, and nowhere else",
                &function.module_source,
                *span,
                errors,
            ));
        }
    }
    Ok(())
}

/// Put `id` in `walks`, after the walks it loops over.
fn settle(
    id: &FunctionId,
    declared: &IndexMap<FunctionId, Rc<RefCell<TirFunction>>>,
    open: &mut IndexSet<FunctionId>,
    walks: &mut Walks,
    serial: &mut u32,
    errors: &dyn ErrorSink,
) -> Result<(), Bail> {
    if walks.contains_key(id) {
        return Ok(());
    }
    let mut walk = declared[id].borrow().clone();
    open.insert(id.clone());
    let mut calls = Calls::to(declared);
    calls.visit_block(walk.body.as_ref().expect("a walk has a body"));
    for (callee, span) in calls.found {
        if open.contains(&callee) {
            return Err(refuse(
                "a walk that calls itself is not supported yet",
                &walk.module_source,
                span,
                errors,
            ));
        }
        settle(&callee, declared, open, walks, serial, errors)?;
    }
    expand(&mut walk, walks, serial);
    open.shift_remove(id);
    walks.insert(id.clone(), walk);
    Ok(())
}

fn refuse(message: &str, module: &ModuleSource, span: Span, errors: &dyn ErrorSink) -> Bail {
    errors.fatal_in(
        module,
        Diagnostic {
            severity: Severity::Error,
            code: Code::ProjectionInvalid,
            message: message.to_string(),
            span: Some(DiagnosticSpan::from_span(&span, None)),
        },
    )
}

/// The calls of a walk a body holds.
struct Calls<'a> {
    declared: &'a IndexMap<FunctionId, Rc<RefCell<TirFunction>>>,
    found: Vec<(FunctionId, Span)>,
}

impl<'a> Calls<'a> {
    fn to(declared: &'a IndexMap<FunctionId, Rc<RefCell<TirFunction>>>) -> Self {
        Self {
            declared,
            found: Vec::new(),
        }
    }
}

impl TirRefVisitor for Calls<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Call { func, .. } = &expr.kind
            && self.declared.contains_key(&func.function_id())
        {
            self.found.push((func.function_id(), expr.span));
        }
        self.walk_expr(expr);
    }
}

fn expand(function: &mut TirFunction, walks: &Walks, serial: &mut u32) {
    let Some(mut body) = function.body.take() else {
        return;
    };
    Expand {
        walks,
        frame: FrameLocals::Function {
            locals: &mut function.locals,
            local_count: &mut function.local_count,
        },
        address_taken: Some(&mut function.address_taken_locals),
        serial,
    }
    .visit_block(&mut body);
    function.body = Some(body);
}

/// Replaces each loop over a walk with the walk.
struct Expand<'a, 'l> {
    walks: &'a Walks,
    frame: FrameLocals<'l>,
    /// `None` in a closure, whose are found once its body is final.
    address_taken: Option<&'l mut IndexSet<u32>>,
    serial: &'a mut u32,
}

impl TirMutVisitor for Expand<'_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Closure {
            params,
            body,
            body_locals,
            ..
        } = &mut expr.kind
        {
            Expand {
                walks: self.walks,
                frame: FrameLocals::Closure {
                    params,
                    body_locals,
                },
                address_taken: None,
                serial: self.serial,
            }
            .visit_expr(body);
            return;
        }
        self.walk_expr(expr);
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        self.walk_stmt(stmt);
        let TirStmtKind::WalkLoop { call, lent, body } = &mut stmt.kind else {
            return;
        };
        let turn = std::mem::replace(&mut **body, TirBlock::empty(stmt.span));
        stmt.kind = self.expansion(call.take(), *lent, turn);
    }
}

impl Expand<'_, '_> {
    fn fresh(&mut self, what: &str) -> String {
        *self.serial += 1;
        minted_name(what, *self.serial)
    }

    /// A slot like `index` of this frame, for a copy of the code naming it.
    fn duplicate(&mut self, index: u32) -> u32 {
        let (name, type_id) = self.frame.local(index).expect("the code names the slot");
        let name = name.to_string();
        let is_mut = self.frame.is_mut(index);
        let copy = self.frame.alloc(name, type_id, is_mut);
        if let Some(taken) = &mut self.address_taken
            && taken.contains(&index)
        {
            taken.insert(copy);
        }
        copy
    }

    /// Give every local `copy` declares a slot of its own, apart from the block
    /// it was copied from.
    fn redeclare(&mut self, copy: &mut TirBlock) {
        let mut declared = Declared::default();
        declared.visit_block(copy);
        let slots: IndexMap<u32, u32> = (declared.0.into_iter())
            .map(|index| (index, self.duplicate(index)))
            .collect();
        remap_block_locals(copy, |index| *slots.get(&index).unwrap_or(&index));
    }

    /// The walk `call` calls, run with its arguments, and `turn` with the local
    /// `lent` bound where it yields.
    fn expansion(&mut self, call: TirExpr, lent: u32, turn: TirBlock) -> TirStmtKind {
        let TirExprKind::Call { func, args, .. } = call.kind else {
            unreachable!("a `for` walks a call")
        };
        let walks = self.walks;
        let walk = &walks[&func.function_id()];
        let offset = self.frame.next_index();
        for local in &walk.locals {
            self.frame
                .alloc(local.name.clone(), local.type_id, local.is_mut);
        }
        if let Some(taken) = &mut self.address_taken {
            taken.extend(walk.address_taken_locals.iter().map(|index| index + offset));
        }
        let mut stmts: Vec<TirStmt> = (walk.params.iter().zip(args.into_vec()))
            .map(|(param, arg)| {
                TirStmt::new(
                    TirStmtKind::Let {
                        name: param.name.clone(),
                        local_index: param.local_index + offset,
                        is_mut: param.is_mut,
                        type_id: param.type_id,
                        value: Some(arg.expr),
                        storage: LetStorage::Planned,
                    },
                    call.span,
                )
            })
            .collect();
        let mut body = walk.body.clone().expect("a walk has a body");
        remap_block_locals(&mut body, |index| index + offset);
        let label = self.fresh("walk");
        Splice {
            expand: self,
            lent,
            turn,
            copies: 0,
            label: label.clone(),
            labels: Vec::new(),
        }
        .visit_block(&mut body);
        stmts.extend(body.stmts);
        TirStmtKind::LabeledBlock {
            label,
            block: TirBlock::new(stmts, call.span),
        }
    }
}

/// Runs the loop's `turn` where the walk's body yields.
struct Splice<'e, 'a, 'l> {
    expand: &'e mut Expand<'a, 'l>,
    /// The local `turn` reads the place lent from.
    lent: u32,
    turn: TirBlock,
    /// How many times `turn` is written out already.
    copies: u32,
    /// The block the whole walk is.
    label: String,
    /// The walk's labels around here and what stands for each, so that none
    /// takes a jump `turn` makes to a label of the same name.
    labels: Vec<(String, String)>,
}

impl Splice<'_, '_, '_> {
    fn relabeled(&mut self, label: &mut String, walk: impl FnOnce(&mut Self)) {
        let fresh = self.expand.fresh("walk_label");
        self.labels.push((label.clone(), fresh.clone()));
        *label = fresh;
        walk(self);
        self.labels.pop();
    }

    /// The loop's body, run on `place`, with `leave` ahead of each jump out of
    /// the loop.
    fn turn(&mut self, place: TirExpr, leave: TirBlock) -> TirStmtKind {
        let (name, type_id) = (self.expand.frame.local(self.lent)).expect("the loop binds it");
        let span = place.span;
        let mut turn = self.turn.clone();
        turn.stmts.insert(
            0,
            TirStmt::new(
                TirStmtKind::Let {
                    name: name.to_string(),
                    local_index: self.lent,
                    is_mut: self.expand.frame.is_mut(self.lent),
                    type_id,
                    value: Some(place),
                    storage: LetStorage::Planned,
                },
                span,
            ),
        );
        let label = self.expand.fresh("turn");
        Retarget {
            loops: 0,
            broken: &self.label,
            continued: &label,
        }
        .visit_block(&mut turn);
        Leave {
            expand: self.expand,
            lent: self.lent,
            leave,
            copies: 0,
        }
        .visit_block(&mut turn);
        if self.copies > 0 {
            self.expand.redeclare(&mut turn);
        }
        self.copies += 1;
        TirStmtKind::LabeledBlock { label, block: turn }
    }
}

/// Puts what a walk drops where a turn leaves it.
struct Leave<'e, 'a, 'l> {
    expand: &'e mut Expand<'a, 'l>,
    /// The local that names the loop left.
    lent: u32,
    leave: TirBlock,
    /// How many times `leave` is written out already.
    copies: u32,
}

impl TirMutVisitor for Leave<'_, '_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
        }
    }

    fn visit_block(&mut self, block: &mut TirBlock) {
        self.walk_block(block);
        for stmt in std::mem::take(&mut block.stmts) {
            if !matches!(stmt.kind, TirStmtKind::LeaveWalk { lent } if lent == self.lent) {
                block.stmts.push(stmt);
                continue;
            }
            let mut leave = self.leave.clone();
            if self.copies > 0 {
                self.expand.redeclare(&mut leave);
            }
            self.copies += 1;
            block.stmts.extend(leave.stmts);
        }
    }
}

impl TirMutVisitor for Splice<'_, '_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Closure { .. } => {}
            TirExprKind::LabeledBlock { label, block, .. } => {
                self.relabeled(label, |this| this.visit_block(block));
            }
            _ => self.walk_expr(expr),
        }
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        if let TirStmtKind::LabeledBlock { label, block } = &mut stmt.kind {
            self.relabeled(label, |this| this.visit_block(block));
            return;
        }
        self.walk_stmt(stmt);
        match &mut stmt.kind {
            TirStmtKind::Return { .. } => {
                stmt.kind = TirStmtKind::Break {
                    label: Some(self.label.clone()),
                    value: None,
                };
            }
            TirStmtKind::Yield { value, leave } => {
                let leave = std::mem::replace(&mut **leave, TirBlock::empty(stmt.span));
                stmt.kind = self.turn(value.take(), leave);
            }
            TirStmtKind::Break {
                label: Some(label), ..
            } => {
                let (_, fresh) = (self.labels.iter().rev())
                    .find(|(written, _)| written == label)
                    .expect("a `break` stands inside the block it names");
                *label = fresh.clone();
            }
            _ => {}
        }
    }
}

/// The locals a block declares.
#[derive(Default)]
struct Declared(IndexSet<u32>);

impl TirRefVisitor for Declared {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
        }
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Let { local_index, .. } = stmt.kind {
            self.0.insert(local_index);
        }
        self.walk_stmt(stmt);
    }

    fn visit_pattern(&mut self, pattern: &TirPattern) {
        (self.0).extend(pattern.declared_local().map(|(index, _)| index));
        self.walk_pattern(pattern);
    }
}

/// Points the jumps out of a loop's turn at the blocks that stand for them.
struct Retarget<'a> {
    loops: u32,
    broken: &'a str,
    continued: &'a str,
}

impl TirMutVisitor for Retarget<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
        }
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        let target = match &stmt.kind {
            TirStmtKind::Loop { .. } => {
                self.loops += 1;
                self.walk_stmt(stmt);
                self.loops -= 1;
                return;
            }
            TirStmtKind::Break { label: None, .. } if self.loops == 0 => self.broken,
            TirStmtKind::Continue if self.loops == 0 => self.continued,
            _ => {
                self.walk_stmt(stmt);
                return;
            }
        };
        stmt.kind = TirStmtKind::Break {
            label: Some(target.to_string()),
            value: None,
        };
    }
}
