//! Component Model index tracking context.
//!
//! Provides `ComponentModelContext`, which names the component-level indices
//! (types, instances, functions, the memory) a later step looks up. Every
//! index is the one wasm-encoder's `ComponentBuilder` returned for the item, so
//! the builder is the only thing that counts.

use std::fmt::Debug;
use std::hash::Hash;

use indexmap::map::Entry;
use wasm_encoder::PrimitiveValType;

use crate::defs::DefId;
use crate::hashmap::IndexMap;

/// Structural key for a defined Component Model type, so a given structure
/// resolves to one interned type index regardless of how many producers ask for
/// it (e.g. the world-export lift and the `Client` import both need
/// `result<own<response>, error-code>`). A [`CmTypeKey::Leaf`] references an
/// already-emitted index and never emits.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum CmTypeKey {
    Leaf(u32),
    /// A primitive value type (or `string`), emitted inline — never a defined type.
    Primitive(PrimitiveValType),
    Own(Box<CmTypeKey>),
    Option(Box<CmTypeKey>),
    Result {
        ok: Option<Box<CmTypeKey>>,
        err: Option<Box<CmTypeKey>>,
    },
    Future(Box<CmTypeKey>),
    Stream(Box<CmTypeKey>),
    List(Box<CmTypeKey>),
    Tuple(Vec<CmTypeKey>),
}

impl CmTypeKey {
    /// The `own<r>` handle over an already-emitted resource type.
    pub fn own_of(resource: u32) -> Self {
        Self::Own(Box::new(Self::Leaf(resource)))
    }
}

/// Names component-level indices for types, instances, and core functions.
pub struct ComponentModelContext {
    /// The type aliased out of an imported instance, keyed by its export
    /// coordinate, interface then CM name: one interface spells one export
    /// name once. A declaration is never one, and `decl_types` keys those by
    /// identity.
    export_aliases: IndexMap<String, IndexMap<String, u32>>,

    /// Outer-scope types that stand for a declaration, keyed by its identity.
    /// A name cannot key these: two interfaces of one package each declare an
    /// `error-code` (`wasi:sockets/types` and `wasi:sockets/ip-name-lookup`),
    /// and a key built from either name collapses them into one. See the
    /// declaration-identity WEP.
    decl_types: IndexMap<DefId, u32>,

    cm_type_interner: IndexMap<CmTypeKey, u32>,

    // Component instance indices
    instance_names: IndexMap<String, u32>,

    /// The CM name of the `error-code` each imported instance exports, recorded
    /// where the instance type is built. An alias reads it here rather than
    /// re-deriving from the registry what the builder emitted: an alias of a
    /// missing export fails only in the validator.
    instance_error_codes: IndexMap<String, String>,

    // Core function indices (at component level - aliased/lowered functions)
    core_func_names: IndexMap<String, u32>,

    // Core memory index
    core_memory_idx: Option<u32>,

    // Component-level function indices (lifted functions)
    comp_func_names: IndexMap<String, u32>,

    /// Named CM types `(cm_name, type_idx)` that a `--lib` default-interface
    /// export defines top-level, collected by `emit_world_exports` and
    /// re-exported into the default-interface instance by
    /// `emit_interface_instance_exports`. Empty for the WASI worlds, whose
    /// interface types come from imported instances.
    lib_export_types: Vec<(String, u32)>,
}

impl ComponentModelContext {
    pub fn new() -> Self {
        Self {
            export_aliases: IndexMap::default(),
            cm_type_interner: IndexMap::default(),
            decl_types: IndexMap::default(),
            instance_names: IndexMap::default(),
            instance_error_codes: IndexMap::default(),
            core_func_names: IndexMap::default(),
            core_memory_idx: None,
            comp_func_names: IndexMap::default(),
            lib_export_types: Vec::new(),
        }
    }

    /// Record a named CM type defined by a `--lib` default-interface export, to
    /// be re-exported into the interface instance.
    pub fn push_lib_export_type(&mut self, cm_name: String, idx: u32) {
        self.lib_export_types.push((cm_name, idx));
    }

    /// The named CM types defined by `--lib` default-interface exports.
    pub fn lib_export_types(&self) -> &[(String, u32)] {
        &self.lib_export_types
    }

    /// Name the type the builder aliased at `idx` from `interface_fq`'s export
    /// `cm_name`.
    pub fn bind_export_alias(&mut self, interface_fq: &str, cm_name: &str, idx: u32) {
        bind_once(
            self.export_aliases
                .entry(interface_fq.to_string())
                .or_default(),
            cm_name.to_string(),
            idx,
        );
    }

    /// The alias an import phase made from `interface_fq`'s export `cm_name`.
    pub fn export_alias_idx(&self, interface_fq: &str, cm_name: &str) -> Option<u32> {
        self.export_aliases.get(interface_fq)?.get(cm_name).copied()
    }

    /// Bind a declaration's identity to an already-emitted outer type index.
    pub fn bind_decl_type(&mut self, def: DefId, idx: u32) {
        bind_once(&mut self.decl_types, def, idx);
    }

    /// The outer type index standing for `def`.
    pub fn decl_type_idx(&self, def: DefId) -> Option<u32> {
        self.decl_types.get(&def).copied()
    }

    /// Whether `def` already has an outer type index.
    pub fn has_decl_type(&self, def: DefId) -> bool {
        self.decl_types.contains_key(&def)
    }

    /// Every declaration bound so far, with its outer type index.
    pub fn decl_types(&self) -> impl Iterator<Item = (DefId, u32)> + '_ {
        self.decl_types.iter().map(|(&def, &idx)| (def, idx))
    }

    pub fn intern_lookup(&self, key: &CmTypeKey) -> Option<u32> {
        self.cm_type_interner.get(key).copied()
    }

    pub fn intern_record(&mut self, key: CmTypeKey, idx: u32) {
        bind_once(&mut self.cm_type_interner, key, idx);
    }

    /// Name the component instance the builder created at `idx`.
    pub fn bind_instance(&mut self, name: &str, idx: u32) {
        bind_once(&mut self.instance_names, name.to_string(), idx);
    }

    /// Get component instance index by name
    pub fn instance_idx(&self, name: &str) -> u32 {
        *self
            .instance_names
            .get(name)
            .unwrap_or_else(|| unreachable!("unknown component instance: {name}"))
    }

    /// Check whether a component instance is registered under `name`.
    pub fn has_instance(&self, name: &str) -> bool {
        self.instance_names.contains_key(name)
    }

    /// Record that instance `name`'s type exports `error-code` under `cm_name`.
    /// Called where the export is emitted, never predicted from elsewhere.
    pub fn record_instance_error_code(&mut self, name: &str, cm_name: &str) {
        bind_once(
            &mut self.instance_error_codes,
            name.to_string(),
            cm_name.to_string(),
        );
    }

    /// The CM name instance `name` exports its `error-code` under, if it does.
    pub fn instance_error_code(&self, name: &str) -> Option<&str> {
        self.instance_error_codes.get(name).map(String::as_str)
    }

    /// Name the component-level core function the builder created at `idx`.
    pub fn bind_core_func(&mut self, name: &str, idx: u32) {
        bind_once(&mut self.core_func_names, name.to_string(), idx);
    }

    /// Get core function index by name
    pub fn core_func_idx(&self, name: &str) -> u32 {
        *self
            .core_func_names
            .get(name)
            .unwrap_or_else(|| unreachable!("unknown core function: {name}"))
    }

    /// Check if a core function exists
    pub fn has_core_func(&self, name: &str) -> bool {
        self.core_func_names.contains_key(name)
    }

    /// Set the core memory index
    pub fn set_memory(&mut self, idx: u32) {
        assert!(
            self.core_memory_idx.is_none(),
            "the core memory is set once"
        );
        self.core_memory_idx = Some(idx);
    }

    /// Get the core memory index
    pub fn memory_idx(&self) -> u32 {
        self.core_memory_idx.expect("memory not set")
    }

    /// Name the component-level function the builder created at `idx`.
    pub fn bind_comp_func(&mut self, name: &str, idx: u32) {
        bind_once(&mut self.comp_func_names, name.to_string(), idx);
    }

    /// Get component-level function index by name
    pub fn comp_func_idx(&self, name: &str) -> u32 {
        *self
            .comp_func_names
            .get(name)
            .unwrap_or_else(|| unreachable!("unknown component function: {name}"))
    }

    /// Check if a component-level function exists
    pub fn has_comp_func(&self, name: &str) -> bool {
        self.comp_func_names.contains_key(name)
    }
}

/// Bind `key` once: a second binding would leave every earlier lookup of it
/// naming another item than later ones do.
fn bind_once<K: Hash + Eq + Debug, V: Debug>(map: &mut IndexMap<K, V>, key: K, value: V) {
    match map.entry(key) {
        Entry::Vacant(slot) => {
            slot.insert(value);
        }
        Entry::Occupied(bound) => unreachable!(
            "`{:?}` is bound to {:?} already, not to {value:?}",
            bound.key(),
            bound.get()
        ),
    }
}

impl Default for ComponentModelContext {
    fn default() -> Self {
        Self::new()
    }
}
