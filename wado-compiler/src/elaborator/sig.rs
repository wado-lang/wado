//! Canonical declaration signatures and the one way to instantiate them.

use std::cell::RefCell;
use std::rc::Rc;

use crate::ast::{AstId, Expr, GenericParam};
use crate::defs::{DefId, DefKind, DefTable};
use crate::hashmap::IndexMap;
use crate::module_source::ModuleSource;
use crate::tir::{EffectParam, EffectRows, RowVar, TemplateId, TypeArgMap, TypeId, TypeParamId};
use crate::type_table::{DeclaredBound, TypeTable};

use super::sem::decls::FunctionSig;
use crate::Span;
use crate::ast;
use crate::ast::SelfKind;
use crate::name::{FqTypeName, RefKind};
use crate::tir::SlotProjections;

/// What an `impl` block's `const NAME: T = expr;` declares.
#[derive(Debug, Clone)]
pub(crate) struct AssocConstSig {
    pub(crate) decl: AstId,
    pub(crate) name_span: Span,
    /// The impl-declaring module; reify walks [`Self::value`] under it.
    pub(crate) module: ModuleSource,
    pub(crate) ty: TypeId,
    pub(crate) value: Expr,
    /// Whether an inherent impl declares it, rather than a trait impl.
    pub(crate) inherent: bool,
}

impl AssocConstSig {
    /// The constant, where an inherent impl declares it and so its own claim
    /// decides how far it reaches.
    pub(crate) fn inherent_member(&self, defs: &DefTable) -> Option<DefId> {
        self.inherent.then(|| defs.def_at(self.decl))
    }
}

/// Program-wide declaration facts, resolved once by the decl pass and read-only
/// afterwards (WEP 2026-05-26). One entry per source declaration, holding what
/// it *says*, never anything computed from a use site. AST survives inside an
/// entry only where the value is irreducibly AST — parameter defaults,
/// associated-const values, `__DATA__`. Assembled from `ModuleDecls` digests.
#[derive(Default, Clone)]
pub(crate) struct Signatures {
    /// Canonical free-function signatures, keyed by the declaration. The
    /// entries are shared with the per-module digests they are assembled from
    /// rather than copied — a signature carries its parameter defaults' AST.
    pub(crate) function_sigs: IndexMap<DefId, Rc<FunctionSig>>,

    /// Canonical method signatures, keyed by the method's [`DefId`]
    /// — `impl`-block methods and `interface` / `resource` operations alike.
    /// Dispatch goes index → signature, never AST.
    pub(crate) method_sigs: IndexMap<DefId, MethodSig>,

    /// The name-keyed index over [`Self::method_sigs`] for `interface` /
    /// `resource` operations, which callers reach by name, not by node.
    pub(crate) resource_method_ids: IndexMap<(DefId, String), DefId>,

    /// Per-`impl`-block facts shared by the block's methods, keyed by the
    /// block's [`DefId`].
    pub(crate) impl_sigs: IndexMap<DefId, ImplSig>,

    /// Per-`trait`-declaration facts, keyed by the declaration's
    /// [`DefId`], so a query reaches a trait's methods without
    /// loading the declaring module's AST.
    pub(crate) trait_sigs: IndexMap<DefId, TraitSig>,

    /// Global-variable declarations, declaring module → name →
    /// `(declared type, is_mut)`.
    pub(crate) globals: IndexMap<ModuleSource, IndexMap<String, (TypeId, bool)>>,

    /// Impl-associated constants, keyed by `(owning type declaration,
    /// constant name)`. The owner is an identity, so two modules' same-named
    /// types cannot share an entry.
    pub(crate) associated_constants: IndexMap<(DefId, String), AssocConstSig>,

    /// Per-module `__DATA__` section contents; modules without one have no
    /// entry.
    pub(crate) data_sections: IndexMap<ModuleSource, String>,
}

impl Signatures {
    /// Canonical signature of the free function `def` declares.
    pub(crate) fn function_sig(&self, def: DefId) -> Option<&FunctionSig> {
        self.function_sigs.get(&def).map(Rc::as_ref)
    }

    /// Canonical signature of the method `def` declares.
    pub(crate) fn method_sig(&self, def: DefId) -> Option<&MethodSig> {
        self.method_sigs.get(&def)
    }

    /// What a call of the written declaration `def` instantiates: a free
    /// function stands alone, a method sits in the block declaring it.
    pub(crate) fn declared_template(&self, def: DefId) -> TemplateId {
        let block = self.method_sig(def).and_then(|sig| sig.declaring_impl);
        TemplateId::Declared { def, block }
    }

    /// Canonical signature of the operation `name` on the `interface` /
    /// `resource` declaration `decl`.
    pub(crate) fn resource_method_sig(&self, decl: DefId, name: &str) -> Option<&MethodSig> {
        let method = self.resource_method_ids.get(&(decl, name.to_string()))?;
        self.method_sig(*method)
    }

    /// Declaration facts of the `impl` block `def`, which the decl pass records
    /// for every block.
    pub(crate) fn impl_sig(&self, def: DefId) -> &ImplSig {
        self.impl_sigs
            .get(&def)
            .unwrap_or_else(|| panic!("no declaration facts for the impl block {def:?}"))
    }

    /// Declaration facts of the `trait` `def` declares.
    pub(crate) fn trait_sig(&self, def: DefId) -> Option<&TraitSig> {
        self.trait_sigs.get(&def)
    }

    /// Declared type and mutability of the global `name` in `module`.
    pub(crate) fn global(&self, module: &ModuleSource, name: &str) -> Option<(TypeId, bool)> {
        self.globals.get(module)?.get(name).copied()
    }

    /// The constant `name` declared on the type `owner`.
    pub(crate) fn associated_constant(&self, owner: DefId, name: &str) -> Option<&AssocConstSig> {
        self.associated_constants.get(&(owner, name.to_string()))
    }

    /// The constant `ancestors` hand down as `name`, with the resource
    /// declaring it. A trait impl is not inherited, so its constant is not.
    pub(crate) fn inherited_constant(
        &self,
        ancestors: impl Iterator<Item = DefId>,
        name: &str,
    ) -> Option<(DefId, &AssocConstSig)> {
        ancestors
            .filter_map(|ancestor| Some((ancestor, self.associated_constant(ancestor, name)?)))
            .find(|(_, constant)| constant.inherent)
    }

    /// The `__DATA__` section of `module`, if it declares one.
    pub(crate) fn data_section(&self, module: &ModuleSource) -> Option<&str> {
        self.data_sections.get(module).map(String::as_str)
    }

    /// Which trait this `impl` block implements, `None` for an inherent one.
    pub(crate) fn impl_trait(&self, impl_def: DefId) -> Option<DefId> {
        self.impl_sig(impl_def).trait_decl
    }

    /// Which trait declared `sig`'s method, where an `impl` block of one does.
    /// A default it wrote means that trait's `Self`, whatever frame calls it.
    pub(crate) fn declaring_trait(&self, sig: &MethodSig) -> Option<DefId> {
        self.impl_trait(sig.declaring_impl?)
    }

    /// What the `Self` and parameters of the trait `block` implements stand
    /// for in the block's frame. Nothing for an interface, which has no frame.
    pub(super) fn trait_frame_at(&self, block: DefId, table: &mut TypeTable) -> TypeArgMap {
        let trait_ = (self.impl_trait(block)).expect("only a block of a trait reads its frame");
        let Some(frame) = table.trait_frame(trait_).cloned() else {
            assert_ne!(
                table.defs().kind(trait_),
                DefKind::Trait,
                "recording the block's header registers its trait's frame"
            );
            return TypeArgMap::default();
        };
        let target = table.impl_target_whole(block);
        table.frame_slots(&frame, target, &self.impl_sig(block).trait_type_args)
    }

    /// Make a trait-`impl` method's parameters say what its trait declared,
    /// value and type parameters alike, names included: only the trait may
    /// declare a default (WEP 2026-04-11), and a default names its neighbours
    /// as the trait called them. Not the decl pass: the trait may be elsewhere.
    /// `in_impl` reads a type parameter the trait wrote in the impl's frame,
    /// where the trait's own parameters are the arguments the impl writes, and
    /// answers `None` where that frame cannot say it: the impl's restatement
    /// stands there, so a default the trait gave that parameter is lost.
    pub(crate) fn inherit_trait_method_decls(
        &mut self,
        defs: &DefTable,
        table: &mut TypeTable,
        in_impl: &dyn Fn(DefId, &GenericParam) -> Option<GenericParam>,
    ) {
        let inherited: Vec<InheritedDecls> = self
            .method_sigs
            .values()
            .filter(|sig| !sig.params.is_empty() || !sig.own_params.is_empty())
            .filter_map(|sig| {
                let block = sig.declaring_impl?;
                let declaring = self.trait_sig(self.impl_trait(block)?)?;
                let declared = declaring.method(defs.name(sig.def))?;
                Some(InheritedDecls {
                    method: sig.def,
                    module: declaring.module.clone(),
                    params: declared.sig.params.clone(),
                    own_params: (declared.sig.own_params.iter())
                        .map(|param| in_impl(block, param))
                        .collect(),
                    trait_frame: self.trait_frame_at(block, table),
                })
            })
            .collect();
        for InheritedDecls {
            method: def,
            module,
            params,
            own_params,
            trait_frame,
        } in inherited
        {
            let sig = self
                .method_sigs
                .get_mut(&def)
                .expect("every key was just read from this map");
            sig.defaults_module = module;
            sig.trait_frame = trait_frame;
            for (param, from_trait) in sig.params.iter_mut().zip(params) {
                param.name = from_trait.name;
                param.default = from_trait.default;
            }
            // Whole entries: bounds and default are both the trait's. The slots
            // stay the impl's own, numbered in `decl.type_params`, untouched.
            for (param, from_trait) in sig.own_params.iter_mut().zip(own_params) {
                if let Some(from_trait) = from_trait {
                    *param = from_trait;
                }
            }
        }
    }
}

/// What a trait-`impl` method takes from the trait declaring it.
struct InheritedDecls {
    method: DefId,
    module: ModuleSource,
    params: Vec<Param>,
    own_params: Vec<Option<GenericParam>>,
    trait_frame: TypeArgMap,
}

/// A declaration's parameter and return types, resolved once in its declaring
/// frame and abstract over the positional slots in [`Self::type_params`]. Slot
/// `i` is a `TypeParam` of index `i`, filled positionally; effect parameters and
/// `<F: fn(…)>` bounds are scope entries, not substitution targets, so the list
/// stays dense. Read through [`Self::instantiate`] — except by inference.
#[derive(Clone, Debug, Default)]
pub(crate) struct DeclSig {
    pub(crate) type_params: Vec<(String, TypeId)>,
    pub(crate) param_types: Vec<TypeId>,
    /// The type of a call: the declared return type, less the `&` or `&mut` a
    /// projection writes on it, since a call of one is a place. `None` when the
    /// declaration declares no return type.
    pub(crate) return_type: Option<TypeId>,
    /// How a projection lends its result. `None` for a function that returns.
    pub(crate) lends: Option<RefKind>,
    /// The declaration's own effect parameters, `_` among them: each use
    /// takes a fresh variable for one. An effect parameter of the enclosing
    /// impl is the receiver's to bind instead.
    pub(crate) own_effects: Vec<EffectParam>,
}

/// The type of a call of a declaration that writes `written` as its return type
/// and lends it as `lends` says.
pub(crate) fn call_type(
    written: Option<TypeId>,
    lends: Option<RefKind>,
    table: &TypeTable,
) -> Option<TypeId> {
    lends
        .and(written)
        .and_then(|written| table.spelled_ref_pointee(written))
        .or(written)
}

/// The effect parameters `params` declare, `_` among them.
pub(crate) fn own_effect_params(params: &[ast::GenericParam]) -> Vec<EffectParam> {
    params
        .iter()
        .filter(|p| p.is_effect)
        .map(|p| EffectParam {
            binder: p.id,
            name: p.name.clone(),
        })
        .collect()
}

/// A method's canonical signature: the frame, plus what dispatch needs
/// about the method that is not a type. Those extras are not part of
/// [`DeclSig`] because nothing substitutes into them.
///
/// One record for both kinds of method declaration — an `impl` block's, in
/// the block's frame, and an `interface` / `resource` declaration's, in the
/// declaration's — because dispatch asks them the same questions.
#[derive(Clone, Debug)]
pub(crate) struct MethodSig {
    /// The declaration — the key this signature is filed under, carried
    /// inside so a consumer holding the signature holds the identity too.
    /// A use→def edge is recorded from here, never from a name re-scan.
    pub(crate) def: DefId,
    pub(crate) decl: DeclSig,
    pub(crate) self_kind: SelfKind,
    /// The non-receiver parameters, in order. `decl.param_types` includes
    /// the receiver at index 0 when there is one, so these are offset by
    /// [`Self::first_value_param`].
    pub(crate) params: Vec<Param>,
    /// How many leading entries of `decl.type_params` the *declaration*
    /// contributes — the `impl` block's, or the `interface` / `resource`
    /// declaration's. The method's own follow. A call site numbers the two
    /// separately (`Type<A>::method<B>()`), so it needs the split; nothing
    /// else does, because a slot carries its own index.
    pub(crate) declaring_slot_count: u32,
    /// One past the declaration's last slot index. Not the count above: a
    /// concrete head argument (`impl<A, B> Tr<B> for Pair<String, A>`) consumes
    /// no slot, so the block's numbering has a gap and its last slot sits past
    /// how many names it contributed. Read where an index is classified, as the
    /// count is read where a list is split.
    pub(crate) declaring_slot_end: u32,
    /// The `impl` block that declares this method, where one does, whose
    /// target aligns a spelled turbofish with the block's slots
    /// ([`TypeSystem::declared_call_slots`]).
    pub(crate) declaring_impl: Option<DefId>,
    /// What the trait's `Self` and parameters stand for in [`Self::decl`]'s
    /// frame, on a method of a block implementing one, written there or
    /// inherited: the method's own bounds are the trait's, and name them.
    pub(super) trait_frame: TypeArgMap,
    /// The method's own slots as its declaration wrote them, parallel to
    /// [`Self::own_type_params`] — on an impl of a trait, as the trait wrote
    /// them. Bounds and defaults are irreducibly AST and live nowhere else, and
    /// a use site needs them to enforce the one and fill the other.
    ///
    /// Carried rather than re-found by name. A name scan cannot tell which
    /// declaration dispatch actually chose, so it could answer with an
    /// unrelated trait's same-named method — and did.
    pub(crate) own_params: Vec<GenericParam>,
    /// Canonical name from `#[cm("…")]`, resolved at the declaration.
    pub(crate) cm_name: Option<String>,
    pub(crate) is_async: bool,
    /// Where this method's defaults were written, value and type parameters
    /// alike: the declaring module, or the trait's, for a method implementing
    /// one. A default resolves in the scope that wrote it, so a call site pads
    /// from here, not from the module it reached it through.
    pub(crate) defaults_module: ModuleSource,
}

/// What a declaration says about one parameter beyond its type. One record
/// per parameter rather than a vector per attribute: callers read them
/// together, and parallel vectors can disagree in length or order.
#[derive(Clone, Debug)]
pub(crate) struct Param {
    pub(crate) name: String,
    pub(crate) is_mut: bool,
    /// Irreducibly AST — walked once into its holder, under the declaration's
    /// scope (WEP 2026-04-11). An impl of a trait declares none of its own:
    /// [`Signatures::inherit_trait_method_decls`] fills in the trait's, in
    /// [`MethodSig::defaults_module`]'s scope.
    pub(crate) default: Option<Expr>,
}

impl Param {
    pub(crate) fn defaults(params: &[Self]) -> Vec<Option<Expr>> {
        params.iter().map(|p| p.default.clone()).collect()
    }

    pub(crate) fn names(params: &[Self]) -> Vec<String> {
        params.iter().map(|p| p.name.clone()).collect()
    }

    pub(crate) fn is_mut_flags(params: &[Self]) -> Vec<bool> {
        params.iter().map(|p| p.is_mut).collect()
    }

    pub(crate) fn named_defaults(params: &[Self]) -> Vec<(String, Option<Expr>)> {
        params
            .iter()
            .map(|p| (p.name.clone(), p.default.clone()))
            .collect()
    }
}

/// The slot-consuming subset of a declaration's type parameters, in order —
/// the AST counterpart of [`MethodSig::own_type_params`], filtered by the same
/// rule so the two stay parallel by construction.
pub(super) fn own_params_of(type_params: &[GenericParam]) -> Vec<GenericParam> {
    type_params
        .iter()
        .filter(|p| p.is_real_type_param())
        .cloned()
        .collect()
}

impl MethodSig {
    /// Read the declaring block's parameters in `slots` as what they stand
    /// for: a spelling wrote the trait arguments that settle them.
    pub(super) fn settle_slots(&mut self, table: &mut TypeTable, slots: &TypeArgMap) {
        let types = self
            .decl
            .param_types
            .iter_mut()
            .chain(&mut self.decl.return_type)
            .chain(self.trait_frame.values_mut());
        for ty in types {
            *ty = table.substitute_type_params(*ty, slots);
        }
    }

    /// Index of the first non-receiver parameter in `decl.param_types`.
    pub(crate) fn first_value_param(&self) -> usize {
        usize::from(self.self_kind != SelfKind::None)
    }

    /// The non-receiver parameter types, parallel to [`Self::params`].
    pub(crate) fn value_param_types(&self) -> Vec<TypeId> {
        self.decl.param_types[self.first_value_param()..].to_vec()
    }

    /// Where `decl.type_params` splits: the declaring block's slots before
    /// this index, the method's own after it.
    pub(crate) fn declaring_split(&self) -> usize {
        let split = self.declaring_slot_count as usize;
        assert!(
            split <= self.decl.type_params.len(),
            "declaring slots ({split}) outnumber the signature's ({})",
            self.decl.type_params.len()
        );
        split
    }

    /// The slots the declaring block contributes.
    pub(crate) fn declaring_type_params(&self) -> &[(String, TypeId)] {
        &self.decl.type_params[..self.declaring_split()]
    }

    /// The method's own slots — what a use site binds.
    ///
    /// Rebuilding these from a counted offset instead is what let
    /// `impl<T, ..F> Emit for T` number `emit<S>` at a slot its signature does
    /// not use.
    pub(crate) fn own_type_params(&self) -> &[(String, TypeId)] {
        &self.decl.type_params[self.declaring_split()..]
    }

    /// [`Self::own_type_params`] as bare ids.
    pub(crate) fn own_type_param_ids(&self) -> Vec<TypeId> {
        self.own_type_params().iter().map(|(_, id)| *id).collect()
    }

    /// Fill the declaring block's slots from `declaring_args` and the
    /// method's own from `method_args` — how a call site that spells both
    /// (`Type<A>::method<B>()`) reads the signature.
    ///
    /// Each slot is filled by its own index, not by its position in the
    /// list: a generic, `&`-target, blanket or variadic-tuple impl numbers
    /// its slots differently, and a partially-concrete target leaves gaps a
    /// positional list cannot express.
    pub(crate) fn instantiate_call(
        &self,
        type_table: &RefCell<TypeTable>,
        declaring_args: &[TypeId],
        method_args: &[TypeId],
    ) -> InstantiatedSig {
        self.instantiate_call_with(type_table, None, declaring_args, method_args)
    }

    /// [`Self::instantiate_call`] with the declaring block's slots `aligned`
    /// as its target matched the receiver's type arguments
    /// ([`TypeSystem::declared_call_slots`]).
    ///
    /// `declaring_args` are the *receiver's* type arguments, in the target
    /// type's declaration order. Where the block writes a concrete argument
    /// (`impl … for Map<String, V>`) those do not line up with its slots —
    /// position 0 is pinned and binds nothing — so the block's alignment
    /// reads them, and where there is none they fill the slots positionally,
    /// as for every non-impl declaration.
    pub(crate) fn instantiate_call_with(
        &self,
        type_table: &RefCell<TypeTable>,
        aligned: Option<TypeArgMap>,
        declaring_args: &[TypeId],
        method_args: &[TypeId],
    ) -> InstantiatedSig {
        let substitution = self.call_slots(type_table, aligned, declaring_args, method_args);
        self.decl.instantiate_slots(type_table, &substitution)
    }

    /// The slots [`Self::instantiate_call_with`] fills.
    pub(crate) fn call_slots(
        &self,
        type_table: &RefCell<TypeTable>,
        aligned: Option<TypeArgMap>,
        declaring_args: &[TypeId],
        method_args: &[TypeId],
    ) -> TypeArgMap {
        let positional = aligned.is_none();
        let mut substitution = aligned.unwrap_or_default();
        {
            let table = type_table.borrow();
            let pairs = positional
                .then(|| self.declaring_type_params().iter().zip(declaring_args))
                .into_iter()
                .flatten()
                .chain(self.own_type_params().iter().zip(method_args));
            for ((_, slot), &arg) in pairs {
                // A slot the call names nothing for answers nothing.
                if arg == TypeTable::UNKNOWN {
                    continue;
                }
                // A trait's `fn`-bound parameter stands at its argument
                // position as its own signature, which fills no slot.
                if let Some(param) = table.type_param_id(*slot) {
                    substitution.insert(param, arg);
                }
            }
        }
        substitution
    }

    /// [`Self::instantiate_received`] in an impl block a use settles to `fill`.
    pub(crate) fn received_in_block(
        &self,
        type_table: &RefCell<TypeTable>,
        fill: &HeaderFill,
    ) -> ReceivedSig {
        self.instantiate_received(
            type_table,
            &fill.slots,
            &SlotProjections::default(),
            &fill.rows,
        )
    }

    /// The signature as a receiver reads it: the declaring block's slots filled
    /// from `substitution`, the method's own moved past every frame's.
    ///
    /// The receiver may bring the caller's own parameters in, and a recursive
    /// call's caller is this method. Left in place, the method's own would be
    /// filled later together with the caller's same parameter.
    pub(crate) fn instantiate_received(
        &self,
        type_table: &RefCell<TypeTable>,
        substitution: &TypeArgMap,
        projections: &SlotProjections,
        bound: &EffectRows,
    ) -> ReceivedSig {
        let renames: IndexMap<TypeParamId, TypeParamId> = {
            let mut table = type_table.borrow_mut();
            self.own_type_params()
                .iter()
                .map(|&(_, id)| {
                    let param = table.declared_param(id);
                    assert!(
                        param.index < MOVED_SLOT_BASE,
                        "a frame's slots must stay below the moved ones"
                    );
                    let moved = TypeParamId {
                        owner: param.owner,
                        index: MOVED_SLOT_BASE + param.index,
                    };
                    table.move_param(param, moved);
                    (param, moved)
                })
                .collect()
        };
        let sig =
            self.decl
                .instantiate_moving(type_table, substitution, projections, bound, &renames);
        let mut table = type_table.borrow_mut();
        // A moved slot is bounded as it reads at this receiver.
        for (&param, &moved) in &renames {
            if let Some(bound) = table.declared_fn_bound(param) {
                let bound =
                    table.substitute_type_params_moving(bound, substitution, projections, &renames);
                table.bound_at_use(moved, bound);
            }
        }
        let own_slots = self
            .own_type_params()
            .iter()
            .map(|&(_, id)| {
                table.substitute_type_params_moving(
                    id,
                    &TypeArgMap::default(),
                    &SlotProjections::default(),
                    &renames,
                )
            })
            .collect();
        ReceivedSig { sig, own_slots }
    }
}

/// Where [`MethodSig::instantiate_received`] moves a method's own slots: past
/// any index a declaration frame numbers.
const MOVED_SLOT_BASE: u32 = 1 << 20;

/// A [`MethodSig`] as [`MethodSig::instantiate_received`] reads it.
#[derive(Clone, Debug)]
pub(crate) struct ReceivedSig {
    pub(crate) sig: InstantiatedSig,
    /// The method's own slots, moved, in declaration order.
    pub(crate) own_slots: Vec<TypeId>,
}

/// What a `trait` declaration says, resolved once in the trait's own frame.
///
/// The frame numbers `Self` as slot 0 and the trait's own type parameters
/// from 1, so an `impl` reads a method back by supplying its target as slot
/// 0 and its trait arguments after it.
#[derive(Clone, Debug)]
pub(crate) struct TraitSig {
    /// The declaring module, for the call sites that name the trait's owner.
    pub(crate) module: ModuleSource,
    /// The trait's methods, in declaration order, by name.
    pub(crate) methods: IndexMap<String, TraitMethod>,
    /// The supertraits the trait lists itself, resolved in its own frame.
    pub(crate) supertraits: Vec<DeclaredBound>,
}

/// One method of a `trait` declaration.
#[derive(Clone, Debug)]
pub(crate) struct TraitMethod {
    /// The signature in the trait's frame — [`TraitSig::type_params`] are its
    /// leading slots, the method's own follow.
    pub(crate) sig: MethodSig,
    /// Irreducibly AST: walked once per implementing block and reified per
    /// instantiation. `None` marks a required or reserved method.
    pub(crate) default_body: Option<Rc<ast::Function>>,
    /// Declared `#[unavailable]`: a reserved name, owed by no impl.
    pub(crate) is_reserved: bool,
}

impl TraitMethod {
    /// Whether an impl that writes no such method still answers to it: with the
    /// trait's default, or with the reason a reserved name carries.
    pub(crate) fn is_inherited(&self) -> bool {
        self.default_body.is_some() || self.is_reserved
    }
}

impl TraitSig {
    /// The method named `name`, if the trait declares one.
    pub(crate) fn method(&self, name: &str) -> Option<&TraitMethod> {
        self.methods.get(name)
    }

    /// The methods this trait provides a default body for, in declaration
    /// order.
    pub(crate) fn default_methods(&self) -> impl Iterator<Item = (&str, &Rc<ast::Function>)> {
        self.methods.iter().filter_map(|(name, method)| {
            method
                .default_body
                .as_ref()
                .map(|body| (name.as_str(), body))
        })
    }
}

/// One `impl` block's declaration facts, resolved once in the block's own
/// frame — its target type parameters occupying the positional slots the
/// block's methods are numbered against.
///
/// Not part of [`MethodSig`]: these are the *block's* facts, shared by every
/// method it declares, and a use site reads them without naming a method.
#[derive(Clone, Debug)]
pub(crate) struct ImplSig {
    /// The block's own slots, as each method signature it declares leads with.
    pub(crate) type_params: Vec<(String, TypeId)>,
    /// The trait reference's type arguments (`K` in `impl Index<K> for …`),
    /// resolved against the same slots. Empty for an inherent impl.
    pub(crate) trait_type_args: Vec<TypeId>,
    /// The block's `type X = …;` bindings, resolved against the same slots.
    pub(crate) associated_types: IndexMap<String, TypeId>,
    /// The target's fq name, qualified by the module that declares it — what
    /// the block's own imports make of the name it wrote. A blanket target
    /// (`impl<T> Trait for T`) is its own binder.
    pub(crate) target_fq: FqTypeName,
    /// Which trait declaration the block implements, answered by the header's
    /// own reference site. `None` for an inherent impl.
    pub(crate) trait_decl: Option<DefId>,
}

/// What a use settles an impl block's header to, which everything the block
/// declares is read at. It is built for a receiver, whose arguments give the
/// rows as well as the slots, so no use can settle one and forget the other.
#[derive(Clone)]
pub(crate) struct HeaderFill {
    /// The type each of the block's slots takes.
    slots: TypeArgMap,
    /// The row each effect parameter the block's target writes stands for.
    rows: EffectRows,
}

impl HeaderFill {
    /// Block `def` with its slots at `slots`, at a receiver whose arguments
    /// are `receiver_args` where the block's target reads them; `None` where
    /// the target names no declaration, and so writes no row.
    pub(crate) fn at_receiver(
        table: &TypeTable,
        def: DefId,
        receiver_args: Option<&[TypeId]>,
        slots: TypeArgMap,
    ) -> Self {
        let rows = receiver_args.map_or_else(EffectRows::default, |args| {
            table.impl_effect_binding(def, args)
        });
        Self { slots, rows }
    }

    /// A block with its slots at `slots`, at a static call giving `args` for
    /// the `declared` parameter types, which write the block's parameters.
    pub(crate) fn at_call(
        table: &TypeTable,
        declared: &[TypeId],
        args: &[TypeId],
        slots: TypeArgMap,
    ) -> Self {
        Self {
            slots,
            rows: table.call_effect_binding(declared, args),
        }
    }

    /// A block with its slots at `slots` where its head meets another's: no
    /// receiver gives a row.
    pub(crate) fn at_meet(slots: TypeArgMap) -> Self {
        Self {
            slots,
            rows: EffectRows::default(),
        }
    }

    /// The same use with its slots at `slots` instead.
    pub(crate) fn with_slots(&self, slots: TypeArgMap) -> Self {
        Self {
            slots,
            rows: self.rows.clone(),
        }
    }

    /// The same use with what `inferred` settles beside its own slots.
    pub(crate) fn beside(&self, inferred: &TypeArgMap) -> Self {
        let mut slots = self.slots.clone();
        slots.extend(inferred);
        self.with_slots(slots)
    }

    /// The type each of the block's slots takes.
    pub(crate) fn slots(&self) -> &TypeArgMap {
        &self.slots
    }

    /// The rows alone, for a bound read at them.
    pub(crate) fn rows(&self) -> &EffectRows {
        &self.rows
    }

    /// `ty`, written in the block, as it reads at the use.
    pub(crate) fn read(&self, table: &mut TypeTable, ty: TypeId) -> TypeId {
        // The rows first: what fills a slot may name the use site's own.
        let ty = table.substitute_effect_rows(ty, &self.rows);
        table.substitute_type_params(ty, &self.slots)
    }

    /// The arguments block `def` writes to its trait, as they read at the use.
    pub(crate) fn trait_args(&self, table: &mut TypeTable, def: DefId) -> Vec<TypeId> {
        let written = table.impl_trait_args(def).to_vec();
        (written.into_iter().map(|arg| self.read(table, arg))).collect()
    }
}

impl ImplSig {
    /// The signature at `fill` — the one way a use site reads an [`ImplSig`],
    /// mirroring [`DeclSig::instantiate`].
    pub(crate) fn instantiate(
        &self,
        type_table: &RefCell<TypeTable>,
        fill: &HeaderFill,
    ) -> InstantiatedImplSig {
        let mut table = type_table.borrow_mut();
        let mut at_fill = |ty| fill.read(&mut table, ty);
        InstantiatedImplSig {
            trait_type_args: self
                .trait_type_args
                .iter()
                .map(|&arg| at_fill(arg))
                .collect(),
            associated_types: self
                .associated_types
                .iter()
                .map(|(name, &binding)| (name.clone(), at_fill(binding)))
                .collect(),
        }
    }
}

/// An [`ImplSig`] with its slots filled by a receiver's type arguments.
#[derive(Clone, Debug)]
pub(crate) struct InstantiatedImplSig {
    pub(crate) trait_type_args: Vec<TypeId>,
    pub(crate) associated_types: IndexMap<String, TypeId>,
}

/// A [`DeclSig`] with its slots filled by a use site's type arguments.
#[derive(Clone, Debug)]
pub(crate) struct InstantiatedSig {
    pub(crate) param_types: Vec<TypeId>,
    pub(crate) return_type: TypeId,
}

impl DeclSig {
    /// The slots, as bare ids.
    pub(crate) fn type_param_ids(&self) -> Vec<TypeId> {
        self.type_params.iter().map(|(_, id)| *id).collect()
    }

    /// The return type as the declaration writes it, `()` where it writes none.
    pub(crate) fn written_return(&self, type_table: &RefCell<TypeTable>) -> TypeId {
        let ty = self.return_type.unwrap_or(TypeTable::UNIT);
        match self.lends {
            Some(kind) => type_table.borrow_mut().make_ref_of(kind, ty),
            None => ty,
        }
    }

    /// Fill the signature's slots with `type_args`, positionally.
    ///
    /// Arity is the caller's contract: it owns the diagnostic for a
    /// mismatch, and passing fewer arguments than slots is how a
    /// partially-inferred call site instantiates what it knows, leaving
    /// the trailing slots abstract. Passing none substitutes nothing.
    pub(crate) fn instantiate(
        &self,
        type_table: &RefCell<TypeTable>,
        type_args: &[TypeId],
    ) -> InstantiatedSig {
        let substitution = type_table
            .borrow()
            .bind_params(&self.type_param_ids(), type_args);
        self.instantiate_slots(type_table, &substitution)
    }

    /// Fill the parameters `substitution` names, for a caller that already
    /// holds a map: a subset positional arguments cannot express, or the
    /// declaring frame's parameters beside the signature's own.
    pub(crate) fn instantiate_slots(
        &self,
        type_table: &RefCell<TypeTable>,
        substitution: &TypeArgMap,
    ) -> InstantiatedSig {
        self.instantiate_slots_with(type_table, substitution, &SlotProjections::default())
    }

    /// The signature in an impl block a use settles to `fill`.
    pub(crate) fn instantiate_in_block(
        &self,
        type_table: &RefCell<TypeTable>,
        fill: &HeaderFill,
    ) -> InstantiatedSig {
        self.instantiate_bound(
            type_table,
            &fill.slots,
            &SlotProjections::default(),
            &fill.rows,
        )
    }

    /// [`Self::instantiate_slots`] for a use site that also knows what the
    /// projections rooted at a slot mean. A signature written against
    /// `Self::X` is abstract over that too, and only the use site can fill it.
    pub(crate) fn instantiate_slots_with(
        &self,
        type_table: &RefCell<TypeTable>,
        substitution: &TypeArgMap,
        projections: &SlotProjections,
    ) -> InstantiatedSig {
        self.instantiate_bound(
            type_table,
            substitution,
            projections,
            &EffectRows::default(),
        )
    }

    /// [`Self::instantiate_slots_with`] with what the enclosing impl's effect
    /// parameters stand for at the receiver, `bound`. Each of the
    /// declaration's own takes a fresh variable for the result to carry out.
    pub(crate) fn instantiate_bound(
        &self,
        type_table: &RefCell<TypeTable>,
        substitution: &TypeArgMap,
        projections: &SlotProjections,
        bound: &EffectRows,
    ) -> InstantiatedSig {
        self.instantiate_moving(
            type_table,
            substitution,
            projections,
            bound,
            &IndexMap::default(),
        )
    }

    /// [`Self::instantiate_bound`], moving the slots `renames` names to their
    /// new indices in the same pass.
    fn instantiate_moving(
        &self,
        type_table: &RefCell<TypeTable>,
        substitution: &TypeArgMap,
        projections: &SlotProjections,
        bound: &EffectRows,
        renames: &IndexMap<TypeParamId, TypeParamId>,
    ) -> InstantiatedSig {
        let mut table = type_table.borrow_mut();
        let mut rows = bound.clone();
        let unbound = self
            .own_effects
            .iter()
            .filter(|param| !bound.contains_key(&RowVar::Param(param.binder)));
        rows.extend(table.fresh_effect_vars(unbound));
        let return_type =
            table.substitute_effect_rows(self.return_type.unwrap_or(TypeTable::UNIT), &rows);
        let fill = |table: &mut TypeTable, ty| {
            table.substitute_type_params_moving(ty, substitution, projections, renames)
        };
        InstantiatedSig {
            param_types: self
                .param_types
                .iter()
                .map(|&p| {
                    let p = table.substitute_effect_rows(p, bound);
                    fill(&mut table, p)
                })
                .collect(),
            return_type: fill(&mut table, return_type),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::name::FqTypeName;

    /// `fn id<T>(x: T) -> T` instantiated at `T = i32`.
    fn generic_identity(table: &RefCell<TypeTable>) -> DeclSig {
        let t = table
            .borrow_mut()
            .make_type_param(DefId::for_test(0), "T".to_string(), 0);
        DeclSig {
            type_params: vec![("T".to_string(), t)],
            param_types: vec![t],
            return_type: Some(t),
            ..DeclSig::default()
        }
    }

    #[test]
    fn instantiate_fills_slots_positionally() {
        let table = RefCell::new(TypeTable::new());
        let sig = generic_identity(&table);

        let inst = sig.instantiate(&table, &[TypeTable::I32]);

        assert_eq!(inst.param_types, vec![TypeTable::I32]);
        assert_eq!(inst.return_type, TypeTable::I32);
    }

    #[test]
    fn instantiate_without_args_keeps_the_canonical_form() {
        let table = RefCell::new(TypeTable::new());
        let sig = generic_identity(&table);
        let canonical = sig.param_types.clone();

        let inst = sig.instantiate(&table, &[]);

        assert_eq!(inst.param_types, canonical);
        assert_eq!(inst.return_type, canonical[0]);
    }

    #[test]
    fn instantiate_substitutes_inside_containers() {
        let table = RefCell::new(TypeTable::new());
        let t = table
            .borrow_mut()
            .make_type_param(DefId::for_test(0), "T".to_string(), 0);
        let list_of_t = table.borrow_mut().make_ref(t);
        let sig = DeclSig {
            type_params: vec![("T".to_string(), t)],
            param_types: vec![list_of_t],
            ..DeclSig::default()
        };

        let inst = sig.instantiate(&table, &[TypeTable::I32]);

        let expected = table.borrow_mut().make_ref(TypeTable::I32);
        assert_eq!(inst.param_types, vec![expected]);
        assert_eq!(inst.return_type, TypeTable::UNIT);
    }

    #[test]
    fn a_partial_instantiation_leaves_trailing_slots_abstract() {
        let table = RefCell::new(TypeTable::new());
        let t = table
            .borrow_mut()
            .make_type_param(DefId::for_test(0), "T".to_string(), 0);
        let u = table
            .borrow_mut()
            .make_type_param(DefId::for_test(0), "U".to_string(), 1);
        let sig = DeclSig {
            type_params: vec![("T".to_string(), t), ("U".to_string(), u)],
            param_types: vec![t, u],
            return_type: Some(u),
            ..DeclSig::default()
        };

        let inst = sig.instantiate(&table, &[TypeTable::I32]);

        assert_eq!(inst.param_types, vec![TypeTable::I32, u]);
        assert_eq!(inst.return_type, u);
    }

    #[test]
    fn a_slotless_signature_is_unchanged_by_instantiation() {
        let table = RefCell::new(TypeTable::new());
        let sig = DeclSig {
            param_types: vec![TypeTable::I32],
            return_type: Some(TypeTable::BOOL),
            ..DeclSig::default()
        };

        let inst = sig.instantiate(&table, &[]);

        assert_eq!(inst.param_types, vec![TypeTable::I32]);
        assert_eq!(inst.return_type, TypeTable::BOOL);
    }

    /// `impl<V> Index<i32> for Map<u8, V> { type Output = V; }` — the
    /// concrete `u8` position binds nothing, so `V` keeps its own slot.
    fn partially_concrete_impl(table: &RefCell<TypeTable>) -> ImplSig {
        let def = partially_concrete_block();
        let v = table.borrow_mut().make_type_param(def, "V".to_string(), 1);
        table.borrow_mut().record_impl_target(
            def,
            TypeTable::UNKNOWN,
            vec![TypeTable::U8, v],
            &[],
            vec![TypeTable::I32],
        );
        ImplSig {
            type_params: vec![("V".to_string(), v)],
            trait_type_args: vec![TypeTable::I32],
            associated_types: [("Output".to_string(), v)].into_iter().collect(),
            target_fq: FqTypeName::builtin("Map"),
            trait_decl: None,
        }
    }

    /// The block [`partially_concrete_impl`] records.
    fn partially_concrete_block() -> DefId {
        DefId::for_test(1)
    }

    #[test]
    fn an_impl_signature_takes_the_alignment_the_caller_holds() {
        let table = RefCell::new(TypeTable::new());
        let sig = partially_concrete_impl(&table);

        let v = TypeParamId {
            owner: partially_concrete_block(),
            index: 1,
        };
        let fill = HeaderFill::at_meet(TypeArgMap::from_iter([(v, TypeTable::BOOL)]));
        let inst = sig.instantiate(&table, &fill);

        assert_eq!(inst.associated_types.get("Output"), Some(&TypeTable::BOOL));
        assert_eq!(inst.associated_types.get("Item"), None);
        assert_eq!(inst.trait_type_args, vec![TypeTable::I32]);
    }
}
