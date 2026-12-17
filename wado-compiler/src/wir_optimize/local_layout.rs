//! Local layout: the order the emitter numbers a function's locals in. Wasm
//! declares locals as runs of one type, and a local index under 128 encodes in
//! one byte, so the locals sit grouped by Wasm type, the most used group first
//! and the most used local first within it. A local nothing reads or writes is
//! not declared.

use crate::wir::{WirFunction, WirInstr, WirLocalId, WirScalarKind, WirType};
use crate::wir_visitor::WirRefVisitor;

/// Renumber `func`'s locals into emission order, leaving the unreferenced
/// ones out. The parameters keep their places.
pub(super) fn lay_out_locals(func: &mut WirFunction) {
    let uses = use_counts(func);

    let mut groups: Vec<Group> = Vec::new();
    for (local, decl) in func.locals.declared() {
        let count = uses[local.index()];
        if count == 0 {
            continue;
        }
        let class = WasmClass::of(&decl.ty);
        match groups.iter_mut().find(|group| group.class == class) {
            Some(group) => {
                group.uses += count;
                group.members.push((local, count));
            }
            None => groups.push(Group {
                class,
                uses: count,
                members: vec![(local, count)],
            }),
        }
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group.uses));
    let order: Vec<WirLocalId> = groups
        .into_iter()
        .flat_map(|mut group| {
            group
                .members
                .sort_by_key(|(_, count)| std::cmp::Reverse(*count));
            group.members.into_iter().map(|(local, _)| local)
        })
        .collect();
    func.locals
        .reorder(&order, func.body.as_deref_mut().unwrap_or(&mut []));
}

/// Drop `func`'s locals nothing reads or writes, keeping the rest in order, so
/// a type only a dead local names is dead too.
pub(super) fn drop_unreferenced_locals(func: &mut WirFunction) {
    let uses = use_counts(func);
    let order: Vec<WirLocalId> = func
        .locals
        .declared()
        .map(|(local, _)| local)
        .filter(|local| uses[local.index()] > 0)
        .collect();
    func.locals
        .reorder(&order, func.body.as_deref_mut().unwrap_or(&mut []));
}

/// How many times each of `func`'s locals is read or written, by its index.
fn use_counts(func: &WirFunction) -> Vec<u32> {
    let mut uses = UseCount(vec![0; func.locals.len()]);
    uses.walk_body(func.body.as_deref().unwrap_or(&[]));
    uses.0
}

struct Group {
    class: WasmClass,
    uses: u32,
    members: Vec<(WirLocalId, u32)>,
}

/// What a local's Wasm declaration says: the scalar a signedness or nominal
/// type erases to, or the reference type itself.
#[derive(Clone, PartialEq)]
pub(super) enum WasmClass {
    Scalar(WirScalarKind),
    Reference(WirType),
}

impl WasmClass {
    pub(super) fn of(ty: &WirType) -> Self {
        match ty.scalar_kind() {
            Some(kind) => Self::Scalar(kind),
            None => Self::Reference(ty.clone()),
        }
    }
}

/// How many times each local is read or written, by its index.
struct UseCount(Vec<u32>);

impl WirRefVisitor for UseCount {
    fn visit_instr(&mut self, instr: &WirInstr) {
        for local in instr.local_read().into_iter().chain(instr.local_writes()) {
            self.0[local.index()] += 1;
        }
        self.walk_instr(instr);
    }
}
