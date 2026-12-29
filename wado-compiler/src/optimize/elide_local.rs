//! Write-only local elimination for Wado NIR: a `let x = expr;` whose `x`
//! nothing but its own updates reads, and which is neither address-taken nor
//! escaped, loses its binding — the whole statement
//! when `expr` is pure, else a bare `Expr(expr)`. A store `x = expr;` no later
//! read observes goes the same way. The NIR analog of
//! `wir_optimize/elide_local.rs`; running here exposes the freshly dead
//! expressions to the rest of the fixed-point loop, which the WIR pass cannot.

use crate::hashmap::{IndexMap, IndexSet};
use crate::nir_arena::{BlockId, ExprId, ExprKind, NodeRef, Operand, StmtId, StmtKind};
use crate::nir_engine::{Engine, Rule};

use crate::optimize::arena_query::{ancestors, def_dominates, is_loop};
use crate::optimize::dce::deletable_value;
use crate::optimize::mod_ref::CallFacts;

/// What to do with a statement that binds / assigns a write-only local.
enum Action {
    /// Keep the statement unchanged.
    Keep,
    /// Drop the statement entirely (its value is pure).
    Drop,
    /// Replace the statement with `Expr(value)` so the side effect still runs.
    Demote(ExprId),
}

pub(super) struct ElideRule<'a> {
    /// What this body's calls may do, so a dead binding whose value is a call
    /// can still go: the structural purity predicate refuses every call on
    /// sight, while a summary can prove one has no effect and cannot trap.
    calls: CallFacts<'a>,
}

impl<'a> ElideRule<'a> {
    /// Build the rule for one function. A live read comes from the engine's use
    /// index, so `address_taken_locals` — stale after `inline` / `ref_elim` — is
    /// deliberately not consulted.
    pub(super) fn new(calls: CallFacts<'a>) -> Self {
        Self { calls }
    }
}

impl Rule for ElideRule<'_> {
    fn apply_block(&self, engine: &mut Engine, id: BlockId) -> bool {
        let stmts = engine.body.blocks[id].stmts.clone();
        let mut new_stmts = Vec::with_capacity(stmts.len());
        let mut changed = false;
        let mut elided: Vec<u32> = Vec::new();
        let len = stmts.len();
        // Nothing this loop does moves a mention until `set_block_stmts`, so one
        // answer per local serves every statement binding it, which keeps a
        // local with k self-updates from costing k² checks.
        let mut kept = Kept {
            rule: self,
            known: IndexMap::default(),
        };
        for (i, stmt) in stmts.into_iter().enumerate() {
            let is_tail = i + 1 == len;
            // A dead store leaves its local bound and read.
            let unbound = bound_local(engine, stmt).filter(|&local| !kept.get(engine, local));
            match classify(engine, stmt, is_tail, &mut kept) {
                Action::Keep => new_stmts.push(stmt),
                Action::Drop => {
                    elided.extend(unbound);
                    changed = true;
                }
                Action::Demote(value) => {
                    elided.extend(unbound);
                    let span = engine.body.stmts[stmt].span;
                    new_stmts.push(engine.alloc_stmt(StmtKind::Expr(value.into()), span));
                    changed = true;
                }
            }
        }
        if changed {
            engine.set_block_stmts(id, new_stmts);
        }
        // A self-update in a nested block, already visited, still reads a local
        // whose binding just went; revisiting its block drops it too.
        for &local in &elided {
            let blocks: Vec<NodeRef> = engine
                .local_reads(local)
                .filter_map(|read| {
                    ancestors(engine, NodeRef::Expr(read)).find(|n| matches!(n, NodeRef::Block(_)))
                })
                .collect();
            for block in blocks {
                engine.enqueue(block);
            }
        }
        // The session end audits these; checking here would walk the whole body
        // per block. See `Engine::note_elided_local`.
        for local in elided {
            engine.note_elided_local(local);
        }
        changed
    }
}

/// The local a statement binds or assigns, which elision leaves without a
/// definition.
fn bound_local(engine: &Engine, stmt: StmtId) -> Option<u32> {
    match &engine.body.stmts[stmt].kind {
        StmtKind::Let { local_index, .. } => Some(*local_index),
        StmtKind::Expr(Operand::Expr(e)) => match &engine.body.exprs[*e].kind {
            ExprKind::Assign { target, .. } => match &engine.body.exprs[*target].kind {
                ExprKind::Local { index, .. } => Some(*index),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// Classify a statement for write-only-local elimination: an unread
/// `let x = value`, or a bare `x = value` (assign at statement position) where
/// `x` is unread or the store is dead, is dropped when `value` is pure,
/// otherwise demoted to `Expr(value)`.
fn classify(engine: &mut Engine, stmt: StmtId, is_tail: bool, kept: &mut Kept) -> Action {
    let rule = kept.rule;
    match &engine.body.stmts[stmt].kind {
        StmtKind::Let {
            local_index, value, ..
        } => {
            let (idx, value) = (*local_index, *value);
            if kept.get(engine, idx) {
                Action::Keep
            } else if value.is_none_or(|value| deletable(engine, value, rule)) {
                Action::Drop
            } else {
                // Effectful or trap-capable. A skeleton expr demotes to a bare
                // `Expr(value)`, which still runs it; a promoted value has no
                // `ExprId` to demote to, so its binding is what runs it.
                value
                    .and_then(Operand::as_expr)
                    .map_or(Action::Keep, Action::Demote)
            }
        }
        StmtKind::Expr(operand @ Operand::Value(_)) => {
            if !is_tail && deletable(engine, *operand, rule) {
                return Action::Drop;
            }
            Action::Keep
        }
        StmtKind::Expr(Operand::Expr(e)) => {
            let assign = match &engine.body.exprs[*e].kind {
                ExprKind::Assign { target, value } => Some((*target, *value)),
                _ => None,
            };
            // Not in tail position — a block's tail `Expr` is its value.
            if assign.is_none() && !is_tail && deletable(engine, Operand::Expr(*e), rule) {
                return Action::Drop;
            }
            // `x = value;` where `x` is unread catches the SROA /
            // variant-lowering shadow-temp pattern: a pass introduces a local,
            // writes to it via Assign, then a downstream pass folds away the
            // only read site. The matching `let x;` declaration falls out once
            // every write to `x` is gone.
            if let Some((target, value)) = assign
                && let ExprKind::Local { index, .. } = &engine.body.exprs[target].kind
            {
                let index = *index;
                if !kept.get(engine, index) || is_dead_store(engine, stmt, index) {
                    return if deletable(engine, value, rule) {
                        Action::Drop
                    } else {
                        // Effectful or trap-capable; see the `Let` arm above for
                        // why a promoted value is kept rather than demoted.
                        value.as_expr().map_or(Action::Keep, Action::Demote)
                    };
                }
            }
            Action::Keep
        }
        _ => Action::Keep,
    }
}

/// Whether the value of a dead binding may go with it: no observable effect and
/// no trap, since a trap is observable too. [`super::dce::deletable_value`]
/// answers a call by its summary: that is what lets a dead call to a pure helper
/// leave rather than linger as a `drop(f(x))`.
fn deletable(engine: &Engine, value: Operand, rule: &ElideRule) -> bool {
    deletable_value(engine.body, value, engine.type_table(), rule.calls)
}

/// Which locals one block's statements keep, asked once each.
struct Kept<'r, 'a> {
    rule: &'r ElideRule<'a>,
    known: IndexMap<u32, bool>,
}

impl Kept<'_, '_> {
    /// A local is kept (not elidable) when something other than its own
    /// updates reads it. One read only to compute its next value (`n = n + 1`)
    /// keeps nothing alive, and counting it would free one store per round, the
    /// last.
    fn get(&mut self, engine: &Engine, local: u32) -> bool {
        let rule = self.rule;
        *self.known.entry(local).or_insert_with(|| {
            engine.reads_promoted_local(local)
                || engine.local_reads(local).any(|mention| {
                    !engine.is_assign_target(mention)
                        && !feeds_own_store(engine, mention, local, rule)
                })
        })
    }
}

/// Whether `read` sits in the deletable value of a statement-level store to
/// `local`, which goes with that store.
fn feeds_own_store(engine: &Engine, read: ExprId, local: u32, rule: &ElideRule) -> bool {
    let Some(NodeRef::Stmt(stmt)) =
        ancestors(engine, NodeRef::Expr(read)).find(|n| !matches!(n, NodeRef::Expr(_)))
    else {
        return false;
    };
    let StmtKind::Expr(Operand::Expr(e)) = engine.body.stmts[stmt].kind else {
        return false;
    };
    let ExprKind::Assign { target, value } = engine.body.exprs[e].kind else {
        return false;
    };
    matches!(engine.body.exprs[target].kind, ExprKind::Local { index, .. } if index == local)
        && deletable(engine, value, rule)
}

/// Whether no read of `local` can observe what `store` writes into it. A move
/// leaves its marker this way, and once the local's drop folds the marker is
/// what keeps the local from being bound once.
///
/// A read is ordered against the store by where it sits: one after it in
/// evaluation order follows it, and so does one before it inside a loop
/// enclosing both, unless the local's own `let` re-binds it on the way there.
/// A read in a later sibling branch is taken to follow, which keeps a store the
/// branch never reaches.
fn is_dead_store(engine: &mut Engine, store: StmtId, local: u32) -> bool {
    if engine.reads_promoted_local(local) || engine.body_address_taken().contains(&local) {
        return false;
    }
    // A `let` without a value writes nothing, so a store before it reaches a
    // read after it.
    let def = engine.local_def(local).filter(|&def| {
        matches!(
            engine.body.stmts[def].kind,
            StmtKind::Let { value: Some(_), .. } | StmtKind::LetDestructure { .. }
        )
    });
    let store_chain: IndexSet<NodeRef> = ancestors(engine, NodeRef::Stmt(store)).collect();
    assert_eq!(
        store_chain.last(),
        Some(&NodeRef::Block(engine.body.root())),
        "the store is reachable"
    );
    !engine.local_reads(local).any(|mention| {
        !engine.is_assign_target(mention) && read_follows(engine, &store_chain, mention, def)
    })
}

/// Whether `read` may run after the statement heading `store_chain`, the
/// store's ancestors innermost first. The read climbs only until it meets that
/// chain, and one that never does is detached: the use index keeps such a node,
/// and it never runs.
fn read_follows(
    engine: &Engine,
    store_chain: &IndexSet<NodeRef>,
    read: ExprId,
    def: Option<StmtId>,
) -> bool {
    let mut read_stmt = None;
    let mut read_branch = NodeRef::Expr(read);
    let mut node = read_branch;
    let common = loop {
        if let Some(at) = store_chain.get_index_of(&node) {
            break at;
        }
        if read_stmt.is_none()
            && let NodeRef::Stmt(s) = node
        {
            read_stmt = Some(s);
        }
        read_branch = node;
        let Some(parent) = engine.parent_of(node) else {
            return false;
        };
        node = parent;
    };
<<<<<<< HEAD
    // The store's own value runs before it writes, so only a later pass of a
    // loop reads what it wrote.
||||||| 5fe81bc7a81
    // The store's own value runs before it writes.
    if common == 0 {
        return false;
    }
    let mut store_seen = false;
    let mut read_after = false;
    engine.body.for_each_child(store_chain[common], |c| {
        store_seen |= c == store_chain[common - 1];
        read_after |= c == read_branch && store_seen;
    });
    if read_after {
        return true;
=======
    // The store's own value runs before it writes, so what follows the store
    // there is the next run of a loop around both.
>>>>>>> origin/main
    if common > 0 {
        let mut store_seen = false;
        let mut read_after = false;
        engine.body.for_each_child(store_chain[common], |c| {
            store_seen |= c == store_chain[common - 1];
            read_after |= c == read_branch && store_seen;
        });
        if read_after {
            return true;
        }
    }
    let shared = || store_chain.iter().skip(common).copied();
    let Some(innermost_loop) = shared().find(|&n| is_loop(engine.body, n)) else {
        return false;
    };
    let read_stmt = read_stmt
        .or_else(|| {
            shared().find_map(|n| match n {
                NodeRef::Stmt(s) => Some(s),
                _ => None,
            })
        })
        .expect("a read sits in a statement");
    // Re-bound on every path from the top of that loop to the read.
    !def.is_some_and(|def| {
        ancestors(engine, NodeRef::Stmt(def)).any(|n| n == innermost_loop)
            && def_dominates(engine, def, read_stmt)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nir_arena::Tracked;

    use cranelift_entity::EntityRef;

    use crate::call_args::CallArgs;
    use crate::nir::{FuncId, NirLocal};
    use crate::nir_arena::{BlockNode, Body, ExprNode, StmtNode};
    use crate::nir_engine::{EngineBuffers, TEST_TYPES};
    use crate::optimize::bounds::Proofs;
    use crate::optimize::mod_ref::FnEffect;
    use crate::token::Span;
    use crate::type_table::TypeTable;

    /// `let x = 1;` at the root, with a promoted `Opaque(Local x)` interned in
    /// the pool. `extra_read` decides whether a statement still carries that
    /// value as an operand — i.e. whether the read is reachable or stale
    /// residue of a fold.
    fn body_with_promoted_read(extra_read: bool) -> (Body, Tracked<Vec<NirLocal>>) {
        let mut body = Body::empty();
        let one = body.values.int_typed(1, TypeTable::I32);
        let read = body.values.canonical_local(0, TypeTable::I32);
        let binding = body.stmts.push(StmtNode {
            kind: StmtKind::Let {
                name: "x".to_string(),
                local_index: 0,
                is_mut: false,
                type_id: TypeTable::I32,
                value: Some(Operand::Value(one)),
                skip_value_copy: false,
            },
            span: Span::default(),
        });
        let mut stmts = vec![binding];
        if extra_read {
            stmts.push(body.stmts.push(StmtNode {
                kind: StmtKind::Expr(Operand::Value(read)),
                span: Span::default(),
            }));
        }
        body.push_root(BlockNode {
            stmts,
            span: Span::default(),
        });
        let locals = Tracked::new(vec![NirLocal {
            name: "x".to_string(),
            type_id: TypeTable::I32,
            is_mut: false,
        }]);
        (body, locals)
    }

    fn run_elide(body: &mut Body, locals: &mut Tracked<Vec<NirLocal>>) {
        let proofs = Proofs::default();
        // No callees in these bodies, so the summaries are unused.
        let calls = CallFacts {
            effects: &[],
            proofs: &proofs,
        };
        let rule = ElideRule::new(calls);
        let mut buffers = EngineBuffers::default();
        let mut engine = Engine::new(body, &mut buffers, locals, &[], &TEST_TYPES);
        engine.run(&[&rule]);
    }

    /// `let x = f();` where `f`, function 0, may trap by its summary. The call
    /// carries a proof made against `proven_callee`, if any. Answers the
    /// root's statements.
    fn elide_binding_of_trapping_call(proven_callee: Option<usize>) -> Vec<StmtKind> {
        let mut body = Body::empty();
        let call = body.exprs.push(ExprNode {
            kind: ExprKind::call(FuncId::new(0), vec![], CallArgs::free(vec![])),
            type_id: TypeTable::I32,
            span: Span::default(),
        });
        let binding = body.stmts.push(StmtNode {
            kind: StmtKind::Let {
                name: "x".to_string(),
                local_index: 0,
                is_mut: false,
                type_id: TypeTable::I32,
                value: Some(Operand::Expr(call)),
                skip_value_copy: false,
            },
            span: Span::default(),
        });
        body.push_root(BlockNode {
            stmts: vec![binding],
            span: Span::default(),
        });
        let mut locals = Tracked::new(vec![NirLocal {
            name: "x".to_string(),
            type_id: TypeTable::I32,
            is_mut: false,
        }]);
        let effects = [FnEffect {
            may_trap: true,
            ..FnEffect::default()
        }];
        let proofs = Proofs::from_iter(proven_callee.map(|f| (call, FuncId::new(f))));
        let calls = CallFacts {
            effects: &effects,
            proofs: &proofs,
        };
        let rule = ElideRule::new(calls);
        let mut buffers = EngineBuffers::default();
        let mut engine = Engine::new(&mut body, &mut buffers, &mut locals, &[], &TEST_TYPES);
        engine.run(&[&rule]);
        body.blocks[body.root()]
            .stmts
            .iter()
            .map(|s| body.stmts[*s].kind.clone())
            .collect()
    }

    #[test]
    fn drops_a_dead_call_whose_trap_checks_are_proven() {
        assert_eq!(elide_binding_of_trapping_call(Some(0)), []);
    }

    #[test]
    fn demotes_a_dead_call_that_may_trap() {
        for proven_callee in [None, Some(1)] {
            let stmts = elide_binding_of_trapping_call(proven_callee);
            assert!(
                matches!(stmts.as_slice(), [StmtKind::Expr(Operand::Expr(_))]),
                "a call proven against {proven_callee:?} still runs, for its trap: {stmts:?}"
            );
        }
    }

    #[test]
    fn elides_a_binding_whose_promoted_read_no_operand_carries() {
        let (mut body, mut locals) = body_with_promoted_read(false);
        run_elide(&mut body, &mut locals);
        assert!(
            body.blocks[body.root()].stmts.is_empty(),
            "the pool still names local 0, but no reachable operand reads it"
        );
    }

    /// A statement whose operand is a promoted value carries no binding, so the
    /// only thing keeping it alive is the statement itself.
    #[test]
    fn drops_a_promoted_value_standing_alone_as_a_statement() {
        let mut body = Body::empty();
        let dead = body.values.int_typed(1, TypeTable::I32);
        let tail = body.values.int_typed(2, TypeTable::I32);
        let stmts = [dead, tail]
            .map(|v| {
                body.stmts.push(StmtNode {
                    kind: StmtKind::Expr(Operand::Value(v)),
                    span: Span::default(),
                })
            })
            .to_vec();
        body.push_root(BlockNode {
            stmts,
            span: Span::default(),
        });
        let mut locals = Tracked::new(Vec::new());
        run_elide(&mut body, &mut locals);
        assert_eq!(
            body.blocks[body.root()].stmts.len(),
            1,
            "only the tail statement, which is the block's value, should remain"
        );
    }

    #[test]
    fn keeps_a_binding_read_through_a_reachable_promoted_operand() {
        let (mut body, mut locals) = body_with_promoted_read(true);
        run_elide(&mut body, &mut locals);
        assert_eq!(
            body.blocks[body.root()].stmts.len(),
            2,
            "a read living in the value pool is still a read"
        );
    }
}
