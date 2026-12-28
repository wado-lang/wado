//! Build each constant object of an immutable type once. A `struct.new` whose
//! every field is immutable and every operand a constant builds the same object
//! at each run, so each becomes a `global.get` of a global holding one. Three
//! kinds reach it: a payload-less case of a boxed variant, which a derived
//! deserializer returns for every absent field; a closure capturing nothing,
//! which an async import builds per call to lift its result; and a struct no
//! field of which is written, such as the context a handler's method runs
//! under, which a dispatcher builds per call. Building
//! a closure also costs wasmtime a hash lookup to intern the function reference
//! it stores. A `ref_eq` between two shared objects turns true, which the
//! specification allows. [`DistinctTypes`] names the objects that stay apart.
//!
//! It runs after the passes that scalarize a variant built where it is
//! consumed (`sroa_variant_return`), which key on the `struct.new` this
//! removes.

use super::dedupe_const_globals::{ConstKey, const_key};
use super::util::DistinctTypes;
use crate::hashmap::IndexMap;
use crate::name::shared_object_global_name;
use crate::wir::{
    WirGlobal, WirInstr, WirMeta, WirName, WirPackage, WirType, WirTypeDef, WirTypeId,
};
use crate::wir_visitor::WirMutVisitor;

pub(super) fn share_constant_objects(module: &mut WirPackage) {
    let mut sharer = Sharer {
        distinct: DistinctTypes::of(module),
        types: &module.types,
        shared: IndexMap::default(),
    };
    for func in &mut module.functions {
        sharer.visit_body(&mut func.body);
    }
    for (_, (name, type_id, init)) in sharer.shared {
        module.globals.push(WirGlobal {
            name: WirName { fq: name },
            ty: WirType::non_null_ref(type_id),
            mutable: false,
            wado_mutable: false,
            init,
            meta: WirMeta::default(),
        });
    }
}

struct Sharer<'a> {
    distinct: DistinctTypes,
    types: &'a [WirTypeDef],
    /// The global minted for each object, its type, and the `struct.new` it
    /// holds.
    shared: IndexMap<ConstKey, (String, WirTypeId, WirInstr)>,
}

impl Sharer<'_> {
    /// Whether `instr` builds the same object at every run: a constant, or a
    /// `struct.new` of a type whose fields are all immutable from constants.
    fn is_constant_object(&self, instr: &WirInstr) -> bool {
        match instr {
            WirInstr::StructNew { type_id, fields } => {
                self.is_immutable(type_id) && fields.iter().all(|f| self.is_constant_object(f))
            }
            WirInstr::RefAsNonNull(inner) => self.is_constant_object(inner),
            WirInstr::ArrayNewFixed { .. } | WirInstr::ArrayNewDefault { .. } => false,
            other => other.is_const_expressible(),
        }
    }

    fn is_immutable(&self, type_id: &WirTypeId) -> bool {
        match &self.types[type_id.index() as usize] {
            WirTypeDef::Struct(s) => s.fields.iter().all(|f| !f.mutable),
            // A boxed variant's own struct holds only its discriminant, which
            // nothing writes.
            WirTypeDef::Variant(_) => true,
            WirTypeDef::Enum(_)
            | WirTypeDef::Flags(_)
            | WirTypeDef::Array(_)
            | WirTypeDef::Func(_) => false,
        }
    }
}

impl WirMutVisitor for Sharer<'_> {
    fn visit_instr(&mut self, instr: &mut WirInstr) {
        let WirInstr::StructNew { type_id, .. } = &*instr else {
            self.walk_instr(instr);
            return;
        };
        let type_id = type_id.clone();
        if !self.is_constant_object(instr) || self.distinct.constructed_in(instr) {
            self.walk_instr(instr);
            return;
        }
        let key = const_key(instr).expect("a constant object has a constant key");
        let serial = self.shared.len();
        let (name, _, _) = self.shared.entry(key).or_insert_with(|| {
            (
                shared_object_global_name(type_id.fq(), serial),
                type_id.clone(),
                instr.clone(),
            )
        });
        *instr = WirInstr::GlobalGet {
            name: WirName { fq: name.clone() },
            result_ty: WirType::non_null_ref(type_id),
        };
    }
}
