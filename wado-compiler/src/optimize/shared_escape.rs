//! Whether a constant aggregate stays safe to share once a callee stashes it
//! into the heap: nothing in the program writes through the object. See the WEP.

use std::hash::Hash;
use std::ops::ControlFlow;
use std::sync::Mutex;

use crate::compiler_trace;
use crate::hashmap::{IndexMap, IndexSet};
use crate::nir::{FuncId, FuncRef, NirFunction};
use crate::nir_arena::{Body, ExprId, ExprKind, NodeRef, Operand, PatId, PatKind, StmtKind};
use crate::nir_package::NirPackage;
use crate::parallel::{Executor, lock};
use crate::tir::{BuiltinDeclarations, DeclarationLookup, StructDef, TypeId};
use crate::type_table::TypeTable;

use super::arena_query::{bare_promoted_local, collect_pattern_bindings, holds_reference};

use cranelift_entity::EntityRef;

/// What holds a field. Type arguments are left out: two instances alike in
/// representation share one function, which reads both through either's type.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Holder {
    Struct(StructDef),
    /// Any tuple. A tuple pattern does not say which it matches.
    Tuple,
    Cell,
    /// A `!`: evaluating the receiver never returns, so no field of it is read.
    Never,
}

impl Holder {
    /// The holder of the fields read off a `ty`, through its references and
    /// newtypes.
    fn of(type_table: &TypeTable, ty: TypeId) -> Self {
        let object = type_table.strip_handles(ty);
        if type_table.cell_payload(object).is_some() {
            Self::Cell
        } else if let Some((def, _)) = type_table.struct_parts(object) {
            Self::Struct(def)
        } else if type_table.as_tuple(object).is_some() {
            Self::Tuple
        } else {
            assert_eq!(
                object,
                TypeTable::NEVER,
                "a field is read off a struct, a tuple or a cell"
            );
            Self::Never
        }
    }
}

/// A field, by its holder and its index there.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct FieldKey {
    holder: Holder,
    index: u32,
}

/// A place a tainted value can come to rest, and so a set of reads to taint.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Slot {
    /// Every read of the field in the program.
    Field(FieldKey),
    /// One callee's parameter, tainted inside that callee's body alone.
    Param(FuncId, usize),
    /// The result of a callee with a body, tainted at every call of it.
    Ret(FuncId),
    /// The result of one call to a bodyless callee, tainted in the body of the
    /// function making it.
    Call(FuncId, ExprId),
}

/// Memoized [`Slot`] verdicts over one `NirPackage`.
///
/// Every query reads bodies and writes none, so it shares its borrows with the
/// caller's: a pass asks while walking a body of its own, and both hold a
/// read borrow. Asking one while a write borrow is out is the caller's bug —
/// answering it with a verdict would make the analysis depend on who else held
/// a borrow.
///
/// Queries may come from several threads. A verdict is the greatest fixpoint
/// over what the slot reaches, so which query settles a slot first changes
/// nothing.
pub(super) struct SharedEscape<'a> {
    functions: &'a [FuncRef],
    type_table: &'a TypeTable,
    declarations: &'a BuiltinDeclarations,
    verdicts: Mutex<IndexMap<Slot, bool>>,
    readers: Readers,
}

impl<'a> SharedEscape<'a> {
    pub(super) fn new(project: &'a NirPackage, type_table: &'a TypeTable, exec: &Executor) -> Self {
        Self {
            functions: &project.functions,
            type_table,
            declarations: &project.builtin_declarations,
            verdicts: Mutex::default(),
            readers: Readers::new(&project.functions, type_table, exec),
        }
    }

    /// Whether a constant handed to `callee`'s parameter at `pos` may be shared
    /// by every run of the call: no write reaches it, through the callee or
    /// through anywhere the callee leaves it. `caller` and `call` say which
    /// call, in `body`.
    pub(super) fn arg_shareable(
        &self,
        body: &Body,
        (caller, call): (FuncId, ExprId),
        callee: FuncId,
        pos: usize,
    ) -> bool {
        match self.declared_arg(callee, pos, body.exprs[call].type_id) {
            Some(clauses) => {
                clauses.reads && (!clauses.hands_back || self.slot_ok(&Slot::Call(caller, call)))
            }
            None => self.slot_ok(&Slot::Param(callee, pos)),
        }
    }

    /// Whether a constant written into the field at `index` of a `holder` may
    /// be shared by every write: no write reaches it through a read of that
    /// field.
    pub(super) fn field_shareable(&self, holder: TypeId, index: u32) -> bool {
        self.slot_ok(&Slot::Field(self.field(holder, index)))
    }

    fn field(&self, holder: TypeId, index: u32) -> FieldKey {
        FieldKey {
            holder: Holder::of(self.type_table, holder),
            index,
        }
    }

    /// Settled without holding the lock: a verdict another thread publishes
    /// meanwhile is the same exact answer this one would reach.
    fn slot_ok(&self, slot: &Slot) -> bool {
        if let Some(&known) = lock(&self.verdicts).get(slot) {
            return known;
        }
        let settled = settle(
            slot,
            |s| lock(&self.verdicts).get(s).copied(),
            |s| self.own_check(s),
        );
        let holds = settled[slot];
        let mut verdicts = lock(&self.verdicts);
        for (s, verdict) in settled {
            verdicts.entry(s).or_insert(verdict);
        }
        holds
    }

    /// The slots `slot` holds only if they hold too, or `None` where a use of
    /// it is refused outright.
    fn own_check(&self, slot: &Slot) -> Option<IndexSet<Slot>> {
        let mut obligations: IndexSet<Slot> = IndexSet::default();
        for idx in self.readers.of(slot) {
            let func = self.functions[idx].borrow();
            if !self.scan_function(slot, idx, &func, &mut obligations) {
                compiler_trace!("shared_escape", "{slot:?} refused in {}", func.name);
                return None;
            }
        }
        compiler_trace!("shared_escape", "{slot:?} clear, owes {obligations:?}");
        Some(obligations)
    }

    /// Taint `func`'s body from `slot` and check every use, collecting the
    /// slots a stored tainted value raises. `false` refuses the query.
    fn scan_function(
        &self,
        slot: &Slot,
        func_idx: usize,
        func: &NirFunction,
        obligations: &mut IndexSet<Slot>,
    ) -> bool {
        let Some(body) = func.body.as_ref() else {
            return true;
        };
        let seed_field = match slot {
            Slot::Field(field) => Some(*field),
            Slot::Param(..) | Slot::Ret(_) | Slot::Call(..) => None,
        };
        let seed_callee = match slot {
            Slot::Ret(id) => Some(*id),
            Slot::Field(_) | Slot::Param(..) | Slot::Call(..) => None,
        };
        let seed_call = match slot {
            Slot::Call(_, call) => Some(*call),
            Slot::Field(_) | Slot::Param(..) | Slot::Ret(_) => None,
        };
        let mut locals: IndexSet<u32> = IndexSet::default();
        if let Slot::Param(id, pos) = slot {
            assert_eq!(
                id.index(),
                func_idx,
                "a `Param` slot seeds its owner's body alone"
            );
            // A position this body declares no parameter for is an argument
            // the walk cannot name, and an argument it cannot name is one
            // whose writes it cannot see.
            let Some(param) = func.params.get(*pos) else {
                return false;
            };
            locals.insert(param.local_index);
        }
        let mut taint = Taint {
            body,
            type_table: self.type_table,
            seed_field,
            seed_callee,
            seed_call,
            locals,
            exprs: IndexSet::default(),
        };
        taint.saturate();
        let raised_from = obligations.len();
        let ok = self.check_uses(&taint, FuncId::new(func_idx), obligations);
        // Names the body each obligation came out of, which the `FuncId` in the
        // slot itself does not.
        if obligations.len() != raised_from {
            compiler_trace!(
                "shared_escape",
                "{slot:?} through `{}` raises {:?}",
                func.name,
                &obligations.as_slice()[raised_from..]
            );
        }
        ok
    }

    /// Every use of a tainted value, refused or turned into an obligation. A
    /// `Return` hands the object to every caller, which is a slot of its own.
    fn check_uses(
        &self,
        taint: &Taint<'_>,
        owner: FuncId,
        obligations: &mut IndexSet<Slot>,
    ) -> bool {
        let body = taint.body;
        let mut ok = true;
        let mut returns_tainted = false;
        body.for_each_reachable_node(|node| {
            if !ok {
                return;
            }
            ok = match node {
                NodeRef::Stmt(s) => {
                    if let StmtKind::Return { value } = &body.stmts[s].kind
                        && value.is_some_and(|v| taint.operand(v))
                    {
                        returns_tainted = true;
                    }
                    true
                }
                NodeRef::Expr(e) => self.check_expr_use(taint, owner, e, obligations),
                NodeRef::Block(_) | NodeRef::Pat(_) => true,
            };
        });
        // A body whose last statement is its value returns without a `Return`.
        if body
            .block_tail(body.root())
            .is_some_and(|op| taint.operand(op))
        {
            returns_tainted = true;
        }
        if returns_tainted {
            obligations.insert(Slot::Ret(owner));
        }
        ok
    }

    fn check_expr_use(
        &self,
        taint: &Taint<'_>,
        owner: FuncId,
        expr: ExprId,
        obligations: &mut IndexSet<Slot>,
    ) -> bool {
        let body = taint.body;
        match &body.exprs[expr].kind {
            // Writing through a tainted place writes the shared object. The
            // test is on the place's receiver chain, not on the target itself:
            // `v.grad = …` names an `f64`, which no taint ever reaches, while
            // the `v` it writes through may be the shared object.
            ExprKind::Assign { target, value } => {
                if place_writes_taint(taint, *target) {
                    return false;
                }
                if taint.operand(*value) {
                    return match &body.exprs[*target].kind {
                        ExprKind::Local { index, .. } => taint.locals.contains(index),
                        ExprKind::FieldAccess {
                            expr, field_index, ..
                        } => {
                            let field = self.field(body.operand_type(*expr), *field_index);
                            obligations.insert(Slot::Field(field));
                            true
                        }
                        _ => false,
                    };
                }
                true
            }
            ExprKind::StructLiteral {
                struct_type,
                fields,
                ..
            } => {
                for f in fields {
                    if taint.operand(f.value) {
                        obligations.insert(Slot::Field(self.field(*struct_type, f.field_index)));
                    }
                }
                true
            }
            // A tainted value put into an array, a tuple, a variant payload or
            // a closure capture is reachable through reads this walk cannot
            // name.
            ExprKind::ArrayLiteral { elements } | ExprKind::TupleLiteral { elements } => {
                !elements.iter().any(|&e| taint.operand(e))
            }
            ExprKind::VariantConstruct { payload, .. } => !taint.operand(*payload),
            ExprKind::ClosureToCanonical { functor, .. } => !taint.operand(*functor),
            ExprKind::GlobalVarSet { value, .. } => !taint.operand(*value),
            ExprKind::IndirectCall { callee, args, .. } => {
                !taint.operand(*callee) && !args.iter().any(|&a| taint.operand(a))
            }
            ExprKind::CmRawCall { args, .. } => !args.iter().any(|&a| taint.operand(a)),
            // Handing the object to a callee is a question about that callee's
            // parameter, which [`Self::declared_arg`] answers for a bodyless
            // one and the program walk for the rest.
            ExprKind::Call { func_id, args, .. } => args
                .iter()
                .enumerate()
                .filter(|(_, a)| taint.operand(a.expr))
                .all(
                    |(pos, _)| match self.declared_arg(*func_id, pos, body.exprs[expr].type_id) {
                        Some(clauses) => {
                            // The walk already reads what the first argument
                            // hands back: see [`Taint::taints`].
                            if clauses.hands_back && pos > 0 {
                                obligations.insert(Slot::Call(owner, expr));
                            }
                            clauses.reads
                        }
                        None => {
                            obligations.insert(Slot::Param(*func_id, pos));
                            true
                        }
                    },
                ),
            _ => true,
        }
    }

    /// What the clauses of `func_id` say about the argument at `pos` of a call
    /// with a `result`; `None` where a body answers instead.
    fn declared_arg(&self, func_id: FuncId, pos: usize, result: TypeId) -> Option<ArgClauses> {
        let callee = &*self.functions[func_id.index()].borrow();
        callee
            .body
            .is_none()
            .then(|| self.clauses_at(callee, pos, result))
    }

    fn clauses_at(&self, callee: &NirFunction, pos: usize, result: TypeId) -> ArgClauses {
        // Every declaration answers the same way, wherever it comes from, from
        // what its `#[storage]` implies. Only a callee nothing describes is
        // refused.
        let reference = DeclarationLookup::from(callee);
        let declarations = self.declarations;
        if declarations.get(reference).is_none() {
            return ArgClauses::REFUSED;
        }
        // Keeping what a reference `p` points to leaves `p` alone and re-homes
        // what it holds — into another parameter, or into an owned result.
        // Either lands the elements under a name this walk never sees, so a
        // write through that name would reach the shared object's contents
        // unobserved.
        if declarations
            .retain_specs(reference)
            .any(|r| r.source == pos && r.elements)
        {
            return ArgClauses::REFUSED;
        }
        // Only a result that can hold a reference is a way out of the call. An
        // owned result is not the object given, and `part_of_args` says it may
        // be — which makes the result the caller's to account for, under
        // `Slot::Call`.
        let escapes = holds_reference(self.type_table, result);
        let hands_back = escapes
            && declarations
                .part_of_params(reference)
                .is_some_and(|params| params.contains(&pos));
        if escapes && !hands_back && !declarations.returns_owned(reference) {
            return ArgClauses::REFUSED;
        }
        ArgClauses {
            reads: declarations.reads_param(reference, pos),
            hands_back,
        }
    }
}

/// The verdict of `root` and of every node it reaches, checking only the ones
/// `known` does not answer: a node holds when nothing reachable from it
/// through `own_check`'s obligations is refused.
//
// The greatest fixpoint: a cycle carrying no refusal holds, the sound answer
// for a safety property. Each node is checked once per call.
fn settle<S: Clone + Eq + Hash>(
    root: &S,
    known: impl Fn(&S) -> Option<bool>,
    mut own_check: impl FnMut(&S) -> Option<IndexSet<S>>,
) -> IndexMap<S, bool> {
    let mut owed_by: IndexMap<S, Vec<S>> = IndexMap::default();
    let mut failing: Vec<S> = Vec::new();
    let mut reached: IndexSet<S> = IndexSet::default();
    reached.insert(root.clone());
    let mut pending = vec![root.clone()];
    while let Some(node) = pending.pop() {
        match known(&node) {
            Some(true) => {}
            Some(false) => failing.push(node),
            None => match own_check(&node) {
                None => failing.push(node),
                Some(obligations) => {
                    for next in obligations {
                        owed_by.entry(next.clone()).or_default().push(node.clone());
                        if reached.insert(next.clone()) {
                            pending.push(next);
                        }
                    }
                }
            },
        }
    }
    let mut refused: IndexSet<S> = failing.iter().cloned().collect();
    while let Some(node) = failing.pop() {
        for owner in owed_by.get(&node).into_iter().flatten() {
            if refused.insert(owner.clone()) {
                failing.push(owner.clone());
            }
        }
    }
    reached
        .into_iter()
        .map(|node| {
            let holds = !refused.contains(&node);
            (node, holds)
        })
        .collect()
}

/// Whether a callee leaves an argument and everything it holds alone, and
/// whether its result is that argument coming back.
struct ArgClauses {
    reads: bool,
    hands_back: bool,
}

impl ArgClauses {
    const REFUSED: Self = Self {
        reads: false,
        hands_back: false,
    };
}

/// The tainted expressions and locals of one body, saturated to a fixpoint.
struct Taint<'a> {
    body: &'a Body,
    type_table: &'a TypeTable,
    seed_field: Option<FieldKey>,
    seed_callee: Option<FuncId>,
    seed_call: Option<ExprId>,
    locals: IndexSet<u32>,
    exprs: IndexSet<ExprId>,
}

impl Taint<'_> {
    fn expr(&self, e: ExprId) -> bool {
        self.exprs.contains(&e)
    }

    /// A promoted operand carries no skeleton node, so it is read through the
    /// local it extracts back to, and counts as tainted where it extracts to none.
    fn operand(&self, op: Operand) -> bool {
        match op {
            Operand::Expr(e) => self.expr(e),
            Operand::Value(_) => match promoted_reference(self.body, self.type_table, op) {
                PromotedRef::None => false,
                PromotedRef::Local(l) => self.locals.contains(&l),
                PromotedRef::Unknown => true,
            },
        }
    }

    /// Re-walk the body until no new expression or local is tainted. The height
    /// of the projection chains bounds how many linear passes that takes.
    fn saturate(&mut self) {
        loop {
            let before = (self.exprs.len(), self.locals.len());
            self.pass();
            if (self.exprs.len(), self.locals.len()) == before {
                return;
            }
        }
    }

    fn pass(&mut self) {
        let body = self.body;
        let mut found_exprs: Vec<ExprId> = Vec::new();
        let mut found_locals: Vec<u32> = Vec::new();
        body.for_each_reachable_node(|node| match node {
            NodeRef::Expr(e) => {
                if !self.expr(e) && self.taints(e) {
                    found_exprs.push(e);
                }
                // A `match` arm binds from its scrutinee, so a tainted
                // scrutinee taints every name its arms bind.
                if let ExprKind::Match { expr, arms } = &body.exprs[e].kind
                    && self.operand(*expr)
                {
                    for arm in arms {
                        collect_pattern_bindings(body, arm.pattern, &mut found_locals);
                    }
                }
            }
            NodeRef::Pat(p) => {
                if let Some(seed) = self.seed_field {
                    for_each_pattern_field(body, self.type_table, p, |field, sub| {
                        if field == seed {
                            collect_pattern_bindings(body, sub, &mut found_locals);
                        }
                    });
                }
            }
            NodeRef::Stmt(s) => match &body.stmts[s].kind {
                StmtKind::Let {
                    local_index, value, ..
                } => {
                    if value.is_some_and(|v| self.operand(v)) {
                        found_locals.push(*local_index);
                    }
                }
                StmtKind::LetDestructure { pattern, value, .. } => {
                    if self.operand(*value) {
                        collect_pattern_bindings(body, *pattern, &mut found_locals);
                    }
                }
                _ => {}
            },
            NodeRef::Block(_) => {}
        });
        self.exprs.extend(found_exprs);
        self.locals.extend(found_locals);
    }

    /// Whether `e` denotes the shared object or a projection of it. A scalar
    /// result never can: it holds no reference.
    fn taints(&self, e: ExprId) -> bool {
        let body = self.body;
        if !holds_reference(self.type_table, body.exprs[e].type_id) {
            return false;
        }
        match &body.exprs[e].kind {
            ExprKind::Local { index, .. } => self.locals.contains(index),
            ExprKind::FieldAccess {
                expr, field_index, ..
            } => {
                self.seed_field.is_some_and(|seed| {
                    seed.index == *field_index
                        && seed.holder == Holder::of(self.type_table, body.operand_type(*expr))
                }) || self.operand(*expr)
            }
            ExprKind::Index { expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::Unary { expr, .. }
            | ExprKind::VariantPayload { expr, .. } => self.operand(*expr),
            // One branch is the value, so any tainted node under it is taken to
            // be it. `match_to_switch` makes a `Switch` of a dense `Match` here.
            ExprKind::LabeledBlock { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Switch { .. } => self.subtree_tainted(NodeRef::Expr(e)),
            // An accessor hands back a handle into its first argument. A bodied
            // callee is read the same way, its parameter being the real answer.
            ExprKind::Call { func_id, args, .. } => {
                self.seed_callee == Some(*func_id)
                    || self.seed_call == Some(e)
                    || args.first().is_some_and(|a| self.operand(a.expr))
            }
            // Builds a container around the object rather than naming it, so
            // the taint stops here; `check_expr_use` is what answers for it.
            ExprKind::PackedArray(_)
            | ExprKind::StructLiteral { .. }
            | ExprKind::TupleLiteral { .. }
            | ExprKind::ArrayLiteral { .. }
            | ExprKind::VariantConstruct { .. }
            | ExprKind::EnumConstruct { .. } => false,
            // `check_expr_use` refuses the query before a tainted value can
            // reach any of these, so no result of one is ever the object.
            ExprKind::GlobalVarGet { .. }
            | ExprKind::GlobalVarSet { .. }
            | ExprKind::IndirectCall { .. }
            | ExprKind::CmRawCall { .. }
            | ExprKind::ClosureToCanonical { .. }
            | ExprKind::Assign { .. } => false,
            // None of these yields a reference: the first three are scalars,
            // and a `Dead` node is never evaluated.
            ExprKind::Binary { .. }
            | ExprKind::VariantTag { .. }
            | ExprKind::VariantTest { .. }
            | ExprKind::Dead => false,
        }
    }

    /// Whether anything under `node` is tainted. The walk visits skeleton nodes,
    /// which a promoted operand is not, so each node's operands are read too.
    fn subtree_tainted(&self, node: NodeRef) -> bool {
        self.body
            .walk_nodes_under::<()>(node, |c| {
                let mut hit = matches!(c, NodeRef::Expr(e) if self.expr(e));
                self.body.for_each_operand(c, |op| hit |= self.operand(op));
                if hit {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(true)
                }
            })
            .is_some()
    }
}

/// Whether assigning to `target` writes through a tainted value: any step of
/// its receiver chain is the shared object. The target's own type says nothing
/// — a scalar field of a tainted receiver is still a write of it. Nor does its
/// own name: `x.seed = …` stores into `x` and leaves what the field held alone.
fn place_writes_taint(taint: &Taint<'_>, target: ExprId) -> bool {
    let inner = match &taint.body.exprs[target].kind {
        ExprKind::FieldAccess { expr, .. }
        | ExprKind::Index { expr, .. }
        | ExprKind::Unary { expr, .. } => *expr,
        // Filling a bare local renames, it does not write: the local the walk
        // tracks keeps naming the same object.
        ExprKind::Local { .. } => return false,
        _ => return taint.expr(target),
    };
    if taint.operand(inner) {
        return true;
    }
    inner
        .as_expr()
        .is_some_and(|e| place_writes_taint(taint, e))
}

/// What a promoted operand can hold: nothing that references the heap, one
/// local's value, or something this walk cannot name.
enum PromotedRef {
    None,
    Local(u32),
    Unknown,
}

fn promoted_reference(body: &Body, type_table: &TypeTable, op: Operand) -> PromotedRef {
    let Some(v) = op.as_value() else {
        return PromotedRef::None;
    };
    if !holds_reference(type_table, body.operand_type(op)) {
        return PromotedRef::None;
    }
    if let Some(l) = bare_promoted_local(body, op) {
        return PromotedRef::Local(l);
    }
    if body.values.kind(v).is_constant() {
        return PromotedRef::None;
    }
    PromotedRef::Unknown
}

/// Visits the fields `pat` reads, each with the sub-pattern it binds.
/// Destructuring reads a field by naming or positioning it here, leaving no
/// `ExprKind::FieldAccess` to match. A tuple's `..` only ever trails, so a
/// position is its field's index.
fn for_each_pattern_field(
    body: &Body,
    type_table: &TypeTable,
    pat: PatId,
    mut visit: impl FnMut(FieldKey, PatId),
) {
    match &body.pats[pat].kind {
        PatKind::Struct {
            struct_type,
            fields,
            ..
        } => {
            let holder = Holder::of(type_table, *struct_type);
            for field in fields {
                let index = field.field_index;
                visit(FieldKey { holder, index }, field.pattern);
            }
        }
        PatKind::Tuple(elements, _) => {
            let holder = Holder::Tuple;
            for (index, &element) in (0..).zip(elements) {
                visit(FieldKey { holder, index }, element);
            }
        }
        _ => {}
    }
}

/// What one body can read, as the sets every seed question is asked against.
#[derive(Default)]
struct BodyCensus {
    fields_read: IndexSet<FieldKey>,
    /// A field read promoted to a value is not looked into, so it counts as a
    /// read of any field.
    reads_unnamed_field: bool,
    callees: IndexSet<FuncId>,
}

impl BodyCensus {
    /// One walk answering every seed question this body will be asked.
    fn of(body: &Body, type_table: &TypeTable) -> Self {
        let mut census = Self::default();
        body.for_each_reachable_node(|node| {
            match node {
                NodeRef::Expr(e) => match &body.exprs[e].kind {
                    ExprKind::FieldAccess {
                        expr, field_index, ..
                    } => {
                        census.fields_read.insert(FieldKey {
                            holder: Holder::of(type_table, body.operand_type(*expr)),
                            index: *field_index,
                        });
                    }
                    ExprKind::Call { func_id, .. } => {
                        census.callees.insert(*func_id);
                    }
                    _ => {}
                },
                NodeRef::Pat(p) => {
                    for_each_pattern_field(body, type_table, p, |field, _| {
                        census.fields_read.insert(field);
                    });
                }
                NodeRef::Stmt(_) | NodeRef::Block(_) => {}
            }
            if !census.reads_unnamed_field {
                body.for_each_operand(node, |op| {
                    census.reads_unnamed_field |= matches!(
                        promoted_reference(body, type_table, op),
                        PromotedRef::Unknown
                    );
                });
            }
        });
        census
    }
}

/// The bodies that can read each slot, every one ascending. A body that cannot
/// is left alone, so an unrelated one never refuses a query. Built up front:
/// every slot would otherwise walk every function to ask it.
struct Readers {
    of_field: IndexMap<FieldKey, Vec<usize>>,
    /// The bodies a [`BodyCensus::reads_unnamed_field`] counts as reading any
    /// field.
    of_any_field: Vec<usize>,
    of_call: IndexMap<FuncId, Vec<usize>>,
}

impl Readers {
    fn new(functions: &[FuncRef], type_table: &TypeTable, exec: &Executor) -> Self {
        let censuses = exec.map_indices(functions.len(), |idx| {
            let func = functions[idx].borrow();
            func.body
                .as_ref()
                .map(|body| BodyCensus::of(body, type_table))
        });
        let mut readers = Self {
            of_field: IndexMap::default(),
            of_any_field: Vec::new(),
            of_call: IndexMap::default(),
        };
        for (idx, census) in censuses.into_iter().enumerate() {
            let Some(census) = census else {
                continue;
            };
            if census.reads_unnamed_field {
                readers.of_any_field.push(idx);
            }
            for field in census.fields_read {
                readers.of_field.entry(field).or_default().push(idx);
            }
            for callee in census.callees {
                readers.of_call.entry(callee).or_default().push(idx);
            }
        }
        readers
    }

    /// The bodies `slot` is asked of, ascending. A `Param` or a `Call` slot
    /// seeds its owner's body alone, there being no name for another body to
    /// match.
    fn of(&self, slot: &Slot) -> Vec<usize> {
        match slot {
            Slot::Param(id, _) | Slot::Call(id, _) => vec![id.index()],
            Slot::Ret(id) => self.of_call.get(id).cloned().unwrap_or_default(),
            Slot::Field(field) => {
                let mut bodies: Vec<usize> = self
                    .of_field
                    .get(field)
                    .into_iter()
                    .flatten()
                    .chain(&self.of_any_field)
                    .copied()
                    .collect();
                bodies.sort_unstable();
                bodies.dedup();
                bodies
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settle `root` over `graph` (`None` refuses the node), counting checks.
    fn settle_counting(
        root: u32,
        graph: &IndexMap<u32, Option<Vec<u32>>>,
        verdicts: &mut IndexMap<u32, bool>,
        checks: &mut u32,
    ) -> bool {
        if let Some(&cached) = verdicts.get(&root) {
            return cached;
        }
        let settled = settle(
            &root,
            |node| verdicts.get(node).copied(),
            |node| {
                *checks += 1;
                graph[node]
                    .as_ref()
                    .map(|next| next.iter().copied().collect())
            },
        );
        verdicts.extend(settled);
        verdicts[&root]
    }

    /// Mutually recursive functions passing one parameter around: every slot
    /// owes every other. Re-exploring the cycle per path is factorial in its size.
    fn clique(size: u32, refused: Option<u32>) -> IndexMap<u32, Option<Vec<u32>>> {
        (0..size)
            .map(|n| {
                let owes = (Some(n) != refused).then(|| (0..size).filter(|&m| m != n).collect());
                (n, owes)
            })
            .collect()
    }

    #[test]
    fn a_cycle_is_checked_once_per_node() {
        let graph = clique(12, None);
        let mut verdicts = IndexMap::default();
        let mut checks = 0;
        assert!(settle_counting(0, &graph, &mut verdicts, &mut checks));
        assert_eq!(checks, 12);
        assert!(settle_counting(7, &graph, &mut verdicts, &mut checks));
        assert_eq!(checks, 12, "the first query settled every node it reached");
    }

    #[test]
    fn a_refusal_anywhere_in_a_cycle_refuses_all_of_it() {
        let graph = clique(12, Some(11));
        let mut verdicts = IndexMap::default();
        let mut checks = 0;
        assert!(!settle_counting(0, &graph, &mut verdicts, &mut checks));
        assert_eq!(checks, 12);
        assert!(!settle_counting(5, &graph, &mut verdicts, &mut checks));
        assert_eq!(checks, 12);
    }

    #[test]
    fn only_what_reaches_a_refusal_is_refused() {
        let graph: IndexMap<u32, Option<Vec<u32>>> = [
            (0, Some(vec![1, 3])),
            (1, Some(vec![2])),
            (2, None),
            (3, Some(vec![3])),
        ]
        .into_iter()
        .collect();
        let mut verdicts = IndexMap::default();
        let mut checks = 0;
        assert!(!settle_counting(0, &graph, &mut verdicts, &mut checks));
        let expected: IndexMap<u32, bool> = [(0, false), (1, false), (2, false), (3, true)]
            .into_iter()
            .collect();
        assert_eq!(verdicts, expected);
        assert_eq!(checks, 4);
    }
}
