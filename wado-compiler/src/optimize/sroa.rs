//! Scalar Replacement of Aggregates: a struct, tuple or array used only for
//! element access — `let s = S { x: e1, y: e2 }; let a = s.x;` — is decomposed
//! into per-element `$sroa_s_x_N` locals, and copy propagation then removes the
//! trivial copies. A local bound to `&S { … }` or `&mut S { … }` splits the
//! same way: the literal is a place only that local reaches.
//!
//! A candidate handed whole to a parameter that takes the multi-value ABI
//! splits too, `&`-bound or not: the call is handed a literal rebuilt from the
//! slots, which the ABI passes field by field without building it. That ABI is
//! settled after the optimization loop, so only the run that follows it finds
//! such a parameter.

use std::borrow::Cow;
use std::cell::Cell;

use cranelift_entity::EntityRef;

use super::arena_query::{
    MarkerBuiltins, RareRuns, operand_read_locals, promoted_local_reads, rebound_locals,
    strip_one_value_copy,
};
use super::gate::{FunctionGate, GatedPass};
use super::heap_effect::{HeapEffects, HeapEffectsCache};
use super::multi_value_param::multi_value_params;
use super::until_quiet;
use crate::compiler_trace;
use crate::hashmap::{IndexMap, IndexSet};
use crate::name::minted_what;
use crate::nir::{FuncId, FuncParts, NirUnaryOp, StructDecls};
use crate::nir_arena::{
    ArenaStructField, BlockId, Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind,
};
use crate::nir_engine::{Engine, Rule};
use crate::nir_package::NirPackage;
use crate::nir_value_graph::ValueKind;
use crate::niri::{CtfeBuiltin, CtfeBuiltinMap, build_ctfe_builtin_map};
use crate::rarity::Rarity;
use crate::tir::TypeId;
use crate::token::Span;
use crate::type_table::TypeTable;

/// What an element local is minted under, narrowed by its aggregate's name and
/// then the element's.
const SROA: &str = "sroa";

/// Maps a callee → the set of its parameter indices it retains.
type StoresLookup = IndexMap<FuncId, IndexSet<usize>>;

/// The literal a candidate binds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AggKind {
    Struct,
    Tuple,
    Array,
}

impl AggKind {
    /// Whether the elements are read back with a field access, as a struct's
    /// and a tuple's are. An array asks a sequence builtin for one.
    fn is_projected(self) -> bool {
        match self {
            Self::Struct | Self::Tuple => true,
            Self::Array => false,
        }
    }
}

/// Information about a struct/tuple/array local that may be decomposable.
struct SroaCandidate {
    local_index: u32,
    local_name: String,
    /// The `StructLiteral` / `TupleLiteral` / `ArrayLiteral` the `Let` binds.
    literal: ExprId,
    /// The `Let` binds a reference to the literal, `&Lit` or `&mut Lit`: a fresh
    /// place only this local reaches. A use the slots cannot answer needs the
    /// reference, which no reconstructed literal is.
    referenced: bool,
    /// Each field's type, in field order.
    fields: Vec<TypeId>,
    is_mut: bool,
    aggregate_type_id: TypeId,
    kind: AggKind,
    /// The `Let` binds another candidate whole rather than a literal: `literal`
    /// is that read, and each field is the source's.
    copy_of: Option<u32>,
}

impl SroaCandidate {
    /// What names the local field `index` becomes.
    fn slot_what(&self, index: u32, structs: &StructDecls, type_table: &TypeTable) -> String {
        let field = match self.kind {
            AggKind::Array => Cow::Owned(index.to_string()),
            AggKind::Struct | AggKind::Tuple => {
                structs.field_name(self.aggregate_type_id, index, type_table)
            }
        };
        minted_what(&minted_what(SROA, &self.local_name), &field)
    }
}

/// A read of a decomposed array: its length, or one element at a constant index.
#[derive(Clone, Copy)]
enum ArrayRead {
    Len,
    Index(u32),
}

fn build_stores_lookup(project: &NirPackage) -> StoresLookup {
    let mut lookup = StoresLookup::default();
    for func_rc in &project.functions {
        let func = func_rc.borrow();
        // A declaration keeping what a reference's elements hold keeps nothing
        // a rebuilt literal lacks; one keeping the reference itself does.
        let declared = project
            .builtin_declarations
            .retain_specs(&*func)
            .filter(|retain| !retain.elements)
            .map(|retain| retain.source);
        let stored_indices: IndexSet<usize> = func
            .signature
            .iter()
            .flat_map(|s| &s.params)
            .enumerate()
            .filter(|(_, param)| func.retains.iter().any(|s| s == &param.name))
            .map(|(i, _)| i)
            .chain(declared)
            .collect();
        if !stored_indices.is_empty()
            && let Some(id) = func.id
        {
            lookup.insert(id, stored_indices);
        }
    }
    lookup
}

pub fn scalar_replace_aggregates(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    heap: &mut HeapEffectsCache,
) -> bool {
    let stores_lookup = build_stores_lookup(project);
    let value_copy_ids = project.value_copy_func_ids();
    let builtins = build_ctfe_builtin_map(project);
    let markers = MarkerBuiltins::of(project);
    let multi_value_args = multi_value_params(project);
    let type_table = project.type_table.borrow();
    let effects = heap.effects(project, &type_table, gate.exec());
    let type_table = &*type_table;
    let structs = StructDecls::new(&project.structs);
    let functions = &project.functions;
    gate.run_gated_par(GatedPass::Sroa, functions.len(), |buffers, fid| {
        let mut func = functions[fid.index()].borrow_mut();
        if func.body.is_none() {
            return false;
        }
        let rule = SroaRule {
            structs: &structs,
            stores_lookup: &stores_lookup,
            value_copy_ids: &value_copy_ids,
            builtins: &builtins,
            markers,
            effects: &effects,
            multi_value_args: &multi_value_args,
            applied: Cell::new(false),
        };
        let FuncParts {
            body,
            locals,
            params,
            ..
        } = func.parts().expect("checked above");
        let mut engine = Engine::new(body, buffers, locals, params, type_table);
        engine.run(&[&rule])
    })
}

// -----------------------------------------------------------------------
// Rule
// -----------------------------------------------------------------------

/// Standalone-session rule whose single `apply_block` performs the whole-
/// function SROA at the body root.
pub(super) struct SroaRule<'a> {
    /// The structs that name the locals a candidate's fields become.
    structs: &'a StructDecls<'a>,
    stores_lookup: &'a StoresLookup,
    /// The `$value_copy$T` helper ids. A candidate consumed inside a value copy
    /// (`g($value_copy$S(s))`, `return $value_copy$S(s)`) is reconstructible: the
    /// soft-escape walk peels the wrapper and treats the inner bare local as a
    /// soft position.
    value_copy_ids: &'a IndexSet<FuncId>,
    /// Which sequence builtin each callee is, for an array candidate's reads.
    builtins: &'a CtfeBuiltinMap,
    /// What marks a call cold, where a [`WriteBack`] may rebuild a candidate.
    markers: MarkerBuiltins,
    /// Which fields a [`WriteBack`]'s call may write, the only ones read back.
    effects: &'a HeapEffects<'a>,
    /// The parameters taking the multi-value ABI, by callee and position.
    multi_value_args: &'a IndexSet<(FuncId, usize)>,
    /// Whole-function rewrite: only run once per session. The engine's
    /// re-try-after-success loop and any block re-enqueue triggered by edits
    /// could otherwise call `apply_block` at the root again.
    applied: Cell<bool>,
}

impl Rule for SroaRule<'_> {
    fn apply_block(&self, engine: &mut Engine, block: BlockId) -> bool {
        if engine.parent_of(NodeRef::Block(block)).is_some() {
            return false;
        }
        if self.applied.replace(true) {
            return false;
        }
        // An element bound to a nested literal is a candidate of its own, one
        // level down. Splitting it now rather than next round keeps a nesting
        // deeper than the round cap from holding the fixpoint open.
        until_quiet(|| sroa_at_root(engine, self))
    }
}

fn sroa_at_root(engine: &mut Engine, rule: &SroaRule) -> bool {
    // Step 1: identify candidate Let bindings (struct/tuple literals). A read
    // through a promoted value has no expression to point at a slot.
    let mut candidates = collect_candidates(engine.body);
    let mut promoted = IndexSet::default();
    promoted_local_reads(engine.body, &mut promoted);
    candidates.retain(|c| !promoted.contains(&c.local_index));
    if candidates.is_empty() {
        return false;
    }

    // Step 2: escape analysis.
    let arrays: IndexSet<u32> = candidates
        .iter()
        .filter(|c| c.kind == AggKind::Array)
        .map(|c| c.local_index)
        .collect();
    let aliases = collect_array_aliases(engine.body, &arrays);
    let whole = WholeReads::new(engine.body, &candidates);
    let write_backs = write_back_sites(
        engine.body,
        &candidates,
        &RareRuns::of(engine.body, rule.markers, Rarity::Cold).exprs(engine.body),
        rule.stores_lookup,
        rule.effects,
        engine.type_table(),
    );
    let write_back_args: IndexSet<ExprId> = write_backs.values().flatten().map(|w| w.arg).collect();
    let uses = scan_candidate_uses(
        engine.body,
        &candidates,
        &whole,
        &arrays,
        &aliases,
        rule.builtins,
    );
    let soft_escaped = find_soft_escaped_locals(
        engine.body,
        &candidates,
        &whole,
        &uses,
        rule,
        &write_back_args,
        engine.type_table(),
    );

    let mut decomposed: IndexSet<u32> = IndexSet::default();
    let mut reconstruct_set: IndexSet<u32> = IndexSet::default();
    for c in &candidates {
        if uses.out_of_range.contains(&c.local_index) {
            compiler_trace!("sroa", "{}: read past its length", c.local_name);
            continue;
        }
        if !uses.escaped.contains(&c.local_index) {
            decomposed.insert(c.local_index);
        } else if soft_escaped.contains(&c.local_index) && c.kind.is_projected() {
            // An array's reads are not the shape `reconstruct_aggregate` rebuilds.
            // A reference-bound literal escapes softly only to a multi-value
            // parameter, which takes its fields rather than the reference.
            decomposed.insert(c.local_index);
            reconstruct_set.insert(c.local_index);
        } else {
            compiler_trace!("sroa", "{}: escaped, not soft", c.local_name);
        }
    }
    let pairs: Vec<(u32, u32)> = candidates
        .iter()
        .filter_map(|c| Some((c.local_index, c.copy_of?)))
        .chain(whole.moves.values().copied())
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &(a, b) in &pairs {
            if decomposed.contains(&a) != decomposed.contains(&b) {
                decomposed.swap_remove(&a);
                decomposed.swap_remove(&b);
                changed = true;
            }
        }
    }
    reconstruct_set.retain(|l| decomposed.contains(l));
    let write_backs: IndexMap<StmtId, Vec<WriteBack>> = write_backs
        .into_iter()
        .filter_map(|(stmt, sites)| {
            let sites: Vec<WriteBack> = sites
                .into_iter()
                .filter(|w| reconstruct_set.contains(&w.candidate))
                .collect();
            (!sites.is_empty()).then_some((stmt, sites))
        })
        .collect();
    if decomposed.is_empty() {
        return false;
    }

    // Step 3: allocate scalar locals for each field of each SROA'd candidate,
    // through the engine so the locals list grows coherently.
    let mut field_map: IndexMap<(u32, u32), FieldSlot> = IndexMap::default();
    let mut len_map: IndexMap<u32, FieldSlot> = IndexMap::default();
    let written_through_copy: IndexSet<u32> = candidates
        .iter()
        .filter(|c| c.is_mut && decomposed.contains(&c.local_index))
        .filter_map(|c| c.copy_of)
        .collect();
    for candidate in &candidates {
        if !decomposed.contains(&candidate.local_index) || candidate.copy_of.is_some() {
            continue;
        }
        let is_mut = candidate.is_mut || written_through_copy.contains(&candidate.local_index);
        // An `array_len` read becomes a local bound to the literal's element
        // count: a `let` always stands where the literal did, while folding the
        // read into a constant operand in place needs a parent slot to hold one.
        if uses.len_read.contains(&candidate.local_index) {
            let what = minted_what(&minted_what(SROA, &candidate.local_name), "len");
            let local_index = engine.alloc_minted_local(&what, TypeTable::I32, false);
            let name = engine.local_name(local_index);
            len_map.insert(
                candidate.local_index,
                FieldSlot {
                    local_index,
                    name,
                    type_id: TypeTable::I32,
                },
            );
        }
        // `candidate.fields` is field-index-ordered (0..N, asserted at
        // collection), so the positional index `i` *is* the `field_index` every
        // lookup keys by.
        for (i, field_type) in (0..).zip(&candidate.fields) {
            let what = candidate.slot_what(i, rule.structs, engine.type_table());
            let local_index = engine.alloc_minted_local(&what, *field_type, is_mut);
            let name = engine.local_name(local_index);
            field_map.insert(
                (candidate.local_index, i),
                FieldSlot {
                    local_index,
                    name,
                    type_id: *field_type,
                },
            );
        }
    }
    for candidate in &candidates {
        if let Some(src) = candidate.copy_of
            && decomposed.contains(&candidate.local_index)
        {
            for i in 0..candidate.fields.len() as u32 {
                let slot = field_map[&(src, i)].clone();
                field_map.insert((candidate.local_index, i), slot);
            }
        }
    }

    let mut decomposed_lets: IndexMap<u32, DecomposedLet> = IndexMap::default();
    let mut reconstruct_info: IndexMap<u32, ReconstructInfo> = IndexMap::default();
    for candidate in &candidates {
        if !decomposed.contains(&candidate.local_index) {
            continue;
        }
        decomposed_lets.insert(
            candidate.local_index,
            DecomposedLet {
                literal: candidate.literal,
                copy: candidate.copy_of.is_some(),
            },
        );
        if reconstruct_set.contains(&candidate.local_index) {
            reconstruct_info.insert(
                candidate.local_index,
                ReconstructInfo {
                    kind: candidate.kind,
                    aggregate_type_id: candidate.aggregate_type_id,
                    fields: candidate.fields.clone(),
                    referenced: candidate.referenced,
                    is_mut: candidate.is_mut,
                },
            );
        }
    }

    // Step 4: rewrite — expand candidate Lets and replace field accesses.
    let ctx = Rewrite {
        decomposed: &decomposed,
        field_map: &field_map,
        decomposed_lets: &decomposed_lets,
        reconstruct_info: &reconstruct_info,
        whole: &whole,
        arrays: &arrays,
        aliases: &aliases,
        len_map: &len_map,
        builtins: rule.builtins,
        write_backs: &write_backs,
    };
    let root = engine.body.root();
    rewrite_block(engine, root, &ctx);

    true
}

/// The scalar local one decomposed field became.
#[derive(Clone)]
struct FieldSlot {
    local_index: u32,
    name: String,
    type_id: TypeId,
}

struct ReconstructInfo {
    kind: AggKind,
    aggregate_type_id: TypeId,
    fields: Vec<TypeId>,
    /// The candidate's `Let` bound `&Lit` or `&mut Lit`, so a use rebuilds
    /// the same reference.
    referenced: bool,
    is_mut: bool,
}

// -----------------------------------------------------------------------
// Candidate collection
// -----------------------------------------------------------------------

/// The locals no other `Let` binds that are bound to a literal, or to a whole
/// struct or tuple candidate of that kind. The rewrite expands every `Let` of a
/// candidate, and one binding anything else cannot be expanded.
fn collect_candidates(body: &Body) -> Vec<SroaCandidate> {
    let mut candidates = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node {
            candidate_from_stmt(body, s, &mut candidates);
        }
    });
    let sources: IndexMap<u32, usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| c.kind.is_projected() && !c.referenced)
        .map(|(i, c)| (c.local_index, i))
        .collect();
    let mut bindings: Vec<(StmtId, u32, u32)> = Vec::new();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let {
                local_index, value, ..
            } = &body.stmts[s].kind
            && let Some(read) = value.and_then(Operand::as_expr)
            && let Some(src) = bare_local(body, read)
        {
            bindings.push((s, *local_index, src));
        }
    });
    // A copy of a copy names the same object, so it takes the source's slots
    // too. LICM leaves such a chain where it hoists a read out of two loops,
    // and splitting it now rather than after `copy_prop` folds each link keeps
    // a nesting deeper than the round cap from holding the fixpoint open.
    let mut root_of: IndexMap<u32, u32> = sources.keys().map(|&s| (s, s)).collect();
    let mut via: IndexMap<u32, u32> = IndexMap::default();
    let mut copies = Vec::new();
    loop {
        let before = copies.len();
        for &(s, local_index, src) in &bindings {
            let Some(&root) = root_of.get(&src) else {
                continue;
            };
            if root_of.contains_key(&local_index) {
                continue;
            }
            let StmtKind::Let {
                name,
                is_mut,
                value: Some(Operand::Expr(read)),
                ..
            } = &body.stmts[s].kind
            else {
                unreachable!("`bindings` holds a `let` of a read");
            };
            let source = &candidates[sources[&root]];
            copies.push(SroaCandidate {
                local_index,
                local_name: name.clone(),
                literal: *read,
                referenced: false,
                fields: source.fields.clone(),
                is_mut: *is_mut,
                aggregate_type_id: source.aggregate_type_id,
                kind: source.kind,
                copy_of: Some(root),
            });
            root_of.insert(local_index, root);
            via.insert(local_index, src);
        }
        if copies.len() == before {
            break;
        }
    }
    candidates.extend(copies);
    let rebound = rebound_locals(body);
    // A copy names its source's object and shares its slots, which a whole
    // assign to any name along the chain would repoint for that name alone.
    let repointed = whole_assigned_locals(body);
    candidates.retain(|c| {
        !rebound.contains(&c.local_index)
            && c.copy_of
                .is_none_or(|src| !repointed.contains(&c.local_index) && !repointed.contains(&src))
    });
    // A copy whose link is gone reads an object the slots no longer stand for.
    loop {
        let kept: IndexSet<u32> = candidates.iter().map(|c| c.local_index).collect();
        let before = candidates.len();
        candidates.retain(|c| via.get(&c.local_index).is_none_or(|src| kept.contains(src)));
        if candidates.len() == before {
            break;
        }
    }
    candidates
}

/// Every local an `Assign` writes whole.
fn whole_assigned_locals(body: &Body) -> IndexSet<u32> {
    let mut out = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Expr(e) = node
            && let ExprKind::Assign { target, .. } = &body.exprs[e].kind
            && let Some(local) = bare_local(body, *target)
        {
            out.insert(local);
        }
    });
    out
}

/// The candidates that read another candidate whole. Each pair splits together
/// or not at all: a whole read of a local left whole is no slot's to answer.
struct WholeReads {
    /// The candidates a `Let` binds to a whole candidate. A copy names its
    /// source's object, so it shares the source's slots and its `Let` reads
    /// nothing.
    copies: IndexSet<u32>,
    /// Each `candidate = src` that moves a literal candidate, with its target
    /// and `src`.
    moves: IndexMap<ExprId, (u32, u32)>,
}

impl WholeReads {
    fn new(body: &Body, candidates: &[SroaCandidate]) -> Self {
        Self {
            copies: candidates
                .iter()
                .filter(|c| c.copy_of.is_some())
                .map(|c| c.local_index)
                .collect(),
            moves: collect_moves(body, candidates),
        }
    }
}

/// Each `candidate = src` that moves a literal candidate: `src` is read
/// nowhere else, and the assign is a statement of the block `src`'s `Let` is
/// in, so it runs once per literal. Nothing reaches the object through `src`
/// after it, so the target's slots take `src`'s values.
fn collect_moves(body: &Body, candidates: &[SroaCandidate]) -> IndexMap<ExprId, (u32, u32)> {
    let projected: IndexSet<u32> = candidates
        .iter()
        .filter(|c| c.kind.is_projected())
        .map(|c| c.local_index)
        .collect();
    let sources: IndexSet<u32> = candidates
        .iter()
        .filter(|c| c.kind.is_projected() && !c.referenced && c.copy_of.is_none())
        .map(|c| c.local_index)
        .collect();
    let mut reads: IndexMap<u32, usize> = IndexMap::default();
    let mut blocks = Vec::new();
    body.for_each_reachable_node(|node| match node {
        NodeRef::Expr(e) => {
            if let Some(local) = bare_local(body, e) {
                *reads.entry(local).or_default() += 1;
            }
        }
        NodeRef::Block(b) => blocks.push(b),
        NodeRef::Stmt(_) | NodeRef::Pat(_) => {}
    });
    let mut moves = IndexMap::default();
    for b in blocks {
        let mut bound: IndexSet<u32> = IndexSet::default();
        for &s in &body.blocks[b].stmts {
            match &body.stmts[s].kind {
                StmtKind::Let { local_index, .. } => {
                    bound.insert(*local_index);
                }
                StmtKind::Expr(Operand::Expr(e)) => {
                    if let ExprKind::Assign { target, value } = &body.exprs[*e].kind
                        && let Some(local) = is_candidate_local(body, *target, &projected)
                        && let Some(src) = value.as_expr().and_then(|v| bare_local(body, v))
                        && sources.contains(&src)
                        && bound.contains(&src)
                        && reads.get(&src) == Some(&1)
                    {
                        moves.insert(*e, (local, src));
                    }
                }
                _ => {}
            }
        }
    }
    moves
}

fn candidate_from_stmt(body: &Body, stmt: StmtId, candidates: &mut Vec<SroaCandidate>) {
    let StmtKind::Let {
        name,
        local_index,
        is_mut,
        value,
        ..
    } = &body.stmts[stmt].kind
    else {
        return;
    };
    let (name, local_index, is_mut, value) = (name.clone(), *local_index, *is_mut, *value);
    // A promoted constant binding is not an aggregate to scalarize.
    let Some(bound) = value.and_then(Operand::as_expr) else {
        return;
    };
    let (value_e, referenced, is_mut) = match referenced_projected_literal(body, bound) {
        Some((literal, is_mut_ref)) => (literal, true, is_mut_ref),
        None => (bound, false, is_mut),
    };
    let aggregate_type_id = body.exprs[value_e].type_id;
    match &body.exprs[value_e].kind {
        ExprKind::StructLiteral { fields, .. } => {
            // Order by `field_index` so positional slot k maps to field k in
            // allocation, expansion, and reconstruction (which all key by
            // `field_index`). The indices must cover 0..N exactly once.
            let mut ordered: Vec<(u32, TypeId)> = fields
                .iter()
                .map(|f| (f.field_index, body.operand_type(f.value)))
                .collect();
            ordered.sort_by_key(|(fi, _)| *fi);
            assert!(
                ordered
                    .iter()
                    .enumerate()
                    .all(|(k, (fi, _))| *fi == k as u32),
                "SROA struct-literal fields must cover 0..N by field_index"
            );
            let field_info: Vec<TypeId> = ordered.into_iter().map(|(_, t)| t).collect();
            if never_built(&field_info) {
                return;
            }
            candidates.push(SroaCandidate {
                local_index,
                local_name: name,
                literal: value_e,
                referenced,
                fields: field_info,
                is_mut,
                aggregate_type_id,
                kind: AggKind::Struct,
                copy_of: None,
            });
        }
        ExprKind::TupleLiteral { elements, .. } | ExprKind::ArrayLiteral { elements } => {
            let kind = match &body.exprs[value_e].kind {
                ExprKind::ArrayLiteral { .. } => AggKind::Array,
                _ => AggKind::Tuple,
            };
            let field_info: Vec<TypeId> = elements.iter().map(|e| body.operand_type(*e)).collect();
            if never_built(&field_info) {
                return;
            }
            candidates.push(SroaCandidate {
                local_index,
                local_name: name,
                literal: value_e,
                referenced,
                fields: field_info,
                is_mut,
                aggregate_type_id,
                kind,
                copy_of: None,
            });
        }
        _ => {}
    }
}

/// Whether a value among a literal's `fields` always leaves instead: a local
/// of its type `!` would hold nothing a read of the field could take.
fn never_built(fields: &[TypeId]) -> bool {
    fields.contains(&TypeTable::NEVER)
}

/// `&Lit` / `&mut Lit` over a struct or tuple literal: the literal and whether
/// the reference is mutable, which is whether its fields may be written. What
/// passing `&mut S { … }` to an inlined callee binds its parameter to.
fn referenced_projected_literal(body: &Body, expr: ExprId) -> Option<(ExprId, bool)> {
    let (literal, is_mut_ref) = ref_of(body, expr)?;
    matches!(
        body.exprs[literal].kind,
        ExprKind::StructLiteral { .. } | ExprKind::TupleLiteral { .. }
    )
    .then_some((literal, is_mut_ref))
}

/// `&E` / `&mut E`: `E` and whether the reference is mutable.
fn ref_of(body: &Body, expr: ExprId) -> Option<(ExprId, bool)> {
    let ExprKind::Unary { op, expr: inner } = &body.exprs[expr].kind else {
        return None;
    };
    let is_mut = match op {
        NirUnaryOp::Ref => false,
        NirUnaryOp::MutRef => true,
        NirUnaryOp::Not | NirUnaryOp::Neg | NirUnaryOp::BitNot | NirUnaryOp::Deref => return None,
    };
    Some((inner.as_expr()?, is_mut))
}

// -----------------------------------------------------------------------
// Escape analysis
// -----------------------------------------------------------------------

/// The local `expr` reads bare, whether or not it is a candidate.
fn bare_local(body: &Body, expr: ExprId) -> Option<u32> {
    match &body.exprs[expr].kind {
        ExprKind::Local { index, .. } => Some(*index),
        _ => None,
    }
}

fn is_candidate_local(body: &Body, expr: ExprId, candidates: &IndexSet<u32>) -> Option<u32> {
    bare_local(body, expr).filter(|index| candidates.contains(index))
}

/// `&candidate` — the shape a callee that does not store its parameter may hold
/// without forcing an escape.
fn immut_ref_to_candidate(body: &Body, expr: ExprId, candidates: &IndexSet<u32>) -> Option<u32> {
    match ref_to_candidate_local(body, expr, candidates) {
        Some((index, false)) => Some(index),
        _ => None,
    }
}

/// The shared place classification every walker keys on: if `expr` is a
/// `FieldAccess` whose base is a bare candidate local, return
/// `(candidate local index, field index)`. Used both for a field *read*
/// (`candidate.field`) and, applied to an `Assign` target, for a field *write*
/// (`candidate.field = …`), so the `Assign`-target special case lives once.
fn field_access_of_candidate(
    body: &Body,
    expr: ExprId,
    candidates: &IndexSet<u32>,
) -> Option<(u32, u32)> {
    if let ExprKind::FieldAccess {
        expr: inner,
        field_index,
        ..
    } = &body.exprs[expr].kind
        && let Some(idx) = inner
            .as_expr()
            .and_then(|e| is_candidate_local(body, e, candidates))
    {
        return Some((idx, *field_index));
    }
    None
}

/// If `expr` is `candidate = <literal>`, return the candidate and the literal:
/// a write of the whole aggregate, which is one write per field.
fn whole_literal_assign(
    body: &Body,
    expr: ExprId,
    candidates: &IndexSet<u32>,
) -> Option<(u32, ExprId)> {
    let ExprKind::Assign { target, value } = &body.exprs[expr].kind else {
        return None;
    };
    let local = is_candidate_local(body, *target, candidates)?;
    let literal = value.as_expr()?;
    matches!(
        body.exprs[literal].kind,
        ExprKind::StructLiteral { .. } | ExprKind::TupleLiteral { .. }
    )
    .then_some((local, literal))
}

/// A literal's `(field_index, value)` pairs, in field order.
fn literal_fields(body: &Body, literal: ExprId) -> Vec<(u32, Operand)> {
    let mut pairs: Vec<(u32, Operand)> = match &body.exprs[literal].kind {
        ExprKind::StructLiteral { fields, .. } => {
            fields.iter().map(|f| (f.field_index, f.value)).collect()
        }
        ExprKind::TupleLiteral { elements, .. } | ExprKind::ArrayLiteral { elements } => elements
            .iter()
            .enumerate()
            .map(|(i, e)| (i as u32, *e))
            .collect(),
        _ => unreachable!("candidate must be struct, tuple or array literal"),
    };
    pairs.sort_by_key(|(fi, _)| *fi);
    pairs
}

/// If `expr` is `&candidate` / `&mut candidate`, return `(local index, is the
/// reference mutable)`. Either escapes the candidate; only the soft walk cares
/// which.
fn ref_to_candidate_local(
    body: &Body,
    expr: ExprId,
    candidates: &IndexSet<u32>,
) -> Option<(u32, bool)> {
    let (ie, is_mut) = ref_of(body, expr)?;
    let ExprKind::Local { index, .. } = &body.exprs[ie].kind else {
        return None;
    };
    candidates.contains(index).then_some((*index, is_mut))
}

/// `let r = &array_candidate` — the reference an inlined sequence read binds its
/// parameter to (`core:simd`'s `lane(&lanes, k)`), mapped to the candidate it
/// names. A local this binds more than once, or binds to anything else too,
/// names more than one thing and is no alias.
fn collect_array_aliases(body: &Body, arrays: &IndexSet<u32>) -> IndexMap<u32, u32> {
    let mut aliases: IndexMap<u32, u32> = IndexMap::default();
    let mut ambiguous: IndexSet<u32> = IndexSet::default();
    body.for_each_reachable_node(|node| {
        let NodeRef::Stmt(s) = node else { return };
        let StmtKind::Let {
            local_index, value, ..
        } = &body.stmts[s].kind
        else {
            return;
        };
        let target = value
            .and_then(Operand::as_expr)
            .and_then(|ve| ref_to_candidate_local(body, ve, arrays))
            .map(|(idx, _)| idx);
        match target {
            Some(candidate) if !aliases.contains_key(local_index) => {
                aliases.insert(*local_index, candidate);
            }
            _ => {
                ambiguous.insert(*local_index);
            }
        }
    });
    aliases.retain(|local, _| !ambiguous.contains(local));
    aliases
}

/// The array candidate one sequence read names and what it reads, or `None` for
/// anything else. The array operand is the candidate itself, a reference to it, or
/// an alias bound to one.
fn array_read_of_candidate(
    body: &Body,
    expr: ExprId,
    arrays: &IndexSet<u32>,
    aliases: &IndexMap<u32, u32>,
    builtins: &CtfeBuiltinMap,
) -> Option<(u32, ArrayRead)> {
    let ExprKind::Call { func_id, args, .. } = &body.exprs[expr].kind else {
        return None;
    };
    let builtin = *builtins.get(func_id)?;
    let seq = args.first()?.expr.as_expr()?;
    let local = is_candidate_local(body, seq, arrays)
        .or_else(|| ref_to_candidate_local(body, seq, arrays).map(|(idx, _)| idx))
        .or_else(|| bare_local(body, seq).and_then(|a| aliases.get(&a).copied()))?;
    match builtin {
        CtfeBuiltin::ArrayLen => Some((local, ArrayRead::Len)),
        CtfeBuiltin::ArrayGet => {
            let index = body.operand_const_int(args.get(1)?.expr)?;
            Some((local, ArrayRead::Index(u32::try_from(index).ok()?)))
        }
        CtfeBuiltin::ArrayNew
        | CtfeBuiltin::ArraySet
        | CtfeBuiltin::ArrayCopy
        | CtfeBuiltin::ArrayClonePrefix
        | CtfeBuiltin::ArrayRelease
        | CtfeBuiltin::RarityMarker
        | CtfeBuiltin::Select
        | CtfeBuiltin::I32AsChar
        | CtfeBuiltin::FloatIsNan
        | CtfeBuiltin::Ieee754Comparison(_)
        | CtfeBuiltin::HeapBase(_)
        | CtfeBuiltin::IsMoved
        | CtfeBuiltin::BitCount(_)
        | CtfeBuiltin::SizeOf => None,
    }
}

/// What one read-only walk records about each candidate.
#[derive(Default)]
struct CandidateUses {
    /// Appeared in a non-projected position — a bare use or a reference. The
    /// soft walk decides whether such a candidate can still be reconstructed.
    escaped: IndexSet<u32>,
    /// Appeared as the base of a field access, read or written. A reconstructed
    /// candidate is worth decomposing only when some access projects it.
    field_accessed: IndexSet<u32>,
    /// An array candidate an `array_len` reads.
    len_read: IndexSet<u32>,
    /// An array candidate read at a constant index past its last element. The
    /// read is dead — a bounds check ahead of it is what made the index
    /// constant — but no slot answers it, so the candidate stays whole.
    out_of_range: IndexSet<u32>,
}

fn scan_candidate_uses(
    body: &Body,
    candidates: &[SroaCandidate],
    whole: &WholeReads,
    arrays: &IndexSet<u32>,
    aliases: &IndexMap<u32, u32>,
    builtins: &CtfeBuiltinMap,
) -> CandidateUses {
    let candidate_set: IndexSet<u32> = candidates.iter().map(|c| c.local_index).collect();
    let lengths: IndexMap<u32, u32> = candidates
        .iter()
        .filter(|c| c.kind == AggKind::Array)
        .map(|c| (c.local_index, c.fields.len() as u32))
        .collect();
    let mut uses = CandidateUses::default();
    UseWalk {
        candidates: &candidate_set,
        whole,
        arrays,
        aliases,
        lengths: &lengths,
        builtins,
    }
    .node(body, NodeRef::Block(body.root()), &mut uses);
    uses
}

/// The read-only walk behind [`CandidateUses`]. The soft-escape walk
/// ([`SoftCtx`]) stays separate: it carries a context flag and a wrapper peel
/// this one has no use for.
struct UseWalk<'a> {
    candidates: &'a IndexSet<u32>,
    whole: &'a WholeReads,
    arrays: &'a IndexSet<u32>,
    aliases: &'a IndexMap<u32, u32>,
    /// Element count per array candidate, for the in-range check.
    lengths: &'a IndexMap<u32, u32>,
    builtins: &'a CtfeBuiltinMap,
}

impl UseWalk<'_> {
    fn node(&self, body: &Body, node: NodeRef, out: &mut CandidateUses) {
        // An alias binds `&candidate`, the reference the read it stands for
        // needs. That reference is the read's, not an escape. A copy shares its
        // source's slots, so its `let` moves nothing.
        if let NodeRef::Stmt(s) = node
            && let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
            && (self.aliases.contains_key(local_index) || self.whole.copies.contains(local_index))
        {
            return;
        }
        if let NodeRef::Expr(id) = node {
            self.expr(body, id, out);
        } else {
            body.for_each_child(node, |c| self.node(body, c, out));
        }
    }

    fn expr_operand(&self, body: &Body, op: Operand, out: &mut CandidateUses) {
        if let Some(e) = op.as_expr() {
            self.expr(body, e, out);
        }
    }

    fn expr(&self, body: &Body, id: ExprId, out: &mut CandidateUses) {
        // A sequence read of an array candidate: the shape the rewrite answers,
        // so neither the array operand nor the constant index is a use.
        if let Some((local, read)) =
            array_read_of_candidate(body, id, self.arrays, self.aliases, self.builtins)
        {
            match read {
                ArrayRead::Len => {
                    out.len_read.insert(local);
                }
                ArrayRead::Index(index) => {
                    if index >= self.lengths.get(&local).copied().unwrap_or(0) {
                        out.out_of_range.insert(local);
                    }
                    out.field_accessed.insert(local);
                }
            }
            return;
        }
        match &body.exprs[id].kind {
            ExprKind::FieldAccess { expr: inner, .. } => {
                let inner = *inner;
                if let Some((idx, _)) = field_access_of_candidate(body, id, self.candidates) {
                    out.field_accessed.insert(idx);
                    return;
                }
                self.expr_operand(body, inner, out);
            }
            ExprKind::Assign { target, value } => {
                let (target, value) = (*target, *value);
                if let Some((idx, literal)) = whole_literal_assign(body, id, self.candidates) {
                    out.field_accessed.insert(idx);
                    body.for_each_child(NodeRef::Expr(literal), |c| self.node(body, c, out));
                    return;
                }
                if let Some(&(idx, src)) = self.whole.moves.get(&id) {
                    out.field_accessed.insert(idx);
                    out.field_accessed.insert(src);
                    return;
                }
                if let Some((idx, _)) = field_access_of_candidate(body, target, self.candidates) {
                    out.field_accessed.insert(idx);
                } else {
                    self.expr(body, target, out);
                }
                self.expr_operand(body, value, out);
            }
            ExprKind::Local { index, .. } => {
                if self.candidates.contains(index) {
                    out.escaped.insert(*index);
                }
                // A use of the alias that is not one of the reads takes the
                // array itself somewhere the slots cannot follow.
                if let Some(&candidate) = self.aliases.get(index) {
                    out.escaped.insert(candidate);
                }
            }
            ExprKind::Unary { expr: inner, .. } => {
                let inner = *inner;
                if let Some((idx, _)) = ref_to_candidate_local(body, id, self.candidates) {
                    out.escaped.insert(idx);
                    return;
                }
                self.expr_operand(body, inner, out);
            }
            _ => body.for_each_child(NodeRef::Expr(id), |c| self.node(body, c, out)),
        }
    }
}

fn find_soft_escaped_locals(
    body: &Body,
    candidates: &[SroaCandidate],
    whole: &WholeReads,
    uses: &CandidateUses,
    rule: &SroaRule,
    write_back_args: &IndexSet<ExprId>,
    type_table: &TypeTable,
) -> IndexSet<u32> {
    let escaped_candidates: IndexSet<u32> = candidates
        .iter()
        .map(|c| c.local_index)
        .filter(|idx| uses.escaped.contains(idx))
        .collect();
    if escaped_candidates.is_empty() {
        return IndexSet::default();
    }
    let referenced: IndexSet<u32> = candidates
        .iter()
        .filter(|c| c.referenced)
        .map(|c| c.local_index)
        .collect();

    let soft = SoftCtx {
        candidates: &escaped_candidates,
        referenced: &referenced,
        whole,
        stores_lookup: rule.stores_lookup,
        value_copy_ids: rule.value_copy_ids,
        multi_value_args: rule.multi_value_args,
        write_back_args,
        type_table,
        unseen: None,
    };
    let mut escapes = SoftEscapes::default();
    soft.walk(body, NodeRef::Block(body.root()), &mut escapes);

    // Rebuilding a literal pays only where a field is read off the slots, or
    // where the rebuilt literal is never built.
    escaped_candidates
        .into_iter()
        .filter(|idx| {
            !escapes.hard.contains(idx)
                && (uses.field_accessed.contains(idx) || escapes.multi_value.contains(idx))
        })
        .collect()
}

/// What the soft-escape walk finds of the escaping candidates.
#[derive(Default)]
struct SoftEscapes {
    /// The ones a use needs whole, which no rebuilt literal answers.
    hard: IndexSet<u32>,
    /// The ones handed to a parameter taking the multi-value ABI.
    multi_value: IndexSet<u32>,
}

/// The shared immutable inputs of the soft-escape walk, bundled so the walk
/// threads one borrow.
#[derive(Clone, Copy)]
struct SoftCtx<'a> {
    candidates: &'a IndexSet<u32>,
    /// The candidates bound `&Lit`, whose only soft use is a multi-value
    /// handoff: anywhere else the reference itself is what is used.
    referenced: &'a IndexSet<u32>,
    whole: &'a WholeReads,
    stores_lookup: &'a StoresLookup,
    value_copy_ids: &'a IndexSet<FuncId>,
    multi_value_args: &'a IndexSet<(FuncId, usize)>,
    /// The [`WriteBack::arg`]s, which a rebuilt literal answers.
    write_back_args: &'a IndexSet<ExprId>,
    type_table: &'a TypeTable,
    /// Inside a block that ends unseen ([`Body::ends_unseen`]): the candidates
    /// [`candidates_pinned_under`] it. Nothing after the block runs, so a call
    /// there may keep a reference to any other candidate: the rebuilt literal it
    /// keeps and the scalars agree for as long as anything runs.
    unseen: Option<&'a IndexSet<u32>>,
}

impl SoftCtx<'_> {
    fn walk(&self, body: &Body, node: NodeRef, escapes: &mut SoftEscapes) {
        match node {
            NodeRef::Block(b) if self.unseen.is_none() && body.ends_unseen(b, self.type_table) => {
                let pinned = candidates_pinned_under(body, b, self.candidates);
                let inner = SoftCtx {
                    unseen: Some(&pinned),
                    ..*self
                };
                body.for_each_child(node, |c| inner.walk(body, c, escapes));
            }
            NodeRef::Stmt(s) => {
                if let StmtKind::Let { local_index, .. } = &body.stmts[s].kind
                    && self.whole.copies.contains(local_index)
                {
                    return;
                }
                // The value leaving is a soft context, but for a reference a
                // `break` hands on: what follows may write through it and then
                // read the candidate.
                let (leaving, soft) = match body.stmts[s].kind {
                    StmtKind::Return { value } => (value, true),
                    StmtKind::Break { value, .. } => (value, false),
                    _ => (None, false),
                };
                match leaving.and_then(Operand::as_expr) {
                    Some(value) => {
                        let ty = body.exprs[value].type_id;
                        let soft = soft || !self.type_table.is_reference(ty);
                        self.expr(body, value, soft, escapes);
                    }
                    None => body.for_each_child(node, |c| self.walk(body, c, escapes)),
                }
            }
            NodeRef::Expr(id) => self.expr(body, id, false, escapes),
            _ => body.for_each_child(node, |c| self.walk(body, c, escapes)),
        }
    }

    fn expr_operand(&self, body: &Body, op: Operand, soft: bool, escapes: &mut SoftEscapes) {
        if let Some(e) = op.as_expr() {
            self.expr(body, e, soft, escapes);
        }
    }

    fn expr(&self, body: &Body, id: ExprId, soft: bool, escapes: &mut SoftEscapes) {
        if self.write_back_args.contains(&id) {
            return;
        }
        // See through a `$value_copy$T(inner)` wrapper: the copy reconstructs a
        // fresh value, so its wrapped candidate use is a soft (reconstructible)
        // position regardless of the enclosing context (`g($value_copy$S(s))`,
        // `return $value_copy$S(s)`). The rewrite reconstructs the literal inside
        // the copy, which then copies a fresh literal (a redundant, sound no-op).
        if let Some(inner) = strip_one_value_copy(body, id, self.value_copy_ids) {
            self.expr(body, inner, true, escapes);
            return;
        }
        match &body.exprs[id].kind {
            ExprKind::FieldAccess { expr: inner, .. } => {
                let inner = *inner;
                if field_access_of_candidate(body, id, self.candidates).is_some() {
                    return;
                }
                self.expr_operand(body, inner, false, escapes);
            }
            ExprKind::Assign { target, value } => {
                let (target, value) = (*target, *value);
                if let Some((_, literal)) = whole_literal_assign(body, id, self.candidates) {
                    body.for_each_child(NodeRef::Expr(literal), |c| {
                        self.walk(body, c, escapes);
                    });
                    return;
                }
                if self.whole.moves.contains_key(&id) {
                    return;
                }
                if field_access_of_candidate(body, target, self.candidates).is_some() {
                    if let Some(ve) = value.as_expr() {
                        self.expr(body, ve, false, escapes);
                    }
                    return;
                }
                self.expr(body, target, false, escapes);
                if let Some(ve) = value.as_expr() {
                    self.expr(body, ve, false, escapes);
                }
            }
            ExprKind::Local { index, .. } => {
                if self.candidates.contains(index) && (!soft || self.referenced.contains(index)) {
                    escapes.hard.insert(*index);
                }
            }
            ExprKind::Unary { expr: inner, .. } => {
                let inner = *inner;
                if let Some((idx, _)) = ref_to_candidate_local(body, id, self.candidates) {
                    escapes.hard.insert(idx);
                    return;
                }
                self.expr_operand(body, inner, false, escapes);
            }
            ExprKind::Call { func_id, args, .. } => {
                let callee_id = *func_id;
                let arg_ops: Vec<(Operand, bool)> =
                    args.iter().map(|a| (a.expr, a.is_mut)).collect();
                // Each reference is rebuilt as its own literal, so a callee
                // handed one candidate twice could tell the two apart (`ref_eq`).
                let mut handed: IndexSet<u32> = IndexSet::default();
                // The rebuilt literal is taken where the `&` stands, while
                // the callee reads its referent after every argument has run.
                let mut written_by_later = vec![IndexSet::default(); arg_ops.len()];
                for i in (1..arg_ops.len()).rev() {
                    let mut written = written_by_later[i].clone();
                    if let Some(e) = arg_ops[i].0.as_expr() {
                        written.extend(candidates_written_under(
                            body,
                            NodeRef::Expr(e),
                            self.candidates,
                        ));
                    }
                    written_by_later[i - 1] = written;
                }
                for (i, (arg, is_mut)) in arg_ops.into_iter().enumerate() {
                    let Some(arg) = arg.as_expr() else { continue };
                    if self.multi_value_args.contains(&(callee_id, i))
                        && let Some((index, through_ref)) =
                            self.multi_value_handoff(body, arg, is_mut)
                    {
                        // Its fields are read where the argument stands, and
                        // the callee reads a reference's after every argument.
                        if through_ref && written_by_later[i].contains(&index) {
                            escapes.hard.insert(index);
                        }
                        escapes.multi_value.insert(index);
                        continue;
                    }
                    let handed_candidate = immut_ref_to_candidate(body, arg, self.candidates)
                        .filter(|index| {
                            !self.referenced.contains(index)
                                && (self.unseen.is_some_and(|pinned| !pinned.contains(index))
                                    || !callee_stores_param_at(callee_id, i, self.stores_lookup))
                        })
                        .or_else(|| {
                            // Handed whole where nothing follows: the callee
                            // cannot write it, and no later read can tell.
                            let ExprKind::Local { index, .. } = body.exprs[arg].kind else {
                                return None;
                            };
                            (self.unseen.is_some()
                                && !is_mut
                                && self.candidates.contains(&index)
                                && !self.referenced.contains(&index))
                            .then_some(index)
                        });
                    if let Some(index) = handed_candidate {
                        if !handed.insert(index) || written_by_later[i].contains(&index) {
                            escapes.hard.insert(index);
                        }
                        continue;
                    }
                    self.expr(body, arg, false, escapes);
                }
            }
            _ => body.for_each_child(NodeRef::Expr(id), |c| self.walk(body, c, escapes)),
        }
    }

    /// The candidate `arg` hands over whole, through a value copy or not, and
    /// whether it hands a reference: `c` bound `&Lit`, `&c`, or `c` as a `&mut`
    /// argument (`is_mut`). A parameter taking the multi-value ABI reads only
    /// fields, so the callee can tell a rebuilt literal from the candidate by
    /// neither identity nor a write.
    fn multi_value_handoff(&self, body: &Body, arg: ExprId, is_mut: bool) -> Option<(u32, bool)> {
        let arg = strip_one_value_copy(body, arg, self.value_copy_ids).unwrap_or(arg);
        if let Some(index) = is_candidate_local(body, arg, self.candidates) {
            return Some((index, is_mut || self.referenced.contains(&index)));
        }
        immut_ref_to_candidate(body, arg, self.candidates)
            .filter(|index| !self.referenced.contains(index))
            .map(|index| (index, true))
    }
}

/// The candidates a reference kept under `block` could tell from its rebuilt
/// literal: one something there writes a field of or assigns whole, or one
/// referenced there more than once, since each reference is rebuilt as its own
/// literal and `ref_eq` tells two kept ones apart.
fn candidates_pinned_under(
    body: &Body,
    block: BlockId,
    candidates: &IndexSet<u32>,
) -> IndexSet<u32> {
    let mut pinned = candidates_written_under(body, NodeRef::Block(block), candidates);
    let mut referenced = IndexSet::default();
    body.find_in_nodes_under(NodeRef::Block(block), |node| {
        if let NodeRef::Expr(e) = node
            && let Some((index, _)) = ref_to_candidate_local(body, e, candidates)
            && !referenced.insert(index)
        {
            pinned.insert(index);
        }
        None::<()>
    });
    pinned
}

/// The candidates something under `node` writes a field of or assigns whole.
fn candidates_written_under(
    body: &Body,
    node: NodeRef,
    candidates: &IndexSet<u32>,
) -> IndexSet<u32> {
    let mut written = IndexSet::default();
    body.find_in_nodes_under(node, |node| {
        if let NodeRef::Expr(e) = node
            && let ExprKind::Assign { target, .. } = &body.exprs[e].kind
            && let Some(index) = field_access_of_candidate(body, *target, candidates)
                .map(|(index, _)| index)
                .or_else(|| is_candidate_local(body, *target, candidates))
        {
            written.insert(index);
        }
        None::<()>
    });
    written
}

fn callee_stores_param_at(
    func_id: FuncId,
    param_index: usize,
    stores_lookup: &StoresLookup,
) -> bool {
    // Born-resolved `func_id` names the callee directly — no entry-point module
    // remap needed (it resolved the real target at `lower`).
    stores_lookup
        .get(&func_id)
        .is_some_and(|stored_indices| stored_indices.contains(&param_index))
}

/// A candidate handed `&mut` to a call on a cold path. The call gets a literal
/// rebuilt from the slots, which read its fields back once it returns, so only
/// the rare call pays for the object the hot path no longer holds.
struct WriteBack {
    /// The argument naming the candidate: `&mut c`, or `c` passed `&mut`.
    arg: ExprId,
    candidate: u32,
    /// The fields the call may write, the only ones read back.
    written: IndexSet<u32>,
}

/// The [`WriteBack`]s of `body`, keyed by the statement whose call takes them.
/// The literal is built ahead of that statement, so no other argument of the
/// call may name the candidate: none can then read or write it in between, nor
/// hand the callee a second reference to tell apart from the literal. Only a
/// candidate whose fields something hot accesses gains from it, which keeps a
/// rebuilt literal, read back where the call returns, from splitting again.
fn write_back_sites(
    body: &Body,
    candidates: &[SroaCandidate],
    cold: &IndexSet<ExprId>,
    stores_lookup: &StoresLookup,
    effects: &HeapEffects,
    type_table: &TypeTable,
) -> IndexMap<StmtId, Vec<WriteBack>> {
    let shapes: IndexMap<u32, &SroaCandidate> = candidates
        .iter()
        .filter(|c| c.kind.is_projected() && !c.referenced)
        .map(|c| (c.local_index, c))
        .collect();
    let projected: IndexSet<u32> = shapes.keys().copied().collect();
    let mut hot_accessed: IndexSet<u32> = IndexSet::default();
    body.for_each_reachable_node(|node| {
        if let NodeRef::Expr(e) = node
            && !cold.contains(&e)
            && let Some((index, _)) = field_access_of_candidate(body, e, &projected)
        {
            hot_accessed.insert(index);
        }
    });
    let projected: IndexSet<u32> = projected.intersection(&hot_accessed).copied().collect();
    let mut sites: IndexMap<StmtId, Vec<WriteBack>> = IndexMap::default();
    body.for_each_reachable_node(|node| {
        let NodeRef::Stmt(stmt) = node else { return };
        let (StmtKind::Expr(op)
        | StmtKind::Let {
            value: Some(op), ..
        }) = &body.stmts[stmt].kind
        else {
            return;
        };
        let Some(call) = op.as_expr().filter(|e| cold.contains(e)) else {
            return;
        };
        let result_type = body.exprs[call].type_id;
        let ExprKind::Call { func_id, args, .. } = &body.exprs[call].kind else {
            return;
        };
        for (i, arg) in args.iter().enumerate() {
            let Some(e) = arg.expr.as_expr() else {
                continue;
            };
            let candidate = match &body.exprs[e].kind {
                ExprKind::Local { index, .. } if arg.is_mut => Some(*index),
                ExprKind::Unary {
                    op: NirUnaryOp::MutRef,
                    expr: inner,
                } if type_table.cell_payload(body.exprs[e].type_id).is_none() => {
                    inner.as_expr().and_then(|inner| bare_local(body, inner))
                }
                _ => None,
            };
            let Some(candidate) = candidate.filter(|c| projected.contains(c)) else {
                continue;
            };
            let named_elsewhere = args.iter().enumerate().any(|(j, other)| {
                j != i && operand_read_locals(body, other.expr).contains(&candidate)
            });
            let shape = shapes[&candidate];
            // A result reaching the literal could be written through after its
            // fields were read back.
            let result_reaches = type_table
                .reaches_object(result_type, type_table.object_kind(shape.aggregate_type_id));
            if named_elsewhere
                || result_reaches
                || callee_stores_param_at(*func_id, i, stores_lookup)
            {
                continue;
            }
            let key = type_table
                .heap_object_key(shape.aggregate_type_id)
                .expect("a projected candidate is a heap object");
            let written = (0..shape.fields.len() as u32)
                .filter(|&f| effects.call_may_write_field(body, call, key, f))
                .collect();
            sites.entry(stmt).or_default().push(WriteBack {
                arg: e,
                candidate,
                written,
            });
        }
    });
    sites
}

// -----------------------------------------------------------------------
// Rewrite (engine-routed)
// -----------------------------------------------------------------------

/// What expanding a decomposed candidate's `Let` reads off the candidate.
#[derive(Clone, Copy)]
struct DecomposedLet {
    literal: ExprId,
    /// The `Let` binds a second name for a candidate, whose slots it shares.
    copy: bool,
}

struct Rewrite<'a> {
    /// Every decomposed candidate: the non-escaping ones plus the soft-escaped
    /// ones [`Rewrite::reconstruct_info`] re-materializes.
    decomposed: &'a IndexSet<u32>,
    field_map: &'a IndexMap<(u32, u32), FieldSlot>,
    decomposed_lets: &'a IndexMap<u32, DecomposedLet>,
    reconstruct_info: &'a IndexMap<u32, ReconstructInfo>,
    whole: &'a WholeReads,
    /// The array candidates, their reference aliases, and the length slot each
    /// `array_len` read becomes.
    arrays: &'a IndexSet<u32>,
    aliases: &'a IndexMap<u32, u32>,
    len_map: &'a IndexMap<u32, FieldSlot>,
    builtins: &'a CtfeBuiltinMap,
    write_backs: &'a IndexMap<StmtId, Vec<WriteBack>>,
}

impl Rewrite<'_> {
    /// A `Local` node reading the scalar that replaced field `key`.
    fn field_local(&self, key: (u32, u32)) -> ExprKind {
        let slot = &self.field_map[&key];
        ExprKind::Local {
            index: slot.local_index,
            name: slot.name.clone(),
        }
    }

    fn field_count(&self, local: u32) -> usize {
        self.field_map.keys().filter(|(l, _)| *l == local).count()
    }

    /// A `Local` node reading `local`'s length slot.
    fn len_local(&self, local: u32) -> ExprKind {
        let slot = &self.len_map[&local];
        ExprKind::Local {
            index: slot.local_index,
            name: slot.name.clone(),
        }
    }
}

fn rewrite_block(engine: &mut Engine, block: BlockId, ctx: &Rewrite) {
    let old_stmts = engine.body.blocks[block].stmts.clone();
    let tail = old_stmts.last().copied();
    let mut new_stmts: Vec<StmtId> = Vec::with_capacity(old_stmts.len());
    for stmt in old_stmts {
        // The reference a decomposed array's reads went through: they read slots
        // now, so the binding goes with the literal.
        if let StmtKind::Let { local_index, .. } = &engine.body.stmts[stmt].kind
            && ctx
                .aliases
                .get(local_index)
                .is_some_and(|c| ctx.decomposed.contains(c))
        {
            continue;
        }
        let candidate = match &engine.body.stmts[stmt].kind {
            StmtKind::Let { local_index, .. } if ctx.decomposed.contains(local_index) => {
                Some(*local_index)
            }
            _ => None,
        };
        if let Some(local_idx) = candidate {
            let span = engine.body.stmts[stmt].span;
            let DecomposedLet { literal, copy } = ctx.decomposed_lets[&local_idx];
            if copy {
                continue;
            }
            expand_struct_let(engine, literal, local_idx, span, ctx, &mut new_stmts);
            continue;
        }
        let write_backs = ctx.write_backs.get(&stmt).map_or(&[][..], Vec::as_slice);
        let handed: Vec<(&WriteBack, u32)> = write_backs
            .iter()
            .map(|w| {
                (
                    w,
                    hand_rebuilt_literal(engine, stmt, w, ctx, &mut new_stmts),
                )
            })
            .collect();
        rewrite_node(engine, NodeRef::Stmt(stmt), ctx);
        let reads_back = handed.iter().any(|(w, _)| !w.written.is_empty());
        let yielded = if Some(stmt) == tail && reads_back {
            bind_yielded_value(engine, stmt)
        } else {
            None
        };
        new_stmts.push(yielded.map_or(stmt, |(bound, _)| bound));
        for (w, literal) in handed {
            read_fields_back(engine, stmt, w, literal, ctx, &mut new_stmts);
        }
        if let Some((_, read)) = yielded {
            let span = engine.body.stmts[stmt].span;
            new_stmts.push(engine.alloc_stmt(StmtKind::Expr(read.into()), span));
        }
    }
    engine.set_block_stmts(block, new_stmts);
}

/// Where `stmt` is the value its block yields, a `Let` binding that value to a
/// fresh local in its place, and a read of the local to yield after the fields
/// read back. A block in value position yields its last statement, so a
/// read-back left last would end it as if it diverged.
fn bind_yielded_value(engine: &mut Engine, stmt: StmtId) -> Option<(StmtId, ExprId)> {
    let StmtKind::Expr(value) = engine.body.stmts[stmt].kind else {
        return None;
    };
    let call = value
        .as_expr()
        .expect("a write-back's statement is its call");
    let type_id = engine.body.exprs[call].type_id;
    if engine.type_table().is_stackless(type_id) {
        return None;
    }
    let span = engine.body.stmts[stmt].span;
    Some(engine.bind_minted(&minted_what(SROA, "yielded"), value, type_id, span))
}

/// Bind a literal rebuilt from `w`'s slots ahead of `stmt`, and point the
/// argument at it. Returns the binding's local.
fn hand_rebuilt_literal(
    engine: &mut Engine,
    stmt: StmtId,
    w: &WriteBack,
    ctx: &Rewrite,
    new_stmts: &mut Vec<StmtId>,
) -> u32 {
    let info = &ctx.reconstruct_info[&w.candidate];
    let span = engine.body.stmts[stmt].span;
    let type_id = info.aggregate_type_id;
    let what = minted_what(SROA, "write_back");
    let local_index = engine.alloc_minted_local(&what, type_id, true);
    let name = engine.local_name(local_index);
    let literal = engine.alloc_expr(
        ExprKind::Local {
            index: w.candidate,
            name: String::new(),
        },
        type_id,
        span,
    );
    reconstruct_aggregate(engine, literal, w.candidate, ctx);
    new_stmts.push(engine.alloc_stmt(
        StmtKind::Let {
            name: name.clone(),
            local_index,
            is_mut: true,
            type_id,
            value: Some(literal.into()),
            skip_value_copy: true,
        },
        span,
    ));
    let named = match &engine.body.exprs[w.arg].kind {
        ExprKind::Unary { expr, .. } => expr.as_expr().expect("a write-back borrows a local"),
        _ => w.arg,
    };
    engine.replace_expr_kind(
        named,
        ExprKind::Local {
            index: local_index,
            name,
        },
    );
    local_index
}

/// Assign each slot of `w`'s candidate the call may have written the field it
/// left in `literal`.
fn read_fields_back(
    engine: &mut Engine,
    stmt: StmtId,
    w: &WriteBack,
    literal: u32,
    ctx: &Rewrite,
    new_stmts: &mut Vec<StmtId>,
) {
    let span = engine.body.stmts[stmt].span;
    let info = &ctx.reconstruct_info[&w.candidate];
    let type_id = info.aggregate_type_id;
    let fields = info.fields.clone();
    let literal_name = engine.local_name(literal);
    for (i, field_type) in fields.into_iter().enumerate() {
        if !w.written.contains(&(i as u32)) {
            continue;
        }
        let key = (w.candidate, i as u32);
        let base = engine.alloc_expr(
            ExprKind::Local {
                index: literal,
                name: literal_name.clone(),
            },
            type_id,
            span,
        );
        let read = engine.alloc_expr(
            ExprKind::FieldAccess {
                expr: base.into(),
                field_index: i as u32,
            },
            field_type,
            span,
        );
        let target = engine.alloc_expr(ctx.field_local(key), field_type, span);
        let assign = engine.alloc_expr(
            ExprKind::Assign {
                target,
                value: read.into(),
            },
            TypeTable::UNIT,
            span,
        );
        new_stmts.push(engine.alloc_stmt(StmtKind::Expr(assign.into()), span));
    }
}

fn rewrite_node(engine: &mut Engine, node: NodeRef, ctx: &Rewrite) {
    match node {
        NodeRef::Expr(id) => rewrite_expr(engine, id, ctx),
        NodeRef::Block(b) => rewrite_block(engine, b, ctx),
        _ => {
            let mut kids = Vec::new();
            engine.body.for_each_child(node, |c| kids.push(c));
            for c in kids {
                rewrite_node(engine, c, ctx);
            }
        }
    }
}

fn rewrite_expr(engine: &mut Engine, id: ExprId, ctx: &Rewrite) {
    // Sequence read of a decomposed array -> its element or length slot.
    if let Some((local, read)) =
        array_read_of_candidate(engine.body, id, ctx.arrays, ctx.aliases, ctx.builtins)
        && ctx.decomposed.contains(&local)
    {
        let kind = match read {
            ArrayRead::Len => ctx.len_local(local),
            ArrayRead::Index(index) => ctx.field_local((local, index)),
        };
        engine.replace_expr_kind(id, kind);
        return;
    }

    // Field read: candidate.field -> scalar local.
    if let Some(key) = field_access_of_candidate(engine.body, id, ctx.decomposed)
        && ctx.field_map.contains_key(&key)
    {
        engine.replace_expr_kind(id, ctx.field_local(key));
        return;
    }

    // Whole write: candidate = literal -> one scalar write per field. The
    // aggregate write happened once every field was evaluated, so a field that
    // reads the candidate, or leaves the statement (`continue`, `break L`),
    // still sees none of it written: each field but a constant is evaluated
    // into a temp, and the writes come last.
    if let Some((local, literal)) = whole_literal_assign(engine.body, id, ctx.decomposed) {
        let span = engine.body.exprs[id].span;
        let pairs = literal_fields(engine.body, literal);
        engine.body.take_expr(literal);
        let mut stmts = Vec::with_capacity(2 * pairs.len());
        let mut writes = Vec::with_capacity(pairs.len());
        for (field_index, mut value) in pairs {
            if let Some(e) = value.as_expr() {
                rewrite_expr(engine, e, ctx);
            }
            let slot = &ctx.field_map[&(local, field_index)];
            let constant = value
                .as_value()
                .is_some_and(|v| engine.body.values.kind(v).is_constant());
            if !constant {
                let temp =
                    engine.alloc_minted_local(&minted_what(SROA, "next"), slot.type_id, false);
                let name = engine.local_name(temp);
                stmts.push(engine.alloc_stmt(
                    StmtKind::Let {
                        name: name.clone(),
                        local_index: temp,
                        is_mut: false,
                        type_id: slot.type_id,
                        value: Some(value),
                        skip_value_copy: true,
                    },
                    span,
                ));
                value = Operand::Expr(engine.alloc_expr(
                    ExprKind::Local { index: temp, name },
                    slot.type_id,
                    span,
                ));
            }
            let target =
                engine.alloc_expr(ctx.field_local((local, field_index)), slot.type_id, span);
            let write =
                engine.alloc_expr(ExprKind::Assign { target, value }, TypeTable::UNIT, span);
            writes.push(engine.alloc_stmt(StmtKind::Expr(Operand::Expr(write)), span));
        }
        stmts.extend(writes);
        let block = engine.alloc_block(stmts, span);
        engine.replace_expr_kind(id, ExprKind::plain_block(block, TypeTable::UNIT, SROA));
        return;
    }

    // Move: candidate = src -> one scalar write per field from src's slot.
    if let Some(&(local, src)) = ctx.whole.moves.get(&id)
        && ctx.decomposed.contains(&local)
    {
        let span = engine.body.exprs[id].span;
        let field_count = ctx.field_count(local);
        let mut writes = Vec::with_capacity(field_count);
        for field_index in 0..field_count as u32 {
            let type_id = ctx.field_map[&(local, field_index)].type_id;
            let value = Operand::Expr(engine.alloc_expr(
                ctx.field_local((src, field_index)),
                type_id,
                span,
            ));
            let target = engine.alloc_expr(ctx.field_local((local, field_index)), type_id, span);
            let write =
                engine.alloc_expr(ExprKind::Assign { target, value }, TypeTable::UNIT, span);
            writes.push(engine.alloc_stmt(StmtKind::Expr(Operand::Expr(write)), span));
        }
        let block = engine.alloc_block(writes, span);
        engine.replace_expr_kind(id, ExprKind::plain_block(block, TypeTable::UNIT, SROA));
        return;
    }

    // Field write: candidate.field = value -> scalar_local = value.
    if let ExprKind::Assign { target, value } = &engine.body.exprs[id].kind {
        let (target, value) = (*target, *value);
        if let Some(key) = field_access_of_candidate(engine.body, target, ctx.decomposed)
            && ctx.field_map.contains_key(&key)
        {
            engine.replace_expr_kind(target, ctx.field_local(key));
            if let Some(ve) = value.as_expr() {
                rewrite_expr(engine, ve, ctx);
            }
            return;
        }
    }

    // Reconstruct: bare Local of a soft-escape candidate -> re-materialize.
    if let ExprKind::Local { index, .. } = &engine.body.exprs[id].kind {
        let index = *index;
        if ctx.reconstruct_info.contains_key(&index) {
            reconstruct_aggregate(engine, id, index, ctx);
            return;
        }
    }

    let mut kids = Vec::new();
    engine
        .body
        .for_each_child(NodeRef::Expr(id), |c| kids.push(c));
    for c in kids {
        rewrite_node(engine, c, ctx);
    }
}

/// Expand a candidate `Let` value into one per-field `Let`, rewriting each
/// field expression as it goes.
fn expand_struct_let(
    engine: &mut Engine,
    value: ExprId,
    local_idx: u32,
    span: Span,
    ctx: &Rewrite,
    new_stmts: &mut Vec<StmtId>,
) {
    let pairs = literal_fields(engine.body, value);
    if let Some(slot) = ctx.len_map.get(&local_idx) {
        let len = pairs.len() as u64;
        let value = engine.const_operand(ValueKind::Int(len, slot.type_id), slot.type_id);
        let stmt = engine.alloc_stmt(
            StmtKind::Let {
                name: slot.name.clone(),
                local_index: slot.local_index,
                is_mut: false,
                type_id: slot.type_id,
                value: Some(value),
                skip_value_copy: true,
            },
            span,
        );
        new_stmts.push(stmt);
    }
    for (field_index, field_op) in pairs {
        // A promoted-constant field flows straight into the scalar's `let` slot;
        // a skeleton field is rewritten in place to propagate nested decompositions.
        if let Some(e) = field_op.as_expr() {
            rewrite_expr(engine, e, ctx);
        }
        push_field_let(
            engine,
            (local_idx, field_index),
            span,
            field_op,
            ctx,
            new_stmts,
        );
    }
}

fn push_field_let(
    engine: &mut Engine,
    key: (u32, u32),
    span: Span,
    value: Operand,
    ctx: &Rewrite,
    new_stmts: &mut Vec<StmtId>,
) {
    let slot = &ctx.field_map[&key];
    let stmt = engine.alloc_stmt(
        StmtKind::Let {
            name: slot.name.clone(),
            local_index: slot.local_index,
            // A copy that writes through shares the slot, so the slot, not the
            // candidate, says whether it is assigned.
            is_mut: engine.locals()[slot.local_index as usize].is_mut,
            type_id: slot.type_id,
            value: Some(value),
            // The original literal was a fresh value, so its fields don't need
            // value_copy — see the original pass comment.
            skip_value_copy: true,
        },
        span,
    );
    new_stmts.push(stmt);
}

/// Build a reconstructed struct or tuple literal from SROA'd scalar locals,
/// replacing the bare-`Local` node `id` in place (keeping its `type_id` / span):
/// with `&` of the literal where the candidate was bound to one.
fn reconstruct_aggregate(engine: &mut Engine, id: ExprId, local_idx: u32, ctx: &Rewrite) {
    let info = &ctx.reconstruct_info[&local_idx];
    let span = engine.body.exprs[id].span;
    let struct_type = info.aggregate_type_id;

    let mut values: Vec<ExprId> = Vec::with_capacity(info.fields.len());
    for i in 0..info.fields.len() {
        let key = (local_idx, i as u32);
        let kind = ctx.field_local(key);
        let type_id = ctx.field_map[&key].type_id;
        values.push(engine.alloc_expr(kind, type_id, span));
    }

    let kind = match info.kind {
        AggKind::Array => unreachable!("only a projected candidate is rebuilt"),
        AggKind::Tuple => ExprKind::TupleLiteral {
            elements: values.into_iter().map(Operand::Expr).collect(),
        },
        AggKind::Struct => ExprKind::StructLiteral {
            struct_type,
            fields: values
                .into_iter()
                .enumerate()
                .map(|(i, value)| ArenaStructField {
                    value: value.into(),
                    field_index: i as u32,
                })
                .collect(),
        },
    };
    if info.referenced {
        let literal = engine.alloc_expr(kind, struct_type, span);
        engine.replace_expr_kind(
            id,
            ExprKind::Unary {
                op: if info.is_mut {
                    NirUnaryOp::MutRef
                } else {
                    NirUnaryOp::Ref
                },
                expr: literal.into(),
            },
        );
        return;
    }
    engine.replace_expr_kind(id, kind);
}
