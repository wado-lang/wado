//! Per-function peephole rewrites for WIR: constant folding on comparisons and
//! branches, dead `If` and redundant `ValueCopy` elision, sign-extension
//! folding into loads, redundant `ref.cast` / `ref.test` removal, and
//! `local.set` + `local.get` fusion into `local.tee`. All are
//! instruction-selection-level and have no NIR analogue, the shapes they match
//! existing only after lowering.

use crate::compiler_trace;
use crate::parallel::Executor;
use crate::wir::{WirFunction, WirInstr, WirLocalId, WirLocals, WirPackage, WirType, WirTypeId};
use crate::wir_optimize::nullability::Nullability;
use crate::wir_optimize::util::{
    self, Footprint, for_each_nullable_ref_operand, is_same_free_read, is_side_effect_free,
    may_trap_in,
};
use crate::wir_visitor::{WirMutVisitor, WirRefVisitor};
use indexmap::{IndexMap, IndexSet};

/// What a propagated local's uses are replaced by.
#[derive(Clone)]
enum CopySource {
    /// `alias = source`, another local.
    Local(WirLocalId),
    /// `alias = <immediate constant>`. Terminal: nothing can invalidate it, so
    /// it needs no invariance check and ends any chain reaching it.
    Const(Box<WirInstr>),
}

/// An `i32.const` / `ref.null` and friends: no operands, no allocation, and no
/// larger than the `local.get` it replaces, so substituting one at every use
/// costs nothing in size or evaluation. `struct.new` is deliberately excluded
/// even though it is const-expressible — duplicating it would allocate once per
/// use.
fn is_immediate_const(instr: &WirInstr) -> bool {
    matches!(
        instr,
        WirInstr::I32Const(_)
            | WirInstr::I64Const(_)
            | WirInstr::F32Const(_)
            | WirInstr::F64Const(_)
            | WirInstr::RefNull { .. }
    )
}

/// Propagate trivial copies and constant bindings across a function, replacing
/// every use of `alias` and deleting the dead definition. Sound when `alias` is
/// single-def and never tee'd, `source` is invariant over the span, and the copy
/// dominates every use — together giving `alias == source` everywhere. Running
/// before SROA also lets variant SROA see casts on the original local.
pub(super) fn propagate_trivial_copies(module: &mut WirPackage, exec: &Executor) {
    exec.for_each_mut(&mut module.functions, |func| {
        let WirFunction { body, locals, .. } = func;
        propagate_copies_in_function(body, locals);
    });
}

fn propagate_copies_in_function(body: &mut [WirInstr], locals: &WirLocals) {
    // 1. Count definitions per local across the whole function.
    let mut counts: IndexMap<WirLocalId, u32> = IndexMap::default();
    let mut counter = DefCounter {
        counts: &mut counts,
    };
    counter.visit_body(body);

    // 2. Collect candidate copies `alias -> source`.
    let mut candidates: IndexMap<WirLocalId, CopySource> = IndexMap::default();
    let mut collector = CopyCollector {
        counts: &counts,
        locals,
        candidates: &mut candidates,
    };
    collector.visit_body(body);
    if candidates.is_empty() {
        return;
    }

    // 3. Drop candidates whose copy does not dominate every alias use, or
    //    whose source is not yet invariant at the copy.
    let mut disqualified: IndexSet<WirLocalId> = IndexSet::default();
    let mut defined: IndexSet<WirLocalId> = IndexSet::default();
    let mut dominance = Dominance {
        candidates: &candidates,
        locals,
        defined: &mut defined,
        disqualified: &mut disqualified,
    };
    dominance.check_body(body);
    candidates.retain(|alias, _| !disqualified.contains(alias));
    if candidates.is_empty() {
        return;
    }

    // 4. Resolve transitive chains (`a = b; b = c` makes both `a` and `b` map
    //    to `c`).
    let subst = resolve_chains(&candidates);

    // 5. Rewrite `LocalGet alias` to `LocalGet source` and delete the copies.
    apply_in_body(body, &subst);
}

/// Counts `LocalSet` / `LocalTee` / `MultiValueLocalBind` definitions per local.
struct DefCounter<'a> {
    counts: &'a mut IndexMap<WirLocalId, u32>,
}

impl WirRefVisitor for DefCounter<'_> {
    fn visit_instr(&mut self, instr: &WirInstr) {
        for local in instr.local_writes() {
            *self.counts.entry(local).or_default() += 1;
        }
        self.walk_instr(instr);
    }
}

/// Collects the copies eligible for propagation, based on the whole-function
/// definition counts: `alias = source` and `alias = local.tee source(v)`.
struct CopyCollector<'a> {
    counts: &'a IndexMap<WirLocalId, u32>,
    locals: &'a WirLocals,
    candidates: &'a mut IndexMap<WirLocalId, CopySource>,
}

impl WirRefVisitor for CopyCollector<'_> {
    fn visit_instr(&mut self, instr: &WirInstr) {
        if let &WirInstr::LocalSet {
            local: alias,
            ref value,
        } = instr
            && !self.locals.is_param(alias)
            // This is the only definition of `alias`, so every read of it
            // observes this value.
            && self.counts.get(&alias) == Some(&1)
        {
            match value.as_ref() {
                // `source` must be single-assignment, so its value is invariant
                // across the function. A parameter's incoming value is one
                // assignment, so it qualifies only with no definition.
                &WirInstr::LocalGet { local: source, .. }
                    if alias != source
                        && self
                            .counts
                            .get(&source)
                            .is_none_or(|&n| n == 1 && !self.locals.is_param(source)) =>
                {
                    self.candidates.insert(alias, CopySource::Local(source));
                }
                &WirInstr::LocalTee { local: source, .. }
                    if alias != source && self.counts.get(&source) == Some(&1) =>
                {
                    self.candidates.insert(alias, CopySource::Local(source));
                }
                konst if is_immediate_const(konst) => {
                    self.candidates
                        .insert(alias, CopySource::Const(Box::new(konst.clone())));
                }
                _ => {}
            }
        }
        self.walk_instr(instr);
    }
}

/// Structural dominance check for [`propagate_trivial_copies`]: walks in
/// execution order tracking which locals have a definition executed per scope,
/// disqualifying a copy whose `alias` is read before it or whose `source` is not
/// already dominated. `defined` is truncated back on leaving a conditional or
/// looping scope; `Seq` is straight-line, so its definitions leak to the
/// enclosing one.
struct Dominance<'a> {
    candidates: &'a IndexMap<WirLocalId, CopySource>,
    locals: &'a WirLocals,
    defined: &'a mut IndexSet<WirLocalId>,
    disqualified: &'a mut IndexSet<WirLocalId>,
}

impl Dominance<'_> {
    fn check_body(&mut self, body: &[WirInstr]) {
        for instr in body {
            self.check(instr);
        }
    }

    /// Check `body` as a scope whose definitions do not dominate what follows.
    /// `defined` is append-only within it, so a length-mark + `truncate`
    /// restores the entry scope without cloning the whole set per scope
    /// (cloning was O(N) per block → O(N²) on large bodies, #1472).
    fn check_scope(&mut self, body: &[WirInstr]) {
        let mark = self.defined.len();
        self.check_body(body);
        self.defined.truncate(mark);
    }

    fn check(&mut self, instr: &WirInstr) {
        match instr {
            &WirInstr::LocalGet { local, .. } => {
                if self.candidates.contains_key(&local) && !self.defined.contains(&local) {
                    self.disqualified.insert(local);
                }
            }
            &WirInstr::LocalSet { local, ref value } => {
                self.check(value);
                // For a candidate copy, `source` must already be invariant here:
                // its definition must dominate the copy (or it is a parameter).
                // Otherwise the copy could capture an earlier value while `source`
                // is still rewritten before the alias is read.
                if let Some(&CopySource::Local(source)) = self.candidates.get(&local)
                    && !self.locals.is_param(source)
                    && !self.defined.contains(&source)
                {
                    self.disqualified.insert(local);
                }
                self.defined.insert(local);
            }
            WirInstr::Block { body, .. } | WirInstr::Loop { body, .. } => self.check_scope(body),
            WirInstr::Seq(body) => self.check_body(body),
            WirInstr::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                self.check(condition);
                self.check_scope(then_body);
                if let Some(eb) = else_body {
                    self.check_scope(eb);
                }
            }
            // `for_each_child` visits in evaluation order, which is what dominance
            // within an expression follows.
            other => {
                other.for_each_child(&mut |child| self.check(child));
                self.defined.extend(other.local_writes());
            }
        }
    }
}

/// Collapse `a -> b -> c` chains so every alias maps to its ultimate source.
/// A constant ends a chain, so `a = b; b = 0` resolves both to `0`.
fn resolve_chains(
    candidates: &IndexMap<WirLocalId, CopySource>,
) -> IndexMap<WirLocalId, CopySource> {
    // Path-compress each alias to its ultimate source, memoizing into `subst` so
    // each chain node is walked once across all aliases. A naive per-alias walk
    // is O(N²) on a long copy chain (e.g. a large sequence-literal builder),
    // which makes large generated parsers time out at -O3 (#1472 follow-up).
    let mut subst: IndexMap<WirLocalId, CopySource> = IndexMap::default();
    for &alias in candidates.keys() {
        if subst.contains_key(&alias) {
            continue;
        }
        let mut path: Vec<WirLocalId> = Vec::new();
        let mut on_path: IndexSet<WirLocalId> = IndexSet::default();
        let mut current = alias;
        // Resolve to: an already-memoized target, a non-candidate (ultimate
        // source), or a cycle (`None` — leave the path unpropagated, sound).
        let end: Option<CopySource> = loop {
            if let Some(t) = subst.get(&current) {
                break Some(t.clone());
            }
            if on_path.contains(&current) {
                break None;
            }
            match candidates.get(&current) {
                Some(&CopySource::Local(next)) => {
                    on_path.insert(current);
                    path.push(current);
                    current = next;
                }
                Some(konst @ CopySource::Const(_)) => {
                    path.push(current);
                    break Some(konst.clone());
                }
                None => break Some(CopySource::Local(current)),
            }
        };
        if let Some(end) = end {
            for node in path {
                subst.insert(node, end.clone());
            }
        }
    }
    subst
}

fn apply_in_body(body: &mut [WirInstr], subst: &IndexMap<WirLocalId, CopySource>) {
    for instr in body.iter_mut() {
        apply_in_instr(instr, subst);
    }
}

fn apply_in_instr(instr: &mut WirInstr, subst: &IndexMap<WirLocalId, CopySource>) {
    match instr {
        // The single, trivial copy that defined this alias — now dead. A tee
        // copy keeps its source's write.
        WirInstr::LocalSet { local, value } if subst.contains_key(local) => {
            *instr = match std::mem::replace(value.as_mut(), WirInstr::Nop) {
                WirInstr::LocalTee { local, mut value } => {
                    apply_in_instr(&mut value, subst);
                    WirInstr::LocalSet { local, value }
                }
                _ => WirInstr::Nop,
            };
        }
        WirInstr::LocalGet { local, .. } => match subst.get(local) {
            Some(&CopySource::Local(source)) => *local = source,
            Some(CopySource::Const(konst)) => *instr = (**konst).clone(),
            None => {}
        },
        WirInstr::Block { body, .. } | WirInstr::Loop { body, .. } | WirInstr::Seq(body) => {
            apply_in_body(body, subst);
        }
        WirInstr::If {
            condition,
            then_body,
            else_body,
            ..
        } => {
            apply_in_instr(condition, subst);
            apply_in_body(then_body, subst);
            if let Some(eb) = else_body {
                apply_in_body(eb, subst);
            }
        }
        other => {
            other.for_each_child_mut(&mut |child| apply_in_instr(child, subst));
        }
    }
}

/// Run [`run_peephole`] over every function.
pub(super) fn run_peephole_everywhere(module: &mut WirPackage, exec: &Executor) {
    exec.for_each_mut(&mut module.functions, |func| {
        run_peephole(&mut func.body, &Nullability::new(&func.locals));
    });
}

/// Run the peephole rewrites over one function body to a fixed point. Each
/// sub-pass is a whole-tree post-order sweep, and the sequence loops until
/// nothing changes: folding a `RefTest` to a constant hands the next sub-pass a
/// dead branch. Value-copy elision runs whole-function, needing to see every
/// trailing instruction reachable after the copy, enclosing scopes included.
pub(super) fn run_peephole(instrs: &mut [WirInstr], null: &Nullability) {
    const MAX_ROUNDS: u32 = 8;
    let mut rounds = 0;
    loop {
        let mut changed = false;
        changed |= rewrite_everywhere(instrs, &mut try_fold_comparison);
        changed |= rewrite_everywhere(instrs, &mut |instr| try_eliminate_const_if(instr, null));
        changed |= rewrite_everywhere(instrs, &mut try_fold_const_branch);
        changed |= rewrite_everywhere(instrs, &mut fold_comparison_forms);
        changed |= rewrite_everywhere(instrs, &mut try_fold_branchless_increment);
        changed |= rewrite_everywhere(instrs, &mut try_drop_mask);
        changed |= rewrite_everywhere(instrs, &mut try_fold_rotate);
        changed |= rewrite_everywhere(instrs, &mut try_fold_vector_const);
        changed |= rewrite_everywhere(instrs, &mut try_fold_sign_extension);
        changed |= rewrite_everywhere(instrs, &mut |instr| try_fold_short_fill(instr, null));
        changed |= rewrite_everywhere(instrs, &mut |instr| try_simplify_ref_op(instr, null));
        changed |= rewrite_everywhere(instrs, &mut |instr| try_fold_get_of_new(instr, null));
        changed |= rewrite_everywhere(instrs, &mut |instr| {
            try_relax_gc_operands(instr, null.locals())
        });
        // Last in the round: the rules above simplify conditions and arms, and
        // one that decides the whole `if` (a `ref.test` folding to a constant)
        // must get there first — a `select` is past the reach of
        // `try_eliminate_const_if`.
        changed |= rewrite_everywhere(instrs, &mut |instr| try_select_pure_if(instr, null));
        changed |= rewrite_everywhere(instrs, &mut |instr| try_fold_boolean_select(instr, null));
        changed |= fuse_local_tees(instrs);
        if !changed {
            break;
        }
        rounds += 1;
        if rounds >= MAX_ROUNDS {
            compiler_trace!(
                "wir_peephole",
                "fixpoint cap ({MAX_ROUNDS} rounds) hit; stopping with rewrites pending"
            );
            break;
        }
    }
}

/// Apply `rewrite` at every node of every tree (post-order, so children are
/// rewritten before their parents), returning whether anything changed.
fn rewrite_everywhere(
    instrs: &mut [WirInstr],
    rewrite: &mut impl FnMut(&mut WirInstr) -> bool,
) -> bool {
    struct Driver<'a, F> {
        rewrite: &'a mut F,
        changed: bool,
    }
    impl<F: FnMut(&mut WirInstr) -> bool> WirMutVisitor for Driver<'_, F> {
        fn visit_instr(&mut self, instr: &mut WirInstr) {
            self.walk_instr(instr);
            self.changed |= (self.rewrite)(instr);
        }
    }
    let mut driver = Driver {
        rewrite,
        changed: false,
    };
    for instr in instrs.iter_mut() {
        driver.visit_instr(instr);
    }
    driver.changed
}

/// A fill of a constant length short enough to need no loop. wasmtime compiles
/// `array.fill` to a bulk operation and a loop around the store whatever the
/// length.
///
/// - `array.fill(a, 0, v, 0)` on a non-null `a` cannot trap, so it is dropped
///   with its operands where they are side-effect free and unable to trap.
/// - `array.fill(a, i, v, 1)` → `array.set(a, i, v)`. Both trap exactly when
///   `a` is null or `i >= len(a)`, and evaluate their operands in the same
///   order.
fn try_fold_short_fill(instr: &mut WirInstr, null: &Nullability) -> bool {
    let WirInstr::ArrayFill {
        type_id,
        array,
        offset,
        value,
        len,
    } = instr
    else {
        return false;
    };
    if matches!(len.as_ref(), WirInstr::I32Const(0))
        && matches!(offset.as_ref(), WirInstr::I32Const(0))
        && null.is_nonnull(array)
        && [&*array, &*value]
            .into_iter()
            .all(|dropped| is_side_effect_free(dropped) && !may_trap_in(dropped, null))
    {
        *instr = WirInstr::Nop;
        return true;
    }
    if !matches!(len.as_ref(), WirInstr::I32Const(1)) {
        return false;
    }
    *instr = WirInstr::ArraySet {
        type_id: type_id.clone(),
        array: std::mem::replace(array, Box::new(WirInstr::Nop)),
        index: std::mem::replace(offset, Box::new(WirInstr::Nop)),
        value: std::mem::replace(value, Box::new(WirInstr::Nop)),
    };
    true
}

/// `struct.get(struct.new(…), f)` → `f`'s operand: the struct is fresh, so
/// nothing wrote the field since. A reference into a variant payload leaves
/// this behind, a cell built and read back at once, often as the tail of a
/// `Seq` behind the case check. The other operands are dropped, so each must be
/// side-effect free and unable to trap.
fn try_fold_get_of_new(instr: &mut WirInstr, null: &Nullability) -> bool {
    let WirInstr::StructGet {
        type_id,
        field,
        expr,
        ..
    } = instr
    else {
        return false;
    };
    let mut tail = expr.as_mut();
    while let WirInstr::Seq(stmts) = tail {
        let Some(last) = stmts.last_mut() else {
            return false;
        };
        tail = last;
    }
    let WirInstr::StructNew {
        type_id: built,
        fields,
    } = tail
    else {
        return false;
    };
    if built != type_id {
        return false;
    }
    let index = field.index() as usize;
    let dropped_unobservable = fields.iter().enumerate().all(|(i, operand)| {
        i == index || (is_side_effect_free(operand) && !may_trap_in(operand, null))
    });
    if !dropped_unobservable {
        return false;
    }
    let value = fields.swap_remove(index);
    *tail = value;
    *instr = std::mem::replace(expr.as_mut(), WirInstr::Nop);
    true
}

/// Try to evaluate a WIR condition to a boolean constant. Looks through a
/// `BranchHint` wrapper — a hinted branch whose condition became constant
/// must still fold (the hint disappears with the branch).
fn try_fold_wir_to_bool(instr: &WirInstr) -> Option<bool> {
    match instr.peel_hint() {
        WirInstr::I32Const(v) => Some(*v != 0),
        _ => None,
    }
}

/// Replace an `If` with a constant condition by the surviving branch.
fn try_eliminate_const_if(instr: &mut WirInstr, null: &Nullability) -> bool {
    // A `select` is decidable too, and a condition can turn constant a round
    // after `try_select_pure_if` replaced a branch with one. But `select`
    // evaluates *both* arms, so the arm not taken has to be droppable on its
    // own — a `builtin::select(c, 7, 100 / zero)` traps whichever way `c` goes.
    if let WirInstr::Select {
        condition,
        if_true,
        if_false,
        ..
    } = instr
        && let Some(const_val) = try_fold_wir_to_bool(condition)
    {
        let dropped = if const_val { &**if_false } else { &**if_true };
        if !is_side_effect_free(dropped) || may_trap_in(dropped, null) {
            return false;
        }
        let taken = if const_val { if_true } else { if_false };
        *instr = std::mem::replace(taken.as_mut(), WirInstr::Nop);
        return true;
    }
    let WirInstr::If {
        condition,
        then_body,
        else_body,
        result,
    } = instr
    else {
        return false;
    };
    let Some(const_val) = try_fold_wir_to_bool(condition) else {
        return false;
    };
    if const_val {
        let then_instrs = std::mem::take(then_body);
        *instr = WirInstr::Block {
            label: None,
            result: result.clone(),
            body: then_instrs,
        };
    } else if let Some(eb) = else_body {
        let else_instrs = std::mem::take(eb);
        *instr = WirInstr::Block {
            label: None,
            result: result.clone(),
            body: else_instrs,
        };
    } else {
        *instr = WirInstr::Block {
            label: None,
            result: None,
            body: vec![WirInstr::Nop],
        };
    }
    true
}

/// Replace a branch whose target a constant decides (`br_if` on a constant
/// condition, `br_table` on a constant index) by the branch it takes.
fn try_fold_const_branch(instr: &mut WirInstr) -> bool {
    *instr = match instr {
        WirInstr::BrIf { depth, condition } => match try_fold_wir_to_bool(condition) {
            Some(true) => WirInstr::Br { depth: *depth },
            Some(false) => WirInstr::Nop,
            None => return false,
        },
        WirInstr::BrTable {
            index,
            targets,
            default,
        } => {
            let WirInstr::I32Const(k) = **index else {
                return false;
            };
            // The index is unsigned: a negative constant is past every target.
            let taken = targets.get(k.cast_unsigned() as usize).unwrap_or(default);
            WirInstr::Br { depth: *taken }
        }
        _ => return false,
    };
    true
}

/// The operands of the i32 comparison `instr` is, and what it answers on them.
pub(super) fn i32_comparison(
    instr: &WirInstr,
) -> Option<(&WirInstr, &WirInstr, fn(i32, i32) -> bool)> {
    let (l, r, op): (_, _, fn(i32, i32) -> bool) = match instr {
        WirInstr::I32Eq(l, r) => (l, r, |a, b| a == b),
        WirInstr::I32Ne(l, r) => (l, r, |a, b| a != b),
        WirInstr::I32LtS(l, r) => (l, r, |a, b| a < b),
        WirInstr::I32LeS(l, r) => (l, r, |a, b| a <= b),
        WirInstr::I32GtS(l, r) => (l, r, |a, b| a > b),
        WirInstr::I32GeS(l, r) => (l, r, |a, b| a >= b),
        WirInstr::I32LtU(l, r) => (l, r, |a, b| a.cast_unsigned() < b.cast_unsigned()),
        WirInstr::I32LeU(l, r) => (l, r, |a, b| a.cast_unsigned() <= b.cast_unsigned()),
        WirInstr::I32GtU(l, r) => (l, r, |a, b| a.cast_unsigned() > b.cast_unsigned()),
        WirInstr::I32GeU(l, r) => (l, r, |a, b| a.cast_unsigned() >= b.cast_unsigned()),
        _ => return None,
    };
    Some((l, r, op))
}

/// Fold a constant comparison (i32 and i64, all ten operators each; f32 and
/// f64, all six, as IEEE answers them) or a constant `I32Eqz` / `I64Eqz` to
/// its boolean `I32Const` result.
fn try_fold_comparison(instr: &mut WirInstr) -> bool {
    fn i32c(instr: &WirInstr) -> Option<i32> {
        match instr {
            WirInstr::I32Const(v) => Some(*v),
            _ => None,
        }
    }
    fn i64c(instr: &WirInstr) -> Option<i64> {
        match instr {
            WirInstr::I64Const(v) => Some(*v),
            _ => None,
        }
    }
    fn f32c(instr: &WirInstr) -> Option<f32> {
        match instr {
            WirInstr::F32Const(v) => Some(*v),
            _ => None,
        }
    }
    fn f64c(instr: &WirInstr) -> Option<f64> {
        match instr {
            WirInstr::F64Const(v) => Some(*v),
            _ => None,
        }
    }
    fn cmp32(l: &WirInstr, r: &WirInstr, op: fn(i32, i32) -> bool) -> Option<bool> {
        Some(op(i32c(l)?, i32c(r)?))
    }
    fn cmp64(l: &WirInstr, r: &WirInstr, op: fn(i64, i64) -> bool) -> Option<bool> {
        Some(op(i64c(l)?, i64c(r)?))
    }
    fn cmpf32(l: &WirInstr, r: &WirInstr, op: fn(f32, f32) -> bool) -> Option<bool> {
        Some(op(f32c(l)?, f32c(r)?))
    }
    fn cmpf64(l: &WirInstr, r: &WirInstr, op: fn(f64, f64) -> bool) -> Option<bool> {
        Some(op(f64c(l)?, f64c(r)?))
    }
    let folded = match instr {
        _ if let Some((l, r, op)) = i32_comparison(instr) => cmp32(l, r, op),
        // i64
        WirInstr::I64Eq(l, r) => cmp64(l, r, |a, b| a == b),
        WirInstr::I64Ne(l, r) => cmp64(l, r, |a, b| a != b),
        WirInstr::I64LtS(l, r) => cmp64(l, r, |a, b| a < b),
        WirInstr::I64LeS(l, r) => cmp64(l, r, |a, b| a <= b),
        WirInstr::I64GtS(l, r) => cmp64(l, r, |a, b| a > b),
        WirInstr::I64GeS(l, r) => cmp64(l, r, |a, b| a >= b),
        WirInstr::I64LtU(l, r) => cmp64(l, r, |a, b| a.cast_unsigned() < b.cast_unsigned()),
        WirInstr::I64LeU(l, r) => cmp64(l, r, |a, b| a.cast_unsigned() <= b.cast_unsigned()),
        WirInstr::I64GtU(l, r) => cmp64(l, r, |a, b| a.cast_unsigned() > b.cast_unsigned()),
        WirInstr::I64GeU(l, r) => cmp64(l, r, |a, b| a.cast_unsigned() >= b.cast_unsigned()),
        // f32 and f64, whose Rust operators are IEEE's as Wasm's instructions are
        WirInstr::F32Eq(l, r) => cmpf32(l, r, |a, b| a == b),
        WirInstr::F32Ne(l, r) => cmpf32(l, r, |a, b| a != b),
        WirInstr::F32Lt(l, r) => cmpf32(l, r, |a, b| a < b),
        WirInstr::F32Le(l, r) => cmpf32(l, r, |a, b| a <= b),
        WirInstr::F32Gt(l, r) => cmpf32(l, r, |a, b| a > b),
        WirInstr::F32Ge(l, r) => cmpf32(l, r, |a, b| a >= b),
        WirInstr::F64Eq(l, r) => cmpf64(l, r, |a, b| a == b),
        WirInstr::F64Ne(l, r) => cmpf64(l, r, |a, b| a != b),
        WirInstr::F64Lt(l, r) => cmpf64(l, r, |a, b| a < b),
        WirInstr::F64Le(l, r) => cmpf64(l, r, |a, b| a <= b),
        WirInstr::F64Gt(l, r) => cmpf64(l, r, |a, b| a > b),
        WirInstr::F64Ge(l, r) => cmpf64(l, r, |a, b| a >= b),
        // eqz
        WirInstr::I32Eqz(o) => i32c(o).map(|v| v == 0),
        WirInstr::I64Eqz(o) => i64c(o).map(|v| v == 0),
        _ => None,
    };
    match folded {
        Some(val) => {
            *instr = WirInstr::I32Const(i32::from(val));
            true
        }
        None => false,
    }
}

/// How a 64-bit operand holds a 32-bit value, exactly.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Widening {
    SignExtended,
    ZeroExtended,
    Promoted,
}

fn widening_of(instr: &WirInstr) -> Option<Widening> {
    match instr {
        WirInstr::I64ExtendI32S(_) => Some(Widening::SignExtended),
        WirInstr::I64ExtendI32U(_) => Some(Widening::ZeroExtended),
        WirInstr::F64PromoteF32(_) => Some(Widening::Promoted),
        _ => None,
    }
}

/// Whether `instr` is a 32-bit value under `widening`: widened by it, or a
/// constant it reproduces. Every NaN compares as any other does.
fn widens_by(instr: &WirInstr, widening: Widening) -> bool {
    match (instr, widening) {
        (WirInstr::I64Const(c), Widening::SignExtended) => i32::try_from(*c).is_ok(),
        (WirInstr::I64Const(c), Widening::ZeroExtended) => u32::try_from(*c).is_ok(),
        (WirInstr::F64Const(c), Widening::Promoted) => c.is_nan() || f64::from(*c as f32) == *c,
        _ => widening_of(instr) == Some(widening),
    }
}

/// The 32-bit value an operand `widens_by` accepts holds.
fn unwidened(instr: WirInstr) -> WirInstr {
    match instr {
        WirInstr::I64ExtendI32S(x) | WirInstr::I64ExtendI32U(x) | WirInstr::F64PromoteF32(x) => *x,
        WirInstr::I64Const(c) => WirInstr::I32Const(c as i32),
        WirInstr::F64Const(c) => WirInstr::F32Const(c as f32),
        other => unreachable!("not a widened operand: {other:?}"),
    }
}

/// Narrow a 64-bit comparison of two values widened from 32 bits the same way,
/// a constant counting as either, to the 32-bit comparison of the values. A
/// sign extension keeps both the signed and the unsigned order. A zero
/// extension keeps the unsigned order, and its results are non-negative, so the
/// signed order is that one too. A promotion keeps every value, NaN included.
fn try_narrow_widened_comparison(instr: &mut WirInstr) -> bool {
    use WirInstr as I;
    type Compare = fn(Box<WirInstr>, Box<WirInstr>) -> WirInstr;
    if let I::I64Eqz(x) = instr
        && widening_of(x).is_some()
    {
        *instr = I::I32Eqz(Box::new(unwidened(std::mem::replace(x, I::Nop))));
        return true;
    }
    // The 32-bit comparison under each widening, where one answers the same.
    let (l, r, [sign, zero, promoted]): (_, _, [Option<Compare>; 3]) = match instr {
        I::I64Eq(l, r) => (l, r, [Some(I::I32Eq), Some(I::I32Eq), None]),
        I::I64Ne(l, r) => (l, r, [Some(I::I32Ne), Some(I::I32Ne), None]),
        I::I64LtS(l, r) => (l, r, [Some(I::I32LtS), Some(I::I32LtU), None]),
        I::I64LeS(l, r) => (l, r, [Some(I::I32LeS), Some(I::I32LeU), None]),
        I::I64GtS(l, r) => (l, r, [Some(I::I32GtS), Some(I::I32GtU), None]),
        I::I64GeS(l, r) => (l, r, [Some(I::I32GeS), Some(I::I32GeU), None]),
        I::I64LtU(l, r) => (l, r, [Some(I::I32LtU), Some(I::I32LtU), None]),
        I::I64LeU(l, r) => (l, r, [Some(I::I32LeU), Some(I::I32LeU), None]),
        I::I64GtU(l, r) => (l, r, [Some(I::I32GtU), Some(I::I32GtU), None]),
        I::I64GeU(l, r) => (l, r, [Some(I::I32GeU), Some(I::I32GeU), None]),
        I::F64Eq(l, r) => (l, r, [None, None, Some(I::F32Eq)]),
        I::F64Ne(l, r) => (l, r, [None, None, Some(I::F32Ne)]),
        I::F64Lt(l, r) => (l, r, [None, None, Some(I::F32Lt)]),
        I::F64Le(l, r) => (l, r, [None, None, Some(I::F32Le)]),
        I::F64Gt(l, r) => (l, r, [None, None, Some(I::F32Gt)]),
        I::F64Ge(l, r) => (l, r, [None, None, Some(I::F32Ge)]),
        _ => return false,
    };
    let Some(widening) = widening_of(l).or_else(|| widening_of(r)) else {
        return false;
    };
    if !widens_by(l, widening) || !widens_by(r, widening) {
        return false;
    }
    let compare = match widening {
        Widening::SignExtended => sign,
        Widening::ZeroExtended => zero,
        Widening::Promoted => promoted,
    }
    .expect("an operand widens only to its comparison's type");
    let l = unwidened(std::mem::replace(l, I::Nop));
    let r = unwidened(std::mem::replace(r, I::Nop));
    *instr = compare(Box::new(l), Box::new(r));
    true
}

/// Fold an integer conversion of a constant to the converted constant.
fn try_fold_const_conversion(instr: &mut WirInstr) -> bool {
    *instr = match instr {
        WirInstr::I64ExtendI32S(x) if let WirInstr::I32Const(c) = **x => {
            WirInstr::I64Const(i64::from(c))
        }
        WirInstr::I64ExtendI32U(x) if let WirInstr::I32Const(c) = **x => {
            WirInstr::I64Const(i64::from(c.cast_unsigned()))
        }
        WirInstr::I32WrapI64(x) if let WirInstr::I64Const(c) = **x => WirInstr::I32Const(c as i32),
        _ => return false,
    };
    true
}

/// The comparison folds that read only the comparison itself: `== 0` as an
/// `eqz`, a widened comparison narrowed, an `eqz` of a comparison negated. An
/// operand converted from a constant is that constant first.
fn fold_comparison_forms(instr: &mut WirInstr) -> bool {
    let converted = try_fold_const_conversion(instr);
    let eqz = try_fold_eqz(instr);
    let narrowed = try_narrow_widened_comparison(instr);
    try_negate_eqz_comparison(instr) || narrowed || eqz || converted
}

/// Replace `I32Eq(expr, I32Const(0))`, either way round, with `I32Eqz(expr)`
/// (and the i64 variant). `!= 0` stays: `eqz(eqz(expr))` is no shorter.
fn try_fold_eqz(instr: &mut WirInstr) -> bool {
    match instr {
        WirInstr::I32Eq(l, r) => {
            if matches!(r.as_ref(), WirInstr::I32Const(0)) {
                let operand = std::mem::replace(l, Box::new(WirInstr::Nop));
                *instr = WirInstr::I32Eqz(operand);
            } else if matches!(l.as_ref(), WirInstr::I32Const(0)) {
                let operand = std::mem::replace(r, Box::new(WirInstr::Nop));
                *instr = WirInstr::I32Eqz(operand);
            } else {
                return false;
            }
            true
        }
        WirInstr::I64Eq(l, r) => {
            if matches!(r.as_ref(), WirInstr::I64Const(0)) {
                let operand = std::mem::replace(l, Box::new(WirInstr::Nop));
                *instr = WirInstr::I64Eqz(operand);
            } else if matches!(l.as_ref(), WirInstr::I64Const(0)) {
                let operand = std::mem::replace(r, Box::new(WirInstr::Nop));
                *instr = WirInstr::I64Eqz(operand);
            } else {
                return false;
            }
            true
        }
        _ => false,
    }
}

/// Fold `I32Eqz(comparison)` into the negated comparison instruction.
///
/// e.g., `i32.eqz(i32.le_s(a, b))` → `i32.gt_s(a, b)`
///
/// This saves one Wasm instruction per negated comparison, which is significant
/// in tight loops (e.g., `while x <= limit` lowers to `if !(x <= limit) break`).
/// A float's `eq` and `ne` negate each other, NaN included. Its other
/// comparisons are each false on a NaN, so their negations are no instruction,
/// and a negation of one is the second `eqz` this folds away.
pub(super) fn try_negate_eqz_comparison(instr: &mut WirInstr) -> bool {
    let WirInstr::I32Eqz(inner) = instr else {
        return false;
    };
    if let WirInstr::I32Eqz(value) = inner.as_mut()
        && is_boolean_valued(value)
    {
        *instr = std::mem::replace(value.as_mut(), WirInstr::Nop);
        return true;
    }
    // Determine which negated constructor to use based on the inner comparison.
    // Take a reference first to decide, then destructure to move operands.
    let ctor: fn(Box<WirInstr>, Box<WirInstr>) -> WirInstr = match inner.as_ref() {
        // i32 signed
        WirInstr::I32LeS(..) => WirInstr::I32GtS,
        WirInstr::I32LtS(..) => WirInstr::I32GeS,
        WirInstr::I32GeS(..) => WirInstr::I32LtS,
        WirInstr::I32GtS(..) => WirInstr::I32LeS,
        // i32 unsigned
        WirInstr::I32LeU(..) => WirInstr::I32GtU,
        WirInstr::I32LtU(..) => WirInstr::I32GeU,
        WirInstr::I32GeU(..) => WirInstr::I32LtU,
        WirInstr::I32GtU(..) => WirInstr::I32LeU,
        // i32 eq/ne
        WirInstr::I32Eq(..) => WirInstr::I32Ne,
        WirInstr::I32Ne(..) => WirInstr::I32Eq,
        // i64 signed
        WirInstr::I64LeS(..) => WirInstr::I64GtS,
        WirInstr::I64LtS(..) => WirInstr::I64GeS,
        WirInstr::I64GeS(..) => WirInstr::I64LtS,
        WirInstr::I64GtS(..) => WirInstr::I64LeS,
        // i64 unsigned
        WirInstr::I64LeU(..) => WirInstr::I64GtU,
        WirInstr::I64LtU(..) => WirInstr::I64GeU,
        WirInstr::I64GeU(..) => WirInstr::I64LtU,
        WirInstr::I64GtU(..) => WirInstr::I64LeU,
        // i64 eq/ne
        WirInstr::I64Eq(..) => WirInstr::I64Ne,
        WirInstr::I64Ne(..) => WirInstr::I64Eq,
        WirInstr::F32Eq(..) => WirInstr::F32Ne,
        WirInstr::F32Ne(..) => WirInstr::F32Eq,
        WirInstr::F64Eq(..) => WirInstr::F64Ne,
        WirInstr::F64Ne(..) => WirInstr::F64Eq,
        _ => return false,
    };
    // Extract the two operands from the inner comparison.
    let (l, r) = match inner.as_mut() {
        WirInstr::I32LeS(l, r)
        | WirInstr::I32LtS(l, r)
        | WirInstr::I32GeS(l, r)
        | WirInstr::I32GtS(l, r)
        | WirInstr::I32LeU(l, r)
        | WirInstr::I32LtU(l, r)
        | WirInstr::I32GeU(l, r)
        | WirInstr::I32GtU(l, r)
        | WirInstr::I32Eq(l, r)
        | WirInstr::I32Ne(l, r)
        | WirInstr::I64LeS(l, r)
        | WirInstr::I64LtS(l, r)
        | WirInstr::I64GeS(l, r)
        | WirInstr::I64GtS(l, r)
        | WirInstr::I64LeU(l, r)
        | WirInstr::I64LtU(l, r)
        | WirInstr::I64GeU(l, r)
        | WirInstr::I64GtU(l, r)
        | WirInstr::I64Eq(l, r)
        | WirInstr::I64Ne(l, r)
        | WirInstr::F32Eq(l, r)
        | WirInstr::F32Ne(l, r)
        | WirInstr::F64Eq(l, r)
        | WirInstr::F64Ne(l, r) => (
            std::mem::replace(l, Box::new(WirInstr::Nop)),
            std::mem::replace(r, Box::new(WirInstr::Nop)),
        ),
        _ => return false,
    };
    *instr = ctor(l, r);
    true
}

/// Fold `if bool { x += 1 }` → `x += bool` (branchless increment).
///
/// Eliminates a conditional branch in the common counting-loop pattern where a
/// boolean value gates an increment-by-one. Since the condition is guaranteed to
/// be 0 or 1, it can be added directly. `Nop`s minted by earlier sub-passes
/// around the increment are transparent.
fn try_fold_branchless_increment(instr: &mut WirInstr) -> bool {
    // Match: If { cond, then: [LocalSet(x, I32Add(LocalGet(x), I32Const(1)))], else: None }
    let WirInstr::If {
        condition,
        then_body,
        else_body: None,
        result: None,
    } = instr
    else {
        return false;
    };
    let mut stmts = then_body.iter().filter(|s| !matches!(s, WirInstr::Nop));
    let Some(&WirInstr::LocalSet { local, ref value }) = stmts.next() else {
        return false;
    };
    if stmts.next().is_some() {
        return false;
    }
    let WirInstr::I32Add(lhs, rhs) = value.as_ref() else {
        return false;
    };
    let WirInstr::LocalGet { local: got, .. } = lhs.as_ref() else {
        return false;
    };
    if *got != local {
        return false;
    }
    let WirInstr::I32Const(1) = rhs.as_ref() else {
        return false;
    };
    if !is_boolean_valued(condition.peel_hint()) {
        return false;
    }
    // `x + cond` reads `x` before `cond` runs, where the `if` read it after.
    let get = Box::new(WirInstr::LocalGet {
        local,
        result_ty: WirType::I32,
    });
    if Footprint::writes(condition.peel_hint()).overlaps(&Footprint::reads(&get)) {
        return false;
    }
    // Transform: x = x + condition. The branch is gone, so a branch hint on
    // the condition is dropped rather than kept around the added operand.
    let mut cond = std::mem::replace(condition, Box::new(WirInstr::Nop));
    cond.take_branch_hint();
    *instr = WirInstr::LocalSet {
        local,
        value: Box::new(WirInstr::I32Add(get, cond)),
    };
    true
}

/// The one value an `if`-arm body yields, ignoring the `Nop`s earlier
/// sub-passes leave behind.
fn sole_arm_value(body: &[WirInstr]) -> Option<&WirInstr> {
    let mut values = body.iter().filter(|s| !matches!(s, WirInstr::Nop));
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

/// Nodes in `instr`'s sub-tree, capped at `budget` — an arm larger than that is
/// not worth speculating even when it is safe to.
fn within_node_budget(instr: &WirInstr, budget: u32) -> bool {
    let mut count = 0;
    fn walk(instr: &WirInstr, count: &mut u32, budget: u32) -> bool {
        *count += 1;
        if *count > budget {
            return false;
        }
        instr.all_children(|child| walk(child, count, budget))
    }
    walk(instr, &mut count, budget)
}

/// The nodes an arm [`try_select_pure_if`] speculates may hold.
pub(crate) const SPECULATED_ARM_NODES: u32 = 5;

/// Fold `if c { a } else { b }` → `select(c, a, b)` for two cheap, pure,
/// trap-free arms — the branchless form of a value-producing `if`.
///
/// The WIR dual of `nir/select_lowering`, which cannot see the shape: `&&` /
/// `||` stay one `Binary` node through NIR and become a value-producing `if`
/// only when `wir_build::emit_binary_wir` lowers the short-circuit.
///
/// `select` evaluates both arms, so both must be observation-free and unable to
/// trap; the node budget keeps the speculated work smaller than the branch it
/// replaces. It also evaluates them *before* its condition — Wasm pops the
/// condition last — so the condition must write nothing they read.
fn try_select_pure_if(instr: &mut WirInstr, null: &Nullability) -> bool {
    let WirInstr::If {
        condition,
        result: Some(ty),
        then_body,
        else_body: Some(else_body),
    } = instr
    else {
        return false;
    };
    // A `select` operand is one value on the stack: reference results would
    // need the typed form and buy nothing here, where the win is a straightened
    // scalar condition.
    if !matches!(
        ty,
        WirType::I32 | WirType::I64 | WirType::F32 | WirType::F64
    ) {
        return false;
    }
    // A decided condition is `try_eliminate_const_if`'s to fold away entirely.
    if matches!(condition.peel_hint(), WirInstr::I32Const(_)) {
        return false;
    }
    let (Some(a), Some(b)) = (sole_arm_value(then_body), sole_arm_value(else_body)) else {
        return false;
    };
    let cond_writes = Footprint::writes(condition.peel_hint());
    let arm_ok = |arm: &WirInstr| {
        is_side_effect_free(arm)
            && !may_trap_in(arm, null)
            && within_node_budget(arm, SPECULATED_ARM_NODES)
            && !cond_writes.overlaps(&Footprint::reads(arm))
    };
    if !arm_ok(a) || !arm_ok(b) {
        return false;
    }
    let ty = ty.clone();
    let if_true = Box::new(a.clone());
    let if_false = Box::new(b.clone());
    let mut cond = std::mem::replace(condition, Box::new(WirInstr::Nop));
    // The branch is gone, so its hint has nothing left to describe.
    cond.take_branch_hint();
    *instr = WirInstr::Select {
        condition: cond,
        if_true,
        if_false,
        ty: Some(ty),
    };
    true
}

/// Fold a `select` over 0/1 values into the connective it computes:
/// `select(c, x, 0)` is `c & x`, `select(c, 1, x)` is `c | x`.
fn try_fold_boolean_select(instr: &mut WirInstr, null: &Nullability) -> bool {
    let WirInstr::Select {
        condition,
        if_true,
        if_false,
        ty: Some(WirType::I32),
    } = instr
    else {
        return false;
    };
    let (build, other): (fn(Box<WirInstr>, Box<WirInstr>) -> WirInstr, &WirInstr) =
        match (if_true.as_ref(), if_false.as_ref()) {
            (x, WirInstr::I32Const(0)) => (WirInstr::I32And, x),
            (WirInstr::I32Const(1), x) => (WirInstr::I32Or, x),
            _ => return false,
        };
    // The connective evaluates `x` after `c`, where the `select` evaluated it before.
    if !is_boolean_valued(condition.peel_hint())
        || !is_boolean_valued(other)
        || !is_side_effect_free(other)
        || may_trap_in(other, null)
        || Footprint::writes(condition.peel_hint()).overlaps(&Footprint::reads(other))
    {
        return false;
    }
    let other = Box::new(other.clone());
    let mut cond = std::mem::replace(condition, Box::new(WirInstr::Nop));
    cond.take_branch_hint();
    *instr = build(cond, other);
    true
}

/// Returns the upper bound (exclusive) of values this instruction can produce,
/// when that bound is a power of two. Used to drop redundant bitmasks that do
/// not change the value.
///
/// - `I32Load8U` / `I32Load16U` zero-extend from memory and are always in the
///   8-bit / 16-bit unsigned range.
/// - `ArrayGet` on a packed `u8` / `u16` array field returns a zero-extended
///   byte / short.
/// - `I32And` with a constant mask bounds the result to `mask + 1`.
/// - A remainder by a constant `k` is below `k`, a right shift by `n` clears
///   the top `n` bits, and a sum is one bit wider than its wider operand.
fn unsigned_bit_width(instr: &WirInstr) -> Option<u32> {
    if is_boolean_valued(instr) {
        return Some(1);
    }
    match instr {
        WirInstr::I32Load8U { .. } => Some(8),
        WirInstr::I32Load16U { .. } => Some(16),
        WirInstr::ArrayGet {
            result_ty: WirType::U8 | WirType::Bool,
            ..
        } => Some(8),
        WirInstr::ArrayGet {
            result_ty: WirType::U16,
            ..
        } => Some(16),
        WirInstr::I32Const(_) | WirInstr::I64Const(_) => {
            u64::try_from(const_int(instr)?).ok().map(u64::bit_width)
        }
        WirInstr::LocalTee { value, .. } => unsigned_bit_width(value),
        WirInstr::I32And(l, r) | WirInstr::I64And(l, r) => {
            // Result is bounded by the narrower of the two operands' masks.
            let lw = unsigned_bit_width(l);
            let rw = unsigned_bit_width(r);
            match (lw, rw) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            }
        }
        WirInstr::I32Or(l, r)
        | WirInstr::I32Xor(l, r)
        | WirInstr::I64Or(l, r)
        | WirInstr::I64Xor(l, r) => Some(unsigned_bit_width(l)?.max(unsigned_bit_width(r)?)),
        WirInstr::I32Add(l, r) => sum_width(32, l, r),
        WirInstr::I64Add(l, r) => sum_width(64, l, r),
        // A divisor `const_int` reads as negative is a huge unsigned one, which
        // bounds nothing.
        WirInstr::I32RemU(_, k) | WirInstr::I64RemU(_, k) => Some(
            u64::try_from(const_int(k)?)
                .ok()?
                .checked_sub(1)?
                .bit_width(),
        ),
        WirInstr::I32ShrU(x, n) => shifted_width(32, x, n),
        WirInstr::I64ShrU(x, n) => shifted_width(64, x, n),
        WirInstr::I32WrapI64(x) => unsigned_bit_width(x).filter(|w| *w <= 32),
        WirInstr::I64ExtendI32U(x) => Some(unsigned_bit_width(x).unwrap_or(32)),
        _ => None,
    }
}

/// The width of `l + r` where it cannot wrap past `width` bits.
fn sum_width(width: u32, l: &WirInstr, r: &WirInstr) -> Option<u32> {
    let sum = unsigned_bit_width(l)?.max(unsigned_bit_width(r)?) + 1;
    (sum <= width).then_some(sum)
}

/// The width of `x >>u n` for a constant `n`, which Wasm reduces mod `width`.
fn shifted_width(width: u32, x: &WirInstr, n: &WirInstr) -> Option<u32> {
    let shift = u32::try_from(const_int(n)? & i64::from(width - 1)).unwrap();
    let remaining = width - shift;
    Some(unsigned_bit_width(x).map_or(remaining, |w| w.saturating_sub(shift)))
}

/// Fold `x << n | x >>u W - n`, and its mirror, to a rotate. Wasm reduces a
/// shift count mod `W`, so `x >>u W - 0` is `x >>u 0`: the identity holds for
/// every `n`, zero included, and needs no guard.
fn try_fold_rotate(instr: &mut WirInstr) -> bool {
    // `|` is commutative, so either operand may carry the left shift.
    let matched = match &*instr {
        WirInstr::I32Or(l, r) | WirInstr::I64Or(l, r) => {
            rotate_from_halves(l, r).or_else(|| rotate_from_halves(r, l))
        }
        _ => return false,
    };
    let Some(rotate) = matched else {
        return false;
    };
    *instr = rotate;
    true
}

/// `shl | shru` is a left rotate and `shru | shl` a right one, in both cases by
/// the amount the first half names.
fn rotate_from_halves(a: &WirInstr, b: &WirInstr) -> Option<WirInstr> {
    type Build = fn(Box<WirInstr>, Box<WirInstr>) -> WirInstr;
    let (width, value, amount, reread, complement, build): (i64, _, _, _, _, Build) = match (a, b) {
        (WirInstr::I32Shl(v, n), WirInstr::I32ShrU(w, m)) => (32, v, n, w, m, WirInstr::I32Rotl),
        (WirInstr::I32ShrU(v, n), WirInstr::I32Shl(w, m)) => (32, v, n, w, m, WirInstr::I32Rotr),
        (WirInstr::I64Shl(v, n), WirInstr::I64ShrU(w, m)) => (64, v, n, w, m, WirInstr::I64Rotl),
        (WirInstr::I64ShrU(v, n), WirInstr::I64Shl(w, m)) => (64, v, n, w, m, WirInstr::I64Rotr),
        _ => return None,
    };
    if !is_same_free_read(value, reread) || !is_width_complement(width, amount, complement) {
        return None;
    }
    Some(build(
        Box::new(value.as_ref().clone()),
        Box::new(amount.as_ref().clone()),
    ))
}

/// `complement` is `width - amount`, written either as the subtraction itself
/// or as two constants that add up to the width. Both constants are whatever
/// the source wrote, so the sum is taken under an overflow check.
fn is_width_complement(width: i64, amount: &WirInstr, complement: &WirInstr) -> bool {
    if let (Some(n), Some(m)) = (const_int(amount), const_int(complement)) {
        return n >= 0 && m >= 0 && n.checked_add(m) == Some(width);
    }
    match complement {
        WirInstr::I32Sub(w, n) | WirInstr::I64Sub(w, n) => {
            const_int(w) == Some(width) && is_same_free_read(n, amount)
        }
        _ => false,
    }
}

fn const_int(instr: &WirInstr) -> Option<i64> {
    match instr {
        WirInstr::I32Const(v) => Some(i64::from(*v)),
        WirInstr::I64Const(v) => Some(*v),
        _ => None,
    }
}

/// The bit pattern a constant lane value holds, kept to `width` bits. A narrow
/// integer lane takes its constant as `i32` and keeps the low bits, as Wasm
/// does.
fn const_lane_bits(width: u32, value: &WirInstr) -> Option<u128> {
    debug_assert!(matches!(width, 8 | 16 | 32 | 64), "a v128 lane width");
    let mask = (1u128 << width) - 1;
    let bits = match value {
        WirInstr::I32Const(v) => u128::from(*v as u32),
        WirInstr::I64Const(v) => u128::from(*v as u64),
        WirInstr::F32Const(v) => u128::from(v.to_bits()),
        WirInstr::F64Const(v) => u128::from(v.to_bits()),
        _ => return None,
    };
    Some(bits & mask)
}

/// `(lane width, lane value)` of a splat, or `(lane width, lane index, vector,
/// lane value)` of a lane replacement — the two steps a vector literal lowers
/// to.
enum LaneBuild<'a> {
    Splat(u32, &'a WirInstr),
    Replace(u32, u8, &'a WirInstr, &'a WirInstr),
}

fn lane_build(instr: &WirInstr) -> Option<LaneBuild<'_>> {
    Some(match instr {
        WirInstr::I8x16Splat(v) => LaneBuild::Splat(8, v),
        WirInstr::I16x8Splat(v) => LaneBuild::Splat(16, v),
        WirInstr::I32x4Splat(v) | WirInstr::F32x4Splat(v) => LaneBuild::Splat(32, v),
        WirInstr::I64x2Splat(v) | WirInstr::F64x2Splat(v) => LaneBuild::Splat(64, v),
        WirInstr::I8x16ReplaceLane(lane, vec, v) => LaneBuild::Replace(8, *lane, vec, v),
        WirInstr::I16x8ReplaceLane(lane, vec, v) => LaneBuild::Replace(16, *lane, vec, v),
        WirInstr::I32x4ReplaceLane(lane, vec, v) | WirInstr::F32x4ReplaceLane(lane, vec, v) => {
            LaneBuild::Replace(32, *lane, vec, v)
        }
        WirInstr::I64x2ReplaceLane(lane, vec, v) | WirInstr::F64x2ReplaceLane(lane, vec, v) => {
            LaneBuild::Replace(64, *lane, vec, v)
        }
        _ => return None,
    })
}

/// The constant a lane-by-lane build evaluates to, or `None` where any lane is
/// not a constant. `written` is the local the enclosing `local.set` /
/// `local.tee` assigns, if any: a step of the chain writing that same local is
/// a dead store — the enclosing write replaces it, and only the chain itself
/// reads it in between — so the fold may drop it.
fn const_vector(instr: &WirInstr, written: Option<WirLocalId>) -> Option<u128> {
    if let WirInstr::V128Const(bits) = instr {
        return Some(*bits as u128);
    }
    if let WirInstr::LocalTee { local, value } = instr {
        if Some(*local) != written {
            return None;
        }
        return const_vector(value, written);
    }
    match lane_build(instr)? {
        LaneBuild::Splat(width, value) => {
            let lane = const_lane_bits(width, value)?;
            Some((0..128 / width).fold(0u128, |bits, slot| bits | lane << (slot * width)))
        }
        LaneBuild::Replace(width, lane, vec, value) => {
            let bits = const_vector(vec, written)?;
            let shift = u32::from(lane) * width;
            let mask = ((1u128 << width) - 1) << shift;
            Some((bits & !mask) | const_lane_bits(width, value)? << shift)
        }
    }
}

/// Fold a vector built lane by lane out of constants — what a vector literal
/// lowers to — into one `v128.const`.
fn try_fold_vector_const(instr: &mut WirInstr) -> bool {
    let folded = match &*instr {
        WirInstr::LocalSet { local, value } | WirInstr::LocalTee { local, value } => {
            const_vector(value, Some(*local))
        }
        built => const_vector(built, None),
    };
    let Some(folded) = folded else {
        return false;
    };
    let value = match instr {
        WirInstr::LocalSet { value, .. } | WirInstr::LocalTee { value, .. } => &mut **value,
        built => built,
    };
    if matches!(value, WirInstr::V128Const(_)) {
        return false;
    }
    *value = WirInstr::V128Const(folded as i128);
    true
}

/// Remove a redundant `x & ((1 << n) - 1)` mask when `x` is already known to
/// fit in `n` bits (e.g., the result of a zero-extending load or packed array
/// read). The Wasm backend re-introduces truncation on stores into packed
/// storage, so the mask is pure overhead.
fn try_drop_mask(instr: &mut WirInstr) -> bool {
    // Match `I32And(expr, I32Const(mask))` or the symmetric form, where `mask`
    // is `2^n - 1` and `expr` already fits in `n` bits.
    let WirInstr::I32And(l, r) = instr else {
        return false;
    };
    let (value_box, mask) = match (l.as_ref(), r.as_ref()) {
        (_, WirInstr::I32Const(v)) => (l, *v),
        (WirInstr::I32Const(v), _) => (r, *v),
        _ => return false,
    };
    let Some(mask_bits) = power_of_two_minus_one_width(mask) else {
        return false;
    };
    let Some(value_bits) = unsigned_bit_width(value_box.as_ref()) else {
        return false;
    };
    if value_bits > mask_bits {
        return false;
    }
    *instr = std::mem::replace(value_box.as_mut(), WirInstr::Nop);
    true
}

/// If `v` has the form `2^n - 1` with `1 <= n <= 31`, return `n`.
fn power_of_two_minus_one_width(v: i32) -> Option<u32> {
    if v <= 0 {
        return None;
    }
    let u = v as u32;
    let bits = u.count_ones();
    if bits == u.bit_width() {
        Some(bits)
    } else {
        None
    }
}

/// Returns true if the instruction is guaranteed to produce 0 or 1.
fn is_boolean_valued(instr: &WirInstr) -> bool {
    if let WirInstr::I32And(l, r) | WirInstr::I32Or(l, r) | WirInstr::I32Xor(l, r) = instr {
        return is_boolean_valued(l) && is_boolean_valued(r);
    }
    // A sequence's value is its last instruction's.
    if let WirInstr::Seq(instrs) = instr {
        return instrs.last().is_some_and(is_boolean_valued);
    }
    matches!(
        instr,
        // Integer comparisons
        WirInstr::I32Eq(..)
            | WirInstr::I32Ne(..)
            | WirInstr::I32LtS(..)
            | WirInstr::I32LtU(..)
            | WirInstr::I32GtS(..)
            | WirInstr::I32GtU(..)
            | WirInstr::I32LeS(..)
            | WirInstr::I32LeU(..)
            | WirInstr::I32GeS(..)
            | WirInstr::I32GeU(..)
            | WirInstr::I64Eq(..)
            | WirInstr::I64Ne(..)
            | WirInstr::I64LtS(..)
            | WirInstr::I64LtU(..)
            | WirInstr::I64GtS(..)
            | WirInstr::I64GtU(..)
            | WirInstr::I64LeS(..)
            | WirInstr::I64LeU(..)
            | WirInstr::I64GeS(..)
            | WirInstr::I64GeU(..)
            // Float comparisons
            | WirInstr::F32Eq(..)
            | WirInstr::F32Ne(..)
            | WirInstr::F32Lt(..)
            | WirInstr::F32Gt(..)
            | WirInstr::F32Le(..)
            | WirInstr::F32Ge(..)
            | WirInstr::F64Eq(..)
            | WirInstr::F64Ne(..)
            | WirInstr::F64Lt(..)
            | WirInstr::F64Gt(..)
            | WirInstr::F64Le(..)
            | WirInstr::F64Ge(..)
            | WirInstr::I32Const(0 | 1)
            // Eqz / null checks
            | WirInstr::I32Eqz(..)
            | WirInstr::I64Eqz(..)
            | WirInstr::RefIsNull(..)
            | WirInstr::RefTest { .. }
            // Bool array element (packed i8 with values 0 or 1)
            | WirInstr::ArrayGet {
                result_ty: WirType::Bool,
                ..
            }
    )
}

/// Fold an integer sign-extension into a cheaper equivalent: over an unsigned
/// load it collapses into the signed load, over an already-extended value it is
/// idempotent (as is a wider extension over a narrower one, whose result already
/// fits), and over a mask whose low bits are all set the mask is dead, since the
/// extension inspects only those bits.
fn try_fold_sign_extension(instr: &mut WirInstr) -> bool {
    // The width (in bits) this sign extension reads from: 8 or 16.
    let width = match instr {
        WirInstr::I32Extend8S(_) => 8,
        WirInstr::I32Extend16S(_) => 16,
        _ => return false,
    };
    let (WirInstr::I32Extend8S(inner) | WirInstr::I32Extend16S(inner)) = instr else {
        return false;
    };

    // Step 1 goes first so step 2 still sees an exposed load/extend:
    // `extend8_s((load8_u a) & 0xFF)` → `extend8_s(load8_u a)` → `load8_s a`.
    let mut changed = drop_low_bits_masks(inner, width);

    // Step 2: collapse the (possibly newly exposed) inner load/extend.
    match inner.as_mut() {
        // Unsigned load + sign-extend → signed load.
        WirInstr::I32Load8U {
            memory,
            offset,
            align,
            addr,
        } if width == 8 => {
            let addr = std::mem::replace(addr, Box::new(WirInstr::Nop));
            *instr = WirInstr::I32Load8S {
                memory: *memory,
                offset: *offset,
                align: *align,
                addr,
            };
            changed = true;
        }
        WirInstr::I32Load16U {
            memory,
            offset,
            align,
            addr,
        } if width == 16 => {
            let addr = std::mem::replace(addr, Box::new(WirInstr::Nop));
            *instr = WirInstr::I32Load16S {
                memory: *memory,
                offset: *offset,
                align: *align,
                addr,
            };
            changed = true;
        }
        // Re-extending an already-signed value is a no-op: at the same width
        // it is plain idempotence, and `extend16_s` over an 8-bit-extended
        // value leaves it unchanged (the value already lies in `[-128, 127]`,
        // within the 16-bit signed range).
        WirInstr::I32Load8S { .. } | WirInstr::I32Extend8S(_) => {
            *instr = std::mem::replace(inner.as_mut(), WirInstr::Nop);
            changed = true;
        }
        WirInstr::I32Load16S { .. } | WirInstr::I32Extend16S(_) if width == 16 => {
            *instr = std::mem::replace(inner.as_mut(), WirInstr::Nop);
            changed = true;
        }
        _ => {}
    }
    changed
}

/// Strip every `x & mask` around `value` whose mask keeps the low `width` bits,
/// for a reader that sees only those bits.
fn drop_low_bits_masks(value: &mut WirInstr, width: u32) -> bool {
    let mut changed = false;
    while let WirInstr::I32And(l, r) = value {
        let kept = match (l.as_ref(), r.as_ref()) {
            (_, WirInstr::I32Const(m)) if low_bits_all_set(*m, width) => l,
            (WirInstr::I32Const(m), _) if low_bits_all_set(*m, width) => r,
            _ => break,
        };
        *value = std::mem::replace(kept.as_mut(), WirInstr::Nop);
        changed = true;
    }
    changed
}

/// True if the low `width` bits of `mask` are all set, so a `& mask` preserves
/// every bit a `width`-bit reader sees.
fn low_bits_all_set(mask: i32, width: u32) -> bool {
    let low = (1u32 << width) - 1;
    (mask.cast_unsigned() & low) == low
}

/// The statically known GC reference type `(type_id, nullable)` an instruction
/// produces, when the WIR carries enough information to be certain.
fn static_ref_type(instr: &WirInstr) -> Option<(WirTypeId, bool)> {
    match instr {
        WirInstr::LocalGet { result_ty, .. }
        | WirInstr::GlobalGet { result_ty, .. }
        | WirInstr::StructGet { result_ty, .. }
        | WirInstr::ArrayGet { result_ty, .. } => match result_ty {
            WirType::Ref { type_id, nullable } => Some((type_id.clone(), *nullable)),
            _ => None,
        },
        WirInstr::StructNew { type_id, .. }
        | WirInstr::ArrayNew { type_id, .. }
        | WirInstr::ArrayNewDefault { type_id, .. }
        | WirInstr::ArrayNewData { type_id, .. }
        | WirInstr::ArrayNewFixed { type_id, .. } => Some((type_id.clone(), false)),
        WirInstr::RefCast {
            type_id, nullable, ..
        } => Some((type_id.clone(), *nullable)),
        WirInstr::RefAsNonNull(inner) => static_ref_type(inner).map(|(t, _)| (t, false)),
        _ => None,
    }
}

/// Eliminate a `ref.cast` / `ref.test` made redundant by the WIR static type,
/// and fold a `ref.is_null` of a `ref.null` to `1`. A cast to a type the
/// operand already has is the identity, collapsing to the operand or to
/// `ref.as_non_null` over a nullable source; a test that cannot fail folds to
/// `1`, if dropping the operand is observably safe. Only exact
/// `type_id` matches count — supertype narrowing is left alone.
fn try_simplify_ref_op(instr: &mut WirInstr, null: &Nullability) -> bool {
    match instr {
        WirInstr::RefCast {
            type_id,
            nullable,
            expr,
        } => {
            let Some((src_id, src_nullable)) = static_ref_type(expr) else {
                return false;
            };
            if src_id != *type_id {
                return false;
            }
            let inner = std::mem::replace(expr.as_mut(), WirInstr::Nop);
            if !*nullable && src_nullable {
                // The cast still asserts non-null; preserve that as
                // `ref.as_non_null` (cleanup elides it if the source is
                // already statically non-null).
                *instr = WirInstr::RefAsNonNull(Box::new(inner));
            } else {
                *instr = inner;
            }
            true
        }
        WirInstr::RefIsNull(expr) if matches!(**expr, WirInstr::RefNull { .. }) => {
            *instr = WirInstr::I32Const(1);
            true
        }
        WirInstr::RefTest {
            type_id,
            nullable,
            expr,
        } => {
            let Some((src_id, src_nullable)) = static_ref_type(expr) else {
                return false;
            };
            // The test always succeeds when the value is exactly `$type_id`
            // and either non-null or the test accepts null.
            let always_true = src_id == *type_id && (!src_nullable || *nullable);
            if always_true && is_side_effect_free(expr) && !may_trap_in(expr, null) {
                *instr = WirInstr::I32Const(1);
                return true;
            }
            false
        }
        _ => false,
    }
}

/// How far a set-then-get fusion reaches.
#[derive(Clone, Copy)]
enum TeeReach<'a> {
    /// What the peephole folds read: a scalar local, never inside control
    /// flow. The passes after the round (copy propagation, variant-slot
    /// flattening, branch-hint inference) match the unfused shapes of the rest.
    Fold,
    /// Every local, into any first-evaluated position outside a nested scope,
    /// past the siblings [`Passable`] allows, asking the function's
    /// nullability which of them may trap.
    Final(&'a Nullability<'a>),
}

/// Run [`fuse_local_tee`] on every statement list in the trees, so a chain of
/// writes to one local becomes one tree for the folds above.
fn fuse_local_tees(instrs: &mut [WirInstr]) -> bool {
    let mut fuser = TeeFuser {
        reach: TeeReach::Fold,
        only: None,
        changed: false,
    };
    for instr in instrs.iter_mut() {
        fuser.visit_instr(instr);
    }
    fuser.changed | fuse_local_tee(instrs, TeeReach::Fold, None)
}

/// Fuse every set-then-get pair left, as the last rewrite before the locals
/// are settled: a tee hides the copy it replaces from every pass before.
pub(super) fn fuse_remaining_local_tees(module: &mut WirPackage, exec: &Executor) {
    exec.for_each_mut(&mut module.functions, |func| {
        TeeFuser {
            reach: TeeReach::Final(&Nullability::new(&func.locals)),
            only: None,
            changed: false,
        }
        .visit_body(&mut func.body);
    });
}

/// Fold the comparisons a forwarded or dropped local left: an `eqz(comparison)`,
/// as a `!cond` over a CSE'd condition does once the condition lands in it; a
/// 64-bit comparison of a local that held a widened 32-bit value; and a
/// constant a later pass widened, as the unroller does a constant bound.
pub(super) fn fold_forwarded_comparisons(module: &mut WirPackage, exec: &Executor) {
    exec.for_each_mut(&mut module.functions, |func| {
        rewrite_everywhere(&mut func.body, &mut fold_comparison_forms);
    });
}

/// Fuse the set-then-get pairs of the locals read once, which leaves a tee
/// nothing reads for dead-store elimination to take back to its value. Before
/// `coalesce_locals`, since the local goes and so hides no copy, while one
/// merged into a live range is read elsewhere and keeps its tee.
pub(super) fn fuse_once_read_local_tees(module: &mut WirPackage, exec: &Executor) {
    exec.for_each_mut(&mut module.functions, |func| {
        let body = &mut func.body;
        let mut reads = IndexMap::default();
        for instr in body.iter() {
            util::count_local_gets(instr, &mut reads);
        }
        let once: IndexSet<WirLocalId> = reads
            .into_iter()
            .filter_map(|(local, n)| (n == 1).then_some(local))
            .collect();
        TeeFuser {
            reach: TeeReach::Final(&Nullability::new(&func.locals)),
            only: Some(&once),
            changed: false,
        }
        .visit_body(body);
    });
}

/// Fuses in every statement list, dropping the `Nop` each fusion leaves.
struct TeeFuser<'a> {
    reach: TeeReach<'a>,
    /// The locals to fuse, where not every one.
    only: Option<&'a IndexSet<WirLocalId>>,
    changed: bool,
}

impl WirMutVisitor for TeeFuser<'_> {
    fn visit_body(&mut self, body: &mut Vec<WirInstr>) {
        self.walk_body(body);
        if fuse_local_tee(body, self.reach, self.only) {
            self.changed = true;
            body.retain(|instr| !matches!(instr, WirInstr::Nop));
        }
    }
}

/// Fuse a `local.set` with the next statement's first-evaluated `local.get` of
/// the same local into one `local.tee`, dropping the read. Order is preserved:
/// the set value moves to the tee site, the first thing the consumer runs.
fn fuse_local_tee(
    instrs: &mut [WirInstr],
    reach: TeeReach,
    only: Option<&IndexSet<WirLocalId>>,
) -> bool {
    let mut changed = false;
    // The first statement after `i` that is not a `Nop`, kept as the sweep
    // moves back rather than found again past every `Nop` a fusion left.
    let mut next = None;
    // Last first: a set fused into the instruction after it leaves that
    // instruction next to the set before, `$a = x; $b = y; f($a, $b)` too.
    for i in (0..instrs.len()).rev() {
        let consumer = next;
        if !matches!(instrs[i], WirInstr::Nop) {
            next = Some(i);
        }
        let &WirInstr::LocalSet { local, .. } = &instrs[i] else {
            continue;
        };
        if only.is_some_and(|only| !only.contains(&local)) {
            continue;
        }
        let Some(consumer) = consumer else {
            continue;
        };
        let WirInstr::LocalSet { value, .. } = &instrs[i] else {
            unreachable!("matched a local.set above");
        };
        let passes = Passable::of(reach, value);
        if !leftmost_leaf_is_local_get(&instrs[consumer], local, reach, &passes) {
            continue;
        }
        let value = match &mut instrs[i] {
            WirInstr::LocalSet { value, .. } => std::mem::replace(value, Box::new(WirInstr::Nop)),
            _ => unreachable!(),
        };
        let mut slot = Some(value);
        let fused =
            fuse_into_leftmost_leaf(&mut instrs[consumer], local, &mut slot, reach, &passes);
        debug_assert!(fused, "leftmost check and fuse must agree");
        instrs[i] = WirInstr::Nop;
        next = Some(consumer);
        changed = true;
    }
    changed
}

/// What a subtree must not do for the set's value to move past it: a subtree
/// that changes nothing and reads neither the local nor what the value writes
/// gives the same answer run before the value as after it. A trap is seen too,
/// so a subtree that may trap is passed only by a value that has no effect and
/// cannot trap. A value that never finishes passes none: what follows it is
/// unreachable, so a local read there need not be assigned. Only
/// [`TeeReach::Final`] passes any: before it,
/// `unroll_array_loops` reads a loop's step as a statement of its own, which a
/// tee deep in the next one would hide.
struct Passable<'a>(Option<ValueFootprint<'a>>);

struct ValueFootprint<'a> {
    writes: Footprint,
    quiet: bool,
    null: &'a Nullability<'a>,
}

impl<'a> Passable<'a> {
    fn of(reach: TeeReach<'a>, value: &WirInstr) -> Self {
        let TeeReach::Final(null) = reach else {
            return Self(None);
        };
        if value.always_diverges() {
            return Self(None);
        }
        Self(Some(ValueFootprint {
            writes: Footprint::writes(value),
            quiet: is_side_effect_free(value) && !may_trap_in(value, null),
            null,
        }))
    }

    /// Whether the descent may pass `child` for a later sibling. An `if` runs
    /// only one child after its condition, so none is passed `in_if`.
    fn passes(&self, in_if: bool, child: &WirInstr, local: WirLocalId) -> bool {
        let Some(value) = &self.0 else {
            return false;
        };
        if in_if || !is_side_effect_free(child) {
            return false;
        }
        if !value.quiet && may_trap_in(child, value.null) {
            return false;
        }
        let reads = Footprint::reads(child);
        !reads.has_local(local) && !value.writes.overlaps(&reads)
    }
}

/// True if the first-evaluated leaf of `instr`, past the reads `passes`
/// allows, is `local.get $local`. Mirrors the descent of
/// [`fuse_into_leftmost_leaf`].
fn leftmost_leaf_is_local_get(
    instr: &WirInstr,
    local: WirLocalId,
    reach: TeeReach,
    passes: &Passable,
) -> bool {
    if let WirInstr::LocalGet {
        local: got,
        result_ty,
    } = instr
    {
        return *got == local && reaches_local(result_ty, reach);
    }
    if descent_blocked(instr, reach) {
        return false;
    }
    let mut result = false;
    let mut done = false;
    let in_if = matches!(instr, WirInstr::If { .. });
    instr.for_each_child(&mut |child| {
        if !done && !passes.passes(in_if, child, local) {
            done = true;
            result = leftmost_leaf_is_local_get(child, local, reach, passes);
        }
    });
    result
}

/// Replace the first-evaluated `local.get $local` leaf of `instr`, past the
/// reads `passes` allows, with `local.tee $local (slot)`, taking the value out
/// of `slot`. Returns whether the replacement happened.
fn fuse_into_leftmost_leaf(
    instr: &mut WirInstr,
    local: WirLocalId,
    slot: &mut Option<Box<WirInstr>>,
    reach: TeeReach,
    passes: &Passable,
) -> bool {
    if let WirInstr::LocalGet {
        local: got,
        result_ty,
    } = instr
    {
        if *got == local
            && reaches_local(result_ty, reach)
            && let Some(value) = slot.take()
        {
            *instr = WirInstr::LocalTee { local, value };
            return true;
        }
        return false;
    }
    if descent_blocked(instr, reach) {
        return false;
    }
    let mut fused = false;
    let mut done = false;
    let in_if = matches!(instr, WirInstr::If { .. });
    instr.for_each_child_mut(&mut |child| {
        if !done && !passes.passes(in_if, child, local) {
            done = true;
            fused = fuse_into_leftmost_leaf(child, local, slot, reach, passes);
        }
    });
    fused
}

fn reaches_local(ty: &WirType, reach: TeeReach) -> bool {
    match reach {
        TeeReach::Fold => !ty.is_reference(),
        TeeReach::Final(_) => true,
    }
}

/// Nodes the leftmost-leaf descent must not enter. A `block` or `loop` body is
/// a scope of its own, so a tee there would leave the local unset for Wasm past
/// its end, and a loop body runs again. Any other node's first child in
/// evaluation order runs first and in the enclosing scope, an `if` condition
/// included; [`TeeReach::Fold`] stays out of control flow all the same.
fn descent_blocked(instr: &WirInstr, reach: TeeReach) -> bool {
    match reach {
        TeeReach::Fold => matches!(
            instr,
            WirInstr::Block { .. }
                | WirInstr::Loop { .. }
                | WirInstr::If { .. }
                | WirInstr::Seq(_)
                | WirInstr::Br { .. }
                | WirInstr::BrIf { .. }
                | WirInstr::BrTable { .. }
                | WirInstr::BranchHint { .. }
                | WirInstr::Select { .. }
                | WirInstr::MultiValueLocalBind { .. }
        ),
        TeeReach::Final(_) => matches!(instr, WirInstr::Block { .. } | WirInstr::Loop { .. }),
    }
}

/// Relax `LocalGet.result_ty` from non-null to nullable for the operands that
/// accept a nullable reference. `finalize_locals` narrows a nullable local's
/// read only where `result_ty` is non-null, so relaxing it here suppresses the
/// redundant `ref.as_non_null`.
fn try_relax_gc_operands(instr: &mut WirInstr, locals: &WirLocals) -> bool {
    let mut changed = false;
    for_each_nullable_ref_operand(instr, locals, |operand| {
        changed |= relax_ref_local_get(operand);
    });
    changed
}

fn relax_ref_local_get(instr: &mut WirInstr) -> bool {
    if let WirInstr::LocalGet { result_ty, .. } = instr
        && result_ty.is_nonnull_ref()
    {
        *result_ty = result_ty.clone().as_nullable();
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wir::{WirAbstractHeapType, WirFuncId, WirMemoryRef};
    use std::assert_matches;
    use std::sync::Arc;

    fn tid(index: u32) -> WirTypeId {
        WirTypeId::new(index, Arc::from(format!("T{index}").as_str()))
    }

    /// The locals the tests name, by their index: `p` first, so a table of one
    /// parameter makes it that parameter.
    const NAMES: &[&str] = &[
        "p", "a", "alias", "b", "c", "d", "i", "n", "r", "s", "src", "t", "x", "y",
    ];

    fn id(name: &str) -> WirLocalId {
        let index = NAMES.iter().position(|n| *n == name).unwrap();
        WirLocalId::for_test(index)
    }

    /// A table of every local in [`NAMES`], an `i32` but for `name`, of `ty`.
    fn locals_with(name: &str, ty: WirType) -> WirLocals {
        let mut locals = WirLocals::default();
        for n in NAMES {
            locals.add(*n, if *n == name { ty.clone() } else { WirType::I32 });
        }
        locals
    }

    /// A table of every local in [`NAMES`], each an `i32`, which no
    /// nullability question finds non-null.
    fn i32_locals() -> WirLocals {
        locals_with("", WirType::I32)
    }

    fn local_get(name: &str, result_ty: WirType) -> WirInstr {
        WirInstr::LocalGet {
            local: id(name),
            result_ty,
        }
    }

    fn ref_ty(index: u32, nullable: bool) -> WirType {
        WirType::Ref {
            type_id: tid(index),
            nullable,
        }
    }

    fn fill(nullable: bool, offset: WirInstr, len: WirInstr) -> WirInstr {
        WirInstr::ArrayFill {
            type_id: tid(1),
            array: Box::new(local_get("a", ref_ty(1, nullable))),
            offset: Box::new(offset),
            value: Box::new(WirInstr::RefNull {
                heap_type: WirAbstractHeapType::None,
            }),
            len: Box::new(len),
        }
    }

    #[test]
    fn a_negated_negation_of_a_comparison_is_the_comparison() {
        let lt = WirInstr::F32Lt(
            Box::new(local_get("x", WirType::F32)),
            Box::new(local_get("y", WirType::F32)),
        );
        let mut instr = WirInstr::I32Eqz(Box::new(WirInstr::I32Eqz(Box::new(lt))));
        assert!(try_negate_eqz_comparison(&mut instr));
        assert_matches!(instr, WirInstr::F32Lt(..));
    }

    #[test]
    fn a_widened_test_for_zero_is_a_narrow_eqz() {
        let widened = WirInstr::I64ExtendI32S(Box::new(local_get("x", WirType::I32)));
        let mut instr = WirInstr::I64Eq(Box::new(widened), Box::new(WirInstr::I64Const(0)));
        assert!(fold_comparison_forms(&mut instr));
        let WirInstr::I32Eqz(x) = instr else {
            panic!("expected an i32 eqz, got {instr:?}");
        };
        assert_matches!(*x, WirInstr::LocalGet { .. });
    }

    #[test]
    fn a_negated_negation_of_an_integer_keeps_its_normalization() {
        let x = || local_get("x", WirType::I32);
        let mut instr = WirInstr::I32Eqz(Box::new(WirInstr::I32Eqz(Box::new(x()))));
        assert!(!try_negate_eqz_comparison(&mut instr));
    }

    #[test]
    fn an_element_read_stored_to_a_nullable_local_keeps_its_unset_trap() {
        let locals = locals_with("c", ref_ty(2, true));
        let mut instr = WirInstr::LocalSet {
            local: id("c"),
            value: Box::new(WirInstr::ArrayGet {
                type_id: tid(1),
                array: Box::new(local_get("a", ref_ty(1, false))),
                index: Box::new(WirInstr::I32Const(0)),
                result_ty: ref_ty(2, false),
            }),
        };
        assert!(!try_relax_gc_operands(&mut instr, &locals));
        let WirInstr::LocalSet { value, .. } = &instr else {
            unreachable!();
        };
        assert_matches!(value.as_ref(), WirInstr::ArrayGet { result_ty, .. } if result_ty.is_nonnull_ref());
    }

    fn fold_short_fill(instr: &mut WirInstr) -> bool {
        try_fold_short_fill(instr, &Nullability::new(&i32_locals()))
    }

    #[test]
    fn one_element_fill_becomes_a_set() {
        let mut instr = fill(true, local_get("i", WirType::I32), WirInstr::I32Const(1));
        assert!(fold_short_fill(&mut instr));
        let WirInstr::ArraySet { index, value, .. } = &instr else {
            panic!("expected ArraySet, got {instr:?}");
        };
        assert_matches!(index.as_ref(), WirInstr::LocalGet { local, .. } if *local == id("i"));
        assert_matches!(value.as_ref(), WirInstr::RefNull { .. });
    }

    #[test]
    fn empty_fill_of_a_non_null_array_at_zero_is_dropped() {
        let mut instr = fill(false, WirInstr::I32Const(0), WirInstr::I32Const(0));
        assert!(fold_short_fill(&mut instr));
        assert_matches!(instr, WirInstr::Nop);
    }

    #[test]
    fn a_fill_that_may_trap_or_loop_stays() {
        for mut instr in [
            fill(true, WirInstr::I32Const(0), WirInstr::I32Const(0)),
            fill(false, WirInstr::I32Const(3), WirInstr::I32Const(0)),
            fill(false, WirInstr::I32Const(0), WirInstr::I32Const(2)),
            fill(false, WirInstr::I32Const(0), local_get("n", WirType::I32)),
        ] {
            assert!(!fold_short_fill(&mut instr));
            assert_matches!(instr, WirInstr::ArrayFill { .. });
        }
    }

    #[test]
    fn an_empty_fill_whose_value_may_trap_stays() {
        let mut instr = fill(false, WirInstr::I32Const(0), WirInstr::I32Const(0));
        let WirInstr::ArrayFill { value, .. } = &mut instr else {
            unreachable!()
        };
        **value = WirInstr::I32DivS(
            Box::new(local_get("n", WirType::I32)),
            Box::new(local_get("d", WirType::I32)),
        );
        assert!(!fold_short_fill(&mut instr));
        assert_matches!(instr, WirInstr::ArrayFill { .. });
    }

    #[test]
    fn const_branch_takes_the_decided_target() {
        let br_if = |c| WirInstr::BrIf {
            depth: 2,
            condition: Box::new(WirInstr::BranchHint {
                likely: true,
                expr: Box::new(WirInstr::I32Const(c)),
            }),
        };
        let br_table = |k| WirInstr::BrTable {
            index: Box::new(WirInstr::I32Const(k)),
            targets: vec![4, 5],
            default: 6,
        };
        let mut not_taken = br_if(0);
        assert!(try_fold_const_branch(&mut not_taken));
        assert_matches!(not_taken, WirInstr::Nop);
        for (mut instr, taken) in [
            (br_if(1), 2),
            (br_table(1), 5),
            (br_table(2), 6),
            (br_table(-1), 6),
        ] {
            assert!(try_fold_const_branch(&mut instr));
            assert_matches!(instr, WirInstr::Br { depth } if depth == taken);
        }
    }

    #[test]
    fn const_if_folds_through_branch_hint() {
        // A hinted `if` whose condition became constant must still fold; the
        // hint disappears together with the eliminated branch.
        let mut instr = WirInstr::If {
            condition: Box::new(WirInstr::BranchHint {
                likely: false,
                expr: Box::new(WirInstr::I32Const(0)),
            }),
            result: Some(WirType::I32),
            then_body: vec![WirInstr::I32Const(1)],
            else_body: Some(vec![WirInstr::I32Const(7)]),
        };
        assert!(try_eliminate_const_if(
            &mut instr,
            &Nullability::new(&i32_locals())
        ));
        match &instr {
            WirInstr::Block { body, .. } => {
                assert_matches!(body.as_slice(), [WirInstr::I32Const(7)]);
            }
            other => panic!("expected folded Block, got {other:?}"),
        }
    }

    #[test]
    fn branchless_increment_folds_through_branch_hint() {
        // `if @unlikely(x < 0) { c = c + 1 }` → `c = c + (x < 0)`; the branch
        // is gone, so the hint wrapper must be dropped, not kept around the
        // added operand.
        let cond = WirInstr::I32LtS(
            Box::new(local_get("x", WirType::I32)),
            Box::new(WirInstr::I32Const(0)),
        );
        let mut instr = WirInstr::If {
            condition: Box::new(WirInstr::BranchHint {
                likely: false,
                expr: Box::new(cond),
            }),
            result: None,
            then_body: vec![WirInstr::LocalSet {
                local: id("c"),
                value: Box::new(WirInstr::I32Add(
                    Box::new(local_get("c", WirType::I32)),
                    Box::new(WirInstr::I32Const(1)),
                )),
            }],
            else_body: None,
        };
        assert!(try_fold_branchless_increment(&mut instr));
        let WirInstr::LocalSet { local, value } = &instr else {
            panic!("expected branchless LocalSet, got {instr:?}");
        };
        assert_eq!(*local, id("c"));
        let WirInstr::I32Add(_, rhs) = value.as_ref() else {
            panic!("expected I32Add, got {value:?}");
        };
        assert_matches!(
            rhs.as_ref(),
            WirInstr::I32LtS(..),
            "hint wrapper must be dropped from the folded operand"
        );
    }

    #[test]
    fn extend8_over_load8u_becomes_load8s() {
        let mut instr = WirInstr::I32Extend8S(Box::new(WirInstr::I32Load8U {
            memory: WirMemoryRef::Memory64,
            offset: 4,
            align: 0,
            addr: Box::new(WirInstr::I64Const(16)),
        }));
        try_fold_sign_extension(&mut instr);
        match instr {
            WirInstr::I32Load8S {
                memory,
                offset,
                align,
                ..
            } => {
                assert_eq!(memory, WirMemoryRef::Memory64);
                assert_eq!(offset, 4);
                assert_eq!(align, 0);
            }
            other => panic!("expected I32Load8S, got {other:?}"),
        }
    }

    #[test]
    fn extend16_over_load16u_becomes_load16s() {
        let mut instr = WirInstr::I32Extend16S(Box::new(WirInstr::I32Load16U {
            memory: WirMemoryRef::Main,
            offset: 0,
            align: 1,
            addr: Box::new(WirInstr::I32Const(0)),
        }));
        try_fold_sign_extension(&mut instr);
        assert_matches!(instr, WirInstr::I32Load16S { .. });
    }

    #[test]
    fn extend8_over_load8s_is_idempotent() {
        let mut instr = WirInstr::I32Extend8S(Box::new(WirInstr::I32Load8S {
            memory: WirMemoryRef::Main,
            offset: 0,
            align: 0,
            addr: Box::new(WirInstr::I32Const(0)),
        }));
        try_fold_sign_extension(&mut instr);
        assert_matches!(instr, WirInstr::I32Load8S { .. });
    }

    #[test]
    fn a_byte_array_read_drops_its_mask() {
        let read = WirInstr::ArrayGet {
            type_id: tid(0),
            array: Box::new(local_get("a", WirType::I32)),
            index: Box::new(WirInstr::I32Const(0)),
            result_ty: WirType::U8,
        };
        let mut instr = WirInstr::I32And(Box::new(read), Box::new(WirInstr::I32Const(0xFF)));
        assert!(try_drop_mask(&mut instr));
        assert_matches!(instr, WirInstr::ArrayGet { .. });
    }

    #[test]
    fn extend8_over_mask_drops_mask() {
        let mut instr = WirInstr::I32Extend8S(Box::new(WirInstr::I32And(
            Box::new(local_get("x", WirType::I32)),
            Box::new(WirInstr::I32Const(0xFF)),
        )));
        try_fold_sign_extension(&mut instr);
        match instr {
            WirInstr::I32Extend8S(inner) => assert_matches!(*inner, WirInstr::LocalGet { .. }),
            other => panic!("expected I32Extend8S(LocalGet), got {other:?}"),
        }
    }

    #[test]
    fn extend8_over_masked_load8u_folds_to_load8s() {
        // After the mask is dropped, the exposed `load8_u` must still fold to
        // `load8_s` in the same pass (the re-fold step).
        let mut instr = WirInstr::I32Extend8S(Box::new(WirInstr::I32And(
            Box::new(WirInstr::I32Load8U {
                memory: WirMemoryRef::Main,
                offset: 0,
                align: 0,
                addr: Box::new(WirInstr::I32Const(0)),
            }),
            Box::new(WirInstr::I32Const(0xFF)),
        )));
        try_fold_sign_extension(&mut instr);
        assert_matches!(instr, WirInstr::I32Load8S { .. });
    }

    #[test]
    fn extend8_over_extend16_is_untouched() {
        // `extend8_s(extend16_s x)` truncates to 8 bits; it must NOT collapse
        // to the wider inner `extend16_s x`.
        let mut instr = WirInstr::I32Extend8S(Box::new(WirInstr::I32Extend16S(Box::new(
            local_get("x", WirType::I32),
        ))));
        try_fold_sign_extension(&mut instr);
        match instr {
            WirInstr::I32Extend8S(inner) => assert_matches!(*inner, WirInstr::I32Extend16S(_)),
            other => panic!("expected unchanged I32Extend8S(I32Extend16S), got {other:?}"),
        }
    }

    #[test]
    fn extend8_over_load16s_is_untouched() {
        // `extend8_s(load16_s a)` truncates to 8 bits; must NOT fold to load16_s.
        let mut instr = WirInstr::I32Extend8S(Box::new(WirInstr::I32Load16S {
            memory: WirMemoryRef::Main,
            offset: 0,
            align: 0,
            addr: Box::new(WirInstr::I32Const(0)),
        }));
        try_fold_sign_extension(&mut instr);
        match instr {
            WirInstr::I32Extend8S(inner) => assert_matches!(*inner, WirInstr::I32Load16S { .. }),
            other => panic!("expected unchanged I32Extend8S(I32Load16S), got {other:?}"),
        }
    }

    #[test]
    fn extend8_keeps_partial_low_mask() {
        // Mask 0x0F does not preserve the full low byte, so it must stay.
        let mut instr = WirInstr::I32Extend8S(Box::new(WirInstr::I32And(
            Box::new(local_get("x", WirType::I32)),
            Box::new(WirInstr::I32Const(0x0F)),
        )));
        try_fold_sign_extension(&mut instr);
        assert_matches!(*as_extend_inner(&instr), WirInstr::I32And(..));
    }

    fn as_extend_inner(instr: &WirInstr) -> &WirInstr {
        match instr {
            WirInstr::I32Extend8S(inner) | WirInstr::I32Extend16S(inner) => inner,
            _ => panic!("not an extend"),
        }
    }

    fn boolean_select(condition: WirInstr, if_true: WirInstr, if_false: WirInstr) -> WirInstr {
        WirInstr::Select {
            condition: Box::new(condition),
            if_true: Box::new(if_true),
            if_false: Box::new(if_false),
            ty: Some(WirType::I32),
        }
    }

    #[test]
    fn boolean_select_folds_to_connective() {
        let mut and = boolean_select(
            WirInstr::I32Eqz(Box::new(local_get("a", WirType::I32))),
            WirInstr::I32Eqz(Box::new(local_get("b", WirType::I32))),
            WirInstr::I32Const(0),
        );
        assert!(try_fold_boolean_select(
            &mut and,
            &Nullability::new(&i32_locals())
        ));
        assert_matches!(and, WirInstr::I32And(..));
    }

    #[test]
    fn boolean_select_keeps_order_when_condition_writes() {
        // `select` reads `x` before the condition's tee writes it; `&` would not.
        let mut instr = boolean_select(
            WirInstr::I32Eqz(Box::new(WirInstr::LocalTee {
                local: id("x"),
                value: Box::new(WirInstr::I32Const(0)),
            })),
            WirInstr::I32Eqz(Box::new(local_get("x", WirType::I32))),
            WirInstr::I32Const(0),
        );
        assert!(!try_fold_boolean_select(
            &mut instr,
            &Nullability::new(&i32_locals())
        ));
        assert_matches!(instr, WirInstr::Select { .. });
    }

    #[test]
    fn boolean_select_folds_past_a_write_it_does_not_read() {
        let mut instr = boolean_select(
            WirInstr::I32Eqz(Box::new(WirInstr::LocalTee {
                local: id("y"),
                value: Box::new(WirInstr::I32Const(0)),
            })),
            WirInstr::I32Eqz(Box::new(local_get("x", WirType::I32))),
            WirInstr::I32Const(0),
        );
        assert!(try_fold_boolean_select(
            &mut instr,
            &Nullability::new(&i32_locals())
        ));
        assert_matches!(instr, WirInstr::I32And(..));
    }

    #[test]
    fn refcast_same_type_nullable_collapses_to_expr() {
        // ref.cast (nullable) of an already non-null T -> just the expr.
        let mut instr = WirInstr::RefCast {
            type_id: tid(7),
            nullable: true,
            expr: Box::new(local_get("p", ref_ty(7, false))),
        };
        try_simplify_ref_op(&mut instr, &Nullability::new(&i32_locals()));
        assert_matches!(instr, WirInstr::LocalGet { .. });
    }

    #[test]
    fn refcast_nonnull_of_nullable_source_keeps_assertion() {
        // ref.cast (non-null) of a nullable T -> ref.as_non_null(expr).
        let mut instr = WirInstr::RefCast {
            type_id: tid(7),
            nullable: false,
            expr: Box::new(local_get("p", ref_ty(7, true))),
        };
        try_simplify_ref_op(&mut instr, &Nullability::new(&i32_locals()));
        assert_matches!(instr, WirInstr::RefAsNonNull(_));
    }

    #[test]
    fn refcast_different_type_is_untouched() {
        let mut instr = WirInstr::RefCast {
            type_id: tid(7),
            nullable: false,
            expr: Box::new(local_get("p", ref_ty(9, false))),
        };
        try_simplify_ref_op(&mut instr, &Nullability::new(&i32_locals()));
        assert_matches!(instr, WirInstr::RefCast { .. });
    }

    #[test]
    fn reftest_always_true_folds_to_one() {
        let mut instr = WirInstr::RefTest {
            type_id: tid(7),
            nullable: false,
            expr: Box::new(local_get("p", ref_ty(7, false))),
        };
        try_simplify_ref_op(&mut instr, &Nullability::new(&i32_locals()));
        assert_matches!(instr, WirInstr::I32Const(1));
    }

    #[test]
    fn reftest_nonnull_of_nullable_source_is_untouched() {
        // A non-null test of a nullable source can still fail on null.
        let mut instr = WirInstr::RefTest {
            type_id: tid(7),
            nullable: false,
            expr: Box::new(local_get("p", ref_ty(7, true))),
        };
        try_simplify_ref_op(&mut instr, &Nullability::new(&i32_locals()));
        assert_matches!(instr, WirInstr::RefTest { .. });
    }

    #[test]
    fn tee_fuses_set_then_first_get() {
        // local.set t = (x + 1); return t * t  ->  return (local.tee t (x+1)) * t
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("t"),
                value: Box::new(WirInstr::I32Add(
                    Box::new(local_get("x", WirType::I32)),
                    Box::new(WirInstr::I32Const(1)),
                )),
            },
            WirInstr::Return {
                value: Some(Box::new(WirInstr::I32Mul(
                    Box::new(local_get("t", WirType::I32)),
                    Box::new(local_get("t", WirType::I32)),
                ))),
            },
        ];
        fuse_local_tee(&mut body, TeeReach::Fold, None);
        assert_matches!(body[0], WirInstr::Nop);
        let WirInstr::Return { value: Some(v) } = &body[1] else {
            panic!("expected return");
        };
        let WirInstr::I32Mul(lhs, rhs) = v.as_ref() else {
            panic!("expected mul");
        };
        assert_matches!(lhs.as_ref(), WirInstr::LocalTee { .. });
        assert_matches!(rhs.as_ref(), WirInstr::LocalGet { .. });
    }

    #[test]
    fn tee_fuses_when_set_value_reads_same_local() {
        // local.set t = (t + 1); return t * t
        // The set value reads `t`; the tee evaluates it with the old `t`, then
        // stores, and the trailing `t` read observes the new value.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("t"),
                value: Box::new(WirInstr::I32Add(
                    Box::new(local_get("t", WirType::I32)),
                    Box::new(WirInstr::I32Const(1)),
                )),
            },
            WirInstr::Return {
                value: Some(Box::new(WirInstr::I32Mul(
                    Box::new(local_get("t", WirType::I32)),
                    Box::new(local_get("t", WirType::I32)),
                ))),
            },
        ];
        fuse_local_tee(&mut body, TeeReach::Fold, None);
        assert_matches!(body[0], WirInstr::Nop);
        let WirInstr::Return { value: Some(v) } = &body[1] else {
            panic!("expected return");
        };
        let WirInstr::I32Mul(lhs, _) = v.as_ref() else {
            panic!("expected mul");
        };
        // The leftmost `t` becomes the tee; the inner `t + 1` is preserved.
        let WirInstr::LocalTee { value, .. } = lhs.as_ref() else {
            panic!("expected leftmost local.tee");
        };
        assert_matches!(value.as_ref(), WirInstr::I32Add(..));
    }

    #[test]
    fn tee_does_not_fuse_when_get_is_not_leftmost() {
        // return 1 * t : the first leaf is the constant, not `t`.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("t"),
                value: Box::new(WirInstr::I32Const(5)),
            },
            WirInstr::Return {
                value: Some(Box::new(WirInstr::I32Mul(
                    Box::new(WirInstr::I32Const(1)),
                    Box::new(local_get("t", WirType::I32)),
                ))),
            },
        ];
        fuse_local_tee(&mut body, TeeReach::Fold, None);
        assert_matches!(body[0], WirInstr::LocalSet { .. });
    }

    #[test]
    fn tee_fuses_ref_locals_only_at_the_end() {
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("r"),
                value: Box::new(WirInstr::RefNull {
                    heap_type: WirAbstractHeapType::Any,
                }),
            },
            WirInstr::Return {
                value: Some(Box::new(local_get("r", ref_ty(1, true)))),
            },
        ];
        assert!(!fuse_local_tee(&mut body, TeeReach::Fold, None));
        let locals = i32_locals();
        let final_reach = TeeReach::Final(&Nullability::new(&locals));
        assert!(fuse_local_tee(&mut body, final_reach, None));
        assert_matches!(body[0], WirInstr::Nop);
        let WirInstr::Return { value: Some(v) } = &body[1] else {
            panic!("expected the return to survive");
        };
        assert_matches!(v.as_ref(), WirInstr::LocalTee { .. });
    }

    #[test]
    fn tee_fuses_into_an_if_condition_at_the_end() {
        // The condition runs first and outside the arms, so it may take the tee.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("t"),
                value: Box::new(WirInstr::I32Const(1)),
            },
            WirInstr::If {
                condition: Box::new(WirInstr::BranchHint {
                    likely: true,
                    expr: Box::new(local_get("t", WirType::I32)),
                }),
                result: None,
                then_body: vec![WirInstr::Drop(Box::new(local_get("t", WirType::I32)))],
                else_body: None,
            },
        ];
        assert!(!fuse_local_tee(&mut body, TeeReach::Fold, None));
        let locals = i32_locals();
        let final_reach = TeeReach::Final(&Nullability::new(&locals));
        assert!(fuse_local_tee(&mut body, final_reach, None));
        let WirInstr::If { condition, .. } = &body[1] else {
            panic!("expected the if to survive");
        };
        assert_matches!(condition.peel_hint(), WirInstr::LocalTee { .. });
    }

    /// `$a = f(); g(x / y, $a)`: the tee would run `f` after the division,
    /// which traps first where `y` is zero, so `f`'s effect is lost. A value
    /// that neither has an effect nor traps passes the division.
    #[test]
    fn tee_passes_a_trap_only_with_a_quiet_value() {
        let body_with = |value: WirInstr| {
            vec![
                WirInstr::LocalSet {
                    local: id("a"),
                    value: Box::new(value),
                },
                WirInstr::Call {
                    func_id: WirFuncId::new(1, "g".into()),
                    args: vec![
                        WirInstr::I32DivS(
                            Box::new(local_get("x", WirType::I32)),
                            Box::new(local_get("y", WirType::I32)),
                        ),
                        local_get("a", WirType::I32),
                    ],
                },
            ]
        };
        let locals = i32_locals();
        let final_reach = TeeReach::Final(&Nullability::new(&locals));
        let call = WirInstr::Call {
            func_id: WirFuncId::new(0, "f".into()),
            args: vec![],
        };
        assert!(!fuse_local_tee(&mut body_with(call), final_reach, None));
        let sum = WirInstr::I32Add(
            Box::new(local_get("x", WirType::I32)),
            Box::new(WirInstr::I32Const(1)),
        );
        assert!(fuse_local_tee(&mut body_with(sum), final_reach, None));
    }

    #[test]
    fn tee_of_a_diverging_value_passes_nothing() {
        // `x` is read only where the set's value has finished, so moving the
        // value past it would run a read no path reached before.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("a"),
                value: Box::new(WirInstr::Unreachable),
            },
            WirInstr::Call {
                func_id: WirFuncId::new(1, "g".into()),
                args: vec![local_get("x", WirType::I32), local_get("a", WirType::I32)],
            },
        ];
        let locals = i32_locals();
        let final_reach = TeeReach::Final(&Nullability::new(&locals));
        assert!(!fuse_local_tee(&mut body, final_reach, None));
    }

    #[test]
    fn tee_does_not_enter_a_block() {
        // A tee inside the block would leave the local unset past its end.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("t"),
                value: Box::new(WirInstr::I32Const(0)),
            },
            WirInstr::Block {
                label: None,
                result: None,
                body: vec![WirInstr::Drop(Box::new(local_get("t", WirType::I32)))],
            },
        ];
        let locals = i32_locals();
        let final_reach = TeeReach::Final(&Nullability::new(&locals));
        assert!(!fuse_local_tee(&mut body, final_reach, None));
    }

    #[test]
    fn tee_does_not_descend_into_loop() {
        // A `local.get` inside a loop body could re-execute; never fuse across it.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("t"),
                value: Box::new(WirInstr::I32Const(0)),
            },
            WirInstr::Loop {
                label: None,
                body: vec![WirInstr::Drop(Box::new(local_get("t", WirType::I32)))],
            },
        ];
        assert!(!fuse_local_tee(&mut body, TeeReach::Fold, None));
        assert_matches!(body[0], WirInstr::LocalSet { .. });
    }

    #[test]
    fn tee_fuses_across_nops() {
        // Nops minted by earlier sub-passes must not hide the consumer.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("t"),
                value: Box::new(WirInstr::I32Const(5)),
            },
            WirInstr::Nop,
            WirInstr::Nop,
            WirInstr::Return {
                value: Some(Box::new(local_get("t", WirType::I32))),
            },
        ];
        assert!(fuse_local_tee(&mut body, TeeReach::Fold, None));
        assert_matches!(body[0], WirInstr::Nop);
        let WirInstr::Return { value: Some(v) } = &body[3] else {
            panic!("expected return");
        };
        assert_matches!(v.as_ref(), WirInstr::LocalTee { .. });
    }

    #[test]
    fn branchless_increment_ignores_nops_in_then_body() {
        let cond = WirInstr::I32LtS(
            Box::new(local_get("x", WirType::I32)),
            Box::new(WirInstr::I32Const(0)),
        );
        let mut instr = WirInstr::If {
            condition: Box::new(cond),
            result: None,
            then_body: vec![
                WirInstr::Nop,
                WirInstr::LocalSet {
                    local: id("c"),
                    value: Box::new(WirInstr::I32Add(
                        Box::new(local_get("c", WirType::I32)),
                        Box::new(WirInstr::I32Const(1)),
                    )),
                },
                WirInstr::Nop,
            ],
            else_body: None,
        };
        assert!(try_fold_branchless_increment(&mut instr));
        assert_matches!(instr, WirInstr::LocalSet { .. });
    }

    #[test]
    fn i64_comparisons_and_eqz_of_const_fold() {
        let mut lt = WirInstr::I64LtS(
            Box::new(WirInstr::I64Const(-3)),
            Box::new(WirInstr::I64Const(4)),
        );
        assert!(try_fold_comparison(&mut lt));
        assert_matches!(lt, WirInstr::I32Const(1));

        // Unsigned view: -1 is u64::MAX, so `-1 <u 4` is false.
        let mut ltu = WirInstr::I64LtU(
            Box::new(WirInstr::I64Const(-1)),
            Box::new(WirInstr::I64Const(4)),
        );
        assert!(try_fold_comparison(&mut ltu));
        assert_matches!(ltu, WirInstr::I32Const(0));

        let mut eqz32 = WirInstr::I32Eqz(Box::new(WirInstr::I32Const(0)));
        assert!(try_fold_comparison(&mut eqz32));
        assert_matches!(eqz32, WirInstr::I32Const(1));

        let mut eqz64 = WirInstr::I64Eqz(Box::new(WirInstr::I64Const(5)));
        assert!(try_fold_comparison(&mut eqz64));
        assert_matches!(eqz64, WirInstr::I32Const(0));
    }

    /// The instructions are IEEE's, whatever the source order was, so a NaN
    /// constant answers `ne` true and every other comparison false.
    #[test]
    fn float_comparisons_of_const_fold_as_ieee() {
        let mut le = WirInstr::F64Le(
            Box::new(WirInstr::F64Const(0.0)),
            Box::new(WirInstr::F64Const(1.0)),
        );
        assert!(try_fold_comparison(&mut le));
        assert_matches!(le, WirInstr::I32Const(1));

        let mut nan_ne = WirInstr::F32Ne(
            Box::new(WirInstr::F32Const(f32::NAN)),
            Box::new(WirInstr::F32Const(f32::NAN)),
        );
        assert!(try_fold_comparison(&mut nan_ne));
        assert_matches!(nan_ne, WirInstr::I32Const(1));

        let mut nan_ge = WirInstr::F64Ge(
            Box::new(WirInstr::F64Const(f64::NAN)),
            Box::new(WirInstr::F64Const(1.0)),
        );
        assert!(try_fold_comparison(&mut nan_ge));
        assert_matches!(nan_ge, WirInstr::I32Const(0));
    }

    #[test]
    fn peephole_fixpoint_folds_reftest_fed_if() {
        // `try_simplify_ref_op` folds the RefTest to 1 in round 1;
        // `try_eliminate_const_if` (an earlier sub-pass) can only take the
        // branch in round 2 — the fixpoint loop must provide that round.
        let mut body = vec![WirInstr::Drop(Box::new(WirInstr::If {
            condition: Box::new(WirInstr::RefTest {
                type_id: tid(7),
                nullable: false,
                expr: Box::new(local_get("p", ref_ty(7, false))),
            }),
            result: Some(WirType::I32),
            then_body: vec![WirInstr::I32Const(1)],
            else_body: Some(vec![WirInstr::I32Const(2)]),
        }))];
        run_peephole(&mut body, &Nullability::new(&i32_locals()));
        let WirInstr::Drop(inner) = &body[0] else {
            panic!("expected Drop, got {:?}", body[0]);
        };
        let WirInstr::Block { body: folded, .. } = inner.as_ref() else {
            panic!("expected folded Block, got {inner:?}");
        };
        assert_matches!(folded.as_slice(), [WirInstr::I32Const(1)]);
    }

    /// The shape `emit_binary_wir` gives `b >= 32 && b != 34`.
    fn short_circuit_and(lhs: WirInstr, rhs: WirInstr) -> WirInstr {
        WirInstr::If {
            condition: Box::new(lhs),
            result: Some(WirType::I32),
            then_body: vec![rhs],
            else_body: Some(vec![WirInstr::I32Const(0)]),
        }
    }

    #[test]
    fn peephole_selects_short_circuit_and() {
        let mut instr = short_circuit_and(
            WirInstr::I32GeU(
                Box::new(local_get("b", WirType::I32)),
                Box::new(WirInstr::I32Const(32)),
            ),
            WirInstr::I32Ne(
                Box::new(local_get("b", WirType::I32)),
                Box::new(WirInstr::I32Const(34)),
            ),
        );
        assert!(try_select_pure_if(
            &mut instr,
            &Nullability::new(&i32_locals())
        ));
        let WirInstr::Select {
            if_true, if_false, ..
        } = &instr
        else {
            panic!("expected Select, got {instr:?}");
        };
        assert_matches!(if_true.as_ref(), WirInstr::I32Ne(..));
        assert_matches!(if_false.as_ref(), WirInstr::I32Const(0));
    }

    #[test]
    fn peephole_keeps_branch_for_trapping_arm() {
        // `select` evaluates both arms, so a divide that the branch guards
        // against must stay behind it.
        let mut instr = short_circuit_and(
            WirInstr::I32Ne(
                Box::new(local_get("d", WirType::I32)),
                Box::new(WirInstr::I32Const(0)),
            ),
            WirInstr::I32DivS(
                Box::new(local_get("n", WirType::I32)),
                Box::new(local_get("d", WirType::I32)),
            ),
        );
        assert!(!try_select_pure_if(
            &mut instr,
            &Nullability::new(&i32_locals())
        ));
    }

    #[test]
    fn peephole_keeps_branch_for_effectful_condition() {
        // `select` pops its condition last, so an arm would read `t` before
        // the condition's tee wrote it.
        let mut instr = short_circuit_and(
            WirInstr::LocalTee {
                local: id("t"),
                value: Box::new(local_get("c", WirType::I32)),
            },
            local_get("t", WirType::I32),
        );
        assert!(!try_select_pure_if(
            &mut instr,
            &Nullability::new(&i32_locals())
        ));
    }

    #[test]
    fn peephole_keeps_branch_for_effectful_arm() {
        let mut instr = short_circuit_and(
            local_get("c", WirType::I32),
            WirInstr::Call {
                func_id: WirFuncId::new(0, "f".into()),
                args: vec![],
            },
        );
        assert!(!try_select_pure_if(
            &mut instr,
            &Nullability::new(&i32_locals())
        ));
    }

    #[test]
    fn copy_prop_rejects_select_condition_def() {
        // `select` evaluates its arms before its condition: a copy defined in
        // the condition must not count as dominating a use in an arm.
        let copy_in_cond = WirInstr::Seq(vec![
            WirInstr::LocalSet {
                local: id("alias"),
                value: Box::new(local_get("src", WirType::I32)),
            },
            WirInstr::I32Const(1),
        ]);
        let mut body = vec![WirInstr::Drop(Box::new(WirInstr::Select {
            condition: Box::new(copy_in_cond),
            if_true: Box::new(local_get("alias", WirType::I32)),
            if_false: Box::new(WirInstr::I32Const(0)),
            ty: None,
        }))];
        propagate_copies_in_function(&mut body, &WirLocals::default());
        let WirInstr::Drop(select) = &body[0] else {
            panic!("expected Drop");
        };
        let WirInstr::Select { if_true, .. } = select.as_ref() else {
            panic!("expected Select");
        };
        assert_matches!(
            if_true.as_ref(),
            WirInstr::LocalGet { local, .. } if *local == id("alias"),
            "use before the copy executes must not be rewritten"
        );
    }

    #[test]
    fn copy_prop_folds_a_tee_copy_into_its_source() {
        // `a = local.tee s(v); b = s; use(a, b)` leaves `s = v; use(s, s)`.
        let mut body = vec![
            WirInstr::LocalSet {
                local: id("a"),
                value: Box::new(WirInstr::LocalTee {
                    local: id("s"),
                    value: Box::new(local_get("p", WirType::I32)),
                }),
            },
            WirInstr::LocalSet {
                local: id("b"),
                value: Box::new(local_get("s", WirType::I32)),
            },
            WirInstr::Drop(Box::new(local_get("a", WirType::I32))),
            WirInstr::Drop(Box::new(local_get("b", WirType::I32))),
        ];
        let params = WirLocals::with_params([("p".to_string(), WirType::I32)]);
        propagate_copies_in_function(&mut body, &params);
        assert_matches!(
            &body[0],
            WirInstr::LocalSet { local, value }
                if *local == id("s") && matches!(value.as_ref(), WirInstr::LocalGet { local, .. } if *local == id("p"))
        );
        assert_matches!(&body[1], WirInstr::Nop);
        for drop in &body[2..] {
            assert_matches!(
                drop,
                WirInstr::Drop(v) if matches!(v.as_ref(), WirInstr::LocalGet { local, .. } if *local == id("s"))
            );
        }
    }
}
