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
use crate::semantics::{ParamDestination, Semantics};
use crate::tir::{
    CaptureSource, FunctionKind, TirBlock, TirCapture, TirExpr, TirExprKind, TirFunction, TirLocal,
    TirMatchArm, TirModule, TirPattern, TirStmt, TirStmtKind, TirUnaryOp, TypeId, for_each_binding,
};
use crate::tir_ownership::held_elsewhere;
use crate::tir_place::{Step, borrowed, past_deref, step};
use crate::token::Span;
use crate::type_table::TypeTable;

use super::{AffineMoveError, Drops, Gone, MoveError};

/// The errors of every body reify made outside the snapshot modules, emitted
/// or not.
pub(super) fn check_bodies(sem: &Semantics, drops: &Drops) -> Vec<AffineMoveError> {
    let mut out = Vec::new();
    judged_bodies(sem, |module, function, twin, judged| {
        check_function(sem, drops, module, function, twin, judged, &mut out);
    });
    refuse_self_copied_out(sem, &mut out);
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
    mut judge: impl FnMut(&TirModule, &TirFunction, Option<&TirFunction>, Judged),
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
            if let Some(judged) = judged(&function, module, &trait_defaults) {
                let twin = twins
                    .get(&unchecked_twin_name(&function.name))
                    .map(|twin| twin.borrow());
                judge(module, &function, twin.as_deref(), judged);
            }
        }
    }
}

/// Refuse each by-value `self` a call reads out of a `&mut` to a copyable
/// value: the call would act on a copy, where the `&mut` names the value.
fn refuse_self_copied_out(sem: &Semantics, out: &mut Vec<AffineMoveError>) {
    for id in sem.iter_method_dispatch() {
        let Some(module) = sem.module_of_id(id) else {
            continue;
        };
        if sem.snapshot_modules.contains(module) {
            continue;
        }
        let Some(copied) = sem
            .method_dispatches_at(id)
            .find_map(|dispatch| dispatch.self_copied_out.as_ref())
        else {
            continue;
        };
        out.push(AffineMoveError {
            kind: MoveError::SelfCopiedOutOfMutReference {
                method: copied.method.clone(),
                receiver: sem.types.name(copied.receiver),
            },
            span: copied.at,
            module: module.source_path(),
            note: None,
        });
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
                Some(DestructuringFallback::ReferenceReadable) | None => return None,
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

/// A body the check judges, of the declaration it names: a function's, a
/// trait's default, a default's holder, or a test's or a global initializer's
/// (`None`).
#[derive(Clone, Copy)]
pub(crate) struct Judged(Option<DefId>);

/// How the check judges `function`, if it does: an impl's replay of a
/// trait's default body, an `unchecked` twin and what the compiler made are
/// copies of what it judges elsewhere.
fn judged(
    function: &TirFunction,
    module: &TirModule,
    trait_defaults: &IndexSet<DefId>,
) -> Option<Judged> {
    match function.kind {
        FunctionKind::Regular => match function.def_id {
            Some(def) => (!trait_defaults.contains(&def)).then_some(Judged(Some(def))),
            None => (global_init_target(&function.name).is_some()
                || (module.tests.iter()).any(|test| test.function_name == function.name))
            .then_some(Judged(None)),
        },
        FunctionKind::TraitDefault { of } | FunctionKind::DefaultHolder { of, .. } => {
            Some(Judged(Some(of)))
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
    judged: Judged,
    out: &mut Vec<AffineMoveError>,
) {
    let Some(body) = &function.body else {
        return;
    };
    let Judged(declaration) = judged;
    let affine_params = match declaration {
        Some(def) => {
            let Some(params) = sem.affine_params(sem.types.defs().ast_id(def)) else {
                assert!(
                    !sem.is_complete(),
                    "complete semantics walk every declaration reify reaches"
                );
                return;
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
        regions_opened: 0,
        walked_in: IndexMap::default(),
        events: 0,
        frames: vec![Frame {
            locals: &function.locals,
            more: &[],
            captures: Vec::new(),
        }],
        boxes: IndexMap::default(),
        operands: IndexMap::default(),
        built_tuples: IndexMap::default(),
    };
    let drop_self = drop_self(sem, function);
    let mut walker = Walker::new(&mut shared, affine_params, drop_self, 0);
    let outside = walker.mut_ref_params(function.params.iter().map(|p| p.local_index));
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
    walker.in_scope(|walker| walker.visit_stmts(&stmts));
    walker.refuse_escapes(&outside);
    out.append(&mut shared.out);
}

/// The `self` of a `Drop::drop` body, taken by value.
fn drop_self(sem: &Semantics, function: &TirFunction) -> Option<Var> {
    let implements_drop =
        sem.types.implemented_item(function.method_info.as_ref()?) == Some(CompilerItem::Drop);
    let receiver = function.params.first()?;
    (implements_drop && receiver.is_self() && !sem.types.is_spelled_reference(receiver.type_id))
        .then_some(Var::Local {
            frame: 0,
            index: receiver.local_index,
        })
}

/// A binding the check follows.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Var {
    /// A local of a frame: the body's, numbered 0, or a closure's.
    Local { frame: u32, index: u32 },
    /// A temporary, by its node.
    Temporary(usize),
}

/// The address `node` is identified by while the walk holds the body.
fn node<T>(node: &T) -> usize {
    ptr::from_ref(node).addr()
}

/// A place a body reads: a binding or a global, and the field path into it.
struct Place<'t> {
    root: Root,
    /// Where the root is read.
    root_span: Span,
    fields: Vec<u32>,
    /// How a message names each of `fields`.
    field_names: Vec<&'t str>,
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
    /// The binding each capture slot reads, and its name.
    captures: Vec<(Var, String)>,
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
    /// The regions opened so far, which number the next.
    regions_opened: u32,
    /// Where each affine temporary was last walked, by its node.
    walked_in: IndexMap<usize, WalkedIn>,
    /// The events so far, which number the next.
    events: u32,
    /// Each frame entered, by its number.
    frames: Vec<Frame<'t>>,
    /// The binding each `&mut` a closure holds a mutable capture through
    /// reads, by the binding holding the `&mut`.
    boxes: IndexMap<Var, Var>,
    /// The value each binding reify made for an operand holds.
    operands: IndexMap<Var, &'t TirExpr>,
    /// What each element of the tuple an immutable binding was bound to as it
    /// was built referred into there, in the frame that bound it.
    built_tuples: IndexMap<Var, Vec<Owners>>,
}

/// The innermost owner open where a temporary was walked.
#[derive(Clone, Copy)]
struct WalkedIn {
    /// A statement or a loop iteration.
    statement: Option<Region>,
    /// The scope holding that statement, where a `let` keeps a borrow.
    scope: Option<Region>,
}

/// Each moved place, a binding and a field path into it, with its moves on the
/// paths that reach here.
type Moves = IndexMap<(Var, Vec<u32>), Vec<Event>>;

/// A local a reference reaches into: the binding, the field path into it, and
/// which binding of it, since a loop binds its locals afresh each iteration. A
/// temporary is one too: its node, its instance the region it lives as long as.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Owner {
    var: Var,
    path: Vec<u32>,
    instance: u32,
}

#[derive(Clone, PartialEq)]
struct OwnerSite {
    /// How a message names the owner.
    name: String,
    /// The region a temporary lives as long as; `None` for a local.
    region: Option<Region>,
    /// Where the reference was taken.
    span: Span,
    /// Only an affine local moves, and only dropping one ends what a reference
    /// into it reads.
    affine: bool,
    /// Whether the value may write through to the local: a `&mut`, or a
    /// closure.
    writes: bool,
    /// Why the object the value names left the local, once an assignment
    /// refilled or replaced the place holding it.
    gone: Option<Gone>,
    /// The events a join merged in from paths other than the ones the value
    /// came by, which never reached what it refers into.
    elsewhere: IndexSet<u32>,
}

impl OwnerSite {
    /// Whether a reference so taken can raise anything: a move or a drop ends
    /// only what reaches an affine local, and only a write through the value
    /// stores into one.
    fn matters(&self) -> bool {
        self.affine || self.writes
    }
}

<<<<<<< HEAD
||||||| 8137d8d67e6
/// A `&mut` use of a place: `via` is the binding it went through.
#[derive(Clone, PartialEq)]
struct Disturbance {
    via: Var,
    path: Vec<String>,
    at: Event,
}

=======
/// A `&mut` use of a place: `via` is the binding it went through.
#[derive(Clone, PartialEq)]
struct Disturbance {
    via: Var,
    path: Vec<u32>,
    at: Event,
}

>>>>>>> origin/main
/// What a value refers into.
type Owners = IndexMap<Owner, OwnerSite>;

/// `from` added to `into`. An owner both refer into is gone where either has
/// it gone, and past only the events both are past.
fn merge_owners(into: &mut Owners, from: Owners) {
    for (owner, site) in from {
        match into.entry(owner) {
            indexmap::map::Entry::Occupied(mut kept) => {
                let kept = kept.get_mut();
                kept.gone = kept.gone.or(site.gone);
                kept.elsewhere
                    .retain(|serial| site.elsewhere.contains(serial));
            }
            indexmap::map::Entry::Vacant(slot) => {
                slot.insert(site);
            }
        }
    }
}

/// What a body knows at a point of it.
#[derive(Clone, Default, PartialEq)]
struct Flow {
    moved: Moves,
    /// What each local holding a reference refers into.
    holders: IndexMap<Var, Owners>,
    /// What the value of each branch, labeled block and closure the paths
    /// formed refers into, by its node, until the statement holding it ends.
    formed: IndexMap<usize, Owners>,
}

impl Flow {
    /// The state where paths join: a place moved on any of them, and a
    /// reference held on any, past what only the paths that do not hold it did.
    fn merge(&mut self, mut from: Flow) {
        let holders = std::mem::take(&mut from.holders);
        let formed = std::mem::take(&mut from.formed);
        let mine = std::mem::take(&mut self.holders);
        self.holders = self.join_owner_maps(mine, &from, holders);
        let mine = std::mem::take(&mut self.formed);
        self.formed = self.join_owner_maps(mine, &from, formed);
        for (place, events) in from.moved {
            let kept = self.moved.entry(place).or_default();
            for event in events {
                if !kept.contains(&event) {
                    kept.push(event);
                }
            }
        }
    }

    /// The owner maps of this path, `mine`, and of `other`, `theirs`, joined.
    fn join_owner_maps<K: Copy + Eq + std::hash::Hash>(
        &self,
        mut mine: IndexMap<K, Owners>,
        other: &Flow,
        mut theirs: IndexMap<K, Owners>,
    ) -> IndexMap<K, Owners> {
        let keys: IndexSet<K> = mine.keys().chain(theirs.keys()).copied().collect();
        keys.into_iter()
            .map(|key| {
                let a = mine.shift_remove(&key).unwrap_or_default();
                let b = theirs.shift_remove(&key).unwrap_or_default();
                (key, join_owners(a, self, b, other))
            })
            .collect()
    }

    /// Whether this is `entry`, apart from the moves and holdings of
    /// `rebound`, which binding them again clears.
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
            && same(&self.holders, &entry.holders, |var| !rebound.contains(var))
            && self.formed == entry.formed
    }

    /// The serials of the moves of `var` here.
    fn events(&self, var: Var) -> IndexSet<u32> {
        self.moved
            .iter()
            .filter(|((moved, _), _)| *moved == var)
            .flat_map(|(_, events)| events.iter().map(|event| event.serial))
            .collect()
    }
}

/// What `a`, held on the path `a_flow`, and `b`, on `b_flow`, refer into where
/// the paths join. An event is past an owner where each path holding it did
/// not see it or already had it past.
fn join_owners(mut a: Owners, a_flow: &Flow, mut b: Owners, b_flow: &Flow) -> Owners {
    let past = |own: &Flow, other: &Flow, var: Var| -> IndexSet<u32> {
        other
            .events(var)
            .difference(&own.events(var))
            .copied()
            .collect()
    };
    let owners: IndexSet<Owner> = a.keys().chain(b.keys()).cloned().collect();
    owners
        .into_iter()
        .map(|owner| {
            let site = match (a.shift_remove(&owner), b.shift_remove(&owner)) {
                (Some(mut on_a), Some(on_b)) => {
                    let past_a: IndexSet<u32> = on_a
                        .elsewhere
                        .union(&past(a_flow, b_flow, owner.var))
                        .copied()
                        .collect();
                    let past_b: IndexSet<u32> = on_b
                        .elsewhere
                        .union(&past(b_flow, a_flow, owner.var))
                        .copied()
                        .collect();
                    on_a.elsewhere = past_a.intersection(&past_b).copied().collect();
                    on_a.gone = on_a.gone.or(on_b.gone);
                    on_a
                }
                (Some(mut on_a), None) => {
                    on_a.elsewhere.extend(past(a_flow, b_flow, owner.var));
                    on_a
                }
                (None, Some(mut on_b)) => {
                    on_b.elsewhere.extend(past(b_flow, a_flow, owner.var));
                    on_b
                }
                (None, None) => unreachable!("the owner came from one of the two"),
            };
            (owner, site)
        })
        .collect()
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
    /// Inside a closure body, each binding of an enclosing frame it names.
    captures: IndexMap<Var, String>,
    /// How many times each binding was bound.
    instances: IndexMap<Var, u32>,
    /// Each binding as it was bound, in order.
    bound: Vec<Var>,
    /// The instance of each local at the end of its scope.
    ended: IndexMap<Var, u32>,
    /// The bindings each open scope declares, innermost last.
    scopes: Vec<Vec<Var>>,
    /// The open statements, iterations and scopes, innermost last.
    regions: Vec<Region>,
    /// The open owners of temporaries, innermost last, each with the scope
    /// holding it: a statement of the source, or a loop's iteration. A
    /// statement a desugaring added owns none, unless nothing else is open.
    owners: Vec<(Region, Option<Region>)>,
    /// The first region of this body: one before it is the enclosing body's.
    own_regions_from: u32,
    /// The state each enclosing loop's `break`s and `continue`s carry to where
    /// they jump, innermost last.
    loops: Vec<LoopJumps>,
    /// Each enclosing labeled block, by its label and its block, with the
    /// state its `break`s carry to its end, innermost last.
    labels: Vec<(&'t str, usize, Option<Flow>)>,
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
            captures: IndexMap::default(),
            instances: IndexMap::default(),
            bound: Vec::new(),
            ended: IndexMap::default(),
            scopes: Vec::new(),
            regions: Vec::new(),
            owners: Vec::new(),
            own_regions_from: 0,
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
        inner.instances.clone_from(&self.instances);
        inner.ended.clone_from(&self.ended);
        inner.regions.clone_from(&self.regions);
        inner.own_regions_from = self.own_regions_from;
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

    /// The binding the local `index` of this frame is: the one a box of a
    /// mutable capture reads, for such a box.
    fn local_var(&self, index: u32) -> Var {
        let var = Var::Local {
            frame: self.frame,
            index,
        };
        self.shared.boxes.get(&var).copied().unwrap_or(var)
    }

    fn local(&self, var: Var) -> &'t TirLocal {
        let Var::Local { frame, index } = var else {
            unreachable!("only a local has a slot")
        };
        self.shared.frames[frame as usize].local(index)
    }

    fn var_name(&self, var: Var) -> String {
        self.local(var).name.clone()
    }

    fn local_type(&self, var: Var) -> Option<TypeId> {
        match var {
            Var::Local { .. } => Some(self.local(var).type_id),
            Var::Temporary(_) => None,
        }
    }

    /// The `&mut` parameters among `params`, which outlive the walk of the
    /// body or the defaults that read them.
    fn mut_ref_params(&self, params: impl Iterator<Item = u32>) -> Vec<(Var, String)> {
        params
            .map(|index| Var::Local {
                frame: self.frame,
                index,
            })
            .filter(|&var| self.types().is_mut_ref(self.local(var).type_id))
            .map(|var| (var, self.var_name(var)))
            .collect()
    }

    /// Whether `var` is a binding of this frame rather than a capture.
    fn is_own_local(&self, var: Var) -> bool {
        match var {
            Var::Local { frame, .. } => frame == self.frame,
            Var::Temporary(_) => unreachable!("a temporary is no binding"),
        }
    }

    // ---- places -----------------------------------------------------------

    /// The place `expr` names, if it names one. A binding reify made for an
    /// operand it only reads is that operand's place.
    fn place_of(&self, expr: &'t TirExpr) -> Option<Place<'t>> {
        let whole = |root| Place {
            root,
            root_span: expr.span,
            fields: Vec::new(),
            field_names: Vec::new(),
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
                let (var, _) = &self.frame().captures[*index as usize];
                Some(whole(Root::Var(*var)))
            }
            TirExprKind::GlobalVarGet { name, .. } => Some(whole(Root::Global(name.clone()))),
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: boxed,
            } if expr.marks().capture_box => self.place_of(boxed),
            TirExprKind::FieldAccess {
                expr: base,
                field_index,
                field_name,
            } => {
                let (base, through) = match step(base) {
                    Some((Step::Deref, reference)) if !base.marks().capture_box => {
                        (reference, true)
                    }
                    _ => (&**base, false),
                };
                let mut place = self.place_of(base)?;
                place.fields.push(*field_index);
                place.field_names.push(field_name);
                place.through_reference |= through;
                Some(place)
            }
            _ => None,
        }
    }

    /// The value a binding reify made for an operand holds where it is a
    /// temporary, which a borrow of the binding borrows.
    fn operand_temporary(&self, expr: &TirExpr) -> Option<&'t TirExpr> {
        self.operand_kept(expr)
            .filter(|value| self.place_of(value).is_none())
    }

    /// The value a binding reify made for an operand holds where the binding
    /// did not take it: a temporary, or a `&mut` it reborrowed.
    fn operand_kept(&self, expr: &TirExpr) -> Option<&'t TirExpr> {
        let TirExprKind::Local { index, .. } = &expr.kind else {
            return None;
        };
        let value = *self.shared.operands.get(&self.local_var(*index))?;
        (!matches!(value.kind, TirExprKind::Move { .. })).then_some(value)
    }

    /// The moved place overlapping `var.path`, if any: the place itself, one
    /// inside it, or one holding it.
    fn moved_overlap(&self, var: Var, path: &[u32]) -> Option<Span> {
        self.moves_overlapping(var, path)
            .next()
            .map(|event| event.span)
    }

    /// Each move of a place of `var` overlapping `path`.
    fn moves_overlapping<'a>(
        &'a self,
        var: Var,
        path: &'a [u32],
    ) -> impl Iterator<Item = Event> + 'a {
        self.flow
            .moved
            .iter()
            .filter(move |((moved, moved_path), _)| {
                *moved == var && paths_overlap(moved_path, path)
            })
            .flat_map(|(_, events)| events.iter().copied())
    }

    /// A move or a `&mut` use at `span`, happening now.
    fn event(&mut self, span: Span) -> Event {
        let serial = self.shared.events;
        self.shared.events += 1;
        Event { span, serial }
    }

    fn read(&mut self, place: &Place<'_>) {
        let Root::Var(var) = place.root else {
            return;
        };
        self.local_use(var, place);
        self.refuse_moved(var, place);
    }

    /// Refuse a use of `place` under `var` after a move of a place overlapping
    /// it, answering whether there was one.
    fn refuse_moved(&mut self, var: Var, place: &Place<'_>) -> bool {
        let Some(moved_at) = self.moved_overlap(var, &place.fields) else {
            return false;
        };
        let value = self.named_value(var);
        self.report(MoveError::UseAfterMove { value, moved_at }, place.root_span);
        true
    }

    /// `var` as a message names the value it held.
    fn named_value(&self, var: Var) -> String {
        let name = self.var_name(var);
        if self.local_type(var).is_some_and(|ty| self.is_affine(ty)) {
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

    /// Note `var`, the root of `place`, as a capture where it is one, and
    /// check what it holds at `place` is live.
    fn local_use(&mut self, var: Var, place: &Place<'_>) {
        self.note_capture(var);
        self.refuse_dangling(var, place);
    }

    fn note_capture(&mut self, var: Var) {
        if !self.is_own_local(var) {
            let name = self.var_name(var);
            self.captures.insert(var, name);
        }
    }

    /// Refuse a read of `holder` at `place` once a local it refers into there
    /// moved or dropped.
    fn refuse_dangling(&mut self, holder: Var, place: &Place<'_>) {
        // A binding the compiler minted hands on the value it holds, which was
        // judged where it formed.
        if is_compiler_minted(&self.local(holder).name) {
            return;
        }
        let Some(owners) = self.flow.holders.get(&holder) else {
            return;
        };
        let span = place.root_span;
        let gone = self
            .element_held(holder, place, owners)
            .iter()
            .find_map(|(owner, site)| self.site_gone(owner, site));
        if let Some((owner, gone)) = gone {
            let holder = format!("`{}`", self.var_name(holder));
            self.report(
                MoveError::DanglingReference {
                    holder,
                    owner,
                    gone,
                },
                span,
            );
        }
    }

    /// Refuse the value the block form `expr`, a `construct`, ends with once
    /// what it refers into moved or dropped. Nothing holds the value, so its use
    /// is the read.
    fn refuse_dangling_value(&mut self, expr: &'t TirExpr, construct: &str) {
        let gone = self
            .owners_of(expr)
            .iter()
            .find_map(|(owner, site)| self.site_gone(owner, site));
        if let Some((owner, gone)) = gone {
            self.report(
                MoveError::DanglingReference {
                    holder: format!("the value of this {construct}"),
                    owner,
                    gone,
                },
                expr.span,
            );
        }
    }

    /// The affine owner's name, and why it no longer holds what a value reads
    /// through it, if it does not.
    fn site_gone(&self, owner: &Owner, site: &OwnerSite) -> Option<(String, Gone)> {
        if !site.affine {
            return None;
        }
        let gone = site.gone.or_else(|| match site.region {
            Some(region) => self.temporary_gone(region),
            None => self.owner_gone(owner, &site.elsewhere),
        })?;
        Some((site.name.clone(), gone))
    }

    /// `owners`, read here: one gone here stays gone.
    fn settle(&self, mut owners: Owners) -> Owners {
        for (owner, site) in &mut owners {
            if let Some((_, gone)) = self.site_gone(owner, site) {
                site.gone = Some(gone);
            }
        }
        owners
    }

    /// Record on this path what the value of the branch, labeled block or
    /// closure `id` refers into: `owners`, which reads `id` as not formed yet.
    fn form(&mut self, id: usize, owners: impl FnOnce(&Self) -> Owners) {
        self.flow.formed.shift_remove(&id);
        let owners = owners(self);
        self.flow.formed.insert(id, owners);
    }

    /// Why `owner` no longer holds what a value reads through it, if it does
    /// not, `elsewhere` being the events it is past.
    fn owner_gone(&self, owner: &Owner, elsewhere: &IndexSet<u32>) -> Option<Gone> {
        if self.instance(owner.var) != owner.instance
            || self.ended.get(&owner.var) == Some(&owner.instance)
        {
            return Some(Gone::Ended);
        }
<<<<<<< HEAD
        let path: Vec<&str> = owner.path.iter().map(String::as_str).collect();
        self.moves_overlapping(owner.var, &path)
||||||| 8137d8d67e6
        let path: Vec<&str> = owner.path.iter().map(String::as_str).collect();
        if let Some(moved) = self
            .moves_overlapping(owner.var, &path)
=======
        if let Some(moved) = self
            .moves_overlapping(owner.var, &owner.path)
>>>>>>> origin/main
            .find(|event| !elsewhere.contains(&event.serial))
<<<<<<< HEAD
            .map(|moved| Gone::Moved(moved.span))
||||||| 8137d8d67e6
        {
            return Some(Gone::Moved(moved.span));
        }
        self.disturbed_since(holder, owner, elsewhere)
    }

    /// The `&mut` use, not through `holder`, that may have moved what `holder`
    /// reads through `owner` out since it took the reference.
    fn disturbed_since(
        &self,
        holder: Var,
        owner: &Owner,
        elsewhere: &IndexSet<u32>,
    ) -> Option<Gone> {
        let path: Vec<&str> = owner.path.iter().map(String::as_str).collect();
        self.flow
            .disturbances
            .get(&owner.var)?
            .iter()
            .find(|d| {
                d.at.serial >= owner.since
                    && !elsewhere.contains(&d.at.serial)
                    && d.via != holder
                    && paths_overlap(&d.path, &path)
            })
            .map(|d| Gone::Disturbed(d.at.span))
=======
        {
            return Some(Gone::Moved(moved.span));
        }
        self.disturbed_since(holder, owner, elsewhere)
    }

    /// The `&mut` use, not through `holder`, that may have moved what `holder`
    /// reads through `owner` out since it took the reference.
    fn disturbed_since(
        &self,
        holder: Var,
        owner: &Owner,
        elsewhere: &IndexSet<u32>,
    ) -> Option<Gone> {
        self.flow
            .disturbances
            .get(&owner.var)?
            .iter()
            .find(|d| {
                d.at.serial >= owner.since
                    && !elsewhere.contains(&d.at.serial)
                    && d.via != holder
                    && paths_overlap(&d.path, &owner.path)
            })
            .map(|d| Gone::Disturbed(d.at.span))
>>>>>>> origin/main
    }

    /// The binding or global a write through `expr` starts from: through
    /// fields, elements, references, casts, and the receivers of calls that
    /// may hand back a reference into them.
    fn write_root(&self, expr: &'t TirExpr) -> Option<Root> {
        if let Some(place) = self.place_of(expr) {
            return Some(place.root);
        }
        match &expr.kind {
            TirExprKind::Unary { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner }
            | TirExprKind::Move { expr: inner } => self.write_root(inner),
            TirExprKind::Call { args, .. } => self.write_root(&args.receiver()?.expr),
            _ => self.write_root(step(expr)?.1),
        }
    }

<<<<<<< HEAD
||||||| 8137d8d67e6
    /// A `&mut` use of the place `expr` writes through, or lends as a `&mut`:
    /// of the local it is rooted in, and of each affine local or temporary that
    /// local writes through to.
    fn disturb(&mut self, expr: &'t TirExpr) {
        let Some(Root::Var(via)) = self.write_root(expr) else {
            return;
        };
        let path = self
            .place_of(borrowed(expr).unwrap_or(expr))
            .map(|place| place.owned_fields())
            .unwrap_or_default();
        let at = self.event(expr.span);
        let mut places = vec![(via, path, false)];
        // A value holding no `&mut` reads alone through what it holds.
        let writes_through = self
            .local_type(via)
            .is_none_or(|ty| self.sem().reaches_mut_ref(ty));
        if writes_through && let Some(owners) = self.flow.holders.get(&via) {
            places.extend(
                owners
                    .iter()
                    .filter(|(_, site)| site.writes)
                    .map(|(owner, site)| (owner.var, owner.path.clone(), site.region.is_some())),
            );
        }
        for (var, path, temporary) in places {
            if !temporary {
                if !self.owns_drop_glue(var) {
                    continue;
                }
                if !self.is_own_local(var) {
                    self.disturbed_captures.insert(var);
                }
            }
            self.flow
                .disturbances
                .entry(var)
                .or_default()
                .push(Disturbance { via, path, at });
        }
    }

=======
    /// A `&mut` use of the place `expr` writes through, or lends as a `&mut`:
    /// of the local it is rooted in, and of each affine local or temporary that
    /// local writes through to.
    fn disturb(&mut self, expr: &'t TirExpr) {
        let Some(Root::Var(via)) = self.write_root(expr) else {
            return;
        };
        let path = self
            .place_of(borrowed(expr).unwrap_or(expr))
            .map(|place| place.fields)
            .unwrap_or_default();
        let at = self.event(expr.span);
        let mut places = vec![(via, path, false)];
        // A value holding no `&mut` reads alone through what it holds.
        let writes_through = self
            .local_type(via)
            .is_none_or(|ty| self.sem().reaches_mut_ref(ty));
        if writes_through && let Some(owners) = self.flow.holders.get(&via) {
            places.extend(
                owners
                    .iter()
                    .filter(|(_, site)| site.writes)
                    .map(|(owner, site)| (owner.var, owner.path.clone(), site.region.is_some())),
            );
        }
        for (var, path, temporary) in places {
            if !temporary {
                if !self.owns_drop_glue(var) {
                    continue;
                }
                if !self.is_own_local(var) {
                    self.disturbed_captures.insert(var);
                }
            }
            self.flow
                .disturbances
                .entry(var)
                .or_default()
                .push(Disturbance { via, path, at });
        }
    }

>>>>>>> origin/main
    fn instance(&self, var: Var) -> u32 {
        self.instances.get(&var).copied().unwrap_or(0)
    }

    /// The place `path` into `var` as it stands now.
    fn owner(&self, var: Var, path: Vec<u32>) -> Owner {
        Owner {
            var,
            path,
            instance: self.instance(var),
        }
    }

    // ---- moves ------------------------------------------------------------

    /// The take `whole`, a `Move` of `moved`, makes.
    fn take(&mut self, moved: &'t TirExpr, whole: &'t TirExpr) {
        // Taking what the binding reborrowed leaves its operand usable.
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
    fn consume(&mut self, moved: &'t TirExpr, place: &Place<'t>, unwritten: bool) {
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
        self.local_use(var, place);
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
        if !self.is_own_local(var) {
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
            for field in &place.field_names {
                place_text.push('.');
                place_text.push_str(field);
            }
            self.report(MoveError::UnwrittenMove { place: place_text }, moved.span);
        }
        let event = self.event(place.root_span);
        self.flow
            .moved
            .entry((var, place.fields.clone()))
            .or_default()
            .push(event);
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

    /// An assignment at `at` to `place` refills the moves inside it and drops
    /// the old objects below it. A reference taken before into either names
    /// an object the local no longer holds: one into a refilled place at or
    /// below where it moved, or one below `place`. One above a move names an
    /// object the assignment writes in place.
    fn assign_place(&mut self, place: &Place<'_>, at: Span) {
        let Root::Var(var) = place.root else {
            return;
        };
        let mut refilled = Vec::new();
        self.flow.moved.retain(|(moved, moved_path), events| {
            let inside = *moved == var
                && moved_path.len() >= place.fields.len()
                && paths_overlap(moved_path, &place.fields);
            if inside {
                refilled.extend(events.iter().map(|event| (moved_path.clone(), *event)));
            }
            !inside
        });
        let instance = self.instance(var);
        // A value formed on this path is read through as one held is.
        let owner_sets = self
            .flow
            .holders
            .values_mut()
            .chain(self.flow.formed.values_mut());
        for (owner, site) in owner_sets.flat_map(|owners| owners.iter_mut()) {
            if owner.var != var || owner.instance != instance || site.gone.is_some() {
                continue;
            }
            site.gone = refilled
                .iter()
                .find(|(moved, event)| {
                    moved.len() <= owner.path.len()
                        && paths_overlap(moved, &owner.path)
                        && !site.elsewhere.contains(&event.serial)
                })
                .map(|(_, event)| Gone::Moved(event.span))
                .or_else(|| {
                    (owner.path.len() > place.fields.len()
                        && paths_overlap(&owner.path, &place.fields))
                    .then_some(Gone::Replaced(at))
                });
        }
    }

    // ---- expressions ------------------------------------------------------

    /// Walk `expr`, whose value is read.
    fn walk_value(&mut self, expr: &'t TirExpr) {
        self.walk(expr);
        if let Some(construct) = block_form(expr) {
            self.refuse_dangling_value(expr, construct);
        }
    }

    /// Walk `expr`, unless it is [`unjudged`].
    fn walk(&mut self, expr: &'t TirExpr) {
        if unjudged(expr) {
            return;
        }
        if let Some(place) = self.place_of(expr) {
            self.read(&place);
            return;
        }
        if self.is_affine(expr.type_id) {
            let walked_in = match self.owners.last() {
                Some(&(statement, scope)) => WalkedIn {
                    statement: Some(statement),
                    scope,
                },
                None => WalkedIn {
                    statement: None,
                    scope: None,
                },
            };
            self.shared.walked_in.insert(node(expr), walked_in);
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
            TirExprKind::GlobalVarSet { name, value, .. } => {
                self.walk_value(value);
                let owners = self.owners_of(value);
                self.refuse_global_store(name, &owners);
            }
            TirExprKind::Binary { left, right, .. }
            | TirExprKind::Index {
                expr: left,
                index: right,
            } => {
                self.walk_value(left);
                self.walk_value(right);
            }
            TirExprKind::Assign { target, value } => self.visit_assign(target, value),
            TirExprKind::Unary { expr: operand, .. }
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
            } => self.walk_value(operand),
            TirExprKind::Call { args, .. } => {
                for arg in args {
                    self.walk_value(&arg.expr);
                }
                self.store_through_call(expr);
            }
            TirExprKind::CmRawCall { args, .. } => {
                for arg in args {
                    self.walk_value(arg);
                }
            }
            TirExprKind::IndirectCall { callee, args } => {
                self.walk_value(callee);
                for arg in args {
                    self.walk_value(arg);
                }
                self.store_through_call(expr);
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
                    self.walk_value(&field.value);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    self.walk_value(element);
                }
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                binding_local,
                destructure,
                body,
                ..
            } => {
                self.walk_value(iterable);
                let owners = self.owners_of(iterable);
                self.in_scope(|walker| {
                    let binding = Var::Local {
                        frame: walker.frame,
                        index: *binding_local,
                    };
                    walker.bind_var(binding);
                    walker.hold(binding, &owners);
                    for stmt in destructure {
                        walker.visit_stmt(stmt);
                    }
                    walker.walk_value(body);
                });
            }
            TirExprKind::Closure {
                params,
                body,
                captures,
                body_locals,
                ..
            } => self.visit_closure(expr, params, body, captures, body_locals),
            TirExprKind::VariantConstruct { payload, .. } => {
                if let Some(payload) = payload {
                    self.walk_value(payload);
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
                        self.walk_value(&binding.handler);
                    }
                }
                self.visit_block(body);
            }
            TirExprKind::ContextSlot { .. } | TirExprKind::WithContext { .. } => {
                unreachable!("effect dispatch mints a context after the move check")
            }
        }
    }

    /// A closure body is a body of its own, which owns nothing it captures: it
    /// sees what the frame moved before it, and moves only its own locals.
    fn visit_closure(
        &mut self,
        closure: &'t TirExpr,
        params: &'t [TirLocal],
        body: &'t TirExpr,
        captures: &'t [TirCapture],
        body_locals: &'t [TirLocal],
    ) {
        let resolved: Vec<(Var, String)> = captures
            .iter()
            .map(|capture| {
                let var = match capture.source {
                    CaptureSource::Local(index) => self.local_var(index),
                    CaptureSource::Capture(slot) => self.frame().captures[slot as usize].0,
                };
                (var, self.var_name(var))
            })
            .collect();
        let frame = self.shared.frames.len() as u32;
        self.shared.frames.push(Frame {
            locals: params,
            more: body_locals,
            captures: resolved,
        });
        let mut inner = self.sub_walker(frame);
        let outside_params = inner.mut_ref_params(0..params.len() as u32);
        inner.own_regions_from = inner.shared.regions_opened;
        if matches!(body.kind, TirExprKind::Block(_)) {
            inner.walk_value(body);
        } else {
            inner.in_owner_region(|inner| inner.walk_value(body));
        }
        inner.refuse_returned(body);
        let mut outside = outside_params;
        outside.extend(
            inner
                .captures
                .iter()
                .map(|(var, name)| (*var, name.clone())),
        );
        inner.refuse_escapes(&outside);

        let Walker {
            flow: Flow { mut holders, .. },
            captures,
            ..
        } = inner;
        let mut owners = Owners::default();
        for (var, name) in captures {
            // What the body stored in the capture outlives the call.
            let stored: Owners = holders
                .shift_remove(&var)
                .unwrap_or_default()
                .into_iter()
                .filter(|(owner, _)| {
                    !matches!(owner.var, Var::Local { frame: owned, .. } if owned == frame)
                })
                .collect();
            if !stored.is_empty() {
                merge_owners(self.stored_into(var), stored);
            }
            if let Some(held) = self.flow.holders.get(&var) {
                merge_owners(&mut owners, held.clone());
            }
            let site = OwnerSite {
                affine: self.owns_drop_glue(var),
                name: format!("`{name}`"),
                region: None,
                span: closure.span,
                writes: true,
                gone: None,
                elsewhere: IndexSet::default(),
            };
            owners.insert(self.owner(var, Vec::new()), site);
            if !self.is_own_local(var) {
                self.captures.insert(var, name);
            }
        }
        self.flow.formed.insert(node(closure), owners);
    }

    /// Whether a reference into a value of `ty` is guarded: dropping or moving
    /// the value acts on something, so a reference into it may outlive what it
    /// read.
    fn carries_drop_glue(&self, ty: TypeId) -> bool {
        self.shared
            .drops
            .carried_by(self.sem(), ty, self.affine_params)
    }

    fn owns_drop_glue(&self, var: Var) -> bool {
        self.local_type(var)
            .is_some_and(|ty| self.carries_drop_glue(ty))
    }

    fn visit_assign(&mut self, target: &'t TirExpr, value: &'t TirExpr) {
        self.walk_value(value);
        let owners = self.owners_of(value);
        self.write_place(target, owners);
    }

    fn write_place(&mut self, target: &'t TirExpr, owners: Owners) {
        let place = self.place_of(target);
        match &place {
            Some(Place {
                root: Root::Var(var),
                fields,
                ..
            }) if fields.is_empty() => {
                self.note_capture(*var);
                self.rebind(*var, owners);
            }
            Some(Place {
                root: Root::Global(name),
                fields,
                ..
            }) if fields.is_empty() => {
                self.refuse_global_store(name, &owners);
            }
            _ => {
                for target in self.write_targets(target) {
                    self.store(target, &owners);
                }
            }
        }
        match place {
            Some(place) => self.assign_place(&place, target.span),
            None => self.walk_value(target),
        }
    }

    /// A whole binding takes a new value, referring into `owners` alone.
    fn rebind(&mut self, var: Var, owners: Owners) {
        if owners.is_empty() {
            self.flow.holders.shift_remove(&var);
        } else {
            self.flow.holders.insert(var, owners);
        }
    }

    /// The binding or global `target` may now refer into `owners` too, other
    /// than itself.
    fn store(&mut self, target: Root, owners: &Owners) {
        if owners.is_empty() {
            return;
        }
        let var = match target {
            Root::Global(name) => {
                self.refuse_global_store(&name, owners);
                return;
            }
            Root::Var(var) => var,
        };
        let into = self.stored_into(var);
        for (owner, site) in owners {
            if owner.var != var {
                into.entry(owner.clone()).or_insert_with(|| site.clone());
            }
        }
    }

    /// What `var` holds, for a store that adds to it. A store may land in any
    /// element of a tuple `var` was bound to, so its elements no longer
    /// answer apart.
    fn stored_into(&mut self, var: Var) -> &mut Owners {
        self.shared.built_tuples.shift_remove(&var);
        self.flow.holders.entry(var).or_default()
    }

    /// Refuse a store of a reference into an affine local in a global, which
    /// outlives every local.
    fn refuse_global_store(&mut self, global: &str, owners: &Owners) {
        if let Some(site) = owners.values().find(|site| site.affine) {
            let (owner, span) = (site.name.clone(), site.span);
            self.report(
                MoveError::GlobalHoldsReference {
                    global: global.to_string(),
                    owner,
                },
                span,
            );
        }
    }

    /// The bindings and globals a write through `target` may land in: its
    /// root, and what the root refers into.
    fn write_targets(&self, target: &'t TirExpr) -> Vec<Root> {
        let Some(root) = self.write_root(target) else {
            return Vec::new();
        };
        let Root::Var(var) = root else {
            return vec![root];
        };
        let mut targets: IndexSet<Var> = IndexSet::default();
        targets.insert(var);
        let mut at = 0;
        while at < targets.len() {
            if let Some(owners) = self.flow.holders.get(&targets[at]) {
                for owner in owners.keys() {
                    targets.insert(owner.var);
                }
            }
            at += 1;
        }
        targets.into_iter().map(Root::Var).collect()
    }

    /// A call may store what its operands hand it through each `&mut` it
    /// takes.
    fn store_through_call(&mut self, call: &'t TirExpr) {
        let (callee, args) = call_operands(self.sem(), call);
        let through: Vec<usize> = (0..args.len())
            .filter(|&i| self.types().is_mut_ref(args[i].type_id))
            .collect();
        let stores: Vec<(Vec<Root>, Owners)> = through
            .iter()
            .map(|&i| {
                let owners = self.operands_owners(callee, &args, ParamDestination::Through(i));
                (self.write_targets(args[i]), owners)
            })
            .collect();
        for (targets, owners) in stores {
            for target in targets {
                let holds = match &target {
                    Root::Var(var) => self
                        .local_type(*var)
                        .is_none_or(|ty| self.sem().may_hold_reference(ty)),
                    Root::Global(_) => true,
                };
                if holds {
                    self.store(target, &owners);
                }
            }
        }
    }

    /// What the value of `expr` refers into.
    fn owners_of(&self, expr: &'t TirExpr) -> Owners {
        if unjudged(expr) || !self.sem().may_hold_reference(expr.type_id) {
            return Owners::default();
        }
        if let Some(place) = self.place_of(expr) {
            return match place.root {
                Root::Var(var) => self
                    .flow
                    .holders
                    .get(&var)
                    .map(|held| self.settle(self.element_held(var, &place, held)))
                    .unwrap_or_default(),
                Root::Global(_) => Owners::default(),
            };
        }
        let mut owners = Owners::default();
        match &expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Ref,
                expr: operand,
            }
            | TirExprKind::ListViewOf { value: operand, .. } => {
                owners = self.reference_owners(operand, false);
            }
            TirExprKind::Unary {
                op: TirUnaryOp::MutRef,
                expr: operand,
            } => owners = self.reference_owners(operand, true),
            TirExprKind::Unary { expr: operand, .. }
            | TirExprKind::Move { expr: operand }
            | TirExprKind::FieldAccess { expr: operand, .. }
            | TirExprKind::Index { expr: operand, .. }
            | TirExprKind::Convert { expr: operand, .. }
            | TirExprKind::Reinterpret { expr: operand }
            | TirExprKind::Widen { value: operand }
            | TirExprKind::TupleSpread { expr: operand }
            | TirExprKind::TupleZip { expr: operand }
            | TirExprKind::VariantPayload { expr: operand, .. }
            | TirExprKind::TypePackExpansion {
                call_expr: operand, ..
            } => owners = self.owners_of(operand),
            TirExprKind::Call { .. } | TirExprKind::IndirectCall { .. } => {
                let (callee, args) = call_operands(self.sem(), expr);
                if let TirExprKind::IndirectCall { callee, .. } = &expr.kind {
                    owners = self.owners_of(callee);
                }
                merge_owners(
                    &mut owners,
                    self.operands_owners(callee, &args, ParamDestination::Result),
                );
            }
            TirExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } => {
                // A template's literal borrows its holes where they stand.
                let holes = self.types().template_shape_of_type(*struct_type).is_some();
                for field in fields {
                    let held = if holes {
                        self.reference_owners(&field.value, false)
                    } else {
                        self.owners_of(&field.value)
                    };
                    merge_owners(&mut owners, held);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    merge_owners(&mut owners, self.owners_of(element));
                }
            }
            TirExprKind::VariadicTupleComprehension { iterable, body, .. } => {
                owners = self.owners_of(iterable);
                merge_owners(&mut owners, self.owners_of(body));
            }
            TirExprKind::VariantConstruct { payload, .. } => {
                if let Some(payload) = payload {
                    owners = self.owners_of(payload);
                }
            }
            TirExprKind::Block(block) => owners = self.block_owners(block),
            TirExprKind::LabeledBlock { block, .. } => owners = self.block_owners(block),
            TirExprKind::WithHandler { body, .. } => owners = self.block_owners(body),
            TirExprKind::ContextSlot { .. } | TirExprKind::WithContext { .. } => {
                unreachable!("effect dispatch mints a context after the move check")
            }
            TirExprKind::If {
                then_branch,
                else_branch,
                ..
            } => owners = self.if_owners(then_branch, else_branch.as_deref()),
            TirExprKind::Match { arms, .. } => owners = self.arms_owners(arms),
            TirExprKind::Closure { .. } => {
                owners = self
                    .flow
                    .formed
                    .get(&node(expr))
                    .cloned()
                    .unwrap_or_default();
            }
            TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::FuncRef { .. }
            | TirExprKind::EnumConstruct { .. }
            | TirExprKind::GlobalVarSet { .. }
            | TirExprKind::Binary { .. }
            | TirExprKind::Assign { .. }
            | TirExprKind::CmRawCall { .. }
            | TirExprKind::TupleLen { .. }
            | TirExprKind::VariantTag { .. }
            | TirExprKind::VariantTest { .. } => {}
            TirExprKind::Local { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::GlobalVarGet { .. } => unreachable!("a place is read above"),
        }
        owners
    }

    /// What `held`, all `var` holds, holds at `place`: a field of a tuple
    /// `var` was bound to as it was built, and nothing has stored into since,
    /// holds only what that element referred into there.
    fn element_held(&self, var: Var, place: &Place<'_>, held: &Owners) -> Owners {
        let refers = self
            .shared
            .built_tuples
            .get(&var)
            .and_then(|elements| elements.get(*place.fields.first()? as usize));
        let Some(refers) = refers else {
            return held.clone();
        };
        held.iter()
            .filter(|(owner, _)| {
                refers
                    .keys()
                    .any(|r| r.var == owner.var && r.path == owner.path)
            })
            .map(|(owner, site)| (owner.clone(), site.clone()))
            .collect()
    }

    /// What the operands of a call of `callee` hand `destination`. A borrow
    /// written as an operand counts only where the callee may put it there;
    /// what the borrowed place holds counts either way.
    fn operands_owners(
        &self,
        callee: Option<DefId>,
        args: &[&'t TirExpr],
        destination: ParamDestination,
    ) -> Owners {
        let mut owners = Owners::default();
        for (i, arg) in args.iter().enumerate() {
            let held = if self.sem().borrow_reaches_param(callee, i, destination) {
                self.owners_of(arg)
            } else {
                self.referent_contents(arg)
            };
            merge_owners(&mut owners, held);
        }
        owners
    }

    /// What the value `reference` refers to holds: what the place it borrows
    /// holds, or, for a reference a call returns, what the call's operands
    /// lend or hand it.
    fn referent_contents(&self, reference: &'t TirExpr) -> Owners {
        if let Some(place) = borrowed(reference) {
            return self.contents_owners(place);
        }
        if !matches!(reference.kind, TirExprKind::Call { .. }) {
            return self.owners_of(reference);
        }
        let (_, args) = call_operands(self.sem(), reference);
        let mut owners = Owners::default();
        for arg in args {
            let held = if self.types().is_reference(arg.type_id) {
                self.referent_contents(arg)
            } else {
                self.owners_of(arg)
            };
            merge_owners(&mut owners, held);
        }
        owners
    }

    /// What a reference to the place or temporary `expr` refers into; `writes`
    /// for a `&mut`.
    fn reference_owners(&self, expr: &'t TirExpr, writes: bool) -> Owners {
        self.borrow_owners(expr, Some(writes))
    }

    /// What the place or temporary `expr` holds references into, leaving out
    /// the place itself.
    fn contents_owners(&self, expr: &'t TirExpr) -> Owners {
        self.borrow_owners(expr, None)
    }

    /// `borrow` carries `writes` where a reference to `expr` itself is taken.
    fn borrow_owners(&self, expr: &'t TirExpr, borrow: Option<bool>) -> Owners {
        if unjudged(expr) {
            return Owners::default();
        }
        if let Some(value) = self.operand_temporary(expr) {
            return self.borrow_owners(value, borrow);
        }
        if let Some(place) = self.place_of(expr) {
            let Root::Var(var) = place.root else {
                return Owners::default();
            };
            let mut owners = self.flow.holders.get(&var).cloned().unwrap_or_default();
            if let Some(writes) = borrow {
                let site = OwnerSite {
                    name: format!("`{}`", self.var_name(var)),
                    region: None,
                    span: expr.span,
                    // A place reached through a reference is the referent's,
                    // which the local does not own.
                    affine: self.owns_drop_glue(var) && !place.through_reference,
                    writes,
                    gone: None,
                    elsewhere: IndexSet::default(),
                };
                if site.matters() {
                    owners.insert(self.owner(var, place.fields), site);
                }
            }
            return owners;
        }
        match &expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: reference,
            } => self.owners_of(reference),
            TirExprKind::Index { expr: base, .. } | TirExprKind::FieldAccess { expr: base, .. } => {
                self.borrow_owners(base, borrow)
            }
            // Any other value no place holds is a temporary.
            _ => {
                let mut owners = self.owners_of(expr);
                if let Some(writes) = borrow
                    && self.carries_drop_glue(expr.type_id)
                {
                    let (owner, site) = self.temporary_owner(expr, writes);
                    owners.insert(owner, site);
                }
                owners
            }
        }
    }

    /// The temporary `expr` as the owner of a borrow of it, living as long as
    /// the innermost statement or loop iteration it was walked in, or the
    /// scope where a `let` keeps the borrow.
    fn temporary_owner(&self, expr: &'t TirExpr, writes: bool) -> (Owner, OwnerSite) {
        let walked_in = self
            .shared
            .walked_in
            .get(&node(expr))
            .expect("a temporary is walked before a borrow of it is traced");
        let region = if expr.marks().extended {
            walked_in.scope
        } else {
            walked_in.statement
        }
        .expect("a temporary is borrowed inside a statement of a scope");
        let span = expr.span;
        let owner = Owner {
            var: Var::Temporary(node(expr)),
            path: Vec::new(),
            instance: region.serial,
        };
        let site = OwnerSite {
            name: format!("the temporary at {}:{}", span.line, span.column),
            region: Some(region),
            span,
            affine: true,
            writes,
            gone: None,
            elsewhere: IndexSet::default(),
        };
        (owner, site)
    }

    /// Why a temporary living as long as `region` no longer holds what a value
    /// reads through it, if it does not.
    fn temporary_gone(&self, region: Region) -> Option<Gone> {
        if self.regions.iter().any(|r| r.serial == region.serial) {
            return None;
        }
        Some(match region.kind {
            RegionKind::Statement => Gone::StatementEnded,
            RegionKind::Iteration => Gone::IterationEnded,
            RegionKind::Scope => Gone::Ended,
        })
    }

    /// What the value a block ends with refers into.
    fn block_owners(&self, block: &'t TirBlock) -> Owners {
        if let Some(formed) = self.flow.formed.get(&node(block)) {
            return formed.clone();
        }
        match block.stmts.last().map(|stmt| &stmt.kind) {
            Some(TirStmtKind::Expr(value)) => self.owners_of(value),
            Some(TirStmtKind::If {
                then_block,
                else_block,
                ..
            }) => self.if_owners(then_block, else_block.as_deref()),
            Some(TirStmtKind::LabeledBlock { block, .. }) => self.block_owners(block),
            _ => Owners::default(),
        }
    }

    fn if_owners(&self, then_block: &'t TirBlock, else_block: Option<&'t TirBlock>) -> Owners {
        let mut owners = self.block_owners(then_block);
        if let Some(else_block) = else_block {
            merge_owners(&mut owners, self.block_owners(else_block));
        }
        owners
    }

    fn arms_owners(&self, arms: &'t [TirMatchArm]) -> Owners {
        let mut owners = Owners::default();
        for arm in arms {
            let arm_owners = match self.flow.formed.get(&node(&arm.body)) {
                Some(formed) => formed.clone(),
                None => self.owners_of(&arm.body),
            };
            merge_owners(&mut owners, arm_owners);
        }
        owners
    }

    /// `pattern` binds afresh to what `value` refers into.
    fn bind_to(&mut self, pattern: &'t TirPattern, value: &'t TirExpr) {
        let own_self = self.is_drop_self(value.unmoved());
        self.refuse_destructured_drop(pattern, own_self);
        self.bind_pattern(pattern);
        // A tuple taken apart as it is built refers element by element.
        if let TirPattern::Tuple(elements, _) = pattern
            && let Some(values) = literal_fields(value)
            && values.len() == elements.len()
        {
            for (element, value) in elements.iter().zip(values) {
                let owners = self.owners_of(value);
                self.hold_bindings(element, &owners);
            }
            return;
        }
        let owners = self.owners_of(value);
        self.hold_bindings(pattern, &owners);
    }

    /// Bind each of `pattern`'s bindings that may hold a reference to `owners`.
    fn hold_bindings(&mut self, pattern: &TirPattern, owners: &Owners) {
        if owners.is_empty() {
            return;
        }
        let frame = self.frame;
        for_each_binding(pattern, &mut |index, _| {
            self.hold(Var::Local { frame, index }, owners);
        });
    }

    /// `var`, where it may hold a reference, refers into `owners`.
    fn hold(&mut self, var: Var, owners: &Owners) {
        if !owners.is_empty()
            && self
                .local_type(var)
                .is_some_and(|ty| self.sem().may_hold_reference(ty))
        {
            self.flow.holders.insert(var, owners.clone());
        }
    }

    /// Refuse a returned value referring into an affine local of the body.
    fn refuse_returned(&mut self, value: &'t TirExpr) {
        if let Some(site) = self.affine_own_local(&self.owners_of(value)) {
            self.report(
                MoveError::ReturnsLocalReference { owner: site.name },
                site.span,
            );
        }
    }

    /// The site of an affine local or temporary of this body among `owners`,
    /// if any.
    fn affine_own_local(&self, owners: &Owners) -> Option<OwnerSite> {
        owners
            .iter()
            .find(|(owner, site)| {
                let own = match site.region {
                    Some(region) => region.serial >= self.own_regions_from,
                    None => self.is_own_local(owner.var),
                };
                site.affine && own
            })
            .map(|(_, site)| site.clone())
    }

    /// At the end of the body, refuse each of `outside` that refers into an
    /// affine local of it.
    fn refuse_escapes(&mut self, outside: &[(Var, String)]) {
        for (holder, holder_name) in outside {
            let Some(owners) = self.flow.holders.get(holder) else {
                continue;
            };
            if let Some(site) = self.affine_own_local(owners) {
                self.report(
                    MoveError::ReferenceEscapes {
                        holder: holder_name.clone(),
                        owner: site.name,
                    },
                    site.span,
                );
            }
        }
    }

    // ---- regions ----------------------------------------------------------

    /// Runs `walk` in a region that the temporaries it borrows live as long as.
    fn in_region<R>(&mut self, kind: RegionKind, walk: impl FnOnce(&mut Self) -> R) -> R {
        let serial = self.shared.regions_opened;
        self.shared.regions_opened += 1;
        self.regions.push(Region { serial, kind });
        let result = walk(self);
        self.regions.pop();
        result
    }

    /// Runs `walk` in a statement that owns the temporaries evaluated in it.
    fn in_owner_region<R>(&mut self, walk: impl FnOnce(&mut Self) -> R) -> R {
        let scope = self
            .regions
            .iter()
            .rev()
            .find(|region| region.kind == RegionKind::Scope)
            .copied();
        self.in_region(RegionKind::Statement, |walker| {
            let region = *walker.regions.last().expect("pushed above");
            walker.owners.push((region, scope));
            let result = walk(walker);
            walker.owners.pop();
            result
        })
    }

    /// Runs `walk` in a scope of its own: the bindings it makes end with it.
    fn in_scope<R>(&mut self, walk: impl FnOnce(&mut Self) -> R) -> R {
        self.scopes.push(Vec::new());
        let result = self.in_region(RegionKind::Scope, walk);
        for var in self.scopes.pop().expect("the scope pushed above") {
            let instance = self.instance(var);
            self.ended.insert(var, instance);
        }
        result
    }

    /// Runs `walk`, whose values nothing reads once it ends.
    fn forming_nothing<R>(&mut self, walk: impl FnOnce(&mut Self) -> R) -> R {
        let before: IndexSet<usize> = self.flow.formed.keys().copied().collect();
        let result = walk(self);
        self.flow.formed.retain(|id, _| before.contains(id));
        result
    }

    // ---- statements -------------------------------------------------------

    fn visit_block(&mut self, block: &'t TirBlock) -> bool {
        let stmts: Vec<&TirStmt> = block.stmts.iter().collect();
        self.in_scope(|walker| walker.visit_stmts(&stmts))
    }

    /// Walks `stmts` in order, answering whether control never reaches past
    /// them.
    fn visit_stmts(&mut self, stmts: &[&'t TirStmt]) -> bool {
        let tail = stmts.len().checked_sub(1);
        let mut rest = stmts.iter().copied().enumerate();
        let diverged = rest.by_ref().any(|(at, stmt)| {
            if Some(at) == tail {
                return self.visit_stmt(stmt);
            }
            // What a statement forms is read by the end of it, except the
            // tail's, which is the block's value.
            self.forming_nothing(|walker| walker.visit_stmt(stmt))
        });
        if diverged {
            self.visit_unreachable(|dead| {
                for (_, stmt) in rest {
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
        let captures = self.captures.clone();
        let owners = self.owners.clone();
        let frame = self.frame;
        let mut dead = self.sub_walker(frame);
        dead.captures = captures;
        dead.owners = owners;
        walk(&mut dead);
    }

    /// Walks `stmt`, answering whether control never reaches past it. A
    /// statement of the source owns the temporaries evaluated in it, and so
    /// does one no owner encloses.
    fn visit_stmt(&mut self, stmt: &'t TirStmt) -> bool {
        let walked = if stmt.source.is_some() || self.owners.is_empty() {
            self.in_owner_region(|walker| walker.walk_stmt(stmt))
        } else {
            self.walk_stmt(stmt)
        };
        walked || tir_stmt_always_exits(self.types(), stmt)
    }

    /// Answers the divergence of the paths `stmt` chooses between.
    fn walk_stmt(&mut self, stmt: &'t TirStmt) -> bool {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index,
                value,
                is_mut,
                ..
            } => {
                let var = Var::Local {
                    frame: self.frame,
                    index: *local_index,
                };
                if let Some(value) = value {
                    // The `&mut` making the box; a read through one is a
                    // dereference carrying the same mark.
                    if value.marks().capture_box
                        && let Some(place) = borrowed(value)
                    {
                        let Some(Place {
                            root: Root::Var(boxed),
                            ..
                        }) = self.place_of(place)
                        else {
                            unreachable!("a capture box borrows a binding")
                        };
                        self.shared.boxes.insert(var, boxed);
                        return false;
                    }
                    if value.marks().operand && !unjudged(value) {
                        self.shared.operands.insert(var, value);
                    }
                    self.walk_value(value);
                }
                self.bind_var(var);
                if let Some(value) = value {
                    if !is_mut && let Some(elements) = literal_fields(value) {
                        let held = elements.iter().map(|element| self.owners_of(element));
                        self.shared.built_tuples.insert(var, held.collect());
                    }
                    let owners = self.owners_of(value);
                    self.hold(var, &owners);
                }
                false
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                self.note_decomposed(value, [&**pattern]);
                self.walk_value(value);
                self.bind_to(pattern, value);
                false
            }
            TirStmtKind::Expr(value) => {
                self.walk(value);
                false
            }
            TirStmtKind::Return { value } => {
                if let Some(value) = value {
                    self.walk_value(value);
                    self.refuse_returned(value);
                }
                true
            }
            TirStmtKind::TaskReturn { value } | TirStmtKind::Yield { value } => {
                self.walk_value(value);
                false
            }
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
                self.walk_value(iterable);
                let owners = self.owners_of(iterable);
                let binding = Var::Local {
                    frame: self.frame,
                    index: *binding_local,
                };
                self.visit_loop(body, Some((binding, owners)))
            }
            TirStmtKind::Break { label, value } => {
                let labeled = label
                    .as_ref()
                    .and_then(|label| self.labels.iter().rposition(|(name, ..)| name == label));
                if let Some(value) = value {
                    self.walk_value(value);
                    if let Some(at) = labeled {
                        let block = self.labels[at].1;
                        self.form(block, |walker| walker.owners_of(value));
                    }
                }
                let flow = self.flow.clone();
                let target = match (label, labeled) {
                    (Some(_), at) => at.map(|at| &mut self.labels[at].2),
                    (None, _) => self.loops.last_mut().map(|jumps| &mut jumps.breaks),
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
    /// suffice: an iteration's effect on what is moved or held is the same
    /// from any start, so a third adds nothing the second did not see. A first
    /// iteration that leaves the state it entered with, apart from what it
    /// knows of the bindings it bound, is the second already. Walking every
    /// level of a nest twice would cost two to the power of its depth. A loop
    /// ends where each `break` lands; one walking a tuple's elements, `head`,
    /// also where its last element leaves it, or with none.
    fn visit_loop(&mut self, body: &'t TirBlock, head: Option<(Var, Owners)>) -> bool {
        let entry = self.flow.clone();
        self.loops.push(LoopJumps::default());
        let reported = self.shared.out.len();
        let bound_from = self.bound.len();
        self.visit_iteration(body, head.as_ref());
        self.flow.merge(entry.clone());
        let rebound: IndexSet<Var> = self.bound[bound_from..].iter().copied().collect();
        if !self.flow.settled(&entry, &rebound) {
            self.shared.out.truncate(reported);
            self.visit_iteration(body, head.as_ref());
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
    fn visit_iteration(&mut self, body: &'t TirBlock, head: Option<&(Var, Owners)>) {
        let start = self.flow.clone();
        self.in_region(RegionKind::Iteration, |walker| {
            let region = *walker.regions.last().expect("pushed above");
            walker.owners.push((region, None));
            walker.in_scope(|walker| {
                // An iteration's value is never read.
                walker.forming_nothing(|walker| {
                    if let Some((binding, owners)) = head {
                        walker.bind_var(*binding);
                        walker.hold(*binding, owners);
                    }
                    let diverged = walker.visit_block(body);
                    let jumps = walker.loops.last_mut().expect("the loop pushed its jumps");
                    let mut end = (!diverged).then(|| walker.flow.clone());
                    if let Some(continued) = jumps.continues.take() {
                        reach(&mut end, continued);
                    }
                    walker.flow = end.unwrap_or(start);
                });
            });
            walker.owners.pop();
        });
    }

    /// A labeled block ends where its body does and where each `break` naming
    /// it lands.
    fn visit_labeled_block(&mut self, label: &'t str, block: &'t TirBlock) -> bool {
        self.labels.push((label, node(block), None));
        let diverged = self.visit_block(block);
        if !diverged {
            self.form(node(block), |walker| walker.block_owners(block));
        }
        let (_, _, broken) = self.labels.pop().expect("pushed above");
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

    /// The binding `var` holds a new value, not moved, and referring into
    /// nothing yet.
    fn bind_var(&mut self, var: Var) {
        self.flow.moved.retain(|(moved, _), _| *moved != var);
        self.flow.holders.shift_remove(&var);
        *self.instances.entry(var).or_default() += 1;
        self.bound.push(var);
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(var);
        }
    }

    /// The bindings `pattern` makes, each bound afresh.
    fn bind_pattern(&mut self, pattern: &TirPattern) {
        let frame = self.frame;
        for_each_binding(pattern, &mut |index, _| {
            self.bind_var(Var::Local { frame, index });
        });
    }

    fn visit_if(
        &mut self,
        condition: &'t TirExpr,
        then_block: &'t TirBlock,
        else_block: Option<&'t TirBlock>,
    ) -> bool {
        self.walk_value(condition);
        let before = self.flow.clone();
        let then_div = self.visit_block(then_block);
        self.form(node(then_block), |walker| walker.block_owners(then_block));
        let then_flow = std::mem::replace(&mut self.flow, before);
        let else_div = else_block.is_some_and(|block| self.visit_block(block));
        if let Some(block) = else_block {
            self.form(node(block), |walker| walker.block_owners(block));
        }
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
        self.walk_value(scrutinee);
        let owners = self.owners_of(scrutinee);
        let taken = std::mem::take(&mut self.flow);
        let kept = match &scrutinee.kind {
            TirExprKind::Move { expr: place } if arms.iter().any(|arm| !arm.consumes) => {
                self.flow = before;
                self.suppress += 1;
                self.walk_value(place);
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
            let diverged = self.in_scope(|walker| {
                walker.refuse_destructured_drop(&arm.pattern, own_self);
                walker.bind_pattern(&arm.pattern);
                walker.hold_bindings(&arm.pattern, &owners);
                if let Some(guard) = &arm.guard {
                    walker.lending_bindings(&arm.pattern, |walker| walker.walk_value(guard));
                    reach(&mut failed, walker.flow.clone());
                }
                if arm.body.marks().guard {
                    walker.lending_bindings(&arm.pattern, |walker| {
                        walker.visit_expr_diverges(&arm.body)
                    })
                } else {
                    walker.visit_expr_diverges(&arm.body)
                }
            });
            if !diverged {
                self.form(node(&arm.body), |walker| walker.owners_of(&arm.body));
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
        let frame = self.frame;
        for_each_binding(pattern, &mut |index, _| {
            self.guard_bindings.insert(Var::Local { frame, index });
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
                self.walk_value(expr);
                tir_expr_always_exits(self.types(), expr)
            }
        }
    }
}

/// Whether the body leaves `expr` unjudged: a value an assert's report quotes.
fn unjudged(expr: &TirExpr) -> bool {
    expr.unmoved().marks().reported
}

/// The callee a call's declaration names, if it has one, and its arguments in
/// its parameters' order.
fn call_operands<'e>(sem: &Semantics, call: &'e TirExpr) -> (Option<DefId>, Vec<&'e TirExpr>) {
    match &call.kind {
        TirExprKind::Call { func, args, .. } => (
            sem.declared_callee(func),
            args.iter().map(|arg| &arg.expr).collect(),
        ),
        TirExprKind::IndirectCall { args, .. } => (None, args.iter().collect()),
        _ => unreachable!("only a call has operands"),
    }
}

/// The base a field a functional update forwards is read from.
fn forwarded_base(forwarded: &TirExpr) -> &TirExpr {
    let TirExprKind::FieldAccess { expr: base, .. } = &forwarded.unmoved().kind else {
        unreachable!("a forwarded field is read off its base")
    };
    past_deref(base)
}

/// The elements of the tuple literal `value`, where each is one field of the
/// tuple it builds. Until monomorphization a spread of a tuple holding a pack
/// stands for several.
fn literal_fields(value: &TirExpr) -> Option<&[TirExpr]> {
    let TirExprKind::TupleLiteral { elements } = &value.kind else {
        return None;
    };
    (!elements.iter().any(TirExpr::splices_pack)).then_some(elements.as_slice())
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

/// What `expr` is named in a diagnostic, if it is a form whose value its last
/// statement computes, after that statement's temporaries drop.
fn block_form(expr: &TirExpr) -> Option<&'static str> {
    match &expr.kind {
        TirExprKind::LabeledBlock { .. } => Some("labeled block"),
        TirExprKind::If { .. } => Some("`if`"),
        TirExprKind::Match { .. } => Some("`match`"),
        TirExprKind::WithHandler { .. } => Some("`with`"),
        _ => None,
    }
}

/// Whether one field path holds the other: they agree as far as the shorter
/// one goes.
fn paths_overlap(moved: &[u32], read: &[u32]) -> bool {
    moved.iter().zip(read).all(|(m, r)| m == r)
}

/// A move: where it happened, and which run of it, since a statement a loop
/// runs again makes another at the same span.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Event {
    span: Span,
    serial: u32,
}

/// What a temporary borrowed in it lives as long as: the statement, a loop's
/// iteration for one its head borrows, or the scope where a `let` keeps the
/// borrow.
#[derive(Clone, Copy, PartialEq)]
struct Region {
    serial: u32,
    kind: RegionKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RegionKind {
    Statement,
    Iteration,
    Scope,
}
