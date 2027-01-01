//! The move check over the TIR reify emits: a body takes a place's affine
//! value where a `Move` wraps the read, and only there (WEP: Affine Types).
//! The walk follows the paths the TIR spells, and judges each declaration
//! once: a function's body, a test's, a global's initializer, its parameter
//! defaults in their holder, and a trait's default body in the trait's copy.

use std::ptr;

use crate::compiler_item::CompilerItem;
use crate::defs::DefId;
use crate::divergence::{tir_expr_always_exits, tir_stmt_always_exits};
use crate::elaborator::sem::types::DestructuringFallback;
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::{global_init_target, is_compiler_minted, unchecked_twin_name};
use crate::semantics::Semantics;
use crate::tir::{
    CaptureSource, FunctionKind, TirBlock, TirCapture, TirExpr, TirExprKind, TirFunction, TirLocal,
    TirMatchArm, TirModule, TirPattern, TirStmt, TirStmtKind, TirUnaryOp, TypeId, for_each_binding,
};
use crate::tir_ownership::held_elsewhere;
use crate::tir_place::{Step, borrowed, lent_from, past_deref, past_reinterprets, step};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::{AffineMoveError, Drops, MoveError};

/// The errors of every body reify made outside the snapshot modules, emitted
/// or not.
pub(super) fn check_bodies(sem: &Semantics, drops: &Drops) -> Vec<AffineMoveError> {
    let mut out = Vec::new();
    for_each_body(sem, |module, function, twin, standing| {
        let errors = check_function(sem, drops, module, function, twin, standing.declaration());
        match standing {
            Standing::Judged(_) => out.extend(errors),
            // Walked for the marks lowering reads off it: the trait's default
            // reports its errors.
            Standing::Replay(_) => {}
        }
    });
    note_fallbacks(sem, &mut out);
    let mut seen = IndexSet::default();
    out.retain(|error| seen.insert(format!("{error:?}")));
    out
}

/// Hand `judge` each body a check over TIR judges, of every module outside the
/// snapshots, with the `unchecked` twin holding the rest of its body where it
/// states a `contract`.
pub(crate) fn judged_bodies(
    sem: &Semantics,
    mut judge: impl FnMut(&TirModule, &TirFunction, Option<&TirFunction>),
) {
    for_each_body(sem, |module, function, twin, standing| match standing {
        Standing::Judged(_) => judge(module, function, twin),
        Standing::Replay(_) => {}
    });
}

/// [`judged_bodies`], and the replays of the trait defaults among them.
fn for_each_body(
    sem: &Semantics,
    mut visit: impl FnMut(&TirModule, &TirFunction, Option<&TirFunction>, Standing),
) {
    let trait_defaults: IndexSet<DefId> = sem
        .tir_modules
        .iter()
        .flat_map(|(source, module)| sem.reified_functions(source, module))
        .filter_map(|function| match function.borrow().kind {
            FunctionKind::TraitDefault { of } => Some(of),
            _ => None,
        })
        .collect();
    for (source, module) in &sem.tir_modules {
        if sem.snapshot_modules.contains(source) {
            continue;
        }
        // By name, since an impl's replay of a trait's default body names the
        // trait's declaration as the default itself does.
        let twins: IndexMap<String, _> = sem
            .reified_functions(source, module)
            .filter_map(|function| match function.borrow().kind {
                FunctionKind::UncheckedTwin { of: _ } => {
                    Some((function.borrow().name.clone(), function))
                }
                _ => None,
            })
            .collect();
        for function in sem.reified_functions(source, module) {
            let function = function.borrow();
            if let Some(standing) = standing(&function, module, &trait_defaults) {
                let twin = twins
                    .get(&unchecked_twin_name(&function.name))
                    .map(|twin| twin.borrow());
                visit(module, &function, twin.as_deref(), standing);
            }
        }
    }
}

/// Note why a destructuring assignment copies on each error a copy it makes
/// raises: a move out of a reference, or a second read of a target the right
/// side moved already, between the assignment's first token and the read.
fn note_fallbacks(sem: &Semantics, out: &mut [AffineMoveError]) {
    let fallbacks = sem.destructuring_fallbacks();
    for error in out {
        error.note = fallbacks.iter().find_map(|(at, site)| {
            let cause = match &site.cause {
                Some(DestructuringFallback::LentToClosure) | None => return None,
                Some(cause) => cause,
            };
            let reads_target = site
                .target_reads
                .iter()
                .any(|read| read.encloses(&error.span));
            let copied = match &error.kind {
                MoveError::MoveOutOfReference { .. } => true,
                MoveError::UseAfterMove { moved_at, .. } => {
                    at.merge(&error.span).encloses(moved_at)
                }
                _ => false,
            };
            (reads_target && copied).then(|| cause.note())
        });
    }
}

/// A body the check walks, by the declaration it names.
#[derive(Clone, Copy)]
enum Standing {
    /// A function's, a trait's default, a default's holder, or a test's or a
    /// global initializer's (`None`).
    Judged(Option<DefId>),
    /// An impl's replay of the trait's default body, a copy of one judged.
    Replay(DefId),
}

impl Standing {
    fn declaration(self) -> Option<DefId> {
        match self {
            Standing::Judged(declaration) => declaration,
            Standing::Replay(def) => Some(def),
        }
    }
}

/// How `function` stands to the check, if it walks it: an `unchecked` twin is
/// walked with the function it serves, and what the compiler made has no source
/// to judge.
fn standing(
    function: &TirFunction,
    module: &TirModule,
    trait_defaults: &IndexSet<DefId>,
) -> Option<Standing> {
    match function.kind {
        FunctionKind::Regular => match function.def_id {
            Some(def) if trait_defaults.contains(&def) => Some(Standing::Replay(def)),
            Some(def) => Some(Standing::Judged(Some(def))),
            None => (global_init_target(&function.name).is_some()
                || (module.tests.iter()).any(|test| test.function_name == function.name))
            .then_some(Standing::Judged(None)),
        },
        FunctionKind::TraitDefault { of } | FunctionKind::DefaultHolder { of, .. } => {
            Some(Standing::Judged(Some(of)))
        }
        FunctionKind::ValueCopy { .. }
        | FunctionKind::UncheckedTwin { .. }
        | FunctionKind::ContractReport
        | FunctionKind::FnCanonicalDispatch { .. }
        | FunctionKind::Dispatcher { .. } => None,
    }
}

fn check_function(
    sem: &Semantics,
    drops: &Drops,
    module: &TirModule,
    function: &TirFunction,
    twin: Option<&TirFunction>,
    declaration: Option<DefId>,
) -> Vec<AffineMoveError> {
    let Some(body) = &function.body else {
        return Vec::new();
    };
    let affine_params = match declaration {
        Some(def) => {
            let Some(params) = sem.affine_params(sem.types.defs().ast_id(def)) else {
                assert!(
                    !sem.is_complete(),
                    "complete semantics walk every declaration reify reaches"
                );
                return Vec::new();
            };
            params
        }
        None => &[],
    };
    let mut shared = Shared {
        sem,
        drops,
        module: module.module_source.source_path(),
        out: Vec::new(),
        frames: vec![Frame {
            locals: &function.locals,
            more: &[],
            captures: Vec::new(),
        }],
        boxes: IndexMap::default(),
        operands: IndexMap::default(),
        closures: IndexMap::default(),
    };
    let drop_self = drop_self(sem, function);
    let mut walker = Walker::new(&mut shared, affine_params, drop_self, 0);
    // A function stating a `contract` is its clauses and a call of its
    // `unchecked` twin, a copy of its frame holding the rest of the body, so
    // the body runs on from where the clauses leave it.
    let stmts: Vec<&TirStmt> = match twin {
        Some(twin) => {
            let (_forward, clauses) = body
                .stmts
                .split_last()
                .expect("a function with a twin calls it last");
            let rest = &twin.body.as_ref().expect("a twin has a body").stmts;
            clauses.iter().chain(rest).collect()
        }
        None => body.stmts.iter().collect(),
    };
    walker.visit_stmts(&stmts);
    shared.out
}

/// The `self` of a `Drop::drop` body, taken by value.
fn drop_self(sem: &Semantics, function: &TirFunction) -> Option<Var> {
    let implements_drop =
        sem.types.implemented_item(function.method_info.as_ref()?) == Some(CompilerItem::Drop);
    let receiver = function.params.first()?;
    (implements_drop && receiver.is_self() && !sem.types.is_reference(receiver.type_id)).then_some(
        Var {
            frame: 0,
            index: receiver.local_index,
        },
    )
}

/// A binding the check follows: a local of a frame, the body's numbered 0, or
/// a closure's.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Var {
    frame: u32,
    index: u32,
}

/// The address `node` is identified by while the walk holds the body.
fn node<T>(node: &T) -> usize {
    ptr::from_ref(node).addr()
}

/// A place a body reads: a binding or a global, and the field path into it.
struct Place {
    root: Root,
    /// Where the root is read.
    root_span: Span,
    fields: Vec<u32>,
    /// The type each of `fields` is read off.
    holders: Vec<TypeId>,
    /// Whether the path passes through a reference, past which the root does
    /// not own what it reads.
    through_reference: bool,
}

#[derive(Clone, PartialEq)]
enum Root {
    Var(Var),
    Global(String),
}

/// A local frame's slots: a function's, or a closure's parameters followed by
/// its body's locals.
struct Frame<'t> {
    locals: &'t [TirLocal],
    more: &'t [TirLocal],
    /// The binding each capture slot reads.
    captures: Vec<Var>,
}

impl<'t> Frame<'t> {
    fn local(&self, index: u32) -> &'t TirLocal {
        let index = index as usize;
        match self.locals.get(index) {
            Some(local) => local,
            None => &self.more[index - self.locals.len()],
        }
    }
}

/// What every walker of one function shares.
struct Shared<'t> {
    sem: &'t Semantics,
    drops: &'t Drops,
    module: String,
    out: Vec<AffineMoveError>,
    /// Each frame entered, by its number.
    frames: Vec<Frame<'t>>,
    /// The binding each `&mut` a closure holds a mutable capture through
    /// reads, by the binding holding the `&mut`.
    boxes: IndexMap<Var, Var>,
    /// The value each binding reify made for an operand holds.
    operands: IndexMap<Var, &'t TirExpr>,
    /// The bindings each closure a `let` binds is lent, the affine ones it
    /// names and the others it writes, itself or through a closure it names, by
    /// the binding holding it.
    closures: IndexMap<Var, IndexSet<Var>>,
}

/// Each moved place, a binding and a field path into it, with where it moved
/// on the paths that reach here.
type Moves = IndexMap<(Var, Vec<u32>), Vec<Span>>;

/// What a body knows at a point of it.
#[derive(Clone, Default, PartialEq)]
struct Flow {
    moved: Moves,
    /// Each binding of a closure lent a value that moved since the closure was
    /// made, with one such move.
    spent: IndexMap<Var, SpentLend>,
}

/// A move of `lent`, or of a part of it, while a closure is lent it.
#[derive(Clone, Copy, PartialEq)]
struct SpentLend {
    lent: Var,
    moved_at: Span,
}

impl Flow {
    /// The state where paths join: what moved on any of them.
    fn merge(&mut self, from: Flow) {
        for (place, moves) in from.moved {
            let kept = self.moved.entry(place).or_default();
            for moved_at in moves {
                if !kept.contains(&moved_at) {
                    kept.push(moved_at);
                }
            }
        }
        for (closure, spent) in from.spent {
            self.spent.entry(closure).or_insert(spent);
        }
    }

    /// Whether this is `entry`, apart from what it knows of `rebound`, which
    /// binding them again clears.
    fn settled(&self, entry: &Flow, rebound: &IndexSet<Var>) -> bool {
        fn same<K: Eq + std::hash::Hash, V: PartialEq>(
            a: &IndexMap<K, V>,
            b: &IndexMap<K, V>,
            kept: impl Fn(&K) -> bool,
        ) -> bool {
            let a_kept = a.iter().filter(|(key, _)| kept(key));
            a_kept.clone().count() == b.keys().filter(|key| kept(key)).count()
                && a_kept
                    .into_iter()
                    .all(|(key, value)| b.get(key) == Some(value))
        }
        same(&self.moved, &entry.moved, |(var, _)| !rebound.contains(var))
            && same(&self.spent, &entry.spent, |var| !rebound.contains(var))
    }
}

#[derive(Default)]
struct LoopJumps {
    breaks: Option<Flow>,
    continues: Option<Flow>,
}

/// `flow` reaching a point other paths may reach too.
fn reach(point: &mut Option<Flow>, flow: Flow) {
    match point {
        Some(joined) => joined.merge(flow),
        None => *point = Some(flow),
    }
}

struct Walker<'t, 's> {
    shared: &'s mut Shared<'t>,
    affine_params: &'t [TypeId],
    /// The `self` of a `Drop::drop` body, which may move its fields out.
    drop_self: Option<Var>,
    /// The frame this walker walks.
    frame: u32,
    /// The scrutinees a pattern takes apart, by node, so no binding holds them
    /// whole.
    decomposed: IndexSet<usize>,
    flow: Flow,
    /// The bindings of the arm whose guard is being walked.
    guard_bindings: IndexSet<Var>,
    /// Each binding as it was bound, in order.
    bound: Vec<Var>,
    /// The state each enclosing loop's `break`s and `continue`s carry to where
    /// they jump, innermost last.
    loops: Vec<LoopJumps>,
    /// Each enclosing labeled block, by its label, with the state its `break`s
    /// carry to its end, innermost last.
    labels: Vec<(&'t str, Option<Flow>)>,
    suppress: u32,
}

impl<'t, 's> Walker<'t, 's> {
    fn new(
        shared: &'s mut Shared<'t>,
        affine_params: &'t [TypeId],
        drop_self: Option<Var>,
        frame: u32,
    ) -> Self {
        Walker {
            shared,
            affine_params,
            drop_self,
            frame,
            decomposed: IndexSet::default(),
            flow: Flow::default(),
            guard_bindings: IndexSet::default(),
            bound: Vec::new(),
            loops: Vec::new(),
            labels: Vec::new(),
            suppress: 0,
        }
    }

    /// A walker of the frame `frame`, nested in this one, which sees the state
    /// here.
    fn sub_walker(&mut self, frame: u32) -> Walker<'t, '_> {
        let mut inner = Walker::new(&mut *self.shared, self.affine_params, self.drop_self, frame);
        inner.flow.clone_from(&self.flow);
        inner.guard_bindings.clone_from(&self.guard_bindings);
        inner.suppress = self.suppress;
        inner
    }

    fn sem(&self) -> &'t Semantics {
        self.shared.sem
    }

    fn types(&self) -> &'t TypeTable {
        &self.shared.sem.types
    }

    fn is_affine(&self, ty: TypeId) -> bool {
        self.sem().is_affine(ty, self.affine_params)
    }

    fn report(&mut self, kind: MoveError, span: Span) {
        if self.suppress == 0 {
            let module = self.shared.module.clone();
            self.shared.out.push(AffineMoveError {
                kind,
                span,
                module,
                note: None,
            });
        }
    }

    fn type_name(&self, ty: TypeId) -> String {
        self.types().name(ty)
    }

    fn frame(&self) -> &Frame<'t> {
        &self.shared.frames[self.frame as usize]
    }

    /// The local `index` of this frame.
    fn own_var(&self, index: u32) -> Var {
        Var {
            frame: self.frame,
            index,
        }
    }

    /// The binding the local `index` of this frame is: the one a box of a
    /// mutable capture reads, for such a box.
    fn local_var(&self, index: u32) -> Var {
        let var = self.own_var(index);
        self.shared.boxes.get(&var).copied().unwrap_or(var)
    }

    fn local(&self, var: Var) -> &'t TirLocal {
        self.shared.frames[var.frame as usize].local(var.index)
    }

    fn var_name(&self, var: Var) -> String {
        self.local(var).name.clone()
    }

    fn holds_affine(&self, var: Var) -> bool {
        self.is_affine(self.local(var).type_id)
    }

    // ---- places -----------------------------------------------------------

    /// The place `expr` names, if it names one. A binding reify made for an
    /// operand it only reads is that operand's place.
    fn place_of(&self, expr: &TirExpr) -> Option<Place> {
        let whole = |root| Place {
            root,
            root_span: expr.span,
            fields: Vec::new(),
            holders: Vec::new(),
            through_reference: false,
        };
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                let var = self.local_var(*index);
                if let Some(value) = self.shared.operands.get(&var)
                    && let Some(place) = self.place_of(value)
                {
                    return Some(place);
                }
                Some(whole(Root::Var(var)))
            }
            TirExprKind::Capture { index, .. } => {
                Some(whole(Root::Var(self.frame().captures[*index as usize])))
            }
            TirExprKind::GlobalVarGet { name, .. } => Some(whole(Root::Global(name.clone()))),
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: boxed,
            } if expr.marks().capture_box => self.place_of(boxed),
            TirExprKind::FieldAccess {
                expr: base,
                field_index,
            } => {
                let (base, through) = match step(base) {
                    Some((Step::Deref, reference)) if !base.marks().capture_box => {
                        (reference, true)
                    }
                    _ => (&**base, false),
                };
                let mut place = self.place_of(base)?;
                place.fields.push(*field_index);
                place.holders.push(base.type_id);
                place.through_reference |= through;
                Some(place)
            }
            _ => None,
        }
    }

    /// The value a binding reify made for an operand holds where the binding
    /// did not take it.
    fn operand_kept(&self, expr: &TirExpr) -> Option<&'t TirExpr> {
        let TirExprKind::Local { index, .. } = &expr.kind else {
            return None;
        };
        let value = *self.shared.operands.get(&self.local_var(*index))?;
        (!matches!(value.kind, TirExprKind::Move { .. })).then_some(value)
    }

    /// Where the moved place overlapping `var.path` moved, if any: the place
    /// itself, one inside it, or one holding it.
    fn moved_overlap(&self, var: Var, path: &[u32]) -> Option<Span> {
        self.flow
            .moved
            .iter()
            .find(|((moved, moved_path), _)| *moved == var && paths_overlap(moved_path, path))
            .and_then(|(_, moves)| moves.first().copied())
    }

    /// A read of `place`, which is live there.
    fn read(&mut self, place: &Place) {
        let Root::Var(var) = place.root else {
            return;
        };
        self.refuse_spent(var, place.root_span);
        self.refuse_moved(var, place);
    }

    /// Refuse a use of `place` under `var` after a move of a place overlapping
    /// it, answering whether there was one.
    fn refuse_moved(&mut self, var: Var, place: &Place) -> bool {
        let Some(moved_at) = self.moved_overlap(var, &place.fields) else {
            return false;
        };
        let value = self.named_value(var);
        self.report(MoveError::UseAfterMove { value, moved_at }, place.root_span);
        true
    }

    /// Refuse a use at `span` of the closure `var` binds once a value it is
    /// lent moved.
    fn refuse_spent(&mut self, var: Var, span: Span) {
        if let Some(&SpentLend { lent, moved_at }) = self.flow.spent.get(&var) {
            let closure = self.var_name(var);
            let lent = self.var_name(lent);
            self.report(
                MoveError::ClosureOutlivesLend {
                    closure,
                    lent,
                    moved_at,
                },
                span,
            );
        }
    }

    /// `var` as a message names the value it held.
    fn named_value(&self, var: Var) -> String {
        let name = self.var_name(var);
        if self.holds_affine(var) {
            format!("affine value `{name}`")
        } else {
            format!("`{name}`")
        }
    }

    /// `ty` as a message names the type of a value moved.
    fn moved_type(&self, ty: TypeId) -> String {
        let name = self.type_name(ty);
        if self.is_affine(ty) {
            format!("affine type `{name}`")
        } else {
            format!("`{name}`")
        }
    }

    // ---- moves ------------------------------------------------------------

    /// The take `whole`, a `Move` of `moved`, makes.
    fn take(&mut self, moved: &'t TirExpr, whole: &'t TirExpr) {
        // The binding stands for its operand's place, which keeps the value.
        if self
            .operand_kept(moved)
            .is_some_and(|value| self.place_of(value).is_some())
        {
            return;
        }
        if let Some(place) = self.place_of(moved) {
            self.consume(moved, &place, whole.marks().unwritten);
            return;
        }
        self.walk(moved);
        // The value stays with its owner: the read would be a second one.
        if held_elsewhere(moved) {
            let named = self.moved_type(moved.type_id);
            self.report(MoveError::MoveOutOfReference { moved: named }, moved.span);
        } else {
            self.report(MoveError::MovesNoVariable, whole.span);
        }
    }

    /// A move of the place `moved` names. `unwritten`: the source wrote no
    /// `move`.
    fn consume(&mut self, moved: &'t TirExpr, place: &Place, unwritten: bool) {
        let var = match &place.root {
            Root::Global(name) => {
                let name = name.clone();
                let kind = if self.is_affine(moved.type_id) {
                    MoveError::GlobalByValue { name }
                } else {
                    MoveError::MovesGlobal { name }
                };
                self.report(kind, place.root_span);
                return;
            }
            Root::Var(var) => *var,
        };
        self.refuse_spent(var, place.root_span);
        let name = self.var_name(var);
        if place.through_reference {
            let named = self.moved_type(moved.type_id);
            self.report(MoveError::MoveOutOfReference { moved: named }, moved.span);
            return;
        }
        if self.guard_bindings.contains(&var) {
            self.report(MoveError::GuardMove { name }, place.root_span);
            return;
        }
        if var.frame != self.frame {
            self.report(MoveError::CapturedMove { name }, place.root_span);
            return;
        }
        if self.refuse_moved(var, place) {
            return;
        }
        if self.drop_self == Some(var)
            && place.fields.is_empty()
            && !self.decomposed.contains(&node(moved))
        {
            let type_name = self.type_name(moved.type_id);
            self.report(MoveError::DropSelfMove { type_name }, place.root_span);
            return;
        }
        if !moved.marks().forwarded {
            self.refuse_move_out_of_drop(moved);
        }
        // What the source gives a binding the compiler minted was judged where
        // that binding took it.
        if unwritten && !is_compiler_minted(&name) {
            let mut place_text = name;
            for (&holder, &field) in place.holders.iter().zip(&place.fields) {
                place_text.push('.');
                place_text.push_str(&self.types().field_name(holder, field));
            }
            self.report(MoveError::UnwrittenMove { place: place_text }, moved.span);
        }
        let moved_at = place.root_span;
        self.flow
            .moved
            .entry((var, place.fields.clone()))
            .or_default()
            .push(moved_at);
        for (closure, lent) in &self.shared.closures {
            if lent.contains(&var) {
                let spent = SpentLend {
                    lent: var,
                    moved_at,
                };
                self.flow.spent.entry(*closure).or_insert(spent);
            }
        }
    }

    /// Refuse a move of the field `moved` names out of a holder whose type
    /// implements `Drop`, at any depth. The `self` of a `Drop::drop` body is the
    /// one holder a field may leave: what `drop` leaves behind drops field by
    /// field.
    fn refuse_move_out_of_drop(&mut self, moved: &'t TirExpr) {
        let mut at = moved;
        while let TirExprKind::FieldAccess { expr: base, .. } = &at.kind {
            let holder = if base.marks().capture_box {
                &**base
            } else {
                past_deref(base)
            };
            if !self.is_drop_self(holder) && self.type_implements_drop(holder.type_id) {
                let type_name = self.type_name(holder.type_id);
                self.report(MoveError::DropPartialMove { type_name }, at.span);
            }
            at = holder;
        }
    }

    fn is_drop_self(&self, expr: &'t TirExpr) -> bool {
        self.drop_self.is_some_and(|this| {
            self.place_of(expr)
                .is_some_and(|place| place.fields.is_empty() && place.root == Root::Var(this))
        })
    }

    /// Whether `ty`, or the type a newtype over it represents, implements
    /// `Drop`: a newtype inherits its base's.
    fn type_implements_drop(&self, ty: TypeId) -> bool {
        let types = self.types();
        let head = types.representation_head(ty);
        types
            .nominal_def(head)
            .is_some_and(|def| self.shared.drops.implements(self.sem(), def))
    }

    /// Refuse a by-value `pattern` that moves an affine part out of a value
    /// whose type implements `Drop`, at any depth, as
    /// [`Self::refuse_move_out_of_drop`] refuses the field move. `own_self`:
    /// the pattern takes apart the `self` of a `Drop::drop` body, which may
    /// still give up its own fields.
    fn refuse_destructured_drop(&mut self, pattern: &'t TirPattern, own_self: bool) {
        match pattern {
            TirPattern::Struct {
                struct_type,
                fields,
                span,
                ..
            } => {
                if !fields.is_empty()
                    && !own_self
                    && fields.iter().any(|field| self.binds_affine(&field.pattern))
                {
                    self.refuse_destructured_part(*struct_type, *span);
                }
                for field in fields {
                    self.refuse_destructured_drop(&field.pattern, false);
                }
            }
            TirPattern::Variant {
                enum_type,
                bindings,
                span,
                ..
            } => {
                if !own_self && bindings.iter().any(|binding| self.binds_affine(binding)) {
                    self.refuse_destructured_part(*enum_type, *span);
                }
                for binding in bindings {
                    self.refuse_destructured_drop(binding, false);
                }
            }
            TirPattern::Tuple(elements, _) => {
                for element in elements {
                    self.refuse_destructured_drop(element, false);
                }
            }
            TirPattern::Or(alternatives) => {
                for alternative in alternatives {
                    self.refuse_destructured_drop(alternative, own_self);
                }
            }
            TirPattern::Wildcard
            | TirPattern::Binding { .. }
            | TirPattern::Literal(_)
            | TirPattern::Enum { .. }
            | TirPattern::ConstantValue { .. }
            | TirPattern::Range { .. }
            | TirPattern::Narrow { .. }
            | TirPattern::PerInstance { .. } => {}
        }
    }

    /// Refuse the part a pattern at `span` moves out of `ty`, where that type
    /// implements `Drop`.
    fn refuse_destructured_part(&mut self, ty: TypeId, span: Span) {
        if self.type_implements_drop(ty) {
            let type_name = self.type_name(ty);
            self.report(MoveError::DropPartialMove { type_name }, span);
        }
    }

    /// Whether `pattern` binds an affine value by value.
    fn binds_affine(&self, pattern: &TirPattern) -> bool {
        let mut affine = false;
        for_each_binding(pattern, &mut |_, ty| affine |= self.is_affine(ty));
        affine
    }

    /// An assignment to `place` refills the moves inside it.
    fn assign_place(&mut self, place: &Place) {
        let Root::Var(var) = place.root else {
            return;
        };
        self.flow.moved.retain(|(moved, moved_path), _| {
            *moved != var
                || moved_path.len() < place.fields.len()
                || !paths_overlap(moved_path, &place.fields)
        });
    }

    // ---- expressions ------------------------------------------------------

    /// Walk `expr`, unless it is [`unjudged`].
    fn walk(&mut self, expr: &'t TirExpr) {
        if unjudged(expr) {
            return;
        }
        if let Some(place) = self.place_of(expr) {
            self.read(&place);
            return;
        }
        match &expr.kind {
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::FuncRef { .. }
            | TirExprKind::EnumConstruct { .. } => {}
            TirExprKind::Local { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::GlobalVarGet { .. } => unreachable!("a place is read above"),
            TirExprKind::Move { expr: moved } => self.take(moved, expr),
            TirExprKind::Binary { left, right, .. }
            | TirExprKind::Index {
                expr: left,
                index: right,
            } => {
                self.walk(left);
                self.walk(right);
            }
            TirExprKind::Assign { target, value } => {
                self.walk(value);
                match self.place_of(target) {
                    Some(place) => {
                        if let Root::Var(var) = place.root
                            && self.moved_overlap(var, &place.fields).is_some()
                        {
                            expr.mark(|marks| marks.refills = true);
                        }
                        self.assign_place(&place);
                    }
                    None => self.walk(target),
                }
            }
            TirExprKind::GlobalVarSet { value: operand, .. }
            | TirExprKind::Unary { expr: operand, .. }
            | TirExprKind::Convert { expr: operand, .. }
            | TirExprKind::Reinterpret { expr: operand }
            | TirExprKind::Widen { value: operand }
            | TirExprKind::ListViewOf { value: operand, .. }
            | TirExprKind::TupleSpread { expr: operand }
            | TirExprKind::TupleZip { expr: operand }
            | TirExprKind::TupleLen { expr: operand }
            | TirExprKind::VariantTag { expr: operand }
            | TirExprKind::VariantTest { expr: operand, .. }
            | TirExprKind::VariantPayload { expr: operand, .. }
            | TirExprKind::FieldAccess { expr: operand, .. }
            | TirExprKind::TypePackExpansion {
                call_expr: operand, ..
            } => self.walk(operand),
            TirExprKind::Call { args, .. } => {
                for arg in args {
                    self.walk(&arg.expr);
                }
            }
            TirExprKind::CmRawCall { args, .. } => {
                for arg in args {
                    self.walk(arg);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.walk(callee);
                for arg in args {
                    self.walk(arg);
                }
            }
            TirExprKind::Block(block) => {
                self.visit_block(block);
            }
            TirExprKind::LabeledBlock { label, block, .. } => {
                self.visit_labeled_block(label, block);
            }
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                self.visit_if(condition, then_branch, else_branch.as_deref());
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                self.visit_match(scrutinee, arms);
            }
            TirExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } => {
                if self.type_implements_drop(*struct_type)
                    && let Some(forwarded) = fields
                        .iter()
                        .find(|field| field.value.unmoved().marks().forwarded)
                {
                    let base = forwarded_base(&forwarded.value);
                    let type_name = self.type_name(*struct_type);
                    self.report(MoveError::DropSpread { type_name }, base.span);
                }
                for field in fields {
                    self.walk(&field.value);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    self.walk(element);
                }
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                binding_local,
                destructure,
                body,
                ..
            } => {
                self.walk(iterable);
                self.bind_var(self.own_var(*binding_local));
                for stmt in destructure {
                    self.visit_stmt(stmt);
                }
                self.walk(body);
            }
            TirExprKind::Closure {
                params,
                body,
                captures,
                body_locals,
                ..
            } => self.visit_closure(params, body, captures, body_locals),
            TirExprKind::VariantConstruct { payload, .. } => {
                if let Some(payload) = payload {
                    self.walk(payload);
                }
            }
            TirExprKind::WithHandler { bindings, body, .. } => {
                // A bundle's bindings share the one handler value it evaluates.
                let mut bundles = IndexSet::default();
                for binding in bindings {
                    if binding
                        .bundle_group
                        .is_none_or(|group| bundles.insert(group))
                    {
                        self.walk(&binding.handler);
                    }
                }
                self.visit_block(body);
            }
            TirExprKind::ContextSlot { .. } | TirExprKind::WithContext { .. } => {
                unreachable!("effect dispatch mints a context after the move check")
            }
        }
    }

    /// The binding each of `captures`, a closure's written in this frame, is.
    fn captured(&self, captures: &[TirCapture]) -> Vec<Var> {
        captures
            .iter()
            .map(|capture| match capture.source {
                CaptureSource::Local(index) => self.local_var(index),
                CaptureSource::Capture(slot) => self.frame().captures[slot as usize],
            })
            .collect()
    }

    /// A closure body is a body of its own, which owns nothing it captures: it
    /// sees what the frame moved before it, and moves only its own locals.
    fn visit_closure(
        &mut self,
        params: &'t [TirLocal],
        body: &'t TirExpr,
        captures: &'t [TirCapture],
        body_locals: &'t [TirLocal],
    ) {
        let captures = self.captured(captures);
        let frame = self.shared.frames.len() as u32;
        self.shared.frames.push(Frame {
            locals: params,
            more: body_locals,
            captures,
        });
        self.sub_walker(frame).walk(body);
    }

    /// The bindings lent to the closure `value` is, past the block that boxes
    /// what it writes, or names: those it writes, and each affine one. None
    /// where it is no closure.
    fn lent_to(&self, value: &TirExpr) -> IndexSet<Var> {
        let mut value = value;
        while let TirExprKind::Block(block) = &value.kind
            && let Some(TirStmtKind::Expr(tail)) = block.stmts.last().map(|stmt| &stmt.kind)
        {
            value = tail;
        }
        let captures = match &value.kind {
            TirExprKind::Closure { captures, .. } => captures,
            TirExprKind::Local { index, .. } => {
                let named = self.shared.closures.get(&self.local_var(*index));
                return named.cloned().unwrap_or_default();
            }
            _ => return IndexSet::default(),
        };
        let mut lent = IndexSet::default();
        for (capture, var) in captures.iter().zip(self.captured(captures)) {
            let written = capture
                .source
                .local()
                .is_some_and(|index| self.shared.boxes.contains_key(&self.own_var(index)));
            if written || self.holds_affine(var) {
                lent.insert(var);
            }
            lent.extend(self.shared.closures.get(&var).into_iter().flatten());
        }
        lent
    }

    /// Refuse `value`, the `&` a default of a parameter yields, where it lends
    /// an affine temporary: the default's holder drops it as it returns.
    fn refuse_default_lend(&mut self, value: &'t TirExpr) {
        let mut lent = vec![value];
        while let Some(at) = lent.pop() {
            let at = past_reinterprets(at);
            if let Some(value) = self.operand_kept(at) {
                lent.push(value);
                continue;
            }
            if self.place_of(at).is_some() {
                continue;
            }
            if let Some(from) = lent_from(at, self.types()) {
                lent.extend(from);
            } else if let TirExprKind::ListViewOf { value, .. } = &at.kind {
                lent.push(value);
            } else if let Some((_, base)) = step(at) {
                lent.push(base);
            } else if self.is_affine(at.type_id) {
                self.report(MoveError::DefaultLendsTemporary, at.span);
            }
        }
    }

    // ---- statements -------------------------------------------------------

    fn visit_block(&mut self, block: &'t TirBlock) -> bool {
        let stmts: Vec<&TirStmt> = block.stmts.iter().collect();
        self.visit_stmts(&stmts)
    }

    /// Walks `stmts` in order, answering whether control never reaches past
    /// them.
    fn visit_stmts(&mut self, stmts: &[&'t TirStmt]) -> bool {
        let mut rest = stmts.iter();
        let diverged = rest.any(|stmt| self.visit_stmt(stmt));
        if diverged {
            self.visit_unreachable(|dead| {
                for stmt in rest {
                    dead.visit_stmt(stmt);
                }
            });
        }
        diverged
    }

    /// Checks code no path reaches, from the state where the path left. What it
    /// does reaches nothing: `walk` runs a walker of its own, which reports
    /// into the shared state and is dropped, and its jumps land nowhere.
    fn visit_unreachable(&mut self, walk: impl FnOnce(&mut Walker<'t, '_>)) {
        let frame = self.frame;
        walk(&mut self.sub_walker(frame));
    }

    /// Walks `stmt`, answering whether control never reaches past it.
    fn visit_stmt(&mut self, stmt: &'t TirStmt) -> bool {
        self.walk_stmt(stmt) || tir_stmt_always_exits(self.types(), stmt)
    }

    /// Answers the divergence of the paths `stmt` chooses between.
    fn walk_stmt(&mut self, stmt: &'t TirStmt) -> bool {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index, value, ..
            } => {
                let var = self.own_var(*local_index);
                if let Some(value) = value {
                    // The `&mut` making the box; a read through one is a
                    // dereference carrying the same mark.
                    if value.marks().capture_box
                        && let Some(place) = borrowed(value)
                    {
                        let Some(place) = self.place_of(place) else {
                            unreachable!("a capture box borrows a binding")
                        };
                        let Root::Var(boxed) = place.root else {
                            unreachable!("a capture box borrows a binding")
                        };
                        // The closure is lent the binding, which a moved one
                        // cannot be.
                        self.read(&place);
                        self.shared.boxes.insert(var, boxed);
                        return false;
                    }
                    if value.marks().operand && !unjudged(value) {
                        self.shared.operands.insert(var, value);
                    }
                    self.walk(value);
                    let lent = self.lent_to(value);
                    if !lent.is_empty() {
                        self.shared.closures.insert(var, lent);
                    }
                }
                self.bind_var(var);
                false
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                self.note_decomposed(value, [&**pattern]);
                self.walk(value);
                let own_self = self.is_drop_self(value.unmoved());
                self.refuse_destructured_drop(pattern, own_self);
                self.bind_pattern(pattern);
                false
            }
            TirStmtKind::Expr(value)
            | TirStmtKind::TaskReturn { value }
            | TirStmtKind::Yield { value, .. } => {
                self.walk(value);
                false
            }
            TirStmtKind::Return { value } => {
                if let Some(value) = value {
                    self.walk(value);
                    // Any other body yields a place it lends.
                    if self.types().is_reference(value.type_id) {
                        self.refuse_default_lend(value);
                    }
                }
                true
            }
            TirStmtKind::WalkLoop { call, lent, body } => {
                self.walk(call);
                self.visit_loop(body, Some(self.own_var(*lent)))
            }
            TirStmtKind::LeaveWalk { .. } => unreachable!("drops are elaborated after this"),
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.visit_if(condition, then_block, else_block.as_deref()),
            TirStmtKind::Loop { body } => self.visit_loop(body, None),
            TirStmtKind::VariadicForOf {
                iterable,
                binding_local,
                body,
                ..
            } => {
                self.walk(iterable);
                self.visit_loop(body, Some(self.own_var(*binding_local)))
            }
            TirStmtKind::Break { label, value } => {
                if let Some(value) = value {
                    self.walk(value);
                }
                let flow = self.flow.clone();
                let target = match label {
                    Some(label) => self
                        .labels
                        .iter_mut()
                        .rfind(|(name, _)| name == label)
                        .map(|(_, broken)| broken),
                    None => self.loops.last_mut().map(|jumps| &mut jumps.breaks),
                };
                if let Some(target) = target {
                    reach(target, flow);
                }
                true
            }
            TirStmtKind::Continue => {
                let flow = self.flow.clone();
                if let Some(jumps) = self.loops.last_mut() {
                    reach(&mut jumps.continues, flow);
                }
                true
            }
            TirStmtKind::LabeledBlock { label, block } => self.visit_labeled_block(label, block),
        }
    }

    /// A loop as at most two iterations. The second starts where the loop
    /// entered or the first left, and its reports replace the first's. Two
    /// suffice: an iteration's effect on what is moved is the same from any
    /// start, so a third adds nothing the second did not see. A first
    /// iteration that leaves the state it entered with, apart from what it
    /// knows of the bindings it bound, is the second already. Walking every
    /// level of a nest twice would cost two to the power of its depth. A loop
    /// ends where each `break` lands; one walking a tuple's elements, `head`,
    /// also where its last element leaves it, or with none.
    fn visit_loop(&mut self, body: &'t TirBlock, head: Option<Var>) -> bool {
        let entry = self.flow.clone();
        self.loops.push(LoopJumps::default());
        let reported = self.shared.out.len();
        let bound_from = self.bound.len();
        self.visit_iteration(body, head);
        self.flow.merge(entry.clone());
        let rebound: IndexSet<Var> = self.bound[bound_from..].iter().copied().collect();
        if !self.flow.settled(&entry, &rebound) {
            self.shared.out.truncate(reported);
            self.visit_iteration(body, head);
        }
        let jumps = self.loops.pop().expect("pushed above");
        let end = head.is_some().then(|| {
            let mut ended = std::mem::take(&mut self.flow);
            ended.merge(entry);
            ended
        });
        self.continue_from(end, jumps.breaks)
    }

    /// The iteration's end is reached by a body that does not diverge and by
    /// each `continue`; one reached by neither leaves the next iteration the
    /// state this one began with.
    fn visit_iteration(&mut self, body: &'t TirBlock, head: Option<Var>) {
        let start = self.flow.clone();
        if let Some(binding) = head {
            self.bind_var(binding);
        }
        let diverged = self.visit_block(body);
        let jumps = self.loops.last_mut().expect("the loop pushed its jumps");
        let mut end = (!diverged).then(|| self.flow.clone());
        if let Some(continued) = jumps.continues.take() {
            reach(&mut end, continued);
        }
        self.flow = end.unwrap_or(start);
    }

    /// A labeled block ends where its body does and where each `break` naming
    /// it lands.
    fn visit_labeled_block(&mut self, label: &'t str, block: &'t TirBlock) -> bool {
        self.labels.push((label, None));
        let diverged = self.visit_block(block);
        let (_, broken) = self.labels.pop().expect("pushed above");
        let end = (!diverged).then(|| std::mem::take(&mut self.flow));
        self.continue_from(end, broken)
    }

    /// Continues from where the construct falls through, `end`, joined with
    /// where its `break`s land. Answers whether neither is reached.
    fn continue_from(&mut self, mut end: Option<Flow>, broken: Option<Flow>) -> bool {
        if let Some(broken) = broken {
            reach(&mut end, broken);
        }
        match end {
            Some(end) => {
                self.flow = end;
                false
            }
            None => true,
        }
    }

    /// The binding `var` holds a new value, not moved, or a closure made anew.
    fn bind_var(&mut self, var: Var) {
        self.flow.moved.retain(|(moved, _), _| *moved != var);
        self.flow.spent.shift_remove(&var);
        self.bound.push(var);
    }

    /// The bindings `pattern` makes, each bound afresh.
    fn bind_pattern(&mut self, pattern: &TirPattern) {
        for_each_binding(pattern, &mut |index, _| self.bind_var(self.own_var(index)));
    }

    fn visit_if(
        &mut self,
        condition: &'t TirExpr,
        then_block: &'t TirBlock,
        else_block: Option<&'t TirBlock>,
    ) -> bool {
        self.walk(condition);
        let before = self.flow.clone();
        let then_div = self.visit_block(then_block);
        let then_flow = std::mem::replace(&mut self.flow, before);
        let else_div = else_block.is_some_and(|block| self.visit_block(block));
        match (then_div, else_div) {
            (false, false) => self.flow.merge(then_flow),
            (false, true) => self.flow = then_flow,
            (true, _) => {}
        }
        then_div && else_div
    }

    /// Note `value` as decomposed where none of `patterns` keeps it whole.
    fn note_decomposed<'p>(
        &mut self,
        value: &'t TirExpr,
        patterns: impl IntoIterator<Item = &'p TirPattern>,
    ) {
        if !patterns.into_iter().any(keeps_whole) {
            self.decomposed.insert(node(value.unmoved()));
        }
    }

    /// A `match`, whose arms the scrutinee enters taken, but for one a
    /// refutable `let` takes where its pattern fails: that leaves the
    /// scrutinee with its owner.
    fn visit_match(&mut self, scrutinee: &'t TirExpr, arms: &'t [TirMatchArm]) -> bool {
        self.note_decomposed(scrutinee, arms.iter().map(|arm| &arm.pattern));
        let before = self.flow.clone();
        self.walk(scrutinee);
        let taken = std::mem::take(&mut self.flow);
        let kept = match &scrutinee.kind {
            TirExprKind::Move { expr: place } if arms.iter().any(|arm| !arm.consumes) => {
                self.flow = before;
                self.suppress += 1;
                self.walk(place);
                self.suppress -= 1;
                std::mem::take(&mut self.flow)
            }
            _ => taken.clone(),
        };
        let mut merged: Option<Flow> = None;
        let own_self = self.is_drop_self(scrutinee.unmoved());
        // Where the guards walked so far failed.
        let mut failed: Option<Flow> = None;
        for arm in arms {
            self.flow
                .clone_from(if arm.consumes { &taken } else { &kept });
            if let Some(failed) = &failed {
                self.flow.merge(failed.clone());
            }
            self.refuse_destructured_drop(&arm.pattern, own_self);
            self.bind_pattern(&arm.pattern);
            if let Some(guard) = &arm.guard {
                self.lending_bindings(&arm.pattern, |walker| walker.walk(guard));
                reach(&mut failed, self.flow.clone());
            }
            let diverged = if arm.body.marks().guard {
                self.lending_bindings(&arm.pattern, |walker| walker.visit_expr_diverges(&arm.body))
            } else {
                self.visit_expr_diverges(&arm.body)
            };
            if !diverged {
                reach(&mut merged, std::mem::take(&mut self.flow));
            }
        }
        // Code past a match no arm leaves sees the scrutinee taken.
        let diverged = merged.is_none();
        self.flow = merged.unwrap_or(taken);
        diverged
    }

    /// Walk a guard of `pattern`'s arm, which what the pattern binds is lent to.
    fn lending_bindings<R>(
        &mut self,
        pattern: &TirPattern,
        walk: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let saved = self.guard_bindings.clone();
        for_each_binding(pattern, &mut |index, _| {
            self.guard_bindings.insert(self.own_var(index));
        });
        let walked = walk(self);
        self.guard_bindings = saved;
        walked
    }

    fn visit_expr_diverges(&mut self, expr: &'t TirExpr) -> bool {
        match &expr.kind {
            TirExprKind::Block(block) => self.visit_block(block),
            TirExprKind::LabeledBlock { label, block, .. } => {
                self.visit_labeled_block(label, block)
            }
            _ => {
                self.walk(expr);
                tir_expr_always_exits(self.types(), expr)
            }
        }
    }
}

/// Whether the body leaves `expr` unjudged: a value an assert's report quotes.
fn unjudged(expr: &TirExpr) -> bool {
    expr.unmoved().marks().reported
}

/// The base a field a functional update forwards is read from.
fn forwarded_base(forwarded: &TirExpr) -> &TirExpr {
    let TirExprKind::FieldAccess { expr: base, .. } = &forwarded.unmoved().kind else {
        unreachable!("a forwarded field is read off its base")
    };
    past_deref(base)
}

/// Whether a value `pattern` matches stays whole: bound to one name, or dropped
/// at once by `_`. A destructuring pattern takes it apart field by field.
fn keeps_whole(pattern: &TirPattern) -> bool {
    match pattern {
        TirPattern::Binding { .. } | TirPattern::Narrow { .. } | TirPattern::Wildcard => true,
        TirPattern::Or(alternatives) => alternatives.iter().any(keeps_whole),
        TirPattern::Tuple(..)
        | TirPattern::Variant { .. }
        | TirPattern::Struct { .. }
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::ConstantValue { .. }
        | TirPattern::Range { .. }
        | TirPattern::PerInstance { .. } => false,
    }
}

/// Whether one field path holds the other: they agree as far as the shorter
/// one goes.
fn paths_overlap(moved: &[u32], read: &[u32]) -> bool {
    moved.iter().zip(read).all(|(m, r)| m == r)
}
