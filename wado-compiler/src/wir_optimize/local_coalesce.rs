//! Local coalescing: locals of one Wasm type that never hold values at once
//! share one slot, as a register allocator shares a register. A `bool` and a
//! `u32` are both an `i32` there, so they may share. Two locals interfere when
//! one is written where the other is live ([`Flow`]), except that a copy
//! `x = y` leaves `x` and `y` free to share, holding one value. A local live
//! at the entry holds the zero Wasm starts it at, so it is written there, as
//! each parameter is with its argument. A parameter keeps its slot and can
//! absorb a local that never overlaps it.

use crate::hashmap::IndexSet;
use crate::parallel::Executor;
use crate::wir::{WirFunction, WirInstr, WirLocalId, WirLocals, WirPackage};
use crate::wir_optimize::local_layout::WasmClass;
use crate::wir_optimize::local_nullability::relax_unset_nonnull_locals_in;
use crate::wir_visitor::WirMutVisitor;

use super::liveness::{Flow, Observer, Store};
use super::util::Bits;

/// Point each local at the slot it shares, dropping the self-copies that
/// leaves; layout then drops the locals no longer referenced.
pub(super) fn coalesce_locals(module: &mut WirPackage, exec: &Executor) {
    exec.for_each_mut(&mut module.functions, coalesce_function);
}

/// A slot holds one Wasm type, so each local's nullability is settled before
/// any shares one.
fn coalesce_function(func: &mut WirFunction) {
    relax_unset_nonnull_locals_in(func);
    let WirFunction { body, locals, .. } = func;
    let slot_of = plan_slots(body, locals);
    if slot_of
        .iter()
        .enumerate()
        .any(|(i, slot)| slot.index() != i)
    {
        Rename { slot_of: &slot_of }.visit_body(body);
    }
}

/// The local whose slot each local shares, by [`WirLocalId::index`]: itself
/// where it keeps its own.
fn plan_slots(body: &[WirInstr], locals: &WirLocals) -> Vec<WirLocalId> {
    let flow = Flow::of(body, locals);
    let class: Vec<WasmClass> = locals.iter().map(|(_, l)| WasmClass::of(&l.ty)).collect();
    let is_param = |local: usize| local < locals.param_count();
    let interference = Interference::of(&flow, is_param);

    // The accessed parameters first, as they own their slots; then the other
    // accessed locals, in the order first accessed.
    let mut params: Vec<usize> = flow
        .accessed
        .iter()
        .copied()
        .filter(|&l| is_param(l))
        .collect();
    params.sort_unstable();
    let order = params
        .into_iter()
        .chain(flow.accessed.iter().copied().filter(|&l| !is_param(l)));

    let mut slots: Vec<Slot> = Vec::new();
    let mut slot_of: Vec<WirLocalId> = locals.iter().map(|(id, _)| id).collect();
    let mut slot_index: Vec<Option<usize>> = vec![None; locals.len()];
    for local in order {
        let fits = |slot: &Slot| slot.class == class[local] && !slot.interference.contains(local);
        // A slot holding a copy's other end first, so the copy goes.
        let shared = if is_param(local) {
            None
        } else {
            interference.copies[local]
                .iter()
                .filter_map(|&partner| slot_index[partner])
                .chain(0..slots.len())
                .find(|&s| fits(&slots[s]))
        };
        let slot = if let Some(s) = shared {
            slot_of[local] = slots[s].owner;
            s
        } else {
            slots.push(Slot {
                class: class[local].clone(),
                owner: locals.id(local),
                interference: Bits::new(locals.len()),
            });
            slots.len() - 1
        };
        slots[slot].interference.union(&interference.edges[local]);
        slot_index[local] = Some(slot);
    }
    slot_of
}

struct Slot {
    class: WasmClass,
    owner: WirLocalId,
    /// The locals any member interferes with.
    interference: Bits,
}

/// Which locals hold values at once, and which a copy joins.
struct Interference {
    edges: Vec<Bits>,
    /// The locals each local is copied to or from.
    copies: Vec<IndexSet<usize>>,
}

impl Interference {
    fn of(flow: &Flow, is_param: impl Fn(usize) -> bool) -> Self {
        let width = flow.width;
        let mut found = Self {
            edges: vec![Bits::new(width); width],
            copies: vec![IndexSet::default(); width],
        };
        let entry = flow.run(&mut found);
        // Every parameter holds its argument at the entry, and every local live
        // there its zero.
        for local in (0..width).filter(|&l| is_param(l) || entry.contains(l)) {
            let mut others = entry.clone();
            others.remove(local);
            found.edges[local].union(&others);
        }
        let one_way = found.edges.clone();
        for (local, edges) in one_way.iter().enumerate() {
            for other in edges.iter() {
                found.edges[other].insert(local);
            }
        }
        found
    }
}

impl Observer for Interference {
    fn store(&mut self, store: &Store, live_after: &Bits) {
        match store {
            Store::One { local, copy_of, .. } => {
                let mut others = live_after.clone();
                others.remove(*local);
                if let Some(source) = *copy_of {
                    others.remove(source);
                    if source != *local {
                        self.copies[*local].insert(source);
                        self.copies[source].insert(*local);
                    }
                }
                self.edges[*local].union(&others);
            }
            Store::Bind(locals) => {
                let mut written = live_after.clone();
                for &local in locals {
                    written.insert(local);
                }
                for &local in locals {
                    let mut others = written.clone();
                    others.remove(local);
                    self.edges[local].union(&others);
                }
            }
        }
    }

    // A loop pass whose head then moves sees less live than the final pass
    // does, so what it records the final pass records too.
    fn mark(&self) -> usize {
        0
    }

    fn rollback(&mut self, _: usize) {}
}

struct Rename<'a> {
    slot_of: &'a [WirLocalId],
}

impl WirMutVisitor for Rename<'_> {
    fn visit_body(&mut self, body: &mut Vec<WirInstr>) {
        self.walk_body(body);
        body.retain(|instr| !matches!(instr, WirInstr::Nop));
    }

    fn visit_instr(&mut self, instr: &mut WirInstr) {
        self.walk_instr(instr);
        instr.for_each_local_mut(|local| *local = self.slot_of[local.index()]);
        let self_copy = matches!(
            instr,
            WirInstr::LocalSet { local, value } | WirInstr::LocalTee { local, value }
                if value.local_value() == Some(*local)
        );
        if !self_copy {
            return;
        }
        // `x = x` goes; `x = local.tee x(v)` is the tee's store alone, and
        // a tee of either yields the value its operand left in `x`.
        *instr = match std::mem::replace(instr, WirInstr::Nop) {
            WirInstr::LocalSet { value, .. } => match *value {
                WirInstr::LocalTee { local, value } => WirInstr::LocalSet { local, value },
                _ => WirInstr::Nop,
            },
            WirInstr::LocalTee { value, .. } => *value,
            _ => unreachable!("a self-copy is a store"),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wir::{WirAbstractHeapType, WirType, WirTypeId};

    /// A function's locals, named for the tests to refer to.
    struct Locals(WirLocals);

    impl Locals {
        fn new(params: &[(&str, WirType)], declared: &[(&str, WirType)]) -> Self {
            let named = |&(name, ref ty): &(&str, WirType)| (name.to_string(), ty.clone());
            let mut locals = WirLocals::with_params(params.iter().map(named));
            for (name, ty) in declared.iter().map(named) {
                locals.add(name, ty);
            }
            Self(locals)
        }

        fn id(&self, name: &str) -> WirLocalId {
            self.0
                .iter()
                .find(|(_, local)| local.name == name)
                .map(|(id, _)| id)
                .unwrap_or_else(|| panic!("no local `{name}`"))
        }

        fn set(&self, name: &str, value: WirInstr) -> WirInstr {
            WirInstr::LocalSet {
                local: self.id(name),
                value: Box::new(value),
            }
        }

        fn get(&self, name: &str) -> WirInstr {
            let local = self.id(name);
            WirInstr::LocalGet {
                local,
                result_ty: self.0.ty(local).clone(),
            }
        }

        fn use_of(&self, name: &str) -> WirInstr {
            WirInstr::Drop(Box::new(self.get(name)))
        }

        /// Each local that shares another's slot, with that local, by name.
        fn renames(&self, body: &[WirInstr]) -> Vec<(String, String)> {
            plan_slots(body, &self.0)
                .into_iter()
                .enumerate()
                .filter(|&(i, slot)| slot.index() != i)
                .map(|(i, slot)| {
                    let name = |id| self.0.name(id).to_string();
                    (name(self.0.id(i)), name(slot))
                })
                .collect()
        }
    }

    fn i32s(names: &[&'static str]) -> Vec<(&'static str, WirType)> {
        names.iter().map(|&name| (name, WirType::I32)).collect()
    }

    fn merged(from: &str, into: &str) -> (String, String) {
        (from.to_string(), into.to_string())
    }

    #[test]
    fn disjoint_locals_share_a_slot() {
        let l = Locals::new(&[], &i32s(&["a", "b"]));
        let body = [
            l.set("a", WirInstr::I32Const(1)),
            l.use_of("a"),
            l.set("b", WirInstr::I32Const(2)),
            l.use_of("b"),
        ];
        assert_eq!(l.renames(&body), [merged("b", "a")]);
    }

    #[test]
    fn locals_of_one_wasm_type_share_a_slot() {
        let l = Locals::new(&[], &[("a", WirType::Bool), ("b", WirType::I32)]);
        let body = [
            l.set("a", WirInstr::I32Const(1)),
            l.use_of("a"),
            l.set("b", WirInstr::I32Const(2)),
            l.use_of("b"),
        ];
        assert_eq!(l.renames(&body), [merged("b", "a")]);
    }

    #[test]
    fn overlapping_locals_or_types_keep_their_slots() {
        let l = Locals::new(&[], &i32s(&["a", "b"]));
        let overlapping = [
            l.set("a", WirInstr::I32Const(1)),
            l.set("b", WirInstr::I32Const(2)),
            l.use_of("a"),
            l.use_of("b"),
        ];
        assert_eq!(l.renames(&overlapping), []);
        let l = Locals::new(&[], &[("a", WirType::I32), ("b", WirType::I64)]);
        let typed = [
            l.set("a", WirInstr::I32Const(1)),
            l.use_of("a"),
            l.set("b", WirInstr::I64Const(2)),
            l.use_of("b"),
        ];
        assert_eq!(l.renames(&typed), []);
    }

    /// `x` is read at the top of each iteration, so it is live over the whole
    /// loop and `y` cannot take it.
    #[test]
    fn a_value_crossing_the_back_edge_holds_its_slot_over_the_loop() {
        let l = Locals::new(&[], &i32s(&["x", "y"]));
        let body = [
            l.set("x", WirInstr::I32Const(0)),
            WirInstr::Loop {
                label: None,
                body: vec![
                    l.use_of("x"),
                    l.set("y", WirInstr::I32Const(1)),
                    l.use_of("y"),
                    WirInstr::BrIf {
                        depth: 0,
                        condition: Box::new(WirInstr::I32Const(1)),
                    },
                ],
            },
        ];
        assert_eq!(l.renames(&body), []);
    }

    /// Both locals are written first, at the loop's top level, every
    /// iteration: neither value crosses the back edge.
    #[test]
    fn locals_written_fresh_each_iteration_share_a_slot() {
        let l = Locals::new(&[], &i32s(&["a", "b"]));
        let body = [WirInstr::Loop {
            label: None,
            body: vec![
                l.set("a", WirInstr::I32Const(1)),
                l.use_of("a"),
                l.set("b", WirInstr::I32Const(2)),
                l.use_of("b"),
                WirInstr::BrIf {
                    depth: 0,
                    condition: Box::new(WirInstr::I32Const(1)),
                },
            ],
        }];
        assert_eq!(l.renames(&body), [merged("b", "a")]);
    }

    fn branch_writing(l: &Locals, name: &str, value: i32) -> Vec<WirInstr> {
        vec![l.set(name, WirInstr::I32Const(value))]
    }

    #[test]
    fn a_local_written_on_every_path_starts_at_its_write() {
        let l = Locals::new(&[], &i32s(&["z", "a"]));
        let body = [
            l.set("z", WirInstr::I32Const(5)),
            l.use_of("z"),
            WirInstr::If {
                condition: Box::new(WirInstr::I32Const(1)),
                then_body: branch_writing(&l, "a", 1),
                else_body: Some(branch_writing(&l, "a", 2)),
                result: None,
            },
            l.use_of("a"),
        ];
        assert_eq!(l.renames(&body), [merged("a", "z")]);
    }

    /// The read after the one-armed `if` may see the zero `a` starts at, which
    /// `z`'s slot no longer holds.
    #[test]
    fn a_local_read_before_any_write_keeps_the_entry_zero() {
        let l = Locals::new(&[], &i32s(&["z", "a"]));
        let body = [
            l.set("z", WirInstr::I32Const(5)),
            l.use_of("z"),
            WirInstr::If {
                condition: Box::new(WirInstr::I32Const(1)),
                then_body: branch_writing(&l, "a", 1),
                else_body: None,
                result: None,
            },
            l.use_of("a"),
        ];
        assert_eq!(l.renames(&body), []);
    }

    /// `a` is last read in the `then` arm before `b` is written there, and
    /// read in the `else` arm, where `b` is never live.
    #[test]
    fn a_local_dead_on_one_arm_shares_with_one_written_there() {
        let l = Locals::new(&[], &i32s(&["a", "b"]));
        let body = [
            l.set("a", WirInstr::I32Const(1)),
            WirInstr::If {
                condition: Box::new(WirInstr::I32Const(1)),
                then_body: vec![
                    l.use_of("a"),
                    l.set("b", WirInstr::I32Const(2)),
                    l.use_of("b"),
                ],
                else_body: Some(vec![l.use_of("a")]),
                result: None,
            },
        ];
        assert_eq!(l.renames(&body), [merged("b", "a")]);
    }

    /// A multi-value bind writes its targets at once: a dead first target
    /// still holds its slot while the second is written.
    #[test]
    fn targets_of_one_bind_never_share_a_slot() {
        let l = Locals::new(&[], &i32s(&["q", "r"]));
        let body = [
            WirInstr::MultiValueLocalBind {
                instr: Box::new(WirInstr::Unreachable),
                locals: vec![Some(l.id("q")), Some(l.id("r"))],
            },
            l.use_of("r"),
        ];
        assert_eq!(l.renames(&body), []);
    }

    /// `b` is written in both arms and read after them, which Wasm's
    /// block-scoped rule rejects for a non-null local, so `b` is declared
    /// nullable. Sharing `a`'s slot would make `a` nullable too.
    #[test]
    fn a_local_read_unset_to_wasm_keeps_out_of_a_non_null_slot() {
        let type_id = WirTypeId::new(0, "T".into());
        let ty = WirType::non_null_ref(type_id.clone());
        let l = Locals::new(&[], &[("a", ty.clone()), ("b", ty)]);
        let new = || WirInstr::RefCast {
            type_id: type_id.clone(),
            nullable: false,
            expr: Box::new(WirInstr::RefNull {
                heap_type: WirAbstractHeapType::Any,
            }),
        };
        let body = vec![
            l.set("a", new()),
            l.use_of("a"),
            WirInstr::If {
                condition: Box::new(WirInstr::I32Const(1)),
                then_body: vec![l.set("b", new())],
                else_body: Some(vec![l.set("b", new())]),
                result: None,
            },
            l.use_of("b"),
        ];
        let [a, b] = [l.id("a"), l.id("b")];
        let mut func = WirFunction::for_test("f", l.0, body);
        coalesce_function(&mut func);
        assert!(func.locals.is_nonnull_ref(a));
        assert!(func.locals.is_nullable_ref(b));
    }

    #[test]
    fn a_parameter_absorbs_a_local_after_its_last_read() {
        let l = Locals::new(&i32s(&["p"]), &i32s(&["a"]));
        let body = [
            l.use_of("p"),
            l.set("a", WirInstr::I32Const(1)),
            l.use_of("a"),
        ];
        assert_eq!(l.renames(&body), [merged("a", "p")]);
    }

    /// A local read before any write would see the parameter's argument in
    /// its slot, not its zero, though the argument itself is never read.
    #[test]
    fn a_local_live_at_the_entry_keeps_out_of_a_parameter() {
        let l = Locals::new(&i32s(&["p"]), &i32s(&["a"]));
        let body = [
            l.use_of("a"),
            l.set("p", WirInstr::I32Const(1)),
            l.use_of("p"),
        ];
        assert_eq!(l.renames(&body), []);
    }

    #[test]
    fn a_copy_between_merged_locals_disappears() {
        let l = Locals::new(&[], &i32s(&["a", "b"]));
        let mut body = vec![
            l.set("a", WirInstr::I32Const(1)),
            l.set("b", l.get("a")),
            l.use_of("b"),
        ];
        let slot_of = plan_slots(&body, &l.0);
        Rename { slot_of: &slot_of }.visit_body(&mut body);
        assert_eq!(body.len(), 2);
        let a = l.id("a");
        assert!(matches!(&body[1], WirInstr::Drop(read) if read.local_read() == Some(a)));
    }

    /// A copy whose ends are both live after it still shares a slot: they
    /// hold one value until one is written again.
    #[test]
    fn a_copy_shares_a_slot_while_both_ends_are_live() {
        let l = Locals::new(&[], &i32s(&["a", "b"]));
        let body = [
            l.set("a", WirInstr::I32Const(1)),
            l.set("b", l.get("a")),
            l.use_of("a"),
            l.use_of("b"),
        ];
        assert_eq!(l.renames(&body), [merged("b", "a")]);
    }

    /// `b = local.tee a(v)` is a copy too: both hold `v`. Once they share a
    /// slot, the outer store goes and the tee becomes the store.
    #[test]
    fn a_store_of_a_tee_is_a_copy() {
        let l = Locals::new(&[], &i32s(&["a", "b"]));
        let tee = WirInstr::LocalTee {
            local: l.id("a"),
            value: Box::new(WirInstr::I32Const(1)),
        };
        let mut body = vec![l.set("b", tee), l.use_of("a"), l.use_of("b")];
        assert_eq!(l.renames(&body), [merged("b", "a")]);
        let slot_of = plan_slots(&body, &l.0);
        Rename { slot_of: &slot_of }.visit_body(&mut body);
        let a = l.id("a");
        assert!(matches!(
            &body[0],
            WirInstr::LocalSet { local, value } if *local == a && matches!(**value, WirInstr::I32Const(1))
        ));
    }
}
