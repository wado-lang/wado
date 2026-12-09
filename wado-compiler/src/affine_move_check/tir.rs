//! The affine move check over the TIR reify emits for each body. The ownership
//! pass marked every read that takes a value with [`TirExprKind::Move`] and
//! every temporary a `let` keeps borrowed; this judges those marks: a place
//! moves at most once and never out of a reference, and a value holding a
//! reference is read only while what it refers into stands.

use std::cell::Ref;

use crate::compiler_item::CompilerItem;
use crate::defs::{DefId, DefKind};
use crate::divergence::tir_stmt_always_exits;
use crate::elaborator::sem::types::{DestructuringFallback, FallbackSite};
use crate::hashmap::{IndexMap, IndexSet};
use crate::lower::plan::value_copy::place::{is_index_accessor, is_index_assign};
use crate::module_source::ModuleSource;
use crate::name::RefKind;
use crate::semantics::{ParamDestination as Destination, Semantics};
use crate::tir::{
    CallArg, CaptureSource, FunctionKind, FunctionRef, SourceStmt, TemplateId, TirBlock,
    TirExpr, TirExprKind, TirFunction, TirLocal, TirMatchArm, TirParam, TirPattern, TirStmt,
    TirStmtKind, TirUnaryOp, TypeId,
};
use crate::token::Span;

use super::{AffineMoveError, Drops, Gone, MoveError};

/// The innermost regions open where a temporary was walked.
#[derive(Clone, Copy)]
struct WalkedIn {
    /// A statement or a loop iteration.
    statement: Option<Region>,
    /// A scope, where a `let` keeps it borrowed.
    scope: Option<Region>,
}

struct NotedFallback {
    /// The assignment's span, its first token.
    at: Span,
    /// [`FallbackSite::target_reads`].
    target_reads: Vec<Span>,
    note: String,
}

/// A move or a `&mut` use: where it happened, and which run of it, since a
/// statement a loop runs again makes another at the same span.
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
    /// closure making a `&mut` use of its capture.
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
    /// disturbs one or stores into it. A shared reference into a local that
    /// does not move is neither, and a generated pass hands thousands of them
    /// to the one `&mut` backend every value then refers into.
    fn matters(&self) -> bool {
        self.affine || self.writes
    }
}

/// Whether one field path holds the other: they agree as far as the shorter
/// one goes.
fn paths_overlap(moved: &[String], read: &[&str]) -> bool {
    moved.iter().zip(read).all(|(m, r)| m == r)
}

/// What a move or a reference names: a local of a frame, a global, or a
/// temporary, by its node.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Def {
    Local { frame: u32, index: u32 },
    Global(u32),
    Temp(usize),
}

/// A node's identity while the bodies are walked: its address.
fn node<T>(n: &T) -> usize {
    std::ptr::from_ref(n).addr()
}

/// Each moved place, a def and a field path into it, with its moves on the
/// paths that reach here.
type Moves = IndexMap<(Def, Vec<String>), Vec<Event>>;

/// A def a reference reaches into: the def, the field path into it, which
/// binding of it, since a loop binds its locals afresh each iteration, and the
/// first event a `&mut` use of it disturbs the value from. A temporary's
/// instance is the region it lives as long as.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Owner {
    def: Def,
    path: Vec<String>,
    instance: u32,
    since: u32,
}

/// How a call writes through its `&mut` operands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CallWrites {
    /// Each is a `&mut` use, which may move out of what it reaches.
    Through,
    /// The receiver takes an element in place, as `a[i] = v` does.
    ElementOfReceiver,
}

/// A `&mut` use of a place: `via` is the def it went through.
#[derive(Clone, PartialEq)]
struct Disturbance {
    via: Def,
    path: Vec<String>,
    at: Event,
}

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
    /// The `&mut` uses of each def on the paths that reach here.
    disturbances: IndexMap<Def, Vec<Disturbance>>,
    /// What each def holding a reference refers into.
    holders: IndexMap<Def, Owners>,
    /// What the value of each branch, labeled block and closure the paths
    /// formed refers into, by its node, until the statement holding it ends.
    formed: IndexMap<usize, Owners>,
}

impl Flow {
    /// The state where paths join: a place moved on any of them, a `&mut` use
    /// made on any, and a reference held on any, past what only the paths
    /// that do not hold it did.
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
        for (def, uses) in from.disturbances {
            let kept = self.disturbances.entry(def).or_default();
            for used in uses {
                if !kept.iter().any(|d| d.at == used.at) {
                    kept.push(used);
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
    fn settled(&self, entry: &Flow, rebound: &IndexSet<Def>) -> bool {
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
        same(&self.moved, &entry.moved, |(def, _)| !rebound.contains(def))
            && same(&self.holders, &entry.holders, |def| !rebound.contains(def))
            && self.disturbances == entry.disturbances
            && self.formed == entry.formed
    }

    /// What this state says, apart from when each event happened.
    fn facts(&self) -> Facts {
        fn held<'f>(
            by: impl Iterator<Item = (Def, &'f Owners)>,
        ) -> IndexSet<(Def, Def, Vec<String>, bool)> {
            by.flat_map(|(holder, owners)| {
                owners.iter().map(move |(owner, site)| {
                    (holder, owner.def, owner.path.clone(), site.gone.is_some())
                })
            })
            .collect()
        }
        Facts {
            moved: self.moved.keys().cloned().collect(),
            disturbed: self
                .disturbances
                .iter()
                .flat_map(|(def, uses)| uses.iter().map(|d| (*def, d.via, d.path.clone())))
                .collect(),
            held: held(self.holders.iter().map(|(def, owners)| (*def, owners))),
            formed: held(
                self.formed
                    .iter()
                    .map(|(at, owners)| (Def::Temp(*at), owners)),
            ),
        }
    }

    /// The serials of the moves of `def` and the `&mut` uses of it here.
    fn events(&self, def: Def) -> IndexSet<u32> {
        let moves = self
            .moved
            .iter()
            .filter(|((moved, _), _)| *moved == def)
            .flat_map(|(_, events)| events.iter().map(|event| event.serial));
        let uses = self
            .disturbances
            .get(&def)
            .into_iter()
            .flatten()
            .map(|used| used.at.serial);
        moves.chain(uses).collect()
    }
}

/// A [`Flow`] without its serials, which each walk of a loop mints afresh.
struct Facts {
    moved: IndexSet<(Def, Vec<String>)>,
    /// Each def a `&mut` use reached, the def it went through, and the path.
    disturbed: IndexSet<(Def, Def, Vec<String>)>,
    /// Each holder, an owner it refers into, the path, and whether it is gone.
    held: IndexSet<(Def, Def, Vec<String>, bool)>,
    formed: IndexSet<(Def, Def, Vec<String>, bool)>,
}

impl Facts {
    fn covers(&self, other: &Facts) -> bool {
        other.moved.is_subset(&self.moved)
            && other.disturbed.is_subset(&self.disturbed)
            && other.held.is_subset(&self.held)
            && other.formed.is_subset(&self.formed)
    }
}

/// What `a`, held on the path `a_flow`, and `b`, on `b_flow`, refer into where
/// the paths join. An event is past an owner where each path holding it did
/// not see it or already had it past.
fn join_owners(mut a: Owners, a_flow: &Flow, mut b: Owners, b_flow: &Flow) -> Owners {
    let past = |own: &Flow, other: &Flow, def: Def| -> IndexSet<u32> {
        other
            .events(def)
            .difference(&own.events(def))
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
                        .union(&past(a_flow, b_flow, owner.def))
                        .copied()
                        .collect();
                    let past_b: IndexSet<u32> = on_b
                        .elsewhere
                        .union(&past(b_flow, a_flow, owner.def))
                        .copied()
                        .collect();
                    on_a.elsewhere = past_a.intersection(&past_b).copied().collect();
                    on_a.gone = on_a.gone.or(on_b.gone);
                    on_a
                }
                (Some(mut on_a), None) => {
                    on_a.elsewhere.extend(past(a_flow, b_flow, owner.def));
                    on_a
                }
                (None, Some(mut on_b)) => {
                    on_b.elsewhere.extend(past(b_flow, a_flow, owner.def));
                    on_b
                }
                (None, None) => unreachable!("the owner came from one of the two"),
            };
            (owner, site)
        })
        .collect()
}

/// A place a body reads: a def and the field path into it.
#[derive(Clone)]
struct Place {
    def: Def,
    name: String,
    root_span: Span,
    fields: Vec<String>,
    /// Whether a step of the path, or the place itself, is reached through a
    /// reference, so the place is the referent's.
    through_reference: bool,
}

/// What a loop evaluates at the start of each iteration.
enum LoopHead {
    /// The head is a statement of the body, which ends the loop with a `break`.
    None,
    /// An unrolled tuple `for`: the binding takes the next element, which
    /// refers into what the operand refers into.
    Binding(Def, Owners),
}

impl LoopHead {
    fn is_endless(&self) -> bool {
        match self {
            Self::None => true,
            Self::Binding(..) => false,
        }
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

/// Check every body of `sem` reify emitted TIR for: each function, method,
/// test, interface or resource default, and trait default, read in the trait's
/// own copy rather than an impl's replay.
pub(super) fn check_bodies(sem: &Semantics, drops: &Drops, out: &mut Vec<AffineMoveError>) {
    let fallbacks = sem.destructuring_fallbacks();
    let mut checker = TirChecker {
        sem,
        drops,
        out,
        fallbacks: &fallbacks,
        module: String::new(),
        in_fallback: None,
        regions_opened: 0,
        walked_in: IndexMap::default(),
        events: 0,
        frames_opened: 0,
        globals: IndexSet::default(),
        dangled: IndexSet::default(),
    };
    for (source, module) in &sem.tir_modules {
        if sem.snapshot_modules.contains(source) {
            continue;
        }
        checker.module = source.source_path();
        let functions: Vec<Ref<'_, TirFunction>> =
            module.functions.iter().map(|f| f.borrow()).collect();
        let twins: IndexMap<DefId, &TirFunction> = functions
            .iter()
            .filter_map(|f| match f.kind {
                FunctionKind::UncheckedTwin { of } => Some((of, &**f)),
                _ => None,
            })
            .collect();
        let tests: IndexSet<&str> = module
            .tests
            .iter()
            .map(|t| t.function_name.as_str())
            .collect();
        let defs = sem.types.defs();
        for func in &functions {
            // A trait's default body is read in the trait's copy; an impl
            // inheriting it replays it under the trait method's declaration.
            let read = match func.kind {
                FunctionKind::TraitDefault { of } => {
                    assert_eq!(func.def_id, Some(of), "a trait's copy is its method's");
                    true
                }
                FunctionKind::Regular => match func.def_id {
                    Some(def) => !defs
                        .parent(def)
                        .is_some_and(|owner| defs.kind(owner) == DefKind::Trait),
                    None => tests.contains(func.name.as_str()),
                },
                FunctionKind::DefaultsHolder { .. } => true,
                FunctionKind::ValueCopy { .. }
                | FunctionKind::UncheckedTwin { .. }
                | FunctionKind::ContractReport
                | FunctionKind::FnCanonicalDispatch { .. } => false,
            };
            if !read {
                continue;
            }
            let declaration = match func.kind {
                FunctionKind::DefaultsHolder { of } => Some(of),
                _ => func.def_id,
            };
            let affine_params = match declaration {
                Some(def) => {
                    let Some(affine_params) = sem.affine_params(defs.ast_id(def)) else {
                        assert!(!sem.is_complete(), "complete semantics walk every body");
                        continue;
                    };
                    affine_params
                }
                None => &[],
            };
            let drop_impl = func
                .impl_origin
                .is_some_and(|block| drops.drop_impls.contains(&defs.ast_id(block)));
            let twin = match func.kind {
                FunctionKind::Regular => func.def_id.and_then(|def| twins.get(&def).copied()),
                _ => None,
            };
            checker.check_body(func, twin, affine_params, drop_impl);
        }
    }
}

struct TirChecker<'a> {
    sem: &'a Semantics,
    drops: &'a Drops,
    out: &'a mut Vec<AffineMoveError>,
    /// [`Semantics::destructuring_fallbacks`].
    fallbacks: &'a IndexMap<Span, &'a FallbackSite>,
    /// The source path of the module whose bodies are walked.
    module: String,
    /// The falling-back destructuring assignment being walked, where it has a
    /// cause to note.
    in_fallback: Option<NotedFallback>,
    /// The regions opened so far, which number the next.
    regions_opened: u32,
    /// Where each affine temporary was last walked: what it lives as long as,
    /// though a value carrying a borrow of it is traced after that may close.
    walked_in: IndexMap<Def, WalkedIn>,
    /// The events so far, which number the next.
    events: u32,
    /// The frames opened so far, which number the next.
    frames_opened: u32,
    /// The globals named so far, which number them.
    globals: IndexSet<(ModuleSource, String)>,
    /// The block forms whose value was reported dangling, by node.
    dangled: IndexSet<usize>,
}

impl TirChecker<'_> {
    fn push(&mut self, kind: MoveError, span: Span) {
        // A copy the fallback makes is a read of a target: a move out of a
        // reference, or a second read of one the right side moved already,
        // between the assignment's first token and this read.
        let note = self
            .in_fallback
            .as_ref()
            .filter(|f| f.target_reads.iter().any(|read| read.encloses(&span)))
            .filter(|f| match &kind {
                MoveError::MoveOutOfReference { .. } => true,
                MoveError::UseAfterMove { moved_at, .. } => f.at.merge(&span).encloses(moved_at),
                _ => false,
            })
            .map(|f| f.note.clone());
        self.out.push(AffineMoveError {
            kind,
            span,
            module: self.module.clone(),
            note,
        });
    }

    fn open_frame(&mut self) -> u32 {
        self.frames_opened += 1;
        self.frames_opened
    }

    fn global(&mut self, module: &ModuleSource, name: &str) -> Def {
        let (index, _) = self.globals.insert_full((module.clone(), name.to_string()));
        Def::Global(u32::try_from(index).expect("a module names fewer globals than u32 counts"))
    }

    /// `twin` is the `unchecked` twin holding the body of a function whose own
    /// body checks its contract and then calls it.
    fn check_body(
        &mut self,
        func: &TirFunction,
        twin: Option<&TirFunction>,
        affine_params: &[TypeId],
        drop_impl: bool,
    ) {
        let Some(body) = &func.body else {
            return;
        };
        let frame = self.open_frame();
        let locals: IndexMap<Def, &TirLocal> = (0u32..)
            .zip(&func.locals)
            .map(|(index, local)| (Def::Local { frame, index }, local))
            .collect();
        let sem = self.sem;
        let drop_self = func
            .params
            .first()
            .filter(|p| drop_impl && p.is_self() && !sem.types.is_reference(p.type_id))
            .map(|p| Def::Local {
                frame,
                index: p.local_index,
            });
        let outside: Vec<(Def, String)> = func
            .params
            .iter()
            .filter(|p| sem.types.represents_mut_ref(p.type_id))
            .map(|p| {
                (
                    Def::Local {
                        frame,
                        index: p.local_index,
                    },
                    p.name.clone(),
                )
            })
            .collect();
        let reported = self.out.len();
        let mut walker = MoveWalker::new(self, affine_params, drop_self, frame, locals);
        match twin {
            None => {
                walker.visit_block(body);
            }
            Some(twin) => walker.visit_contracted(&func.params, body, twin),
        }
        if matches!(func.kind, FunctionKind::DefaultsHolder { .. }) {
            // The call the defaults complete passes every parameter on. A later
            // default reading a moved parameter already reported its move.
            let reported_moves: Vec<Span> = walker.checker.out[reported..]
                .iter()
                .filter_map(|error| match &error.kind {
                    MoveError::UseAfterMove { moved_at, .. } => Some(*moved_at),
                    _ => None,
                })
                .collect();
            for param in &func.params {
                let def = Def::Local {
                    frame,
                    index: param.local_index,
                };
                if let Some(moved_at) = walker.moved_overlap(def, &[])
                    && !reported_moves.contains(&moved_at)
                {
                    let name_span = walker.locals[&def].span;
                    walker.report(
                        MoveError::UseAfterMove {
                            name: param.name.clone(),
                            moved_at,
                        },
                        name_span,
                    );
                }
            }
        }
        walker.refuse_escapes(&outside);
    }
}

struct MoveWalker<'a, 'c, 't> {
    checker: &'c mut TirChecker<'a>,
    affine_params: &'t [TypeId],
    /// The `self` of a `Drop::drop` body, which may move its fields out.
    drop_self: Option<Def>,
    /// Every local of the frames open here.
    locals: IndexMap<Def, &'t TirLocal>,
    /// The frame whose body is walked.
    frame: u32,
    /// The defs this frame's environment slots name, a closure's captures.
    environment: Vec<Def>,
    /// Inside a closure body: every def of another frame it names is a capture.
    in_closure: bool,
    /// The scrutinees a pattern takes apart, so no binding holds them whole.
    decomposed: IndexSet<usize>,
    flow: Flow,
    /// The bindings of the arm whose guard is being walked.
    guard_bindings: IndexSet<Def>,
    /// Inside a closure body, each def it captures, by name.
    captures: IndexMap<Def, String>,
    /// How many times each binding was bound.
    instances: IndexMap<Def, u32>,
    /// Each binding as it was bound, in order.
    bound: Vec<Def>,
    /// The instance of each local at the end of its scope.
    ended: IndexMap<Def, u32>,
    /// The bindings each open scope declares, innermost last.
    scopes: Vec<Vec<Def>>,
    /// The open statements and scopes, innermost last.
    regions: Vec<Region>,
    /// The first region of this body: one before it is the enclosing body's.
    own_regions_from: u32,
    /// The parameters of a contracted function's twin, as the function's own.
    aliases: IndexMap<Def, Def>,
    /// Each [`Bound::Operand`] local holding a place it does not move: the
    /// place it names.
    operand_places: IndexMap<Def, Place>,
    /// Each [`Bound::Operand`] local holding an affine temporary: the
    /// temporary, which a borrow of the local borrows.
    operand_temporaries: IndexMap<Def, &'t TirExpr>,
    /// The scope of the source `let` being walked, which the temporaries it
    /// keeps borrowed live as long as, whatever blocks a desugaring adds.
    let_scope: Option<Region>,
    /// Inside a closure body, the captures it makes a `&mut` use of.
    disturbed_captures: IndexSet<Def>,
    /// The state each enclosing loop's `break`s and `continue`s carry to where
    /// they jump, innermost last.
    loops: Vec<LoopJumps>,
    /// Each enclosing labeled block, by its label and its block, with the
    /// state its `break`s carry to its end, innermost last.
    labels: Vec<(String, usize, Option<Flow>)>,
    /// The state each `return` of the body leaves it in.
    returned: Option<Flow>,
    suppress: u32,
}

impl<'a, 'c, 't> MoveWalker<'a, 'c, 't> {
    fn new(
        checker: &'c mut TirChecker<'a>,
        affine_params: &'t [TypeId],
        drop_self: Option<Def>,
        frame: u32,
        locals: IndexMap<Def, &'t TirLocal>,
    ) -> Self {
        MoveWalker {
            checker,
            affine_params,
            drop_self,
            locals,
            frame,
            environment: Vec::new(),
            in_closure: false,
            decomposed: IndexSet::default(),
            flow: Flow::default(),
            guard_bindings: IndexSet::default(),
            captures: IndexMap::default(),
            instances: IndexMap::default(),
            bound: Vec::new(),
            ended: IndexMap::default(),
            scopes: Vec::new(),
            regions: Vec::new(),
            own_regions_from: 0,
            aliases: IndexMap::default(),
            operand_places: IndexMap::default(),
            operand_temporaries: IndexMap::default(),
            let_scope: None,
            disturbed_captures: IndexSet::default(),
            loops: Vec::new(),
            labels: Vec::new(),
            returned: None,
            suppress: 0,
        }
    }

    /// A walker of a body nested in this one, which sees the state here.
    fn sub_walker(&mut self) -> MoveWalker<'a, '_, 't> {
        let mut inner = MoveWalker::new(
            &mut *self.checker,
            self.affine_params,
            self.drop_self,
            self.frame,
            self.locals.clone(),
        );
        inner.environment.clone_from(&self.environment);
        inner.in_closure = self.in_closure;
        inner.flow.clone_from(&self.flow);
        inner.guard_bindings.clone_from(&self.guard_bindings);
        inner.instances.clone_from(&self.instances);
        inner.ended.clone_from(&self.ended);
        inner.regions.clone_from(&self.regions);
        inner.own_regions_from = self.own_regions_from;
        inner.let_scope = self.let_scope;
        inner.aliases.clone_from(&self.aliases);
        inner.operand_places.clone_from(&self.operand_places);
        inner
            .operand_temporaries
            .clone_from(&self.operand_temporaries);
        inner.suppress = self.suppress;
        inner
    }
}

impl<'t> MoveWalker<'_, '_, 't> {
    fn sem(&self) -> &Semantics {
        self.checker.sem
    }

    fn is_affine(&self, type_id: TypeId) -> bool {
        self.sem().is_affine(type_id, self.affine_params)
    }

    fn is_reference(&self, type_id: TypeId) -> bool {
        self.sem().types.represented_ref_kind(type_id).is_some()
    }

    fn is_mut_ref(&self, type_id: TypeId) -> bool {
        self.sem().types.represents_mut_ref(type_id)
    }

    fn is_never(&self, type_id: TypeId) -> bool {
        self.sem().types.is_never(type_id)
    }

    fn may_hold_reference(&self, type_id: TypeId) -> bool {
        self.sem().may_hold_reference(type_id)
    }

    fn type_name(&self, type_id: TypeId) -> String {
        self.sem().types.name(type_id)
    }

    /// The type of the local `def`, if it is one.
    fn local_type(&self, def: Def) -> Option<TypeId> {
        self.locals.get(&def).map(|local| local.type_id)
    }

    fn report(&mut self, kind: MoveError, span: Span) {
        if self.suppress == 0 {
            self.checker.push(kind, span);
        }
    }

    fn local(&self, index: u32) -> Def {
        let def = Def::Local {
            frame: self.frame,
            index,
        };
        self.aliases.get(&def).copied().unwrap_or(def)
    }

    /// A contracted function: its clauses, `body` up to the call it ends with,
    /// and then the body of `twin`, whose parameters are `params`.
    fn visit_contracted(&mut self, params: &[TirParam], body: &'t TirBlock, twin: &'t TirFunction) {
        let (forward, clauses) = body
            .stmts
            .split_last()
            .expect("a contracted body ends calling its twin");
        assert!(
            matches!(
                &forward.kind,
                TirStmtKind::Return {
                    value: Some(TirExpr {
                        kind: TirExprKind::Call { .. },
                        ..
                    })
                } | TirStmtKind::Expr(TirExpr {
                    kind: TirExprKind::Call { .. },
                    ..
                })
            ),
            "a contracted body ends calling its twin"
        );
        let twin_body = twin.body.as_ref().expect("a twin has the body");
        self.in_scope(|walker| {
            for clause in clauses {
                walker.forming_nothing(|walker| walker.visit_stmt(clause));
            }
            let frame = walker.checker.open_frame();
            for (theirs, ours) in twin.params.iter().zip(params) {
                walker.aliases.insert(
                    Def::Local {
                        frame,
                        index: theirs.local_index,
                    },
                    walker.local(ours.local_index),
                );
            }
            walker.frame = frame;
            walker.locals.extend(
                (0u32..)
                    .zip(&twin.locals)
                    .map(|(index, local)| (Def::Local { frame, index }, local)),
            );
            walker.visit_block(twin_body);
        });
    }

    /// The moved place overlapping `def.path`, if any: the place itself, one
    /// inside it, or one holding it.
    fn moved_overlap(&self, def: Def, path: &[String]) -> Option<Span> {
        self.moves_overlapping(def, path)
            .next()
            .map(|event| event.span)
    }

    /// Each move of a place of `def` overlapping `path`.
    fn moves_overlapping<'s>(
        &'s self,
        def: Def,
        path: &'s [String],
    ) -> impl Iterator<Item = Event> + 's {
        self.flow
            .moved
            .iter()
            .filter(move |((moved_def, moved_path), _)| {
                *moved_def == def && overlap(moved_path, path)
            })
            .flat_map(|(_, events)| events.iter().copied())
    }

    /// A move or a `&mut` use at `span`, happening now.
    fn event(&mut self, span: Span) -> Event {
        let serial = self.checker.events;
        self.checker.events += 1;
        Event { span, serial }
    }

    /// The place `expr` names, if it names one.
    fn place(&mut self, expr: &TirExpr) -> Option<Place> {
        let mut place = match &expr.kind {
            TirExprKind::Local { index, .. }
                if let Some(named) = self.operand_places.get(&self.local(*index)) =>
            {
                Place {
                    root_span: expr.span,
                    ..named.clone()
                }
            }
            TirExprKind::Local { index, name } => Place {
                def: self.local(*index),
                name: name.clone(),
                root_span: expr.span,
                fields: Vec::new(),
                through_reference: false,
            },
            TirExprKind::Capture { index, name } => Place {
                def: self.environment[*index as usize],
                name: name.clone(),
                root_span: expr.span,
                fields: Vec::new(),
                through_reference: false,
            },
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => Place {
                def: self.checker.global(module_source, name),
                name: name.clone(),
                root_span: expr.span,
                fields: Vec::new(),
                through_reference: false,
            },
            TirExprKind::FieldAccess {
                expr: base,
                field_name,
                ..
            } => {
                let mut place = self.place(base)?;
                place.through_reference |= self.is_reference(base.type_id);
                place.fields.push(field_name.clone());
                place
            }
            _ => return None,
        };
        place.through_reference |= expr.marks().via_reference;
        Some(place)
    }

    fn read(&mut self, place: &Place) {
        self.local_use(place);
        if let Some(moved_at) = self.moved_overlap(place.def, &place.fields) {
            self.report(
                MoveError::UseAfterMove {
                    name: place.name.clone(),
                    moved_at,
                },
                place.root_span,
            );
        }
    }

    /// Note the place's def as a capture where it is one, and check what it
    /// holds is live.
    fn local_use(&mut self, place: &Place) {
        self.note_capture(place.def, &place.name);
        self.refuse_dangling(place.def, &place.name, place.root_span);
    }

    fn note_capture(&mut self, def: Def, name: &str) {
        if matches!(def, Def::Local { .. }) && !self.is_own_local(def) {
            self.captures.insert(def, name.to_string());
        }
    }

    /// Refuse a read of `holder` once a def it refers into moved or dropped.
    fn refuse_dangling(&mut self, holder: Def, name: &str, span: Span) {
        let Some(owners) = self.flow.holders.get(&holder) else {
            return;
        };
        let gone = owners
            .iter()
            .find_map(|(owner, site)| self.site_gone(holder, owner, site));
        if let Some((owner, gone)) = gone {
            self.report(
                MoveError::DanglingReference {
                    holder: format!("`{name}`"),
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
    fn refuse_dangling_value(&mut self, expr: &TirExpr, construct: &str) {
        let holder = Def::Temp(node(expr));
        let gone = self
            .owners_of(expr)
            .iter()
            .find_map(|(owner, site)| self.site_gone(holder, owner, site));
        if let Some((owner, gone)) = gone {
            self.report(
                MoveError::DanglingReference {
                    holder: format!("the value of this {construct}"),
                    owner,
                    gone,
                },
                expr.span,
            );
            // What holds the value afterwards holds the one error, reported.
            // A probe reports nothing, so the walk after it must report it.
            if self.suppress == 0 {
                self.checker.dangled.insert(node(expr));
            }
        }
    }

    /// The affine owner's name, and why it no longer holds what `holder` reads
    /// through it, if it does not.
    fn site_gone(&self, holder: Def, owner: &Owner, site: &OwnerSite) -> Option<(String, Gone)> {
        if !site.affine {
            return None;
        }
        let gone = site.gone.or_else(|| match site.region {
            Some(region) => self
                .temporary_gone(region)
                .or_else(|| self.disturbed_since(holder, owner, &site.elsewhere)),
            None => self.owner_gone(holder, owner, &site.elsewhere),
        })?;
        Some((site.name.clone(), gone))
    }

    /// `owners`, read out of `holder` here: one gone here stays gone, and only
    /// a `&mut` use from here on disturbs the rest.
    fn settle(&self, owners: Owners, holder: Def) -> Owners {
        let mut settled = Owners::default();
        for (mut owner, mut site) in owners {
            match self.site_gone(holder, &owner, &site) {
                Some((_, gone)) => site.gone = Some(gone),
                None => owner.since = self.checker.events,
            }
            merge_owners(&mut settled, Owners::from_iter([(owner, site)]));
        }
        settled
    }

    /// Visit a call's operands in order. A later one may move or refill what
    /// an earlier one refers into, so each but the last is formed where it is
    /// evaluated, and settled once the last is: the call reads each as it was.
    /// Answers the operands formed, for [`Self::past_call`].
    fn visit_operands(&mut self, operands: impl Iterator<Item = &'t TirExpr>) -> Vec<usize> {
        let mut formed = Vec::new();
        let mut operands = operands.peekable();
        while let Some(operand) = operands.next() {
            self.visit(operand);
            if operands.peek().is_some() {
                let id = node(operand);
                self.form(id, |walker| walker.owners_of(operand));
                formed.push(id);
            }
        }
        for &id in &formed {
            let owners = self.flow.formed.shift_remove(&id).expect("formed above");
            let settled = self.settle(owners, Def::Temp(id));
            self.flow.formed.insert(id, settled);
        }
        formed
    }

    /// The operands `formed` past their call's own `&mut` uses, which are
    /// the borrows they make rather than uses disturbing them.
    fn past_call(&mut self, formed: &[usize]) {
        let now = self.checker.events;
        for id in formed {
            let owners = self
                .flow
                .formed
                .shift_remove(id)
                .expect("`visit_operands` formed it");
            let advanced = owners
                .into_iter()
                .map(|(mut owner, site)| {
                    if site.gone.is_none() {
                        owner.since = now;
                    }
                    (owner, site)
                })
                .collect();
            self.flow.formed.insert(*id, advanced);
        }
    }

    /// Record on this path what the value of the branch, labeled block,
    /// closure or operand `id` refers into: `owners`, which reads `id` as not
    /// formed yet.
    fn form(&mut self, id: usize, owners: impl FnOnce(&mut Self) -> Owners) {
        self.flow.formed.shift_remove(&id);
        let owners = owners(self);
        self.flow.formed.insert(id, owners);
    }

    /// Why `owner` no longer holds what `holder` reads through it, if it does
    /// not, `elsewhere` being the events it is past.
    fn owner_gone(&self, holder: Def, owner: &Owner, elsewhere: &IndexSet<u32>) -> Option<Gone> {
        if self.instance(owner.def) != owner.instance
            || self.ended.get(&owner.def) == Some(&owner.instance)
        {
            return Some(Gone::Ended);
        }
        if let Some(moved) = self
            .moves_overlapping(owner.def, &owner.path)
            .find(|event| !elsewhere.contains(&event.serial))
        {
            return Some(Gone::Moved(moved.span));
        }
        self.disturbed_since(holder, owner, elsewhere)
    }

    /// The `&mut` use, not through `holder`, that may have moved what `holder`
    /// reads through `owner` out since it took the reference.
    fn disturbed_since(
        &self,
        holder: Def,
        owner: &Owner,
        elsewhere: &IndexSet<u32>,
    ) -> Option<Gone> {
        self.flow
            .disturbances
            .get(&owner.def)?
            .iter()
            .find(|d| {
                d.at.serial >= owner.since
                    && !elsewhere.contains(&d.at.serial)
                    && d.via != holder
                    && overlap(&d.path, &owner.path)
            })
            .map(|d| Gone::Disturbed(d.at.span))
    }

    /// A `&mut` use of the place `expr` writes through: of the def it is
    /// rooted in, and of each affine local or temporary that def writes
    /// through to.
    fn disturb(&mut self, expr: &TirExpr) {
        let Some(via) = self.write_root(expr) else {
            return;
        };
        let path: Vec<String> = self
            .place(expr)
            .map(|place| place.fields)
            .unwrap_or_default();
        let at = self.event(expr.span);
        let mut places = vec![(via, path, false)];
        if let Some(owners) = self.flow.holders.get(&via) {
            places.extend(
                owners
                    .iter()
                    .filter(|(_, site)| site.writes)
                    .map(|(owner, site)| (owner.def, owner.path.clone(), site.region.is_some())),
            );
        }
        for (def, path, temporary) in places {
            if !temporary {
                if !self.owns_drop_glue(def) {
                    continue;
                }
                if !self.is_own_local(def) {
                    self.disturbed_captures.insert(def);
                }
            }
            self.flow
                .disturbances
                .entry(def)
                .or_default()
                .push(Disturbance { via, path, at });
        }
    }

    fn instance(&self, def: Def) -> u32 {
        self.instances.get(&def).copied().unwrap_or(0)
    }

    /// The place `path` into `def` as it stands now.
    fn owner(&self, def: Def, path: Vec<String>) -> Owner {
        Owner {
            def,
            path,
            instance: self.instance(def),
            since: self.checker.events,
        }
    }

    /// A by-value use of the place `expr` names, whose value is affine.
    fn consume(&mut self, expr: &TirExpr, place: &Place) {
        self.local_use(place);
        let name = place.name.clone();
        let span = place.root_span;
        if matches!(place.def, Def::Global(_)) {
            self.report(MoveError::GlobalByValue { name }, span);
            return;
        }
        if place.through_reference {
            let type_name = self.type_name(expr.type_id);
            self.report(MoveError::MoveOutOfReference { type_name }, expr.span);
            return;
        }
        if self.guard_bindings.contains(&place.def) {
            self.report(MoveError::GuardMove { name }, span);
            return;
        }
        if !self.is_own_local(place.def) {
            self.report(MoveError::CapturedMove { name }, span);
            return;
        }
        if let Some(moved_at) = self.moved_overlap(place.def, &place.fields) {
            self.report(MoveError::UseAfterMove { name, moved_at }, span);
            return;
        }
        if place.fields.is_empty()
            && Some(place.def) == self.drop_self
            && !self.decomposed.contains(&node(expr))
        {
            let type_name = self.type_name(expr.type_id);
            self.report(MoveError::DropSelfMove { type_name }, span);
            return;
        }
        self.refuse_move_out_of_drop(expr);
        let moved = self.event(span);
        self.flow
            .moved
            .entry((place.def, place.fields.clone()))
            .or_default()
            .push(moved);
    }

    /// Refuse a move of the field `expr` names out of a holder whose type
    /// implements `Drop`, at any depth. The `self` of a `Drop::drop` body is the
    /// one holder a field may leave: what `drop` leaves behind drops field by
    /// field.
    fn refuse_move_out_of_drop(&mut self, mut expr: &TirExpr) {
        while let TirExprKind::FieldAccess { expr: holder, .. } = &expr.kind {
            if !self.is_drop_self(holder) && self.type_implements_drop(holder.type_id) {
                let type_name = self.type_name(holder.type_id);
                self.report(MoveError::DropPartialMove { type_name }, expr.span);
            }
            expr = holder;
        }
    }

    /// Refuse a by-value `self` copied out of the reference written as the
    /// call's `receiver`, past a `&mut` at any depth: the call would act on a
    /// copy where `&mut` names the value itself. A copy out of `&`s alone
    /// stands, since nothing tells it from the referent, and an affine one is a
    /// move out of a reference, refused where it is read.
    fn refuse_self_copied_out_of_mut(&mut self, func: &FunctionRef, receiver: &TirExpr) {
        let mut written = receiver;
        while !written.marks().self_out_of_reference {
            match &written.kind {
                TirExprKind::Move { expr }
                | TirExprKind::Cast { expr, .. }
                | TirExprKind::Unary {
                    op: TirUnaryOp::Deref,
                    expr,
                } => written = expr,
                _ => return,
            }
        }
        let (kinds, referent) = self.sem().types.reference_path(written.type_id);
        if self.is_affine(referent) || !kinds.contains(&RefKind::Mut) {
            return;
        }
        let method = func
            .method_info
            .as_ref()
            .expect("a receiver is a method's")
            .method_name
            .clone();
        let receiver = self.type_name(written.type_id);
        self.report(
            MoveError::SelfCopiedOutOfMutReference { method, receiver },
            written.span,
        );
    }

    /// Whether `ty`, or the type a newtype over it represents, implements
    /// `Drop`: a newtype inherits its base's.
    fn type_implements_drop(&self, ty: TypeId) -> bool {
        let types = &self.sem().types;
        let head = types.representation_head(ty);
        types
            .nominal_def(head)
            .is_some_and(|def| self.checker.drops.implements(self.sem(), def))
    }

    fn is_drop_self(&self, expr: &TirExpr) -> bool {
        matches!(expr.kind, TirExprKind::Local { index, .. } if Some(self.local(index)) == self.drop_self)
    }

    /// Refuse a by-value `pattern` that moves an affine part out of a value
    /// whose type implements `Drop`, at any depth, as
    /// [`Self::refuse_move_out_of_drop`] refuses the field move. `scrutinee`
    /// is what the pattern matches: the `self` of a `Drop::drop` body may
    /// still give up its own fields.
    fn refuse_destructured_drop(&mut self, pattern: &TirPattern, scrutinee: &TirExpr) {
        let scrutinee = match &scrutinee.kind {
            TirExprKind::Move { expr } => expr,
            _ => scrutinee,
        };
        let own_self = self.is_drop_self(scrutinee);
        self.refuse_destructured_drop_at(pattern, own_self);
    }

    fn refuse_destructured_drop_at(&mut self, pattern: &TirPattern, own_self: bool) {
        match pattern {
            TirPattern::Struct {
                struct_type,
                fields,
                span,
                ..
            } => {
                if !own_self && fields.iter().any(|field| self.binds_affine(&field.pattern)) {
                    self.refuse_destructured_part(*struct_type, *span);
                }
                for field in fields {
                    self.refuse_destructured_drop_at(&field.pattern, false);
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
                    self.refuse_destructured_drop_at(binding, false);
                }
            }
            TirPattern::Tuple(elements, _) => {
                for element in elements {
                    self.refuse_destructured_drop_at(element, false);
                }
            }
            TirPattern::Or(alternatives) => {
                for alternative in alternatives {
                    self.refuse_destructured_drop_at(alternative, own_self);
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

    /// Refuse the part a pattern moves out of `ty`, where `ty` implements
    /// `Drop`.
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
    /// an object the def no longer holds: one into a refilled place at or
    /// below where it moved, or one below `place`. One above a move names an
    /// object the assignment writes in place.
    fn assign_place(&mut self, place: &Place, at: Span) {
        let def = place.def;
        let mut refilled = Vec::new();
        self.flow.moved.retain(|(moved_def, moved_path), events| {
            let inside = *moved_def == def
                && moved_path.len() >= place.fields.len()
                && overlap(moved_path, &place.fields);
            if inside {
                refilled.extend(events.iter().map(|event| (moved_path.clone(), *event)));
            }
            !inside
        });
        let instance = self.instance(def);
        // A value formed on this path is read through as one held is.
        let owner_sets = self
            .flow
            .holders
            .values_mut()
            .chain(self.flow.formed.values_mut());
        for (owner, site) in owner_sets.flat_map(|owners| owners.iter_mut()) {
            if owner.def != def || owner.instance != instance || site.gone.is_some() {
                continue;
            }
            site.gone = refilled
                .iter()
                .find(|(moved, event)| {
                    moved.len() <= owner.path.len()
                        && overlap(moved, &owner.path)
                        && !site.elsewhere.contains(&event.serial)
                })
                .map(|(_, event)| Gone::Moved(event.span))
                .or_else(|| {
                    (owner.path.len() > place.fields.len() && overlap(&owner.path, &place.fields))
                        .then_some(Gone::Replaced(at))
                });
        }
    }

    /// Visit `expr`, whose value is read.
    fn visit(&mut self, expr: &'t TirExpr) {
        self.walk(expr);
        if let Some(construct) = block_form(expr) {
            self.refuse_dangling_value(expr, construct);
        }
    }

    /// Walk `expr`. A read the ownership pass marked a move takes the place it
    /// reads; any other place is read.
    fn walk(&mut self, expr: &'t TirExpr) {
        let fallback = self.enter_fallback(expr);
        self.walk_value(expr);
        if let Some(enclosing) = fallback {
            self.checker.in_fallback = enclosing;
        }
    }

    /// Note the destructuring assignment `expr` falls back as, where it does
    /// and has a cause to note, answering what was noted before.
    #[allow(clippy::option_option)]
    fn enter_fallback(&mut self, expr: &TirExpr) -> Option<Option<NotedFallback>> {
        if self
            .checker
            .in_fallback
            .as_ref()
            .is_some_and(|f| f.at == expr.span)
        {
            return None;
        }
        let site = self.checker.fallbacks.get(&expr.span)?;
        let noted = match &site.cause {
            Some(DestructuringFallback::ReferenceReadable) | None => None,
            Some(cause) => Some(NotedFallback {
                at: expr.span,
                target_reads: site.target_reads.clone(),
                note: cause.note(),
            }),
        };
        Some(std::mem::replace(&mut self.checker.in_fallback, noted))
    }

    fn walk_value(&mut self, expr: &'t TirExpr) {
        if let TirExprKind::Move { expr: moved } = &expr.kind {
            if let Some(place) = self.place(moved) {
                self.consume(moved, &place);
            } else {
                self.walk(moved);
                let type_name = self.type_name(moved.type_id);
                self.report(MoveError::MoveOutOfReference { type_name }, moved.span);
            }
            return;
        }
        if let Some(place) = self.place(expr) {
            self.read(&place);
            return;
        }
        if self.is_affine(expr.type_id) {
            let statement = self
                .regions
                .iter()
                .rev()
                .find(|region| region.kind != RegionKind::Scope)
                .copied();
            let walked_in = WalkedIn {
                statement,
                scope: self.let_scope.or_else(|| self.innermost(RegionKind::Scope)),
            };
            self.checker
                .walked_in
                .insert(Def::Temp(node(expr)), walked_in);
        }
        match &expr.kind {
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
            TirExprKind::Closure {
                params,
                body,
                captures,
                body_locals,
                ..
            } => {
                let environment = captures
                    .iter()
                    .map(|capture| match capture.source {
                        CaptureSource::Local(index) => self.local(index),
                        CaptureSource::Capture(slot) => self.environment[slot as usize],
                    })
                    .collect();
                self.visit_closure(expr, params, body, environment, body_locals);
            }
            TirExprKind::Assign { target, value } => self.visit_assign(target, value),
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                value,
            } => {
                self.visit(value);
                let owners = self.owners_of(value);
                let def = self.checker.global(module_source, name);
                self.rebind(def, owners);
            }
            TirExprKind::Call { func, args, .. } => {
                // An assert's failure message reads what the source never
                // wrote, and tells a moved operand apart itself.
                let message = func.template.is_some()
                    && func.template
                        == self
                            .sem()
                            .types
                            .compiler_items()
                            .template(CompilerItem::AssertFailed);
                self.suppress += u32::from(message);
                let formed = self.visit_operands(args.iter().map(|arg: &CallArg| &arg.expr));
                self.suppress -= u32::from(message);
                if let Some(receiver) = args.iter().next() {
                    self.refuse_self_copied_out_of_mut(func, &receiver.expr);
                }
                let callee = callee_def(func);
                let args: Vec<&TirExpr> = args.iter().map(|arg: &CallArg| &arg.expr).collect();
                let writes = if is_index_assign(func, self.sem().types.compiler_items()) {
                    CallWrites::ElementOfReceiver
                } else {
                    CallWrites::Through
                };
                self.store_through_call(callee, &args, writes);
                self.past_call(&formed);
            }
            TirExprKind::IndirectCall { callee, args } => {
                let formed = self.visit_operands(std::iter::once(&**callee).chain(args));
                let args: Vec<&TirExpr> = args.iter().collect();
                self.store_through_call(None, &args, CallWrites::Through);
                // A closure writes through to what it captures.
                self.disturb(callee);
                self.past_call(&formed);
            }
            TirExprKind::WithHandler { bindings, body, .. } => {
                let mut bundles = IndexSet::default();
                for binding in bindings {
                    // A bundle's bindings each carry the one handler value.
                    if binding
                        .bundle_group
                        .is_none_or(|group| bundles.insert(group))
                    {
                        self.visit(&binding.handler);
                    }
                }
                self.visit_block(body);
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                destructure,
                body,
                ..
            } => {
                self.visit(iterable);
                for stmt in destructure {
                    self.visit_stmt(stmt);
                }
                self.visit(body);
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
            | TirExprKind::Local { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::GlobalVarGet { .. }
            | TirExprKind::Move { .. } => {}
            TirExprKind::Binary { left, right, .. } => {
                self.visit(left);
                self.visit(right);
            }
            TirExprKind::Index { expr: base, index } => {
                self.visit(base);
                self.visit(index);
            }
            TirExprKind::Unary { expr: operand, .. }
            | TirExprKind::Cast { expr: operand, .. }
            | TirExprKind::FieldAccess { expr: operand, .. }
            | TirExprKind::TupleSpread { expr: operand }
            | TirExprKind::TupleZip { expr: operand }
            | TirExprKind::TupleLen { expr: operand }
            | TirExprKind::VariantTag { expr: operand }
            | TirExprKind::VariantTest { expr: operand, .. }
            | TirExprKind::VariantPayload { expr: operand, .. }
            | TirExprKind::ListViewOf { value: operand, .. }
            | TirExprKind::Widen { value: operand }
            | TirExprKind::TypePackExpansion {
                call_expr: operand, ..
            } => self.visit(operand),
            TirExprKind::CmRawCall { args, .. }
            | TirExprKind::TupleLiteral { elements: args }
            | TirExprKind::ArrayLiteral { elements: args } => {
                for arg in args {
                    self.visit(arg);
                }
            }
            TirExprKind::StructLiteral { fields, spread, .. } => {
                for field in fields {
                    self.visit(&field.value);
                }
                // What the literal does not list is read out of `..base`.
                if let Some(spread) = spread
                    && self.type_implements_drop(expr.type_id)
                {
                    let type_name = self.type_name(expr.type_id);
                    self.report(MoveError::DropSpread { type_name }, *spread);
                }
            }
            TirExprKind::VariantConstruct { payload, .. } => {
                if let Some(payload) = payload {
                    self.visit(payload);
                }
            }
        }
    }

    /// A closure body is a body of its own, which captures by reference: it
    /// sees what the frame moved before it, and moves only its own locals.
    fn visit_closure(
        &mut self,
        closure: &'t TirExpr,
        params: &'t [TirLocal],
        body: &'t TirExpr,
        environment: Vec<Def>,
        body_locals: &'t [TirLocal],
    ) {
        let frame = self.checker.open_frame();
        let outside_params: Vec<(Def, String)> = (0u32..)
            .zip(params)
            .filter(|(_, p)| self.is_mut_ref(p.type_id))
            .map(|(index, p)| (Def::Local { frame, index }, p.name.clone()))
            .collect();
        let mut inner = self.sub_walker();
        inner.frame = frame;
        inner.environment = environment;
        inner.in_closure = true;
        inner.locals.extend(
            (0u32..)
                .zip(params.iter().chain(body_locals))
                .map(|(index, local)| (Def::Local { frame, index }, local)),
        );
        inner.own_regions_from = inner.checker.regions_opened;
        inner.in_region(RegionKind::Statement, |inner| {
            inner.visit(body);
            if !matches!(body.kind, TirExprKind::Block(_)) {
                inner.refuse_returned(body);
            }
        });
        let mut outside = outside_params;
        outside.extend(
            inner
                .captures
                .iter()
                .map(|(def, name)| (*def, name.clone())),
        );
        inner.refuse_escapes(&outside);

        let MoveWalker {
            flow: Flow { mut holders, .. },
            captures,
            disturbed_captures,
            ..
        } = inner;
        let mut owners = Owners::default();
        for (def, name) in captures {
            // What the body stored in the capture outlives the call.
            let stored: Owners = holders
                .shift_remove(&def)
                .unwrap_or_default()
                .into_iter()
                .filter(
                    |(owner, _)| !matches!(owner.def, Def::Local { frame: f, .. } if f == frame),
                )
                .collect();
            if !stored.is_empty() {
                merge_owners(self.flow.holders.entry(def).or_default(), stored);
            }
            if let Some(held) = self.flow.holders.get(&def) {
                merge_owners(&mut owners, held.clone());
            }
            let writes = disturbed_captures.contains(&def);
            let site = OwnerSite {
                affine: self.owns_drop_glue(def),
                name: format!("`{name}`"),
                region: None,
                span: closure.span,
                writes,
                gone: None,
                elsewhere: IndexSet::default(),
            };
            if site.matters() {
                owners.insert(self.owner(def, Vec::new()), site);
            }
            if !self.is_own_local(def) {
                self.captures.insert(def, name);
                if writes {
                    self.disturbed_captures.insert(def);
                }
            }
        }
        self.flow.formed.insert(node(closure), owners);
    }

    /// Whether a reference into a value of `ty` is guarded: dropping or moving
    /// the value acts on something, so a reference into it may outlive what it
    /// read.
    fn carries_drop_glue(&self, ty: TypeId) -> bool {
        self.checker
            .drops
            .carried_by(self.sem(), ty, self.affine_params)
    }

    fn owns_drop_glue(&self, def: Def) -> bool {
        self.local_type(def)
            .is_some_and(|ty| self.carries_drop_glue(ty))
    }

    fn visit_assign(&mut self, target: &'t TirExpr, value: &'t TirExpr) {
        self.visit(value);
        let owners = self.owners_of(value);
        self.write_place(target, owners);
    }

    fn write_place(&mut self, target: &'t TirExpr, owners: Owners) {
        match self.place(target) {
            Some(place) if place.fields.is_empty() => {
                self.note_capture(place.def, &place.name);
                self.rebind(place.def, owners);
            }
            _ => {
                for def in self.write_targets(target) {
                    self.store(def, &owners);
                }
            }
        }
        match self.place(target) {
            Some(place) => self.assign_place(&place, target.span),
            None => self.visit(target),
        }
    }

    /// A whole def takes a new value, referring into `owners` alone.
    fn rebind(&mut self, def: Def, owners: Owners) {
        if self.refuse_global_store(def, &owners) {
            return;
        }
        if owners.is_empty() {
            self.flow.holders.shift_remove(&def);
        } else {
            self.flow.holders.insert(def, owners);
        }
    }

    /// The def `def` may now refer into `owners` too, other than itself.
    fn store(&mut self, def: Def, owners: &Owners) {
        if owners.is_empty() || self.refuse_global_store(def, owners) {
            return;
        }
        let into = self.flow.holders.entry(def).or_default();
        for (owner, site) in owners {
            if owner.def != def {
                into.entry(owner.clone()).or_insert_with(|| site.clone());
            }
        }
    }

    /// Refuse a store of a reference into an affine local in a global, which
    /// outlives every local. True where `def` is a global.
    fn refuse_global_store(&mut self, def: Def, owners: &Owners) -> bool {
        let Def::Global(index) = def else {
            return false;
        };
        if let Some(site) = owners.values().find(|site| site.affine) {
            let span = site.span;
            let global = self.checker.globals[index as usize].1.clone();
            self.report(
                MoveError::GlobalHoldsReference {
                    global,
                    owner: site.name.clone(),
                },
                span,
            );
        }
        true
    }

    /// The def a write through `expr` starts from: through fields, elements,
    /// references, and the receivers of calls that may hand back a reference
    /// into them.
    fn write_root(&mut self, expr: &TirExpr) -> Option<Def> {
        match &expr.kind {
            TirExprKind::Local { index, .. } => Some(self.local(*index)),
            TirExprKind::Capture { index, .. } => Some(self.environment[*index as usize]),
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => Some(self.checker.global(module_source, name)),
            TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::Index { expr: inner, .. }
            | TirExprKind::Unary { expr: inner, .. }
            | TirExprKind::Cast { expr: inner, .. }
            | TirExprKind::Move { expr: inner }
            | TirExprKind::Widen { value: inner } => self.write_root(inner),
            TirExprKind::Call { func, args, .. } if func.method_info.is_some() => args
                .first()
                .and_then(|receiver| self.write_root(&receiver.expr)),
            _ => None,
        }
    }

    /// The defs a write through `target` may land in: its root, and what the
    /// root refers into.
    fn write_targets(&mut self, target: &TirExpr) -> IndexSet<Def> {
        let mut targets = IndexSet::default();
        let Some(def) = self.write_root(target) else {
            return targets;
        };
        targets.insert(def);
        let mut at = 0;
        while at < targets.len() {
            if let Some(owners) = self.flow.holders.get(&targets[at]) {
                for owner in owners.keys() {
                    targets.insert(owner.def);
                }
            }
            at += 1;
        }
        targets
    }

    /// A call may store what its operands hand it through each `&mut` it
    /// takes.
    fn store_through_call(
        &mut self,
        callee: Option<DefId>,
        args: &[&'t TirExpr],
        writes: CallWrites,
    ) {
        let through: Vec<(usize, &TirExpr)> = args
            .iter()
            .enumerate()
            .filter(|(_, arg)| self.is_mut_ref(arg.type_id))
            .map(|(i, arg)| (i, *arg))
            .collect();
        let stores: Vec<(IndexSet<Def>, Owners)> = through
            .iter()
            .map(|&(at, target)| {
                let owners = self.operands_owners(callee, args, Destination::Through(at));
                (self.write_targets(target), owners)
            })
            .collect();
        for &(at, target) in &through {
            // `a[i] = v` replaces an element in place, as an assignment does.
            if !(at == 0 && writes == CallWrites::ElementOfReceiver) {
                self.disturb(target);
            }
        }
        for (targets, owners) in stores {
            for def in targets {
                if self
                    .local_type(def)
                    .is_none_or(|ty| self.may_hold_reference(ty))
                {
                    self.store(def, &owners);
                }
            }
        }
    }

    /// What the value of `expr` refers into.
    fn owners_of(&mut self, expr: &TirExpr) -> Owners {
        if !self.may_hold_reference(expr.type_id) || self.checker.dangled.contains(&node(expr)) {
            return Owners::default();
        }
        if let Some(formed) = self.flow.formed.get(&node(expr)) {
            return formed.clone();
        }
        let mut owners = Owners::default();
        match &expr.kind {
            TirExprKind::Local { .. }
            | TirExprKind::Capture { .. }
            | TirExprKind::GlobalVarGet { .. }
            | TirExprKind::FieldAccess { .. }
            | TirExprKind::Index { .. } => match self.place_root(expr) {
                // The value is formed at this read, which a `&mut` use through
                // the holder before it does not disturb.
                Some(def) => {
                    if let Some(held) = self.flow.holders.get(&def) {
                        owners = self.settle(held.clone(), def);
                    }
                }
                None => match &expr.kind {
                    TirExprKind::FieldAccess { expr: base, .. }
                    | TirExprKind::Index { expr: base, .. } => owners = self.owners_of(base),
                    _ => unreachable!("a local, a capture or a global is a place root"),
                },
            },
            TirExprKind::Move { expr: inner }
            | TirExprKind::Cast { expr: inner, .. }
            | TirExprKind::TupleSpread { expr: inner }
            | TirExprKind::VariantPayload { expr: inner, .. }
            | TirExprKind::ListViewOf { value: inner, .. }
            | TirExprKind::Widen { value: inner }
            | TirExprKind::TypePackExpansion {
                call_expr: inner, ..
            } => owners = self.owners_of(inner),
            TirExprKind::Unary { op, expr: inner } => match op {
                TirUnaryOp::Ref => owners = self.reference_owners(inner, false),
                TirUnaryOp::MutRef => owners = self.reference_owners(inner, true),
                TirUnaryOp::Neg | TirUnaryOp::Not | TirUnaryOp::BitNot | TirUnaryOp::Deref => {
                    owners = self.owners_of(inner);
                }
            },
            TirExprKind::Call { func, args, .. } => {
                let args: Vec<&TirExpr> = args.iter().map(|arg| &arg.expr).collect();
                owners = self.operands_owners(callee_def(func), &args, Destination::Result);
            }
            TirExprKind::IndirectCall { callee, args } => {
                owners = self.owners_of(callee);
                let args: Vec<&TirExpr> = args.iter().collect();
                merge_owners(
                    &mut owners,
                    self.operands_owners(None, &args, Destination::Result),
                );
            }
            TirExprKind::StructLiteral { fields, .. } => {
                for field in fields {
                    let held = self.owners_of(&field.value);
                    merge_owners(&mut owners, held);
                }
            }
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                for element in elements {
                    let held = self.owners_of(element);
                    merge_owners(&mut owners, held);
                }
            }
            TirExprKind::VariantConstruct {
                payload: Some(payload),
                ..
            } => owners = self.owners_of(payload),
            TirExprKind::VariadicTupleComprehension { iterable, body, .. } => {
                owners = self.owners_of(iterable);
                let held = self.owners_of(body);
                merge_owners(&mut owners, held);
            }
            TirExprKind::Block(block)
            | TirExprKind::LabeledBlock { block, .. }
            | TirExprKind::WithHandler { body: block, .. } => owners = self.block_owners(block),
            TirExprKind::If {
                then_branch,
                else_branch,
                ..
            } => owners = self.if_owners(then_branch, else_branch.as_deref()),
            TirExprKind::Match { arms, .. } => owners = self.arms_owners(arms),
            // A closure's value is formed where it is visited, above.
            TirExprKind::Closure { .. }
            | TirExprKind::IntLiteral { .. }
            | TirExprKind::FloatLiteral { .. }
            | TirExprKind::BoolLiteral(_)
            | TirExprKind::CharLiteral(_)
            | TirExprKind::StringLiteral(_)
            | TirExprKind::BytesLiteral(_)
            | TirExprKind::Null
            | TirExprKind::Unit
            | TirExprKind::FuncRef { .. }
            | TirExprKind::EnumConstruct { .. }
            | TirExprKind::VariantConstruct { payload: None, .. }
            | TirExprKind::GlobalVarSet { .. }
            | TirExprKind::Binary { .. }
            | TirExprKind::Assign { .. }
            | TirExprKind::CmRawCall { .. }
            | TirExprKind::TupleZip { .. }
            | TirExprKind::TupleLen { .. }
            | TirExprKind::VariantTag { .. }
            | TirExprKind::VariantTest { .. } => {}
        }
        // A `&T` refuses a write anywhere along its path, so nothing reached
        // through one is written, though a `&mut` it was read through could.
        if self.is_reference(expr.type_id) && !self.is_mut_ref(expr.type_id) {
            owners = owners
                .into_iter()
                .map(|(owner, site)| {
                    (
                        owner,
                        OwnerSite {
                            writes: false,
                            ..site
                        },
                    )
                })
                .filter(|(_, site)| site.matters())
                .collect();
        }
        owners
    }

    /// The def a place of `expr` is rooted in, through fields and elements.
    fn place_root(&mut self, expr: &TirExpr) -> Option<Def> {
        match &expr.kind {
            TirExprKind::Local { index, .. } => Some(self.local(*index)),
            TirExprKind::Capture { index, .. } => Some(self.environment[*index as usize]),
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => Some(self.checker.global(module_source, name)),
            TirExprKind::FieldAccess { expr: base, .. } | TirExprKind::Index { expr: base, .. } => {
                self.place_root(base)
            }
            _ => None,
        }
    }

    /// What the operands of a call of `callee` hand `destination`. A borrow
    /// written as an operand counts only where the callee may put it there;
    /// what the borrowed place holds counts either way.
    fn operands_owners(
        &mut self,
        callee: Option<DefId>,
        args: &[&TirExpr],
        destination: Destination,
    ) -> Owners {
        let mut owners = Owners::default();
        for (at, arg) in args.iter().enumerate() {
            let held = if self.sem().borrow_reaches_param(callee, at, destination) {
                self.owners_of(arg)
            } else {
                self.referent_contents(arg)
            };
            merge_owners(&mut owners, held);
        }
        owners
    }

    /// What the referent of `expr` holds references into, where `expr` is a
    /// borrow written in place: a `&`, or an index accessor lending an element.
    /// Any other operand is what it is.
    fn referent_contents(&mut self, expr: &TirExpr) -> Owners {
        match &expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: inner,
            } => self.contents_owners(inner),
            TirExprKind::Call { func, args, .. }
                if self.is_reference(expr.type_id)
                    && is_index_accessor(func, self.sem().types.compiler_items()) =>
            {
                let (container, subscripts) = args
                    .split_first()
                    .expect("an index accessor takes its container first");
                let mut owners = self.referent_contents(&container.expr);
                for subscript in subscripts {
                    let held = self.owners_of(&subscript.expr);
                    merge_owners(&mut owners, held);
                }
                owners
            }
            _ => self.owners_of(expr),
        }
    }

    /// What a reference to the place or temporary `expr` refers into; `writes`
    /// for a `&mut`.
    fn reference_owners(&mut self, expr: &TirExpr, writes: bool) -> Owners {
        self.borrow_owners(expr, Some(writes))
    }

    /// What the place or temporary `expr` holds references into, leaving out
    /// the place itself.
    fn contents_owners(&mut self, expr: &TirExpr) -> Owners {
        self.borrow_owners(expr, None)
    }

    /// `borrow` carries `writes` where a reference to `expr` itself is taken.
    fn borrow_owners(&mut self, expr: &TirExpr, borrow: Option<bool>) -> Owners {
        match &expr.kind {
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => self.owners_of(inner),
            TirExprKind::Index { expr: base, .. } => self.borrow_owners(base, borrow),
            TirExprKind::FieldAccess { expr: base, .. } if self.place(expr).is_none() => {
                self.borrow_owners(base, borrow)
            }
            // A cast converts for free, so a borrow of one borrows its operand.
            TirExprKind::Cast { expr: inner, .. } | TirExprKind::Move { expr: inner } => {
                self.borrow_owners(inner, borrow)
            }
            TirExprKind::Local { index, .. }
                if let Some(temporary) =
                    self.operand_temporaries.get(&self.local(*index)).copied() =>
            {
                self.borrow_owners(temporary, borrow)
            }
            _ => {
                let Some(place) = self.place(expr) else {
                    // Any other value no place holds is a temporary.
                    let mut owners = self.owners_of(expr);
                    if let Some(writes) = borrow
                        && self.carries_drop_glue(expr.type_id)
                    {
                        let (owner, site) = self.temporary_owner(expr, writes);
                        owners.insert(owner, site);
                    }
                    return owners;
                };
                // What the place refers into is read here, as a read of it is.
                let mut owners = match self.flow.holders.get(&place.def) {
                    Some(held) => self.settle(held.clone(), place.def),
                    None => Owners::default(),
                };
                if let Some(writes) = borrow
                    && matches!(place.def, Def::Local { .. })
                {
                    let site = OwnerSite {
                        name: format!("`{}`", place.name),
                        region: None,
                        span: expr.span,
                        // A place reached through a reference is the referent's,
                        // which the local does not own.
                        affine: self.owns_drop_glue(place.def) && !place.through_reference,
                        writes,
                        gone: None,
                        elsewhere: IndexSet::default(),
                    };
                    if site.matters() {
                        owners.insert(self.owner(place.def, place.fields), site);
                    }
                }
                owners
            }
        }
    }

    /// The temporary `expr` as the owner of a borrow of it, living as long as
    /// the innermost statement or loop iteration it was walked in, or the
    /// innermost scope where a `let` keeps the borrow.
    fn temporary_owner(&self, expr: &TirExpr, writes: bool) -> (Owner, OwnerSite) {
        let def = Def::Temp(node(expr));
        let walked_in = self
            .checker
            .walked_in
            .get(&def)
            .expect("a temporary is walked before a borrow of it is traced");
        let region = if expr.marks().extended {
            walked_in.scope
        } else {
            walked_in.statement
        }
        .expect("a temporary is borrowed inside a statement of a scope");
        let span = expr.span;
        let owner = Owner {
            def,
            path: Vec::new(),
            instance: region.serial,
            since: self.checker.events,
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
    fn block_owners(&mut self, block: &TirBlock) -> Owners {
        if let Some(formed) = self.flow.formed.get(&node(block)) {
            return formed.clone();
        }
        match block.stmts.last().map(|stmt| &stmt.kind) {
            Some(TirStmtKind::Expr(e)) => self.owners_of(e),
            Some(TirStmtKind::If {
                then_block,
                else_block,
                ..
            }) => self.if_owners(then_block, else_block.as_deref()),
            Some(TirStmtKind::LabeledBlock { block, .. }) => self.block_owners(block),
            _ => Owners::default(),
        }
    }

    fn if_owners(&mut self, then_block: &TirBlock, else_block: Option<&TirBlock>) -> Owners {
        let mut owners = self.block_owners(then_block);
        if let Some(eb) = else_block {
            let held = self.block_owners(eb);
            merge_owners(&mut owners, held);
        }
        owners
    }

    fn arms_owners(&mut self, arms: &[TirMatchArm]) -> Owners {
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

    /// Hold each binding of `pattern` to what the part of `value` it takes
    /// refers into: a tuple pattern takes a tuple literal element by element.
    fn hold_parts(&mut self, pattern: &TirPattern, value: &TirExpr) {
        if let (TirPattern::Tuple(parts, false), TirExprKind::TupleLiteral { elements }) =
            (pattern, &value.unmoved().kind)
        {
            assert_eq!(
                parts.len(),
                elements.len(),
                "a tuple pattern without a rest takes each element"
            );
            for (part, element) in parts.iter().zip(elements) {
                self.hold_parts(part, element);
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
        let mut ids = Vec::new();
        for_each_binding(pattern, &mut |index, ty| ids.push((index, ty)));
        for (index, ty) in ids {
            if self.may_hold_reference(ty) {
                let def = self.local(index);
                self.flow.holders.insert(def, owners.clone());
            }
        }
    }

    /// Whether `def` is a binding of this body rather than a capture.
    fn is_own_local(&self, def: Def) -> bool {
        !self.in_closure || matches!(def, Def::Local { frame, .. } if frame == self.frame)
    }

    /// Refuse a returned value referring into an affine local of the body.
    fn refuse_returned(&mut self, value: &TirExpr) {
        let owners = self.owners_of(value);
        if let Some(site) = self.affine_own_local(&owners) {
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
                    None => self.is_own_local(owner.def),
                };
                site.affine && own
            })
            .map(|(_, site)| site.clone())
    }

    /// At the end of the body, where each `return` lands too, refuse each of
    /// `outside` that refers into an affine local of it.
    fn refuse_escapes(&mut self, outside: &[(Def, String)]) {
        if let Some(returned) = self.returned.take() {
            self.flow.merge(returned);
        }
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

    /// The innermost open region of `kind`.
    fn innermost(&self, kind: RegionKind) -> Option<Region> {
        self.regions
            .iter()
            .rev()
            .find(|region| region.kind == kind)
            .copied()
    }

    /// Runs `walk` in a region that the temporaries it borrows live as long as.
    fn in_region<R>(&mut self, kind: RegionKind, walk: impl FnOnce(&mut Self) -> R) -> R {
        let serial = self.checker.regions_opened;
        self.checker.regions_opened += 1;
        self.regions.push(Region { serial, kind });
        let result = walk(self);
        self.regions.pop();
        result
    }

    /// Runs `walk` in a scope of its own: the bindings it makes end with it.
    fn in_scope<R>(&mut self, walk: impl FnOnce(&mut Self) -> R) -> R {
        self.scopes.push(Vec::new());
        let result = self.in_region(RegionKind::Scope, walk);
        for def in self.scopes.pop().expect("the scope pushed above") {
            let instance = self.instance(def);
            self.ended.insert(def, instance);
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

    fn visit_block(&mut self, block: &'t TirBlock) -> bool {
        self.in_scope(|walker| {
            let mut stmts = block.stmts.iter();
            let tail = block.stmts.len().checked_sub(1);
            let mut at = 0;
            let diverged = stmts.by_ref().any(|stmt| {
                let is_tail = Some(at) == tail;
                at += 1;
                if is_tail {
                    return walker.visit_stmt(stmt);
                }
                // What a statement forms is read by the end of it, except the
                // tail's, which is the block's value.
                walker.forming_nothing(|walker| walker.visit_stmt(stmt))
            });
            if diverged {
                walker.visit_unreachable(|dead| {
                    for stmt in stmts {
                        dead.visit_stmt(stmt);
                    }
                });
            }
            diverged
        })
    }

    /// Checks code no path reaches, from the state where the path left. What it
    /// does reaches nothing: `walk` runs a walker of its own, which reports
    /// into the checker and is dropped, and its jumps land nowhere.
    fn visit_unreachable(&mut self, walk: impl FnOnce(&mut MoveWalker<'_, '_, 't>)) {
        let captures = self.captures.clone();
        let disturbed_captures = self.disturbed_captures.clone();
        let mut dead = self.sub_walker();
        dead.captures = captures;
        dead.disturbed_captures = disturbed_captures;
        walk(&mut dead);
    }

    /// Walks `stmt`, answering whether control never reaches past it. A
    /// statement of the source owns the temporaries evaluated in it; one a
    /// desugaring adds leaves them to the statement around it.
    fn visit_stmt(&mut self, stmt: &'t TirStmt) -> bool {
        let walked = match stmt.source {
            Some(source) => {
                let scope = match source {
                    SourceStmt::Let => self.innermost(RegionKind::Scope),
                    SourceStmt::Plain => None,
                };
                let enclosing = std::mem::replace(&mut self.let_scope, scope);
                let walked = self.in_region(RegionKind::Statement, |walker| walker.walk_stmt(stmt));
                self.let_scope = enclosing;
                walked
            }
            None => self.walk_stmt(stmt),
        };
        walked || tir_stmt_always_exits(&self.sem().types, stmt)
    }

    /// Answers the divergence of the paths `stmt` chooses between.
    fn walk_stmt(&mut self, stmt: &'t TirStmt) -> bool {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index, value, ..
            } => {
                if let Some(value) = value {
                    self.visit(value);
                }
                let def = self.local(*local_index);
                self.bind(def);
                if let Some(value) = value
                    && value.marks().operand
                {
                    if let Some(place) = self.place(value) {
                        self.operand_places.insert(def, place);
                    } else if self.is_affine(value.type_id) {
                        self.operand_temporaries.insert(def, value);
                    }
                }
                if let Some(value) = value
                    && self
                        .local_type(def)
                        .is_some_and(|ty| self.may_hold_reference(ty))
                {
                    let owners = self.owners_of(value);
                    if !owners.is_empty() {
                        self.flow.holders.insert(def, owners);
                    }
                }
                false
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                self.note_decomposed(value, [&**pattern]);
                self.visit(value);
                self.refuse_destructured_drop(pattern, value);
                self.bind_pattern(pattern);
                self.hold_parts(pattern, value);
                false
            }
            TirStmtKind::Expr(e) => {
                self.walk(e);
                false
            }
            TirStmtKind::Return { value } => {
                if let Some(value) = value {
                    self.visit(value);
                    self.refuse_returned(value);
                }
                let flow = self.flow.clone();
                reach(&mut self.returned, flow);
                true
            }
            TirStmtKind::TaskReturn { value } => {
                self.visit(value);
                false
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => self.visit_if(condition, then_block, else_block.as_deref()),
            TirStmtKind::Loop { body } => self.visit_loop(&LoopHead::None, body),
            TirStmtKind::VariadicForOf {
                iterable,
                binding_local,
                body,
                ..
            } => {
                self.visit(iterable);
                let owners = self.owners_of(iterable);
                let def = self.local(*binding_local);
                self.visit_loop(&LoopHead::Binding(def, owners), body)
            }
            TirStmtKind::Break { label, value } => {
                let labeled = label
                    .as_ref()
                    .and_then(|label| self.labels.iter().rposition(|(name, ..)| name == label));
                if let Some(value) = value {
                    self.visit(value);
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

    /// A loop, walked until an iteration starts where the state it leaves
    /// adds nothing, apart from serials; that walk's reports replace the
    /// earlier ones. Each walk starts where the loop entered or an earlier walk
    /// left. An iteration may hand what one holder refers into to another, one
    /// step per iteration, so a chain of holders takes a walk per link. A
    /// first iteration that leaves the state it entered with, apart from what
    /// it knows of the bindings it bound, needs no second: a second rebinds
    /// them before reading what is known of them.
    /// A loop whose head can end it may also run no iteration, so it ends
    /// where its head does, in the state it entered with or any an iteration
    /// left; every loop ends where each `break` lands.
    fn visit_loop(&mut self, head: &LoopHead, body: &'t TirBlock) -> bool {
        let entry = self.flow.clone();
        self.loops.push(LoopJumps::default());
        let reported = self.checker.out.len();
        let dangled = self.checker.dangled.len();
        let bound_from = self.bound.len();
        self.visit_iteration(head, body);
        self.flow.merge(entry.clone());
        let rebound: IndexSet<Def> = self.bound[bound_from..].iter().copied().collect();
        if !self.flow.settled(&entry, &rebound) {
            loop {
                let start = self.flow.clone();
                // The walk reports again what the earlier ones did.
                self.checker.out.truncate(reported);
                self.checker.dangled.truncate(dangled);
                self.visit_iteration(head, body);
                if start.facts().covers(&self.flow.facts()) {
                    break;
                }
                self.flow.merge(start);
            }
        }
        let jumps = self.loops.pop().expect("pushed above");
        let end = (!head.is_endless()).then(|| {
            let mut ended = std::mem::take(&mut self.flow);
            ended.merge(entry);
            ended
        });
        self.continue_from(end, jumps.breaks)
    }

    /// The iteration's end is reached by a body that does not diverge and by
    /// each `continue`; one reached by neither leaves the next iteration the
    /// state this one began with.
    fn visit_iteration(&mut self, head: &LoopHead, body: &'t TirBlock) {
        let start = self.flow.clone();
        self.in_region(RegionKind::Iteration, |walker| {
            walker.in_scope(|walker| {
                // An iteration's value is never read.
                walker.forming_nothing(|walker| {
                    if let LoopHead::Binding(def, owners) = head {
                        walker.bind(*def);
                        if !owners.is_empty() {
                            walker.flow.holders.insert(*def, owners.clone());
                        }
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
        });
    }

    /// A labeled block ends where its body does and where each `break` naming
    /// it lands.
    fn visit_labeled_block(&mut self, label: &str, block: &'t TirBlock) -> bool {
        self.labels.push((label.to_string(), node(block), None));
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

    /// The local `def` holds a new value, not moved, and referring into
    /// nothing yet.
    fn bind(&mut self, def: Def) {
        self.flow.moved.retain(|(moved, _), _| *moved != def);
        self.flow.holders.shift_remove(&def);
        *self.instances.entry(def).or_default() += 1;
        self.bound.push(def);
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(def);
        }
    }

    /// The bindings `pattern` makes hold new values.
    fn bind_pattern(&mut self, pattern: &TirPattern) {
        let mut indices = Vec::new();
        for_each_binding(pattern, &mut |index, _| indices.push(index));
        for index in indices {
            self.bind(self.local(index));
        }
    }

    fn visit_if(
        &mut self,
        condition: &'t TirExpr,
        then_block: &'t TirBlock,
        else_block: Option<&'t TirBlock>,
    ) -> bool {
        self.visit(condition);
        let unmatched = self.flow.clone();
        let then_div = self.visit_block(then_block);
        self.form(node(then_block), |walker| walker.block_owners(then_block));
        let then_flow = std::mem::replace(&mut self.flow, unmatched);
        let else_div = else_block.is_some_and(|eb| self.visit_block(eb));
        if let Some(eb) = else_block {
            self.form(node(eb), |walker| walker.block_owners(eb));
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
        value: &TirExpr,
        patterns: impl IntoIterator<Item = &'p TirPattern>,
    ) {
        if !patterns.into_iter().any(keeps_whole) {
            let value = match &value.kind {
                TirExprKind::Move { expr } => &**expr,
                _ => value,
            };
            self.decomposed.insert(node(value));
        }
    }

    /// A `match` whose arms that do not consume the scrutinee, the path a
    /// refutable `let` takes when it fails, start where the scrutinee is still
    /// held.
    fn visit_match(&mut self, scrutinee: &'t TirExpr, arms: &'t [TirMatchArm]) -> bool {
        self.note_decomposed(scrutinee, arms.iter().map(|arm| &arm.pattern));
        let unmatched = arms.iter().any(|arm| !arm.consumes).then(|| {
            let before = self.flow.clone();
            self.suppress += 1;
            match &scrutinee.kind {
                TirExprKind::Move { expr } => self.walk(expr),
                _ => self.walk(scrutinee),
            }
            self.suppress -= 1;
            std::mem::replace(&mut self.flow, before)
        });
        self.visit(scrutinee);
        let owners = self.owners_of(scrutinee);
        let base = std::mem::take(&mut self.flow);
        let mut merged: Option<Flow> = None;
        for arm in arms {
            self.flow = match (&unmatched, arm.consumes) {
                (Some(unmatched), false) => unmatched.clone(),
                _ => base.clone(),
            };
            let diverged = self.in_scope(|walker| {
                walker.refuse_destructured_drop(&arm.pattern, scrutinee);
                walker.bind_pattern(&arm.pattern);
                walker.hold_bindings(&arm.pattern, &owners);
                if let Some(guard) = &arm.guard {
                    let saved = walker.guard_bindings.clone();
                    let mut indices = Vec::new();
                    for_each_binding(&arm.pattern, &mut |index, _| indices.push(index));
                    for index in indices {
                        walker.guard_bindings.insert(walker.local(index));
                    }
                    walker.visit(guard);
                    walker.guard_bindings = saved;
                }
                walker.visit_expr_diverges(&arm.body)
            });
            if !diverged {
                self.form(node(&arm.body), |walker| walker.owners_of(&arm.body));
                let flow = std::mem::take(&mut self.flow);
                match &mut merged {
                    Some(merged) => merged.merge(flow),
                    None => merged = Some(flow),
                }
            }
        }
        let all_diverge = merged.is_none();
        self.flow = merged.unwrap_or(base);
        all_diverge
    }

    fn visit_expr_diverges(&mut self, expr: &'t TirExpr) -> bool {
        match &expr.kind {
            TirExprKind::Block(block) => self.visit_block(block),
            TirExprKind::LabeledBlock { label, block, .. } => {
                self.visit_labeled_block(label, block)
            }
            _ => {
                self.visit(expr);
                self.is_never(expr.type_id)
            }
        }
    }
}

/// The declaration a call reaches, where one is written.
fn callee_def(func: &FunctionRef) -> Option<DefId> {
    let def = func.template.as_ref().and_then(TemplateId::signature);
    if def.is_none() {
        crate::compiler_trace!("move_check_callee", "{} {:?}", func.name, func.template);
    }
    def
}

/// Whether one field path holds the other: they agree as far as the shorter
/// one goes.
fn overlap(a: &[String], b: &[String]) -> bool {
    let b: Vec<&str> = b.iter().map(String::as_str).collect();
    paths_overlap(a, &b)
}

/// Each binding `pattern` makes, by its local and its type.
fn for_each_binding(pattern: &TirPattern, f: &mut impl FnMut(u32, TypeId)) {
    match pattern {
        TirPattern::Binding {
            local_index,
            type_id,
            ..
        }
        | TirPattern::Narrow {
            local_index,
            type_id,
            ..
        } => f(*local_index, *type_id),
        TirPattern::Tuple(elements, _) => {
            for element in elements {
                for_each_binding(element, f);
            }
        }
        TirPattern::Variant { bindings, .. } => {
            for binding in bindings {
                for_each_binding(binding, f);
            }
        }
        TirPattern::Struct { fields, .. } => {
            for field in fields {
                for_each_binding(&field.pattern, f);
            }
        }
        TirPattern::Or(alternatives) => {
            if let Some(first) = alternatives.first() {
                for_each_binding(first, f);
            }
        }
        TirPattern::Wildcard
        | TirPattern::Literal(_)
        | TirPattern::Enum { .. }
        | TirPattern::ConstantValue { .. }
        | TirPattern::Range { .. }
        | TirPattern::PerInstance { .. } => {}
    }
}

/// Whether a value `pattern` matches stays whole: bound to one name, or dropped
/// at once by `_`. A destructuring pattern takes it apart field by field.
fn keeps_whole(pattern: &TirPattern) -> bool {
    match pattern {
        TirPattern::Binding { .. } | TirPattern::Wildcard | TirPattern::Narrow { .. } => true,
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
        TirExprKind::Block(_) => Some("block"),
        TirExprKind::LabeledBlock { .. } => Some("labeled block"),
        TirExprKind::If { .. } => Some("`if`"),
        TirExprKind::Match { .. } => Some("`match`"),
        TirExprKind::WithHandler { .. } => Some("`with`"),
        _ => None,
    }
}
