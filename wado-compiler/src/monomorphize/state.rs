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
    FqTraitName, FqTypeName, LocalMethodName, mangle_effect_args, mangle_generic_name,
};
use crate::synthesis::template::written_impl_at;
use crate::tir::{
    EffectRows, FunctionRef, InstantiationKey, ResolvedType, TemplateId, TirFunction, TypeId,
    TypeParamId,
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

/// Whether `ty` is past what an instance may be given as an argument.
#[must_use]
pub fn outgrows_instance(type_table: &TypeTable, ty: TypeId) -> bool {
    type_table.outgrows(ty, MAX_INSTANCE_TYPE_DEPTH, MAX_INSTANCE_TYPE_SIZE)
}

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
    /// Only a template carrying impl-level arguments has such a rival.
    fn concrete_impl_owns_name(&self, key: &InstantiationKey, mangled_name: &str) -> bool {
        !key.impl_type_args.is_empty()
            && (self.functions.concrete_names)
                .get(&key.module_source)
                .is_some_and(|names| names.contains(mangled_name))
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
            !self.concrete_impl_owns_name(&key, &mangled_name),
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
            .any(|&arg| outgrows_instance(type_table, arg))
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
        let args: Vec<String> = (key.impl_type_args.iter())
            .chain(&key.method_type_args)
            .map(|&t| type_table.mangle_type_arg_for_generic(t))
            .collect();
        mangle_effect_args(mangle_generic_name(&key.name, &args), &key.effect_args)
    }

    /// The newtype's own name when `type_id` peels to one that answers this call
    /// with its *own* impl, else `None`.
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
        // Against the *base* receiver: `own` is a declaration (`MyArray`), and
        // `struct_name` an instantiation (`MyArray<i32>`).
        own.as_ref() == Some(&info.fq_base_struct_name())
    }

    /// A generic newtype answers under its own head for what its own impl
    /// declares, under its base for what it inherits.
    pub fn receiver_args_for_method(
        &self,
        type_id: TypeId,
        type_table: &TypeTable,
        method_name: &str,
        trait_name: Option<&FqTraitName>,
    ) -> Option<Vec<TypeId>> {
        let own = self
            .newtype_own_struct_name_with_impl(type_id, type_table, method_name, trait_name)
            .is_some();
        receiver_args(type_id, type_table, own)
    }
}

/// The type arguments an impl on `type_id`'s head is keyed by. Without
/// `own_newtype` every newtype level is transparent.
fn receiver_args(
    type_id: TypeId,
    type_table: &TypeTable,
    own_newtype: bool,
) -> Option<Vec<TypeId>> {
    if let Some(args) = type_table.nominal_type_args(type_id) {
        return Some(args);
    }
    match type_table.get(type_id) {
        ResolvedType::Struct { type_args, .. } => Some(type_args.clone()),
        ResolvedType::Newtype { type_args, .. } if own_newtype && !type_args.is_empty() => {
            Some(type_args.clone())
        }
        ResolvedType::Newtype { base_type, .. } => {
            receiver_args(*base_type, type_table, own_newtype)
        }
        ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
            receiver_args(*inner, type_table, own_newtype)
        }
        _ => None,
    }
}
