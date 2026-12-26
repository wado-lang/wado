//! Monomorphizer state: instantiation tracking and name generation.

use std::cell::RefCell;
use std::iter::successors;
use std::rc::Rc;
use std::sync::Arc;

use crate::defs::DefId;
use crate::elaborator::trait_env::TraitEnv;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::monomorphize::{Pool, Templates};
use crate::name::{
    FqTraitName, FqTypeName, LocalMethodName, MethodName, mangle_effect_args, mangle_generic_name,
};
use crate::synthesis::template::written_impl_at;
use crate::tir::{
    EffectRows, FunctionRef, InstantiationKey, ResolvedType, TemplateId, TirFunction, TirTypeParam,
    TypeArgMap, TypeId, TypeParamId,
};
use crate::token::Span;
use crate::type_table::{AnonStructId, TypeTable};

/// Tracks struct monomorphization state
pub(super) struct StructInstState {
    /// Map from (`generic_name`, `type_args`) to mangled name
    pub instantiated: IndexMap<InstantiationKey, String>,
    /// Work queue of pending struct instantiations
    pub pending: Vec<InstantiationKey>,
    /// Each written anonymous shape's site, which a shape substituted from it
    /// reports too.
    pub anon_sites: IndexMap<AnonStructId, Span>,
    /// How long the type table's shape substitution log was when the last
    /// batch was read from it.
    pub anon_scanned: usize,
    /// Every generic struct a scan has tested the types against.
    pub sites_tested: IndexSet<DefId>,
    /// The held struct instances that named no generic struct when read. A
    /// type is immutable once interned, so only a generic struct missing from
    /// [`Self::sites_tested`] can turn one into a site.
    pub unmatched: Vec<TypeId>,
    /// Substitutions into closed shapes, as the shape and the substitution's
    /// index, whose origin's methods are yet to be instantiated.
    pub pending_shapes: Vec<(AnonStructId, usize)>,
    /// Each open shape by the receiver its synthesized methods name, and the
    /// methods each substitution from it instantiates. Kept across runs: a run
    /// drops the open shapes and their methods.
    pub open_shape_heads: IndexMap<FqTypeName, AnonStructId>,
    pub shape_methods: IndexMap<AnonStructId, Vec<Rc<RefCell<TirFunction>>>>,
}

/// Tracks function monomorphization state
pub(super) struct FuncInstState {
    /// Each key to its instance's mangled name, also under its canonical form
    /// ([`Monomorphizer::alias_canonical_keys`]).
    pub instantiated: IndexMap<InstantiationKey, String>,
    /// Each queued instance's `(module, mangled name)` to its template: two keys
    /// can name one body, never two templates.
    pub instantiated_homes: IndexMap<(ModuleSource, String), TemplateId>,
    /// Each queued instance to the function whose body first asked for it,
    /// both by `(module, name)`. A global's initializer is no function.
    pub asked_by: IndexMap<(ModuleSource, String), (ModuleSource, String)>,
    /// Each template's calls whose type arguments are closed, as the
    /// `(module, mangled name)` of the instance each selects. Such an instance
    /// is made whether or not anything instantiates the template, so what it
    /// brings in is judged at the template as written.
    pub closed_selections: IndexMap<TemplateId, IndexSet<(ModuleSource, String)>>,
    /// The templates a root reaches, by a call naming one or by an instance
    /// of one: what the checks that judge a generic body as written judge.
    pub reached_templates: IndexSet<TemplateId>,
    /// Work queue of pending function instantiations, each a key of
    /// [`Self::instantiated`].
    pub pending: Vec<InstantiationKey>,
    pub trait_env: Arc<TraitEnv>,
    /// Every function template in the project; absence means the callee is
    /// emitted as written.
    pub templates: Rc<Templates>,
    /// Per module, the names written impls define; one for a single instance
    /// wins over the template's (coherence Rule 1, WEP 2026-03-14 §5). A
    /// shape method instantiated at a concrete shape joins them, so a second
    /// origin reaching the shape does not define it again.
    pub concrete_names: IndexMap<ModuleSource, IndexSet<String>>,
}

impl FuncInstState {
    /// The module owning the impl behind `info`, restricted to fully concrete
    /// impls. Mono needs this rather than the broader
    /// [`TraitEnv::impl_module_for`] because a generic impl's post-substitution
    /// function is materialised in the *receiver's* module. Keyed by the
    /// post-substitution `struct_name`, which a concrete impl keys on too.
    pub fn impl_module(
        &self,
        info: &LocalMethodName,
        type_module: Option<&ModuleSource>,
    ) -> Option<ModuleSource> {
        self.trait_env
            .concrete_impl_module_of(info, type_module)
            .cloned()
    }

    /// Whether a concrete (non-generic) impl block defines `info`.
    pub fn has_impl(&self, info: &LocalMethodName) -> bool {
        self.impl_module(info, None).is_some()
    }

    /// Module of a non-blanket impl, generic ones included, defining `info` on
    /// `instance`; `None` where the head writes impls of the trait but the order
    /// selects none of them for `instance` itself.
    pub fn generic_or_concrete_impl_module(
        &self,
        info: &LocalMethodName,
        type_module: Option<&ModuleSource>,
        instance: TypeId,
        type_table: &TypeTable,
    ) -> Option<ModuleSource> {
        if let Some(trait_name) = &info.trait_name {
            let instance = type_table.peel_spelled_refs(instance);
            if self.trait_env.has_any_methodful_impl_by_receiver(
                &type_table.impl_receiver_key(instance),
                trait_name.called_decl(),
            ) && !written_impl_at(&self.trait_env, trait_name, instance, type_table)
            {
                return None;
            }
        }
        self.trait_env
            .any_impl_module_of(info, type_module)
            .cloned()
    }
}

/// Collects generic instantiations and generates concrete types. A callee's
/// module is never the current one: each `FunctionRef::module_source` names
/// its own (issue #1110).
pub(super) struct Monomorphizer {
    pub structs: StructInstState,
    pub functions: FuncInstState,
    pub pool: Pool,
    /// The impl's type params of the function being instantiated, apart from
    /// its own.
    pub current_impl_type_params: Vec<TypeParamId>,
    /// The receiver head of the impl method being instantiated; only a call on
    /// that same head inherits its impl type args.
    pub current_impl_receiver: Option<FqTypeName>,
    /// The row each effect parameter of the impl being instantiated stands for
    /// at this instance.
    pub current_effect_rows: EffectRows,
    /// Each pack's whole tuple while one unrolled element is substituted, for
    /// a `[..T]` spelling that still means the whole.
    pub pack_splice_bindings: RefCell<TypeArgMap>,
    /// Template local slots an unrolled copy already holds; shared, since a
    /// nested unroll competes for the same slots. Cleared per instantiation.
    pub unrolled_local_claims: RefCell<IndexSet<u32>>,
    /// The templates whose instances never end: those the templates' calls
    /// refuse as written, else the first whose instance past the bound another
    /// of its instances led to.
    pub expanding: Vec<RefusedTemplate>,
    /// The first template, not known to be `expanding`, asked for at type
    /// arguments nested past [`MAX_INSTANCE_TYPE_DEPTH`] or grown past
    /// [`MAX_INSTANCE_TYPE_SIZE`]. Such an instance is never made.
    pub outgrown: Option<RefusedTemplate>,
    /// The module of the function whose body is being substituted, where a
    /// diagnostic on that body lands.
    pub instantiating_module: Option<ModuleSource>,
    /// The calls a generic body was checked against a value blanket for that
    /// an impl written for the instance answers instead.
    pub outranked_calls: RefCell<Vec<OutrankedCall>>,
}

/// A call an impl outranking the blanket it was checked against answers: the
/// types the body gave it, which that impl's must be.
pub(super) struct OutrankedCall {
    pub module_source: ModuleSource,
    pub span: Span,
    pub callee: FunctionRef,
    pub args: Vec<TypeId>,
    pub returns: TypeId,
}

/// How deep an instance's type arguments may nest. A template calling itself
/// at a type built over its own type parameter (`walk(&s)` inside
/// `walk<S>`) asks for one level more at every instance, and no program
/// written to terminate nests this deep.
pub(super) const MAX_INSTANCE_TYPE_DEPTH: usize = 64;
/// How many types an instance's type argument may hold, a shared one once per
/// use. A template calling itself at a type holding its own parameter twice
/// (`walk([s, s])`) doubles it at every instance, and its name with it, so the
/// depth bound alone is reached only after the names outgrow memory. The
/// largest a benchmark asks for holds 127.
pub(super) const MAX_INSTANCE_TYPE_SIZE: usize = 4096;

/// A template refused for its instances, as the diagnostic names it.
pub(super) struct RefusedTemplate {
    pub module_source: ModuleSource,
    pub name: String,
    pub span: Span,
}

impl RefusedTemplate {
    pub fn of(func: &TirFunction) -> Self {
        Self {
            module_source: func.module_source.clone(),
            name: func.name.clone(),
            span: func.span,
        }
    }
}

impl Monomorphizer {
    pub fn new(trait_env: Arc<TraitEnv>) -> Self {
        Self {
            structs: StructInstState {
                instantiated: IndexMap::default(),
                pending: Vec::new(),
                anon_sites: IndexMap::default(),
                anon_scanned: 0,
                sites_tested: IndexSet::default(),
                unmatched: Vec::new(),
                pending_shapes: Vec::new(),
                open_shape_heads: IndexMap::default(),
                shape_methods: IndexMap::default(),
            },
            functions: FuncInstState {
                instantiated: IndexMap::default(),
                instantiated_homes: IndexMap::default(),
                asked_by: IndexMap::default(),
                closed_selections: IndexMap::default(),
                reached_templates: IndexSet::default(),
                pending: Vec::new(),
                trait_env,
                templates: Rc::new(Templates::default()),
                concrete_names: IndexMap::default(),
            },
            pool: Pool::default(),
            current_impl_type_params: Vec::new(),
            current_impl_receiver: None,
            current_effect_rows: IndexMap::default(),
            pack_splice_bindings: RefCell::new(IndexMap::default()),
            unrolled_local_claims: RefCell::new(IndexSet::default()),
            expanding: Vec::new(),
            outgrown: None,
            instantiating_module: None,
            outranked_calls: RefCell::new(Vec::new()),
        }
    }

    /// Claim `local` for an unrolled copy, returning whether it was free. A
    /// taken slot means a previous copy holds it and this one must reallocate.
    pub fn claim_unrolled_local(&self, local: u32) -> bool {
        self.unrolled_local_claims.borrow_mut().insert(local)
    }

    /// Bind `pack`'s splice positions to `tuple` for the duration of one
    /// unrolled element body, returning the binding it displaced so a nested
    /// variadic for-of restores it (see [`Self::pack_splice_bindings`]).
    pub fn bind_pack_splice(&self, pack: TypeParamId, tuple: TypeId) -> Option<TypeId> {
        self.pack_splice_bindings.borrow_mut().insert(pack, tuple)
    }

    pub fn restore_pack_splice(&self, pack: TypeParamId, previous: Option<TypeId>) {
        let mut bindings = self.pack_splice_bindings.borrow_mut();
        match previous {
            Some(tuple) => {
                bindings.insert(pack, tuple);
            }
            None => {
                bindings.shift_remove(&pack);
            }
        }
    }

    /// Queue a struct instantiation if not already queued. Returns true if newly queued.
    pub fn try_queue_struct(&mut self, key: InstantiationKey, mangled_name: String) -> bool {
        if self.structs.instantiated.contains_key(&key) {
            return false;
        }
        self.structs.instantiated.insert(key.clone(), mangled_name);
        self.structs.pending.push(key);
        true
    }

    /// Look up the mangled name for a function instantiation by key.
    pub fn lookup_function_instantiation(&self, key: &InstantiationKey) -> Option<&String> {
        self.functions.instantiated.get(key)
    }

    /// Coherence Rule 1 (WEP 2026-03-14 §5): whether a written impl already
    /// occupies this instantiation's name, so queueing the template would both
    /// shadow that impl and collide with it in the module namespace.
    ///
    /// Only a template carrying impl-level arguments has such a rival. A
    /// concrete impl's own generic method carries none, so it still reaches its
    /// instantiations even though its base name is what sits in
    /// `concrete_names` — and that base is what a method-generic template is
    /// compared against, the two differing only by the trailing method args.
    fn concrete_impl_owns_name(
        &self,
        key: &InstantiationKey,
        mangled_name: &str,
        type_table: &TypeTable,
    ) -> bool {
        if key.impl_type_args.is_empty() {
            return false;
        }
        let Some(names) = self.functions.concrete_names.get(&key.module_source) else {
            return false;
        };
        if names.contains(mangled_name) {
            return true;
        }
        if key.method_type_args.is_empty() {
            return false;
        }
        let base_key = InstantiationKey {
            def: None,
            method_type_args: Vec::new(),
            ..key.clone()
        };
        names.contains(&self.method_instantiation_name(&base_key, type_table))
    }

    /// Queue a function instantiation unless its body already is. A body is its
    /// module and mangled name, since one type can reach it under two `TypeId`s.
    /// `asker` is the `(module, name)` of the function whose body asks.
    pub fn try_queue_function(
        &mut self,
        key: InstantiationKey,
        mangled_name: String,
        asker: Option<&(ModuleSource, String)>,
        type_table: &TypeTable,
    ) -> bool {
        if self.functions.instantiated.contains_key(&key) {
            return false;
        }
        assert!(
            !self.concrete_impl_owns_name(&key, &mangled_name, type_table),
            "`{mangled_name}` instantiates a generic block where a written impl answers"
        );
        // The module is part of an instance's identity: `&List<T>`'s and
        // `&Array<T>`'s impls of one trait mangle alike under the `&` head.
        let template = key
            .template
            .clone()
            .expect("a function instance names its template");
        let home = (key.module_source.clone(), mangled_name.clone());
        if let Some(prior) = self.functions.instantiated_homes.get(&home) {
            assert_eq!(
                *prior, template,
                "two templates instantiate `{mangled_name}` in `{}`",
                key.module_source
            );
            self.functions.instantiated.insert(key, mangled_name);
            return false;
        }
        if let Some(asker) = asker {
            self.functions.asked_by.insert(home.clone(), asker.clone());
        }
        self.functions
            .instantiated_homes
            .insert(home.clone(), template.clone());
        self.functions
            .instantiated
            .insert(key.clone(), mangled_name);
        // Named but never queued: the calls still rewrite onto the name, and
        // the pipeline bails before anything reads the missing body.
        if Self::nests_past_bound(&key, type_table) {
            self.refuse_outgrown(&home, &template);
            return false;
        }
        self.functions.pending.push(key);
        true
    }

    /// Record that `template`'s instance `home` is past the bound: as one of
    /// its unending instances where another of them, itself within the bound,
    /// led to it, else as a type merely past the limit.
    fn refuse_outgrown(&mut self, home: &(ModuleSource, String), template: &TemplateId) {
        let functions = &self.functions;
        let recursive = successors(functions.asked_by.get(home), |asker| {
            functions.asked_by.get(*asker)
        })
        .any(|asker| functions.instantiated_homes.get(asker) == Some(template));
        let func = functions
            .templates
            .get(template)
            .expect("a queued instance's template is registered");
        let refused = RefusedTemplate::of(&func.borrow());
        if !recursive {
            self.outgrown.get_or_insert(refused);
        } else if self.expanding.is_empty() {
            self.expanding.push(refused);
        }
    }

    fn nests_past_bound(key: &InstantiationKey, type_table: &TypeTable) -> bool {
        key.impl_type_args
            .iter()
            .chain(&key.method_type_args)
            .any(|&arg| type_table.outgrows(arg, MAX_INSTANCE_TYPE_DEPTH, MAX_INSTANCE_TYPE_SIZE))
    }

    /// Generate a monomorphized struct name: `Box` + `[i32]` → `"Box<i32>"`.
    /// Mangles through `mangle_type_arg_for_generic`, so a named type argument
    /// carries its declaring module — the same form the type-table side produces.
    /// Qualified on one side and not the other produced two wasm-GC types for one
    /// struct, and an "expected (ref $type), found (ref $type)" ICE.
    pub fn instantiation_name(&self, key: &InstantiationKey, type_table: &TypeTable) -> String {
        let args: Vec<String> = key
            .impl_type_args
            .iter()
            .map(|&t| type_table.mangle_type_arg_for_generic(t))
            .collect();
        // The declaration's *rendered* head, which is what every reader of
        // this instantiation spells — a function-local generic struct carries
        // its disambiguator, so two sibling functions' `struct Pair<A, B>` do
        // not register as one wasm-GC type.
        let head = key
            .def
            .map_or_else(|| key.name.clone(), |def| type_table.decl_mangled_name(def));
        mangle_generic_name(&head, &args)
    }

    /// Generate instantiated function name: `identity` + `[i32]` -> `"identity<i32>"`
    pub fn function_instantiation_name(
        &self,
        key: &InstantiationKey,
        type_table: &TypeTable,
    ) -> String {
        // For free functions, all type args are method-level.
        // For fallback from method_instantiation_name_inner (no method_info),
        // combine both for backwards-compatible naming.
        let mut args: Vec<String> = key
            .impl_type_args
            .iter()
            .map(|t| type_table.mangle_type_arg_for_generic(*t))
            .collect();
        args.extend(
            key.method_type_args
                .iter()
                .map(|t| type_table.mangle_type_arg_for_generic(*t)),
        );
        mangle_effect_args(mangle_generic_name(&key.name, &args), &key.effect_args)
    }

    /// Generate instantiated method name
    /// Format: `StructWithImplArgs::methodWithMethodArgs`
    /// e.g., `Container::transform` with `[i32, i64]` -> `"Container<i32>::transform<i64>"`
    pub fn method_instantiation_name(
        &self,
        key: &InstantiationKey,
        type_table: &TypeTable,
    ) -> String {
        self.method_instantiation_name_inner(key, type_table, &[])
    }

    pub fn method_instantiation_name_inner(
        &self,
        key: &InstantiationKey,
        type_table: &TypeTable,
        impl_type_params: &[TirTypeParam],
    ) -> String {
        // Use method_info metadata instead of parsing key.name
        let Some(ref method_info) = key.method_info else {
            // Fallback to regular function naming if no method_info
            return self.function_instantiation_name(key, type_table);
        };

        // A blanket impl's receiver IS one of its type params (e.g. "I").
        let is_blanket = method_info
            .receiver()
            .is_declared_binder_of(impl_type_params.iter().map(|p| p.name.as_str()));

        let impl_arg_names: Vec<String> = key
            .impl_type_args
            .iter()
            .map(|&t| type_table.mangle_type_arg_for_generic(t))
            .collect();

        let receiver = if is_blanket && !impl_arg_names.is_empty() {
            // Replace struct name entirely: "I" → "StrCharIter"
            impl_arg_names[0].clone()
        } else if impl_arg_names.is_empty() {
            method_info.struct_name()
        } else {
            // Normal: append type args: "List" → "List<i32>"
            method_info.receiver().mangle(&impl_arg_names)
        };
        let mangled_struct =
            MethodName::format_struct_with_trait(&receiver, method_info.trait_name.as_ref());

        // Build method name: transform<i64> (using method type args)
        let method_arg_names: Vec<String> = key
            .method_type_args
            .iter()
            .map(|t| type_table.mangle_type_arg_for_generic(*t))
            .collect();
        let mangled_method =
            MethodName::format_method_with_args(&method_info.method_name, &method_arg_names);

        mangle_effect_args(
            MethodName::join_struct_method(&mangled_struct, &mangled_method),
            &key.effect_args,
        )
    }

    /// The newtype's own name when `type_id` peels to one that answers this call
    /// with its *own* impl, else `None`. Unlike
    /// [`Self::get_struct_name_from_type`], which peels newtypes transparently,
    /// this preserves the identity where the newtype overrides the method, so the
    /// collect path queues `ByteList^Trait::method` to match the rewrite.
    pub fn newtype_own_struct_name_with_impl(
        &self,
        type_id: TypeId,
        type_table: &TypeTable,
        method_name: &str,
        trait_name: Option<&FqTraitName>,
    ) -> Option<FqTypeName> {
        type_table
            .newtype_link_owning(type_id, |tid| match trait_name {
                Some(trait_name) => {
                    written_impl_at(&self.functions.trait_env, trait_name, tid, type_table)
                }
                None => self.functions.trait_env.has_inherent_method_by_receiver(
                    &type_table.impl_receiver_key(tid),
                    method_name,
                ),
            })
            // The head an `impl` header writes: the declaration, with any
            // arguments left beside it rather than fused in.
            .map(|tid| type_table.fq_base_type_name(tid))
    }

    pub fn receiver_keeps_newtype_own_impl(
        &self,
        receiver_type_id: TypeId,
        type_table: &TypeTable,
        info: &LocalMethodName,
    ) -> bool {
        let own = self.newtype_own_struct_name_with_impl(
            receiver_type_id,
            type_table,
            &info.method_name,
            info.trait_name.as_ref(),
        );
        // Against the *base* receiver: `newtype_own_name` answers a declaration
        // (`MyArray`), while `struct_name` is an instantiation (`MyArray<i32>`).
        // Comparing those two never matched for a generic newtype, so the guard
        // never fired and the receiver was peeled to the base it inherits from.
        own.as_ref() == Some(&info.fq_base_struct_name())
    }

    /// A generic newtype answers under its own head for what its own impl
    /// declares, under its base for what it inherits.
    pub fn struct_info_for_method(
        &self,
        type_id: TypeId,
        type_table: &TypeTable,
        method_name: &str,
        trait_name: Option<&FqTraitName>,
    ) -> Option<(String, Vec<TypeId>)> {
        let own = self
            .newtype_own_struct_name_with_impl(type_id, type_table, method_name, trait_name)
            .is_some();
        self.struct_info(type_id, type_table, own)
    }

    /// Without `own_newtype` every newtype level is transparent.
    fn struct_info(
        &self,
        type_id: TypeId,
        type_table: &TypeTable,
        own_newtype: bool,
    ) -> Option<(String, Vec<TypeId>)> {
        // Generic containers share their dispatch name with the call sites.
        if let Some(info) = type_table.generic_dispatch_components(type_id) {
            return Some(info);
        }
        match type_table.get(type_id) {
            ResolvedType::Struct { def, type_args } => {
                Some((type_table.struct_head_mangled_name(*def), type_args.clone()))
            }
            ResolvedType::Newtype { def, type_args, .. }
                if own_newtype && !type_args.is_empty() =>
            {
                Some((type_table.decl_mangled_name(*def), type_args.clone()))
            }
            ResolvedType::Newtype { base_type, .. } => {
                self.struct_info(*base_type, type_table, own_newtype)
            }
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                self.struct_info(*inner, type_table, own_newtype)
            }
            _ => None,
        }
    }
}
