//! The per-type bridge helper a reflection marker (`builtin::struct_field_get`,
//! `builtin::variant_case_extract`, …) calls. `lower` rewrites each marker into
//! a call of it, and `prelower_reach` follows the marker to it, so the two read
//! one spelling and a [`MarkerBridge`] bridge is lowered only where a marker
//! reaches it.

use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::MarkerBridge;
use crate::tir::{FunctionRef, MonomorphInfo, TypeId};
use crate::type_table::TypeTable;

/// A bridge helper: its name, homed where its head type is declared.
pub(crate) struct BridgeCallee {
    pub module_source: ModuleSource,
    pub name: String,
}

impl BridgeCallee {
    /// The helper `name`, homed where `head_ty` is declared.
    pub(crate) fn homed(tt: &TypeTable, head_ty: TypeId, name: String, marker: Intrinsic) -> Self {
        let (_, module_source) = tt
            .nominal_head(head_ty)
            .unwrap_or_else(|| panic!("{marker} marker on a type with no declaration"));
        Self {
            module_source,
            name,
        }
    }
}

/// Whether `name` is a bridge only a [`MarkerBridge`] marker calls, so a walk
/// that follows the markers reaches it without rooting it.
/// `builtin::variant_tag` is not one: which helper it reads depends on the
/// boxing `lower` plans, so its bridge stays a root.
#[must_use]
pub(crate) fn is_marker_bridge(name: &str) -> bool {
    MarkerBridge::ALL
        .iter()
        .any(|bridge| name.starts_with(bridge.prefix()))
}

/// The bridge `func` calls, if it is a [`MarkerBridge`] marker.
pub(crate) fn bridge_callee(
    tt: &TypeTable,
    func: &FunctionRef,
    type_args: &[TypeId],
) -> Option<BridgeCallee> {
    let marker = func.intrinsic()?;
    let bridge = *MarkerBridge::ALL.iter().find(|b| b.marker() == marker)?;
    let mi = func.monomorph_info.as_ref();
    let (head, name) = if bridge.names_member() {
        let [head, member] = marker_type_args::<2>(type_args, mi, marker);
        let name = bridge.pair_name(
            &tt.mangle_type_arg_solved(head),
            &tt.mangle_type_arg_solved(member),
        );
        (head, name)
    } else {
        let [shape] = marker_type_args::<1>(type_args, mi, marker);
        (shape, bridge.shape_name(&tt.mangle_type_arg_solved(shape)))
    };
    // A template's marker over a type parameter names its bridge only once an
    // instance substitutes the parameter.
    if tt.contains_type_param(head) {
        return None;
    }
    Some(BridgeCallee::homed(tt, head, name, marker))
}

/// The `N` type args a bridge marker names: the call's own, else the method's,
/// else the `impl`'s.
fn marker_type_args<const N: usize>(
    type_args: &[TypeId],
    mi: Option<&MonomorphInfo>,
    marker: Intrinsic,
) -> [TypeId; N] {
    let ta = if type_args.is_empty() {
        let mi =
            mi.unwrap_or_else(|| panic!("{marker} marker without type args or monomorph info"));
        if mi.method_type_args.is_empty() {
            &mi.impl_type_args
        } else {
            &mi.method_type_args
        }
    } else {
        type_args
    };
    *ta.first_chunk::<N>()
        .unwrap_or_else(|| panic!("{marker} marker expects {N} type args, got {ta:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::name::{is_type_bridge, variant_tag_helper_name};

    #[test]
    fn every_reflect_bridge_is_reached_through_its_marker() {
        for bridge in MarkerBridge::ALL {
            let name = if bridge.names_member() {
                bridge.pair_name("H", "M")
            } else {
                bridge.shape_name("T")
            };
            assert!(is_type_bridge(&name), "{name}");
            assert!(is_marker_bridge(&name), "{name}");
        }
    }

    #[test]
    fn a_variant_tag_bridge_stays_rooted() {
        let name = variant_tag_helper_name("V");
        assert!(is_type_bridge(&name));
        assert!(!is_marker_bridge(&name));
    }
}
