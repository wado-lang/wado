//! The compile-time frame: running a body rather than reading it. Each statement
//! is performed exactly once, in order, over values the engine itself built —
//! which is what separates the frame from the re-entrant lattice projection, so
//! a write belongs here and nowhere else. Anything the frame cannot carry out
//! abandons the evaluation rather than stepping past an unperformed write.

use crate::const_eval::Value;
use crate::hashmap::IndexSet;
use crate::nir::NirUnaryOp;
use crate::nir_arena::{
    BlockId, Body, ExprId, ExprKind, ExprNode, NodeRef, Operand, PatKind, StmtId, StmtKind,
    StmtNode,
};
use crate::nir_visitor::NirRefVisitor;
use crate::tir::ResolvedType;
use crate::type_table::TypeTable;

use super::callee::{CallSite, Callee, CalleeKey};
use super::place::{
    is_array_place, named_local, place_aliased_by_another, place_of, places_overlap,
    referenced_place_operand, write_root_local,
};
use super::region::{RegionNeeds, block_shape, region_needs, region_shape, value_block_shape};
use super::rewrite::{Dropped, is_discardable_operand, read_outside};
use super::trackability::{Trackability, leading_call};
use super::{CallRun, CtfeBuiltin, FrameState, Interpreter, Lattice};
use crate::{compiler_trace, niri};

impl FrameState {
    /// A store replaced the value at `(root, path)`: an array alias over it, or
    /// over anything inside it, no longer names what its local holds.
    pub(super) fn replace_place(&mut self, root: u32, path: &[u32]) {
        for (index, (alias_root, alias_path)) in &self.array_aliases {
            if *alias_root == root && alias_path.starts_with(path) {
                self.place_aliases.swap_remove(index);
            }
        }
    }

    /// End the pairs of every place `left` names, which no longer holds the
    /// handle it shared. The places such a pair linked through it still share
    /// one, so they are paired with each other.
    pub(super) fn retire_twins(&mut self, left: impl Fn(u32, &[u32]) -> bool) {
        let gone = |(root, path): &(u32, Vec<u32>)| left(*root, path);
        let (cut, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.handle_twins)
            .into_iter()
            .partition(|twins| twins.iter().any(gone));
        self.handle_twins = kept;
        let mut sharing: Vec<IndexSet<(u32, Vec<u32>)>> = Vec::new();
        for twins in cut {
            let mut joined: IndexSet<(u32, Vec<u32>)> = twins.into_iter().collect();
            let linked: Vec<usize> = (0..sharing.len())
                .filter(|&i| joined.iter().any(|place| sharing[i].contains(place)))
                .collect();
            for i in linked.into_iter().rev() {
                joined.extend(sharing.swap_remove(i));
            }
            sharing.push(joined);
        }
        for places in sharing {
            let mut survivors = places.into_iter().filter(|place| !gone(place));
            if let Some(first) = survivors.next() {
                for place in survivors {
                    self.handle_twins.push([first.clone(), place]);
                }
            }
        }
    }

    /// Whether `index` takes part in a live place alias, as the alias handle
    /// or as the place it names. Either role makes a value snapshot of the
    /// local unsound to hand out.
    fn alias_involves(&self, index: u32) -> bool {
        self.place_aliases.contains_key(&index)
            || self.place_aliases.values().any(|(root, _)| *root == index)
            || self
                .place_fields
                .iter()
                .any(|((holder, _), (root, _))| *holder == index || *root == index)
    }

    /// Whether the value at `(root, path)` is a place field's placeholder or
    /// encloses one, which no read may hand out.
    pub(super) fn holds_place_field(&self, root: u32, path: &[u32]) -> bool {
        self.place_fields
            .keys()
            .any(|(holder, field)| *holder == root && field.starts_with(path))
    }

    /// `(root, path)` re-rooted through each place field it reaches into.
    fn resolve_place_fields(&self, mut root: u32, mut path: Vec<u32>) -> (u32, Vec<u32>) {
        while let Some(((_, field), (target, target_path))) = self
            .place_fields
            .iter()
            .find(|((holder, field), _)| *holder == root && path.starts_with(field))
        {
            let mut full = target_path.clone();
            full.extend_from_slice(&path[field.len()..]);
            (root, path) = (*target, full);
        }
        (root, path)
    }

    /// Whether a value snapshot of `index` can outlive every write to it:
    /// nothing writes the storage it names or is, and no alias renames it here.
    fn place_is_settled(&self, index: u32) -> bool {
        (self.const_views.contains(index) || self.unwritten.contains(index))
            && !self.alias_involves(index)
    }

    /// The state a call's body runs under: what `body` lets a frame track, with
    /// the parameters already bound. A parameter the body can reach through
    /// another handle binds nothing, so a stale constant cannot outlive the
    /// write. Nothing keyed by the caller's local or expression ids carries
    /// over.
    fn for_call(track: Trackability, params: impl IntoIterator<Item = (u32, Value)>) -> Self {
        let mut state = Self {
            aggregate_locals: track.aggregate_locals,
            unshared_locals: track.unshared,
            reassigned: track.reassigned,
            const_views: track.const_views,
            unwritten: track.unwritten,
            ..Self::default()
        };
        for (index, value) in params {
            let lattice = if track.clobbered.contains(index) {
                Lattice::NonConst
            } else {
                Lattice::Const(value)
            };
            state.env.insert(index, lattice);
            state.seeded.insert(index);
        }
        state.ctfe_clobbered = track.clobbered;
        state
    }
}

/// A shared-object handle a bound value carries: the path to it inside the
/// value, and the place it was read from.
type HandleSource = (Vec<u32>, (u32, Vec<u32>));

/// How control left a statement sequence during compile-time execution.
///
/// `Break` is not loop-specific: a labeled block is the value-producing shape
/// a `break L: v` completes, and a loop catches only an unlabeled `break`.
enum Flow {
    /// Reached the end, carrying the value of the last statement that
    /// produced one.
    Fallthrough(Lattice),
    Return(Lattice),
    Break {
        label: Option<String>,
        value: Lattice,
    },
    Continue,
    /// The engine could not follow the program: abandon the evaluation so the
    /// original call survives.
    Bail,
}

fn is_selection(body: &Body, e: ExprId) -> bool {
    matches!(
        body.exprs[e].kind,
        ExprKind::Match { .. } | ExprKind::If { .. }
    )
}

/// The value `flow` leaves a value block with: its fallthrough, or what a
/// `break` carries to the block's own label. Anything else — a `return`, a
/// `continue`, a `break` past the block — is control, not a value, and is the
/// caller's to handle.
fn value_of_block_flow(flow: Flow, label: Option<&str>) -> Result<Lattice, Flow> {
    match flow {
        Flow::Fallthrough(value) => Ok(value),
        Flow::Break {
            label: Some(broke),
            value,
        } if label == Some(broke.as_str()) => Ok(value),
        other => Err(other),
    }
}

/// The loop-body nodes one iteration may rewrite, kept so the next iteration
/// starts from the same program. Reduction rewrites an expression toward the
/// value it took *this* time round — `acc + 1` becomes the literal `1` on the
/// first pass — so without restoring, later iterations read the first one's
/// results.
///
/// The locals the body binds are kept for the same reason: a statement reduces
/// the subtree it heads before running it, so a read below a `let` the
/// iteration has yet to reach would fold to the binding the previous one left.
struct LoopSnapshot {
    exprs: Vec<(ExprId, ExprNode)>,
    stmts: Vec<(StmtId, StmtNode)>,
    blocks: Vec<(BlockId, Vec<StmtId>)>,
    bound: Vec<u32>,
}

impl LoopSnapshot {
    fn capture(body: &Body, block: BlockId) -> Self {
        #[derive(Default)]
        struct Collect {
            exprs: Vec<ExprId>,
            stmts: Vec<StmtId>,
            blocks: Vec<BlockId>,
            bound: Vec<u32>,
        }
        impl NirRefVisitor for Collect {
            fn visit_node(&mut self, body: &Body, node: NodeRef) {
                match node {
                    NodeRef::Expr(e) => self.exprs.push(e),
                    NodeRef::Stmt(s) => {
                        if let StmtKind::Let { local_index, .. } = &body.stmts[s].kind {
                            self.bound.push(*local_index);
                        }
                        self.stmts.push(s);
                    }
                    NodeRef::Block(b) => self.blocks.push(b),
                    NodeRef::Pat(p) => {
                        if let PatKind::Binding { local_index, .. } = &body.pats[p].kind {
                            self.bound.push(*local_index);
                        }
                    }
                }
                self.walk_node(body, node);
            }
        }
        let mut collect = Collect::default();
        collect.visit_node(body, NodeRef::Block(block));
        Self {
            exprs: collect
                .exprs
                .into_iter()
                .map(|e| (e, body.exprs[e].clone()))
                .collect(),
            stmts: collect
                .stmts
                .into_iter()
                .map(|s| (s, body.stmts[s].clone()))
                .collect(),
            blocks: collect
                .blocks
                .into_iter()
                .map(|b| (b, body.blocks[b].stmts.clone()))
                .collect(),
            bound: collect.bound,
        }
    }

    /// Put the captured nodes back and unbind the body's locals. Nodes an
    /// iteration allocated are left behind unreferenced.
    fn restore(&self, body: &mut Body, frame: &mut FrameState) {
        for (e, node) in &self.exprs {
            body.exprs[*e] = node.clone();
        }
        for (s, node) in &self.stmts {
            body.stmts[*s] = node.clone();
        }
        for (b, stmts) in &self.blocks {
            body.blocks[*b].stmts.clone_from(stmts);
        }
        for index in &self.bound {
            frame.env.swap_remove(index);
            frame.place_aliases.swap_remove(index);
            frame.ref_roots.swap_remove(index);
        }
        frame
            .place_fields
            .retain(|(holder, _), _| !self.bound.contains(holder));
        frame.scratch_folds.clear();
        frame.region_misses.clear();
    }
}

/// Whether a `&mut` argument's storage is also named by another argument. Each
/// parameter binds its own snapshot and each write-back replays whole, so a
/// second handle either reads a value the program never had or loses its own
/// write. Whether it could actually observe the write is not asked. Wado has no
/// borrow checker, so this is ordinary source — the frame declines the call
/// rather than mis-running it.
fn aliased_write_targets(targets: &[(u32, u32, Vec<u32>)], places: &[(u32, Vec<u32>)]) -> bool {
    targets
        .iter()
        .any(|(_, root, path)| place_aliased_by_another(places, *root, path))
}

/// The locals something under `e` writes, through the channels
/// [`clobbered_locals`] reads: an assignment, a `&mut`, an argument
/// reaching storage.
///
/// [`clobbered_locals`]: super::trackability::clobbered_locals
fn locals_written_under(body: &Body, e: ExprId) -> IndexSet<u32> {
    write_targets_under(body, NodeRef::Expr(e))
        .into_iter()
        .filter_map(|target| write_root_local(body, target))
        .collect()
}

/// The operands something under `node` writes through: an assignment's
/// target, a `&mut`'s operand, an argument reaching storage.
fn write_targets_under(body: &Body, node: NodeRef) -> Vec<Operand> {
    let mut targets = Vec::new();
    body.find_in_nodes_under(node, |node| {
        let NodeRef::Expr(e) = node else {
            return None::<()>;
        };
        match &body.exprs[e].kind {
            ExprKind::Assign { target, .. } => targets.push((*target).into()),
            ExprKind::Unary {
                op: NirUnaryOp::MutRef,
                expr,
            } => targets.push(*expr),
            ExprKind::Call { args, .. } => {
                for (arg, reaches_storage) in args.with_storage_reach(true) {
                    if reaches_storage {
                        targets.push(arg.expr);
                    }
                }
            }
            _ => {}
        }
        None
    });
    targets
}

/// Every local `e` names, read or written.
fn locals_mentioned_under(body: &Body, e: ExprId) -> impl Iterator<Item = u32> {
    let mut mentioned = Vec::new();
    body.find_in_nodes_under(NodeRef::Expr(e), |node| {
        if let NodeRef::Expr(e) = node
            && let ExprKind::Local { index, .. } = body.exprs[e].kind
        {
            mentioned.push(index);
        }
        None::<()>
    });
    mentioned.into_iter()
}

impl Interpreter<'_> {
    fn exec_block(&mut self, body: &mut Body, block: BlockId) -> Flow {
        let stmts = body.blocks[block].stmts.clone();
        let mut value = Lattice::Unevaluated;
        for s in stmts {
            match self.exec_stmt(body, s) {
                Flow::Fallthrough(v) => value = v,
                Flow::Bail => {
                    compiler_trace!("ctfe_stmt", "abandoned at {s:?}: {:?}", body.stmts[s].kind);
                    return Flow::Bail;
                }
                other => return other,
            }
        }
        Flow::Fallthrough(value)
    }

    /// Execute one statement, charging the step budget.
    ///
    /// A statement counts as executed only when everything it evaluates lands
    /// on a constant. Reducing an expression is not performing it, so anything
    /// left undone — an unfolded call, a global write, a would-be trap —
    /// abandons the evaluation rather than being stepped past.
    fn exec_stmt(&mut self, body: &mut Body, s: StmtId) -> Flow {
        if self.step_budget == 0 {
            return Flow::Bail;
        }
        self.step_budget -= 1;
        if self.run_leading_writing_call(body, s).is_none() {
            return Flow::Bail;
        }
        match &body.stmts[s].kind {
            StmtKind::Let {
                local_index,
                value,
                type_id,
                ..
            } => {
                let (index, type_id) = (*local_index, *type_id);
                // A fresh binding forks the local's storage; an alias taken
                // over the same index would keep pointing at the old one.
                if self
                    .frame
                    .place_aliases
                    .values()
                    .chain(self.frame.place_fields.values())
                    .any(|(root, _)| *root == index)
                {
                    return Flow::Bail;
                }
                let Some(value) = *value else {
                    self.bind_local(index, Lattice::Unevaluated);
                    return Flow::Fallthrough(Lattice::Unevaluated);
                };
                // What makes a binding of a reference an alias is that nothing
                // displaces it. `mut` does not say so: scalarizing leaves an
                // immutable `let` that is assigned later.
                if !self.frame.reassigned.contains(index) {
                    if let Some(named) = self.aliased_operand(body, value) {
                        if self.record_place_alias(body, index, named).is_none() {
                            return Flow::Bail;
                        }
                        if is_array_place(body, value, self.type_table) {
                            let place = self.frame.place_aliases[&index].clone();
                            self.frame.array_aliases.insert(index, place);
                        }
                        return Flow::Fallthrough(Lattice::Unevaluated);
                    }
                    if let Some(flow) = self.bind_place_fields(body, index, value) {
                        return flow;
                    }
                }
                // Past the aliases, the binding copies what it reads. A reference
                // the frame cannot name a place for would copy its referent, which
                // a later write leaves stale, unless nothing writes the referent.
                if self.type_table.is_reference(type_id) && !self.frame.const_views.contains(index)
                {
                    return Flow::Bail;
                }
                if self.binds_unnamed_written_handle(body, index, value) {
                    return Flow::Bail;
                }
                let handle_sources = self.shared_handle_sources(body, value);
                let lattice = match value.as_expr().and_then(|e| self.exec_call_stmt(body, e)) {
                    Some(Flow::Fallthrough(lattice)) => lattice,
                    Some(Flow::Bail | Flow::Return(_) | Flow::Break { .. } | Flow::Continue) => {
                        return Flow::Bail;
                    }
                    None => self.eval_operand(body, value),
                };
                match lattice {
                    lattice @ Lattice::Const(_) => {
                        self.bind_handle_copy(index, lattice, handle_sources);
                        Flow::Fallthrough(Lattice::Unevaluated)
                    }
                    lattice @ (Lattice::NonConst | Lattice::Unevaluated) => {
                        compiler_trace!(
                            "ctfe_stmt",
                            "let local {index} did not reach a constant: {lattice:?}"
                        );
                        Flow::Bail
                    }
                }
            }
            StmtKind::Expr(op) => {
                let op = *op;
                self.exec_expr_stmt(body, op)
            }
            StmtKind::Return { value } => match *value {
                None => Flow::Return(Lattice::Unevaluated),
                // An unknown result still completes the call, unless computing it
                // is what the frame left undone: a trap, or an effect.
                Some(op) => match self.eval_operand(body, op) {
                    lattice @ Lattice::Const(_) => Flow::Return(lattice),
                    Lattice::NonConst if is_discardable_operand(body, op) => {
                        Flow::Return(Lattice::NonConst)
                    }
                    Lattice::NonConst | Lattice::Unevaluated => Flow::Bail,
                },
            },
            StmtKind::If {
                condition,
                then_block,
                else_block,
            } => {
                let (condition, then_block, else_block) = (*condition, *then_block, *else_block);
                match self.eval_operand(body, condition) {
                    Lattice::Const(Value::Bool(true)) => self.exec_block(body, then_block),
                    Lattice::Const(Value::Bool(false)) => match else_block {
                        Some(eb) => self.exec_block(body, eb),
                        None => Flow::Fallthrough(Lattice::Unevaluated),
                    },
                    Lattice::Const(
                        Value::Int { .. }
                        | Value::Float { .. }
                        | Value::Char(_)
                        | Value::Null
                        | Value::Unit
                        | Value::Aggregate { .. }
                        | Value::Seq { .. }
                        | Value::Variant { .. },
                    )
                    | Lattice::NonConst
                    | Lattice::Unevaluated => Flow::Bail,
                }
            }
            StmtKind::Break { label, value } => {
                let (label, value) = (label.clone(), *value);
                match value {
                    None => Flow::Break {
                        label,
                        value: Lattice::Unevaluated,
                    },
                    // Break consumers step past an unevaluated value, and
                    // evaluating it may already have landed a block's writes.
                    Some(op) => match self.eval_operand(body, op) {
                        value @ Lattice::Const(_) => Flow::Break { label, value },
                        Lattice::NonConst | Lattice::Unevaluated => Flow::Bail,
                    },
                }
            }
            StmtKind::Continue => Flow::Continue,
            StmtKind::Loop { body: block } => {
                let block = *block;
                self.exec_loop(body, block)
            }
            StmtKind::LabeledBlock { label, block, .. } => {
                let (label, block) = (label.clone(), *block);
                match value_of_block_flow(self.exec_block(body, block), Some(&label)) {
                    Ok(value) => Flow::Fallthrough(value),
                    Err(other) => other,
                }
            }
            StmtKind::LetDestructure { .. } => Flow::Bail,
        }
    }

    /// Run a loop until it breaks, control leaves the function, or the budget
    /// runs out. Termination rests on the budget alone — an iteration is
    /// charged whatever its body holds — so no constant trip count is needed.
    fn exec_loop(&mut self, body: &mut Body, block: BlockId) -> Flow {
        let snapshot = LoopSnapshot::capture(body, block);
        loop {
            if self.charge(1).is_none() {
                return Flow::Bail;
            }
            match self.exec_block(body, block) {
                Flow::Fallthrough(_) | Flow::Continue => {}
                Flow::Break { label: None, .. } => {
                    return Flow::Fallthrough(Lattice::Unevaluated);
                }
                other => return other,
            }
            snapshot.restore(body, &mut self.frame);
        }
    }

    /// An assignment updates the environment; anything else contributes its
    /// value as the block's result.
    fn exec_expr_stmt(&mut self, body: &mut Body, op: Operand) -> Flow {
        if let Some(e) = op.as_expr()
            && let Some(flow) = self.exec_builtin_stmt(body, e)
        {
            return flow;
        }
        if let Some(e) = op.as_expr()
            && let ExprKind::Assign { target, value } = &body.exprs[e].kind
        {
            let (target, value) = (*target, *value);
            return self.exec_store(body, target, value);
        }
        if let Some(e) = op.as_expr()
            && let Some(flow) = self.exec_call_stmt(body, e)
        {
            return flow;
        }
        if let Some(e) = op.as_expr()
            && let ExprKind::GlobalVarSet {
                module_source,
                name,
                value,
            } = &body.exprs[e].kind
        {
            let (key, value) = ((module_source.clone(), name.clone()), *value);
            return self.exec_global_materialize(body, key, value);
        }
        // A `match` or `if` this frame settles reduces to the branch it
        // selects, which then runs as the statement: an assignment, a call or
        // a block.
        if let Some(e) = op.as_expr()
            && is_selection(body, e)
        {
            self.select_branch_in_place(body, e);
            if !is_selection(body, e) {
                return self.exec_expr_stmt(body, op);
            }
        }
        // A block at statement position is run for what it performs. Inlining
        // leaves one where a call stood, and a unit-typed one — every `push`
        // onto a string or list, once inlined — denotes nothing to evaluate, so
        // the value path would abandon the frame over a statement whose whole
        // purpose is its writes.
        if let Some(e) = op.as_expr()
            && let Some((block, label)) = block_shape(body, e)
        {
            let label = label.map(str::to_string);
            let flow = self.exec_block(body, block);
            return match value_of_block_flow(flow, label.as_deref()) {
                Ok(value) => Flow::Fallthrough(value),
                Err(other) => other,
            };
        }
        match self.eval_operand(body, op) {
            lattice @ Lattice::Const(_) => Flow::Fallthrough(lattice),
            Lattice::NonConst | Lattice::Unevaluated => Flow::Bail,
        }
    }

    /// Run a call at statement position for the writes it performs. `None`
    /// when the expression is not a call the frame knows.
    fn exec_call_stmt(&mut self, body: &mut Body, e: ExprId) -> Option<Flow> {
        let (key, args) = self.call_target(body, e)?;
        if !self.facts.callees.is_some_and(|c| c.contains_key(&key)) {
            return None;
        }
        if self.exec_block_args(body, &args).is_none() {
            return Some(Flow::Bail);
        }
        let Some(run) = self.run_call(body, e, true) else {
            return Some(Flow::Bail);
        };
        match self.apply_writes(run.writes) {
            Some(()) => Some(Flow::Fallthrough(run.result)),
            None => Some(Flow::Bail),
        }
    }

    /// Run the call statement `s` completes first, when it writes through a
    /// `&mut` parameter, and leave its value in `scratch_folds` for the value
    /// path, which declines such a call because a projection may run twice.
    /// Nothing else in the statement has run yet, so its writes land where the
    /// program puts them. A call that is the whole of a `let` value or an
    /// expression statement is left to [`Self::exec_call_stmt`], which those
    /// arms run. `None` when the call ran and reached no constant.
    fn run_leading_writing_call(&mut self, body: &mut Body, s: StmtId) -> Option<()> {
        let kind = &body.stmts[s].kind;
        let Some(op) = kind.leading_operand().and_then(Operand::as_expr) else {
            return Some(());
        };
        let Some(call) = leading_call(body, op) else {
            return Some(());
        };
        let runs_itself = call == op && matches!(kind, StmtKind::Let { .. } | StmtKind::Expr(_));
        if runs_itself || !self.writes_through_mut_param(body, call) {
            return Some(());
        }
        match self.exec_call_stmt(body, call)? {
            Flow::Fallthrough(Lattice::Const(value)) => {
                self.frame.scratch_folds.insert(call, value);
                Some(())
            }
            _ => None,
        }
    }

    /// Whether `e` calls a known callee that takes a `&mut` parameter.
    fn writes_through_mut_param(&self, body: &Body, e: ExprId) -> bool {
        self.call_target(body, e)
            .and_then(|(key, _)| self.facts.callees?.get(&key))
            .is_some_and(Callee::writes_any_param)
    }

    /// Run the block-shaped arguments, the shape inlining leaves in an argument
    /// position, and record each one's value in `scratch_folds`, where
    /// [`Interpreter::run_call`] reads it back with the other arguments.
    ///
    /// The program runs each argument in turn, while the frame runs the blocks
    /// first and reads the rest at the call. The two agree only where no block
    /// writes a local an argument ahead of it mentions, so a call that breaks
    /// this is declined: a reference to a boxed primitive reads as a value, so the
    /// operand's shape cannot say which earlier argument would see the write.
    /// `None` on a decline, or when a block reaches no constant.
    fn exec_block_args(&mut self, body: &mut Body, args: &[Operand]) -> Option<()> {
        let blocks: Vec<(usize, ExprId)> = args
            .iter()
            .enumerate()
            .filter_map(|(i, arg)| {
                let e = arg.as_expr()?;
                block_shape(body, e).map(|_| (i, e))
            })
            .collect();
        for &(i, e) in &blocks {
            let written = locals_written_under(body, e);
            let ahead_reads = args[..i]
                .iter()
                .filter_map(|arg| arg.as_expr())
                .any(|ahead| locals_mentioned_under(body, ahead).any(|l| written.contains(&l)));
            if ahead_reads {
                return None;
            }
        }
        for (_, e) in blocks {
            let value = self.eval_operand(body, e.into()).as_const()?;
            self.frame.scratch_folds.insert(e, value);
        }
        Some(())
    }

    /// Bind what a materializing store names, so the read it serves resolves
    /// inside the frame. No write is performed: the store and its reader leave
    /// together with the region carrying them, per [`MaterializingGlobals`].
    ///
    /// [`MaterializingGlobals`]: super::MaterializingGlobals
    fn exec_global_materialize(
        &mut self,
        body: &mut Body,
        key: niri::GlobalKey,
        value: Operand,
    ) -> Flow {
        if !self.facts.materializes(&key) {
            return Flow::Bail;
        }
        match self.eval_operand(body, value) {
            Lattice::Const(value) => {
                self.frame.materialized.insert(key, value);
                Flow::Fallthrough(Lattice::Unevaluated)
            }
            Lattice::NonConst | Lattice::Unevaluated => Flow::Bail,
        }
    }

    /// Perform `place = value`, updating the frame's value for the place's
    /// root. A target naming no place, or a projection into a root the frame
    /// holds no constant for, bails.
    fn exec_store(&mut self, body: &mut Body, target: ExprId, value: Operand) -> Flow {
        // Only a reload assigns an alias (`reassigned_locals`): it names the
        // place again, and anything else would rebind it.
        if let Some(index) = named_local(body, target.into())
            && let Some(bound) = self
                .frame
                .array_aliases
                .get(&index)
                .or_else(|| self.frame.place_aliases.get(&index))
                .cloned()
        {
            return if self.frame_place_of(body, value).as_ref() == Some(&bound) {
                self.frame.place_aliases.insert(index, bound);
                Flow::Fallthrough(Lattice::Unevaluated)
            } else {
                Flow::Bail
            };
        }
        // A store over a place field, or over what encloses one, would repoint
        // the reference rather than write through it.
        if self
            .aliased_place_of(body, target.into())
            .is_some_and(|(root, path)| self.frame.holds_place_field(root, &path))
        {
            return Flow::Bail;
        }
        let Some((root, path)) = self.frame_place_of(body, target.into()) else {
            return Flow::Bail;
        };
        if self.binds_unnamed_written_handle(body, root, value) {
            return Flow::Bail;
        }
        let handle_sources = self.shared_handle_sources(body, value);
        let Lattice::Const(value) = self.eval_operand(body, value) else {
            return Flow::Bail;
        };
        if path.is_empty() {
            self.bind_handle_copy(root, Lattice::Const(value), handle_sources);
            return Flow::Fallthrough(Lattice::Unevaluated);
        }
        let twins = self.twins_of_stored(root, &path, handle_sources);
        self.frame.replace_place(root, &path);
        self.frame
            .retire_twins(|r, p| r == root && p.starts_with(&path));
        if self
            .update_place(root, &path, |place| {
                *place = value;
                Some(())
            })
            .is_none()
        {
            return Flow::Bail;
        }
        self.frame.handle_twins.extend(twins);
        Flow::Fallthrough(Lattice::Unevaluated)
    }

    /// The [`Self::names_shared_object`] handles `value` carries, each with
    /// where it sits inside the value: `value` itself, or a field of the
    /// literal it spells, at any depth and through a cast. A literal built
    /// around a handle shares the object as a bare binding of it does. A
    /// handle under a variant payload or an array element sits where no field
    /// path reaches, and has none.
    fn shared_handles(&self, body: &Body, value: Operand) -> Vec<(Option<Vec<u32>>, Operand)> {
        let mut handles = Vec::new();
        let mut pending = vec![(Some(Vec::new()), value)];
        while let Some((path, op)) = pending.pop() {
            let fields: Vec<(Option<u32>, Operand)> =
                match op.as_expr().map(|e| &body.exprs[e].kind) {
                    Some(ExprKind::StructLiteral { fields, .. }) => fields
                        .iter()
                        .map(|f| (Some(f.field_index), f.value))
                        .collect(),
                    Some(ExprKind::TupleLiteral { elements }) => elements
                        .iter()
                        .enumerate()
                        .map(|(i, op)| (Some(u32::try_from(i).expect("tuple arity fits u32")), *op))
                        .collect(),
                    Some(ExprKind::Cast { expr, .. }) => {
                        pending.push((path, *expr));
                        continue;
                    }
                    Some(ExprKind::VariantConstruct { payload, .. }) => vec![(None, *payload)],
                    Some(ExprKind::ArrayLiteral { elements }) => {
                        elements.iter().map(|op| (None, *op)).collect()
                    }
                    _ => {
                        if self.names_shared_object(body, op) {
                            handles.push((path, op));
                        }
                        continue;
                    }
                };
            for (field, op) in fields {
                let at = path.clone().zip(field).map(|(mut at, field)| {
                    at.push(field);
                    at
                });
                pending.push((at, op));
            }
        }
        handles
    }

    /// The place each of `value`'s [`Self::shared_handles`] reads its handle
    /// from, which a binding of `value` leaves shared.
    fn shared_handle_sources(&self, body: &Body, value: Operand) -> Vec<HandleSource> {
        self.shared_handles(body, value)
            .into_iter()
            .filter_map(|(path, op)| Some((path?, self.frame_place_of(body, op)?)))
            .collect()
    }

    /// Bind `index` to `lattice`, paired with the places its handles read from.
    fn bind_handle_copy(&mut self, index: u32, lattice: Lattice, sources: Vec<HandleSource>) {
        let twins = self.twins_of_stored(index, &[], sources);
        self.bind_ctfe_local(index, lattice);
        self.frame.handle_twins.extend(twins);
    }

    /// The twins a value stored at `(root, path)` takes part in, read off the
    /// frame as it stands before the store. A source inside the place is about
    /// to go, so the places sharing its handle stand in for it, and two handles
    /// of the value read from sharers of one array pair with each other.
    fn twins_of_stored(
        &self,
        root: u32,
        path: &[u32],
        sources: Vec<HandleSource>,
    ) -> Vec<[(u32, Vec<u32>); 2]> {
        let inside = |(r, p): &(u32, Vec<u32>)| *r == root && p.starts_with(path);
        let held = |inner: &[u32]| (root, [path, inner].concat());
        let sharers: Vec<Vec<(u32, Vec<u32>)>> = sources
            .iter()
            .map(|(_, source)| self.handle_sharers(source))
            .collect();
        let mut twins = Vec::new();
        for (i, (inner, source)) in sources.iter().enumerate() {
            for (other_inner, other) in &sources[..i] {
                if other == source || sharers[i].contains(other) {
                    twins.push([held(other_inner), held(inner)]);
                }
            }
            if !inside(source) {
                twins.push([held(inner), source.clone()]);
                continue;
            }
            for sharer in sharers[i].iter().filter(|sharer| !inside(sharer)) {
                twins.push([held(inner), sharer.clone()]);
            }
        }
        twins
    }

    /// The places holding, through any chain of twins, the shared handle a place
    /// overlapping `from` holds. `from` itself is not among them.
    fn handle_sharers(&self, from: &(u32, Vec<u32>)) -> Vec<(u32, Vec<u32>)> {
        let mut reached: Vec<(u32, Vec<u32>)> = vec![from.clone()];
        let mut next = 0;
        while let Some((at_root, at_path)) = reached.get(next).cloned() {
            next += 1;
            for [a, b] in &self.frame.handle_twins {
                for (held, other) in [(a, b), (b, a)] {
                    if places_overlap((held.0, &held.1), (at_root, &at_path))
                        && !reached.contains(other)
                    {
                        reached.push(other.clone());
                    }
                }
            }
        }
        reached.remove(0);
        reached
    }

    /// Update the frame's value for `root` in place, applying `update` at `path`.
    /// `None` when the frame holds no constant for the root — which confines a
    /// write to values the engine itself built — or when the path reaches
    /// nothing the update applies to. Written through rather than rebuilt: a
    /// rebuild copies the container per write, making a sequence fill quadratic.
    fn update_place(
        &mut self,
        root: u32,
        path: &[u32],
        update: impl FnOnce(&mut Value) -> Option<()>,
    ) -> Option<()> {
        if self.frame.holds_place_field(root, path) {
            return None;
        }
        let stale = self.stale_twins(root, path)?;
        let Lattice::Const(container) = self.frame.env.get_mut(&root)? else {
            return None;
        };
        update(container.place_mut(path)?)?;
        self.unbind_all(stale);
        Some(())
    }

    fn unbind_all(&mut self, locals: Vec<u32>) {
        for index in locals {
            self.bind_local(index, Lattice::Unevaluated);
        }
    }

    /// The locals a write at `(root, path)` leaves stale: each holding, through
    /// any chain of twins, the shared handle a place the write overlaps holds.
    /// `None` when one lives in a seeded local, or in `root` itself where the
    /// write does not reach it, which unbinding would take the write down
    /// with. `None` too when the write covers two places sharing one handle:
    /// the value written was built knowing neither shares.
    fn stale_twins(&self, root: u32, path: &[u32]) -> Option<Vec<u32>> {
        let overlap =
            |a: &(u32, Vec<u32>), b: &(u32, Vec<u32>)| places_overlap((a.0, &a.1), (b.0, &b.1));
        let written = (root, path.to_vec());
        let mut stale: Vec<u32> = Vec::new();
        let mut covered: Vec<(u32, Vec<u32>)> = Vec::new();
        for sharer in self.handle_sharers(&written) {
            if sharer.0 != root {
                if self.frame.seeded.contains(&sharer.0) {
                    return None;
                }
                stale.push(sharer.0);
            } else if overlap(&sharer, &written) {
                covered.push(sharer);
            } else {
                return None;
            }
        }
        let shared_twice = covered.iter().enumerate().any(|(i, a)| {
            let sharers = self.handle_sharers(a);
            covered[i + 1..]
                .iter()
                .any(|b| !overlap(a, b) && sharers.contains(b))
        });
        (!shared_twice).then_some(stale)
    }

    /// Whether `op` is a handle on a heap object every copy of the handle
    /// shares: an array, or a struct or tuple, whose fields a write through
    /// either copy changes in place. `licm` hoists `self.buffer` as it hoists
    /// `self.repr`.
    fn names_shared_object(&self, body: &Body, op: Operand) -> bool {
        let resolved = self.type_table.get(body.operand_type(op));
        matches!(
            resolved,
            ResolvedType::BuiltinArray(_) | ResolvedType::Struct { .. }
        ) || matches!(resolved, ResolvedType::Tuple(elements) if !elements.is_empty())
    }

    /// Perform a builtin at statement position, updating the frame's value for
    /// the place a write lands in. `None` when the statement is not a builtin
    /// the engine knows.
    fn exec_builtin_stmt(&mut self, body: &mut Body, e: ExprId) -> Option<Flow> {
        let ExprKind::Call { func_id, args, .. } = &body.exprs[e].kind else {
            return None;
        };
        let builtin = self.facts.builtin(func_id)?;
        let args: Vec<Operand> = args.iter().map(|a| a.expr).collect();
        match builtin {
            CtfeBuiltin::ArraySet => Some(self.exec_element_write(body, &args)),
            CtfeBuiltin::ArrayCopy => Some(self.exec_run_write(body, &args)),
            CtfeBuiltin::RarityMarker | CtfeBuiltin::ArrayRelease => {
                Some(Flow::Fallthrough(Lattice::Unevaluated))
            }
            CtfeBuiltin::ArrayGet
            | CtfeBuiltin::ArrayLen
            | CtfeBuiltin::ArrayNew
            | CtfeBuiltin::ArrayClonePrefix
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

    fn exec_element_write(&mut self, body: &mut Body, args: &[Operand]) -> Flow {
        let [seq, index, element] = *args else {
            return Flow::Bail;
        };
        let (Lattice::Const(index), Lattice::Const(element)) = (
            self.eval_operand(body, index),
            self.eval_operand(body, element),
        ) else {
            return Flow::Bail;
        };
        let Some((index, _)) = index.as_int() else {
            return Flow::Bail;
        };
        self.land_write(body, seq, |seq| seq.set_element(index, element))
    }

    /// Apply `update` to the array `destination` names: a place the frame
    /// holds, or a fresh array nothing else reaches, where the write only has
    /// to be shown not to trap.
    fn land_write(
        &mut self,
        body: &mut Body,
        destination: Operand,
        update: impl FnOnce(&mut Value) -> Option<()>,
    ) -> Flow {
        let landed = if let Some((root, path)) = self.frame_place_of(body, destination) {
            self.update_place(root, &path, update)
        } else if self.is_fresh_array(body, destination)
            && let Lattice::Const(mut fresh) = self.eval_operand(body, destination)
        {
            update(&mut fresh)
        } else {
            None
        };
        match landed {
            Some(()) => Flow::Fallthrough(Lattice::Unevaluated),
            None => Flow::Bail,
        }
    }

    fn is_fresh_array(&self, body: &Body, op: Operand) -> bool {
        op.as_expr().is_some_and(|e| {
            matches!(&body.exprs[e].kind, ExprKind::Call { func_id, .. }
                if self.facts.builtin(func_id) == Some(CtfeBuiltin::ArrayNew))
        })
    }

    /// Splices `len` of `src`'s elements into the destination. A run either
    /// side cannot supply is left to trap at run time.
    fn exec_run_write(&mut self, body: &mut Body, args: &[Operand]) -> Flow {
        let [destination, at, source, from, len] = *args else {
            return Flow::Bail;
        };
        let (Lattice::Const(at), Lattice::Const(source), Lattice::Const(from), Lattice::Const(len)) = (
            self.eval_operand(body, at),
            self.eval_referent(body, source),
            self.eval_operand(body, from),
            self.eval_operand(body, len),
        ) else {
            return Flow::Bail;
        };
        let (Some((at, _)), Some((from, _)), Some((len, _))) =
            (at.as_int(), from.as_int(), len.as_int())
        else {
            return Flow::Bail;
        };
        self.land_write(body, destination, |destination| {
            destination.set_run(at, &source, from, len)
        })
    }

    /// Reducing in place first is what lets a nested call fold before the
    /// operand is projected. A block-shaped operand executes instead, so its
    /// reads reduce as each statement runs, not against the pre-block env.
    fn eval_operand(&mut self, body: &mut Body, op: Operand) -> Lattice {
        let Some(e) = op.as_expr() else {
            return self.operand_to_lattice(body, op);
        };
        if matches!(body.exprs[e].kind, ExprKind::LabeledBlock { .. }) {
            return self.exec_value_block(body, e);
        }
        self.reduce_in_place(body, e);
        self.reduce_to_lattice(body, e)
    }

    /// [`Self::eval_operand`] for an operand only read through: an alias local
    /// reads as the place it names, which a value position must refuse.
    fn eval_referent(&mut self, body: &mut Body, op: Operand) -> Lattice {
        if named_local(body, op).is_some_and(|index| self.frame.place_aliases.contains_key(&index))
        {
            return self.projected_lattice(body, op);
        }
        self.eval_operand(body, op)
    }

    /// Evaluate a block in expression position by executing its statements —
    /// the shape inlining leaves, which the pure projection cannot value. A
    /// unit-typed block yields nothing, and control leaving the block —
    /// `return`, `continue`, or a `break` past its own label — is not a
    /// value; both stay `Unevaluated`, and every consumer abandons the frame
    /// on a non-constant, so a partial execution is never observed.
    fn exec_value_block(&mut self, body: &mut Body, e: ExprId) -> Lattice {
        let Some((block, _)) = value_block_shape(body, e, self.type_table) else {
            return Lattice::Unevaluated;
        };
        let flow = self.exec_block(body, block);
        let label = match &body.exprs[e].kind {
            ExprKind::LabeledBlock { label, .. } => Some(label.as_str()),
            _ => None,
        };
        match value_of_block_flow(flow, label) {
            Ok(value) => value,
            Err(_) => Lattice::Unevaluated,
        }
    }

    /// Bind a local inside a compile-time frame. A local the frame may reach
    /// through another handle keeps no value.
    ///
    /// Both outcomes go through [`Interpreter::bind_local`], which is where a
    /// binding displaces a place alias the index held. A clobbered local that
    /// wrote its `NonConst` straight into the environment would leave the
    /// alias standing, and a later write through it would land in the local
    /// the alias still named.
    fn bind_ctfe_local(&mut self, index: u32, lattice: Lattice) {
        let lattice = if self.frame.ctfe_clobbered.contains(index) {
            compiler_trace!("region_seed", "local {index} is clobbered");
            Lattice::NonConst
        } else {
            lattice
        };
        self.bind_local(index, lattice);
    }

    /// The operand a `let` binds as a place rather than a value: a reference names
    /// the place it was taken over, an array read from a place names that
    /// place, and a bare local or a place field already naming one rebinds the
    /// same place. Any other projection out of an alias reads *through* it.
    /// Boxing rewrites `&x` into a bare read, so the type test accepts any
    /// reference shape.
    fn aliased_operand(&self, body: &Body, value: Operand) -> Option<Operand> {
        if let Some((_, referenced)) = referenced_place_operand(body, value) {
            return Some(referenced);
        }
        if is_array_place(body, value, self.type_table) {
            return Some(value);
        }
        let index = named_local(body, value);
        if index.is_some_and(|index| self.frame.place_aliases.contains_key(&index)) {
            return Some(value);
        }
        // `place_of` drops a deref, so `*h.f` names the place field `h.f` does;
        // only the reference itself rebinds.
        let type_id = body.exprs[value.as_expr()?].type_id;
        if !self.type_table.is_reference(type_id) {
            return None;
        }
        if index.is_some() {
            return Some(value);
        }
        let place = self.aliased_place_of(body, value)?;
        self.frame
            .place_fields
            .contains_key(&place)
            .then_some(value)
    }

    /// Whether binding `index` to `value` leaves a second handle to an array
    /// the frame cannot pair, its source place or its place in `value` having
    /// no name, and that the body writes through either handle. An array is
    /// one object every handle shares, and the frame holds it by value, so the
    /// copy would miss those writes; a handle named at both ends becomes a
    /// [`FrameState::handle_twins`] pair instead.
    fn binds_unnamed_written_handle(&self, body: &Body, index: u32, value: Operand) -> bool {
        // A local standing for another's place is written under either name.
        let roots = |op: Operand| {
            let aliased = self.frame_place_of(body, op).map(|(root, _)| root);
            write_root_local(body, op).into_iter().chain(aliased)
        };
        let unnamed: Vec<u32> = self
            .shared_handles(body, value)
            .into_iter()
            .filter(|(path, op)| path.is_none() || self.frame_place_of(body, *op).is_none())
            .flat_map(|(_, op)| roots(op))
            .collect();
        if unnamed.is_empty() {
            return false;
        }
        write_targets_under(body, NodeRef::Block(body.root()))
            .into_iter()
            .any(|target| roots(target).any(|root| root == index || unnamed.contains(&root)))
    }

    /// Resolve `index` to the place `inner` refers to, so later reads and writes
    /// through it reach the referenced storage rather than a copy. Recorded
    /// pre-flattened through the aliases already in effect, so a chain never
    /// needs chasing. An alias over its own storage — an index reuse this
    /// frame cannot express — refuses instead.
    fn record_place_alias(&mut self, body: &Body, index: u32, inner: Operand) -> Option<()> {
        let (root, path) = self.frame_place_of(body, inner)?;
        if root == index {
            return None;
        }
        self.frame.env.swap_remove(&index);
        self.frame
            .place_fields
            .retain(|(holder, _), _| *holder != index);
        self.frame.place_aliases.insert(index, (root, path));
        Some(())
    }

    /// A `let` of a struct literal holding a `&mut` over a local place: each
    /// such field records the place, as a `let` of the reference alone does, and
    /// the rest of the literal binds as its value. `None` for any other `let`.
    fn bind_place_fields(&mut self, body: &mut Body, index: u32, value: Operand) -> Option<Flow> {
        let e = value.as_expr()?;
        let ExprKind::StructLiteral { fields, .. } = &body.exprs[e].kind else {
            return None;
        };
        let fields: Vec<(u32, Operand)> = fields.iter().map(|f| (f.field_index, f.value)).collect();
        let referenced: Vec<(u32, Operand)> = fields
            .iter()
            .filter_map(|(field, op)| match referenced_place_operand(body, *op) {
                Some((true, inner)) => Some((*field, inner)),
                _ => None,
            })
            .collect();
        if referenced.is_empty() {
            return None;
        }
        let mut places = Vec::with_capacity(referenced.len());
        for (field, inner) in referenced {
            let Some(place) = self.frame_place_of(body, inner) else {
                return Some(Flow::Bail);
            };
            if place.0 == index {
                return Some(Flow::Bail);
            }
            places.push((field, place));
        }
        if self.binds_unnamed_written_handle(body, index, value) {
            return Some(Flow::Bail);
        }
        let handle_sources = self.shared_handle_sources(body, value);
        let mut values = Vec::with_capacity(fields.len());
        for (field, op) in fields {
            if places.iter().any(|(placed, _)| *placed == field) {
                values.push((field, Value::Unit));
                continue;
            }
            let Lattice::Const(v) = self.eval_operand(body, op) else {
                return Some(Flow::Bail);
            };
            values.push((field, v));
        }
        let type_id = body.exprs[e].type_id;
        self.bind_handle_copy(
            index,
            Lattice::Const(Value::aggregate(type_id, values)),
            handle_sources,
        );
        if !matches!(self.frame.env.get(&index), Some(Lattice::Const(_))) {
            return Some(Flow::Bail);
        }
        for (field, place) in places {
            self.frame.place_fields.insert((index, vec![field]), place);
        }
        Some(Flow::Fallthrough(Lattice::Unevaluated))
    }

    /// [`place_of`] with the frame's reference aliases applied: a chain rooted at
    /// an alias re-roots at the place the alias was taken over. A place field
    /// along the path is not followed, which is what tells reading the field
    /// itself from reading through it.
    fn aliased_place_of(&self, body: &Body, op: Operand) -> Option<(u32, Vec<u32>)> {
        let (root, mut path) = place_of(body, op)?;
        match self.frame.place_aliases.get(&root) {
            Some((alias_root, alias_path)) => {
                let mut full = alias_path.clone();
                full.append(&mut path);
                Some((*alias_root, full))
            }
            None => Some((root, path)),
        }
    }

    /// The storage `op` names: [`Self::aliased_place_of`], re-rooted through the
    /// place fields it reaches into. A place field itself names its place, as an
    /// alias local does.
    pub(super) fn frame_place_of(&self, body: &Body, op: Operand) -> Option<(u32, Vec<u32>)> {
        let (root, path) = self.aliased_place_of(body, op)?;
        Some(self.frame.resolve_place_fields(root, path))
    }

    /// What reading `op` (extended by `field`) yields when it roots at a local
    /// holding a place field. `None` for any other operand, which the ordinary
    /// projection answers.
    pub(super) fn place_field_read(
        &self,
        body: &Body,
        op: Operand,
        field: Option<u32>,
    ) -> Option<Lattice> {
        if self.frame.place_fields.is_empty() {
            return None;
        }
        let (root, mut path) = self.aliased_place_of(body, op)?;
        if !self
            .frame
            .place_fields
            .keys()
            .any(|(holder, _)| *holder == root)
        {
            return None;
        }
        path.extend(field);
        Some(
            self.place_value(root, &path)
                .map_or(Lattice::Unevaluated, Lattice::Const),
        )
    }

    /// Fold a call to the value it computes. One writing through a `&mut`
    /// parameter is never run here: this projection is re-entrant, and a write
    /// applied twice is worse than none. Such a call runs at statement position,
    /// or ahead of the statement that reads its value
    /// ([`Self::run_leading_writing_call`]), which leaves the value in the memo.
    /// `Unevaluated` on any miss, so the original call and any trap inside it
    /// survive. A repeat run answers from the fold memo.
    pub(super) fn try_call_fold(&mut self, body: &Body, e: ExprId) -> Lattice {
        if let Some(v) = self.frame.scratch_folds.get(&e) {
            return Lattice::Const(v.clone());
        }
        match self.try_ctfe_builtin_fold(body, e) {
            Lattice::Const(v) => return Lattice::Const(v),
            Lattice::NonConst => return Lattice::Unevaluated,
            Lattice::Unevaluated => {}
        }
        let Some(run) = self.run_call(body, e, false) else {
            return Lattice::Unevaluated;
        };
        match run.result {
            Lattice::Const(v) => Lattice::Const(v),
            Lattice::NonConst | Lattice::Unevaluated => Lattice::Unevaluated,
        }
    }

    /// The value bound to a by-value or shared-reference parameter. A shared
    /// reference cannot write, so the referent's own constant stands; one
    /// retained past the callee's return is refused. An alias local passes its
    /// place's value, as `&place` does: the parameter reads through what it
    /// receives. A block argument reads as the value
    /// [`Self::exec_block_args`] ran it to, and a call argument as the
    /// value its callee computes, since folding one writes nothing.
    fn shared_ref_arg_value(&mut self, body: &Body, arg: Operand) -> Option<Value> {
        if let Some(e) = arg.as_expr()
            && let Some(value) = self.frame.scratch_folds.get(&e)
        {
            return Some(value.clone());
        }
        if let Some(e) = arg.as_expr()
            && let ExprKind::Unary {
                op: NirUnaryOp::Ref,
                expr: inner,
            } = &body.exprs[e].kind
        {
            let inner = *inner;
            return self.operand_lattice_folded(body, inner).as_const();
        }
        if let Some(e) = arg.as_expr()
            && matches!(body.exprs[e].kind, ExprKind::Call { .. })
        {
            return self.try_call_fold(body, e).as_const();
        }
        if named_local(body, arg).is_some_and(|index| self.frame.place_aliases.contains_key(&index))
        {
            return self.projected_lattice(body, arg).as_const();
        }
        self.operand_lattice_folded(body, arg).as_const()
    }

    /// The callee a call names, and the operands bound to its parameters, in
    /// parameter order.
    fn call_target(&self, body: &Body, e: ExprId) -> Option<(CalleeKey, Vec<Operand>)> {
        let site = CallSite::of(body, e)?;
        Some((site.func_id, site.operands().map(|(_, op)| op).collect()))
    }

    /// What the `ctfe_call` developer trace says about one call, under the name
    /// its author wrote. A self-call already holds the borrow, so it leaves the id.
    fn trace_call(&self, key: &CalleeKey, what: &str) {
        compiler_trace!(
            "ctfe_call",
            "{}: {what}",
            self.facts
                .callees
                .and_then(|m| m.get(key))
                .map(|c| c.func.borrow())
                .map_or_else(|| format!("{key:?}"), |f| f.diagnostic_name())
        );
    }

    /// Trace why a call was not run, and refuse it. Every refusal above the
    /// expensive half goes through here, so the trace lists what each declined
    /// call wanted that the frame could not give.
    fn decline(&self, key: &CalleeKey, why: &str) -> Option<CallRun> {
        self.trace_call(key, why);
        None
    }

    /// Run a call in a compile-time frame: bind the parameters, execute the body,
    /// and report both the returned value and what it leaves in each `&mut`
    /// parameter. `may_write` is the caller's promise to apply the write-backs;
    /// without it a callee taking a `&mut` parameter is refused. The body runs on
    /// a scratch copy, so the callee's shared arena is never mutated.
    fn run_call(&mut self, body: &Body, e: ExprId, may_write: bool) -> Option<CallRun> {
        let callees = self.facts.callees?;
        let (key, args) = self.call_target(body, e)?;
        let callee_rc = callees.get(&key)?;
        if self.call_stack.iter().any(|k| k == &key) {
            return None;
        }
        let callee = callee_rc.func.borrow();
        if args.len() != callee.params.len() {
            return None;
        }
        if !may_write && callee_rc.writes_any_param() {
            return self.decline(&key, "writes a &mut parameter at value position");
        }
        let callee_body = callee.body.as_ref()?;
        if self.step_budget == 0 {
            return self.decline(&key, "step budget exhausted");
        }
        let returns_unit = callee.result() == TypeTable::UNIT;
        // A callee returning a reference yields an alias into the caller's
        // storage, not a value. Binding what it points at would snapshot the
        // referent, and a later write through the place — or through the
        // reference — would leave the snapshot standing for a value the program
        // no longer holds. The writes it performs are still applied; only its
        // result is refused.
<<<<<<< HEAD
        let returns_reference = self.type_table.is_spelled_reference(callee.result());
||||||| f216053bd99
        let returns_reference = self.type_table.is_spelled_reference(callee.return_type);
=======
        let returns_reference = self.type_table.is_reference(callee.return_type);
>>>>>>> origin/main

        let mut bound: Vec<(u32, Value)> = Vec::with_capacity(args.len());
        let mut targets: Vec<(u32, u32, Vec<u32>)> = Vec::new();
        let mut places: Vec<(u32, Vec<u32>)> = Vec::new();
        let mut retains_unsettled_storage = false;
        for (arg, param) in args.iter().zip(&callee.params) {
            let place = self.frame_place_of(body, *arg);
            retains_unsettled_storage |= callee.retains.contains(&param.name)
                && self.type_table.is_reference(param.type_id)
                && !place
                    .as_ref()
                    .is_some_and(|(root, _)| self.frame.place_is_settled(*root));
            let value = if param.is_mut_ref {
                let Some((root, path)) = place.clone() else {
                    return self.decline(&key, "a &mut argument names no frame place");
                };
                let Some(value) = self.place_value(root, &path) else {
                    return self.decline(&key, "a &mut argument's place holds no constant");
                };
                targets.push((param.local_index, root, path));
                value
            } else {
                match self.shared_ref_arg_value(body, *arg) {
                    Some(value) => value,
                    None => return self.decline(&key, "an argument is not constant"),
                }
            };
            places.extend(place);
            bound.push((param.local_index, value));
        }
        if aliased_write_targets(&targets, &places) {
            return self.decline(&key, "two arguments reach one place");
        }
        let shares_written_handle = targets.iter().any(|(_, root, path)| {
            self.stale_twins(*root, path)
                .is_some_and(|stale| places.iter().any(|(other, _)| stale.contains(other)))
        });
        if shares_written_handle {
            return self.decline(&key, "two arguments share a handle");
        }
        // A result may embed a parameter's storage — `Formatter::new(&mut buf)`
        // returns a `Formatter` holding that reference, and a retained `&` one
        // does the same. The engine has no reference values, so it would stand
        // as a snapshot the next write to that storage leaves stale. A scalar
        // embeds nothing, and so does a retained reference to a place this frame
        // settles: `"abc".as_str_slice()` views a literal no write reaches.
        // A result whose type reaches no `&mut` parameter's object cannot
        // hold one: `advance(&mut cursor)` returning a `Result<i32, String>`.
        let may_embed_caller_storage = retains_unsettled_storage
            || callee.params.iter().filter(|p| p.is_mut_ref).any(|p| {
                self.type_table
                    .reaches_object(callee.result(), self.type_table.object_kind(p.type_id))
            });

        // Below here is the expensive half: a whole-body copy and a
        // trackability walk over it.
        let args: Vec<Value> = bound.iter().map(|(_, value)| value.clone()).collect();
        if self.call_missed(key, may_write, &args) {
            return None;
        }
        self.trace_call(&key, "running");
        self.call_stack.push(key);
        let arena = self.arena_reads(callee_body);
        let mut scratch = callee_body.nodes_only_clone();
        let track = Trackability::in_frame(
            &scratch,
            self.facts,
            &arena,
            self.type_table,
            &callee.params,
        );
        let run = self.attempt(FrameState::for_call(track, bound), |engine| {
            engine.exec_frame(&mut scratch, targets, returns_unit)
        });
        self.call_stack.pop();
        if run.is_none() {
            self.trace_call(&key, "body did not reach a value");
            let ran_short_inside_another = self.run_depth > 0 && self.step_budget == 0;
            if !ran_short_inside_another {
                self.record_call_miss(key, may_write, args);
            }
        }
        run.map(|run| {
            let embeds_storage = may_embed_caller_storage
                && !matches!(&run.result, Lattice::Const(v) if v.is_scalar());
            if returns_reference || embeds_storage {
                CallRun {
                    result: Lattice::Unevaluated,
                    ..run
                }
            } else {
                run
            }
        })
    }

    /// Run the scratch body already installed as the current frame, reporting
    /// what it returned and what it left in each `&mut` parameter. `None` rather
    /// than an empty write list when a `&mut` parameter has no value, or the
    /// caller's place would hold what the program never produced. `returns_unit`
    /// discards the result, which would otherwise fail validation.
    fn exec_frame(
        &mut self,
        scratch: &mut Body,
        targets: Vec<(u32, u32, Vec<u32>)>,
        returns_unit: bool,
    ) -> Option<CallRun> {
        let root = scratch.root();
        let flow = self.exec_block(scratch, root);
        let completed = matches!(flow, Flow::Return(_) | Flow::Fallthrough(_));
        let result = match flow {
            Flow::Return(lattice) | Flow::Fallthrough(lattice) if !returns_unit => lattice,
            Flow::Return(_)
            | Flow::Fallthrough(_)
            | Flow::Break { .. }
            | Flow::Continue
            | Flow::Bail => Lattice::Unevaluated,
        };
        if !completed {
            return None;
        }
        let writes = targets
            .into_iter()
            .map(|(index, root, path)| {
                let value = self.frame.env.get(&index)?.as_const()?;
                Some((root, path, value))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(CallRun { result, writes })
    }

    /// The constant a self-contained region denotes, run as its own frame: one
    /// building its value in locals of its own is as self-contained as a call
    /// body. An outer local it only reads is seeded from the walker's
    /// environment. A region writing one is [`Self::try_entry_region_fold`]'s.
    pub(super) fn try_region_fold(&mut self, body: &Body, e: ExprId) -> Option<Value> {
        let (block, label) = region_shape(body, e, self.type_table)?;
        compiler_trace!(
            "region_seed",
            "region {e:?} ({}): shaped",
            self.type_table.name(body.exprs[e].type_id)
        );
        if let Some(value) = self.frame.scratch_folds.get(&e) {
            return Some(value.clone());
        }
        if self.type_table.is_reference(body.exprs[e].type_id) {
            compiler_trace!("region_seed", "region {e:?}: reference-shaped, refused");
            return None;
        }
        if self.frame.region_misses.contains(&e) {
            compiler_trace!("region_seed", "region {e:?}: already missed");
            return None;
        }
        let needs = region_needs(body, block, self.facts, self.type_table);
        if !needs.outer_writes.is_empty() {
            compiler_trace!("region_seed", "region {e:?}: writes an outer local");
            return None;
        }
        self.run_region(body, e, block, label, needs, Vec::new())
    }

    /// The constant a region writing outer locals denotes, asked where control
    /// enters it: a walk of the region drops what the environment holds for
    /// each local it writes. Each such local must hold a scalar here, which the
    /// run starts from. Dropping the region drops its writes, so nothing
    /// outside it may read one of those locals.
    pub(super) fn try_entry_region_fold(&mut self, body: &Body, e: ExprId) -> Option<Value> {
        let (block, label) = region_shape(body, e, self.type_table)?;
        if self.type_table.is_reference(body.exprs[e].type_id) {
            return None;
        }
        let needs = region_needs(body, block, self.facts, self.type_table);
        if needs.outer_writes.is_empty() {
            return None;
        }
        let mut seeds: Vec<(u32, Value)> = Vec::with_capacity(needs.outer_writes.len());
        for write in &needs.outer_writes {
            let index = write.index;
            if write.names_elsewhere || self.frame.alias_involves(index) {
                compiler_trace!("region_seed", "region {e:?}: writes past local {index}");
                return None;
            }
            match self.local_lattice(index) {
                Lattice::Const(value) if value.is_scalar() => seeds.push((index, value)),
                Lattice::Const(_) | Lattice::Unevaluated | Lattice::NonConst => {
                    compiler_trace!(
                        "region_seed",
                        "region {e:?}: written local {index} holds no scalar on entry"
                    );
                    return None;
                }
            }
        }
        let written = seeds.iter().map(|(index, _)| *index).collect();
        if read_outside(body, e, None, &written, Dropped::Writes) {
            compiler_trace!(
                "region_seed",
                "region {e:?}: a written local is read outside"
            );
            return None;
        }
        self.run_region(body, e, block, label, needs, seeds)
    }

    /// Run a region as a frame seeded with `seeds` and with the outer locals it
    /// only reads.
    fn run_region(
        &mut self,
        body: &Body,
        e: ExprId,
        block: BlockId,
        label: Option<&str>,
        needs: RegionNeeds,
        mut seeds: Vec<(u32, Value)>,
    ) -> Option<Value> {
        if let Some(refusal) = needs.refusal {
            compiler_trace!(
                "region_seed",
                "region {e:?}: refused, {}",
                refusal.describe()
            );
            return None;
        }
        for read in needs.free_reads {
            let index = read.index;
            // A view nothing can write reads as its referent's value, in the
            // region as in the walker. Any other alias names storage a seed
            // would copy.
            let const_view = self.frame.place_aliases.contains_key(&index)
                && self.frame.const_views.contains(index);
            if !const_view && self.frame.alias_involves(index) {
                compiler_trace!("region_seed", "region {e:?}: local {index} is aliased");
                return None;
            }
            let Lattice::Const(value) = self.local_lattice(index) else {
                compiler_trace!(
                    "region_seed",
                    "region {e:?}: local {index} not constant in the walker env"
                );
                return None;
            };
            // A scalar under a writable reference would be a value where the
            // program holds an alias: a write through the cell leaves no
            // write position on the local for `region_needs` to see.
            if read.writable_reference && value.is_scalar() {
                compiler_trace!(
                    "region_seed",
                    "region {e:?}: writable reference local {index} holds a scalar"
                );
                return None;
            }
            seeds.push((index, value));
        }
        if self.step_budget == 0 {
            return None;
        }
        let arena = self.arena_reads(body);
        let mut scratch = body.nodes_only_clone();
        scratch.set_root(block);
        let track = Trackability::in_frame(&scratch, self.facts, &arena, self.type_table, &[]);
        let value = self.attempt(FrameState::for_call(track, seeds), |engine| {
            let flow = engine.exec_block(&mut scratch, block);
            value_of_block_flow(flow, label).ok()?.as_const()
        });
        match &value {
            None => {
                compiler_trace!("region_seed", "region {e:?}: run abandoned");
                if needs.outer_writes.is_empty() {
                    self.frame.region_misses.insert(e);
                }
            }
            Some(v) => {
                compiler_trace!(
                    "region_seed",
                    "region {e:?}: folded (scalar={})",
                    v.is_scalar()
                );
            }
        }
        value
    }

    /// Run `run` with `frame` installed, charging a step for the entry. A run
    /// abandoned gives back what it spent, up to [`niri::MAX_REFUNDED_STEPS`] in one
    /// function, or it would take the fold from a constant after it. A run
    /// inside another spends the outer one's budget either way, which bounds
    /// the outer one.
    fn attempt<T>(
        &mut self,
        frame: FrameState,
        run: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<T> {
        let budget = self.step_budget;
        self.charge(1)?;
        let caller = self.swap_frame(frame);
        self.run_depth += 1;
        let result = run(self);
        self.run_depth -= 1;
        self.swap_frame(caller);
        if result.is_none() && self.run_depth == 0 {
            let refund = (budget - self.step_budget).min(self.refundable_steps);
            self.refundable_steps -= refund;
            self.step_budget += refund;
        }
        result
    }

    /// Charge `cost` steps, or report that the budget cannot cover them.
    fn charge(&mut self, cost: u32) -> Option<()> {
        self.step_budget = self.step_budget.checked_sub(cost)?;
        Some(())
    }

    /// The frame's value for a place, or `None` when it holds none. A place
    /// field is read through, and one standing for its value is refused.
    pub(super) fn place_value(&self, root: u32, path: &[u32]) -> Option<Value> {
        let resolved;
        let (root, path) = if self.frame.place_fields.is_empty() {
            (root, path)
        } else {
            if self.frame.holds_place_field(root, path) {
                return None;
            }
            resolved = self.frame.resolve_place_fields(root, path.to_vec());
            if self.frame.holds_place_field(resolved.0, &resolved.1) {
                return None;
            }
            (resolved.0, resolved.1.as_slice())
        };
        let Lattice::Const(value) = self.frame.env.get(&root)? else {
            return None;
        };
        path.iter().try_fold(value, |v, i| v.field(*i)).cloned()
    }

    /// Write a finished run's `&mut` parameters back into the caller's places.
    fn apply_writes(&mut self, writes: Vec<(u32, Vec<u32>, Value)>) -> Option<()> {
        for (root, path, value) in writes {
            if path.is_empty() {
                // The callee may have written the array in place, which every
                // twin of the local shares.
                let stale = self.stale_twins(root, &[])?;
                self.unbind_all(stale);
                self.bind_ctfe_local(root, Lattice::Const(value));
            } else {
                self.frame.replace_place(root, &path);
                self.update_place(root, &path, |place| {
                    *place = value;
                    Some(())
                })?;
            }
        }
        Some(())
    }
}
