//! The types a fact holds, which [`super::item_reads`] tells liveness of.
//!
//! Each record is taken apart field by field, with no `..`. So a fact or a field
//! added later does not compile until someone says which types it holds. A type
//! left out here gets no impl derived, and the compile then fails far from the
//! cause.

use super::sem::types::{
    AssertCaptureInfo, BodyFacts, CaptureEntry, CaptureMode, ClosureCaptureInfo, CoercionChoice,
    DefaultSite, DesugarKind, ForOfIndexWalk, ForOfIteratorInfo, ForOfStart, FromCallFacts,
    GenericInstantiation, HandlerBindingFacts, HandlerEffectEntry, IndirectCallee,
    KeyValueCoercionFacts, ListViewConversion, LiteralCallee, LiteralConversion, LiteralFromCall,
    MethodDispatch, OperatorDispatch, SequenceCoercionFacts, StaticAnswer, StaticMethodDispatch,
    with_body_facts,
};
use crate::ast::AstId;
use crate::defs::DefId;
use crate::name::RefKind;
use crate::tir::{FunctionRef, MonomorphInfo, TypeId};

trait HoldsTypes {
    fn add_types(&self, found: &mut Vec<TypeId>);
}

macro_rules! facts_hold_types {
    ($($(#[$doc:meta])* $accessor:ident => $name:ident : $val:ty),+ $(,)?) => {
        impl BodyFacts {
            /// Add the types recorded at the node `id` to `found`.
            pub(super) fn add_types_at(&self, id: AstId, found: &mut Vec<TypeId>) {
                $(
                    if let Some(fact) = self.$name.get(&id) {
                        fact.add_types(found);
                    }
                )+
            }
        }
    };
}
with_body_facts!(facts_hold_types);

/// A fact that holds no type.
macro_rules! holds_no_types {
    ($($fact:ty),+ $(,)?) => {
        $(
            impl HoldsTypes for $fact {
                fn add_types(&self, _found: &mut Vec<TypeId>) {}
            }
        )+
    };
}
holds_no_types!(
    AssertCaptureInfo,
    DefId,
    DesugarKind,
    IndirectCallee,
    RefKind,
    u32
);

impl HoldsTypes for TypeId {
    fn add_types(&self, found: &mut Vec<TypeId>) {
        found.push(*self);
    }
}

impl<T: HoldsTypes> HoldsTypes for Vec<T> {
    fn add_types(&self, found: &mut Vec<TypeId>) {
        for item in self {
            item.add_types(found);
        }
    }
}

impl<T: HoldsTypes> HoldsTypes for Option<T> {
    fn add_types(&self, found: &mut Vec<TypeId>) {
        if let Some(item) = self {
            item.add_types(found);
        }
    }
}

/// Implement [`HoldsTypes`] for a record by its fields: those before the `;`
/// hold types, and those after it hold none.
macro_rules! record_holds_types {
    ($($record:ident { $($held:ident),* ; $($other:ident),* })+) => {
        $(
            impl HoldsTypes for $record {
                fn add_types(&self, found: &mut Vec<TypeId>) {
                    let Self { $($held,)* $($other: _,)* } = self;
                    $($held.add_types(found);)*
                }
            }
        )+
    };
}
record_holds_types! {
    CaptureEntry { type_id, mode; name }
    ClosureCaptureInfo { captures, declared_return, return_type; lent, effects }
    CoercionChoice { target_type; kind }
    ForOfIndexWalk { len, lend, item_type; }
    ForOfIteratorInfo {
        start, next, item_type, iter_type;
        in_place, next_def, next_self_kind, next_params
    }
    ForOfStart { func; def, self_kind }
    FromCallFacts {
        from_type, receiver_args, impl_type_args;
        method_def, module_source, target_name, type_param_receiver, trait_name
    }
    FunctionRef { monomorph_info; module_source, name, template, method_info }
    GenericInstantiation { type_args, instance_type; is_union }
    HandlerBindingFacts { effects, handler_type; bundle_group }
    HandlerEffectEntry { trait_type_args; impl_def, effect }
    KeyValueCoercionFacts { value_type, pair_type, newtype_cast_to, call, spread; }
    ListViewConversion { view, answering; }
    LiteralCallee {
        type_arg_ids;
        method_def, impl_def, impl_module_source, trait_name, target_base_name, type_arg_names,
        method
    }
    LiteralConversion { literal_type, target, call; }
    LiteralFromCall { from_type, output_type, callee; }
    MethodDispatch {
        function_ref, param_types, method_type_args, return_type;
        method_def, self_kind, param_is_mut, param_defaults, selection
    }
    MonomorphInfo { impl_type_args, method_type_args; generic_name }
    OperatorDispatch { function_ref, return_type; method_def, self_kind, arg_ref_wraps }
    SequenceCoercionFacts { element_type, newtype_cast_to, call; }
    StaticMethodDispatch {
        answer, function_ref, type_args, param_types;
        param_is_mut, param_defaults, self_in_args
    }
}

impl HoldsTypes for CaptureMode {
    fn add_types(&self, found: &mut Vec<TypeId>) {
        match self {
            Self::Lent(ty) => found.push(*ty),
            Self::Unchanging | Self::Copied | Self::CopiedLend => {}
        }
    }
}

impl HoldsTypes for DefaultSite {
    fn add_types(&self, found: &mut Vec<TypeId>) {
        let Self {
            self_type,
            settled,
            defaults,
            span: _,
            home: _,
        } = self;
        self_type.add_types(found);
        found.extend(settled.iter().map(|(.., ty)| *ty));
        found.extend(defaults.iter().map(|(_, ty)| *ty));
    }
}

impl HoldsTypes for StaticAnswer {
    fn add_types(&self, found: &mut Vec<TypeId>) {
        match self {
            Self::Reflection(ty) => found.push(*ty),
            Self::Declared(_) | Self::Supplied => {}
        }
    }
}
