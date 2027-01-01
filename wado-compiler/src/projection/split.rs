//! Splits a projection at its `yield`s into a function that lends the place and
//! one that finishes the work left.

use std::cell::RefCell;

use super::{Framed, LENT_FIELD, bind_local, projection_frame_name};
use crate::ast::Visibility;
use crate::compiler_item::CompilerItem;
use crate::hashmap::IndexSet;
use crate::intrinsic::Intrinsic;
use crate::name::minted_name;
use crate::synthesis::common::{
    binary, block, break_stmt, builtin_call, expr_stmt, i32_const, if_stmt, local_ref, loop_stmt,
    make_synthetic_free_function, mut_ref_expr, option_none, option_some, param_local, ref_expr,
    struct_literal, synth_param, synth_span, unreachable_call,
};
use crate::tir::{
    CaptureSource, FrameLocals, LetStorage, LocalFrame, TirBinaryOp, TirBlock, TirCapture, TirExpr,
    TirExprKind, TirField, TirFunction, TirLocal, TirPattern, TirStmt, TirStmtKind, TirStruct,
    TirUnaryOp, TypeId, assign, field_access,
};
use crate::tir_place::{
    PartBinder, hoist_place, mut_ref_detaches, past_reinterprets, past_reinterprets_mut,
    root_local, slots_mut, take_reborrowed,
};
use crate::tir_visitor::{TirMutVisitor, TirRefVisitor, remap_locals};
use crate::type_table::TypeTable;

/// The name of a frame's field telling which `yield` the projection stopped at.
const AT_FIELD: &str = "at";

/// Turn each `yield` of `function` into a `return`.
pub(super) fn return_at_yields(function: &mut TirFunction) {
    let body = function.body.as_mut().expect("a projection has a body");
    YieldWalk::default().end_block(body, &|rest| rest);
}

/// Whether `function` has anything to do past a `yield`.
pub(super) fn leaves_work(function: &TirFunction, table: &TypeTable) -> bool {
    let mut body = function.body.clone().expect("a projection has a body");
    let mut walk = YieldWalk::default();
    walk.end_block(&mut body, &|rest| rest);
    walk.stops
        .iter()
        .any(|stop| !does_nothing(&stop.rest) || stores_back(&stop.lent, table))
}

/// The local of a projection its finish reads, as the frame carries it.
struct Carried {
    local: u32,
    /// What the field holds: the local's value, or a reference to it. It is a
    /// reference where the local's address is taken, since the caller may write
    /// it through the place lent.
    held: TypeId,
    by: CarriedBy,
    /// Whether some `yield` is reached with the local unset.
    optional: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CarriedBy {
    Value,
    /// A `&`: neither the caller nor the finish writes the local.
    Ref,
    MutRef,
}

/// Make `function` return its frame, and answer the frame's declaration and
/// the function finishing the rest.
pub(super) fn split(
    function: &mut TirFunction,
    framed: &Framed,
    table: &RefCell<TypeTable>,
) -> (TirStruct, TirFunction) {
    let mut body = function.body.take().expect("a projection has a body");
    StoreBack { function, table }.visit_block(&mut body);

    let mut walk = YieldWalk::default();
    walk.set
        .extend(function.params.iter().map(|param| param.local_index));
    walk.end_block(&mut body, &|rest| rest);
    let stops = walk.stops;

    let carried = carried(function, framed.lent, &stops, table);
    let fields = frame_fields(function, framed, &stops, &carried, table);
    let mut returns = Frames {
        framed,
        table,
        function,
        carried: &carried,
        stops: &stops,
        at: 0,
    };
    returns.visit_block(&mut body);
    assert_eq!(returns.at, stops.len(), "each `yield` returns one frame");
    let finish = finish(function, framed, stops, &carried, &fields, table);
    function.body = Some(body);
    function.return_type = framed.frame;

    let frame = TirStruct {
        def: framed.def,
        type_args: Vec::new(),
        name: projection_frame_name(&function.name),
        module_source: function.module_source.clone(),
        visibility: Visibility::Private,
        type_params: Vec::new(),
        monomorph_info: None,
        fields,
        span: function.span,
        wire_name_policy: None,
        doc: None,
    };
    (frame, finish)
}

/// Whether lending `lent` lends a copy the projection stores back: a place of
/// a type replaced on assignment, which no reference reaches, or an array's
/// element of one.
fn stores_back(lent: &TirExpr, table: &TypeTable) -> bool {
    let lent = past_reinterprets(lent);
    match &lent.kind {
        TirExprKind::Call { func, .. } if func.is_intrinsic(Intrinsic::ArrayGetRefMut) => {
            let element = (table.referent(lent.type_id)).expect("the builtin lends an element");
            table.is_boxed_reference_target(element) && !table.boxes_slot(element)
        }
        TirExprKind::Unary {
            op: TirUnaryOp::MutRef,
            expr: place,
        } => {
            !matches!(
                place.kind,
                TirExprKind::Local { .. }
                    | TirExprKind::Unary {
                        op: TirUnaryOp::Deref,
                        ..
                    }
            ) && mut_ref_detaches(table, place)
        }
        _ => false,
    }
}

/// Spells `yield &mut place` of a type replaced on assignment as
/// `let mut t = place; yield &mut t; place = t;`, and an array's element
/// likewise.
struct StoreBack<'a> {
    function: &'a mut TirFunction,
    table: &'a RefCell<TypeTable>,
}

impl TirMutVisitor for StoreBack<'_> {
    fn visit_block(&mut self, block: &mut TirBlock) {
        self.walk_block(block);
        let table = self.table.borrow();
        for stmt in std::mem::take(&mut block.stmts) {
            match stmt.kind {
                TirStmtKind::Yield { value, .. } if stores_back(&value, &table) => {
                    self.store_back(value, &table, &mut block.stmts);
                }
                _ => block.stmts.push(stmt),
            }
        }
    }
}

impl StoreBack<'_> {
    fn store_back(&mut self, mut lent: TirExpr, table: &TypeTable, out: &mut Vec<TirStmt>) {
        let span = lent.span;
        let slots = slots_mut(&[], &self.function.locals);
        let mut locals = FrameLocals::Function {
            locals: &mut self.function.locals,
            local_count: &mut self.function.local_count,
        };
        let bind: &mut PartBinder<'_> = &mut |part, storage| {
            let local = locals.next_index();
            let name = minted_name("lent_from", local);
            locals.alloc(name.clone(), part.type_id, false);
            let read = local_ref(local, &name, part.type_id);
            let value = std::mem::replace(part, read);
            out.push(bind_local(local, name, value, false, storage));
        };
        let reference = past_reinterprets_mut(&mut lent);
        let place = match &mut reference.kind {
            TirExprKind::Unary { expr: place, .. } => {
                hoist_place(table, &slots, place, bind);
                Place::Of(place.take())
            }
            TirExprKind::Call { args, .. } => {
                // The use may move a growable array, so where it is held is
                // read again to store back.
                hoist_place(table, &slots, &mut args[0].expr, bind);
                bind(&mut args[1].expr, LetStorage::Planned);
                Place::Element {
                    array: args[0].expr.take(),
                    index: args[1].expr.take(),
                }
            }
            _ => unreachable!("`stores_back` answers these two"),
        };
        let held_type = (table.referent(reference.type_id)).expect("a `yield` lends a reference");
        let local = locals.next_index();
        let name = minted_name("lent_copy", local);
        locals.alloc(name.clone(), held_type, true);
        self.function.address_taken_locals.insert(local);
        let copy = local_ref(local, &name, held_type);
        *reference = mut_ref_expr(copy.clone(), reference.type_id, span);
        // The place is written before anything reads it again.
        let held = place.read(held_type);
        out.push(bind_local(local, name, held, true, LetStorage::Taken));
<<<<<<< HEAD
        out.push(TirStmt::new(TirStmtKind::Yield { value: lent }, span));
        // The lend is over, and this is the last read of the local.
        copy.mark(|marks| marks.moves = true);
||||||| 58ae8c4f4fc
        out.push(TirStmt::new(TirStmtKind::Yield { value: lent }, span));
=======
        let leave = Box::new(TirBlock::empty(span));
        out.push(TirStmt::new(
            TirStmtKind::Yield { value: lent, leave },
            span,
        ));
>>>>>>> origin/main
        out.push(expr_stmt(place.write(copy)));
    }
}

/// Where a copy lent goes back to.
enum Place {
    Of(TirExpr),
    Element { array: TirExpr, index: TirExpr },
}

impl Place {
    fn read(&self, type_id: TypeId) -> TirExpr {
        match self {
            Place::Of(place) => place.clone(),
            Place::Element { array, index } => builtin_call(
                Intrinsic::ArrayGetValue,
                vec![array.clone(), index.clone()],
                type_id,
            ),
        }
    }

    fn write(self, value: TirExpr) -> TirExpr {
        match self {
            Place::Of(place) => {
                let span = place.span;
                assign(place, value, span)
            }
            Place::Element { array, index } => {
                let args = vec![array, index, value];
                builtin_call(Intrinsic::ArraySet, args, TypeTable::UNIT)
            }
        }
    }
}

/// Where a projection stops.
struct Stop {
    lent: TirExpr,
    /// What is left to run.
    rest: Vec<TirStmt>,
    /// The locals holding a value there.
    set: IndexSet<u32>,
}

/// What is left of the function once the given statements end the block at
/// hand.
type Resume<'r> = &'r dyn Fn(Vec<TirStmt>) -> Vec<TirStmt>;

/// Ends a body at each `yield`, which becomes a `return`.
///
/// No path yields twice, so a loop is never entered again past a `yield` in
/// it: what is left of the body leaves the loop.
#[derive(Default)]
struct YieldWalk {
    stops: Vec<Stop>,
    /// The locals holding a value where the walk stands.
    set: IndexSet<u32>,
}

impl YieldWalk {
    fn end_block(&mut self, block: &mut TirBlock, resume: Resume<'_>) {
        for at in 0..block.stmts.len() {
            // Only the `else` block of a `let` yields inside one, and it never
            // reaches what follows the `let`.
            let after = match block.stmts[at].kind {
                TirStmtKind::Let { .. } | TirStmtKind::LetDestructure { .. } => Vec::new(),
                _ => block.stmts[at + 1..].to_vec(),
            };
            let then = |mut rest: Vec<TirStmt>| {
                // Work no path reaches would still make the projection framed.
                let leaves = rest.last().is_some_and(|last| {
                    matches!(last.kind, TirStmtKind::Break { .. } | TirStmtKind::Continue)
                });
                if !leaves {
                    rest.extend(after.iter().cloned());
                }
                resume(rest)
            };
            self.end_stmt(&mut block.stmts[at], &then);
            if matches!(block.stmts[at].kind, TirStmtKind::Return { .. }) {
                block.stmts.truncate(at + 1);
                return;
            }
            SetLocals::of(&mut self.set).visit_stmt(&block.stmts[at]);
        }
    }

    /// Walk one of several branches, which sets no local the others read.
    fn branch(&mut self, walk: impl FnOnce(&mut Self)) {
        let before = self.set.clone();
        walk(self);
        self.set = before;
    }

    fn end_stmt(&mut self, stmt: &mut TirStmt, resume: Resume<'_>) {
        match &mut stmt.kind {
            TirStmtKind::Yield { value, .. } => {
                let value = value.take();
                SetLocals::of(&mut self.set).visit_expr(&value);
                let mut rest = resume(Vec::new());
                for stmt in &mut rest {
                    TrapAtYields.visit_stmt(stmt);
                }
                self.stops.push(Stop {
                    lent: value.clone(),
                    rest,
                    set: self.set.clone(),
                });
                stmt.kind = TirStmtKind::Return { value: Some(value) };
            }
            TirStmtKind::Expr(expr)
            | TirStmtKind::Let {
                value: Some(expr), ..
            }
            | TirStmtKind::LetDestructure { value: expr, .. } => self.end_expr(expr, resume),
            TirStmtKind::If {
                then_block,
                else_block,
                ..
            } => {
                self.branch(|walk| walk.end_block(then_block, resume));
                if let Some(else_block) = else_block {
                    self.branch(|walk| walk.end_block(else_block, resume));
                }
            }
            TirStmtKind::Loop { body } => {
                let left = |mut rest: Vec<TirStmt>| {
                    rest.push(break_stmt());
                    resume(vec![loop_stmt(block(rest))])
                };
                self.end_block(body, &left);
            }
            TirStmtKind::LabeledBlock { label, block: body } => {
                let (label, span) = (label.clone(), stmt.span);
                let labeled = |rest: Vec<TirStmt>| {
                    let kind = TirStmtKind::LabeledBlock {
                        label: label.clone(),
                        block: block(rest),
                    };
                    resume(vec![TirStmt::new(kind, span)])
                };
                self.end_block(body, &labeled);
            }
            TirStmtKind::Let { value: None, .. }
            | TirStmtKind::Return { .. }
            | TirStmtKind::TaskReturn { .. }
            | TirStmtKind::Break { .. }
            | TirStmtKind::Continue
            | TirStmtKind::VariadicForOf { .. } => {}
            TirStmtKind::WalkLoop { .. } | TirStmtKind::LeaveWalk { .. } => {
                unreachable!("`walk` runs before this phase")
            }
        }
    }

    /// [`Self::end_block`] in the blocks of `expr`, a statement whose value
    /// nothing reads, or what a `let ... else` binds.
    fn end_expr(&mut self, expr: &mut TirExpr, resume: Resume<'_>) {
        let (type_id, span) = (expr.type_id, expr.span);
        match &mut expr.kind {
            TirExprKind::Block(body) => self.end_block(body, resume),
            TirExprKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.branch(|walk| walk.end_block(then_branch, resume));
                if let Some(else_branch) = else_branch {
                    self.branch(|walk| walk.end_block(else_branch, resume));
                }
            }
            TirExprKind::Match { arms, .. } => {
                for arm in arms {
                    self.branch(|walk| {
                        SetLocals::of(&mut walk.set).visit_pattern(&arm.pattern);
                        walk.end_expr(&mut arm.body, resume);
                    });
                }
            }
            TirExprKind::LabeledBlock {
                label,
                block: body,
                result_type,
            } => {
                let (label, result_type) = (label.clone(), *result_type);
                let labeled = |rest: Vec<TirStmt>| {
                    let kind = TirExprKind::LabeledBlock {
                        label: label.clone(),
                        block: block(rest),
                        result_type,
                    };
                    resume(vec![TirStmt::new(
                        TirStmtKind::Expr(TirExpr::new(kind, type_id, span)),
                        span,
                    )])
                };
                self.end_block(body, &labeled);
            }
            _ => {}
        }
    }
}

/// Makes each `yield` of what a stop leaves a trap: no path yields twice, so
/// none reaches it.
struct TrapAtYields;

impl TirMutVisitor for TrapAtYields {
    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        if matches!(stmt.kind, TirStmtKind::Yield { .. }) {
            stmt.kind = TirStmtKind::Expr(unreachable_call(TypeTable::NEVER, stmt.span));
        } else {
            self.walk_stmt(stmt);
        }
    }
}

/// Whether `stmts` only find their way out of the blocks around them.
fn does_nothing(stmts: &[TirStmt]) -> bool {
    stmts.iter().all(|stmt| match &stmt.kind {
        TirStmtKind::Break { value, .. } => value.is_none(),
        TirStmtKind::Loop { body } => does_nothing(&body.stmts),
        TirStmtKind::LabeledBlock { block, .. } => does_nothing(&block.stmts),
        TirStmtKind::Expr(expr) => match &expr.kind {
            TirExprKind::Unit => true,
            TirExprKind::Block(block) | TirExprKind::LabeledBlock { block, .. } => {
                does_nothing(&block.stmts)
            }
            _ => false,
        },
        _ => false,
    })
}

/// Collects the locals a statement gives a value, but for those declared in a
/// scope within it.
struct SetLocals<'a> {
    set: &'a mut IndexSet<u32>,
    /// What the scope at hand declares.
    declared: Vec<u32>,
}

impl<'a> SetLocals<'a> {
    fn of(set: &'a mut IndexSet<u32>) -> Self {
        Self {
            set,
            declared: Vec::new(),
        }
    }

    fn scoped(&mut self, walk: impl FnOnce(&mut Self)) {
        let outer = std::mem::take(&mut self.declared);
        walk(self);
        for local in std::mem::replace(&mut self.declared, outer) {
            self.set.shift_remove(&local);
        }
    }
}

impl TirRefVisitor for SetLocals<'_> {
    fn visit_block(&mut self, block: &TirBlock) {
        self.scoped(|walk| walk.walk_block(block));
    }

    fn visit_stmt(&mut self, stmt: &TirStmt) {
        self.walk_stmt(stmt);
        if let TirStmtKind::Let {
            local_index, value, ..
        } = &stmt.kind
        {
            self.declared.push(*local_index);
            if value.is_some() {
                self.set.insert(*local_index);
            }
        }
    }

    fn visit_pattern(&mut self, pattern: &TirPattern) {
        if let Some((local, _)) = pattern.declared_local() {
            self.declared.push(local);
            self.set.insert(local);
        }
        self.walk_pattern(pattern);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Closure { .. } => {}
            TirExprKind::Assign { target, .. } => {
                if let TirExprKind::Local { index, .. } = target.kind {
                    self.set.insert(index);
                }
                self.walk_expr(expr);
            }
            // An arm's pattern binds for the arm.
            TirExprKind::Match { .. } => self.scoped(|walk| walk.walk_expr(expr)),
            _ => self.walk_expr(expr),
        }
    }
}

/// Collects the locals of the frame at hand that a body names, those a closure
/// captures included.
#[derive(Default)]
struct NamedLocals(IndexSet<u32>);

impl TirRefVisitor for NamedLocals {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                self.0.insert(*index);
            }
            TirExprKind::Closure { captures, .. } => {
                let sources = captures.iter().filter_map(|capture| capture.source.local());
                self.0.extend(sources);
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// Collects the locals a body assigns, lends by `&mut` or lets a closure
/// capture, in whole or in part.
#[derive(Default)]
struct WrittenLocals(IndexSet<u32>);

impl TirRefVisitor for WrittenLocals {
    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target: place, .. }
            | TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: place,
            } => self.0.extend(root_local(place)),
            TirExprKind::Closure { captures, .. } => {
                let sources = captures.iter().filter_map(|capture| capture.source.local());
                self.0.extend(sources);
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}

fn carried(
    function: &TirFunction,
    lent: TypeId,
    stops: &[Stop],
    table: &RefCell<TypeTable>,
) -> Vec<Carried> {
    let mut needed: IndexSet<u32> = IndexSet::default();
    let mut written = WrittenLocals::default();
    for stop in stops {
        let mut named = NamedLocals::default();
        for stmt in &stop.rest {
            named.visit_stmt(stmt);
            written.visit_stmt(stmt);
        }
        needed.extend(named.0.into_iter().filter(|local| stop.set.contains(local)));
    }
    let mut table = table.borrow_mut();
    needed
        .into_iter()
        .map(|local| {
            let type_id = function.locals[local as usize].type_id;
            // A reference to any type but a boxed one is the value's own object,
            // which carries it with neither a copy nor a cell.
            let own_object =
                !(table.is_boxed_reference_target(type_id) || table.is_reference(type_id));
            let by = if own_object && !table.is_mut_ref(lent) && !written.0.contains(&local) {
                CarriedBy::Ref
            } else if own_object
                || function.address_taken_locals.contains(&local)
                || table.holds_affine_resource(type_id)
            {
                CarriedBy::MutRef
            } else {
                CarriedBy::Value
            };
            Carried {
                local,
                held: match by {
                    CarriedBy::Value => type_id,
                    CarriedBy::Ref => table.make_ref(type_id),
                    CarriedBy::MutRef => table.make_mut_ref(type_id),
                },
                by,
                optional: stops.iter().any(|stop| !stop.set.contains(&local)),
            }
        })
        .collect()
}

/// The index of the first carried local's field.
fn first_carried(stops: usize) -> u32 {
    if stops > 1 { 2 } else { 1 }
}

fn frame_fields(
    function: &TirFunction,
    framed: &Framed,
    stops: &[Stop],
    carried: &[Carried],
    table: &RefCell<TypeTable>,
) -> Vec<TirField> {
    let mut fields = vec![(LENT_FIELD.to_string(), framed.lent)];
    if stops.len() > 1 {
        fields.push((AT_FIELD.to_string(), TypeTable::I32));
    }
    let mut table = table.borrow_mut();
    for carried in carried {
        let held = if carried.optional {
            table.make_option(carried.held)
        } else {
            carried.held
        };
        fields.push((minted_name("carried", carried.local), held));
    }
    table.name_synthetic_fields(framed.def, fields.iter().map(|(name, _)| name.clone()));
    fields
        .into_iter()
        .zip(0..)
        .map(|((name, type_id), index)| {
            TirField::plain(name, Visibility::Private, type_id, index, function.span)
        })
        .collect()
}

/// Makes each `return`, which a `yield` was, return the frame.
struct Frames<'a> {
    framed: &'a Framed,
    table: &'a RefCell<TypeTable>,
    function: &'a TirFunction,
    carried: &'a [Carried],
    stops: &'a [Stop],
    /// The `yield` the walk reaches next, in the order [`YieldWalk`] met them.
    at: usize,
}

impl TirMutVisitor for Frames<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        // A closure's `return` is its own.
        if !matches!(expr.kind, TirExprKind::Closure { .. }) {
            self.walk_expr(expr);
        }
    }

    fn visit_stmt(&mut self, stmt: &mut TirStmt) {
        let TirStmtKind::Return { value } = &mut stmt.kind else {
            self.walk_stmt(stmt);
            return;
        };
        let lent = value.take().expect("a `yield` lends a place");
        *value = Some(self.frame(lent));
        self.at += 1;
    }
}

impl Frames<'_> {
    fn frame(&self, lent: TirExpr) -> TirExpr {
        let mut fields = vec![lent];
        if self.stops.len() > 1 {
            let at = i32::try_from(self.at).unwrap();
            fields.push(i32_const(at));
        }
        let mut table = self.table.borrow_mut();
        for carried in self.carried {
            let set = self.stops[self.at].set.contains(&carried.local);
            let value = set.then(|| {
                let local = &self.function.locals[carried.local as usize];
                let read = local_ref(carried.local, &local.name, local.type_id);
                match carried.by {
                    CarriedBy::Value => read,
                    CarriedBy::Ref => ref_expr(read, carried.held, synth_span()),
                    CarriedBy::MutRef => mut_ref_expr(read, carried.held, synth_span()),
                }
            });
            let value = if carried.optional {
                let option = table.make_option(carried.held);
                match value {
                    Some(value) => option_some(value, option, table.compiler_items()),
                    None => option_none(option, table.compiler_items()),
                }
            } else {
                value.expect("a local some `yield` leaves unset is optional")
            };
            fields.push(value);
        }
        struct_literal(
            self.framed.frame,
            projection_frame_name(&self.function.name),
            fields,
        )
    }
}

/// The function running what each stop left. Each stop gets the projection's
/// locals anew, past the frame, the finish's one parameter.
fn finish(
    function: &TirFunction,
    framed: &Framed,
    stops: Vec<Stop>,
    carried: &[Carried],
    fields: &[TirField],
    table: &RefCell<TypeTable>,
) -> TirFunction {
    const FRAME: &str = "frame";
    let frame_ref = table.borrow_mut().make_ref(framed.frame);
    let mut locals = vec![param_local(FRAME, frame_ref, false)];
    let mut address_taken = IndexSet::default();
    let frame_field = |index: u32| {
        field_access(
            local_ref(0, FRAME, frame_ref),
            index,
            fields[index as usize].type_id,
            synth_span(),
            &table.borrow(),
        )
    };
    let several = stops.len() > 1;
    let first = first_carried(stops.len());
    let mut body = Vec::new();
    for (at, stop) in (0..).zip(stops) {
        if does_nothing(&stop.rest) {
            continue;
        }
        let base = u32::try_from(locals.len()).unwrap();
        let mut slots: Vec<TirLocal> = function.locals.clone();
        let mut rest = Vec::new();
        for (carried, index) in carried.iter().zip(first..) {
            if !stop.set.contains(&carried.local) {
                continue;
            }
            let mut value = frame_field(index);
            if carried.optional {
                let case = {
                    let table = table.borrow();
                    let (_, _, _, case) = table
                        .compiler_items()
                        .require_variant_case(CompilerItem::OptionSome);
                    case
                };
                value = TirExpr::new(
                    TirExprKind::VariantPayload {
                        expr: Box::new(value),
                        case_index: case,
                        payload_type: carried.held,
                    },
                    carried.held,
                    synth_span(),
                );
            }
            let slot = &mut slots[carried.local as usize];
            slot.type_id = carried.held;
            rest.push(bind_local(
                carried.local + base,
                slot.name.clone(),
                value,
                slot.is_mut && carried.by == CarriedBy::Value,
                LetStorage::Taken,
            ));
        }
        let by_reference: Vec<&Carried> = carried
            .iter()
            .filter(|c| c.by != CarriedBy::Value && stop.set.contains(&c.local))
            .collect();
        let mut left = TirExpr::new(
            TirExprKind::Block(block(stop.rest)),
            TypeTable::UNIT,
            synth_span(),
        );
        ThroughReferences(&by_reference).visit_expr(&mut left);
        remap_locals(&mut left, |local| local + base);
        rest.push(expr_stmt(left));
        locals.extend(slots);
        let taken = function.address_taken_locals.iter();
        address_taken.extend(
            taken
                .filter(|&&local| !by_reference.iter().any(|c| c.local == local))
                .map(|local| local + base),
        );
        if several {
            let is_here = binary(
                TirBinaryOp::Eq,
                frame_field(1),
                i32_const(at),
                TypeTable::BOOL,
            );
            body.push(if_stmt(is_here, block(rest), None));
        } else {
            body.extend(rest);
        }
    }
    let mut finish = make_synthetic_free_function(
        framed.finish.name.clone(),
        vec![synth_param(FRAME, 0, frame_ref)],
        TypeTable::UNIT,
        block(body),
        LocalFrame {
            locals,
            address_taken,
        },
    );
    finish.module_source = function.module_source.clone();
    finish.inline_hint = function.inline_hint;
    finish.effects.clone_from(&function.effects);
    finish.span = function.span;
    finish
}

/// Make `capture`, the environment slot `slot` of the closure `body`, hold the
/// reference of type `ref_type` that its source now is.
fn capture_through_ref(capture: &mut TirCapture, slot: u32, ref_type: TypeId, body: &mut TirExpr) {
    capture.type_id = ref_type;
    SlotThroughRef { slot, ref_type }.visit_expr(body);
}

/// Reads environment slot `slot` through the reference it now holds, in this
/// body and in every nested closure handed the slot on.
struct SlotThroughRef {
    slot: u32,
    ref_type: TypeId,
}

impl TirMutVisitor for SlotThroughRef {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Capture { index, .. } => {
                if *index == self.slot {
                    read_through(expr, self.ref_type);
                }
            }
            // A nested body numbers its own environment: follow the slot only
            // where the closure takes it on.
            TirExprKind::Closure { captures, body, .. } => {
                for (slot, capture) in (0..).zip(captures) {
                    if capture.source == CaptureSource::Capture(self.slot) {
                        capture_through_ref(capture, slot, self.ref_type, body);
                    }
                }
            }
            _ => self.walk_expr(expr),
        }
    }
}

/// Read what the slot `expr` names through the reference of type `held` it now
/// holds.
fn read_through(expr: &mut TirExpr, held: TypeId) {
    let (type_id, span) = (expr.type_id, expr.span);
    let mut reference = expr.take();
    reference.type_id = held;
    *expr = TirExpr::new(
        TirExprKind::Unary {
            op: TirUnaryOp::Deref,
            expr: Box::new(reference),
        },
        type_id,
        span,
    );
}

/// Reads each carried local through the reference its slot now holds.
struct ThroughReferences<'a>(&'a [&'a Carried]);

impl ThroughReferences<'_> {
    fn of(&self, local: u32) -> Option<&Carried> {
        self.0
            .iter()
            .copied()
            .find(|carried| carried.local == local)
    }
}

impl TirMutVisitor for ThroughReferences<'_> {
    fn visit_expr(&mut self, expr: &mut TirExpr) {
        match &mut expr.kind {
            TirExprKind::Local { index, .. } => {
                if let Some(carried) = self.of(*index) {
                    read_through(expr, carried.held);
                }
            }
            // The `&mut` of one is the reference the slot holds.
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                ..
            } => {
                self.walk_expr(expr);
                if let Some(reference) = take_reborrowed(expr) {
                    expr.rewrite(reference);
                }
            }
            TirExprKind::Closure { captures, body, .. } => {
                for (slot, capture) in (0..).zip(captures) {
                    if let Some(carried) = capture.source.local().and_then(|local| self.of(local)) {
                        capture_through_ref(capture, slot, carried.held, body);
                    }
                }
            }
            _ => self.walk_expr(expr),
        }
    }
}
