//! Redundant load elimination: a `struct.get` chain off a local, or an element
//! of the array one names, read again where nothing between could have changed
//! it, reuses the first read through a temp. A `struct.set` to such a chain
//! leaves the value it stored for the next read the same way. wasmtime
//! null-checks and reloads every `struct.get` it is given, and bounds-checks
//! every `array.get`.

use crate::hashmap::{IndexMap, IndexSet};
use crate::name::minted_name;
use crate::parallel::Executor;
use crate::wir::{WirInstr, WirPackage, WirType, WirTypeDef, WirTypeId};

use super::util::{CalleeWrites, Footprint, arm_callees};

/// A read off a local: the field chain `root.f0.f1…`, outermost field last,
/// then an element of the array it names, if one is read.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Key {
    root: String,
    fields: Vec<(WirTypeId, String)>,
    elem: Option<Elem>,
}

/// An `array.get` of the array a [`Key`]'s chain names. Whether the read is
/// typed non-null varies by site, as narrowing and `cleanup` set it, so reads
/// differing in it name different temps.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Elem {
    extend: Extend,
    type_id: WirTypeId,
    index: Index,
    nonnull: bool,
}

/// How an `array.get` widens a packed element, which its result depends on.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Extend {
    Unpacked,
    Signed,
    Unsigned,
}

/// An index whose value only its locals' writes change.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Index {
    Local(String),
    Const(i32),
    Add(Box<Self>, Box<Self>),
    Sub(Box<Self>, Box<Self>),
}

impl Index {
    fn of(instr: &WirInstr) -> Option<Self> {
        let pair =
            |l: &WirInstr, r: &WirInstr| Some((Box::new(Self::of(l)?), Box::new(Self::of(r)?)));
        Some(match instr {
            WirInstr::LocalGet { name, .. } => Self::Local(name.clone()),
            WirInstr::I32Const(v) => Self::Const(*v),
            WirInstr::I32Add(l, r) => {
                let (l, r) = pair(l, r)?;
                Self::Add(l, r)
            }
            WirInstr::I32Sub(l, r) => {
                let (l, r) = pair(l, r)?;
                Self::Sub(l, r)
            }
            _ => return None,
        })
    }

    fn locals<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Self::Local(name) => out.push(name),
            Self::Const(_) => {}
            Self::Add(l, r) | Self::Sub(l, r) => {
                l.locals(out);
                r.locals(out);
            }
        }
    }
}

impl Key {
    fn of(instr: &WirInstr) -> Option<Self> {
        let (extend, type_id, array, index, result_ty) = match instr {
            WirInstr::ArrayGet {
                type_id,
                array,
                index,
                result_ty,
            } => (Extend::Unpacked, type_id, array, index, result_ty),
            WirInstr::ArrayGetS {
                type_id,
                array,
                index,
                result_ty,
            } => (Extend::Signed, type_id, array, index, result_ty),
            WirInstr::ArrayGetU {
                type_id,
                array,
                index,
                result_ty,
            } => (Extend::Unsigned, type_id, array, index, result_ty),
            chain => return Self::of_chain(chain),
        };
        let mut key = Self::of_base(array)?;
        key.elem = Some(Elem {
            extend,
            type_id: type_id.clone(),
            index: Index::of(index)?,
            nonnull: result_ty.is_nonnull_ref(),
        });
        Some(key)
    }

    /// `instr` as a local or a field chain off one.
    fn of_base(instr: &WirInstr) -> Option<Self> {
        match instr {
            WirInstr::LocalGet { name, .. } => Some(Self {
                root: name.clone(),
                fields: Vec::new(),
                elem: None,
            }),
            chain => Self::of_chain(chain),
        }
    }

    fn of_chain(instr: &WirInstr) -> Option<Self> {
        let mut fields = Vec::new();
        let mut cur = instr;
        while let WirInstr::StructGet {
            type_id,
            field_name,
            expr,
            ..
        } = cur
        {
            fields.push((type_id.clone(), field_name.clone()));
            cur = expr;
        }
        let WirInstr::LocalGet { name, .. } = cur else {
            return None;
        };
        if fields.is_empty() {
            return None;
        }
        fields.reverse();
        Some(Self {
            root: name.clone(),
            fields,
            elem: None,
        })
    }

    /// Every local the read's value depends on: the root, and the index's.
    fn locals(&self) -> Vec<&str> {
        let mut out = vec![self.root.as_str()];
        if let Some(elem) = &self.elem {
            elem.index.locals(&mut out);
        }
        out
    }

    /// The chain a `struct.set` of `field_name` on `receiver` writes, or `None`
    /// where the store may move that chain: one it reads through a field of the
    /// same name.
    pub(super) fn of_store(
        receiver: &WirInstr,
        type_id: &WirTypeId,
        field_name: &str,
    ) -> Option<Self> {
        let mut key = Self::of_base(receiver)?;
        if key.fields.iter().any(|(_, name)| name == field_name) {
            return None;
        }
        key.fields.push((type_id.clone(), field_name.to_string()));
        Some(key)
    }

    /// Whether `writes` may make the chain name another place: a write to its
    /// root, or to a field it reads on the way to the last one.
    pub(super) fn moved_by(&self, writes: &Footprint) -> bool {
        let Some(mut fields) = writes.fields() else {
            return true;
        };
        let through = &self.fields[..self.fields.len() - 1];
        writes.has_local(&self.root) || fields.any(|f| through.iter().any(|(_, name)| name == f))
    }

    /// The last field, the one the chain names.
    pub(super) fn field(&self) -> &str {
        &self.fields.last().expect("a chain names a field").1
    }
}

/// Chains whose value a temp can supply here, each with its defining temp.
///
/// A chain is named by its position in the function's [`Key`] table, so the
/// clone each `Block`, `Loop` and `If` takes copies no `Key`.
#[derive(Clone, Default)]
struct Avail {
    chains: IndexMap<usize, usize>,
    /// The chains depending on each local, read through each field, and
    /// reading an array element, so a write reaches the chains it ends and no
    /// others. They hold exactly the keys of `chains`, as every `If` clones
    /// them.
    by_local: IndexMap<String, IndexSet<usize>>,
    by_field: IndexMap<String, IndexSet<usize>>,
    elems: IndexSet<usize>,
}

impl Avail {
    fn get(&self, chain: usize) -> Option<usize> {
        self.chains.get(&chain).copied()
    }

    fn insert(&mut self, keys: &IndexSet<Key>, chain: usize, id: usize) {
        let key = &keys[chain];
        for local in key.locals() {
            self.by_local
                .entry(local.to_string())
                .or_default()
                .insert(chain);
        }
        for (_, field) in &key.fields {
            self.by_field
                .entry(field.clone())
                .or_default()
                .insert(chain);
        }
        if key.elem.is_some() {
            self.elems.insert(chain);
        }
        self.chains.insert(chain, id);
    }

    fn retain(&mut self, keys: &IndexSet<Key>, mut keep: impl FnMut(usize, usize) -> bool) {
        let dropped: Vec<usize> = self
            .chains
            .iter()
            .filter(|(chain, id)| !keep(**chain, **id))
            .map(|(chain, _)| *chain)
            .collect();
        for chain in dropped {
            self.forget(keys, chain);
        }
    }

    fn forget_written(&mut self, keys: &IndexSet<Key>, writes: &Footprint) {
        let Some(fields) = writes.fields() else {
            *self = Self::default();
            return;
        };
        let elems = writes.may_write_arrays().then_some(&self.elems);
        let ended: Vec<usize> = writes
            .locals()
            .filter_map(|local| self.by_local.get(local))
            .chain(fields.filter_map(|field| self.by_field.get(field)))
            .chain(elems)
            .flatten()
            .copied()
            .collect();
        for chain in ended {
            self.forget(keys, chain);
        }
    }

    fn forget(&mut self, keys: &IndexSet<Key>, chain: usize) {
        if self.chains.swap_remove(&chain).is_none() {
            return;
        }
        let key = &keys[chain];
        for local in key.locals() {
            if let Some(chains) = self.by_local.get_mut(local) {
                chains.swap_remove(&chain);
            }
        }
        self.elems.swap_remove(&chain);
        for (_, field) in &key.fields {
            if let Some(chains) = self.by_field.get_mut(field) {
                chains.swap_remove(&chain);
            }
        }
    }
}

struct Temp {
    name: String,
    ty: WirType,
    used: bool,
}

struct Reuser<'c> {
    types: &'c [WirTypeDef],
    /// What the arm being visited consults (`arm_callees`).
    callees: Option<&'c CalleeWrites>,
    /// Every chain the function reads, which [`Avail`] names by position.
    keys: IndexSet<Key>,
    avail: Avail,
    temps: Vec<Temp>,
    taken: IndexSet<String>,
}

impl Reuser<'_> {
    fn visit_body(&mut self, body: &mut [WirInstr]) {
        for instr in body {
            self.visit(instr);
        }
    }

    /// What is available where `arm` falls through, or `None` where it never
    /// does.
    fn visit_arm(&mut self, arm: &mut [WirInstr], entry: &Avail) -> Option<Avail> {
        self.avail.clone_from(entry);
        let callees = self.callees;
        self.callees = arm_callees(arm, callees);
        self.visit_body(arm);
        self.callees = callees;
        let falls_through = !arm.last().is_some_and(WirInstr::always_diverges);
        falls_through.then(|| std::mem::take(&mut self.avail))
    }

    /// Walk `instr` in evaluation order, reusing what is available and
    /// recording what becomes so.
    fn visit(&mut self, instr: &mut WirInstr) {
        if let Some(key) = Key::of(instr) {
            self.visit_chain(instr, key);
            return;
        }
        match instr {
            WirInstr::Block { body, .. } => {
                let before = self.avail.clone();
                self.visit_body(body);
                self.avail = before;
                self.avail
                    .forget_written(&self.keys, &Footprint::writes_all(body, self.callees));
            }
            WirInstr::Loop { body, .. } => {
                self.avail
                    .forget_written(&self.keys, &Footprint::writes_all(body, self.callees));
                let entry = self.avail.clone();
                self.visit_body(body);
                self.avail = entry;
            }
            WirInstr::If {
                condition,
                then_body,
                else_body,
                ..
            } => {
                self.visit(condition);
                let before = self.avail.clone();
                let then_end = self.visit_arm(then_body, &before);
                let else_end = match else_body {
                    Some(else_body) => self.visit_arm(else_body, &before),
                    None => Some(before.clone()),
                };
                self.avail = before;
                self.avail.retain(&self.keys, |chain, id| {
                    [&then_end, &else_end]
                        .into_iter()
                        .flatten()
                        .all(|end| end.get(chain) == Some(id))
                });
            }
            WirInstr::StructSet { .. } => self.visit_store(instr),
            _ => {
                instr.for_each_boxed_child_mut(&mut |child| self.visit(child));
                self.avail
                    .forget_written(&self.keys, &Footprint::writes_of_node(instr, self.callees));
            }
        }
    }

    fn visit_chain(&mut self, instr: &mut WirInstr, key: Key) {
        let (chain, _) = self.keys.insert_full(key);
        let ty = match instr {
            WirInstr::StructGet { result_ty, .. }
            | WirInstr::ArrayGet { result_ty, .. }
            | WirInstr::ArrayGetS { result_ty, .. }
            | WirInstr::ArrayGetU { result_ty, .. } => result_ty.clone(),
            _ => unreachable!("a key is read off a struct.get or an array.get"),
        };
        if let Some(id) = self.avail.get(chain) {
            let temp = &mut self.temps[id];
            temp.used = true;
            *instr = WirInstr::LocalGet {
                name: temp.name.clone(),
                result_ty: ty,
            };
            return;
        }
        instr.for_each_boxed_child_mut(&mut |child| self.visit(child));
        self.supply(chain, instr, ty);
    }

    /// A `struct.set` writes its chain the value it stores, which a later read
    /// can take while nothing writes the chain again. A packed field truncates
    /// what it stores, so its read differs from the value.
    fn visit_store(&mut self, instr: &mut WirInstr) {
        let own_writes = Footprint::writes_of_node(instr, self.callees);
        let WirInstr::StructSet {
            type_id,
            field_name,
            expr,
            value,
        } = instr
        else {
            unreachable!("visit_store takes a struct.set");
        };
        let key = Key::of_store(expr, type_id, field_name);
        self.visit(expr);
        self.visit(value);
        self.avail.forget_written(&self.keys, &own_writes);
        let Some(key) = key else {
            return;
        };
        let WirTypeDef::Struct(def) = &self.types[type_id.index() as usize] else {
            unreachable!("struct.set names a struct type");
        };
        let ty = &def.field(field_name).ty;
        if ty.packed_bits().is_some()
            || key.moved_by(&Footprint::writes_all(
                std::slice::from_ref(value),
                self.callees,
            ))
        {
            return;
        }
        let ty = ty.clone();
        let (chain, _) = self.keys.insert_full(key);
        self.supply(chain, value, ty);
    }

    /// Make `chain` available as a fresh temp `value` sets.
    fn supply(&mut self, chain: usize, value: &mut WirInstr, ty: WirType) {
        let id = self.temps.len();
        let name = minted_name("load", id);
        assert!(
            !self.taken.contains(&name),
            "only this pass mints `$load_` locals, once per function"
        );
        self.temps.push(Temp {
            name: name.clone(),
            ty,
            used: false,
        });
        self.avail.insert(&self.keys, chain, id);
        let set = std::mem::replace(value, WirInstr::Nop);
        *value = WirInstr::LocalTee {
            name,
            value: Box::new(set),
        };
    }
}

/// Strip the tee off every candidate no later read reused.
fn unwrap_unused(instr: &mut WirInstr, unused: &IndexSet<String>) {
    instr.for_each_boxed_child_mut(&mut |child| unwrap_unused(child, unused));
    if let WirInstr::LocalTee { name, value } = instr
        && unused.contains(name)
    {
        let get = std::mem::replace(&mut **value, WirInstr::Nop);
        *instr = get;
    }
}

pub(super) fn reuse_loads(module: &mut WirPackage, exec: &Executor) {
    let callees = CalleeWrites::of_module(module);
    let types = &module.types;
    exec.for_each_mut(&mut module.functions, |func| {
        let locals = func.declared_locals();
        let Some(body) = &mut func.body else {
            return;
        };
        let mut reuser = Reuser {
            types,
            callees: Some(&callees),
            keys: IndexSet::default(),
            avail: Avail::default(),
            temps: Vec::new(),
            taken: locals
                .iter()
                .map(|(name, _)| name)
                .chain(func.param_names.iter().map(String::as_str))
                .map(str::to_string)
                .collect(),
        };
        reuser.visit_body(body);
        if reuser.temps.is_empty() {
            return;
        }
        let (used, unused): (Vec<Temp>, Vec<Temp>) =
            reuser.temps.into_iter().partition(|temp| temp.used);
        let unused: IndexSet<String> = unused.into_iter().map(|temp| temp.name).collect();
        for instr in body.iter_mut() {
            unwrap_unused(instr, &unused);
        }
        let decls = used
            .into_iter()
            .map(|Temp { name, ty, .. }| WirInstr::DeclareLocal { name, ty });
        body.splice(0..0, decls);
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn elem_read(nullable: bool) -> WirInstr {
        let array_ty = WirTypeId::new(0, Arc::from("a"));
        WirInstr::ArrayGet {
            type_id: array_ty.clone(),
            array: Box::new(WirInstr::LocalGet {
                name: "xs".into(),
                result_ty: WirType::Ref {
                    type_id: array_ty.clone(),
                    nullable: false,
                },
            }),
            index: Box::new(WirInstr::I32Const(0)),
            result_ty: WirType::Ref {
                type_id: array_ty,
                nullable,
            },
        }
    }

    fn reuse(body: &mut [WirInstr]) {
        Reuser {
            types: &[],
            callees: None,
            keys: IndexSet::default(),
            avail: Avail::default(),
            temps: Vec::new(),
            taken: IndexSet::default(),
        }
        .visit_body(body);
    }

    #[test]
    fn a_read_typed_otherwise_keeps_its_own_load() {
        let mut body = vec![
            WirInstr::Drop(Box::new(elem_read(true))),
            WirInstr::Drop(Box::new(elem_read(false))),
        ];
        reuse(&mut body);
        let WirInstr::Drop(second) = &body[1] else {
            panic!("{body:?}");
        };
        assert!(!matches!(**second, WirInstr::LocalGet { .. }), "{body:?}");
    }

    #[test]
    fn a_read_typed_alike_takes_the_first_load() {
        let mut body = vec![
            WirInstr::Drop(Box::new(elem_read(false))),
            WirInstr::Drop(Box::new(elem_read(false))),
        ];
        reuse(&mut body);
        let WirInstr::Drop(second) = &body[1] else {
            panic!("{body:?}");
        };
        assert!(matches!(**second, WirInstr::LocalGet { .. }), "{body:?}");
    }
}
