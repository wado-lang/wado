//! Whole-program points-to analysis: which storage each reference may name.
//!
//! Inclusion-based (Andersen), flow- and context-insensitive, one location per
//! local of each frame. A node's set is the storage the value held there can
//! reach through the references it carries; a local's node is also the
//! location of the local's own storage. A call flows each argument into its
//! parameter and the callee's return node into the call.
//!
//! A function value is a location: a closure's holds what it captured. A call
//! through a value is bound, as the solve finds them, to the functions it can
//! name: a closure's `$call`, which takes the closure as `self`, or a `FuncRef`
//! target. Effect handlers are already records, closures and indirect calls
//! here, so their dispatch resolves the same way.
//!
//! What only code the analysis cannot see reaches merges into one escape node:
//! the arguments of a call to a function with no declaration here, of a call
//! through a function value with no body, and of an `Inspect` dispatch stub,
//! whose WIR body calls through its argument.
//!
//! The solve collapses each cycle of copies into one node, as every node on it
//! ends with one set, and merges a node fed by one copy alone into its source.

use std::ops::Range;

mod loc_set;

use loc_set::{Loc, LocSet};

use super::analyze::collect_pattern_bindings;
use super::funcset::FuncIndex;
use super::stored_values::{Operand, StoredValues, declared_slot};
use super::{EnvFrame, NEEDS_COPY_DEPTH_LIMIT, resolve_param_in_env};
use crate::cut_memo::CutWalk;
use crate::defs::DefId;
use crate::flat_package::FlatPackage;
use crate::graph::{DisjointSets, strongly_connected_components};
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::tir::{
    BuiltinDeclaration, BuiltinDeclarations, CaptureSource, ClosureFunctor, FunctionKind,
    ResolvedType, StructFields, TirExpr, TirExprKind, TirPattern, TirStmt, TirStmtKind, TirUnaryOp,
    TypeId,
};
use crate::token::Span;
use crate::type_table::{TypeMemo, TypeTable};

/// A frame: a function, or a global's initializer, whose locals have locations
/// of their own.
type Frame = u32;

/// The solved analysis. Sets name nodes that are locations: a frame's local,
/// a global, a function value, or the temporary a reference to a call's result
/// takes.
pub struct PointsTo {
    functions: FuncIndex,
    locals: IndexMap<(Frame, u32), u32>,
    /// The frame and local each location node is, the inverse of `locals`.
    owners: IndexMap<u32, (Frame, u32)>,
    /// Each node's set, holding locations by their index in `locations`.
    pts: Vec<LocSet>,
    /// The node of each location, ascending.
    locations: Vec<u32>,
    /// The node whose entry in `pts` each node's set is, flattened.
    rep: DisjointSets,
    /// The node the value each call argument hands its callee flows from, and
    /// the argument's span, keyed by the argument expression's address. Valid
    /// while no body is rewritten, as the fold, which computes and reads it,
    /// rewrites none.
    handed: IndexMap<usize, (u32, Span)>,
    /// The node naming the storage each assigned or referenced place denotes,
    /// keyed as `handed` is.
    written: IndexMap<usize, (u32, Span)>,
    /// The location of each global's storage.
    globals: IndexMap<(ModuleSource, String), u32>,
    /// What a call writing beyond what it is handed may write:
    /// [`Self::global_reach`].
    global_reach: IndexSet<u32>,
}

/// Record `node` for `expr` in `sites`, keyed by the expression's address.
fn note_site(sites: &mut IndexMap<usize, (u32, Span)>, expr: &TirExpr, node: u32) {
    sites.insert(std::ptr::from_ref(expr).addr(), (node, expr.span));
}

/// The node `expr` was recorded under in `sites`.
fn site_of(sites: &IndexMap<usize, (u32, Span)>, expr: &TirExpr) -> u32 {
    let &(node, span) = sites
        .get(&std::ptr::from_ref(expr).addr())
        .expect("the analysis records every site of every body it reads");
    assert_eq!(
        span, expr.span,
        "a site keyed by address moved after the analysis"
    );
    node
}

/// A node's set: the location nodes it holds, ascending.
#[derive(Clone, Copy)]
pub struct Locations<'a> {
    set: &'a LocSet,
    nodes: &'a [u32],
}

impl<'a> Locations<'a> {
    pub fn iter(self) -> impl Iterator<Item = u32> + 'a {
        self.set.iter().map(|Loc(index)| self.nodes[index as usize])
    }
}

impl PointsTo {
    fn set(&self, node: u32) -> Locations<'_> {
        Locations {
            set: &self.pts[self.rep.root(node) as usize],
            nodes: &self.locations,
        }
    }

    /// The frame of the function `module`/`name`, `None` for one the analysis
    /// did not read.
    #[must_use]
    pub fn frame(&self, module: &ModuleSource, name: &str) -> Option<Frame> {
        self.functions.id(module, name)
    }

    /// The location of `local`'s storage in `frame`.
    #[must_use]
    pub fn location(&self, frame: Frame, local: u32) -> Option<u32> {
        self.locals.get(&(frame, local)).copied()
    }

    /// The local of `frame` whose storage `node` is, if any.
    #[must_use]
    pub fn local_of(&self, frame: Frame, node: u32) -> Option<u32> {
        match self.owners.get(&node) {
            Some(&(f, local)) if f == frame => Some(local),
            _ => None,
        }
    }

    /// The storage the value in `local` can reach.
    #[must_use]
    pub fn local_targets(&self, frame: Frame, local: u32) -> IndexSet<u32> {
        self.location(frame, local)
            .map(|node| self.set(node).iter().collect())
            .unwrap_or_default()
    }

    /// Whether storage the value in `local` reaches, at any depth, may be
    /// written: it meets `written`, or, where `beyond_handed`,
    /// [`Self::global_reach`].
    #[must_use]
    pub fn reaches_written(
        &self,
        frame: Frame,
        local: u32,
        written: &IndexSet<u32>,
        beyond_handed: bool,
    ) -> bool {
        let Some(node) = self.location(frame, local) else {
            return false;
        };
        self.any_written(self.set(node).iter().collect(), written, beyond_handed)
    }

    /// Whether the storage of global `module`/`name`, or what it reaches, may
    /// be written, as [`Self::reaches_written`] asks of a local's value.
    #[must_use]
    pub fn global_reaches_written(
        &self,
        module: &ModuleSource,
        name: &str,
        written: &IndexSet<u32>,
        beyond_handed: bool,
    ) -> bool {
        let node = self.globals[&(module.clone(), name.to_string())];
        self.any_written(vec![node], written, beyond_handed)
    }

    /// Whether the storage of any global, or what it reaches, may be written,
    /// as [`Self::global_reaches_written`] asks of one.
    #[must_use]
    pub fn globals_written(&self, written: &IndexSet<u32>, beyond_handed: bool) -> bool {
        beyond_handed || written.iter().any(|l| self.global_reach.contains(l))
    }

    /// Whether any of `work`, or what it reaches, meets `written`, or, where
    /// `beyond_handed`, [`Self::global_reach`].
    fn any_written(
        &self,
        mut work: Vec<u32>,
        written: &IndexSet<u32>,
        beyond_handed: bool,
    ) -> bool {
        let mut walked: IndexSet<u32> = IndexSet::default();
        while let Some(loc) = work.pop() {
            if written.contains(&loc) || beyond_handed && self.global_reach.contains(&loc) {
                return true;
            }
            if walked.insert(self.rep.root(loc)) {
                work.extend(self.set(loc).iter());
            }
        }
        false
    }

    /// The storage the call argument `arg` lets its callee write: what its
    /// value reaches where that holds a writable handle, and its own where a
    /// `&mut` parameter references it.
    #[must_use]
    pub fn handed(&self, arg: &TirExpr) -> Locations<'_> {
        self.set(site_of(&self.handed, arg))
    }

    /// The storage an assignment to, or a reference to, `place` denotes.
    #[must_use]
    pub fn written(&self, place: &TirExpr) -> Locations<'_> {
        self.set(site_of(&self.written, place))
    }

    /// `from` and every location reachable from it: what a write through any
    /// of it may reach. Where `beyond_handed`, a reader of the set consults
    /// [`Self::global_reach`] as well, so the walk stops short of it.
    #[must_use]
    pub fn reach_written(
        &self,
        from: impl IntoIterator<Item = u32>,
        beyond_handed: bool,
    ) -> IndexSet<u32> {
        if beyond_handed {
            self.reach_until(from, &self.global_reach)
        } else {
            self.reach_until(from, &IndexSet::default())
        }
    }

    /// `from` and every location reachable from it, not walking into `known`.
    fn reach_until(
        &self,
        from: impl IntoIterator<Item = u32>,
        known: &IndexSet<u32>,
    ) -> IndexSet<u32> {
        let mut out: IndexSet<u32> = IndexSet::default();
        // Locations merged into one node share its set, walked once.
        let mut walked: IndexSet<u32> = IndexSet::default();
        let mut work: Vec<u32> = from.into_iter().filter(|l| !known.contains(l)).collect();
        while let Some(loc) = work.pop() {
            if out.insert(loc) && walked.insert(self.rep.root(loc)) {
                work.extend(self.set(loc).iter().filter(|l| !known.contains(l)));
            }
        }
        out
    }

    /// What [`Self::reaches_written`] walks from `local`, for asking it of
    /// many writes.
    #[must_use]
    pub fn local_reach(&self, frame: Frame, local: u32) -> LocalReach {
        let locations = match self.location(frame, local) {
            Some(node) => self.reach_until(self.set(node).iter(), &IndexSet::default()),
            None => IndexSet::default(),
        };
        let meets_globals = locations.iter().any(|l| self.global_reach.contains(l));
        LocalReach {
            locations,
            meets_globals,
        }
    }

    /// What a call writing beyond what it is handed may write: the storage the
    /// globals reach, and what escaped to code the analysis cannot see.
    #[must_use]
    pub fn global_reach(&self) -> &IndexSet<u32> {
        &self.global_reach
    }
}

/// The storage a local's value reaches, at any depth.
pub struct LocalReach {
    locations: IndexSet<u32>,
    meets_globals: bool,
}

impl LocalReach {
    /// [`PointsTo::reaches_written`]'s answer for this local.
    #[must_use]
    pub fn meets(&self, written: &IndexSet<u32>, beyond_handed: bool) -> bool {
        if beyond_handed && self.meets_globals {
            return true;
        }
        let (small, large) = if written.len() < self.locations.len() {
            (written, &self.locations)
        } else {
            (&self.locations, written)
        };
        small.iter().any(|l| large.contains(l))
    }
}

/// What a handle held in a value lets its holder do to another local's storage.
#[derive(Clone, Copy)]
pub(super) enum Handle {
    /// Name it: a `&T` or a function value.
    Names,
    /// Write it: a `&mut T` or a function value, or one of those read through
    /// a `&T`.
    Writes,
}

<<<<<<< HEAD
||||||| f216053bd
/// Whether what `spec` retains out of an argument of type `source` names
/// storage: anything but the elements of an array of plain values, which are
/// copied and hold no handle.
pub(super) fn retains_storage<P>(
    spec: &RetainSpec<P>,
    source: TypeId,
    type_table: &TypeTable,
    names: &HoldsHandle<'_>,
) -> bool {
    match (
        spec.elements,
        type_table.get(type_table.peel_spelled_refs(source)),
    ) {
        (true, ResolvedType::BuiltinArray(element)) => {
            carries_storage(*element, type_table) || names.of(*element)
        }
        _ => true,
    }
}

=======
/// Whether what `spec` retains out of an argument of type `source` names
/// storage: anything but the elements of an array of plain values, which are
/// copied and hold no handle.
pub(super) fn retains_storage<P>(
    spec: &RetainSpec<P>,
    source: TypeId,
    type_table: &TypeTable,
    names: &HoldsHandle<'_>,
) -> bool {
    match (spec.elements, type_table.get(type_table.peel_refs(source))) {
        (true, ResolvedType::BuiltinArray(element)) => {
            carries_storage(*element, type_table) || names.of(*element)
        }
        _ => true,
    }
}

>>>>>>> origin/main
/// The types a walk is inside of: a struct by its type, a variant by its
/// declaration and its arguments resolved to concrete types. A cycle back to
/// one adds no path to a handle.
type UnderWay = CutWalk<(Option<DefId>, Vec<TypeId>)>;

/// `walk` inside `key`, or `false` where `key` is already under way.
fn guarded(
    key: (Option<DefId>, Vec<TypeId>),
    under_way: &mut UnderWay,
    walk: impl FnOnce(&mut UnderWay) -> bool,
) -> bool {
    under_way.visit(key, walk).answer
}

/// Whether a value of a type holds a [`Handle`] at any depth. Everything else
/// is a value, which assignment copies.
pub(super) struct HoldsHandle<'a> {
    type_table: &'a TypeTable,
    fields: &'a StructFields,
    handle: Handle,
    known: TypeMemo<bool>,
}

impl<'a> HoldsHandle<'a> {
    pub(super) fn new(type_table: &'a TypeTable, fields: &'a StructFields, handle: Handle) -> Self {
        Self {
            type_table,
            fields,
            handle,
            known: TypeMemo::default(),
        }
    }

    pub(super) fn of(&self, ty: TypeId) -> bool {
        self.known
            .get_or_compute(ty, || self.walk(ty, None, &mut UnderWay::new(false), 0))
    }

    /// `env` is what the template parameters `ty` is written in take.
    fn walk(
        &self,
        ty: TypeId,
        env: Option<&EnvFrame<'_>>,
        under_way: &mut UnderWay,
        depth: usize,
    ) -> bool {
        if depth > NEEDS_COPY_DEPTH_LIMIT {
            under_way.unkept();
            return true;
        }
        let tt = self.type_table;
        let next = depth + 1;
        match tt.get(ty) {
            ResolvedType::Ref(payload) => match self.handle {
                Handle::Writes => self.walk(*payload, env, under_way, next),
                Handle::Names => true,
            },
            ResolvedType::MutRef(_) => true,
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Resource { .. } => false,
            ResolvedType::Newtype { base_type, .. } => self.walk(*base_type, env, under_way, next),
            ResolvedType::BuiltinArray(element) => self.walk(*element, env, under_way, next),
            ResolvedType::Struct { def, type_args } => {
                let Some(fields) = self.fields.get(&(*def, type_args.clone())) else {
                    return true;
                };
                guarded((None, vec![ty]), under_way, |under_way| {
                    fields
                        .iter()
                        .any(|f| self.walk(f.type_id, None, under_way, next))
                })
            }
            ResolvedType::Variant { def, type_args } if type_args.is_empty() => {
                guarded((Some(*def), Vec::new()), under_way, |u| {
                    self.cases(*def, None, u, next)
                })
            }
            ResolvedType::Tuple(elems) => elems.iter().any(|&a| self.walk(a, env, under_way, next)),
            ResolvedType::Variant { def, type_args } => {
                if tt.variant_template_cases(*def).is_none() {
                    return true;
                }
                let frame = EnvFrame {
                    template: *def,
                    args: type_args,
                    parent: env,
                };
                // An instance whose arguments resolve is under way once, so a
                // variant recursing through its own instance ends there.
                let resolved: Option<Vec<TypeId>> = type_args
                    .iter()
                    .map(|&a| resolve_param_in_env(a, env, tt))
                    .collect();
                match resolved {
                    Some(args) => guarded((Some(*def), args), under_way, |u| {
                        self.cases(*def, Some(&frame), u, next)
                    }),
                    None => self.cases(*def, Some(&frame), under_way, next),
                }
            }
            ResolvedType::TypeParam { id, .. } => env
                .and_then(|frame| Some((frame.arg(*id)?, frame.parent)))
                .is_none_or(|(arg, parent)| self.walk(arg, parent, under_way, next)),
            _ => true,
        }
    }

    fn cases(
        &self,
        def: DefId,
        env: Option<&EnvFrame<'_>>,
        under_way: &mut UnderWay,
        depth: usize,
    ) -> bool {
        self.type_table
            .variant_template_cases(def)
            .is_none_or(|cases| {
                cases
                    .iter()
                    .any(|&(_, _, p)| self.walk(p, env, under_way, depth))
            })
    }
}

/// How a parameter takes its argument.
#[derive(Clone, Copy)]
pub(super) struct Slot {
    /// It takes the argument by reference, so the argument's own storage is
    /// handed too.
    pub(super) by_ref: bool,
    /// It is a `&mut`, so the callee may write that storage.
    pub(super) writes: bool,
}

impl Slot {
    /// A parameter the analysis knows nothing of.
    pub(super) const UNKNOWN: Slot = Slot {
        by_ref: true,
        writes: true,
    };

    /// A parameter of type `ty`.
    pub(super) fn of(type_table: &TypeTable, ty: TypeId) -> Slot {
        Slot {
            by_ref: type_table.is_reference(ty),
            writes: type_table.is_mut_ref(ty),
        }
    }
}

/// What a callee is, as a call sees it.
struct Callee {
    params: Vec<u32>,
    slots: Vec<Slot>,
    /// A body the analysis reads, so its parameters and return carry the flow.
    analyzed: bool,
    /// A stub WIR build replaces with a call through a closure.
    dispatches: bool,
}

/// A function value's location: the function a call through it runs.
pub(super) struct Target {
    /// The value naming the closure itself, which its `$call` takes as `self`.
    /// `None` for a plain function.
    pub(super) this: Option<u32>,
    pub(super) params: Vec<u32>,
    /// The node every argument flows into, for a function with no parameters
    /// the analysis sees.
    pub(super) sink: Option<u32>,
    pub(super) ret: u32,
}

/// What a call through a value hands each parameter.
pub(super) enum Args {
    Each(Vec<Option<u32>>),
    /// Every parameter takes this node: a caller the analysis cannot see.
    Every(u32),
}

/// A call through the value in some node.
pub(super) struct Site {
    pub(super) args: Args,
    pub(super) result: u32,
    /// The function location a location with no [`Target`] binds the call to
    /// instead: every function a value of the call's type may run. Such a
    /// location is a function the body did not see made: one a caller passed,
    /// a call returned, or a global held.
    pub(super) fallback: Option<u32>,
}

/// A node's state in a cycle search, Tarjan's.
#[derive(Clone, Copy, Default)]
struct Mark {
    /// The search that set it.
    search: u32,
    index: u32,
    low: u32,
    on_stack: bool,
}

/// Where some node's edges sit in its lists, or in those of the node it
/// merged into.
struct Edges {
    copy_to: Range<usize>,
    loads: Range<usize>,
    stores: Range<usize>,
    sites: Range<usize>,
}

impl Edges {
    /// These edges, once appended to lists holding `held`.
    fn placed_after(self, held: &Edges) -> Edges {
        let shift = |at: Range<usize>, by: &Range<usize>| at.start + by.end..at.end + by.end;
        Edges {
            copy_to: shift(self.copy_to, &held.copy_to),
            loads: shift(self.loads, &held.loads),
            stores: shift(self.stores, &held.stores),
            sites: shift(self.sites, &held.sites),
        }
    }
}

/// What a node merged into another had carried along its own `edges`: every
/// location of `pts` but those in `pending`.
struct Carried {
    pts: LocSet,
    pending: LocSet,
    edges: Edges,
}

/// The fewest nodes [`Graph::substitute`] pays for itself over: a smaller graph,
/// as one function's is, solves in less than finding what to merge takes.
const SUBSTITUTED_NODES: usize = 512;

#[derive(Default)]
pub(super) struct Graph {
    /// Each set holds locations by their index in `locations`: about one node
    /// in ten is a location, so numbered apart they pack into dense words.
    pts: Vec<LocSet>,
    /// The node of each location.
    locations: Vec<u32>,
    /// Each node's index in `locations`, where it is one.
    location_of: Vec<Option<Loc>>,
    /// Whether `solve` has put `locations` in node order.
    numbered: bool,
    /// The node each node's set is held at, shared by the nodes merged into
    /// it: a cycle of copies, or nodes that end alike by [`Self::substitute`].
    rep: DisjointSets,
    copy_to: Vec<Vec<u32>>,
    /// `loads[n]`: nodes receiving what each location in `pts[n]` holds.
    loads: Vec<Vec<u32>>,
    /// `stores[n]`: nodes whose set each location in `pts[n]` receives.
    stores: Vec<Vec<u32>>,
    /// `sites[n]`: calls through the value in `n`, bound to each target that
    /// reaches it.
    sites: Vec<Vec<Site>>,
    pub(super) targets: IndexMap<u32, Target>,
    /// Locations whose value names no storage, which nothing flows into.
    pub(super) inert: IndexSet<u32>,
    /// Each pair `copy_to` lists, so an edge is listed once. A pair leaves it
    /// with the listing: most of what a solve adds ends at a node since merged.
    edges: IndexSet<(u32, u32)>,
    /// Copy edges found with equal sets at both ends, each searched for a
    /// cycle once: lazy cycle detection (Hardekopf and Lin, PLDI 2007).
    checked: IndexSet<(u32, u32)>,
    /// Each node's state in the latest cycle search that reached it.
    marks: Vec<Mark>,
    /// The number of cycle searches so far.
    search: u32,
    /// The first search made since the latest copy edge. A node it or a later
    /// one reached has had every cycle through it merged, and what it reaches
    /// has too, so another search stops there rather than walk it again.
    stable_from: u32,
    /// What each node gained since its edges last carried its set.
    delta: Vec<LocSet>,
    /// For each node merging others since it last settled, what each node
    /// merged had carried along its own edges, its own first.
    merged: IndexMap<u32, Vec<Carried>>,
    work: Vec<u32>,
}

impl Graph {
    pub(super) fn node(&mut self) -> u32 {
        let id = self.rep.push();
        self.pts.push(LocSet::default());
        self.copy_to.push(Vec::new());
        self.loads.push(Vec::new());
        self.stores.push(Vec::new());
        self.sites.push(Vec::new());
        self.delta.push(LocSet::default());
        self.location_of.push(None);
        id
    }

    pub(super) fn call_site(&mut self, callee: u32, site: Site) {
        let callee = self.find(callee);
        self.sites[callee as usize].push(site);
        let at = self.sites[callee as usize].len() - 1;
        for loc in self.locations_in(callee) {
            self.bind(callee, at, loc);
        }
    }

    /// Connect call `at` through `callee` to `loc`, where `loc` is a function.
    fn bind(&mut self, callee: u32, at: usize, loc: u32) {
        let (loc, supplied) = match self.sites[callee as usize][at].fallback {
            Some(fallback) if !self.targets.contains_key(&loc) => (fallback, Some(loc)),
            _ => (loc, None),
        };
        // A function the body did not see made is its own `self`, should it
        // be a closure.
        if let Some(supplied) = supplied
            && let Some(this) = self.targets.get(&loc).and_then(|t| t.this)
        {
            let naming = self.node();
            self.add(naming, supplied);
            self.copy(naming, this);
        }
        let site = &self.sites[callee as usize][at];
        let Some(target) = self.targets.get(&loc) else {
            return;
        };
        let mut flows = vec![(target.ret, site.result)];
        if let (Some(sink), Args::Each(args)) = (target.sink, &site.args) {
            flows.extend(args.iter().flatten().map(|&arg| (arg, sink)));
        }
        let mut params = target.params.iter().copied();
        if let Some(this) = target.this
            && let Some(param) = params.next()
        {
            flows.push((this, param));
            if let Args::Every(from) = site.args {
                flows.push((from, param));
            }
        }
        match &site.args {
            Args::Each(args) => {
                for (arg, param) in args.iter().zip(params) {
                    if let Some(arg) = *arg {
                        flows.push((arg, param));
                    }
                }
            }
            Args::Every(from) => flows.extend(params.map(|param| (*from, param))),
        }
        for (from, to) in flows {
            self.copy(from, to);
        }
    }

    /// The node holding `node`'s set.
    fn find(&mut self, node: u32) -> u32 {
        self.rep.find(node)
    }

    /// The location nodes in `node`'s set, once solved.
    pub(super) fn solved(&mut self, node: u32) -> Vec<u32> {
        let root = self.find(node);
        self.locations_in(root)
    }

    /// The location nodes in the set of `node`, a representative.
    fn locations_in(&self, node: u32) -> Vec<u32> {
        Locations {
            set: &self.pts[node as usize],
            nodes: &self.locations,
        }
        .iter()
        .collect()
    }

    pub(super) fn add(&mut self, node: u32, loc: u32) {
        let node = self.find(node);
        if self.inert.contains(&node) {
            return;
        }
        let loc = *self.location_of[loc as usize].get_or_insert_with(|| {
            assert!(
                !self.numbered,
                "every location must be met before solve numbers them"
            );
            self.locations.push(loc);
            Loc(u32::try_from(self.locations.len() - 1).expect("location count fits u32"))
        });
        if self.pts[node as usize].insert(loc) {
            if self.delta[node as usize].is_empty() {
                self.work.push(node);
            }
            self.delta[node as usize].insert(loc);
        }
    }

    /// Add `locs` to the set of `node`, a representative at the end of a copy
    /// edge.
    fn add_all(&mut self, node: u32, locs: &LocSet) {
        let n = node as usize;
        assert!(
            !self.inert.contains(&node),
            "`copy` makes no edge into an inert node"
        );
        let was_idle = self.delta[n].is_empty();
        self.pts[n].union_into(locs, &mut self.delta[n]);
        self.pts[n].share(locs);
        if was_idle && !self.delta[n].is_empty() {
            self.work.push(node);
        }
    }

    pub(super) fn copy(&mut self, from: u32, to: u32) {
        let (from, to) = (self.find(from), self.find(to));
        // An inert node's set stays empty, so an edge at either end carries
        // nothing.
        if from == to
            || self.inert.contains(&from)
            || self.inert.contains(&to)
            || !self.edges.insert((from, to))
        {
            return;
        }
        self.copy_to[from as usize].push(to);
        self.stable_from = self.search + 1;
        let carried = std::mem::take(&mut self.pts[from as usize]);
        self.add_all(to, &carried);
        self.pts[from as usize] = carried;
    }

    pub(super) fn load(&mut self, from: u32, to: u32) {
        let from = self.find(from);
        self.loads[from as usize].push(to);
        for loc in self.locations_in(from) {
            self.copy(loc, to);
        }
    }

    pub(super) fn store(&mut self, into: u32, from: u32) {
        let into = self.find(into);
        self.stores[into as usize].push(from);
        for loc in self.locations_in(into) {
            self.copy(from, loc);
        }
    }

    /// Merge, ahead of the solve, the nodes that must end with one set:
    /// hash-based value numbering (Hardekopf and Lin, SAS 2007). A node no
    /// load, store or call feeds ends with what its copy sources end with,
    /// plus what it holds now, so two such nodes whose sources and held
    /// locations number alike end alike. A cycle of copies ends alike too.
    fn substitute(&mut self) {
        assert!(
            self.merged.is_empty() && self.delta == self.pts,
            "nothing is merged or solved yet"
        );
        let fed = self.fed();
        let successors: Vec<Vec<usize>> = self
            .copy_to
            .iter()
            .map(|tos| tos.iter().map(|&to| to as usize).collect())
            .collect();
        let mut predecessors: Vec<Vec<u32>> = vec![Vec::new(); successors.len()];
        for (from, tos) in (0..).zip(&successors) {
            for &to in tos {
                predecessors[to].push(from);
            }
        }
        // A label numbers a value: a held location by its index, and each
        // class of sets past the locations.
        let location_count = u32::try_from(self.locations.len()).expect("location count fits u32");
        let mut classes: IndexMap<Vec<u32>, u32> = IndexMap::default();
        let mut next_class = location_count;
        let mut label: Vec<Option<u32>> = vec![None; successors.len()];
        let mut alike: IndexMap<u32, Vec<u32>> = IndexMap::default();
        // Each component comes after every one it reaches, so its sources'
        // labels are known when it is reached walking backwards.
        for component in strongly_connected_components(&successors).into_iter().rev() {
            let members: Vec<u32> = component
                .iter()
                .map(|&m| u32::try_from(m).expect("node count fits u32"))
                .collect();
            let class = if members.iter().any(|m| fed.contains(m)) {
                // Fed, so alike with nothing: a class of its own.
                next_class += 1;
                next_class - 1
            } else {
                // Most components are one node, which needs no set.
                let in_component: IndexSet<u32> = match members.as_slice() {
                    [_] => IndexSet::default(),
                    _ => members.iter().copied().collect(),
                };
                let mut values: Vec<u32> = Vec::new();
                for &m in &members {
                    let sources: Vec<u32> = predecessors[m as usize]
                        .iter()
                        .copied()
                        .filter(|p| !in_component.contains(p))
                        .collect();
                    values.extend(
                        sources
                            .iter()
                            .map(|&p| label[p as usize].expect("a source is labelled first")),
                    );
                    values.extend(self.own_locations(m, &sources).iter().map(|Loc(l)| l));
                }
                values.sort_unstable();
                values.dedup();
                match values.as_slice() {
                    // One source and nothing held: its class.
                    [only] if *only >= location_count => *only,
                    _ => *classes.entry(values).or_insert_with(|| {
                        next_class += 1;
                        next_class - 1
                    }),
                }
            };
            for &m in &members {
                label[m as usize] = Some(class);
            }
            alike.entry(class).or_default().extend(members);
        }
        for (_, nodes) in alike {
            for &member in &nodes[1..] {
                self.absorb_unsolved(nodes[0], member);
            }
        }
        for node in 0..u32::try_from(successors.len()).expect("node count fits u32") {
            if self.find(node) == node {
                self.point_copies_at_representatives(node);
            }
        }
    }

    /// The locations `node` holds that none of its copy `sources` does: a
    /// location a source holds is already in that source's class.
    fn own_locations(&self, node: u32, sources: &[u32]) -> LocSet {
        let held = &self.pts[node as usize];
        let mut own = LocSet::default();
        match sources {
            [] => return held.clone(),
            [only] => held.difference_into(&self.pts[*only as usize], &mut own),
            _ => {
                let mut theirs = LocSet::default();
                for &p in sources {
                    theirs.union_into(&self.pts[p as usize], &mut LocSet::default());
                }
                held.difference_into(&theirs, &mut own);
            }
        }
        own
    }

    /// What may gain a location other than through its static copies: a
    /// location (a store writes it), what a load or a call feeds, and what an
    /// inert node is.
    fn fed(&self) -> IndexSet<u32> {
        let mut fed: IndexSet<u32> = self.inert.clone();
        fed.extend(self.locations.iter().copied());
        fed.extend(self.loads.iter().flatten().copied());
        for (&loc, target) in &self.targets {
            fed.insert(loc);
            fed.extend(target.this);
            fed.extend(target.params.iter().copied());
            fed.extend(target.sink);
            fed.insert(target.ret);
        }
        fed.extend(self.sites.iter().flatten().map(|site| site.result));
        fed
    }

    /// All of `node`'s own edges.
    fn edges(&self, node: u32) -> Edges {
        let n = node as usize;
        Edges {
            copy_to: 0..self.copy_to[n].len(),
            loads: 0..self.loads[n].len(),
            stores: 0..self.stores[n].len(),
            sites: 0..self.sites[n].len(),
        }
    }

    /// What `node`'s own edges have carried of `pts`, its set.
    fn carried(&mut self, node: u32, pts: LocSet) -> Carried {
        Carried {
            pts,
            pending: std::mem::take(&mut self.delta[node as usize]),
            edges: self.edges(node),
        }
    }

    /// Make `root` the node of `member` before the solve. Nothing has left the
    /// worklist yet, so each delta is still its whole set and carries every
    /// location along the edges the merge gathers: no merged node lacks one.
    fn absorb_unsolved(&mut self, root: u32, member: u32) {
        let (r, m) = (root as usize, member as usize);
        self.rep.link(member, root);
        let pts = std::mem::take(&mut self.pts[m]);
        self.delta[m] = LocSet::default();
        let was_idle = self.delta[r].is_empty();
        self.pts[r].union_into(&pts, &mut self.delta[r]);
        if was_idle && !self.delta[r].is_empty() {
            self.work.push(root);
        }
        self.take_edges(root, member);
    }

    /// Make `root` the node of `member`, leaving `root` to [`Self::settle`].
    fn absorb(&mut self, root: u32, member: u32) {
        let (r, m) = (root as usize, member as usize);
        self.rep.link(member, root);
        if !self.merged.contains_key(&root) {
            let own = self.carried(root, self.pts[r].clone());
            self.merged.insert(root, vec![own]);
        }
        let pts = std::mem::take(&mut self.pts[m]);
        self.pts[r].union_into(&pts, &mut LocSet::default());
        let carried = match self.merged.swap_remove(&member) {
            Some(theirs) => {
                assert!(
                    self.delta[m].is_empty(),
                    "a merging node's delta is carried"
                );
                theirs
            }
            None => vec![self.carried(member, pts)],
        };
        let held = self.edges(root);
        self.merged[&root].extend(carried.into_iter().map(|c| Carried {
            edges: c.edges.placed_after(&held),
            ..c
        }));
        self.take_edges(root, member);
    }

    /// Append `member`'s own edges to `root`'s.
    fn take_edges(&mut self, root: u32, member: u32) {
        let (r, m) = (root as usize, member as usize);
        let copy_to = std::mem::take(&mut self.copy_to[m]);
        for &to in &copy_to {
            self.edges.swap_remove(&(member, to));
        }
        self.copy_to[r].extend(copy_to);
        let loads = std::mem::take(&mut self.loads[m]);
        self.loads[r].extend(loads);
        let stores = std::mem::take(&mut self.stores[m]);
        self.stores[r].extend(stores);
        let sites = std::mem::take(&mut self.sites[m]);
        self.sites[r].extend(sites);
    }

    /// Point `root`'s copies at representatives, once each, answering the
    /// list they replace.
    fn point_copies_at_representatives(&mut self, root: u32) -> Vec<u32> {
        let r = root as usize;
        let merged_copy_to = std::mem::take(&mut self.copy_to[r]);
        let mut copy_to: IndexSet<u32> = IndexSet::default();
        for &listed in &merged_copy_to {
            let to = self.find(listed);
            if to != listed {
                self.edges.swap_remove(&(root, listed));
            }
            if to != root && copy_to.insert(to) {
                self.edges.insert((root, to));
            }
        }
        self.copy_to[r] = copy_to.into_iter().collect();
        merged_copy_to
    }

    /// Point the edges `root` took from the nodes it absorbed at
    /// representatives, and carry along each merged node's own edges what they
    /// had not carried: the merged set's locations it lacked, and its delta.
    /// Where it lacked any, its copies take the whole merged set.
    fn settle(&mut self, root: u32) {
        let r = root as usize;
        let merged_copy_to = self.point_copies_at_representatives(root);
        let mut carried = self
            .merged
            .swap_remove(&root)
            .expect("a settled node merged others");
        // Measured before any is carried: what `root` gains meanwhile reaches
        // its delta, which carries it along every edge.
        let missing: Vec<LocSet> = carried
            .iter_mut()
            .map(|c| {
                let mut missing = std::mem::take(&mut c.pending);
                self.pts[r].difference_into(&c.pts, &mut missing);
                missing
            })
            .collect();
        // Many merged nodes copy into one target, so each target lacking
        // anything takes the whole set once, not each node's missing apiece.
        let mut lacking: IndexSet<u32> = IndexSet::default();
        for (c, missing) in carried.into_iter().zip(missing) {
            if missing.is_empty() {
                continue;
            }
            self.carry(root, &missing, &c.edges);
            for &to in &merged_copy_to[c.edges.copy_to] {
                let to = self.find(to);
                if to != root {
                    lacking.insert(to);
                }
            }
        }
        let pts = std::mem::take(&mut self.pts[r]);
        for to in lacking {
            self.add_all(to, &pts);
        }
        self.pts[r] = pts;
    }

    /// Carry `locs`, new in `node`'s set, along the loads, stores and calls of
    /// `edges`; its copies are left to the caller.
    fn carry(&mut self, node: u32, locs: &LocSet, edges: &Edges) {
        let n = node as usize;
        for Loc(index) in locs.iter() {
            let loc = self.locations[index as usize];
            for i in edges.loads.clone() {
                let to = self.loads[n][i];
                self.copy(loc, to);
            }
            for i in edges.stores.clone() {
                let from = self.stores[n][i];
                self.copy(from, loc);
            }
            for at in edges.sites.clone() {
                self.bind(node, at, loc);
            }
        }
    }

    /// Renumber the locations in the order of their nodes, so each set lists
    /// its locations in node order however the build met them.
    fn number_locations_in_node_order(&mut self) {
        self.locations.sort_unstable();
        let mut renumbered = vec![Loc(0); self.locations.len()];
        for (index, &node) in (0..).zip(&self.locations) {
            let at = &mut self.location_of[node as usize];
            let Loc(old) = at.expect("each location has an index");
            renumbered[old as usize] = Loc(index);
            *at = Some(Loc(index));
        }
        for set in self.pts.iter_mut().chain(&mut self.delta) {
            if set.is_empty() {
                continue;
            }
            let mut locs: Vec<Loc> = set
                .iter()
                .map(|Loc(old)| renumbered[old as usize])
                .collect();
            locs.sort_unstable();
            *set = locs.into_iter().collect();
        }
        self.numbered = true;
    }

    pub(super) fn solve(&mut self) {
        if self.pts.len() >= SUBSTITUTED_NODES {
            self.solve_substituted();
        } else {
            self.number_locations_in_node_order();
            self.propagate();
        }
    }

    fn solve_substituted(&mut self) {
        self.number_locations_in_node_order();
        self.substitute();
        self.propagate();
    }

    fn propagate(&mut self) {
        while let Some(node) = self.work.pop() {
            if self.find(node) != node {
                continue;
            }
            let delta = std::mem::take(&mut self.delta[node as usize]);
            let n = node as usize;
            let edges = self.edges(node);
            self.carry(node, &delta, &edges);
            let mut equal_ends = Vec::new();
            for i in 0..self.copy_to[n].len() {
                let to = self.find(self.copy_to[n][i]);
                if to == node {
                    continue;
                }
                self.add_all(to, &delta);
                let from_set = std::mem::take(&mut self.pts[n]);
                let equal = self.pts[to as usize].share(&from_set);
                self.pts[n] = from_set;
                // A node no copy leaves lies on no cycle.
                if equal && !self.copy_to[to as usize].is_empty() && self.checked.insert((node, to))
                {
                    equal_ends.push(to);
                }
            }
            for to in equal_ends {
                if self.find(to) == to {
                    self.collapse_cycles_from(to);
                }
            }
        }
    }

    /// Merge each cycle of copies reachable from `start` into one node: every
    /// node on a cycle ends up with the same set, which one node then holds.
    fn collapse_cycles_from(&mut self, start: u32) {
        // Tarjan's algorithm, iteratively, over marks reused across searches:
        // a mark from an earlier search is a node this one has not visited, and
        // need not visit when that search came at or after `stable_from`.
        assert!(self.stable_from > 0, "a cycle search follows a copy edge");
        self.search += 1;
        let search = self.search;
        self.marks.resize(self.pts.len(), Mark::default());
        let mut count = 0;
        let mut stack: Vec<u32> = Vec::new();
        let mut walk: Vec<(u32, usize)> = Vec::new();
        let mut cycles: Vec<Vec<u32>> = Vec::new();
        let mut next = Some(start);
        loop {
            if let Some(v) = next.take() {
                self.marks[v as usize] = Mark {
                    search,
                    index: count,
                    low: count,
                    on_stack: true,
                };
                count += 1;
                stack.push(v);
                walk.push((v, 0));
            }
            let Some(&(v, i)) = walk.last() else { break };
            if let Some(&to) = self.copy_to[v as usize].get(i) {
                walk.last_mut().expect("the walk is under way").1 += 1;
                let w = self.find(to);
                if w == v {
                    continue;
                }
                let mark = self.marks[w as usize];
                if mark.search != search {
                    if mark.search < self.stable_from {
                        next = Some(w);
                    }
                } else if mark.on_stack {
                    let low = &mut self.marks[v as usize].low;
                    *low = (*low).min(mark.index);
                }
                continue;
            }
            walk.pop();
            let Mark { index, low, .. } = self.marks[v as usize];
            if let Some(&(parent, _)) = walk.last() {
                let parent_low = &mut self.marks[parent as usize].low;
                *parent_low = (*parent_low).min(low);
            }
            if low == index {
                let at = stack
                    .iter()
                    .rposition(|&w| w == v)
                    .expect("a node leaves the stack only with its component");
                for &w in &stack[at..] {
                    self.marks[w as usize].on_stack = false;
                }
                if stack.len() - at > 1 {
                    cycles.push(stack[at..].to_vec());
                }
                stack.truncate(at);
            }
        }
        for cycle in cycles {
            let root = cycle[0];
            for &member in &cycle[1..] {
                self.absorb(root, member);
            }
            self.settle(root);
        }
    }
}

struct Builder<'a> {
    type_table: &'a TypeTable,
    names: HoldsHandle<'a>,
    writes: HoldsHandle<'a>,
    local_types: IndexMap<(Frame, u32), TypeId>,
    builtins: &'a BuiltinDeclarations,
    callees: Vec<Callee>,
    functions: &'a FuncIndex,
    returns: Vec<u32>,
    g: Graph,
    /// Each location's [`Self::naming`] node.
    naming: IndexMap<u32, u32>,
    /// Each reference's [`Self::held_by`] node. A load copies from every
    /// location the reference names, so each read of a parameter that many
    /// callers fill must not load anew.
    held_by: IndexMap<u32, u32>,
    locals: IndexMap<(Frame, u32), u32>,
    globals: IndexMap<(ModuleSource, String), u32>,
    escape: u32,
    handed: IndexMap<usize, (u32, Span)>,
    written: IndexMap<usize, (u32, Span)>,
    next_frame: Frame,
    frame: Frame,
    /// Where a `return` in the current frame sends its value.
    return_to: u32,
    labels: Vec<(String, u32)>,
    /// Each closure functor's `$call`, by functor id.
    closure_calls: Vec<Frame>,
    /// Each closure functor's `$call`, by the struct its captures fill.
    functor_struct_calls: IndexMap<TypeId, Frame>,
    /// The value of a function the analysis has no body for: what a call
    /// through it hands escapes, and its result is what escapes.
    unseen_function: u32,
}

#[must_use]
pub fn compute(flat: &FlatPackage, fields: &StructFields, functors: &[ClosureFunctor]) -> PointsTo {
    let type_table = flat.type_table.borrow();
    let mut functions = FuncIndex::default();
    for (i, func) in flat.functions.iter().enumerate() {
        let func = func.borrow();
        let id = u32::try_from(i).expect("function count fits u32");
        functions.insert(func.module_source.clone(), func.name.clone(), id);
    }
    let local_types = flat
        .functions
        .iter()
        .enumerate()
        .flat_map(|(i, func)| {
            let frame = u32::try_from(i).expect("function count fits u32");
            let func = func.borrow();
            let params = func.params.iter().map(|p| (p.local_index, p.type_id));
            let locals = (0u32..).zip(func.locals.iter().map(|l| l.type_id));
            params
                .chain(locals)
                .map(|(local, ty)| ((frame, local), ty))
                .collect::<Vec<_>>()
        })
        .collect();
    let mut b = Builder {
        type_table: &type_table,
        names: HoldsHandle::new(&type_table, fields, Handle::Names),
        writes: HoldsHandle::new(&type_table, fields, Handle::Writes),
        local_types,
        builtins: &flat.builtin_declarations,
        callees: Vec::new(),
        functions: &functions,
        returns: Vec::new(),
        g: Graph::default(),
        naming: IndexMap::default(),
        held_by: IndexMap::default(),
        locals: IndexMap::default(),
        globals: IndexMap::default(),
        escape: 0,
        handed: IndexMap::default(),
        written: IndexMap::default(),
        next_frame: u32::try_from(flat.functions.len()).expect("function count fits u32"),
        frame: 0,
        return_to: 0,
        labels: Vec::new(),
        closure_calls: Vec::new(),
        functor_struct_calls: IndexMap::default(),
        unseen_function: 0,
    };
    b.escape = b.g.node();
    // Whatever escapes may reach, and be stored in, whatever else escapes.
    let reached = b.held_by(b.escape);
    b.g.copy(reached, b.escape);
    b.g.store(b.escape, b.escape);
    // And may call whatever function escapes, with whatever escapes.
    b.g.call_site(
        b.escape,
        Site {
            args: Args::Every(b.escape),
            result: b.escape,
            fallback: None,
        },
    );
    let unseen = b.g.node();
    b.g.targets.insert(
        unseen,
        Target {
            this: None,
            params: Vec::new(),
            sink: Some(b.escape),
            ret: b.escape,
        },
    );
    b.unseen_function = b.naming(unseen);
    for (i, func) in flat.functions.iter().enumerate() {
        let func = func.borrow();
        let frame = u32::try_from(i).expect("function count fits u32");
        let params = func
            .params
            .iter()
            .map(|p| b.local(frame, p.local_index))
            .collect();
        let slots = func
            .params
            .iter()
            .map(|p| Slot::of(&type_table, p.type_id))
            .collect();
        let dispatches = matches!(func.kind, FunctionKind::FnCanonicalDispatch { .. });
        b.callees.push(Callee {
            params,
            slots,
            analyzed: func.body.is_some() && !dispatches,
            dispatches,
        });
        let ret = b.g.node();
        b.returns.push(ret);
    }
    b.closure_calls = functors
        .iter()
        .map(|functor| {
            let call = functor.call_method.borrow();
            functions
                .id(&call.module_source, &call.name)
                .expect("closure planning adds each `$call` to the package")
        })
        .collect();
    b.functor_struct_calls = functors
        .iter()
        .zip(&b.closure_calls)
        .map(|(functor, &call)| (functor.struct_type_id, call))
        .collect();
    for global in &flat.globals {
        let node = b.global(&global.module_source, &global.name);
        b.frame = b.next_frame;
        b.next_frame += 1;
        b.return_to = node;
        if let Some(value) = b.eval(global.init.slot_expr()) {
            b.g.copy(value, node);
        }
    }
    for (i, func) in flat.functions.iter().enumerate() {
        let func = func.borrow();
        let Some(body) = &func.body else { continue };
        b.frame = u32::try_from(i).expect("function count fits u32");
        b.return_to = b.returns[i];
        if let Some(value) = b.block_value(body) {
            b.g.copy(value, b.return_to);
        }
    }
    b.g.solve();
    // Code the analysis cannot see may run under a call writing beyond what
    // it is handed, and write what escaped to it, as it may what a global
    // reaches.
    let global_nodes: Vec<u32> = b.globals.values().copied().chain([b.escape]).collect();
    let mut rep = std::mem::take(&mut b.g.rep);
    rep.flatten();
    let locals = std::mem::take(&mut b.locals);
    let owners = locals.iter().map(|(&key, &node)| (node, key)).collect();
    let mut result = PointsTo {
        functions: FuncIndex::default(),
        locals,
        owners,
        pts: std::mem::take(&mut b.g.pts),
        locations: std::mem::take(&mut b.g.locations),
        rep,
        handed: std::mem::take(&mut b.handed),
        written: std::mem::take(&mut b.written),
        globals: std::mem::take(&mut b.globals),
        global_reach: IndexSet::default(),
    };
    result.global_reach = result.reach_until(global_nodes, &IndexSet::default());
    drop(b);
    result.functions = functions;
    result
}

impl Builder<'_> {
    fn local(&mut self, frame: Frame, local: u32) -> u32 {
        if let Some(&node) = self.locals.get(&(frame, local)) {
            return node;
        }
        let node = self.g.node();
        self.locals.insert((frame, local), node);
        if let Some(&ty) = self.local_types.get(&(frame, local))
            && !self.names.of(ty)
        {
            self.g.inert.insert(node);
        }
        node
    }

    fn global(&mut self, module: &ModuleSource, name: &str) -> u32 {
        if let Some(&node) = self.globals.get(&(module.clone(), name.to_string())) {
            return node;
        }
        let node = self.g.node();
        self.globals
            .insert((module.clone(), name.to_string()), node);
        node
    }

    /// A function value running `frame`'s function: a location holding what
    /// the closure captured, which a closure's `$call` takes as `self`.
    fn function_value(&mut self, frame: Frame, is_closure: bool, captured: Vec<u32>) -> u32 {
        let object = self.g.node();
        for c in captured {
            self.g.copy(c, object);
        }
        let value = self.naming(object);
        let target = Target {
            this: is_closure.then_some(value),
            params: self.callees[frame as usize].params.clone(),
            sink: None,
            ret: self.returns[frame as usize],
        };
        self.g.targets.insert(object, target);
        value
    }

<<<<<<< HEAD
    /// [`StoredValues::place_or_temporary`], recorded for the walk as written.
||||||| f216053bd
    /// A node holding the union of `values`, `None` where there is nothing.
    fn join(&mut self, values: impl IntoIterator<Item = Option<u32>>) -> Option<u32> {
        let values: Vec<u32> = values.into_iter().flatten().collect();
        match values.as_slice() {
            [] => None,
            [one] => Some(*one),
            _ => {
                let node = self.g.node();
                for v in values {
                    self.g.copy(v, node);
                }
                Some(node)
            }
        }
    }

    /// The node naming the location `loc` alone. Nothing else may flow into it.
    fn naming(&mut self, loc: u32) -> u32 {
        if let Some(&node) = self.naming.get(&loc) {
            return node;
        }
        let node = self.g.node();
        self.g.add(node, loc);
        self.naming.insert(loc, node);
        node
    }

    /// The node holding what the locations in `reference`'s set hold. Nothing
    /// else may flow into it.
    fn held_by(&mut self, reference: u32) -> u32 {
        if let Some(&node) = self.held_by.get(&reference) {
            return node;
        }
        let node = self.g.node();
        self.g.load(reference, node);
        self.held_by.insert(reference, node);
        node
    }

    fn deref(&mut self, reference: Option<u32>) -> Option<u32> {
        reference.map(|r| self.held_by(r))
    }

    /// The node whose set is the storage `expr` names, evaluating what it
    /// reads, or `None` for an expression no storage holds, which is then left
    /// unevaluated.
    fn place(&mut self, expr: &TirExpr) -> Option<u32> {
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                let loc = self.local(self.frame, *index);
                Some(self.naming(loc))
            }
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => {
                let loc = self.global(module_source, name);
                Some(self.naming(loc))
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => Some(self.referent(inner)),
            TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner } => self.projected(inner),
            TirExprKind::Index { expr: inner, index } => {
                let place = self.projected(inner)?;
                self.eval(index);
                Some(place)
            }
            _ => None,
        }
    }

    /// The storage a projection over `base` names: `base`'s own, or what it
    /// refers to where it is a reference read through.
    fn projected(&mut self, base: &TirExpr) -> Option<u32> {
        if self.type_table.is_spelled_reference(base.type_id) {
            Some(self.referent(base))
        } else {
            self.place(base)
        }
    }

    /// The storage the reference `reference` evaluates to names.
    fn referent(&mut self, reference: &TirExpr) -> u32 {
        self.eval(reference).unwrap_or_else(|| self.g.node())
    }

    /// The storage a reference to, or an assignment to, `expr` names: its place,
    /// or a temporary holding its value, as `get().field = v` writes.
=======
    /// A node holding the union of `values`, `None` where there is nothing.
    fn join(&mut self, values: impl IntoIterator<Item = Option<u32>>) -> Option<u32> {
        let values: Vec<u32> = values.into_iter().flatten().collect();
        match values.as_slice() {
            [] => None,
            [one] => Some(*one),
            _ => {
                let node = self.g.node();
                for v in values {
                    self.g.copy(v, node);
                }
                Some(node)
            }
        }
    }

    /// The node naming the location `loc` alone. Nothing else may flow into it.
    fn naming(&mut self, loc: u32) -> u32 {
        if let Some(&node) = self.naming.get(&loc) {
            return node;
        }
        let node = self.g.node();
        self.g.add(node, loc);
        self.naming.insert(loc, node);
        node
    }

    /// The node holding what the locations in `reference`'s set hold. Nothing
    /// else may flow into it.
    fn held_by(&mut self, reference: u32) -> u32 {
        if let Some(&node) = self.held_by.get(&reference) {
            return node;
        }
        let node = self.g.node();
        self.g.load(reference, node);
        self.held_by.insert(reference, node);
        node
    }

    fn deref(&mut self, reference: Option<u32>) -> Option<u32> {
        reference.map(|r| self.held_by(r))
    }

    /// The node whose set is the storage `expr` names, evaluating what it
    /// reads, or `None` for an expression no storage holds, which is then left
    /// unevaluated.
    fn place(&mut self, expr: &TirExpr) -> Option<u32> {
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                let loc = self.local(self.frame, *index);
                Some(self.naming(loc))
            }
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => {
                let loc = self.global(module_source, name);
                Some(self.naming(loc))
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => Some(self.referent(inner)),
            TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner } => self.projected(inner),
            TirExprKind::Index { expr: inner, index } => {
                let place = self.projected(inner)?;
                self.eval(index);
                Some(place)
            }
            _ => None,
        }
    }

    /// The storage a projection over `base` names: `base`'s own, or what it
    /// refers to where it is a reference read through.
    fn projected(&mut self, base: &TirExpr) -> Option<u32> {
        if self.type_table.is_reference(base.type_id) {
            Some(self.referent(base))
        } else {
            self.place(base)
        }
    }

    /// The storage the reference `reference` evaluates to names.
    fn referent(&mut self, reference: &TirExpr) -> u32 {
        self.eval(reference).unwrap_or_else(|| self.g.node())
    }

    /// The storage a reference to, or an assignment to, `expr` names: its place,
    /// or a temporary holding its value, as `get().field = v` writes.
>>>>>>> origin/main
    fn referenced(&mut self, expr: &TirExpr) -> u32 {
        let place = self.place_or_temporary(expr);
        note_site(&mut self.written, expr, place);
        place
    }

    /// Evaluate `arg` for a slot that may take it by reference: its value, and
    /// its own storage where `by_ref` takes a value-typed place by reference. A
    /// reference argument names the storage in its value already.
    ///
    /// Recorded for the walk is what the callee can write through it: the
    /// value where its type holds a writable handle, and its own storage where
    /// the slot is a `&mut`.
    fn hand(&mut self, arg: &TirExpr, slot: Slot) -> Option<u32> {
        let (value, own) = if slot.by_ref && !self.type_table.is_reference(arg.type_id) {
            self.operand(arg)
        } else {
            (self.eval(arg), None)
        };
        let writable_value = value.filter(|_| self.writes.of(arg.type_id));
        let writable_own = own.filter(|_| slot.writes);
        let recorded = self
            .join([writable_value, writable_own])
            .unwrap_or_else(|| self.g.node());
        note_site(&mut self.handed, arg, recorded);
        self.join([value, own])
    }

    fn call(&mut self, id: Frame, args: &mut dyn Iterator<Item = &TirExpr>) -> Option<u32> {
        let callee = &self.callees[id as usize];
        let slots = callee.slots.clone();
        if callee.dispatches {
            return self.opaque_call(&slots, args);
        }
        if !callee.analyzed {
            return self.local_merge(&slots, args);
        }
        let params = callee.params.clone();
        for (i, arg) in args.enumerate() {
            let value = self.hand(arg, slots[i]);
            if let Some(value) = value {
                self.g.copy(value, params[i]);
            }
        }
        Some(self.returns[id as usize])
    }

    /// A call the analysis cannot follow into: everything handed escapes, and
    /// the result is what escapes. A parameter `slots` does not cover may
    /// take its argument by reference and write.
    fn opaque_call(
        &mut self,
        slots: &[Slot],
        args: &mut dyn Iterator<Item = &TirExpr>,
    ) -> Option<u32> {
        for (i, arg) in args.enumerate() {
            let slot = slots.get(i).copied().unwrap_or(Slot::UNKNOWN);
            if let Some(v) = self.hand(arg, slot) {
                self.g.copy(v, self.escape);
            }
        }
        Some(self.escape)
    }

    /// How each parameter of a value of type `callee` takes its argument.
    fn fn_slots(&self, callee: TypeId) -> Vec<Slot> {
        let tt = self.type_table;
        let ResolvedType::Function { params, .. } = tt.get(tt.peel_refs(callee)) else {
            unreachable!("an indirect call's callee is a function value");
        };
        params.iter().map(|&p| Slot::of(tt, p)).collect()
    }

    /// A body-less callee: what any argument carries or names, or what that
    /// storage holds, may be stored through a `&mut` parameter and returned.
    fn local_merge(
        &mut self,
        slots: &[Slot],
        args: &mut dyn Iterator<Item = &TirExpr>,
    ) -> Option<u32> {
        let carried = self.g.node();
        let written = self.g.node();
        for (i, arg) in args.enumerate() {
            let Some(handed) = self.hand(arg, slots[i]) else {
                continue;
            };
            self.g.copy(handed, carried);
            if slots[i].writes {
                self.g.copy(handed, written);
            }
        }
        let held = self.held_by(carried);
        self.g.copy(held, carried);
        self.g.store(written, carried);
        Some(carried)
    }

    fn builtin_call(&mut self, decl: &BuiltinDeclaration, args: &[&TirExpr]) -> Option<u32> {
        let handed: Vec<Option<u32>> = args
            .iter()
            .enumerate()
            .map(|(i, arg)| self.hand(arg, declared_slot(decl, i)))
            .collect();
        Some(self.declared_result(decl, args, &handed))
    }

    fn assign(&mut self, target: &TirExpr, value: Option<u32>) {
        if let TirExprKind::Local { index, .. } = &target.kind {
            let node = self.local(self.frame, *index);
            if let Some(v) = value {
                self.g.copy(v, node);
            }
        } else {
            let place = self.referenced(target);
            if let Some(v) = value {
                self.g.store(place, v);
            }
        }
    }

<<<<<<< HEAD
||||||| f216053bd
    /// Bind `pattern` to `scrutinee`, evaluated as [`Self::operand`] to `value`
    /// and `own`.
    fn bind_pattern(
        &mut self,
        pattern: &TirPattern,
        scrutinee: &TirExpr,
        (value, own): (Option<u32>, Option<u32>),
    ) {
        let mut binds: IndexSet<u32> = IndexSet::default();
        collect_pattern_bindings(pattern, &mut binds);
        if binds.is_empty() {
            return;
        }
        // A binding takes part of the value, or what it refers to, or — lifted
        // to a reference to the scrutinee — the scrutinee's own storage.
        let referent = if self.type_table.is_spelled_reference(scrutinee.type_id) {
            self.deref(value)
        } else {
            None
        };
        for local in binds {
            let node = self.local(self.frame, local);
            for v in [value, referent, own].into_iter().flatten() {
                self.g.copy(v, node);
            }
        }
    }

    fn block_value(&mut self, block: &TirBlock) -> Option<u32> {
        let mut tail = None;
        let last = block.stmts.len().saturating_sub(1);
        for (i, stmt) in block.stmts.iter().enumerate() {
            let value = self.stmt(stmt);
            if i == last {
                tail = value;
            }
        }
        tail
    }

    fn stmt(&mut self, stmt: &TirStmt) -> Option<u32> {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index, value, ..
            } => {
                let v = value.as_ref().and_then(|value| self.eval(value));
                let node = self.local(self.frame, *local_index);
                if let Some(v) = v {
                    self.g.copy(v, node);
                }
                None
            }
            TirStmtKind::Expr(e) => self.eval(e),
            TirStmtKind::Return { value } => {
                if let Some(v) = value.as_ref().and_then(|v| self.eval(v)) {
                    self.g.copy(v, self.return_to);
                }
                None
            }
            TirStmtKind::TaskReturn { value } | TirStmtKind::Yield { value } => {
                if let Some(v) = self.eval(value) {
                    self.g.copy(v, self.return_to);
                }
                None
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.eval(condition);
                self.block_value(then_block);
                if let Some(b) = else_block {
                    self.block_value(b);
                }
                None
            }
            TirStmtKind::Loop { body } => {
                self.block_value(body);
                None
            }
            TirStmtKind::Break { label, value } => {
                let v = value.as_ref().and_then(|v| self.eval(v));
                if let (Some(v), Some(label)) = (v, label)
                    && let Some(&(_, node)) = self.labels.iter().rev().find(|(l, _)| l == label)
                {
                    self.g.copy(v, node);
                }
                None
            }
            TirStmtKind::Continue => None,
            TirStmtKind::LabeledBlock { block, .. } => {
                self.block_value(block);
                None
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                let scrutinee = self.operand(value);
                self.bind_pattern(pattern, value, scrutinee);
                None
            }
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                self.eval(iterable);
                self.block_value(body);
                None
            }
        }
    }

    /// The node holding what `expr`'s value can reach, `None` for a value
    /// that carries nothing. Walks every subexpression for the flow it makes.
    fn eval(&mut self, expr: &TirExpr) -> Option<u32> {
        let value = self.eval_kind(expr);
        if !self.names.of(expr.type_id) {
            return None;
        }
        value
    }

=======
    /// Bind `pattern` to `scrutinee`, evaluated as [`Self::operand`] to `value`
    /// and `own`.
    fn bind_pattern(
        &mut self,
        pattern: &TirPattern,
        scrutinee: &TirExpr,
        (value, own): (Option<u32>, Option<u32>),
    ) {
        let mut binds: IndexSet<u32> = IndexSet::default();
        collect_pattern_bindings(pattern, &mut binds);
        if binds.is_empty() {
            return;
        }
        // A binding takes part of the value, or what it refers to, or — lifted
        // to a reference to the scrutinee — the scrutinee's own storage.
        let referent = if self.type_table.is_reference(scrutinee.type_id) {
            self.deref(value)
        } else {
            None
        };
        for local in binds {
            let node = self.local(self.frame, local);
            for v in [value, referent, own].into_iter().flatten() {
                self.g.copy(v, node);
            }
        }
    }

    fn block_value(&mut self, block: &TirBlock) -> Option<u32> {
        let mut tail = None;
        let last = block.stmts.len().saturating_sub(1);
        for (i, stmt) in block.stmts.iter().enumerate() {
            let value = self.stmt(stmt);
            if i == last {
                tail = value;
            }
        }
        tail
    }

    fn stmt(&mut self, stmt: &TirStmt) -> Option<u32> {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index, value, ..
            } => {
                let v = value.as_ref().and_then(|value| self.eval(value));
                let node = self.local(self.frame, *local_index);
                if let Some(v) = v {
                    self.g.copy(v, node);
                }
                None
            }
            TirStmtKind::Expr(e) => self.eval(e),
            TirStmtKind::Return { value } => {
                if let Some(v) = value.as_ref().and_then(|v| self.eval(v)) {
                    self.g.copy(v, self.return_to);
                }
                None
            }
            TirStmtKind::TaskReturn { value } | TirStmtKind::Yield { value } => {
                if let Some(v) = self.eval(value) {
                    self.g.copy(v, self.return_to);
                }
                None
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.eval(condition);
                self.block_value(then_block);
                if let Some(b) = else_block {
                    self.block_value(b);
                }
                None
            }
            TirStmtKind::Loop { body } => {
                self.block_value(body);
                None
            }
            TirStmtKind::Break { label, value } => {
                let v = value.as_ref().and_then(|v| self.eval(v));
                if let (Some(v), Some(label)) = (v, label)
                    && let Some(&(_, node)) = self.labels.iter().rev().find(|(l, _)| l == label)
                {
                    self.g.copy(v, node);
                }
                None
            }
            TirStmtKind::Continue => None,
            TirStmtKind::LabeledBlock { block, .. } => {
                self.block_value(block);
                None
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                let scrutinee = self.operand(value);
                self.bind_pattern(pattern, value, scrutinee);
                None
            }
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                self.eval(iterable);
                self.block_value(body);
                None
            }
        }
    }

    /// The node holding what `expr`'s value can reach, `None` for a value
    /// that carries nothing. Walks every subexpression for the flow it makes.
    fn eval(&mut self, expr: &TirExpr) -> Option<u32> {
        let value = self.eval_kind(expr);
        if !self.names.of(expr.type_id) {
            return None;
        }
        value
    }

>>>>>>> origin/main
    /// What a part of `whole` carries: what `whole` carries, or where `whole`
    /// is a reference read through, what the storage it names holds.
    fn part_of(&mut self, whole: &TirExpr) -> Option<u32> {
        let v = self.eval(whole);
        if self.type_table.is_reference(whole.type_id) {
            self.deref(v)
        } else {
            v
        }
    }

    fn eval_kind(&mut self, expr: &TirExpr) -> Option<u32> {
        match &expr.kind {
            TirExprKind::Local { index, .. } => Some(self.local(self.frame, *index)),
            TirExprKind::GlobalVarGet {
                module_source,
                name,
            } => Some(self.global(module_source, name)),
            TirExprKind::GlobalVarSet {
                module_source,
                name,
                value,
            } => {
                let node = self.global(module_source, name);
                if let Some(v) = self.eval(value) {
                    self.g.copy(v, node);
                }
                None
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: place,
            } => Some(self.referenced(place)),
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            } => {
                let v = self.eval(inner);
                self.deref(v)
            }
            TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. } => self.part_of(inner),
            TirExprKind::Convert { expr: inner, .. } | TirExprKind::Reinterpret { expr: inner } => {
                let v = self.eval(inner);
                if self.type_table.is_reference(inner.type_id)
                    && !self.type_table.is_reference(expr.type_id)
                {
                    self.deref(v)
                } else {
                    v
                }
            }
            TirExprKind::Index { expr: inner, index } => {
                self.eval(index);
                self.part_of(inner)
            }
            TirExprKind::Assign { target, value } => {
                let v = self.eval(value);
                self.assign(target, v);
                None
            }
            TirExprKind::Call { func, args, .. } => {
                let mut args = args.iter().map(|a| &a.expr);
                if let Some(decl) = self.builtins.get(&**func) {
                    let args: Vec<&TirExpr> = args.collect();
                    return self.builtin_call(decl, &args);
                }
                match self.functions.id(&func.module_source, &func.name) {
                    Some(id) => self.call(id, &mut args),
                    None => self.opaque_call(&[], &mut args),
                }
            }
            TirExprKind::CmRawCall { args, .. } => self.opaque_call(&[], &mut args.iter()),
            TirExprKind::IndirectCall { callee, args } => {
                let slots = self.fn_slots(callee.type_id);
                let v = self
                    .hand(
                        callee,
                        Slot {
                            by_ref: false,
                            writes: false,
                        },
                    )
                    .expect("a function value names the function it runs");
                let args = args
                    .iter()
                    .zip(slots)
                    .map(|(arg, slot)| self.hand(arg, slot))
                    .collect();
                let result = self.g.node();
                self.g.call_site(
                    v,
                    Site {
                        args: Args::Each(args),
                        result,
                        fallback: None,
                    },
                );
                Some(result)
            }
            TirExprKind::FuncRef {
                module_source,
                name,
                ..
            } => Some(match self.functions.id(module_source, name) {
                Some(id) if self.callees[id as usize].analyzed => {
                    self.function_value(id, false, Vec::new())
                }
                // No body carries the flow from its parameters.
                _ => self.unseen_function,
            }),
            TirExprKind::Block(block) => self.block_value(block),
            TirExprKind::If {
                condition,
                then_branch,
                else_branch,
            } => self.if_value(condition, then_branch, else_branch.as_deref()),
            TirExprKind::Match { expr: scrut, arms } => self.match_value(scrut, arms),
            TirExprKind::LabeledBlock { label, block, .. } => {
                let node = self.g.node();
                self.labels.push((label.clone(), node));
                let tail = self.block_value(block);
                self.labels.pop();
                if let Some(t) = tail {
                    self.g.copy(t, node);
                }
                Some(node)
            }
            TirExprKind::WithHandler { bindings, body, .. } => {
                for binding in bindings {
                    if let Some(v) = self.eval(&binding.handler) {
                        self.g.copy(v, self.escape);
                    }
                }
                self.block_value(body)
            }
            TirExprKind::Closure {
                captures,
                functor_id,
                ..
            } => {
                let functor = functor_id.expect("closure planning numbers every closure");
                let call = self.closure_calls[functor as usize];
                let mut held = Vec::new();
                for capture in captures {
                    match capture.source {
                        CaptureSource::Local(index) => {
                            let node = self.local(self.frame, index);
                            // A capture by reference holds the local's storage.
                            if self.type_table.is_reference(capture.type_id) {
                                held.push(self.naming(node));
                            }
                            held.push(node);
                        }
                        // What the enclosing `$call` captured: its `self` holds it.
                        CaptureSource::Capture(_) => {
                            let this = self.callees[self.frame as usize].params[0];
                            held.push(self.held_by(this));
                        }
                    }
                }
                Some(self.function_value(call, true, held))
            }
            // A closure passed to a callee specialized on it: the struct its
            // captures fill, handed over as the closure value it stands for.
            TirExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } if self.type_table.is_reference(expr.type_id) => {
                let call = self.functor_struct_calls[struct_type];
                let held = fields.iter().filter_map(|f| self.eval(&f.value)).collect();
                Some(self.function_value(call, true, held))
            }
            TirExprKind::Capture { .. } => {
                unreachable!("closure planning rewrites a capture into a read of `self`")
            }
            TirExprKind::VariadicTupleComprehension {
                iterable,
                destructure,
                body,
                ..
            } => {
                self.eval(iterable);
                for stmt in destructure {
                    self.stmt(stmt);
                }
                self.eval(body)
            }
            _ => self.children_value(expr),
        }
    }
}

impl StoredValues for Builder<'_> {
    fn graph(&mut self) -> &mut Graph {
        &mut self.g
    }

    fn type_table(&self) -> &TypeTable {
        self.type_table
    }

    fn holds_handle(&self, ty: TypeId) -> bool {
        self.names.of(ty)
    }

    fn escape(&self) -> u32 {
        self.escape
    }

    fn local_place(&mut self, index: u32) -> u32 {
        let loc = self.local(self.frame, index);
        self.naming(loc)
    }

    fn global_place(&mut self, module: &ModuleSource, name: &str) -> u32 {
        let loc = self.global(module, name);
        self.naming(loc)
    }

    fn write(&mut self, into: u32, from: u32) {
        self.g.store(into, from);
    }

    fn naming(&mut self, loc: u32) -> u32 {
        if let Some(&node) = self.naming.get(&loc) {
            return node;
        }
        let node = self.g.node();
        self.g.add(node, loc);
        self.naming.insert(loc, node);
        node
    }

    fn held_by(&mut self, reference: u32) -> u32 {
        if let Some(&node) = self.held_by.get(&reference) {
            return node;
        }
        let node = self.g.node();
        self.g.load(reference, node);
        self.held_by.insert(reference, node);
        node
    }

    fn bind_pattern(&mut self, pattern: &TirPattern, scrutinee: &TirExpr, (value, own): Operand) {
        let mut binds: IndexSet<u32> = IndexSet::default();
        collect_pattern_bindings(pattern, &mut binds);
        if binds.is_empty() {
            return;
        }
        // A binding takes part of the value, or what it refers to, or — lifted
        // to a reference to the scrutinee — the scrutinee's own storage.
        let referent = if self.type_table.is_spelled_reference(scrutinee.type_id) {
            self.deref(value)
        } else {
            None
        };
        for local in binds {
            let node = self.local(self.frame, local);
            for v in [value, referent, own].into_iter().flatten() {
                self.g.copy(v, node);
            }
        }
    }

    fn stmt(&mut self, stmt: &TirStmt) -> Option<u32> {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index, value, ..
            } => {
                let v = value.as_ref().and_then(|value| self.eval(value));
                let node = self.local(self.frame, *local_index);
                if let Some(v) = v {
                    self.g.copy(v, node);
                }
                None
            }
            TirStmtKind::Expr(e) => self.eval(e),
            TirStmtKind::Return { value } => {
                if let Some(v) = value.as_ref().and_then(|v| self.eval(v)) {
                    self.g.copy(v, self.return_to);
                }
                None
            }
            TirStmtKind::TaskReturn { value } | TirStmtKind::Yield { value } => {
                if let Some(v) = self.eval(value) {
                    self.g.copy(v, self.return_to);
                }
                None
            }
            TirStmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                self.eval(condition);
                self.block_value(then_block);
                if let Some(b) = else_block {
                    self.block_value(b);
                }
                None
            }
            TirStmtKind::Loop { body } => {
                self.block_value(body);
                None
            }
            TirStmtKind::Break { label, value } => {
                let v = value.as_ref().and_then(|v| self.eval(v));
                if let (Some(v), Some(label)) = (v, label)
                    && let Some(&(_, node)) = self.labels.iter().rev().find(|(l, _)| l == label)
                {
                    self.g.copy(v, node);
                }
                None
            }
            TirStmtKind::Continue => None,
            TirStmtKind::LabeledBlock { block, .. } => {
                self.block_value(block);
                None
            }
            TirStmtKind::LetDestructure { pattern, value } => {
                let scrutinee = self.operand(value);
                self.bind_pattern(pattern, value, scrutinee);
                None
            }
            TirStmtKind::VariadicForOf { iterable, body, .. } => {
                self.eval(iterable);
                self.block_value(body);
                None
            }
        }
    }

    fn eval(&mut self, expr: &TirExpr) -> Option<u32> {
        let value = self.eval_kind(expr);
        if !self.names.of(expr.type_id) {
            return None;
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::Graph;

    #[test]
    fn a_node_merged_twice_carries_along_its_own_edges() {
        // `z -> a -> b` statically, and `b -> z` only once the solve carries
        // `b` into `q`'s set, so the cycle collapses mid-solve. `a` is fed
        // and `b` is a location, so neither merges ahead of the solve. Only
        // `z` holds a location, `l`, and only `b` loads through it, so `w`
        // gains what `l` holds only if `b`'s load is carried past the ones
        // `z` already held.
        let mut g = Graph::default();
        let [z, a, b, v, w, l, m, q, x] = [(); 9].map(|()| g.node());
        g.add(l, m);
        g.add(z, l);
        g.load(z, v);
        g.load(b, w);
        g.load(x, a);
        g.copy(a, b);
        g.copy(z, a);
        g.load(q, z);
        g.add(q, b);
        g.solve_substituted();
        let root = g.find(b);
        for node in [z, a] {
            assert_eq!(g.find(node), root);
        }
        for node in [v, w] {
            let node = g.find(node);
            assert_eq!(g.locations_in(node), [m]);
        }
    }

    #[test]
    fn nodes_copying_alike_merge_unless_fed() {
        // `x`, `y` and `z` each copy `s` and `t`; `y` also holds `l`, which
        // `s` holds already, and `z` holds `p` of its own. `f` copies them too
        // but a load feeds it, so it may gain more and merges with none.
        let mut g = Graph::default();
        let [s, t, x, y, z, f, l, k, p] = [(); 9].map(|()| g.node());
        g.add(s, l);
        g.add(t, k);
        g.add(y, l);
        g.add(z, k);
        g.add(z, p);
        for node in [x, y, z, f] {
            g.copy(s, node);
            g.copy(t, node);
        }
        g.load(s, f);
        g.solve_substituted();
        assert_eq!(g.find(x), g.find(y));
        for node in [z, f] {
            assert_ne!(g.find(node), g.find(x));
        }
        let [x, z] = [x, z].map(|node| g.find(node));
        assert_eq!(g.locations_in(x), [l, k]);
        assert_eq!(g.locations_in(z), [l, k, p]);
    }

    #[test]
    fn a_node_copying_one_source_and_holding_nothing_of_its_own_merges_into_it() {
        // `n` holds `l` only because `s` does, so its label is `s`'s.
        let mut g = Graph::default();
        let [s, n, l] = [(); 3].map(|()| g.node());
        g.add(s, l);
        g.copy(s, n);
        g.solve_substituted();
        assert_eq!(g.find(n), g.find(s));
    }
}
