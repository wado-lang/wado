//! Interprocedural reference-retention analysis: which reference-parameter
//! *positions* a function may persist beyond its call. A least fixpoint over
//! the call graph, sound as long as `carries` over-approximates.
//!
//! Three channels, apart by where the reference lands:
//! [`RetentionFacts::escapes`] reaches somewhere the caller cannot see,
//! [`RetentionFacts::into_result`] reaches the return value, and
//! [`RetentionFacts::into_param`] reaches a parameter the caller named, which the
//! caller resolves against its own argument there. Why the first two cannot be
//! one set is in WEP 2026-05-21. [`CallRetention`] answers every direct call:
//! a body from the fixpoint, a body-less declaration from what it states, and a
//! callee with neither as one that may keep every argument.
//!
//! An indirect call reads [`FunctorRows`], which answers per call site where it
//! can name the function values that reach one, and per functor type — the join
//! over every expression minting a value of that type — where it cannot.

use super::analyze::{Slot, SlotTypes};
use super::callgraph::{CallGraph, SpecializedCalls, body_ids};
use super::funcset::FuncKeyMap;
use super::place::{PlaceKind, PlaceRef, field_owner, unwrap_ref};
use super::reach::ClosureCaptures;
use crate::compiler_trace;
use crate::cut_memo::CutWalk;
use crate::flat_package::FlatPackage;
use crate::hashmap::{IndexMap, IndexSet};
use crate::lower::plan::value_copy::{analyze, is_scalar_type};
use crate::module_source::ModuleSource;
use crate::tir::{
    BuiltinDeclaration, BuiltinDeclarations, DeclarationTable, FunctionRef, ResolvedType,
    RetainInto, RetainSpec, ReturnConvention, TirBlock, TirExpr, TirExprKind, TirFunction,
    TirLocal, TirPattern, TirStmt, TirStmtKind, TirUnaryOp, TypeId, capture_source_locals,
};
use crate::tir_place::{local_index, root};
use crate::tir_visitor::TirRefVisitor;
use crate::token::Span;
use crate::type_table::TypeTable;
use std::cell::RefCell;

/// The destination of a position the callee hands back with its result. The
/// caller resolves it against the local it binds the result to.
pub const RESULT: u32 = u32::MAX;

/// The three ways a reference parameter outlives its call. See the module doc.
#[derive(Clone, Default)]
struct RetentionFacts {
    escapes: IndexSet<u32>,
    /// The types of the values an escaping position hands out of sight, where
    /// the walk saw each: an unknown callee keeps at most what its argument
    /// reaches, so `f(item)` lets an `item` escape and not the iterator it came
    /// out of. A position escaping without an entry may hand out the argument
    /// itself.
    escape_types: IndexMap<u32, IndexSet<TypeId>>,
    into_result: IndexSet<u32>,
    /// Retained parameter to the parameters it lands in. A destination the
    /// caller can name bounds the retention: the caller resolves it against its
    /// own argument there, and only what lands somewhere it cannot see escapes.
    into_param: IndexMap<u32, IndexSet<u32>>,
    /// Positions whose claim is on what the referent's elements hold rather
    /// than on the reference itself: a reference parameter of `holds_args`,
    /// `copies_args` or `stores_args`. An array of plain data hands on nothing,
    /// so the claim is gated on the argument's type at each call. Only a
    /// declaration states one; a body walk never does.
    elements: IndexSet<u32>,
}

impl RetentionFacts {
    /// What a call nothing describes may do: keep every argument out of sight,
    /// and hand every one back in its result.
    fn every(arity: usize) -> Self {
        let every: IndexSet<u32> = (0..u32::try_from(arity).unwrap()).collect();
        RetentionFacts {
            escapes: every.clone(),
            into_result: every,
            ..RetentionFacts::default()
        }
    }

    /// `source` escapes as values of `types`, or as the argument itself where
    /// `types` is `None`. Reports whether that widened anything: no entry is
    /// the widest, and a position's first escape sets the types it starts from.
    fn escape_as(&mut self, source: u32, types: Option<&IndexSet<TypeId>>) -> bool {
        let first = self.escapes.insert(source);
        match types {
            None => self.escape_types.swap_remove(&source).is_some() || first,
            Some(types) if first => {
                self.escape_types.insert(source, types.clone());
                true
            }
            Some(types) => self
                .escape_types
                .get_mut(&source)
                .is_some_and(|mine| extend(mine, types)),
        }
    }

    /// A `$call`'s facts as a call through its function value states them:
    /// the receiver is the value called, not an argument, so each other
    /// position moves down one, and one landing in the receiver lands in
    /// storage the caller cannot name, so it escapes.
    fn past_receiver(&self) -> RetentionFacts {
        let shift = |positions: &IndexSet<u32>| -> IndexSet<u32> {
            positions.iter().filter_map(|&p| p.checked_sub(1)).collect()
        };
        let mut out = RetentionFacts {
            escapes: shift(&self.escapes),
            escape_types: self
                .escape_types
                .iter()
                .filter_map(|(&p, types)| Some((p.checked_sub(1)?, types.clone())))
                .collect(),
            into_result: shift(&self.into_result),
            into_param: IndexMap::default(),
            elements: shift(&self.elements),
        };
        for (&source, destinations) in &self.into_param {
            let Some(source) = source.checked_sub(1) else {
                continue;
            };
            if destinations.contains(&0) {
                out.escape_as(source, None);
            }
            let named = shift(destinations);
            if !named.is_empty() {
                out.into_param.insert(source, named);
            }
        }
        out
    }

    /// Whether any channel claims `source`.
    fn claims(&self, source: u32) -> bool {
        self.escapes.contains(&source)
            || self.into_result.contains(&source)
            || self.into_param.contains_key(&source)
    }

    /// Absorb `other`, reporting whether anything grew.
    fn absorb(&mut self, other: &RetentionFacts) -> bool {
        let claimed_before: Vec<u32> = self
            .escapes
            .iter()
            .chain(self.into_result.iter())
            .chain(self.into_param.keys())
            .copied()
            .collect();
        let mut grew = false;
        for &source in &other.escapes {
            grew |= self.escape_as(source, other.escape_types.get(&source));
        }
        grew |= extend(&mut self.into_result, &other.into_result);
        for (&source, destinations) in &other.into_param {
            grew |= extend(self.into_param.entry(source).or_default(), destinations);
        }
        // An element claim is the narrower one, so a position keeps it only
        // while every side claiming that position claims its elements.
        for &source in &other.elements {
            if !claimed_before.contains(&source) {
                grew |= self.elements.insert(source);
            }
        }
        for source in self.elements.iter().copied().collect::<Vec<_>>() {
            if other.claims(source) && !other.elements.contains(&source) {
                self.elements.swap_remove(&source);
                grew = true;
            }
        }
        grew
    }

    /// Where each position the caller can resolve lands: a parameter, or
    /// [`RESULT`]. A position the callee also keeps out of sight is left out:
    /// naming one of its destinations would say the reference goes no further
    /// than there, and it does.
    fn bounded(&self) -> IndexMap<u32, IndexSet<u32>> {
        self.union()
            .into_iter()
            .filter(|source| !self.escapes.contains(source))
            .map(|source| {
                let mut destinations = self.into_param.get(&source).cloned().unwrap_or_default();
                if self.into_result.contains(&source) {
                    destinations.insert(RESULT);
                }
                (source, destinations)
            })
            .collect()
    }

    /// Every position that outlives the call somehow — what a reader with no
    /// argument list to resolve a destination against must assume.
    fn union(&self) -> IndexSet<u32> {
        let mut out = self.escapes.clone();
        for &p in &self.into_result {
            out.insert(p);
        }
        for &p in self.into_param.keys() {
            out.insert(p);
        }
        out
    }
}

/// What a value hands on, split by how it does. `is` are the positions the
/// value is itself a reference into; `holds` are the positions something inside
/// it is a reference into. A value can do both — a `&Sink` whose `Sink` keeps a
/// reference to the same parameter — so the two are not disjoint, and what the
/// value carries altogether is their union.
///
/// The split is what an element claim reads: one through a reference asks what
/// the referent's elements hold, which is `holds` and never `is`.
#[derive(Clone, Default)]
struct Carried {
    is: IndexSet<u32>,
    holds: IndexSet<u32>,
}

impl Carried {
    fn held(positions: IndexSet<u32>) -> Self {
        Carried {
            is: IndexSet::default(),
            holds: positions,
        }
    }

    fn all(&self) -> IndexSet<u32> {
        let mut out = self.is.clone();
        extend(&mut out, &self.holds);
        out
    }

    fn is_empty(&self) -> bool {
        self.is.is_empty() && self.holds.is_empty()
    }

    fn absorb(&mut self, other: &Carried) -> bool {
        extend(&mut self.is, &other.is) | extend(&mut self.holds, &other.holds)
    }
}

fn is_function_type(type_id: TypeId, type_table: &TypeTable) -> bool {
    matches!(type_table.get(type_id), ResolvedType::Function { .. })
}

/// Which of a body's parameter positions take a function value, and the
/// function type each is read at.
type FunctorParams = IndexMap<u32, TypeId>;

/// The function type each of `func`'s parameters holds a value of.
///
/// A specialization declares such a parameter at the one closure's own type
/// while its body still reads it at the function type, so what the body reads
/// answers where the signature cannot.
fn functor_params_of(func: &TirFunction, type_table: &TypeTable) -> FunctorParams {
    let mut reads = FunctorLocalReads {
        type_table,
        at: IndexMap::default(),
    };
    if let Some(body) = &func.body {
        reads.visit_block(body);
    }
    func.params
        .iter()
        .enumerate()
        .filter_map(|(position, param)| {
            let position = u32::try_from(position).unwrap();
            if is_function_type(param.type_id, type_table) {
                return Some((position, param.type_id));
            }
            reads.at.get(&param.local_index).map(|&at| (position, at))
        })
        .collect()
}

/// The function type each local is read at, for a parameter whose declared type
/// no longer says. A local read at two such types answers with the first.
struct FunctorLocalReads<'a> {
    type_table: &'a TypeTable,
    at: IndexMap<u32, TypeId>,
}

impl TirRefVisitor for FunctorLocalReads<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if let TirExprKind::Local { index, .. } = &expr.kind
            && is_function_type(expr.type_id, self.type_table)
        {
            self.at.entry(*index).or_insert(expr.type_id);
        }
        self.walk_expr_in_frame(expr);
    }
}

/// Insert every element of `src` into `dst`, reporting whether `dst` grew.
fn extend<T: Copy + Eq + std::hash::Hash>(dst: &mut IndexSet<T>, src: &IndexSet<T>) -> bool {
    let mut grew = false;
    for &p in src {
        grew |= dst.insert(p);
    }
    grew
}

/// Where a function value was minted: the function whose body holds the
/// expression, and where in that body. A synthesised expression carries no
/// distinct range, so two mints can share a key and are then read as one, which
/// only ever widens the answer.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MintId {
    owner: u32,
    span: Span,
}

/// The body a walk is analysing, as the function-typed parameters of that body
/// are named: a named function's, or one minted closure's.
#[derive(Clone, Copy)]
enum Owner {
    Named(u32),
    Mint(MintId),
}

impl Owner {
    /// The function whose body this one sits in, which is what a mint inside it
    /// is keyed by. A closure's mints belong to the function holding it.
    fn function(self) -> u32 {
        match self {
            Owner::Named(function) => function,
            Owner::Mint(id) => id.owner,
        }
    }

    fn site(self, position: u32) -> Site {
        match self {
            Owner::Named(function) => Site::Named(function, position),
            Owner::Mint(id) => Site::Mint(id, position),
        }
    }
}

/// A function-typed parameter position, of a named function or of a closure.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Site {
    Named(u32, u32),
    Mint(MintId, u32),
}

/// Whose parameters a call resolving to one mint feeds. A reference to a
/// declaration the call graph does not carry names no body, so an argument
/// handed to one is followed no further.
#[derive(Clone, Copy, PartialEq)]
enum MintTarget {
    Named(u32),
    Closure,
    Opaque,
}

/// What one minting expression says about the value it mints: whose parameters
/// a call resolving to it feeds, which of those take a function value, and what
/// the call keeps.
#[derive(Clone)]
struct MintRow {
    target: MintTarget,
    functor_params: IndexSet<u32>,
    facts: RetentionFacts,
}

/// One parameter namespace a call's arguments land in. `Unfollowed` is a body
/// this analysis does not walk, so what reaches it is not tracked.
#[derive(Clone, Copy)]
enum Landing {
    Named(u32),
    Closure(MintId),
    Unfollowed,
}

/// Which function values may reach a call. `Any` is every value of the callee's
/// type, which is what a functor row answers.
#[derive(Clone)]
enum Callees {
    Mints(IndexSet<MintId>),
    Any,
}

impl Default for Callees {
    fn default() -> Self {
        Callees::Mints(IndexSet::default())
    }
}

impl Callees {
    fn one(id: MintId) -> Self {
        let mut ids = IndexSet::default();
        ids.insert(id);
        Callees::Mints(ids)
    }

    fn absorb(&mut self, other: &Callees) -> bool {
        match (&mut *self, other) {
            (Callees::Any, _) => false,
            (_, Callees::Any) => {
                *self = Callees::Any;
                true
            }
            (Callees::Mints(mine), Callees::Mints(theirs)) => {
                let mut grew = false;
                for &id in theirs {
                    grew |= mine.insert(id);
                }
                grew
            }
        }
    }
}

/// What a call through a function value may keep.
///
/// A function value is minted in exactly two places — a reference to a named
/// function and a closure literal — and no function type crosses a Component
/// Model boundary, so joining the facts of every such expression of one type
/// bounds every call through a value of that type. A call site that can name
/// which of those values reach it joins only those instead.
#[derive(Default, Clone)]
pub struct FunctorRows {
    /// The functor types some expression in the package mints a value at,
    /// collected before the fixpoint so that "nothing mints this" and "not
    /// reached yet" stay apart: the first is read conservatively, the second is
    /// the bottom a least fixpoint starts from.
    minted: IndexSet<TypeId>,
    facts: IndexMap<TypeId, RetentionFacts>,
    /// Each mint's own facts, whose parameters a call resolving to it feeds,
    /// and which of those parameters take a function value.
    per_mint: IndexMap<MintId, MintRow>,
    /// Which values reach each function-typed parameter position.
    flow: IndexMap<Site, Callees>,
    /// Function types whose values reach a position this analysis stopped
    /// following. A parameter of such a type is read as holding any value of it.
    escaped: IndexSet<TypeId>,
    /// What each indirect call site keeps, by its callee expression. A reader
    /// outside the fixpoint has the expression and not the resolution, so this
    /// is where the per-site answer is published; two callee expressions sharing
    /// a key answer their join.
    at_call: IndexMap<(TypeId, Span), Retained>,
}

/// What a call keeps, and where the positions the caller can resolve land.
///
/// Every reading of a call gives one: the union with no destinations is the
/// answer a reader that cannot resolve a landing takes, and it is what a
/// position any contributing body keeps out of sight reads as.
#[derive(Default, Clone)]
pub struct Retained {
    kept: IndexSet<u32>,
    bounded: IndexMap<u32, IndexSet<u32>>,
    escaped: IndexMap<u32, Escape>,
}

/// What a position the call keeps out of sight hands out: values of `types`,
/// or the argument itself where that is `None`; and where else it lands, as
/// [`Retained::destinations`] names them.
#[derive(Clone)]
pub struct Escape {
    pub types: Option<IndexSet<TypeId>>,
    pub landings: IndexSet<u32>,
}

impl Retained {
    fn of(facts: &RetentionFacts) -> Self {
        let escaped = facts
            .escapes
            .iter()
            .map(|&source| {
                let mut landings = facts.into_param.get(&source).cloned().unwrap_or_default();
                if facts.into_result.contains(&source) {
                    landings.insert(RESULT);
                }
                let types = facts.escape_types.get(&source).cloned();
                (source, Escape { types, landings })
            })
            .collect();
        Retained {
            kept: facts.union(),
            bounded: facts.bounded(),
            escaped,
        }
    }

    /// What `position` escapes as, where the call keeps it out of sight.
    #[must_use]
    pub fn escape(&self, position: u32) -> Option<&Escape> {
        self.escaped.get(&position)
    }

    /// Join with another reading of the same call: it keeps what either keeps,
    /// and a position stays bounded only where every reading that keeps it says
    /// where it landed. A reading that does not keep a position says nothing
    /// about it, which is what lets the fixpoint start from keeping nothing.
    fn join(&mut self, other: &Retained) {
        // An escape in either reading escapes the join: as the union of what
        // each hands out, landing wherever either puts the position.
        let escaping: IndexSet<u32> = self
            .escaped
            .keys()
            .chain(other.escaped.keys())
            .copied()
            .collect();
        for source in escaping {
            let landings_of = |reading: &Retained| -> IndexSet<u32> {
                match (reading.escaped.get(&source), reading.bounded.get(&source)) {
                    (Some(escape), _) => escape.landings.clone(),
                    (None, Some(destinations)) => destinations.clone(),
                    (None, None) => IndexSet::default(),
                }
            };
            let mut landings = landings_of(self);
            extend(&mut landings, &landings_of(other));
            let types = match (self.escaped.get(&source), other.escaped.get(&source)) {
                (Some(mine), Some(theirs)) => match (&mine.types, &theirs.types) {
                    (Some(mine), Some(theirs)) => {
                        let mut both = mine.clone();
                        extend(&mut both, theirs);
                        Some(both)
                    }
                    _ => None,
                },
                (Some(only), None) | (None, Some(only)) => only.types.clone(),
                (None, None) => unreachable!("an escaping position escapes in one reading"),
            };
            self.escaped.insert(source, Escape { types, landings });
        }
        for (source, destinations) in &other.bounded {
            if self.kept.contains(source) {
                if let Some(mine) = self.bounded.get_mut(source) {
                    extend(mine, destinations);
                }
            } else {
                self.bounded.insert(*source, destinations.clone());
            }
        }
        self.bounded
            .retain(|source, _| !other.kept.contains(source) || other.bounded.contains_key(source));
        extend(&mut self.kept, &other.kept);
    }

    /// Every position the call keeps, for a reader with no landing to resolve.
    #[must_use]
    pub fn positions(&self) -> IndexSet<u32> {
        self.kept.clone()
    }

    #[must_use]
    pub fn keeps(&self, position: u32) -> bool {
        self.kept.contains(&position)
    }

    /// The parameter positions (or [`RESULT`]) the call puts `position` in, or
    /// `None` where it also keeps it somewhere the caller cannot name.
    #[must_use]
    pub fn destinations(&self, position: u32) -> Option<&IndexSet<u32>> {
        self.bounded.get(&position)
    }
}

impl FunctorRows {
    fn row(&self, callee_type: TypeId, arity: usize) -> RetentionFacts {
        if !self.minted.contains(&callee_type) {
            return RetentionFacts::every(arity);
        }
        self.facts.get(&callee_type).cloned().unwrap_or_default()
    }

    /// The facts of a call the walk resolved to `callees`. A resolved set joins
    /// exactly those mints; an unresolved one falls back to the type's row.
    fn row_of(&self, callees: &Callees, callee_type: TypeId, arity: usize) -> RetentionFacts {
        let Callees::Mints(ids) = callees else {
            return self.row(callee_type, arity);
        };
        if !self.minted.contains(&callee_type) {
            return self.row(callee_type, arity);
        }
        let mut out = RetentionFacts::default();
        for id in ids {
            if let Some(row) = self.per_mint.get(id) {
                out.absorb(&row.facts);
            }
        }
        out
    }

    /// What a value of `type_id` arriving at `site` may be. A type this analysis
    /// stopped following anywhere is read as any value of it.
    fn at_site(&self, site: Site, type_id: TypeId) -> Callees {
        if self.escaped.contains(&type_id) {
            return Callees::Any;
        }
        self.flow.get(&site).cloned().unwrap_or_default()
    }

    fn target(&self, id: MintId) -> Option<MintTarget> {
        self.per_mint.get(&id).map(|row| row.target)
    }

    /// Which of a minted closure's parameters take a function value.
    fn mint_functor_params(&self, id: MintId) -> Option<&IndexSet<u32>> {
        self.per_mint.get(&id).map(|row| &row.functor_params)
    }

    fn merge(&mut self, callee_type: TypeId, facts: &RetentionFacts) -> bool {
        self.facts.entry(callee_type).or_default().absorb(facts)
    }

    fn merge_mint(&mut self, id: MintId, row: &MintRow) -> bool {
        let entry = self.per_mint.entry(id).or_insert_with(|| MintRow {
            target: row.target,
            functor_params: row.functor_params.clone(),
            facts: RetentionFacts::default(),
        });
        // Two mints can share a key — a synthesised expression carries no
        // distinct range — and the fixpoint only terminates while every step
        // climbs. Disagreeing targets therefore join to the one that names no
        // body, rather than the later one replacing the earlier for ever.
        let mut grew = false;
        if entry.target != row.target && !matches!(entry.target, MintTarget::Opaque) {
            entry.target = MintTarget::Opaque;
            grew = true;
        }
        grew |= extend(&mut entry.functor_params, &row.functor_params);
        grew |= entry.facts.absorb(&row.facts);
        grew
    }

    fn flow_into(&mut self, site: Site, callees: &Callees) -> bool {
        self.flow.entry(site).or_default().absorb(callees)
    }

    /// What a call through `callee` may keep, for a reader outside the fixpoint.
    /// A site the walk did not publish falls back to the type's row.
    #[must_use]
    pub fn retained(&self, callee: &TirExpr, arity: usize) -> Retained {
        match self.at_call.get(&(callee.type_id, callee.span)) {
            Some(retained) => retained.clone(),
            None => Retained::of(&self.row(callee.type_id, arity)),
        }
    }
}

/// The functor types of every parameter a call from outside the package can
/// fill: an exported function carries values no call site here contributed, so
/// such a parameter is read as holding any value of its type.
fn unfollowed_functor_params(project: &FlatPackage, type_table: &TypeTable) -> IndexSet<TypeId> {
    let mut found = IndexSet::default();
    for func in &project.functions {
        let func = func.borrow();
        if !func.is_export {
            continue;
        }
        for at in functor_params_of(&func, type_table).values() {
            found.insert(*at);
        }
    }
    found
}

/// Every functor type a `Closure` or `FuncRef` expression mints a value at.
///
/// Read over the same tree the row's reader walks, which is what makes a
/// missing type mean "nothing mints this": a value has to be minted in a tree
/// to reach a call site in it, so a later phase minting one — a handler thunk
/// at closure lifting — cannot widen what an earlier reader already answered.
fn minted_functor_types(project: &FlatPackage, type_table: &TypeTable) -> IndexSet<TypeId> {
    let mut collector = MintedTypes {
        type_table,
        found: IndexSet::default(),
    };
    for func in &project.functions {
        let func = func.borrow();
        if let Some(body) = &func.body {
            collector.visit_block(body);
        }
    }
    collector.found
}

struct MintedTypes<'a> {
    type_table: &'a TypeTable,
    found: IndexSet<TypeId>,
}

impl TirRefVisitor for MintedTypes<'_> {
    fn visit_expr(&mut self, expr: &TirExpr) {
        if matches!(
            expr.kind,
            TirExprKind::Closure { .. } | TirExprKind::FuncRef { .. }
        ) && matches!(
            self.type_table.get(expr.type_id),
            ResolvedType::Function { .. }
        ) {
            self.found
                .extend(callable_as(expr.type_id, self.type_table));
        }
        self.walk_expr(expr);
    }
}

/// The functor types a value of `type_id` is called as: its own, and the
/// `fn mut` a `fn` coerces to where one is expected.
fn callable_as(type_id: TypeId, type_table: &TypeTable) -> impl Iterator<Item = TypeId> {
    std::iter::once(type_id).chain(type_table.find_fn_mut_of(type_id))
}

/// What one body's walk contributes beyond its own facts: the row of every
/// function value it mints, which values reach each callee's function-typed
/// parameters, the function types whose values it stopped following, and what
/// each of its indirect call sites keeps.
#[derive(Default)]
struct Contributions {
    mints: Vec<(MintId, TypeId, MintRow)>,
    flowed: Vec<(Site, Callees)>,
    escaping: IndexSet<TypeId>,
    at_call: Vec<((TypeId, Span), Retained)>,
}

impl Contributions {
    fn extend(&mut self, other: Contributions) {
        self.mints.extend(other.mints);
        self.flowed.extend(other.flowed);
        for type_id in other.escaping {
            self.escaping.insert(type_id);
        }
        self.at_call.extend(other.at_call);
    }
}

/// Its own module so that the rows stay private to it. A walk reads the rows
/// and the facts of the functions the call graph links its body to; the graph
/// re-walks it when those facts move, and a later round when it read a row,
/// which [`StoresOracle::read_rows`] knows only while every read goes through
/// [`StoresOracle::rows`].
mod oracle {
    use std::cell::Cell;

    use super::{CallGraph, CallRetention, Callees, FunctorParams, FunctorRows, RetentionFacts};
    use crate::hashmap::IndexMap;
    use crate::module_source::ModuleSource;
    use crate::tir::TirExpr;

    /// A callee's facts, in the current fixpoint iteration.
    pub(super) struct StoresOracle<'a> {
        pub(super) calls: &'a CallRetention,
        rows: &'a FunctorRows,
        read_rows: Cell<bool>,
        pub(super) call_graph: &'a CallGraph,
        /// Which of each function's parameters take a function value, by the
        /// dense id the call graph uses.
        functor_params: &'a [FunctorParams],
        /// The `$call` a call through each function-valued local of the body
        /// being walked runs, where closure lifting specialized it.
        specialized: Option<&'a IndexMap<u32, (ModuleSource, String)>>,
    }

    impl<'a> StoresOracle<'a> {
        pub(super) fn new(
            calls: &'a CallRetention,
            rows: &'a FunctorRows,
            call_graph: &'a CallGraph,
            functor_params: &'a [FunctorParams],
            specialized: Option<&'a IndexMap<u32, (ModuleSource, String)>>,
        ) -> Self {
            Self {
                calls,
                rows,
                read_rows: Cell::new(false),
                call_graph,
                functor_params,
                specialized,
            }
        }

        /// Facts for a call through `local`, of the body being walked, where
        /// that is a specialized functor's `$call`: its own, past the receiver.
        pub(super) fn through_specialized(&self, local: u32) -> Option<RetentionFacts> {
            let (module, name) = self.specialized?.get(&local)?;
            Some(self.calls.bodies.get(module, name)?.past_receiver())
        }

        pub(super) fn rows(&self) -> &FunctorRows {
            self.read_rows.set(true);
            self.rows
        }

        pub(super) fn read_rows(&self) -> bool {
            self.read_rows.get()
        }

        /// Facts for an indirect (functor) callee: the join over the values the
        /// walk resolved it to, or the callee type's row where it resolved none.
        pub(super) fn indirect(
            &self,
            callees: &Callees,
            callee: &TirExpr,
            arity: usize,
        ) -> RetentionFacts {
            self.rows().row_of(callees, callee.type_id, arity)
        }

        pub(super) fn functor_params(&self, function: u32) -> &FunctorParams {
            &self.functor_params[function as usize]
        }
    }
}

use oracle::StoresOracle;

/// What a direct call keeps of its arguments, whatever the callee is: a body
/// answers from the fixpoint, a body-less declaration from what it states, and
/// a callee with neither — a dispatch stub — may keep every argument.
pub struct CallRetention {
    bodies: FuncKeyMap<RetentionFacts>,
    declared: DeclarationTable<RetentionFacts>,
}

impl CallRetention {
    fn facts(&self, func: &FunctionRef, arity: usize) -> RetentionFacts {
        if let Some(facts) = self.bodies.get(&func.module_source, &func.name) {
            return facts.clone();
        }
        match self.declared.get(func) {
            Some(facts) => facts.clone(),
            None => RetentionFacts::every(arity),
        }
    }

    /// What a call to `func` with `arity` arguments keeps. A result that cannot
    /// hold a reference (`result_holds` false) hands nothing back.
    #[must_use]
    pub fn of_call(&self, func: &FunctionRef, arity: usize, result_holds: bool) -> Retained {
        let mut facts = self.facts(func, arity);
        if !result_holds {
            facts.into_result.clear();
        }
        Retained::of(&facts)
    }

    /// What `func`'s body keeps of its parameters, or `None` for a function
    /// without one.
    #[must_use]
    pub fn of_body(&self, func: &TirFunction) -> Option<Retained> {
        self.bodies
            .get(&func.module_source, &func.name)
            .map(Retained::of)
    }
}

/// What the fixpoint publishes: what each direct call keeps, and the row each
/// functor type carries.
pub struct RetentionSummary {
    pub calls: CallRetention,
    pub rows: FunctorRows,
}

pub fn compute_retention(
    project: &FlatPackage,
    call_graph: &CallGraph,
    builtins: &BuiltinDeclarations,
    closure_captures: &ClosureCaptures,
    specialized: &SpecializedCalls,
) -> RetentionSummary {
    let type_table = project.type_table.borrow();
    let mut calls = CallRetention {
        bodies: FuncKeyMap::default(),
        declared: builtins.map(declared_facts),
    };
    for func in &project.functions {
        let func = func.borrow();
        if func.body.is_some() {
            calls.bodies.insert(
                func.module_source.clone(),
                func.name.clone(),
                RetentionFacts::default(),
            );
        }
    }

    let carrying = RefCarrying::new(&type_table, closure_captures);
    let functor_params: Vec<FunctorParams> = project
        .functions
        .iter()
        .map(|func| functor_params_of(&func.borrow(), &type_table))
        .collect();
    let mut rows = FunctorRows {
        minted: minted_functor_types(project, &type_table),
        escaped: unfollowed_functor_params(project, &type_table),
        ..FunctorRows::default()
    };
    // A row is a whole-program join, so a function's facts depend on a minting
    // site the call graph gives no edge to. The worklist settles each round
    // against the rows it was given, and the round is repeated while any row
    // still grows; both lattices only ever gain positions, so this terminates.
    // A body that read no row walks the same against grown rows, so a later
    // round starts from the bodies that read one; their callers follow.
    let mut reads_rows = vec![false; project.functions.len()];
    let mut seeds: Vec<u32> = body_ids(project).collect();
    loop {
        let mut round = Contributions::default();
        call_graph.solve_from(seeds, |id| {
            let func = project.functions[id as usize].borrow();
            let Some(body) = &func.body else {
                return false;
            };
            let positions: Vec<(u32, TypeId)> = func
                .params
                .iter()
                .map(|p| (p.local_index, p.type_id))
                .collect();
            let (found, from_body) = {
                let oracle = StoresOracle::new(
                    &calls,
                    &rows,
                    call_graph,
                    &functor_params,
                    specialized.in_function(&func.module_source, &func.name),
                );
                let walked = facts_of_body(
                    &positions,
                    &functor_params[id as usize],
                    None,
                    &oracle,
                    &type_table,
                    &carrying,
                    Owner::Named(id),
                    BodyRef::Block(body),
                );
                reads_rows[id as usize] = oracle.read_rows();
                walked
            };
            round.extend(from_body);
            let mut merged = calls
                .bodies
                .get(&func.module_source, &func.name)
                .cloned()
                .unwrap_or_default();
            if !merged.absorb(&found) {
                return false;
            }
            calls
                .bodies
                .insert(func.module_source.clone(), func.name.clone(), merged);
            true
        });
        let mut grew = false;
        for (id, callee_type, row) in round.mints {
            for as_type in callable_as(callee_type, &type_table) {
                grew |= rows.merge(as_type, &row.facts);
            }
            grew |= rows.merge_mint(id, &row);
        }
        for (site, callees) in round.flowed {
            grew |= rows.flow_into(site, &callees);
        }
        for type_id in round.escaping {
            for as_type in callable_as(type_id, &type_table) {
                grew |= rows.escaped.insert(as_type);
            }
        }
        for (key, retained) in round.at_call {
            match rows.at_call.get_mut(&key) {
                Some(entry) => entry.join(&retained),
                None => {
                    rows.at_call.insert(key, retained);
                }
            }
        }
        if !grew {
            break;
        }
        seeds = (0..)
            .zip(&reads_rows)
            .filter(|&(_, &reads)| reads)
            .map(|(id, _)| id)
            .collect();
    }

    for func in &project.functions {
        let func = func.borrow();
        if let Some(facts) = calls.bodies.get(&func.module_source, &func.name) {
            compiler_trace!(
                "retention",
                "{} escapes={:?} into_result={:?} into_param={:?}",
                func.name,
                facts.escapes,
                facts.into_result,
                facts.into_param
            );
        }
    }

    RetentionSummary { calls, rows }
}

/// What one retention a declaration's storage implies states, by parameter
/// position. The single reading of one, so a declaration cannot mean two
/// things by it.
///
/// A named destination takes the bounded channel alone, and the result takes
/// `into_result`. A reference kept anywhere persists where the declaration
/// does not say, so both unbounded channels take it: the result is one of the
/// places it could be. `elements` claims what the referent holds rather than
/// the reference, which each call gates on the argument's own type.
fn declare_retention(facts: &mut RetentionFacts, retain: &RetainSpec<usize>) {
    let source = u32::try_from(retain.source).unwrap();
    if retain.elements {
        facts.elements.insert(source);
    }
    match retain.into {
        RetainInto::Param(destination) => {
            facts
                .into_param
                .entry(source)
                .or_default()
                .insert(u32::try_from(destination).unwrap());
        }
        RetainInto::Result => {
            facts.into_result.insert(source);
        }
        RetainInto::Anywhere => {
            facts.escapes.insert(source);
            facts.into_result.insert(source);
        }
    }
}

/// What a body-less declaration states, by parameter position: what it keeps,
/// and what its result is made of. `part_of_args` is the parameters it names,
/// and an owned result is nothing a retention does not route there. A
/// declaration whose storage implies no convention may hand back any
/// argument.
fn declared_facts(declaration: &BuiltinDeclaration) -> RetentionFacts {
    let mut facts = RetentionFacts::default();
    for retain in &declaration.retains {
        declare_retention(&mut facts, retain);
    }
    match &declaration.returns {
        Some(ReturnConvention::PartOf(params)) => {
            facts
                .into_result
                .extend(params.iter().map(|&p| u32::try_from(p).unwrap()));
        }
        Some(ReturnConvention::Owned) => {}
        None => {
            facts
                .into_result
                .extend(0..u32::try_from(declaration.arity).unwrap());
        }
    }
    facts
}

/// Whether a value of a type can hold a reference, memoized per `TypeId`.
/// `List::push` takes `Sink { r: &Item }` by value: a parameter carries a
/// reference when its type holds one, not only when it is one.
pub struct RefCarrying<'a> {
    type_table: &'a TypeTable,
    captures: &'a ClosureCaptures,
    memo: RefCell<IndexMap<TypeId, bool>>,
}

impl<'a> RefCarrying<'a> {
    #[must_use]
    pub fn new(type_table: &'a TypeTable, captures: &'a ClosureCaptures) -> Self {
        Self {
            type_table,
            captures,
            memo: RefCell::new(IndexMap::default()),
        }
    }

    #[must_use]
    pub fn type_table(&self) -> &'a TypeTable {
        self.type_table
    }
}

impl RefCarrying<'_> {
    #[must_use]
    pub fn holds(&self, type_id: TypeId) -> bool {
        self.walk(type_id, &mut CutWalk::new(false), Pointees::Any)
    }

    /// Whether a value of `type_id` can hold a reference into a `target`'s
    /// own storage: to it, or to a part of it that no reference stands
    /// between. A value read out of a `target` holds what it held, and none
    /// of that points at the `target`.
    #[must_use]
    pub fn holds_a_reference_into(&self, type_id: TypeId, target: TypeId) -> bool {
        self.holds_one_into(type_id, target, Elements::Apart)
    }

    /// [`Self::holds_a_reference_into`], where an element of an array `target`
    /// holds is a part of it too.
    #[must_use]
    pub fn holds_a_borrow_of(&self, type_id: TypeId, target: TypeId) -> bool {
        self.holds_one_into(type_id, target, Elements::Parts)
    }

    fn holds_one_into(&self, type_id: TypeId, target: TypeId, elements: Elements) -> bool {
        let mut parts = IndexSet::default();
        self.storage_parts(target, elements, &mut parts);
        self.walk(type_id, &mut CutWalk::new(false), Pointees::Into(&parts))
    }

    /// `type_id` and every type its storage holds in place, each by its
    /// representation head.
    fn storage_parts(&self, type_id: TypeId, elements: Elements, parts: &mut IndexSet<TypeId>) {
        let type_id = self.type_table.representation_head(type_id);
        if !parts.insert(type_id) {
            return;
        }
        let held = match self.type_table.get(type_id) {
            ResolvedType::Struct { .. } => self
                .type_table
                .struct_field_types(type_id)
                .map(<[TypeId]>::to_vec),
            ResolvedType::Tuple(elems) => Some(elems.clone()),
            ResolvedType::Variant { def, type_args } => {
                self.type_table.variant_instance_payloads(*def, type_args)
            }
            ResolvedType::BuiltinArray(element) => match elements {
                Elements::Parts => Some(vec![*element]),
                Elements::Apart => None,
            },
            _ => None,
        };
        for part in held.unwrap_or_default() {
            self.storage_parts(part, elements, parts);
        }
    }

    /// An answer that leans on a type still being walked is memoized only
    /// within this walk: the enclosing walk may still find the reference the
    /// cycle could not.
    fn walk(&self, type_id: TypeId, walk: &mut Walk, pointees: Pointees) -> bool {
        let memoized = matches!(pointees, Pointees::Any);
        if memoized && let Some(&answer) = self.memo.borrow().get(&type_id) {
            return answer;
        }
        let visited = walk.visit(type_id, |walk| self.members(type_id, walk, pointees));
        if memoized && visited.settled {
            self.memo.borrow_mut().insert(type_id, visited.answer);
        }
        visited.answer
    }

    fn any(&self, types: Vec<TypeId>, walk: &mut Walk, pointees: Pointees) -> bool {
        types.into_iter().any(|t| self.walk(t, walk, pointees))
    }

    fn members(&self, type_id: TypeId, walk: &mut Walk, pointees: Pointees) -> bool {
        match self.type_table.get(type_id) {
            ResolvedType::Ref(pointee) | ResolvedType::MutRef(pointee) => match pointees {
                Pointees::Any => true,
                Pointees::Into(parts) => {
                    let pointee = *pointee;
                    parts.contains(&self.type_table.representation_head(pointee))
                        || self.walk(pointee, walk, pointees)
                }
            },
            // Until erasure makes it a `MutRef`, a cell holds what it was given.
            ResolvedType::Shared(inner) => {
                let inner = *inner;
                self.walk(inner, walk, pointees)
            }
            // What a type parameter stands for is not known here.
            ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::AssocTypeProjection { .. } => true,
            ResolvedType::BuiltinArray(inner) => {
                let inner = *inner;
                self.walk(inner, walk, pointees)
            }
            ResolvedType::Newtype { base_type, .. } => {
                let base = *base_type;
                self.walk(base, walk, pointees)
            }
            ResolvedType::Struct { .. } => {
                match self.type_table.struct_field_types(type_id) {
                    Some(fields) => self.any(fields.to_vec(), walk, pointees),
                    // A type can name a struct instance no lowered code holds,
                    // whose fields nothing registered. Reading it as holding
                    // one only widens the carrier set.
                    None => true,
                }
            }
            ResolvedType::Tuple(elems) => {
                let elems = elems.clone();
                self.any(elems, walk, pointees)
            }
            // A payload that is not one of the template's parameters still
            // reads its parameters as unknown.
            ResolvedType::Variant { def, type_args } => {
                match self.type_table.variant_instance_payloads(*def, type_args) {
                    Some(payloads) => self.any(payloads, walk, pointees),
                    // A declaration the plan phase cannot see is read as
                    // holding one, which only widens the carrier set.
                    None if type_args.is_empty() => true,
                    None => {
                        let type_args = type_args.clone();
                        self.any(type_args, walk, pointees)
                    }
                }
            }
            // What the pack stands for is not known here, as a type parameter
            // is not; an inference variable is the same question unanswered.
            ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => true,
            // A closure holds what it captured, which its type does not name:
            // whatever any closure of its shape captured. A capture shares the
            // binding's storage rather than copying it, so any but a scalar is
            // the caller's storage. `make_reader(p)` returns a closure holding
            // `p`.
            ResolvedType::Function { .. } => self
                .captures
                .of(type_id, self.type_table)
                .iter()
                .any(|&t| !is_scalar_type(t, self.type_table)),
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Resource { .. } => false,
        }
    }

    /// Each binding of `pattern` over `source`, with the type of what it
    /// carries. That is the binding's own, except where match ergonomics binds
    /// `&` of a slot the reference copies into a new cell: it carries what the
    /// slot holds.
    fn binding_types(&self, pattern: &TirPattern, source: TypeId) -> Vec<(u32, TypeId)> {
        let tt = self.type_table;
        let scrutinee = Slot {
            ty: Some(source),
            kind: PlaceKind::Storage,
        };
        let mut out = Vec::new();
        analyze::for_each_pattern_binding_in(pattern, scrutinee, self, &mut |local, ty, slot| {
            let carries = match slot.ty {
                Some(held)
                    if !tt.is_spelled_reference(held)
                        && tt.is_spelled_reference(ty)
                        && PlaceRef::of(slot.kind, held, tt) == PlaceRef::NewCell =>
                {
                    held
                }
                _ => ty,
            };
            out.push((local, carries));
        });
        out
    }
}

impl SlotTypes for RefCarrying<'_> {
    fn struct_fields(&self, struct_type: TypeId) -> Option<Vec<TypeId>> {
        let fields = self
            .type_table
            .struct_field_types(field_owner(struct_type, self.type_table))
            .expect("a struct pattern matches a registered struct");
        Some(fields.to_vec())
    }

    fn tuple_elements(&self, tuple: TypeId) -> Option<Vec<TypeId>> {
        self.type_table
            .as_tuple(field_owner(tuple, self.type_table))
    }
}

type Walk = CutWalk<TypeId>;

/// Whether the elements of an array count among the parts of what holds it.
#[derive(Clone, Copy)]
enum Elements {
    Parts,
    Apart,
}

/// Which references a [`RefCarrying`] walk is looking for.
#[derive(Clone, Copy)]
enum Pointees<'p> {
    Any,
    /// One to a type of this set, as [`RefCarrying::storage_parts`] gives it.
    Into(&'p IndexSet<TypeId>),
}

/// The tree a body walk starts from: a function's block, or the expression a
/// closure's body is. Naming it lets one body be walked by two visitors.
#[derive(Clone, Copy)]
enum BodyRef<'a> {
    Block(&'a TirBlock),
    Expr(&'a TirExpr),
}

impl BodyRef<'_> {
    fn walk(self, visitor: &mut impl TirRefVisitor) {
        match self {
            BodyRef::Block(block) => visitor.visit_block(block),
            BodyRef::Expr(expr) => visitor.visit_expr(expr),
        }
    }
}

/// Where a reference-typed local must point.
///
/// The carrier map is a may-set: a local carries a position when some
/// assignment derived from it. This is the must-set — a local is anchored only
/// where every assignment to it roots at one of this body's parameters — so a
/// write through an anchored local lands inside those parameters and nowhere
/// else, which is what lets the bounded channel take it instead of an escape.
#[derive(Default)]
struct Anchors {
    at: IndexMap<u32, IndexSet<u32>>,
}

impl Anchors {
    /// The positions a write through `local` must land in, or `None` where
    /// some assignment to it goes somewhere this walk cannot name.
    fn of(&self, local: u32) -> Option<&IndexSet<u32>> {
        self.at
            .get(&local)
            .filter(|positions| !positions.is_empty())
    }
}

/// Where one assignment's value came from, reduced to what anchoring needs.
#[derive(Clone, Copy)]
enum Source {
    Param(u32),
    Local(u32),
    /// A call result, an rvalue, a global — a root this walk cannot name.
    Unknown,
}

/// Every assignment to a local in one body, as `(local, source)`.
struct AnchorScan<'a> {
    param_of_local: &'a IndexMap<u32, u32>,
    writes: Vec<(u32, Source)>,
}

impl AnchorScan<'_> {
    fn source_of(&self, value: &TirExpr) -> Source {
        match StoresWalker::place_root(unwrap_ref(value)) {
            Some((root, _)) => match self.param_of_local.get(&root) {
                Some(&position) => Source::Param(position),
                None => Source::Local(root),
            },
            None => Source::Unknown,
        }
    }

    fn bind(&mut self, local: u32, value: &TirExpr) {
        if self.param_of_local.contains_key(&local) {
            return;
        }
        let source = self.source_of(value);
        self.writes.push((local, source));
    }

    fn bind_pattern(&mut self, pattern: &TirPattern, value: &TirExpr) {
        let mut binds: IndexSet<u32> = IndexSet::default();
        analyze::collect_pattern_bindings(pattern, &mut binds);
        for b in binds {
            self.bind(b, value);
        }
    }
}

impl TirRefVisitor for AnchorScan<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } => self.bind(*local_index, value),
            TirStmtKind::LetDestructure { pattern, value, .. } => {
                self.bind_pattern(pattern, value);
            }
            _ => {}
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target, value } => {
                if let TirExprKind::Local { index, .. } = &target.kind {
                    self.bind(*index, value);
                }
            }
            TirExprKind::Match {
                expr: scrutinee,
                arms,
            } => {
                for arm in arms {
                    self.bind_pattern(&arm.pattern, scrutinee);
                }
            }
            _ => {}
        }
        self.walk_expr_in_frame(expr);
    }
}

/// Settle [`Anchors`] over one body's assignments. A local whose every
/// assignment resolves to a parameter is anchored at those positions; one with
/// an unnameable source, or one derived from a local that has one, is not.
fn anchors_of_body(param_of_local: &IndexMap<u32, u32>, body: BodyRef) -> Anchors {
    let mut scan = AnchorScan {
        param_of_local,
        writes: Vec::new(),
    };
    body.walk(&mut scan);

    let mut loose: IndexSet<u32> = IndexSet::default();
    for &(local, source) in &scan.writes {
        if matches!(source, Source::Unknown) {
            loose.insert(local);
        }
    }
    // A local derived from an unanchored one is unanchored too, and a local
    // nothing here assigns is a write this walk did not model. Both only
    // spread, so the loop settles.
    let assigned: IndexSet<u32> = scan.writes.iter().map(|&(bound, _)| bound).collect();
    loop {
        let mut grew = false;
        for &(local, source) in &scan.writes {
            let Source::Local(root) = source else {
                continue;
            };
            let unmodelled = !assigned.contains(&root);
            if (loose.contains(&root) || unmodelled) && loose.insert(local) {
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }

    let mut anchors = Anchors::default();
    loop {
        let mut grew = false;
        for &(local, source) in &scan.writes {
            if loose.contains(&local) {
                continue;
            }
            let positions = match source {
                Source::Param(position) => {
                    let mut one = IndexSet::default();
                    one.insert(position);
                    one
                }
                Source::Local(root) => anchors.at.get(&root).cloned().unwrap_or_default(),
                Source::Unknown => continue,
            };
            grew |= extend(anchors.at.entry(local).or_default(), &positions);
        }
        if !grew {
            break;
        }
    }
    anchors
}

/// Walk one body over `params`, given as `(local index, type)` so a closure's
/// own parameters are read the same way a function's are. `tail` is the
/// expression a body without a `return` yields, which a closure has and a
/// function does not. `owner` names the body, which is how a function value
/// reaching one of its parameters is addressed. Returns the body's own facts
/// and what it contributes to the whole-program tables.
fn facts_of_body(
    params: &[(u32, TypeId)],
    functor_params: &FunctorParams,
    tail: Option<&TirExpr>,
    oracle: &StoresOracle,
    type_table: &TypeTable,
    carrying: &RefCarrying,
    owner: Owner,
    body: BodyRef,
) -> (RetentionFacts, Contributions) {
    let mut carries: IndexMap<u32, Carried> = IndexMap::default();
    let mut param_of_local: IndexMap<u32, u32> = IndexMap::default();
    let mut reaching: IndexMap<u32, Callees> = IndexMap::default();
    for (i, (local_index, type_id)) in params.iter().enumerate() {
        let position = u32::try_from(i).unwrap();
        param_of_local.insert(*local_index, position);
        let entry = carries.entry(*local_index).or_default();
        // A reference parameter is only what it points at. What its referent's
        // elements hold is the caller's to account for, not this body's — see
        // `retain_elements_of_a_local_view.wado`.
        if type_table.is_spelled_reference(*type_id) {
            entry.is.insert(position);
        } else if carrying.holds(*type_id) {
            entry.holds.insert(position);
        }
    }
    for (&position, &at) in functor_params {
        if let Some((local_index, _)) = params.get(position as usize) {
            let callees = oracle.rows().at_site(owner.site(position), at);
            reaching.insert(*local_index, callees);
        }
    }
    let anchors = anchors_of_body(&param_of_local, body);
    let mut walker = StoresWalker {
        carries,
        param_of_local,
        anchors,
        oracle,
        type_table,
        carrying,
        owner,
        reaching,
        facts: RetentionFacts::default(),
        contributions: Contributions::default(),
        grew: false,
    };
    // One walk propagates a carrier only as far forward as it appears; a loop
    // carrying a reference backwards needs another. Repeat until nothing grows.
    loop {
        walker.grew = false;
        // Each pass reads more than the one before, so only the last one's
        // contributions are kept: the earlier ones are subsets of it.
        walker.contributions = Contributions::default();
        body.walk(&mut walker);
        if let Some(tail) = tail {
            let carried = walker.carried(tail).all();
            walker.reaches_result(&carried);
        }
        if !walker.grew {
            break;
        }
    }
    (walker.facts, walker.contributions)
}

struct StoresWalker<'a> {
    carries: IndexMap<u32, Carried>,
    /// Which parameter position each parameter's local holds, so a write
    /// through one is recorded as landing there rather than out of sight.
    param_of_local: IndexMap<u32, u32>,
    /// Where a write through a reference-typed local must land, for the locals
    /// that hold a reference to one of this body's own parameters and nothing
    /// else. See [`Anchors`].
    anchors: Anchors,
    oracle: &'a StoresOracle<'a>,
    type_table: &'a TypeTable,
    carrying: &'a RefCarrying<'a>,
    /// The body being walked, which names both the mints inside it and the
    /// positions its own parameters occupy.
    owner: Owner,
    /// Which function values each function-typed local may hold.
    reaching: IndexMap<u32, Callees>,
    facts: RetentionFacts,
    contributions: Contributions,
    grew: bool,
}

impl StoresWalker<'_> {
    /// What a call through `callee`, which may hold `callees`, keeps. One
    /// through a parameter closure lifting specialized runs that functor's
    /// `$call`, whichever values the walk resolved.
    fn indirect_facts(&self, callees: &Callees, callee: &TirExpr, arity: usize) -> RetentionFacts {
        if let Owner::Named(_) = self.owner
            && let TirExprKind::Local { index, .. } = &callee.kind
            && let Some(facts) = self.oracle.through_specialized(*index)
        {
            return facts;
        }
        self.oracle.indirect(callees, callee, arity)
    }

    /// What the value of `expr` hands on, and how: a reference derived from a
    /// parameter, a value holding one, or both. See [`Carried`].
    fn carried(&self, expr: &TirExpr) -> Carried {
        match &expr.kind {
            TirExprKind::Local { index, .. } => {
                self.carries.get(index).cloned().unwrap_or_default()
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: place,
            } if PlaceRef::of_place(place, self.type_table) == PlaceRef::NewCell => {
                Carried::held(self.carried(place).all())
            }
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: place,
            } => self.place_roots(place),
            // A projection reads out of a container, so what comes out is a
            // reference into the container where it is one, and holds what the
            // container holds where its own type can hold a reference.
            TirExprKind::Unary {
                op: TirUnaryOp::Deref,
                expr: inner,
            }
            | TirExprKind::FieldAccess { expr: inner, .. }
            | TirExprKind::VariantPayload { expr: inner, .. }
            | TirExprKind::Index { expr: inner, .. }
            | TirExprKind::Convert { expr: inner, .. }
            | TirExprKind::Reinterpret { expr: inner } => {
                self.placed(expr.type_id, self.carried(inner).all())
            }
            TirExprKind::StructLiteral { fields, .. } => Carried::held(
                fields
                    .iter()
                    .flat_map(|f| self.carried(&f.value).all())
                    .collect(),
            ),
            TirExprKind::TupleLiteral { elements } | TirExprKind::ArrayLiteral { elements } => {
                Carried::held(
                    elements
                        .iter()
                        .flat_map(|e| self.carried(e).all())
                        .collect(),
                )
            }
            TirExprKind::VariantConstruct {
                payload: Some(p), ..
            } => Carried::held(self.carried(p).all()),
            TirExprKind::Closure { captures, .. } => Carried::held(
                capture_source_locals(captures)
                    .flat_map(|index| {
                        self.carries
                            .get(&index)
                            .map(Carried::all)
                            .unwrap_or_default()
                    })
                    .collect(),
            ),
            TirExprKind::Call { func, args, .. } => {
                let facts = self.oracle.calls.facts(func, args.len());
                let routed =
                    self.carried_args(args.iter().map(|a| &a.expr), &facts.into_result, &facts);
                self.placed(expr.type_id, routed)
            }
            TirExprKind::IndirectCall { callee, args } => {
                let facts = self.indirect_facts(&self.reaching_of(callee), callee, args.len());
                let mut routed = self.carried_args(args.iter(), &facts.into_result, &facts);
                // A closure called hands back what it captured.
                extend(&mut routed, &self.carried(callee).all());
                self.placed(expr.type_id, routed)
            }
            // A control form's value is the tail of whichever arm runs, plus
            // whatever a `break` hands out of a labeled block.
            TirExprKind::Block(block) => self.block_carries(block),
            TirExprKind::LabeledBlock { block, .. } => {
                let mut out = self.block_carries(block);
                let mut breaks = BreakScan {
                    walker: self,
                    found: Carried::default(),
                };
                breaks.walk_block(block);
                out.absorb(&breaks.found);
                out
            }
            TirExprKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                let mut out = self.block_carries(then_branch);
                if let Some(eb) = else_branch {
                    let e = self.block_carries(eb);
                    out.absorb(&e);
                }
                out
            }
            TirExprKind::Match { arms, .. } => {
                let mut out = Carried::default();
                for arm in arms {
                    let c = self.carried(&arm.body);
                    out.absorb(&c);
                }
                out
            }
            _ => Carried::default(),
        }
    }

    /// Where `positions`, reached through a value of `type_id`, belong. A
    /// reference is *into* them and holds nothing of its own until something is
    /// put there; any other value that can keep a reference holds them. A type
    /// that is neither hands on nothing, which is how reading plain data out of
    /// a reference stops the walk.
    fn placed(&self, type_id: TypeId, positions: IndexSet<u32>) -> Carried {
        let mut out = Carried::default();
        if positions.is_empty() {
            return out;
        }
        if self.type_table.is_spelled_reference(type_id) {
            out.is = positions;
        } else if self.carrying.holds(type_id) {
            out.holds = positions;
        }
        out
    }

    /// A block's value is its final statement's expression.
    fn block_carries(&self, block: &TirBlock) -> Carried {
        block
            .tail_expr()
            .map_or_else(Carried::default, |e| self.carried(e))
    }

    fn carried_args<'e>(
        &self,
        args: impl Iterator<Item = &'e TirExpr>,
        positions: &IndexSet<u32>,
        facts: &RetentionFacts,
    ) -> IndexSet<u32> {
        args.enumerate()
            .filter(|(i, _)| positions.contains(&u32::try_from(*i).unwrap()))
            .flat_map(|(i, a)| self.claimed(u32::try_from(i).unwrap(), a, facts))
            .collect()
    }

    /// What the argument at `position` hands the callee. A position claimed
    /// through a reference asks after the referent's elements, so it reads what
    /// the argument holds and never what it is: a reference to a container is
    /// a carrier by pointing at the container, not by anything the container
    /// keeps.
    fn claimed(&self, position: u32, arg: &TirExpr, facts: &RetentionFacts) -> IndexSet<u32> {
        let carried = self.carried(arg);
        if facts.elements.contains(&position) {
            return carried.holds;
        }
        carried.all()
    }

    /// What a *place* (the operand of `&`) carries, read off its root —
    /// `&p.field` roots at `p`, whatever the field's own type. A reference to a
    /// temporary (`&self.as_slice()`) reaches whatever the temporary holds.
    fn place_roots(&self, place: &TirExpr) -> Carried {
        match Self::place_root(place) {
            Some((local, _)) => self.carries.get(&local).cloned().unwrap_or_default(),
            None => Carried::held(self.carried(place).all()),
        }
    }

    /// The local a place is rooted at, with its type, or `None` for a place
    /// this analysis cannot root (a call result, an rvalue).
    fn place_root(place: &TirExpr) -> Option<(u32, TypeId)> {
        let root = root(place);
        local_index(root).map(|index| (index, root.type_id))
    }

    /// `positions` leave for good, as values of `types` (`None`: as whatever
    /// carried them).
    fn escape(&mut self, positions: &IndexSet<u32>, types: Option<&IndexSet<TypeId>>) {
        for &position in positions {
            self.grew |= self.facts.escape_as(position, types);
        }
    }

    /// Which function values `expr` may evaluate to. A mint is itself, a local
    /// is what reached it, and anything else — a field, a capture, a call
    /// result — is every value of the type.
    fn reaching_of(&self, expr: &TirExpr) -> Callees {
        if !is_function_type(expr.type_id, self.type_table) {
            return Callees::default();
        }
        match &expr.kind {
            TirExprKind::Closure { .. } | TirExprKind::FuncRef { .. } => {
                Callees::one(self.mint_id(expr.span))
            }
            TirExprKind::Local { index, .. } => {
                self.reaching.get(index).cloned().unwrap_or(Callees::Any)
            }
            _ => Callees::Any,
        }
    }

    fn mint_id(&self, span: Span) -> MintId {
        MintId {
            owner: self.owner.function(),
            span,
        }
    }

    /// Give up on naming what a local holds.
    fn reaches_any(&mut self, local: u32) {
        self.grew |= self
            .reaching
            .entry(local)
            .or_default()
            .absorb(&Callees::Any);
    }

    /// A function value settling in a local: the local may be any of the values
    /// that reached it.
    fn reaches_local(&mut self, local: u32, value: &TirExpr) {
        if !is_function_type(value.type_id, self.type_table) {
            return;
        }
        let callees = self.reaching_of(value);
        self.grew |= self.reaching.entry(local).or_default().absorb(&callees);
    }

    /// Record what a function value minted here contributes to its row.
    fn mint(&mut self, span: Span, callee_type: TypeId, row: MintRow) {
        if is_function_type(callee_type, self.type_table) {
            self.contributions
                .mints
                .push((self.mint_id(span), callee_type, row));
        }
    }

    /// A closure literal: analyse its body over its own parameters, which
    /// occupy local indices `0..params.len()` in the closure's namespace, and a
    /// `Capture` reaches none of them. A body with no `return` yields its tail,
    /// so that is what reaches the result.
    fn mint_closure(
        &mut self,
        span: Span,
        callee_type: TypeId,
        params: &[TirLocal],
        body: &TirExpr,
    ) {
        let positions: Vec<(u32, TypeId)> = params
            .iter()
            .enumerate()
            .map(|(i, param)| (u32::try_from(i).unwrap(), param.type_id))
            .collect();
        let functor_params: FunctorParams = positions
            .iter()
            .filter(|(_, type_id)| is_function_type(*type_id, self.type_table))
            .map(|(position, type_id)| (*position, *type_id))
            .collect();
        let (facts, nested) = facts_of_body(
            &positions,
            &functor_params,
            Some(body),
            self.oracle,
            self.type_table,
            self.carrying,
            Owner::Mint(self.mint_id(span)),
            BodyRef::Expr(body),
        );
        self.contributions.extend(nested);
        self.mint(
            span,
            callee_type,
            MintRow {
                target: MintTarget::Closure,
                functor_params: functor_params.keys().copied().collect(),
                facts,
            },
        );
    }

    /// Follow every function value this call hands over into the parameter it
    /// lands at. A callee this walk could not name leaves the argument's type
    /// unfollowed, so a parameter of that type is read as holding any value.
    fn functor_args_reach(&mut self, landings: Option<&[Landing]>, args: &[&TirExpr]) {
        let Some(landings) = landings else {
            for arg in args {
                if is_function_type(arg.type_id, self.type_table) {
                    self.contributions.escaping.insert(arg.type_id);
                }
            }
            return;
        };
        // Which positions carry a function value is the callee's to say, not the
        // argument's: a phase that rewrites a call can leave an argument spelled
        // at a type its parameter is not, and reading the parameter is what keeps
        // such a position from looking like one nothing reaches.
        let oracle = self.oracle;
        for landing in landings {
            let sites: Vec<Site> = match landing {
                Landing::Named(function) => oracle
                    .functor_params(*function)
                    .keys()
                    .map(|&position| Site::Named(*function, position))
                    .collect(),
                Landing::Closure(id) => oracle
                    .rows()
                    .mint_functor_params(*id)
                    .into_iter()
                    .flatten()
                    .map(|&position| Site::Mint(*id, position))
                    .collect(),
                Landing::Unfollowed => {
                    for arg in args {
                        if is_function_type(arg.type_id, self.type_table) {
                            self.contributions.escaping.insert(arg.type_id);
                        }
                    }
                    continue;
                }
            };
            for site in sites {
                let position = match site {
                    Site::Named(_, position) | Site::Mint(_, position) => position,
                };
                let callees = match args.get(position as usize) {
                    Some(arg) => self.arg_callees(arg),
                    None => Callees::Any,
                };
                self.contributions.flowed.push((site, callees));
            }
        }
    }

    /// What an argument hands the parameter it lands at. Anything but a function
    /// value this walk can name is every value of the parameter's type.
    fn arg_callees(&self, arg: &TirExpr) -> Callees {
        if !is_function_type(arg.type_id, self.type_table) {
            return Callees::Any;
        }
        self.reaching_of(arg)
    }

    /// The parameter namespaces an indirect call's arguments may land in, or
    /// `None` where the callee is unresolved. A mint the rows do not carry yet
    /// is left out: the round that records it runs the whole walk again.
    fn landings(&self, callees: &Callees) -> Option<Vec<Landing>> {
        let Callees::Mints(ids) = callees else {
            return None;
        };
        Some(
            ids.iter()
                .filter_map(|&id| match self.oracle.rows().target(id) {
                    Some(MintTarget::Named(function)) => Some(Landing::Named(function)),
                    Some(MintTarget::Closure) => Some(Landing::Closure(id)),
                    Some(MintTarget::Opaque) => Some(Landing::Unfollowed),
                    None => None,
                })
                .collect(),
        )
    }

    fn reaches_result(&mut self, positions: &IndexSet<u32>) {
        self.grew |= extend(&mut self.facts.into_result, positions);
    }

    /// A local takes on a value: it carries what that value carries, the way
    /// the value carried it.
    fn rebind(&mut self, local: u32, carried: &Carried) {
        if carried.is_empty() {
            return;
        }
        self.grew |= self.carries.entry(local).or_default().absorb(carried);
    }

    /// A write into a local's own aggregate: whatever went in is held by the
    /// local rather than named by it.
    fn hold_into(&mut self, local: u32, positions: &IndexSet<u32>) {
        if positions.is_empty() {
            return;
        }
        self.grew |= extend(&mut self.carries.entry(local).or_default().holds, positions);
    }

    /// A write of `value` into `target`: through a reference the caller owns it
    /// is an escape; into a local's own storage it makes that local a carrier.
    fn write(&mut self, target: &TirExpr, value: &TirExpr) {
        let carried = self.carried(value);
        if carried.is_empty() {
            return;
        }
        // A bare local target rebinds the local — `cur = cur.next` retargets the
        // walker, it does not write through it — so even a reference-typed one
        // only becomes a carrier. Only a projection reaches a referent.
        if let TirExprKind::Local { index, .. } = &target.kind {
            self.rebind(*index, &carried);
            return;
        }
        self.lands_in_place(target, &carried.all(), value.type_id);
    }

    /// Where a reference written into `place` ends up, carried by a value of
    /// `value_type`. Into a local's own aggregate it makes that local a
    /// carrier; through one of this body's own reference parameters, or a
    /// local anchored at some of them, it is a bounded retention the caller
    /// resolves; anywhere else the caller cannot see it.
    fn lands_in_place(&mut self, place: &TirExpr, carried: &IndexSet<u32>, value_type: TypeId) {
        let escaping = IndexSet::from_iter([value_type]);
        match Self::place_root(place) {
            Some((root, ty)) if !self.type_table.is_spelled_reference(ty) => {
                self.hold_into(root, carried);
            }
            Some((root, _)) => {
                if let Some(&destination) = self.param_of_local.get(&root) {
                    self.retained_into(destination, carried);
                } else if let Some(destinations) = self.anchors.of(root).cloned() {
                    for destination in destinations {
                        self.retained_into(destination, carried);
                    }
                } else {
                    self.escape(carried, Some(&escaping));
                }
            }
            None => self.escape(carried, Some(&escaping)),
        }
    }

    /// The storage the argument at a callee's destination position names, read
    /// through the `&`/`&mut` the argument wraps it in.
    fn lands_in_argument(
        &mut self,
        argument: &TirExpr,
        carried: &IndexSet<u32>,
        value_type: TypeId,
    ) {
        self.lands_in_place(unwrap_ref(argument), carried, value_type);
    }

    fn retained_into(&mut self, destination: u32, carried: &IndexSet<u32>) {
        for &source in carried {
            self.grew |= self
                .facts
                .into_param
                .entry(source)
                .or_default()
                .insert(destination);
        }
    }

    /// What a call hands on. An argument at an escaping position leaves for
    /// good; one the callee puts into another of its own parameters lands in
    /// whatever this body passed there, so it is resolved against that argument
    /// rather than assumed unseen. A result-bound one reaches the caller
    /// through the call's value instead (see [`StoresWalker::carries`]).
    fn call_hands_on(&mut self, args: &[&TirExpr], facts: &RetentionFacts) {
        // What escapes from a position is what the callee says it hands out, or
        // the argument itself where it says nothing.
        for &source in &facts.escapes {
            let Some(argument) = args.get(source as usize) else {
                continue;
            };
            let carried = self.claimed(source, argument, facts);
            let whole = IndexSet::from_iter([argument.type_id]);
            let types = facts.escape_types.get(&source).unwrap_or(&whole);
            self.escape(&carried, Some(types));
        }
        for (&source, destinations) in &facts.into_param {
            let Some(argument) = args.get(source as usize) else {
                continue;
            };
            let carried = self.claimed(source, argument, facts);
            if carried.is_empty() {
                continue;
            }
            for &destination in destinations {
                match args.get(destination as usize) {
                    Some(place) => self.lands_in_argument(place, &carried, argument.type_id),
                    // A destination no argument fills is one this call cannot
                    // resolve, and what it holds is out of sight.
                    None => self.escape(&carried, Some(&IndexSet::from_iter([argument.type_id]))),
                }
            }
        }
    }

    /// Each binding names a part of `source`, so it carries what that part
    /// can at its own type, as a projection does.
    fn bind_pattern(&mut self, pattern: &TirPattern, source: &TirExpr) {
        let carried = self.carried(source).all();
        if carried.is_empty() {
            return;
        }
        for (local_index, type_id) in self.carrying.binding_types(pattern, source.type_id) {
            let placed = self.placed(type_id, carried.clone());
            self.rebind(local_index, &placed);
        }
    }

    /// A pattern names a part of its scrutinee, which this walk does not follow
    /// for function values, so every local it binds may hold any of them.
    fn pattern_reaches_any(&mut self, pattern: &TirPattern) {
        let mut binds: IndexSet<u32> = IndexSet::default();
        analyze::collect_pattern_bindings(pattern, &mut binds);
        for b in binds {
            self.reaches_any(b);
        }
    }
}

/// Unions what every `break` inside a labeled block hands out of it. Which
/// label a break targets is not distinguished — an outer one only over-counts.
struct BreakScan<'a, 'w> {
    walker: &'a StoresWalker<'w>,
    found: Carried,
}

impl TirRefVisitor for BreakScan<'_, '_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        if let TirStmtKind::Break { value: Some(v), .. } = &stmt.kind {
            let c = self.walker.carried(v);
            self.found.absorb(&c);
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        self.walk_expr_in_frame(expr);
    }
}

impl TirRefVisitor for StoresWalker<'_> {
    fn visit_stmt(&mut self, stmt: &TirStmt) {
        match &stmt.kind {
            TirStmtKind::Let {
                local_index,
                value: Some(value),
                ..
            } => {
                let c = self.carried(value);
                self.rebind(*local_index, &c);
                self.reaches_local(*local_index, value);
            }
            TirStmtKind::LetDestructure { pattern, value, .. } => {
                self.bind_pattern(pattern, value);
                self.pattern_reaches_any(pattern);
            }
            TirStmtKind::Return { value: Some(v) } => {
                let c = self.carried(v).all();
                self.reaches_result(&c);
            }
            _ => {}
        }
        self.walk_stmt(stmt);
    }

    fn visit_expr(&mut self, expr: &TirExpr) {
        match &expr.kind {
            TirExprKind::Assign { target, value } => {
                self.write(target, value);
                match &target.kind {
                    TirExprKind::Local { index, .. } => self.reaches_local(*index, value),
                    // A function value written anywhere else is read back out of
                    // a place this walk does not follow, which answers `Any`.
                    _ => {
                        if is_function_type(value.type_id, self.type_table) {
                            self.contributions.escaping.insert(value.type_id);
                        }
                    }
                }
            }
            TirExprKind::GlobalVarSet { value, .. } => {
                let c = self.carried(value).all();
                self.escape(&c, Some(&IndexSet::from_iter([value.type_id])));
            }
            TirExprKind::Match { expr: scrut, arms } => {
                for arm in arms {
                    self.bind_pattern(&arm.pattern, scrut);
                    self.pattern_reaches_any(&arm.pattern);
                }
            }
            TirExprKind::Call { func, args, .. } => {
                let facts = self.oracle.calls.facts(func, args.len());
                let exprs: Vec<&TirExpr> = args.iter().map(|a| &a.expr).collect();
                self.call_hands_on(&exprs, &facts);
                let landing = match self.oracle.call_graph.id_of(func) {
                    Some(id) => Landing::Named(id),
                    None => Landing::Unfollowed,
                };
                self.functor_args_reach(Some(&[landing]), &exprs);
            }
            TirExprKind::IndirectCall { callee, args } => {
                let callees = self.reaching_of(callee);
                let facts = self.indirect_facts(&callees, callee, args.len());
                let exprs: Vec<&TirExpr> = args.iter().collect();
                self.call_hands_on(&exprs, &facts);
                let landings = self.landings(&callees);
                self.functor_args_reach(landings.as_deref(), &exprs);
                self.contributions
                    .at_call
                    .push(((callee.type_id, callee.span), Retained::of(&facts)));
            }
            // A reference to a function-typed local is a way to replace what it
            // holds that this walk does not read, so the local may hold any
            // function value from here on.
            TirExprKind::Unary {
                op: TirUnaryOp::Ref | TirUnaryOp::MutRef,
                expr: place,
            } => {
                if is_function_type(place.type_id, self.type_table)
                    && let TirExprKind::Local { index, .. } = &place.kind
                {
                    self.reaches_any(*index);
                }
            }
            TirExprKind::CmRawCall { args, .. } => {
                let exprs: Vec<&TirExpr> = args.iter().collect();
                self.functor_args_reach(None, &exprs);
            }
            // A function value's own facts belong to its functor type, not to
            // the body that mints it. A capture the closure may replace is the
            // same hole a reference is, so the outer local widens too.
            TirExprKind::Closure {
                params,
                body,
                captures,
                ..
            } => {
                for index in capture_source_locals(captures) {
                    self.reaches_any(index);
                }
                self.mint_closure(expr.span, expr.type_id, params, body);
                return;
            }
            TirExprKind::FuncRef {
                module_source,
                name,
                ..
            } => {
                let referenced = FunctionRef {
                    module_source: ModuleSource::clone(module_source),
                    name: name.clone(),
                    template: None,
                    monomorph_info: None,
                    method_info: None,
                };
                let ResolvedType::Function { params, .. } = self.type_table.get(expr.type_id)
                else {
                    panic!("a function reference `{name}` is not of a function type");
                };
                let facts = self.oracle.calls.facts(&referenced, params.len());
                let (target, functor_params) = match self.oracle.call_graph.id_of(&referenced) {
                    Some(id) => (
                        MintTarget::Named(id),
                        self.oracle.functor_params(id).keys().copied().collect(),
                    ),
                    None => (MintTarget::Opaque, IndexSet::default()),
                };
                self.mint(
                    expr.span,
                    expr.type_id,
                    MintRow {
                        target,
                        functor_params,
                        facts,
                    },
                );
            }
            _ => {}
        }
        self.walk_expr(expr);
    }
}
