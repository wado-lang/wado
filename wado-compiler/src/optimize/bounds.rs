//! Bounds a body establishes on its own, without a value graph: the range of an
//! integer operand, the length of a GC array, and which loops count up to a
//! constant. [`FnEffect`](super::mod_ref::FnEffect) reads them to clear the trap
//! of a builtin whose trap conditions all hold, and the divergence of a
//! loop that runs out.

use crate::builtin_facts::{Trap, TrapCheck};
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, NirUnaryOp};
use crate::nir_arena::{Body, ExprId, ExprKind, NodeRef, Operand, PatKind, StmtId, StmtKind};
use crate::optimize::arena_query::{BodyView, local_written_by, operand_local, storage_root};
use crate::optimize::value_range::{Binding, RangeEnv, counted_loop, range_at};
use crate::tir::{BuiltinDeclaration, ResolvedType};
use crate::type_table::TypeTable;

/// The builtin calls in one body whose every trap condition holds, each
/// with the callee its checks were proven against.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Proofs(IndexMap<ExprId, FuncId>);

impl Proofs {
    /// Whether the call `id`, to `func_id`, cannot trap. A call since pointed
    /// at another callee is no longer the call that was proven.
    pub fn holds(&self, id: ExprId, func_id: FuncId) -> bool {
        self.0.get(&id) == Some(&func_id)
    }
}

impl FromIterator<(ExprId, FuncId)> for Proofs {
    fn from_iter<I: IntoIterator<Item = (ExprId, FuncId)>>(proofs: I) -> Self {
        Self(proofs.into_iter().collect())
    }
}

/// What [`analyze`] proves about one body.
#[derive(Debug, Default)]
pub(super) struct Bounds {
    /// Builtin calls that cannot trap.
    pub proofs: Proofs,
    /// `Loop` statements that count a local up to a constant, so they end.
    pub counted: IndexSet<StmtId>,
    /// Some store reaches heap memory this body did not allocate itself.
    pub writes_shared_heap: bool,
}

/// Bind-chain depth cap: exceeding it forgoes a proof, never makes a wrong one.
const MAX_DEPTH: u32 = 16;

pub(super) fn analyze<'b>(
    body: &Body,
    types: &TypeTable,
    builtin: impl Fn(FuncId) -> Option<&'b BuiltinDeclaration>,
) -> Bounds {
    let mut scan = Scan::new(body, types, builtin);
    let nodes = scan.index();
    for node in nodes {
        match node {
            NodeRef::Expr(e) => {
                scan.check_call(e);
                scan.out.writes_shared_heap |= scan.stores_to_shared(e);
            }
            NodeRef::Stmt(s) => {
                if counted_loop(&mut scan, s).is_some_and(|c| c.ends) {
                    scan.out.counted.insert(s);
                }
            }
            NodeRef::Block(_) | NodeRef::Pat(_) => {}
        }
    }
    scan.out
}

/// Whether `body` has a loop and every one is [counted](counted_loop) from a
/// constant, so each runs a count fixed at compile time.
pub(super) fn loops_run_fixed_counts(body: &Body, types: &TypeTable) -> bool {
    let mut scan = Scan::new(body, types, |_| None);
    let loops: Vec<StmtId> = scan
        .index()
        .into_iter()
        .filter_map(|node| match node {
            NodeRef::Stmt(s) if matches!(body.stmts[s].kind, StmtKind::Loop { .. }) => Some(s),
            NodeRef::Stmt(_) | NodeRef::Expr(_) | NodeRef::Block(_) | NodeRef::Pat(_) => None,
        })
        .collect();
    !loops.is_empty()
        && loops
            .into_iter()
            .all(|s| counted_loop(&mut scan, s).is_some_and(|c| c.ends && c.fixed_entry))
}

struct Scan<'a, F> {
    body: &'a Body,
    types: &'a TypeTable,
    builtin: F,
    /// Every `let` of each local.
    lets: IndexMap<u32, Vec<(StmtId, Option<Operand>)>>,
    /// Every other write of each local: an assignment, a `&mut` escape, a
    /// pattern binding, or a receiver call.
    writes: IndexMap<u32, u32>,
    parents: IndexMap<NodeRef, NodeRef>,
    out: Bounds,
}

impl<F> BodyView for Scan<'_, F> {
    fn body(&self) -> &Body {
        self.body
    }

    fn types(&self) -> &TypeTable {
        self.types
    }
}

impl<F> RangeEnv for Scan<'_, F> {
    fn parent(&self, node: NodeRef) -> Option<NodeRef> {
        self.parents.get(&node).copied()
    }

    fn binding(&mut self, local: u32) -> Binding {
        let lets = self.lets.get(&local).map_or(&[][..], Vec::as_slice);
        match (lets, self.writes.get(&local).copied().unwrap_or(0)) {
            (&[(def, value)], 0) => Binding::Fixed {
                def: Some(def),
                value,
            },
            // A pattern binding counts as a write, so this is a parameter.
            (&[], 0) => Binding::Fixed {
                def: None,
                value: None,
            },
            (&[(def, Some(entry))], 1) => Binding::SteppedOnce { def, entry },
            _ => Binding::Other,
        }
    }

    fn select(&self) -> Option<FuncId> {
        None
    }
}

impl<'a, 'b, F: Fn(FuncId) -> Option<&'b BuiltinDeclaration>> Scan<'a, F> {
    fn new(body: &'a Body, types: &'a TypeTable, builtin: F) -> Self {
        Self {
            body,
            types,
            builtin,
            lets: IndexMap::default(),
            writes: IndexMap::default(),
            parents: IndexMap::default(),
            out: Bounds::default(),
        }
    }

    /// Index the writes and the parent of each node, and return every
    /// reachable node, each before its children.
    fn index(&mut self) -> Vec<NodeRef> {
        self.count_writes();
        let mut nodes = Vec::new();
        let mut stack = vec![NodeRef::Block(self.body.root())];
        while let Some(node) = stack.pop() {
            nodes.push(node);
            self.body.for_each_child(node, |c| {
                self.parents.insert(c, node);
                stack.push(c);
            });
        }
        nodes
    }

    fn count_writes(&mut self) {
        let body = self.body;
        // A builtin checking an array's bounds does not rebind that array, so
        // its `&mut` writes elements and leaves every length read here intact.
        // The walk reaches a call before its arguments, so one pass suffices.
        let mut element_writes: IndexSet<ExprId> = IndexSet::default();
        let mut written = Vec::new();
        body.for_each_reachable_node(|n| match n {
            NodeRef::Stmt(s) => {
                if let StmtKind::Let {
                    local_index, value, ..
                } = &body.stmts[s].kind
                {
                    self.lets.entry(*local_index).or_default().push((s, *value));
                }
            }
            NodeRef::Pat(p) => {
                if let PatKind::Binding { local_index, .. } = &body.pats[p].kind {
                    written.push(*local_index);
                }
            }
            NodeRef::Expr(e) => {
                if let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind
                    && let Some(builtin) = (self.builtin)(*func_id)
                {
                    for &pos in &builtin.ranged_params {
                        if let Some(Operand::Expr(arr)) = args.get(pos).map(|a| a.expr) {
                            element_writes.insert(arr);
                        }
                    }
                }
                if element_writes.contains(&e) {
                    return;
                }
                if let Some(root) = local_written_by(body, n) {
                    written.push(root);
                }
                // A receiver call may rebind what it is handed with no `&mut`
                // node to say so.
                if let ExprKind::Call { args, .. } = &body.exprs[e].kind
                    && let Some(Operand::Expr(recv)) = args.receiver().map(|a| a.expr)
                    && let Some(root) = storage_root(body, recv)
                {
                    written.push(root);
                }
            }
            NodeRef::Block(_) => {}
        });
        for local in written {
            *self.writes.entry(local).or_default() += 1;
        }
    }

    fn writes_of(&self, local: u32) -> u32 {
        self.writes.get(&local).copied().unwrap_or(0)
    }

    /// The one `let` of a local nothing else writes.
    fn sole_let(&self, local: u32) -> Option<Operand> {
        match self.lets.get(&local).map(Vec::as_slice) {
            Some(&[(_, Some(value))]) if self.writes_of(local) == 0 => Some(value),
            _ => None,
        }
    }

    fn check_call(&mut self, e: ExprId) {
        let body = self.body;
        let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
            return;
        };
        let Some(builtin) = (self.builtin)(*func_id) else {
            return;
        };
        // A call to a `!` declaration traps whatever its conditions say.
        let (Some(Trap::Only(checks)), false) = (builtin.facts.trap(), builtin.never_returns)
        else {
            return;
        };
        let args: Vec<Operand> = args.iter().map(|a| a.expr).collect();
        if checks
            .iter()
            .all(|check| self.check_holds(check, &args, NodeRef::Expr(e)))
        {
            self.out.proofs.0.insert(e, *func_id);
        }
    }

    /// Whether `check` holds of the call `at` with the arguments `args`.
    fn check_holds(&mut self, check: &TrapCheck<usize>, args: &[Operand], at: NodeRef) -> bool {
        let mut nonneg = |pos: Option<usize>, absent: i128| match pos {
            Some(pos) => range_at(self, args[pos], at)
                .filter(|r| r.0 >= 0)
                .map(|r| r.1),
            None => Some(absent),
        };
        match *check {
            TrapCheck::Negative(pos) => nonneg(Some(pos), 0).is_some(),
            TrapCheck::Outside {
                array,
                at: start,
                count,
            } => {
                let (start, count) = (nonneg(start, 0), nonneg(count, 1));
                matches!(
                    (self.array_len(args[array], 0), start, count),
                    (Some(l), Some(start), Some(n)) if start + n <= l
                )
            }
            TrapCheck::Unset(array) => self.elements_never_unset(args[array]),
        }
    }

    /// Whether every slot of the array `op` holds a value: a primitive element
    /// is a Wasm value type, while any other is stored nullable.
    fn elements_never_unset(&self, op: Operand) -> bool {
        let array = self.types.peel_spelled_refs(self.body.operand_type(op));
        let Some(ResolvedType::BuiltinArray(element)) = self.types.get_pruned(array) else {
            panic!("`#[side_effect(unset = ...)]` names a parameter that is not an `Array<T>`");
        };
        self.types.is_primitive_like(*element)
    }

    /// Whether `e` stores into an object this body did not allocate: through a
    /// projection an assignment names, or through a builtin's `&mut` argument.
    fn stores_to_shared(&self, e: ExprId) -> bool {
        match &self.body.exprs[e].kind {
            ExprKind::Assign { target, .. } => match &self.body.exprs[*target].kind {
                ExprKind::Local { .. } | ExprKind::GlobalVarGet { .. } => false,
                ExprKind::FieldAccess { expr, .. }
                | ExprKind::Index { expr, .. }
                | ExprKind::VariantPayload { expr, .. } => !self.fresh(*expr, 0),
                _ => true,
            },
            ExprKind::Call { func_id, args, .. } => (self.builtin)(*func_id).is_some_and(|b| {
                b.mut_params
                    .iter()
                    .any(|&pos| !self.fresh(args[pos].expr, 0))
            }),
            _ => false,
        }
    }

    /// Whether `op` names an object this body allocated, reached only through
    /// bindings nothing rebinds, so no caller can hold it.
    fn fresh(&self, op: Operand, depth: u32) -> bool {
        if depth > MAX_DEPTH {
            return false;
        }
        if let Some(local) = operand_local(self.body, op) {
            return self
                .sole_let(local)
                .is_some_and(|v| self.fresh(v, depth + 1));
        }
        let Operand::Expr(e) = op else {
            return false;
        };
        match &self.body.exprs[e].kind {
            ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                expr,
            } => self.fresh(*expr, depth + 1),
            ExprKind::Call { func_id, .. } => {
                (self.builtin)(*func_id).is_some_and(BuiltinDeclaration::allocates)
            }
            ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
            | ExprKind::PackedArray(_)
            | ExprKind::VariantConstruct { .. } => true,
            ExprKind::FieldAccess { .. } => self
                .literal_field(e)
                .is_some_and(|v| self.fresh(v, depth + 1)),
            _ => false,
        }
    }

    /// The value a struct literal bound to a local nothing rebinds gave the
    /// field `field_access` reads.
    fn literal_field(&self, field_access: ExprId) -> Option<Operand> {
        let ExprKind::FieldAccess {
            expr: receiver,
            field_index,
            ..
        } = &self.body.exprs[field_access].kind
        else {
            return None;
        };
        let Operand::Expr(literal) = self.sole_let(operand_local(self.body, *receiver)?)? else {
            return None;
        };
        let ExprKind::StructLiteral { fields, .. } = &self.body.exprs[literal].kind else {
            return None;
        };
        fields
            .iter()
            .find(|f| f.field_index == *field_index)
            .map(|f| f.value)
    }

    /// A lower bound on the length of the GC array `op` names.
    fn array_len(&mut self, op: Operand, depth: u32) -> Option<i128> {
        if depth > MAX_DEPTH {
            return None;
        }
        if let Some(local) = operand_local(self.body, op) {
            return self.array_len(self.sole_let(local)?, depth + 1);
        }
        let Operand::Expr(e) = op else {
            return None;
        };
        match &self.body.exprs[e].kind {
            ExprKind::Unary {
                op: NirUnaryOp::Ref | NirUnaryOp::MutRef,
                expr,
            } => self.array_len(*expr, depth + 1),
            ExprKind::Call { func_id, args, .. } => {
                let pos = (self.builtin)(*func_id)?.facts.len?;
                let (lo, _) = range_at(self, args[pos].expr, NodeRef::Expr(e))?;
                (lo >= 0).then_some(lo)
            }
            ExprKind::ArrayLiteral { elements } => i128::try_from(elements.len()).ok(),
            ExprKind::PackedArray(bytes) => i128::try_from(bytes.len()).ok(),
            ExprKind::FieldAccess { .. } => self.array_len(self.literal_field(e)?, depth + 1),
            _ => None,
        }
    }
}
