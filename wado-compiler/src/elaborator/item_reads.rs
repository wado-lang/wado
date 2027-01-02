//! What each item's bodies name and which types they hold, as
//! [`super::liveness`] reads them off the facts annotate recorded.
//!
//! A module served from a snapshot shares its facts with every compile it
//! serves, so a [`ReadCache`] sits beside them: what an item reads is worked
//! out by the first compile that reaches it.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use super::sem::types::BodyFacts;
use super::sem::{ModuleBindings, TypeAnnotations};
use crate::ast::{self, AstId, Block, Expr, IdCollector};
use crate::defs::DefTable;
use crate::hashmap::{IndexMap, IndexSet};
use crate::tir::TypeId;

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

impl ReadCache {
    /// What `item`, holding `bodies`, reads by the facts this cache sits
    /// beside.
    pub(super) fn item<'b>(
        &self,
        defs: &DefTable,
        item: AstId,
        bodies: impl FnOnce() -> Vec<Body<'b>>,
        bindings: &ModuleBindings,
        types: &TypeAnnotations,
    ) -> Rc<ItemReads> {
        if let Some(reads) = self.items.borrow().get(&item) {
            return Rc::clone(reads);
        }
        let mut collector = IdCollector::default();
        for body in bodies() {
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
            types.body.add_types_at(*id, &mut found);
        }
        if !types.tuple_overlays.is_empty() {
            let overlays: Vec<&BodyFacts> = (collector.ids.iter())
                .filter_map(|id| types.tuple_overlays.get(id))
                .flatten()
                .flatten()
                .collect();
            for facts in overlays {
                for id in &collector.ids {
                    facts.add_types_at(*id, &mut found);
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
