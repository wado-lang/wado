//! Overwritten store elimination: an assignment to a field that a later one in
//! the same block replaces, with nothing between able to read the field, put a
//! new object on the chain naming it, or leave the block, is not made; its
//! value is still computed. Once `nir/load_reuse` hands each read the value
//! stored before it, a run of `List::push` writes `used` once per push and
//! reads none of them back.
//!
//! A trap between the two stores leaves nothing to read the first one, so a
//! trap does not keep it.

use cranelift_entity::EntityRef;

use crate::hashmap::IndexSet;
use crate::nir_arena::{Body, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_package::NirPackage;
use crate::type_table::TypeTable;

use super::gate::{FunctionGate, GatedPass};
use super::heap_effect::{
    Effect, FrameParam, HeapEffects, HeapEffectsCache, HeapFrame, field_path,
};
use super::mod_ref::{Control, ModRef};

/// Elide the overwritten stores in the functions `gate` still holds.
pub fn elide_overwritten_stores(
    project: &mut NirPackage,
    gate: &mut FunctionGate,
    heap: &mut HeapEffectsCache,
) -> bool {
    let type_table = project.type_table.borrow();
    let effects = heap.effects(project, &type_table, gate.exec());
    let functions = &project.functions;
    gate.run_gated_par(GatedPass::OverwrittenStores, functions.len(), |_, fid| {
        let mut func = functions[fid.index()].borrow_mut();
        let Some(body) = func.body.as_ref() else {
            return false;
        };
        let mut unsafe_roots = func.address_taken_locals.clone();
        body.collect_address_taken_locals(&mut unsafe_roots);
        let frame = HeapFrame::new(&effects, body, &FrameParam::of(&func.params));
        let overwritten = Scan {
            body,
            effects: &effects,
            frame: &frame,
            unsafe_roots: &unsafe_roots,
        }
        .overwritten();
        if overwritten.is_empty() {
            return false;
        }
        let body = func.body.as_mut().expect("checked above");
        elide(body, &overwritten);
        true
    })
}

/// A field assignment statement, by the parts the scan compares.
struct Store {
    /// The assignment expression.
    assign: ExprId,
    /// Its target, a chain of fields over `root`.
    target: ExprId,
    root: u32,
}

struct Scan<'a, 'e> {
    body: &'a Body,
    effects: &'a HeapEffects<'e>,
    frame: &'a HeapFrame,
    /// Locals a reference may rebind, so a chain over one may name another
    /// place by the second store.
    unsafe_roots: &'a IndexSet<u32>,
}

impl Scan<'_, '_> {
    /// Every statement whose store a later one in its block overwrites.
    fn overwritten(&self) -> Vec<StmtId> {
        let mut out = Vec::new();
        self.body.for_each_reachable_node(|node| {
            let NodeRef::Block(block) = node else {
                return;
            };
            let stmts = &self.body.blocks[block].stmts;
            for (i, &stmt) in stmts.iter().enumerate() {
                if let Some(store) = self.store(stmt)
                    && self.overwritten_after(&store, &stmts[i + 1..])
                {
                    out.push(stmt);
                }
            }
        });
        out
    }

    /// `stmt` as a store this pass may elide: an assignment to a field chain
    /// over a local, whose receivers run without effect, so the next store to
    /// the chain evaluates them again in its place.
    fn store(&self, stmt: StmtId) -> Option<Store> {
        let StmtKind::Expr(Operand::Expr(assign)) = self.body.stmts[stmt].kind else {
            return None;
        };
        let ExprKind::Assign { target, .. } = self.body.exprs[assign].kind else {
            return None;
        };
        let ExprKind::FieldAccess {
            expr: Operand::Expr(receiver),
            ..
        } = self.body.exprs[target].kind
        else {
            return None;
        };
        let (start, _) = field_path(self.body, target)?;
        let ExprKind::Local { index: root, .. } = self.body.exprs[start].kind else {
            return None;
        };
        let receiver_effects =
            ModRef::of_expr_typed(self.body, receiver, Some(self.effects.type_table));
        (!self.unsafe_roots.contains(&root)
            && !receiver_effects.may_trap
            && !receiver_effects.calls
            && !receiver_effects.heap.writes)
            .then_some(Store {
                assign,
                target,
                root,
            })
    }

    /// Whether the next store to `store`'s chain in `rest` comes before
    /// anything that may observe the first one.
    fn overwritten_after(&self, store: &Store, rest: &[StmtId]) -> bool {
        let Some(at) = rest.iter().position(|&s| {
            self.store(s)
                .is_some_and(|next| same_place(self.body, store.target, next.target))
        }) else {
            return false;
        };
        let next = self.store(rest[at]).expect("found as a store");
        // Everything that runs between the two writes: the statements between,
        // and the second store but for its write.
        let mut between: IndexSet<NodeRef> = IndexSet::default();
        for &s in &rest[..=at] {
            self.body.for_each_node_under(NodeRef::Stmt(s), |n| {
                between.insert(n);
            });
            between.insert(NodeRef::Stmt(s));
        }
        between.swap_remove(&NodeRef::Expr(next.target));
        between.swap_remove(&NodeRef::Expr(next.assign));
        !self.observes(store, &between, &rest[..=at])
    }

    /// Whether anything in `between` (the nodes under `stmts`) may read the
    /// field `store` writes, rebind its root, put a new object on its chain,
    /// or leave the block.
    fn observes(&self, store: &Store, between: &IndexSet<NodeRef>, stmts: &[StmtId]) -> bool {
        let tt: &TypeTable = self.effects.type_table;
        for &s in stmts {
            let effects = ModRef::of_stmt(self.body, s);
            if effects.control == Control::NonLocal || effects.local_writes.contains(&store.root) {
                return true;
            }
        }
        let (_, path) = field_path(self.body, store.target).expect("a store's target is a chain");
        let (holder, field) = path[0];
        let key = tt
            .heap_object_key(holder)
            .expect("a field's holder is a heap object");
        let at = |site: NodeRef| between.contains(&site);
        if self
            .frame
            .accessed_besides(false, at, (key, field), store.root, |_| false)
            || self
                .frame
                .place_replaced(self.effects, self.body, store.root, &path[1..], at)
        {
            return true;
        }
        between.iter().any(|&node| {
            let NodeRef::Expr(e) = node else {
                return false;
            };
            matches!(
                self.body.exprs[e].kind,
                ExprKind::Call { .. } | ExprKind::IndirectCall { .. } | ExprKind::CmRawCall { .. }
            ) && self
                .frame
                .call_may(self.effects, self.body, e, Effect::Read, key, store.root)
        })
    }
}

/// Whether two field chains over locals name one place: the same root and the
/// same field taken at each step.
fn same_place(body: &Body, a: ExprId, b: ExprId) -> bool {
    match (&body.exprs[a].kind, &body.exprs[b].kind) {
        (ExprKind::Local { index: x, .. }, ExprKind::Local { index: y, .. }) => x == y,
        (
            ExprKind::FieldAccess {
                expr: Operand::Expr(x),
                field_index: f,
                ..
            },
            ExprKind::FieldAccess {
                expr: Operand::Expr(y),
                field_index: g,
                ..
            },
        ) => f == g && same_place(body, *x, *y),
        _ => false,
    }
}

/// Drop the write of each store in `stmts`, keeping its value where it ran.
fn elide(body: &mut Body, stmts: &[StmtId]) {
    for &stmt in stmts {
        let StmtKind::Expr(Operand::Expr(assign)) = body.stmts[stmt].kind else {
            unreachable!("an overwritten store is an assignment statement");
        };
        let ExprKind::Assign { value, .. } = body.exprs[assign].kind else {
            unreachable!("an overwritten store is an assignment statement");
        };
        body.stmts[stmt].kind = StmtKind::Expr(value);
    }
}
