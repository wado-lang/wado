//! Declare each struct field no `struct.set` writes immutable. WIR build
//! declares every field of a Wado struct mutable, since it has yet to see the
//! writes. `share_constant_objects` builds an object once only where nothing
//! can write it, which is what this lets it see.

use crate::wir::{WirInstr, WirPackage, WirTypeDef};

pub(super) fn freeze_unwritten_fields(module: &mut WirPackage) {
    for def in &mut module.types {
        if let WirTypeDef::Struct(def) = def {
            for field in &mut def.fields {
                field.mutable = false;
            }
        }
    }
    for instr in module.functions.iter().flat_map(|func| &func.body) {
        thaw_written(instr, &mut module.types);
    }
}

fn thaw_written(instr: &WirInstr, types: &mut [WirTypeDef]) {
    if let WirInstr::StructSet { type_id, field, .. } = instr {
        let WirTypeDef::Struct(def) = &mut types[type_id.index() as usize] else {
            unreachable!("`struct.set` of `{}`, which is no struct", type_id.fq());
        };
        def.fields[field.index() as usize].mutable = true;
    }
    instr.for_each_child(&mut |child| thaw_written(child, types));
}
