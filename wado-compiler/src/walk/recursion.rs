//! Compiles a walk that calls itself, whose body has no end to write out.
//!
//! The walk becomes an ordinary function with one more parameter, `$turn`,
//! which runs the body of the loop that calls it and answers whether to go on.
//! So does the walk:
//!
//! ```text
//! fn walk(args) -> yield T { …; yield value; … }
//! fn walk(args, $turn: fn(T) -> bool) -> bool {
//!     …; let $go = $turn(value); if !$go { leave; return false; } …; return true;
//! }
//! ```
//!
//! Where a loop of the walk only yields what another such walk does, that walk
//! is given `$turn` itself, so an element passes through no more calls the
//! deeper it lies.
//!
//! The body of a loop over such a walk becomes a closure. No jump leaves a
//! closure, so one out of the loop ends the walk, and stands behind the call:
//!
//! ```text
//! let mut $exit = 0;
//! walk(args, |v| { …; $exit = 1; return false; …; return true; });
//! if $exit == 1 { return …; }
//! ```
//!
//! What a walk drops as it is left stands between the closure and that jump, so
//! each drop runs where [`TirStmtKind::LeaveWalk`] put it.

use std::cell::RefCell;

use super::{Declared, walk_called};
use crate::compiler_host::{Code, Diagnostic, DiagnosticSpan, Severity};
use crate::hashmap::{IndexMap, IndexSet};
use crate::intrinsic::Intrinsic;
use crate::logger::{Bail, ErrorSink};
use crate::name::{FunctionId, minted_name};
use crate::read_through::ThroughReferences;
use crate::synthesis::affine_drop::empty_place;
use crate::synthesis::common::{
    assign, binary, block, bool_lit, builtin_call, expr_stmt, i32_const, if_stmt, is_some,
    let_mut_stmt, let_stmt, let_taken_stmt, local_ref, mut_ref_expr, not_expr, option_none,
    option_some, param_local, return_stmt, some_payload, synth_param, synth_span,
};
use crate::tir::{
    CallArg, CaptureSource, ExitScope, FrameLocals, LetStorage, TirBinaryOp, TirBlock, TirCapture,
    TirExpr, TirExprKind, TirFunction, TirLocal, TirPattern, TirStmt, TirStmtKind, TypeId,
    hoist_block,
};
use crate::tir_place::{local_index, reborrowed};
use crate::tir_visitor::{
    DeferredLocals, TirMutVisitor, TirRefVisitor, mentioned_locals_in, remap_block_locals,
};
use crate::token::Span;
use crate::type_table::TypeTable;

/// Make `walk`, one of the `recursive` walks, a function that calls the body of
/// its loop.
pub(super) fn call_turns(
    walk: &mut TirFunction,
    recursive: &IndexSet<FunctionId>,
    table: &RefCell<TypeTable>,
) {
    let at = u32::try_from(walk.params.len()).unwrap();
    let turn_type =
        (table.borrow_mut()).make_function(vec![walk.return_type], TypeTable::BOOL, Vec::new());
    let past = |index: u32| if index < at { index } else { index + 1 };
    let mut body = walk.body.take().expect("a walk has a body");
    remap_block_locals(&mut body, past);
    walk.address_taken_locals = walk
        .address_taken_locals
        .iter()
        .copied()
        .map(past)
        .collect();

    let name = minted_name("turn", at);
    (walk.locals).insert(at as usize, param_local(&name, turn_type, false));
    walk.local_count += 1;
    walk.params.push(synth_param(&name, at, turn_type));
    let element = std::mem::replace(&mut walk.return_type, TypeTable::BOOL);
    walk.walks = false;

    let mut call_turn = CallTurn {
        turn: local_ref(at, &name, turn_type),
        element,
        recursive,
        frame: FrameLocals::Function {
            locals: &mut walk.locals,
            local_count: &mut walk.local_count,
        },
    };
    // Ending in another walk's elements, it ends in that one's answer.
    let last = (body.stmts.last())
        .and_then(|last| call_turn.passed_on(last))
        .filter(|(_, leave)| leave.stmts.is_empty());
    if last.is_some() {
        body.stmts.pop();
    }
    call_turn.visit_block(&mut body);
    (body.stmts).push(last.map_or_else(|| answer(true), |(call, _)| return_stmt(Some(call))));
    walk.body = Some(body);
}

/// `return goes_on;`, of a turn or of a walk that calls one.
fn answer(goes_on: bool) -> TirStmt {
    return_stmt(Some(bool_lit(goes_on, synth_span())))
}

/// Calls the turn where the walk yields.
struct CallTurn<'a, 'l> {
    turn: TirExpr,
    /// What the walk yields.
    element: TypeId,
    recursive: &'a IndexSet<FunctionId>,
    frame: FrameLocals<'l>,
}

impl CallTurn<'_, '_> {
    /// Where `stmt` only yields what a recursive walk does: the call that gives
    /// that walk this one's turn, and what to run where it answers to stop.
    fn passed_on(&mut self, stmt: &TirStmt) -> Option<(TirExpr, TirBlock)> {
        let TirStmtKind::WalkLoop { call, lent, body } = &stmt.kind else {
            return None;
        };
        let [turn] = &body.stmts[..] else {
            return None;
        };
        let TirStmtKind::Yield { value, leave } = &turn.kind else {
            return None;
        };
        let passed = reborrowed(value).unwrap_or(value);
        if local_index(passed) != Some(*lent)
            || passed.type_id != self.element
            || !self.recursive.contains(&walk_called(call))
        {
            return None;
        }
        let mut call = call.clone();
        self.visit_expr(&mut call);
        give_turn(&mut call, self.turn.clone());
        let mut leave = (**leave).clone();
        // The walk called has left itself by then.
        (leave.stmts).retain(
            |stmt| !matches!(stmt.kind, TirStmtKind::LeaveWalk { lent: left } if left == *lent),
        );
        Some((call, leave))
    }

    /// `call`, and where it answers to stop, `leave` and an answer to stop.
    fn stop_unless(&mut self, call: TirExpr, mut leave: TirBlock, out: &mut Vec<TirStmt>) {
        // Bound, so that a projection lent to the turn finishes before the walk
        // is left.
        let span = call.span;
        let name = minted_name("go", self.frame.next_index());
        let go = (self.frame).alloc(name.clone(), TypeTable::BOOL, false);
        out.push(let_stmt(&name, go, TypeTable::BOOL, call));
        leave.stmts.push(answer(false));
        let stops = not_expr(local_ref(go, &name, TypeTable::BOOL), span);
        out.push(if_stmt(stops, leave, None));
    }
}

/// Make `call`, of a recursive walk, run `turn` on each element.
fn give_turn(call: &mut TirExpr, turn: TirExpr) {
    let TirExprKind::Call { args, .. } = &mut call.kind else {
        unreachable!("a `for` walks a call")
    };
    args.push(CallArg::new(turn, false));
    call.type_id = TypeTable::BOOL;
}

impl TirMutVisitor for CallTurn<'_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        self.walk_expr_in_frame(expr);
    }

    fn visit_block(&mut self, block: &mut TirBlock) {
        for mut stmt in std::mem::take(&mut block.stmts) {
            if let Some((call, leave)) = self.passed_on(&stmt) {
                self.stop_unless(call, leave, &mut block.stmts);
                continue;
            }
            self.visit_stmt(&mut stmt);
            match stmt.kind {
                // What the walk drops stands ahead of its `return`.
                TirStmtKind::Return { value } => {
                    assert!(value.is_none(), "a walk returns no value");
                    block.stmts.push(answer(true));
                }
                TirStmtKind::Yield { value, leave } => {
                    let call = TirExpr::new(
                        TirExprKind::IndirectCall {
                            callee: Box::new(self.turn.clone()),
                            args: vec![value],
                        },
                        TypeTable::BOOL,
                        stmt.span,
                    );
                    self.stop_unless(call, *leave, &mut block.stmts);
                }
                _ => block.stmts.push(stmt),
            }
        }
    }
}

/// Make the body of each loop over a recursive walk in `function` a closure
/// the walk calls.
pub(super) fn close_loops(
    function: &mut TirFunction,
    table: &RefCell<TypeTable>,
    errors: &dyn ErrorSink,
) -> Result<(), Bail> {
    let Some(mut body) = function.body.take() else {
        return Ok(());
    };
    let mut deferred = DeferredLocals::default();
    deferred.visit_block(&body);
    let mut close = Close {
        frame: FrameLocals::Function {
            locals: &mut function.locals,
            local_count: &mut function.local_count,
        },
        deferred,
        address_taken: &mut function.address_taken_locals,
        table,
        yields: None,
    };
    close.visit_block(&mut body);
    let yields = close.yields;
    function.body = Some(body);
    match yields {
        None => Ok(()),
        Some(span) => Err(errors.fatal_in(
            &function.module_source,
            Diagnostic {
                severity: Severity::Error,
                code: Code::ProjectionInvalid,
                message: "a projection cannot `yield` from a loop over a walk that calls itself"
                    .to_string(),
                span: Some(DiagnosticSpan::from_span(&span, None)),
            },
        )),
    }
}

struct Close<'a, 'l> {
    frame: FrameLocals<'l>,
    /// The locals of the frame declared without a value.
    deferred: DeferredLocals,
    address_taken: &'l mut IndexSet<u32>,
    table: &'a RefCell<TypeTable>,
    /// Where a projection yields from a loop's body, which no closure can do.
    yields: Option<Span>,
}

impl TirMutVisitor for Close<'_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::Closure {
            params,
            body,
            body_locals,
            address_taken_locals,
            ..
        } = &mut expr.kind
        {
            let mut deferred = DeferredLocals::default();
            deferred.visit_expr(body);
            // No closure is a projection, so none yields.
            Close {
                frame: FrameLocals::Closure {
                    params,
                    body_locals,
                },
                deferred,
                address_taken: address_taken_locals,
                table: self.table,
                yields: None,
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
        let body = std::mem::replace(&mut **body, TirBlock::empty(stmt.span));
        let stmts = self.closed(call.take(), *lent, body);
        stmt.kind = TirStmtKind::Expr(TirExpr::new(
            TirExprKind::Block(TirBlock::new(stmts, stmt.span)),
            TypeTable::UNIT,
            stmt.span,
        ));
    }
}

impl Close<'_, '_> {
    fn alloc(&mut self, what: &str, type_id: TypeId, is_mut: bool) -> (u32, String) {
        let name = minted_name(what, self.frame.next_index());
        (self.frame.alloc(name.clone(), type_id, is_mut), name)
    }

    fn read(&self, local: u32) -> TirExpr {
        let (name, type_id) = self.frame.local(local).expect("the code names the slot");
        local_ref(local, name, type_id)
    }

    /// `call`, given `body` as the closure that runs on each element, and the
    /// jumps out of `body` behind it.
    fn closed(&mut self, mut call: TirExpr, lent: u32, mut body: TirBlock) -> Vec<TirStmt> {
        let mut declared = Declared::default();
        declared.visit_block(&body);
        declared.0.insert(lent);
        let (exit, exit_name) = self.alloc("exit", TypeTable::I32, true);
        let mut leave = LeaveTurn {
            close: self,
            lent,
            exit,
            declared: &declared.0,
            scope: ExitScope::default(),
            exits: Vec::new(),
            carriers: Vec::new(),
        };
        leave.visit_block(&mut body);
        let LeaveTurn {
            exits, carriers, ..
        } = leave;
        body.stmts.push(answer(true));

        let mut stmts = Vec::new();
        if !exits.is_empty() {
            stmts.push(let_mut_stmt(&exit_name, exit, TypeTable::I32, i32_const(0)));
        }
        for carrier in carriers {
            let (name, type_id) = self.frame.local(carrier).expect("the exit made it");
            let none = option_none(type_id, self.table.borrow().compiler_items());
            stmts.push(let_mut_stmt(name, carrier, type_id, none));
        }

        let mut assigned = AssignedLocals::default();
        assigned.visit_block(&body);
        let mut into_turn = Vec::new();
        let mut out_of_turn = Vec::new();
        for outer in assigned.0 {
            if self.may_be_empty(outer) && !declared.0.contains(&outer) {
                let keep = self.keep(outer);
                stmts.push(keep.declare);
                keep_through(&mut body, keep.restore_anew, &keep.store);
                into_turn.extend(keep.hand_over);
                out_of_turn.push(keep.restore);
            }
        }

        // The arguments ahead of the closure may read what it takes over.
        let (turn, lends) = self.closure(lent, body);
        into_turn.extend(lends);
        give_turn(&mut call, hoist_block(turn, into_turn));
        stmts.push(expr_stmt(call));
        stmts.extend(out_of_turn);

        for (number, left) in (1..).zip(exits) {
            let here = binary(
                TirBinaryOp::Eq,
                self.read(exit),
                i32_const(number),
                TypeTable::BOOL,
            );
            stmts.push(if_stmt(here, block(left), None));
        }
        stmts
    }

    /// Whether `local` may hold nothing where the loop starts or ends: it is
    /// declared without a value, or a move empties it.
    fn may_be_empty(&self, local: u32) -> bool {
        let type_id = self.read(local).type_id;
        self.deferred.0.contains_key(&local) || self.table.borrow().holds_affine_resource(type_id)
    }

    /// What carries `local`, which may hold nothing, into each turn and out of
    /// it. No reference leads to a local that holds nothing, so each turn has a
    /// local of its own and an `Option` holds the value between two of them.
    fn keep(&mut self, local: u32) -> Keep {
        let place = self.read(local);
        let type_id = place.type_id;
        let option = self.table.borrow_mut().make_option(type_id);
        let (kept, kept_name) = self.alloc("kept", option, true);
        let kept = local_ref(kept, &kept_name, option);
        let (name, _) = self.frame.local(local).expect("just read");
        let is_mut = self.frame.is_mut(local);

        let table = self.table.borrow();
        let items = table.compiler_items();
        // The place read holds its value no longer.
        let taken = |place: &TirExpr| {
            let place = place.clone();
            if table.holds_affine_resource(type_id) {
                place.mark(|marks| marks.moves = true);
            }
            place
        };
        let set = |to: &TirExpr, value: TirExpr| expr_stmt(assign(to.clone(), value));
        let empty = builtin_call(Intrinsic::IsMoved, vec![place.clone()], TypeTable::BOOL);
        let store = if_stmt(
            empty,
            block(vec![set(&kept, option_none(option, items))]),
            Some(block(vec![set(
                &kept,
                option_some(taken(&place), option, items),
            )])),
        );
        let restore = if_stmt(
            is_some(kept.clone(), items),
            block(vec![set(&place, some_payload(taken(&kept), &table))]),
            None,
        );
        let declare_anew = TirStmt::new(
            TirStmtKind::Let {
                name: name.to_string(),
                local_index: local,
                is_mut,
                type_id,
                value: None,
                storage: LetStorage::Planned,
            },
            synth_span(),
        );
        let mut hand_over = vec![store.clone()];
        if table.holds_affine_resource(type_id) {
            hand_over.push(empty_place(place));
        }
        let TirExprKind::Local { index, name } = &kept.kind else {
            unreachable!("just made")
        };
        Keep {
            declare: let_mut_stmt(name, *index, option, option_none(option, items)),
            hand_over,
            restore_anew: vec![declare_anew, restore.clone()],
            store,
            restore,
        }
    }

    /// `|lent| body` and what stands ahead of it, capturing what `body` names
    /// of this frame: a local that never changes as its value, and any other by
    /// `&mut`.
    fn closure(&mut self, lent: u32, mut body: TirBlock) -> (TirExpr, Vec<TirStmt>) {
        let mut declared = Declared::default();
        declared.visit_block(&body);
        declared.0.shift_remove(&lent);
        let inside: IndexMap<u32, u32> = std::iter::once(lent).chain(declared.0).zip(0..).collect();

        let mut preamble = Vec::new();
        let mut held: IndexMap<u32, TypeId> = IndexMap::default();
        let mut references: IndexMap<u32, u32> = IndexMap::default();
        for outer in mentioned_locals_in(&body.stmts) {
            if inside.contains_key(&outer) {
                continue;
            }
            let place = self.read(outer);
            let changes = self.frame.is_mut(outer)
                || self.table.borrow().holds_affine_resource(place.type_id);
            if !changes {
                continue;
            }
            let ref_type = self.table.borrow_mut().make_mut_ref(place.type_id);
            let (reference, name) = self.alloc("lent", ref_type, false);
            self.address_taken.insert(outer);
            let value = mut_ref_expr(place, ref_type, body.span);
            preamble.push(let_stmt(&name, reference, ref_type, value));
            held.insert(outer, ref_type);
            references.insert(outer, reference);
        }
        ThroughReferences(&held).visit_block(&mut body);

        let mut enclose = Enclose {
            inside: &inside,
            references: &references,
            captures: Vec::new(),
        };
        enclose.visit_block(&mut body);
        let captures = enclose.captures;

        let mut params: Vec<TirLocal> = (inside.keys())
            .map(|index| {
                let (name, type_id) = self.frame.local(*index).expect("the body declares it");
                param_local(name, type_id, self.frame.is_mut(*index))
            })
            .collect();
        let body_locals = params.split_off(1);
        let address_taken: IndexSet<u32> = (inside.iter())
            .filter(|(outer, _)| self.address_taken.contains(*outer))
            .map(|(_, index)| *index)
            .collect();
        let span = body.span;
        let turn_type = (self.table.borrow_mut()).make_function(
            vec![params[0].type_id],
            TypeTable::BOOL,
            Vec::new(),
        );
        let closure = TirExprKind::Closure {
            params,
            body: Box::new(TirExpr::new(
                TirExprKind::Block(body),
                TypeTable::BOOL,
                span,
            )),
            captures,
            functor_id: None,
            address_taken_locals: Box::new(address_taken),
            body_locals,
        };
        (TirExpr::new(closure, turn_type, span), preamble)
    }
}

/// What [`Close::keep`] makes of a local.
struct Keep {
    /// The `Option`, holding nothing.
    declare: TirStmt,
    /// Ahead of the walk: the `Option` takes the value over.
    hand_over: Vec<TirStmt>,
    /// Where a turn starts: its own local, holding what the `Option` holds.
    restore_anew: Vec<TirStmt>,
    /// Where a turn ends: the `Option` holds what the turn's local does.
    store: TirStmt,
    /// Past the walk: the local holds what the `Option` holds.
    restore: TirStmt,
}

/// Put `enter` where the turn `body` starts, and `store` wherever it ends.
fn keep_through(body: &mut TirBlock, enter: Vec<TirStmt>, store: &TirStmt) {
    struct AtReturns<'a>(&'a TirStmt);
    impl TirMutVisitor for AtReturns<'_> {
        fn visit_expr(&mut self, expr: &mut TirExpr) {
            self.walk_expr_in_frame(expr);
        }

        fn visit_block(&mut self, block: &mut TirBlock) {
            self.walk_block(block);
            for stmt in std::mem::take(&mut block.stmts) {
                if matches!(stmt.kind, TirStmtKind::Return { .. }) {
                    block.stmts.push(self.0.clone());
                }
                block.stmts.push(stmt);
            }
        }
    }
    AtReturns(store).visit_block(body);
    body.stmts.splice(0..0, enter);
}

/// Makes each way out of a turn an answer of the turn: a `continue` goes on,
/// and a jump out of the loop does not.
struct LeaveTurn<'c, 'a, 'l> {
    close: &'c mut Close<'a, 'l>,
    /// The local that names the loop.
    lent: u32,
    /// The local that says which exit the turn took.
    exit: u32,
    /// The locals the turn declares.
    declared: &'c IndexSet<u32>,
    scope: ExitScope,
    /// What each exit runs once the walk is left.
    exits: Vec<Vec<TirStmt>>,
    /// The `Option`s that carry a local of the turn out to its exit.
    carriers: Vec<u32>,
}

impl LeaveTurn<'_, '_, '_> {
    /// What the turn runs to leave the loop, where `left` runs once the walk is
    /// left and ends in the jump.
    fn leave(&mut self, left: Vec<TirStmt>) -> Vec<TirStmt> {
        // Past the loop is where the walk returns to.
        if let [jump] = left.as_slice()
            && matches!(jump.kind, TirStmtKind::Break { label: None, .. })
            && self.scope.exits(&jump.kind)
        {
            return vec![answer(false)];
        }
        let left = TirBlock::new(left, synth_span());
        let mut own = Declared::default();
        own.visit_block(&left);
        let read: Vec<u32> = mentioned_locals_in(&left.stmts)
            .into_iter()
            .filter(|local| self.declared.contains(local) && !own.0.contains(local))
            .collect();
        let mut turn = Vec::new();
        let mut exit = Vec::new();
        for local in read {
            let value = self.close.read(local);
            let type_id = value.type_id;
            let (name, _) = self.close.frame.local(local).expect("just read");
            let name = name.to_string();
            if type_id == TypeTable::UNIT {
                let unit = TirExpr::new(TirExprKind::Unit, type_id, synth_span());
                exit.push(let_stmt(&name, local, type_id, unit));
                continue;
            }
            if self.close.table.borrow().is_never(type_id) {
                // Nothing set it, so this way out is never reached.
                return vec![answer(false)];
            }
            let option = self.close.table.borrow_mut().make_option(type_id);
            let (carrier, _) = self.close.alloc("carried", option, true);
            self.carriers.push(carrier);
            let carried = self.close.read(carrier);
            let table = self.close.table.borrow();
            // The turn ends here, so nothing reads the local again.
            value.mark(|marks| marks.moves = true);
            let some = option_some(value, option, table.compiler_items());
            turn.push(expr_stmt(assign(carried.clone(), some)));
            exit.push(let_taken_stmt(
                &name,
                local,
                type_id,
                some_payload(carried, &table),
            ));
        }
        exit.extend(left.stmts);
        self.exits.push(exit);
        let number = i32::try_from(self.exits.len()).unwrap();
        turn.push(expr_stmt(assign(
            self.close.read(self.exit),
            i32_const(number),
        )));
        turn.push(answer(false));
        turn
    }
}

impl TirMutVisitor for LeaveTurn<'_, '_, '_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        if let TirExprKind::LabeledBlock { label, block, .. } = &mut expr.kind {
            self.scope.enter_label(label);
            self.visit_block(block);
            self.scope.leave_label();
            return;
        }
        self.walk_expr_in_frame(expr);
    }

    fn visit_block(&mut self, block: &mut TirBlock) {
        let leaves = |stmt: &TirStmt| matches!(stmt.kind, TirStmtKind::LeaveWalk { lent } if lent == self.lent);
        let left = block.stmts.iter().position(leaves).map(|at| {
            let left = block.stmts.split_off(at + 1);
            block.stmts.pop();
            left
        });
        self.walk_block(block);
        if let Some(left) = left {
            block.stmts.extend(self.leave(left));
        }
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        match &mut stmt.kind {
            TirStmtKind::Loop { body } => {
                self.scope.enter_loop();
                self.visit_block(body);
                self.scope.leave_loop();
            }
            TirStmtKind::LabeledBlock { label, block } => {
                self.scope.enter_label(label);
                self.visit_block(block);
                self.scope.leave_label();
            }
            TirStmtKind::Continue if self.scope.exits(&TirStmtKind::Continue) => {
                *stmt = answer(true);
            }
            TirStmtKind::Yield { .. } => {
                self.close.yields.get_or_insert(stmt.span);
            }
            kind => {
                assert!(
                    !self.scope.exits(kind),
                    "a jump out of a loop over a walk leaves the walk first"
                );
                self.walk_stmt(stmt);
            }
        }
    }
}

/// Collects the locals a body assigns as a whole.
#[derive(Default)]
struct AssignedLocals(IndexSet<u32>);

impl TirRefVisitor for AssignedLocals {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Assign { target, .. } = &expr.kind {
            self.0.extend(local_index(target));
        }
        self.walk_expr_in_frame(expr);
    }
}

/// Makes the body of a loop that of a closure: what it declares is the
/// closure's, and what else it names, the closure captures.
struct Enclose<'a> {
    /// The locals the turn declares, each with its index in the closure.
    inside: &'a IndexMap<u32, u32>,
    /// The locals around the loop that change, each with the local that holds
    /// the reference to it.
    references: &'a IndexMap<u32, u32>,
    captures: Vec<TirCapture>,
}

impl Enclose<'_> {
    /// The environment slot that holds what `source` names.
    fn slot(&mut self, source: CaptureSource, name: &str, type_id: TypeId) -> u32 {
        let held = (self.captures.iter()).position(|capture| capture.source == source);
        let slot = held.unwrap_or_else(|| {
            self.captures.push(TirCapture {
                name: name.to_string(),
                source,
                type_id,
            });
            self.captures.len() - 1
        });
        u32::try_from(slot).unwrap()
    }

    fn outer(&self, local: u32) -> CaptureSource {
        CaptureSource::Local(self.references.get(&local).copied().unwrap_or(local))
    }
}

impl TirMutVisitor for Enclose<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        let type_id = expr.type_id;
        match &mut expr.kind {
            TirExprKind::Local { index, name } => {
                if let Some(inside) = self.inside.get(index) {
                    *index = *inside;
                    return;
                }
                let index = self.slot(self.outer(*index), name, type_id);
                let name = std::mem::take(name);
                expr.kind = TirExprKind::Capture { index, name };
            }
            TirExprKind::Capture { index, name } => {
                *index = self.slot(CaptureSource::Capture(*index), name, type_id);
            }
            TirExprKind::Closure { captures, .. } => {
                for capture in captures {
                    let outer = match capture.source {
                        CaptureSource::Local(local) => match self.inside.get(&local) {
                            Some(inside) => {
                                capture.source = CaptureSource::Local(*inside);
                                continue;
                            }
                            None => self.outer(local),
                        },
                        slot @ CaptureSource::Capture(_) => slot,
                    };
                    let slot = self.slot(outer, &capture.name, capture.type_id);
                    capture.source = CaptureSource::Capture(slot);
                }
            }
            _ => self.walk_expr(expr),
        }
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        if let TirStmtKind::Let { local_index, .. } = &mut stmt.kind {
            *local_index = self.inside[&*local_index];
        }
        self.walk_stmt(stmt);
    }

    fn visit_pattern(&mut self, pattern: &mut TirPattern) {
        if let Some(local) = pattern.declared_local_index_mut() {
            *local = self.inside[&*local];
        }
        self.walk_pattern(pattern);
    }
}
