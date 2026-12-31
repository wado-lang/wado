//! The per-type bridge helper a reflection marker (`builtin::struct_field_get`,
//! `builtin::variant_case_extract`, …) calls. `lower` rewrites each marker into
//! a call of it, and `prelower_reach` follows the marker to it, so the two read
//! one spelling and a [`MarkerBridge`] bridge is lowered only where a marker
//! reaches it.

use crate::intrinsic::Intrinsic;
use crate::module_source::ModuleSource;
use crate::name::MarkerBridge;
use crate::tir::{CallArg, FunctionRef, MonomorphInfo, TypeId};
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

/// A [`MarkerBridge`] marker's call, by what it names.
struct MarkerCall {
    marker: Intrinsic,
    bridge: MarkerBridge,
    head: TypeId,
    /// The member type, where the bridge names one.
    member: Option<TypeId>,
}

/// What a call of `func` names, if it is a marker. A template's marker over a
/// type parameter names its bridge only once an instance substitutes the
/// parameter.
fn marker_call(tt: &TypeTable, func: &FunctionRef, type_args: &[TypeId]) -> Option<MarkerCall> {
    let marker = func.intrinsic()?;
    let bridge = *MarkerBridge::ALL.iter().find(|b| b.marker() == marker)?;
    let mi = func.monomorph_info.as_ref();
    let (head, member) = if bridge.names_member() {
        let [head, member] = marker_type_args::<2>(type_args, mi, marker);
        (head, Some(member))
    } else {
        let [shape] = marker_type_args::<1>(type_args, mi, marker);
        (shape, None)
    };
    (!tt.contains_type_param(head)).then_some(MarkerCall {
        marker,
        bridge,
        head,
        member,
    })
}

/// The bridge `func` calls, if it is a [`MarkerBridge`] marker.
pub(crate) fn bridge_callee(
    tt: &TypeTable,
    func: &FunctionRef,
    type_args: &[TypeId],
) -> Option<BridgeCallee> {
    let call = marker_call(tt, func, type_args)?;
    let head = tt.mangle_type_arg_solved(call.head);
    let name = match call.member {
        Some(member) => (call.bridge).pair_name(&head, &tt.mangle_type_arg_solved(member)),
        None => call.bridge.shape_name(&head),
    };
    Some(BridgeCallee::homed(tt, call.head, name, call.marker))
}

/// The type whose helper a call of `func` reads the tag through, if it is a
/// `builtin::variant_tag`.
pub(crate) fn tag_subject(tt: &TypeTable, func: &FunctionRef, args: &[CallArg]) -> Option<TypeId> {
    func.is_intrinsic(Intrinsic::VariantTag)
        .then(|| tt.peel_spelled_refs(args[0].expr.type_id))
}

/// The type a call of `func` needs a bridge of, if it is a marker of either
/// kind.
pub(crate) fn bridged_type(
    tt: &TypeTable,
    func: &FunctionRef,
    type_args: &[TypeId],
    args: &[CallArg],
) -> Option<TypeId> {
    tag_subject(tt, func, args).or_else(|| marker_call(tt, func, type_args).map(|call| call.head))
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
