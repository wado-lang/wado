//! What each item's bodies name and which types they hold, as
//! [`super::liveness`] reads them off the facts annotate recorded.
//!
//! A module served from a snapshot shares its facts with every compile it
//! serves, so a [`ReadCache`] sits beside them: what an item reads is worked
//! out by the first compile that reaches it.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use super::sem::types::BodyFacts;
use super::sem::{DefaultMethodFacts, ModuleBindings, ModuleSemantics, TypeAnnotations};
use crate::ast::{self, AstId, Block, Expr, IdCollector};
use crate::defs::DefTable;
use crate::hashmap::{IndexMap, IndexSet};
use crate::tir::{FunctionRef, TypeId};

/// Source an item's node holds.
#[derive(Clone, Copy)]
pub(super) enum Body<'a> {
    Block(&'a Block),
    Expr(&'a Expr),
}

/// What one walk of an item's bodies recorded.
pub(crate) struct ItemReads {
    /// The definitions its nodes resolved to.
    pub(super) names: IndexSet<AstId>,
    /// The types its signature and its nodes record.
    pub(super) types: IndexSet<TypeId>,
}

/// The reads worked out so far over one set of facts, once those are complete.
/// A copy of the facts may go on to differ from them, so it starts empty.
#[derive(Default)]
pub(crate) struct ReadCache {
    /// The callees a dispatch fact names at each node.
    callees: OnceCell<Callees>,
    items: RefCell<IndexMap<AstId, Rc<ItemReads>>>,
}

type Callees = IndexMap<AstId, IndexSet<AstId>>;

impl Clone for ReadCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl ModuleSemantics {
    /// What `item`, declared in this module and holding `bodies`, reads.
    pub(super) fn item_reads(
        &self,
        defs: &DefTable,
        item: AstId,
        bodies: &[Body<'_>],
    ) -> Rc<ItemReads> {
        (self.reads).item(defs, item, bodies, &self.bindings, &self.types)
    }
}

impl DefaultMethodFacts {
    /// What the default `method` holding `bodies` reads in the impl this walk
    /// was for.
    pub(super) fn item_reads(
        &self,
        defs: &DefTable,
        method: AstId,
        bodies: &[Body<'_>],
    ) -> Rc<ItemReads> {
        (self.reads).item(defs, method, bodies, &self.bindings, &self.types)
    }
}

impl ReadCache {
    fn item(
        &self,
        defs: &DefTable,
        item: AstId,
        bodies: &[Body<'_>],
        bindings: &ModuleBindings,
        types: &TypeAnnotations,
    ) -> Rc<ItemReads> {
        if let Some(reads) = self.items.borrow().get(&item) {
            return Rc::clone(reads);
        }
        let mut collector = IdCollector::default();
        for body in bodies {
            match body {
                Body::Block(block) => ast::walk_block(&mut collector, block),
                Body::Expr(expr) => ast::walk_expr(&mut collector, expr),
            }
        }
        let callees = self.callees.get_or_init(|| callees_of(defs, types));
        let mut names: IndexSet<AstId> = IndexSet::default();
        let mut found: Vec<TypeId> = Vec::new();
        found.extend(types.fn_param_types.get(&item).into_iter().flatten());
        found.extend(types.fn_return_types.get(&item));
        for id in &collector.ids {
            names.extend(bindings.references.get(id));
            names.extend(callees.get(id).into_iter().flatten());
            types_at(&types.body, *id, &mut found);
        }
        if !types.tuple_overlays.is_empty() {
            let overlays: Vec<&BodyFacts> = (collector.ids.iter())
                .filter_map(|id| types.tuple_overlays.get(id))
                .flatten()
                .flatten()
                .collect();
            for facts in overlays {
                for id in &collector.ids {
                    types_at(facts, *id, &mut found);
                }
            }
        }
        let reads = Rc::new(ItemReads {
            names,
            types: found.into_iter().collect(),
        });
        self.items.borrow_mut().insert(item, Rc::clone(&reads));
        reads
    }
}

/// The callees the dispatch facts of `types` name: an operator, a subscript, a
/// `From` conversion, a `for-of` iterator, a hole's format trait, a handler
/// binding — and every method call, since a name's reference keeps one
/// definition per node while a tuple `for-of` resolves the same node once per
/// element.
fn callees_of(defs: &DefTable, types: &TypeAnnotations) -> Callees {
    let mut callees = Callees::default();
    for (use_id, def) in types.dispatched_callees() {
        callees.entry(use_id).or_default().insert(defs.ast_id(def));
    }
    // A handler binding installs a whole block: the dispatch wrapper may route
    // any of the effect's operations to it.
    for (use_id, impl_def) in types.handler_impl_blocks() {
        (callees.entry(use_id).or_default())
            .extend(defs.members(impl_def).iter().map(|&m| defs.ast_id(m)));
    }
    callees
}

/// The types `facts` records at the node `id`.
fn types_at(facts: &BodyFacts, id: AstId, found: &mut Vec<TypeId>) {
    fn callee(func: &FunctionRef, found: &mut Vec<TypeId>) {
        if let Some(info) = &func.monomorph_info {
            found.extend(&info.impl_type_args);
            found.extend(&info.method_type_args);
        }
    }
    found.extend(facts.expression_types.get(&id));
    found.extend(facts.local_types.get(&id));
    found.extend(facts.widenings.get(&id));
    found.extend(facts.let_annotated_types.get(&id));
    found.extend(facts.pattern_ascriptions.get(&id));
    found.extend(facts.tagged_templates.get(&id));
    found.extend(facts.coercions.get(&id).map(|choice| choice.target_type));
    found.extend(facts.call_param_types.get(&id).into_iter().flatten());
    if let Some(conversion) = facts.list_view_conversions.get(&id) {
        found.extend([conversion.view, conversion.answering]);
    }
    if let Some(instance) = facts.generic_instantiations.get(&id) {
        found.extend(&instance.type_args);
        found.push(instance.instance_type);
    }
    if let Some(dispatch) = facts.method_dispatch.get(&id) {
        callee(&dispatch.function_ref, found);
        found.extend(&dispatch.method_type_args);
        found.extend(&dispatch.param_types);
        found.push(dispatch.return_type);
    }
    if let Some(dispatch) = facts.static_method_dispatch.get(&id) {
        callee(&dispatch.function_ref, found);
        found.extend(&dispatch.type_args);
    }
    let operators = [
        &facts.operator_dispatch,
        &facts.index_assign_dispatch,
        &facts.index_swap_dispatch,
    ];
    for dispatch in operators.into_iter().filter_map(|map| map.get(&id)) {
        callee(&dispatch.function_ref, found);
        found.push(dispatch.return_type);
    }
    if let Some(walk) = facts.for_of_iterator.get(&id) {
        found.extend([walk.operand_type, walk.item_type, walk.iter_type]);
    }
    if let Some(walk) = facts.for_of_index_walks.get(&id) {
        found.push(walk.item_type);
    }
    if let Some(call) = facts.from_call_facts.get(&id) {
        found.push(call.from_type);
        found.extend(&call.receiver_args);
        found.extend(&call.impl_type_args);
    }
    let literals = [
        facts.sequence_coercions.get(&id).map(|facts| &facts.call),
        facts.key_value_coercions.get(&id).map(|facts| &facts.call),
        (facts.literal_conversions.get(&id)).and_then(|conversion| conversion.call.as_ref()),
    ];
    for call in literals.into_iter().flatten() {
        found.extend([call.from_type, call.output_type]);
    }
    if let Some(site) = facts.default_sites.get(&id) {
        found.extend(site.self_type);
        found.extend(site.settled.iter().map(|(.., ty)| *ty));
    }
    if let Some(binding) = facts.handler_bindings.get(&id) {
        found.push(binding.handler_type);
    }
}
