//! The type table: every `TypeId` the compiler interns, and the questions
//! asked of them.

use std::cell::RefCell;
use std::hash::Hash;
use std::sync::Arc;

use crate::elaborator::{ImplAsk, ImplReach, SolverBridge};

use rustc_hash::FxBuildHasher;
use sha2::Digest;

use crate::compiler_item::CompilerItem;
use crate::hashmap::{IndexMap, IndexSet};

use crate::ast::{AstId, Droppable, HandleClasses, RangeKind};
use crate::compiler_item::CompilerItems;
use crate::cut_memo::CutMemo;
use crate::defs::{DefId, DefKind, DefTable};
use crate::module_source::{CmNamespace, ModuleSource};
use crate::name;
use crate::name::{
    ARRAY_TYPE_NAME, FqTraitName, FqTypeName, NEVER_TYPE_NAME, Receiver, RefKind, SHARED_TYPE_NAME,
    TUPLE_TYPE_NAME, TypeHead, TypeNameInfo, UNIT_TYPE_NAME, anonymous_struct_name,
    assoc_type_projection_name, display_assoc_type_projection, display_generic_name,
    display_tuple_type, format_type_name, mangle_builtin_array_type, mangle_declared,
    mangle_generic_name, mangle_local_item_name, mangle_tuple_type, minted_name, pack_element_name,
    ref_type_name, repeated_element, template_shape_name, type_pack_name,
};
use crate::primitive::PrimitiveType;
use crate::symbol_notation::render;
use crate::token::{Delimiter, Quote, Span};
use crate::trait_solver::args_per_param;

use crate::tir::{
    AnonShape, AssocParamId, AssocTypeSig, EffectParam, EffectRef, EffectRows, InferVarId,
    REFLECT_NEWTYPE_BASE, ResolvedType, RowClosing, RowFlow, RowVar, ShapeSubstitution,
    SlotProjections, StructDef, TemplateHole, TemplateShape, TirExpr, TirExprKind, TirUnaryOp,
    TraitFrame, TraitRef, TupleSlot, TypeArgMap, TypeId, TypeParamId, canonicalize_row,
    fn_head_fits, positional_substitution, projection_arguments, range_item, slots_from_impl_args,
    solve_row,
};

/// The effect variables a question read, noted behind a shared reference: a
/// question reads the table without writing it.
#[derive(Debug, Default)]
struct ReadVars(std::sync::Mutex<IndexSet<RowVar>>);

impl ReadVars {
    fn note(&self, var: RowVar) {
        self.0
            .lock()
            .expect("no reader panics holding it")
            .insert(var);
    }

    fn all(&self) -> IndexSet<RowVar> {
        self.0.lock().expect("no reader panics holding it").clone()
    }

    fn count(&self) -> usize {
        self.0.lock().expect("no reader panics holding it").len()
    }

    fn since(&self, count: usize) -> Vec<RowVar> {
        let read = self.0.lock().expect("no reader panics holding it");
        read.iter().skip(count).copied().collect()
    }
}

impl Clone for ReadVars {
    fn clone(&self) -> Self {
        Self(std::sync::Mutex::new(self.all()))
    }
}

#[derive(Debug, Clone)]
pub struct TypeTable {
    /// `TypeId` → `ResolvedType`. See [`TypeMap`]; `get` reads this on
    /// essentially every type query, so it is a hash-free `Vec` index.
    types: TypeMap<ResolvedType>,
    intern_map: IndexMap<ResolvedType, TypeId>,
    /// The slot each inference variable stands for, read only by diagnostics.
    /// Beside the variant, not inside it, so the interning key stays the id.
    infer_var_names: IndexMap<InferVarId, String>,
    /// How each declaration spells its type parameters and packs, for
    /// messages and mangled names. Beside the variant for the same reason.
    param_names: IndexMap<TypeParamId, String>,
    /// The closure type bounding each parameter declared `<F: fn(...)>`, the
    /// upper bound its argument's own function type fits under, as the
    /// declaration's own frame reads it: what a use site instantiates.
    declared_fn_bounds: IndexMap<TypeParamId, TypeId>,
    /// The same bound as the frame walked last reads it: a trait default's
    /// body is walked once per implementing block, `Self` that block's target.
    fn_bounds: IndexMap<TypeParamId, TypeId>,
    /// How each trait spells its generic associated types' own parameters.
    assoc_param_names: IndexMap<AssocParamId, String>,
    /// The id the next [`EffectRef::Var`] takes.
    next_effect_var: u32,
    /// Whether the effect check has solved the variables, after which a use
    /// mints none: no check is left to solve it.
    effect_vars_solved: bool,
    /// What each effect row variable is solved to while the bodies are walked:
    /// a closure literal's, once its body is.
    early_effect_rows: EffectRows,
    /// The variables of [`Self::early_effect_rows`] a question has read.
    read_effect_vars: ReadVars,
    /// The closure literal that minted each variable of
    /// [`Self::early_effect_rows`].
    early_effect_sites: IndexMap<RowVar, RowClosing>,
    /// The expression whose resolution first read each variable of
    /// [`Self::read_effect_vars`], where an expression did.
    effect_row_closings: IndexMap<RowVar, RowClosing>,
    /// Where a function value whose row holds a variable moved into a slot,
    /// which the type check admits unbounded and the effect check bounds.
    row_flows: IndexSet<RowFlow>,
    /// Registry of stdlib items the compiler is allowed to reference
    /// (Box, Option, Default, `push_str`, …). Populated during the
    /// annotate pass from `#[compiler_item("...")]` attributes; see
    /// [`crate::compiler_item`].
    compiler_items: CompilerItems,
    /// Associated type resolutions:
    /// `(concrete_type_id, declaring trait, assoc_name)` → `resolved_type_id`.
    /// Populated when impl blocks with associated type bindings are processed.
    ///
    /// Keyed by trait because one type may implement several declaring the
    /// same name — `f32` has both `FromStr::Err` and `LenientFromStr::Err`.
    /// `<type as trait[args]>::name` → the type it resolves to, the arguments
    /// being what the impl wrote beyond the declared defaults — so a bare bound
    /// and `impl Add<Cm> for Cm` meet at the empty list.
    assoc_type_resolutions: IndexMap<AssocTypeKey, AssocAnswers>,
    /// A generic impl's `type X = …` before substitution (`type Item = T` of
    /// `impl Iterator for ListIter<T>`), keyed like
    /// [`Self::assoc_type_resolutions`] but by the target's declaration: two
    /// generic impls of one trait at different instantiations are two answers.
    /// An instance's `type_args` substitute it.
    generic_assoc_type_defs: IndexMap<GenericAssocTypeKey, AssocAnswers>,
    /// What a blanket over a reference (`impl<T: Bound> Tr for &mut T`) binds
    /// each associated type to, written over its parameter. No declaration
    /// keys it: the referent is whatever the reference points to.
    ref_blanket_assoc_type_defs: IndexMap<RefBlanketAssocTypeKey, Vec<RefBlanketAssocType>>,
    /// What each trait declares of its associated types, by declaring trait and
    /// name. See [`AssocTypeSig`].
    assoc_type_sigs: IndexMap<DefId, IndexMap<String, Arc<AssocTypeSig>>>,
    /// Each trait's own frame, which its signatures and references read. See
    /// [`TraitFrame`].
    trait_frames: IndexMap<DefId, Arc<TraitFrame>>,
    /// What [`Self::projection_bounds`] answered for each projection, which
    /// depends on nothing but the interned projection.
    projection_bounds_cache: IndexMap<TypeId, Arc<[TraitRef]>>,
    /// What each type erases to, from erasure on: [`Self::erase_type`]'s
    /// answers.
    erasures: TypeMap<TypeId>,
    /// Whether erasure is done, so [`Self::intern`] answers erased ids.
    erased: bool,
    /// The solver, once elaboration builds it: what picks the impl answering
    /// an associated type, as it picks every impl.
    solver: Option<Arc<SolverBridge>>,
    /// Whether erasure maps a cell to the `&mut T` it is stored as, which
    /// [`Self::erase_cells`] turns on.
    cells_erased: bool,
    /// The `&mut T` cell a slot holds a value in, for the types
    /// [`Self::boxes_slot`] names, keyed by the type.
    slot_boxes: IndexMap<TypeId, TypeId>,
    /// The first type interned for each non-generic newtype declaration: its base is part
    /// of the intern key, so the declaration alone is no key into `intern_map`.
    newtype_decls: IndexMap<DefId, TypeId>,
    /// Canonical map: declared-type symbol → `TypeId`, populated whenever the
    /// elaborator mints a decl-backed type, so an LSP-style query can go from an
    /// [`AstId`](crate::ast::AstId) to its type without searching by name.
    /// Monomorphized instances are not entered — the base generic's key still
    /// resolves to the base id; `symbol_of_type` walks the other way.
    type_by_symbol: IndexMap<AstId, TypeId>,
    /// Inverse of `type_by_symbol` plus monomorphization tracking: every
    /// decl-backed `TypeId` — including monomorphized instances —
    /// maps to the [`AstId`](crate::ast::AstId) of its declaring AST node.
    ///
    /// A sparse [`TypeMap`] keyed by the decl-backed `TypeId`.
    symbol_by_type: TypeMap<AstId>,
    /// `(receiver head, module, trait)` triples that satisfied a `Serialize` /
    /// `Deserialize` / `Eq` / `Ord` bound structurally during elaboration
    /// (bound-driven synthesis, WEP 2026-06-25). Keyed by the receiver's head
    /// rather than by `TypeId`, so a generic records once against its
    /// declaration. Lives on the shared `TypeTable` because elaboration runs one
    /// `Elaborator` per module.
    bound_driven_synth_requests: IndexSet<(TypeHead, ModuleSource, DefId)>,
    /// What each impl block's target writes: what decides which instances of
    /// the head the block reaches.
    impl_targets: IndexMap<DefId, ImplTarget>,
    /// Variant case templates: `(variant name, module)` → `(case name, case
    /// index, payload TypeId)`. Payload ids are in the declaring template's
    /// terms; unit cases use `TypeTable::UNIT`.
    variant_case_index: IndexMap<DefId, Vec<(String, u32, TypeId)>>,
    /// The field types of every struct the plan phase lowers, by struct and
    /// instance arguments; a declared template's (no arguments) in its own
    /// terms.
    struct_field_index: IndexMap<(StructDef, Vec<TypeId>), Vec<TypeId>>,
    /// Every struct shape the compiler minted, by [`AnonStructId`].
    anon_structs: Vec<AnonEntry>,
    /// Dedup for the above: the same shape in the same module is one id.
    anon_struct_index: IndexMap<(ModuleSource, AnonShape), AnonStructId>,
    /// Every mangle handed out, so a template shape's hash cannot name two.
    anon_struct_mangles: IndexSet<(ModuleSource, String)>,
    /// Each shape substitution recorded, in order, by the shape and its index
    /// among the shape's substitutions: what monomorphization instantiates.
    shape_substitution_log: Vec<(AnonStructId, usize)>,
    /// `(WIT name, generated module)` of each type declaration, for
    /// [`Self::cm_decl_in`]. Built with [`Self::attach_defs`], so it answers at
    /// any point in the pipeline rather than only after a declaration's type is
    /// interned.
    decl_index: IndexMap<(String, ModuleSource), DefId>,
    /// [`Self::decl_index`] addressed by the module's CM coordinate instead, for
    /// [`Self::cm_decl_in_module_named`]: a caller holding an interface FQ can
    /// spell that without an interner.
    cm_decl_index: IndexMap<(String, Option<CmNamespace>, String), DefId>,
    /// Resources declared `#[cm(..., linearity = "unrestricted")]`, with the
    /// classes their handles carry where they declare them.
    unrestricted_resources: IndexMap<DefId, Option<HandleClasses>>,
    /// Resources no host implements: the program's own, whose every handle a
    /// guest value backs. Each says whether it declares a `drop` operation,
    /// which is what releases one.
    hostless_resources: IndexMap<DefId, Droppable>,
    /// Structs and variants declared `affine`.
    affine_decls: IndexSet<DefId>,
    /// `resource Child extends Parent`, child → parent.
    resource_parents: IndexMap<DefId, DefId>,
    /// Every declaration in the program, for rendering a nominal type's head.
    ///
    /// A name comes out of an identity and never goes back in. Attached where
    /// [`crate::resolve::Resolutions`] is built, and again on the snapshot
    /// restore path with the seeded table — which is what keeps a `DefId` a
    /// cached type carries pointing at the same declaration.
    defs: std::sync::Arc<DefTable>,
}

impl Default for TypeTable {
    fn default() -> Self {
        Self::new()
    }
}

/// What [`TypeTable::declared_members`] finds for a declaration.
struct DeclaredMembers {
    types: Vec<TypeId>,
    /// Whether `types` are the template's, written in terms of its parameters,
    /// rather than the instance's own.
    of_template: bool,
}

impl TypeTable {
    pub const I8: TypeId = TypeId(0);
    pub const I16: TypeId = TypeId(1);
    pub const I32: TypeId = TypeId(2);
    pub const I64: TypeId = TypeId(3);
    pub const U8: TypeId = TypeId(4);
    pub const U16: TypeId = TypeId(5);
    pub const U32: TypeId = TypeId(6);
    pub const U64: TypeId = TypeId(7);
    pub const F32: TypeId = TypeId(8);
    pub const F64: TypeId = TypeId(9);
    pub const F16: TypeId = TypeId(10);
    pub const BF16: TypeId = TypeId(11);
    pub const BOOL: TypeId = TypeId(12);
    pub const CHAR: TypeId = TypeId(13);
    pub const V128: TypeId = TypeId(14);
    pub const UNIT: TypeId = TypeId(15);
    pub const NEVER: TypeId = TypeId(16);
    pub const UNKNOWN: TypeId = TypeId(17);
    pub const ERROR: TypeId = TypeId(18);

    /// How many ids the table has handed out; every `TypeId` is below it.
    #[must_use]
    pub fn id_bound(&self) -> usize {
        self.types.next_id().0 as usize
    }

    /// The well-known id `prim` interns to. [`Self::new`] asserts each one
    /// against what it actually interns, so neither can drift.
    #[must_use]
    pub fn primitive_type_id(prim: PrimitiveType) -> TypeId {
        match prim {
            PrimitiveType::I8 => Self::I8,
            PrimitiveType::I16 => Self::I16,
            PrimitiveType::I32 => Self::I32,
            PrimitiveType::I64 => Self::I64,
            PrimitiveType::U8 => Self::U8,
            PrimitiveType::U16 => Self::U16,
            PrimitiveType::U32 => Self::U32,
            PrimitiveType::U64 => Self::U64,
            PrimitiveType::F32 => Self::F32,
            PrimitiveType::F64 => Self::F64,
            PrimitiveType::F16 => Self::F16,
            PrimitiveType::Bf16 => Self::BF16,
            PrimitiveType::Bool => Self::BOOL,
            PrimitiveType::Char => Self::CHAR,
            PrimitiveType::V128 => Self::V128,
        }
    }

    /// The type spelling → well-known `TypeId` mapping, the single source for
    /// every by-name primitive resolution. `i128` / `u128` are struct-backed.
    pub fn primitive_by_name(name: &str) -> Option<TypeId> {
        match name {
            UNIT_TYPE_NAME => Some(Self::UNIT),
            NEVER_TYPE_NAME => Some(Self::NEVER),
            _ => PrimitiveType::from_name(name).map(Self::primitive_type_id),
        }
    }

    /// The type `def` declares where it is a primitive, `()` or `!`.
    pub fn primitive_of_decl(defs: &DefTable, def: DefId) -> Option<TypeId> {
        if defs.kind(def) != DefKind::BuiltinType {
            return None;
        }
        Self::primitive_by_name(defs.name(def))
    }

    /// The primitive a `flags` type lowers to, whose methods it inherits.
    pub const FLAGS_BASE_NAME: &'static str = "u32";

    /// The `(base name, struct type args)` a generic container (an instance of a
    /// generic declaration or the raw GC array `Array<T>`, whose methods live in
    /// `impl Array<T>`)
    /// dispatches under. A trait-method call site
    /// (`synthesis::template::method_name_for_type`) and the monomorphizer's
    /// `struct_info_for_method` must agree on this, or a call mangles to a
    /// name no impl was registered under. `None` for every other type (their
    /// dispatch name is derived differently).
    pub fn generic_dispatch_components(&self, type_id: TypeId) -> Option<(String, Vec<TypeId>)> {
        if let Some((def, type_args)) = self.instance_parts(type_id) {
            let name = if self.is_tuple(type_id) {
                TUPLE_TYPE_NAME
            } else {
                self.decl_name(def)
            };
            return Some((name.to_string(), type_args.to_vec()));
        }
        match self.get(type_id) {
            ResolvedType::BuiltinArray(elem) => Some((ARRAY_TYPE_NAME.to_string(), vec![*elem])),
            ResolvedType::Shared(held) => Some((SHARED_TYPE_NAME.to_string(), vec![*held])),
            _ => None,
        }
    }

    pub fn new() -> Self {
        let mut table = Self {
            types: TypeMap::default(),
            intern_map: IndexMap::default(),
            infer_var_names: IndexMap::default(),
            param_names: IndexMap::default(),
            declared_fn_bounds: IndexMap::default(),
            fn_bounds: IndexMap::default(),
            assoc_param_names: IndexMap::default(),
            next_effect_var: 0,
            effect_vars_solved: false,
            early_effect_rows: EffectRows::default(),
            read_effect_vars: ReadVars::default(),
            early_effect_sites: IndexMap::default(),
            effect_row_closings: IndexMap::default(),
            row_flows: IndexSet::default(),
            compiler_items: CompilerItems::new(),
            assoc_type_resolutions: IndexMap::default(),
            generic_assoc_type_defs: IndexMap::default(),
            ref_blanket_assoc_type_defs: IndexMap::default(),
            assoc_type_sigs: IndexMap::default(),
            trait_frames: IndexMap::default(),
            projection_bounds_cache: IndexMap::default(),
            erasures: TypeMap::default(),
            erased: false,
            solver: None,
            cells_erased: false,
            slot_boxes: IndexMap::default(),
            newtype_decls: IndexMap::default(),
            type_by_symbol: IndexMap::default(),
            symbol_by_type: TypeMap::default(),
            bound_driven_synth_requests: IndexSet::default(),
            impl_targets: IndexMap::default(),
            variant_case_index: IndexMap::default(),
            struct_field_index: IndexMap::default(),
            anon_structs: Vec::new(),
            anon_struct_index: IndexMap::default(),
            anon_struct_mangles: IndexSet::default(),
            shape_substitution_log: Vec::new(),
            decl_index: IndexMap::default(),
            cm_decl_index: IndexMap::default(),
            unrestricted_resources: IndexMap::default(),
            hostless_resources: IndexMap::default(),
            affine_decls: IndexSet::default(),
            resource_parents: IndexMap::default(),
            defs: std::sync::Arc::default(),
        };

        for &prim in PrimitiveType::ALL {
            let id = table.intern(ResolvedType::Primitive(prim));
            assert_eq!(id, Self::primitive_type_id(prim));
        }
        // Landing here says `ALL` holds every variant once: a missing or
        // repeated entry shifts everything after the primitives.
        assert_eq!(table.intern(ResolvedType::Unit), Self::UNIT);
        table.intern(ResolvedType::Never);
        table.intern(ResolvedType::Unknown);
        table.intern(ResolvedType::Error);

        table
    }

    /// The id `ty` interns to; from erasure on, the id of what it erases to,
    /// the only one the IR holds.
    pub fn intern(&mut self, mut ty: ResolvedType) -> TypeId {
        if let ResolvedType::Function { effects, .. } = &mut ty {
            canonicalize_row(effects);
        }
        let id = if let Some(&id) = self.intern_map.get(&ty) {
            id
        } else {
            let id = self.types.next_id();
            self.index_type(id, &ty);
            self.push_type(ty.clone());
            let shared = self.immutable_spelling(&ty);
            self.intern_map.insert(ty, id);
            if let Some(shared) = shared {
                self.intern(shared);
            }
            id
        };
        if self.erased { self.erase_type(id) } else { id }
    }

    /// Append `ty` at [`TypeMap::next_id`]: the only way a slot is filled.
    fn push_type(&mut self, ty: ResolvedType) {
        self.types.push(ty);
    }

    fn index_type(&mut self, id: TypeId, ty: &ResolvedType) {
        if let ResolvedType::Newtype { def, type_args, .. } = ty
            && type_args.is_empty()
        {
            self.newtype_decls.entry(*def).or_insert(id);
        }
    }

    /// The type `id` names once newtypes, `flags` and function rows are erased,
    /// spelled with erased arguments: the one id every spelling of that type
    /// shares.
    pub fn erase_type(&mut self, id: TypeId) -> TypeId {
        assert!(self.erased, "erasure has run");
        if let Some(&erased) = self.erasures.get(id) {
            return erased;
        }
        let spelling = self.types.get(id).expect("an interned type").clone();
        let rebuilt = match &spelling {
            ResolvedType::Newtype { .. } | ResolvedType::Flags { .. } => {
                let erased = self.erase_type(self.representation_head(id));
                self.erasures.set_growing(id, erased);
                return erased;
            }
            ResolvedType::Tuple(elems) => ResolvedType::Tuple(self.erase_types(elems)),
            ResolvedType::Resource { def, type_args } => ResolvedType::Resource {
                def: *def,
                type_args: self.erase_types(type_args),
            },
            ResolvedType::Variant { def, type_args } => ResolvedType::Variant {
                def: *def,
                type_args: self.erase_types(type_args),
            },
            ResolvedType::Struct { def, type_args } => ResolvedType::Struct {
                def: *def,
                type_args: self.erase_types(type_args),
            },
            ResolvedType::Ref(inner) => ResolvedType::Ref(self.erase_type(*inner)),
            ResolvedType::Shared(inner) if !self.cells_erased => {
                ResolvedType::Shared(self.erase_type(*inner))
            }
            ResolvedType::MutRef(inner) | ResolvedType::Shared(inner) => {
                ResolvedType::MutRef(self.erase_type(*inner))
            }
            ResolvedType::BuiltinArray(elem) => ResolvedType::BuiltinArray(self.erase_type(*elem)),
            // The effect check has run: a row distinguishes nothing any later
            // phase reads.
            ResolvedType::Function {
                is_mut,
                params,
                return_type,
                effects: _,
            } => ResolvedType::Function {
                is_mut: *is_mut,
                params: self.erase_types(params),
                return_type: self.erase_type(*return_type),
                effects: Vec::new(),
            },
            // These name no other type.
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => spelling.clone(),
        };
        let erased = if rebuilt == spelling {
            id
        } else {
            self.intern_erased(rebuilt)
        };
        self.erasures.set_growing(id, erased);
        erased
    }

    /// The id the erased `spelling` interns to, which is its own erasure.
    fn intern_erased(&mut self, spelling: ResolvedType) -> TypeId {
        if let Some(&id) = self.intern_map.get(&spelling) {
            return id;
        }
        let id = self.types.next_id();
        self.push_type(spelling.clone());
        let shared = self.immutable_spelling(&spelling);
        self.intern_map.insert(spelling, id);
        self.erasures.set_growing(id, id);
        if let Some(shared) = shared {
            self.intern_erased(shared);
        }
        id
    }

    fn erase_types(&mut self, ids: &[TypeId]) -> Vec<TypeId> {
        ids.iter().map(|&id| self.erase_type(id)).collect()
    }

    pub fn get(&self, id: TypeId) -> &ResolvedType {
        self.types
            .get(id)
            .unwrap_or_else(|| panic!("TypeId {id:?} not found in TypeTable"))
    }

    /// Whether `id` names a newtype.
    pub fn is_newtype(&self, id: TypeId) -> bool {
        matches!(self.get(id), ResolvedType::Newtype { .. })
    }

    /// [`Self::get`] returning `None` for an id this table does not carry: one
    /// DCE's `retain` pruned, or one from another table.
    pub fn get_pruned(&self, id: TypeId) -> Option<&ResolvedType> {
        self.types.get(id)
    }

    /// The struct `id` instantiates, with its arguments.
    #[must_use]
    pub fn struct_parts(&self, id: TypeId) -> Option<(StructDef, &[TypeId])> {
        match self.get(id) {
            ResolvedType::Struct { def, type_args } => Some((*def, type_args)),
            _ => None,
        }
    }

    /// `ty` without its references and newtypes: the object a handle names. A
    /// reference to a cell names the cell, so it stops there.
    #[must_use]
    pub fn strip_handles(&self, mut ty: TypeId) -> TypeId {
        loop {
            match self.get(ty) {
                ResolvedType::Ref(inner) | ResolvedType::MutRef(inner)
                    if !self.is_boxed_reference_target(*inner) =>
                {
                    ty = *inner;
                }
                ResolvedType::Newtype { .. } => ty = self.representation_head(ty),
                _ => return ty,
            }
        }
    }

    /// The type a cell `cell` names its object by: `cell` with every layer
    /// immutable, so a `&X` and a `&mut X` name one cell at each depth, as a
    /// reference coerces under an immutable one, while cells of two depths, whose
    /// payloads lower apart, stay apart. No struct, variant or function object
    /// is named by a reference, so none shares it.
    #[must_use]
    pub fn cell_key(&self, cell: TypeId) -> TypeId {
        assert!(self.cell_payload(cell).is_some(), "a cell reference");
        self.immutable_form(cell)
    }

    /// `ty` with every reference layer immutable, interned beside `ty`.
    fn immutable_form(&self, ty: TypeId) -> TypeId {
        match self.get(ty) {
            ResolvedType::Ref(pointee) | ResolvedType::MutRef(pointee) => self
                .find_ref(RefKind::ImmutableReference, self.immutable_form(*pointee))
                .expect("interning a reference interns its immutable form"),
            _ => ty,
        }
    }

    /// The spelling of `ty`'s immutable form, where it is another type.
    fn immutable_spelling(&self, ty: &ResolvedType) -> Option<ResolvedType> {
        match ty {
            ResolvedType::Ref(pointee) | ResolvedType::MutRef(pointee) => {
                let immutable = ResolvedType::Ref(self.immutable_form(*pointee));
                (immutable != *ty).then_some(immutable)
            }
            _ => None,
        }
    }

    /// The reference of `kind` to `pointee`, if the table holds it. It holds
    /// `&pointee` for every `&mut pointee`.
    #[must_use]
    pub fn find_ref(&self, kind: RefKind, pointee: TypeId) -> Option<TypeId> {
        let spelling = match kind {
            RefKind::ImmutableReference => ResolvedType::Ref(pointee),
            RefKind::Mut => ResolvedType::MutRef(pointee),
        };
        self.intern_map.get(&spelling).copied()
    }

    /// The `fn mut` type of the `fn` type `ty`, if the table holds it.
    #[must_use]
    pub fn find_fn_mut_of(&self, ty: TypeId) -> Option<TypeId> {
        let ResolvedType::Function {
            is_mut: false,
            params,
            return_type,
            effects,
        } = self.get(ty)
        else {
            return None;
        };
        let spelling = ResolvedType::Function {
            is_mut: true,
            params: params.clone(),
            return_type: *return_type,
            effects: effects.clone(),
        };
        self.intern_map.get(&spelling).copied()
    }

    /// The heap object a value of `ty` is, or reaches first through its
    /// references: the key an access to one of its fields is made under.
    #[must_use]
    pub fn heap_object_key(&self, ty: TypeId) -> Option<TypeId> {
        let ty = self.strip_handles(ty);
        match self.get(ty) {
            ResolvedType::Ref(_) | ResolvedType::MutRef(_) => Some(self.cell_key(ty)),
            ResolvedType::Struct { .. }
            | ResolvedType::BuiltinArray(_)
            | ResolvedType::Variant { .. }
            | ResolvedType::Function { .. }
            | ResolvedType::Tuple(_) => Some(ty),
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => None,
            ResolvedType::Newtype { .. } => unreachable!("strip_handles removes every newtype"),
            ResolvedType::Shared(_) => unreachable!("erasure makes every cell a `MutRef`"),
            ResolvedType::InferVar(var) | ResolvedType::PackVar { var, .. } => {
                panic!("{var} reached heap-effect analysis")
            }
        }
    }

    /// Whether two projections' trait arguments name one instantiation of the
    /// trait. A side reached by a bare bound, `None`, names none other.
    fn trait_args_agree(a: Option<&[TypeId]>, b: Option<&[TypeId]>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }

    /// True when `id` resolves to the never type `!`, through any newtype. An
    /// expression of this type diverges and never yields a value.
    pub fn is_never(&self, id: TypeId) -> bool {
        matches!(self.get(self.representation_head(id)), ResolvedType::Never)
    }

    /// Iterate over all live types in the type table. Erased slots (`None`,
    /// produced by [`Self::retain`]) are skipped.
    pub fn all_types(&self) -> impl Iterator<Item = (TypeId, &ResolvedType)> {
        self.types.iter()
    }

    /// The primitive `id` bottoms out in, through any newtype chain.
    pub fn primitive_head(&self, id: TypeId) -> Option<PrimitiveType> {
        match self.get(self.representation_head(id)) {
            ResolvedType::Primitive(p) => Some(*p),
            _ => None,
        }
    }

    /// Whether `id` resolves to exactly `want`, through any newtype chain.
    pub fn is_primitive(&self, id: TypeId, want: PrimitiveType) -> bool {
        self.primitive_head(id) == Some(want)
    }

    /// Whether `id` is one of the scalar integers. `i128` / `u128` answer
    /// `false`: no Wasm integer instruction takes them.
    pub fn is_integer(&self, id: TypeId) -> bool {
        matches!(
            self.primitive_head(id),
            Some(
                PrimitiveType::I8
                    | PrimitiveType::I16
                    | PrimitiveType::I32
                    | PrimitiveType::I64
                    | PrimitiveType::U8
                    | PrimitiveType::U16
                    | PrimitiveType::U32
                    | PrimitiveType::U64
            )
        )
    }

    pub fn is_float(&self, id: TypeId) -> bool {
        matches!(
            self.primitive_head(id),
            Some(PrimitiveType::F32 | PrimitiveType::F64)
        )
    }

    pub fn is_half(&self, id: TypeId) -> bool {
        self.primitive_head(id).is_some_and(PrimitiveType::is_half)
    }

    pub fn is_numeric(&self, id: TypeId) -> bool {
        self.is_integer(id) || self.is_float(id)
    }

    /// Every type the IR may hold: from erasure on, only the ids that are their
    /// own erasure, since the IR holds no other.
    pub fn iter_type_ids(&self) -> impl Iterator<Item = TypeId> + '_ {
        self.types
            .ids()
            .filter(|&id| !self.erased || self.erasures.get(id) == Some(&id))
    }

    pub fn mark_unrestricted_resource(&mut self, def: DefId, classes: Option<HandleClasses>) {
        self.unrestricted_resources.insert(def, classes);
    }

    /// Whether `def` declares an unrestricted resource, which no affine check
    /// and no cleanup pass owns.
    #[must_use]
    pub fn is_unrestricted_resource(&self, def: DefId) -> bool {
        self.unrestricted_resources.contains_key(&def)
    }

    pub fn mark_hostless_resource(&mut self, def: DefId, droppable: Droppable) {
        self.hostless_resources.insert(def, droppable);
    }

    /// Whether `def` declares a resource no host implements
    /// ([`ast::ResourceDecl::has_host`]): the program's own, so a guest value
    /// backs every handle.
    #[must_use]
    pub fn is_hostless_resource(&self, def: DefId) -> bool {
        self.hostless_resources.contains_key(&def)
    }

    /// Whether `def` declares a resource no host implements and no `drop`
    /// operation, so nothing releases a handle of it.
    #[must_use]
    pub fn is_undroppable_hostless_resource(&self, def: DefId) -> bool {
        self.hostless_resources.get(&def) == Some(&Droppable::No)
    }

    pub fn mark_affine_decl(&mut self, def: DefId) {
        self.affine_decls.insert(def);
    }

    /// Whether `def` is a struct or variant declared `affine`: move-only in
    /// every instantiation, whatever its fields hold.
    #[must_use]
    pub fn is_affine_decl(&self, def: DefId) -> bool {
        self.affine_decls.contains(&def)
    }

    /// The classes an unrestricted resource's handles carry, where it declares them.
    #[must_use]
    pub fn handle_classes(&self, def: DefId) -> Option<HandleClasses> {
        self.unrestricted_resources.get(&def).copied().flatten()
    }

    /// The classes a narrowing to the resource `target` tests.
    #[must_use]
    pub fn narrowing_classes(&self, target: TypeId) -> Option<HandleClasses> {
        let ResolvedType::Resource { def, .. } = self.get(target) else {
            unreachable!("only a resource is narrowed to");
        };
        self.handle_classes(*def)
    }

    /// Each class a handle typed `def` can carry, with the resource whose own
    /// class it is: `def` and what extends it. The rest of its tree is left
    /// out, or every resource of a tree would list the whole tree.
    pub fn handle_class_owners(&self, def: DefId) -> impl Iterator<Item = (u16, DefId)> {
        self.unrestricted_resources
            .iter()
            .filter_map(move |(&member, classes)| {
                let lo = classes.as_ref()?.lo;
                self.is_resource_subtype(member, def)
                    .then_some((lo, member))
            })
    }

    /// Whether `ty` is an affine resource, which the guest holds as a GC object
    /// boxing its `i32` handle, or the guest value backing it where no host
    /// implements the resource.
    #[must_use]
    pub fn is_resource_object(&self, ty: TypeId) -> bool {
        self.resource_def_of(ty)
            .is_some_and(|def| !self.is_unrestricted_resource(def))
    }

    /// Whether `ty` is an extern handle: one `externref`, the host's object or
    /// a guest value's backing struct.
    #[must_use]
    pub fn is_extern_handle(&self, ty: TypeId) -> bool {
        self.resource_def_of(ty)
            .is_some_and(|def| self.is_unrestricted_resource(def))
    }

    /// Whether `ty` is a resource no host implements, every handle of which a
    /// guest value backs.
    #[must_use]
    pub fn is_hostless_resource_type(&self, ty: TypeId) -> bool {
        self.resource_def_of(ty)
            .is_some_and(|def| self.is_hostless_resource(def))
    }

    /// Whether a value of `ty` is an `externref`: an extern handle, or a
    /// variant of two cases, one holding nothing and one holding a handle,
    /// which is the handle or the null. `Option` of a handle is one.
    #[must_use]
    pub fn is_externref(&self, ty: TypeId) -> bool {
        let head = self.representation_head(ty);
        let ResolvedType::Variant { def, type_args } = self.get(head) else {
            return self.is_extern_handle(head);
        };
        let Some(payloads) = self.variant_instance_payloads(*def, type_args) else {
            return false;
        };
        let [a, b] = payloads[..] else {
            return false;
        };
        let holds_handle = |ty| self.is_extern_handle(self.representation_head(ty));
        (a == Self::UNIT && holds_handle(b)) || (b == Self::UNIT && holds_handle(a))
    }

    /// Record `child extends parent`, already validated by the caller.
    pub fn set_resource_parent(&mut self, child: DefId, parent: DefId) {
        assert_ne!(child, parent, "a resource cannot extend itself");
        assert!(
            !self.is_resource_subtype(parent, child),
            "a resource inheritance cycle would make every chain walk unbounded"
        );
        self.resource_parents.insert(child, parent);
    }

    #[must_use]
    pub fn resource_parent(&self, def: DefId) -> Option<DefId> {
        self.resource_parents.get(&def).copied()
    }

    /// The ancestor two branches agree on when one resource extends the other,
    /// under the shared reference they were written with. `&mut` is invariant.
    /// The answer is always one of `a` and `b`, so nothing new is interned.
    #[must_use]
    pub fn resource_join(&self, a: TypeId, b: TypeId) -> Option<TypeId> {
        if let (ResolvedType::Ref(a_inner), ResolvedType::Ref(b_inner)) = (self.get(a), self.get(b))
        {
            let (a_inner, b_inner) = (*a_inner, *b_inner);
            let joined = self.resource_join(a_inner, b_inner)?;
            return Some(if joined == a_inner { a } else { b });
        }
        let (Some(a_def), Some(b_def)) = (self.plain_resource_def(a), self.plain_resource_def(b))
        else {
            return None;
        };
        if self.is_resource_subtype(a_def, b_def) {
            return Some(b);
        }
        self.is_resource_subtype(b_def, a_def).then_some(a)
    }

    /// The type two branches agree on: [`Self::resource_join`]'s, or for two
    /// function types taking the same parameters and returning the same type,
    /// one each converts to. A return is invariant, so a join there names a
    /// type neither branch converts to. The join is `fn mut` where either is,
    /// and has a row covering both: their union where both are solved, an
    /// effect parameter being one effect, else a fresh variable, which the
    /// effect check solves from the rows the caller records flowing into it.
    pub fn branch_join(&mut self, a: TypeId, b: TypeId) -> Option<TypeId> {
        if a == b {
            return Some(a);
        }
        if let Some(joined) = self.resource_join(a, b) {
            return Some(joined);
        }
        let (
            ResolvedType::Function {
                is_mut: a_mut,
                params: a_params,
                return_type: a_return,
                effects: a_row,
            },
            ResolvedType::Function {
                is_mut: b_mut,
                params: b_params,
                return_type: b_return,
                effects: b_row,
            },
        ) = (self.get(a).clone(), self.get(b).clone())
        else {
            return None;
        };
        if a_params != b_params || a_return != b_return {
            return None;
        }
        let (a_row, b_row) = (self.read_effect_row(&a_row), self.read_effect_row(&b_row));
        let row = if a_row == b_row {
            a_row
        } else if a_row.iter().chain(&b_row).any(EffectRef::is_var) {
            vec![self.mint_effect_var()]
        } else {
            let mut union = a_row;
            for effect in b_row {
                if !union.contains(&effect) {
                    union.push(effect);
                }
            }
            canonicalize_row(&mut union);
            union
        };
        Some(self.make_function_with_mut(a_mut || b_mut, a_params, a_return, row))
    }

    /// The resource `ty` is a handle to, where it takes no type arguments:
    /// only such a resource extends another.
    #[must_use]
    pub fn plain_resource_def(&self, ty: TypeId) -> Option<DefId> {
        match self.get(ty) {
            ResolvedType::Resource { def, type_args } if type_args.is_empty() => Some(*def),
            _ => None,
        }
    }

    /// `def` and every resource it extends, nearest first.
    pub fn resource_chain(&self, def: DefId) -> impl Iterator<Item = DefId> {
        std::iter::successors(Some(def), |&current| self.resource_parent(current))
    }

    /// Whether `sub` is `sup` or extends it, directly or transitively.
    #[must_use]
    pub fn is_resource_subtype(&self, sub: DefId, sup: DefId) -> bool {
        self.resource_chain(sub).any(|current| current == sup)
    }

    /// Whether only the host can tell a `value` is a `target`: `target` is a
    /// resource strictly extending `value`'s, which makes both unrestricted.
    #[must_use]
    pub fn is_resource_narrowing(&self, value: TypeId, target: TypeId) -> bool {
        let (Some(value), Some(target)) = (
            self.plain_resource_def(value),
            self.plain_resource_def(target),
        ) else {
            return false;
        };
        value != target && self.is_resource_subtype(target, value)
    }

    /// Whether `==` compares `a` and `b` as handles: both extern handles, one
    /// extending the other.
    #[must_use]
    pub fn handles_compare(&self, a: TypeId, b: TypeId) -> bool {
        self.resource_join(self.representation_head(a), self.representation_head(b))
            .is_some_and(|joined| self.is_extern_handle(joined))
    }

    /// Attach the program's declarations, so a nominal type can render its
    /// head once it carries one instead of a spelling.
    pub fn attach_defs(&mut self, defs: std::sync::Arc<DefTable>) {
        // A module-level declaration is entered first and kept: a
        // function-local item shares its module, and a spelling that reaches
        // both means the module-level one everywhere this index is consulted.
        self.decl_index = IndexMap::default();
        self.cm_decl_index = IndexMap::default();
        for def in defs.iter() {
            if !defs.kind(def).is_type() {
                continue;
            }
            let name = defs.name(def).to_string();
            let module = defs.module(def);
            if let Some(key) = cm_module_key(&name, module) {
                self.cm_decl_index.entry(key).or_insert(def);
            }
            self.decl_index.entry((name, module.clone())).or_insert(def);
        }
        self.defs = defs;
    }

    /// Every declaration in the program.
    #[must_use]
    pub fn defs(&self) -> &DefTable {
        &self.defs
    }

    /// The name `def` writes, for a diagnostic or a by-name lookup. A mangle
    /// takes [`Self::decl_mangled_name`].
    #[must_use]
    pub fn decl_name(&self, def: DefId) -> &str {
        self.defs.name(def)
    }

    /// The name `def` mangles to — its declared name, with a function-local
    /// declaration's disambiguator applied.
    ///
    /// [`Self::decl_name`] is the *declared* name, which is what an `impl`
    /// header spells and what a by-name declaration lookup keys on. This is
    /// the *mangled* one, which is what a mangle embeds and what every
    /// name-keyed downstream registry stores. They differ for exactly one kind
    /// of declaration: two sibling functions may each declare a `struct
    /// Point`, and a registry keyed on the declared name would hold one entry
    /// for two types.
    #[must_use]
    pub fn decl_mangled_name(&self, def: DefId) -> String {
        let name = self.defs.name(def);
        if self.defs.is_function_local(def) {
            return mangle_local_item_name(name, self.defs.ast_id(def));
        }
        name.to_string()
    }

    /// The module that declares `def`.
    #[must_use]
    pub fn def_module(&self, def: DefId) -> &ModuleSource {
        self.defs.module(def)
    }

    /// Intern an anonymous struct's shape. The fields are the identity, so two
    /// literals writing the same shape in the same module reach one id.
    pub fn intern_anon_struct(
        &mut self,
        module_source: ModuleSource,
        fields: Vec<(String, TypeId)>,
    ) -> AnonStructId {
        self.intern_shape(module_source, AnonShape::Fields(fields))
    }

    /// A struct the compiler mints under a name it assigns — a closure
    /// environment, which names no declaration but is not identified by its
    /// captures either.
    pub fn intern_synthetic_struct(
        &mut self,
        module_source: ModuleSource,
        name: String,
    ) -> AnonStructId {
        self.intern_shape(module_source, AnonShape::Synthetic(name))
    }

    /// Intern a tagged template literal's shape. The shape is the identity, so
    /// two sites writing one template in one module reach one id.
    pub fn intern_template_shape(
        &mut self,
        module_source: ModuleSource,
        shape: TemplateShape,
    ) -> AnonStructId {
        self.intern_shape(module_source, AnonShape::Template(shape))
    }

    /// The template shape behind an anonymous struct, or `None` for a struct
    /// literal's or a synthetic one.
    #[must_use]
    pub fn template_shape(&self, id: AnonStructId) -> Option<&TemplateShape> {
        match &self.anon_structs[id.0 as usize].shape {
            AnonShape::Template(shape) => Some(shape),
            AnonShape::Fields(_) | AnonShape::Synthetic(_) => None,
        }
    }

    /// The template shape a type denotes, or `None` where it is not one.
    #[must_use]
    pub fn template_shape_of_type(&self, id: TypeId) -> Option<&TemplateShape> {
        match self.get(id) {
            ResolvedType::Struct {
                def: StructDef::Anon(shape),
                ..
            } => self.template_shape(*shape),
            _ => None,
        }
    }

    /// The field type holding a hole of type `ty`: the handle where a
    /// reference is one, the value where a reference would be a box — a
    /// scalar copy is free and a box is an allocation (WEP 2026-01-10).
    pub fn hole_field_type(&mut self, ty: TypeId) -> TypeId {
        if self.hole_held_by_ref(ty) {
            self.make_ref(ty)
        } else {
            ty
        }
    }

    /// Whether [`Self::hole_field_type`] holds a hole of type `ty` by `&`.
    #[must_use]
    pub fn hole_held_by_ref(&self, ty: TypeId) -> bool {
        !self.is_boxed_reference_target(ty)
    }

    /// Whether `ty` is an instance of the compiler struct `item`.
    #[must_use]
    pub fn is_compiler_struct_instance(&self, ty: TypeId, item: CompilerItem) -> bool {
        match self.get(ty) {
            ResolvedType::Struct { def, type_args } => {
                !type_args.is_empty() && self.is_compiler_struct(*def, item)
            }
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Ref(_)
            | ResolvedType::MutRef(_)
            | ResolvedType::Shared(_)
            | ResolvedType::Enum { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Function { .. }
            | ResolvedType::Tuple(_)
            | ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::BuiltinArray(_)
            | ResolvedType::Newtype { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => false,
        }
    }

    /// Whether `&T` / `&mut T` points at a cell holding `T` rather than at
    /// `T`'s own GC object (WEP 2026-06-13, Reference Representation). Every
    /// consumer deciding by representation reads this one predicate.
    #[must_use]
    pub fn is_boxed_reference_target(&self, ty: TypeId) -> bool {
        match self.get(self.representation_head(ty)) {
            ResolvedType::Primitive(_)
            | ResolvedType::Enum { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Function { .. } => true,
            // A reference to nothing holds nothing, so it stays stackless.
            ResolvedType::Ref(_) | ResolvedType::MutRef(_) => !self.is_stackless(ty),
            // Erasure makes a cell the `&mut` of what it holds.
            ResolvedType::Shared(held) => !self.is_stackless(*held),
            // An extern handle is an `externref`, which holds no place to
            // write. An affine resource is its own box.
            ResolvedType::Resource { .. } => self.is_extern_handle(self.representation_head(ty)),
            _ => false,
        }
    }

    /// Whether a value of `ty` is replaced on assignment, or may be once a type
    /// parameter is instantiated: what a scoped `&mut` holds for its scope and
    /// stores back.
    pub fn may_replace_on_assign(&self, ty: TypeId) -> bool {
        self.is_boxed_reference_target(ty) || matches!(self.get(ty), ResolvedType::TypeParam { .. })
    }

    /// Whether a reference of `ref_type` is a copy of its referent rather than
    /// its place: a `&` of a type replaced on assignment that is not affine.
    pub fn ref_is_copy(&self, ref_type: TypeId) -> bool {
        let ResolvedType::Ref(referent) = *self.get(ref_type) else {
            return false;
        };
        self.is_boxed_reference_target(referent)
            && !self.is_mut_ref(referent)
            && !self.holds_affine_resource(referent)
    }

    /// Whether a value of `ty` is mutated in place through a reference to it, so
    /// a reference to it is its own GC handle: a `struct` (`String` among them),
    /// a `List` or a tuple. Assigning such a place writes into its storage
    /// wherever a reference to it may be read (WEP 2026-10-13). `i128` / `u128`
    /// are struct-backed but immutable, so their storage may be shared and is
    /// never written. A reference names storage rather than holding a value.
    pub fn is_in_place_aggregate(&self, ty: TypeId) -> bool {
        if self.is_reference(ty) {
            return false;
        }
        match self.get(ty) {
            ResolvedType::Struct { .. } => !self.is_wide_int(ty),
            _ => self.list_element(ty).is_some() || self.as_tuple(ty).is_some(),
        }
    }

    /// Intern a shape a literal writes.
    fn intern_shape(&mut self, module_source: ModuleSource, shape: AnonShape) -> AnonStructId {
        let id = self.intern_shape_entry(module_source, shape);
        self.anon_structs[id.0 as usize].written = true;
        id
    }

    fn intern_shape_entry(
        &mut self,
        module_source: ModuleSource,
        shape: AnonShape,
    ) -> AnonStructId {
        let key = (module_source, shape);
        if let Some(&id) = self.anon_struct_index.get(&key) {
            return id;
        }
        let id = AnonStructId(u32::try_from(self.anon_structs.len()).expect("anon struct space"));
        let mut mangle = self.render_shape(&key.1, &|tt, ty| tt.mangle_type_arg_solved(ty));
        // A template shape renders as a hash of its text, so two shapes can
        // collide; the mangle is the whole identity of a shape, and sharing
        // one would give both the other's bridges. Widen the loser instead.
        while !self
            .anon_struct_mangles
            .insert((key.0.clone(), mangle.clone()))
        {
            mangle.push('_');
        }
        let open = Self::any_shape_type(&key.1, &mut |ty| self.mentions_rigid_param(ty));
        self.anon_structs.push(AnonEntry {
            module: key.0.clone(),
            shape: key.1.clone(),
            mangle,
            open,
            written: false,
            substitutions: Vec::new(),
        });
        self.anon_struct_index.insert(key, id);
        id
    }

    /// Record that `substitution` makes `shape`, unless its origin already
    /// reached it: an origin's methods are instantiated at a shape once.
    fn record_shape_substitution(&mut self, shape: AnonStructId, substitution: ShapeSubstitution) {
        let entry = &mut self.anon_structs[shape.0 as usize];
        if entry
            .substitutions
            .iter()
            .any(|s| s.origin == substitution.origin)
        {
            return;
        }
        entry.substitutions.push(substitution);
        self.shape_substitution_log
            .push((shape, entry.substitutions.len() - 1));
    }

    /// The substitution recorded at `index` among those making `shape`.
    #[must_use]
    pub fn shape_substitution(&self, shape: AnonStructId, index: usize) -> &ShapeSubstitution {
        &self.anon_structs[shape.0 as usize].substitutions[index]
    }

    /// Whether a literal wrote shape `id`, rather than only a substitution.
    #[must_use]
    pub fn anon_struct_is_written(&self, id: AnonStructId) -> bool {
        self.anon_structs[id.0 as usize].written
    }

    /// The substitutions into a closed shape recorded at log index `from` or
    /// later, as the shape and the substitution's index among its own, and the
    /// index the log ends at, to ask from next time.
    #[must_use]
    pub fn closed_shape_substitutions_since(
        &self,
        from: usize,
    ) -> (Vec<(AnonStructId, usize)>, usize) {
        let log = &self.shape_substitution_log[from..];
        let closed = log
            .iter()
            .copied()
            .filter(|&(shape, _)| !self.anon_shape_is_open(shape))
            .collect();
        (closed, self.shape_substitution_log.len())
    }

    /// The fields a struct of shape `id` holds: a literal's as written, a
    /// template's one per hole typed by [`Self::hole_field_type`], then each
    /// segment as a `String`, cooked and raw.
    pub fn anon_shape_struct_fields(&mut self, id: AnonStructId) -> Vec<(String, TypeId)> {
        match self.anon_structs[id.0 as usize].shape.clone() {
            AnonShape::Fields(fields) => fields,
            AnonShape::Template(shape) => {
                let string_type = self.make_compiler_struct(CompilerItem::String);
                let holes =
                    shape.holes.iter().enumerate().map(|(k, hole)| {
                        (TemplateShape::field_name(k), self.hole_field_type(hole.ty))
                    });
                let segments = shape
                    .segment_keys()
                    .map(|key| (shape.segment_field(key).0, string_type));
                holes.chain(segments).collect()
            }
            AnonShape::Synthetic(name) => {
                unreachable!("synthetic shape `{name}` carries its fields itself")
            }
        }
    }

    /// Whether shape `id` mentions a type parameter, so that only a
    /// substitution into it reaches a struct codegen can lay out.
    #[must_use]
    pub fn anon_shape_is_open(&self, id: AnonStructId) -> bool {
        self.anon_structs[id.0 as usize].open
    }

    /// Whether `id` mentions a type parameter or pack: what a substitution
    /// answers, unlike an inference variable, which solving answers in place.
    fn mentions_rigid_param(&self, id: TypeId) -> bool {
        match self.get(id) {
            ResolvedType::TypeParam { .. } | ResolvedType::TypePack { .. } => true,
            _ => self.any_constituent(id, &mut |t| self.mentions_rigid_param(t)),
        }
    }

    /// The type parameters shape `id` mentions, by the binder each spells: the
    /// frame its synthesized methods are instantiated in at a substituted shape.
    #[must_use]
    pub fn anon_shape_type_params(&self, id: AnonStructId) -> IndexMap<FqTypeName, TypeParamId> {
        self.anon_shape_params(id)
            .into_iter()
            .map(|(param, ty)| (self.fq_type_name(ty), param))
            .collect()
    }

    /// The type parameters and packs shape `id` mentions.
    fn anon_shape_params(&self, id: AnonStructId) -> TypeArgMap {
        let mut found = IndexMap::default();
        self.any_anon_shape_type(id, &mut |ty| {
            self.collect_type_params(ty, &mut found);
            false
        });
        found
    }

    fn collect_type_params(&self, id: TypeId, found: &mut TypeArgMap) {
        match self.substitution_slot(id) {
            Some(slot) => {
                found.insert(slot, id);
            }
            None => {
                self.any_constituent(id, &mut |t| {
                    self.collect_type_params(t, found);
                    false
                });
            }
        }
    }

    /// Whether `f` holds of a type shape `id` is built over.
    fn any_anon_shape_type(&self, id: AnonStructId, f: &mut dyn FnMut(TypeId) -> bool) -> bool {
        Self::any_shape_type(&self.anon_structs[id.0 as usize].shape, f)
    }

    /// Whether `f` holds of a type `shape` is built over.
    fn any_shape_type(shape: &AnonShape, f: &mut dyn FnMut(TypeId) -> bool) -> bool {
        match shape {
            AnonShape::Fields(fields) => fields.iter().any(|&(_, ty)| f(ty)),
            AnonShape::Template(shape) => shape.holes.iter().any(|hole| f(hole.ty)),
            AnonShape::Synthetic(_) => false,
        }
    }

    /// `type_id`, a struct of shape `id`, with `leaves` substituted into the
    /// shape's types. A shape's identity is its types, so the result is the
    /// struct of the substituted shape (WEP 2026-01-10, open shapes).
    fn subst_anon_shape(
        &mut self,
        type_id: TypeId,
        id: AnonStructId,
        leaves: &Leaves<'_>,
    ) -> TypeId {
        // A row erased or an effect parameter answered changes no layout, and
        // re-interning a closed shape over one would part a value from its type.
        if !self.anon_shape_is_open(id) {
            return type_id;
        }
        let entry = &self.anon_structs[id.0 as usize];
        let module = entry.module.clone();
        let shape = match entry.shape.clone() {
            AnonShape::Synthetic(name) => unreachable!("synthetic shape `{name}` is never open"),
            AnonShape::Fields(fields) => AnonShape::Fields(
                fields
                    .into_iter()
                    .map(|(name, ty)| (name, self.subst_rec(ty, leaves)))
                    .collect(),
            ),
            AnonShape::Template(shape) => AnonShape::Template(TemplateShape {
                holes: shape
                    .holes
                    .into_iter()
                    .map(|hole| TemplateHole {
                        ty: self.subst_rec(hole.ty, leaves),
                        ..hole
                    })
                    .collect(),
                ..shape
            }),
        };
        if shape == self.anon_structs[id.0 as usize].shape {
            return type_id;
        }
        // Each origin of this shape reaches the result, its parameters mapped
        // to what this substitution makes of their answers here. A literal
        // makes the shape its own origin, every parameter answering itself.
        let entry = &self.anon_structs[id.0 as usize];
        let mut origins = entry.substitutions.clone();
        if entry.written {
            origins.push(ShapeSubstitution {
                origin: id,
                params: self.anon_shape_params(id),
            });
        }
        assert!(
            !origins.is_empty(),
            "an open shape is written or substituted"
        );
        let substituted = self.intern_shape_entry(module, shape);
        for earlier in origins {
            let params = earlier
                .params
                .into_iter()
                .map(|(slot, ty)| (slot, self.subst_rec(ty, leaves)))
                .collect();
            self.record_shape_substitution(
                substituted,
                ShapeSubstitution {
                    origin: earlier.origin,
                    params,
                },
            );
        }
        self.make_struct(StructDef::Anon(substituted))
    }

    /// The fields of an anonymous struct shape; empty for a synthetic one.
    #[must_use]
    pub fn anon_struct_fields(&self, id: AnonStructId) -> &[(String, TypeId)] {
        match &self.anon_structs[id.0 as usize].shape {
            AnonShape::Fields(fields) => fields,
            AnonShape::Synthetic(_) | AnonShape::Template(_) => &[],
        }
    }

    /// Whether the shape is one the compiler minted under a name: no literal
    /// wrote it and no field walk reads it.
    #[must_use]
    pub fn anon_struct_is_synthetic(&self, id: AnonStructId) -> bool {
        matches!(
            self.anon_structs[id.0 as usize].shape,
            AnonShape::Synthetic(_)
        )
    }

    /// The module the shape was written in.
    #[must_use]
    pub fn anon_struct_module(&self, id: AnonStructId) -> &ModuleSource {
        &self.anon_structs[id.0 as usize].module
    }

    /// The spelling an anonymous struct shows a reader — `{ x: i32, y: i32 }`
    /// as a literal writes it, or a template's text. The declaration namespace;
    /// [`Self::anon_struct_mangle`] is what a key is built from.
    #[must_use]
    pub fn anon_struct_name(&self, id: AnonStructId) -> String {
        self.render_anon_struct(id, &|t| self.name(t))
    }

    /// [`Self::anon_struct_name`] with each field or hole type spelled by
    /// `field_type`, so a qualified rendering stays qualified inside the shape.
    fn render_anon_struct(
        &self,
        id: AnonStructId,
        field_type: &dyn Fn(TypeId) -> String,
    ) -> String {
        match &self.anon_structs[id.0 as usize].shape {
            AnonShape::Template(shape) => self.template_shape_name(shape, field_type),
            AnonShape::Fields(fields) if fields.is_empty() => "{}".to_string(),
            AnonShape::Fields(fields) => {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(n, ty)| format!("{n}: {}", field_type(*ty)))
                    .collect();
                format!("{{ {} }}", parts.join(", "))
            }
            AnonShape::Synthetic(name) => name.clone(),
        }
    }

    /// A template shape as its holes, each spelled as its type and specifier,
    /// cut to [`TEMPLATE_NAME_MAX_CHARS`] characters.
    fn template_shape_name(
        &self,
        shape: &TemplateShape,
        hole_type: &dyn Fn(TypeId) -> String,
    ) -> String {
        let mut name = shape.quote.open(Delimiter::Backtick);
        let mut room = TEMPLATE_NAME_MAX_CHARS;
        let mut push = |text: &str| {
            for c in text.chars() {
                let shown: String = if c.is_control() {
                    c.escape_default().collect()
                } else {
                    c.into()
                };
                let width = shown.chars().count();
                if width > room {
                    return false;
                }
                room -= width;
                name.push_str(&shown);
            }
            true
        };
        let complete = shape.holes.iter().all(|hole| {
            let spec = hole
                .spec
                .as_ref()
                .map_or(String::new(), |s| format!(":{s}"));
            push(&format!("${{{}{spec}}}", hole_type(hole.ty)))
        });
        if !complete {
            name.push_str("...");
        }
        name.push_str(&shape.quote.close(Delimiter::Backtick));
        name
    }

    /// [`Self::anon_struct_name`] in the mangled namespace: every field type is
    /// module-qualified. A shape has no declaration, so its rendering *is* its
    /// identity, and an unqualified one collapses two shapes onto one helper.
    /// Fixed when the shape is interned (see [`AnonEntry`]).
    #[must_use]
    pub fn anon_struct_mangle(&self, id: AnonStructId) -> String {
        self.anon_structs[id.0 as usize].mangle.clone()
    }

    fn render_shape(
        &self,
        shape: &AnonShape,
        field_type: &dyn Fn(&Self, TypeId) -> String,
    ) -> String {
        fn digest_len(h: &mut sha2::Sha256, n: usize) {
            h.update((n as u64).to_le_bytes());
        }
        fn digest_str(h: &mut sha2::Sha256, s: &str) {
            digest_len(h, s.len());
            h.update(s.as_bytes());
        }

        match shape {
            AnonShape::Synthetic(name) => name.clone(),
            AnonShape::Fields(fields) => {
                let parts: Vec<String> = fields
                    .iter()
                    .map(|(n, ty)| format!("{n}:{}", field_type(self, *ty)))
                    .collect();
                anonymous_struct_name(&parts)
            }
            // A specifier is arbitrary text, so the name is a digest of the
            // shape, its hole types rendered through `field_type`. It names a
            // compiled artifact, so no Rust release may move it, and every
            // piece goes in length-prefixed so no two shapes encode alike.
            AnonShape::Template(shape) => {
                let mut h = sha2::Sha256::new();
                digest_len(&mut h, shape.holes.len());
                for hole in &shape.holes {
                    digest_str(&mut h, &field_type(self, hole.ty));
                    match &hole.spec {
                        Some(spec) => {
                            h.update([1u8]);
                            digest_str(&mut h, spec);
                        }
                        None => h.update([0u8]),
                    }
                }
                // Only a raw shape adds its delimiters, so a cooked shape's
                // name stays the one compiled artifacts already carry.
                if let Quote::Raw { hashes } = shape.quote {
                    h.update([1u8]);
                    digest_len(&mut h, hashes);
                }
                template_shape_name(&h.finalize().into())
            }
        }
    }

    /// The name a struct head mangles to: the declaration's, or the shape's.
    #[must_use]
    pub fn struct_head_mangled_name(&self, head: StructDef) -> String {
        match head {
            StructDef::Decl(def) => self.decl_mangled_name(def),
            StructDef::Anon(id) => self.anon_struct_mangle(id),
        }
    }

    /// Whether `id` is stored as `i128` or `u128`, newtypes of them included.
    #[must_use]
    pub fn is_wide_int(&self, id: TypeId) -> bool {
        self.wide_int_item(id).is_some()
    }

    /// A struct head as a mangled name embeds it: the declaration when it names
    /// one, the interned shape otherwise.
    #[must_use]
    pub fn fq_struct_head(&self, head: StructDef) -> FqTypeName {
        match head {
            StructDef::Decl(def) => FqTypeName::declared(&self.defs, def),
            StructDef::Anon(id) => {
                FqTypeName::shape(self.anon_struct_module(id), &self.anon_struct_mangle(id))
            }
        }
    }

    /// The head as source spells it: the declared name, with no storage
    /// disambiguator. [`Self::struct_head_mangled_name`]'s counterpart in the
    /// declaration namespace — what a diagnostic shows, never a lookup key.
    #[must_use]
    pub fn struct_head_decl_name(&self, head: StructDef) -> String {
        match head {
            StructDef::Decl(def) => self.decl_name(def).to_string(),
            StructDef::Anon(id) => self.anon_struct_name(id),
        }
    }

    /// What `Reflect::decl_name()` answers for a struct: its declaration's name.
    /// A struct literal's anonymous struct names no declaration, so it answers
    /// `""`, and its `Inspect` writes `{ x: 1 }` as the literal does.
    #[must_use]
    pub fn struct_reflect_name(&self, head: StructDef) -> String {
        match head {
            StructDef::Anon(id)
                if matches!(self.anon_structs[id.0 as usize].shape, AnonShape::Fields(_)) =>
            {
                String::new()
            }
            StructDef::Decl(_) | StructDef::Anon(_) => self.struct_head_decl_name(head),
        }
    }

    /// The module a struct head belongs to.
    #[must_use]
    pub fn struct_head_module(&self, head: StructDef) -> &ModuleSource {
        match head {
            StructDef::Decl(def) => self.def_module(def),
            StructDef::Anon(id) => self.anon_struct_module(id),
        }
    }

    /// The declaration a compiler item names.
    ///
    /// The registry records the declaring node for every kind that names a
    /// type of its own, so this answers at any point in the pipeline and for
    /// any stdlib type the compiler knows — no site has to spell one.
    #[must_use]
    pub fn compiler_item_def(&self, item: CompilerItem) -> Option<DefId> {
        self.compiler_items
            .decl(item)
            .and_then(|ast| self.defs.of_ast_id(ast))
    }

    /// Whether `def` is the declaration `item` names.
    #[must_use]
    pub fn is_compiler_item(&self, def: DefId, item: CompilerItem) -> bool {
        self.compiler_item_def(item) == Some(def)
    }

    /// The resource `ty` itself is a handle to, generic or not.
    #[must_use]
    pub fn resource_def_of(&self, ty: TypeId) -> Option<DefId> {
        self.resource_def_in(self.get(ty))
    }

    #[must_use]
    pub fn resource_def_in(&self, resolved: &ResolvedType) -> Option<DefId> {
        match resolved {
            ResolvedType::Resource { def, .. } => Some(*def),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_resource_type(&self, ty: TypeId) -> bool {
        self.resource_def_of(ty).is_some()
    }

    /// Whether `def` declares one end of a stream or a future, which the
    /// Canonical ABI releases by its own drop rather than a resource's.
    #[must_use]
    pub fn is_stream_or_future_end(&self, def: DefId) -> bool {
        [
            CompilerItem::Stream,
            CompilerItem::StreamWritable,
            CompilerItem::Future,
            CompilerItem::FutureWritable,
        ]
        .into_iter()
        .any(|item| self.is_compiler_item(def, item))
    }

    /// Whether `head` is the struct `item` names.
    #[must_use]
    pub fn is_compiler_struct(&self, head: StructDef, item: CompilerItem) -> bool {
        head.decl()
            .is_some_and(|def| self.is_compiler_item(def, item))
    }

    /// Like [`Self::compiler_item_def`], but ICEs rather than answering `None`
    /// — for the items the compiler requires to be registered.
    #[must_use]
    pub fn require_compiler_item_def(&self, item: CompilerItem) -> DefId {
        self.compiler_item_def(item)
            .unwrap_or_else(|| panic!("compiler item `{item}` names no declaration"))
    }

    /// The declaration a nominal type was written from, if it names one.
    ///
    /// This is identity: compare these, never the names below.
    #[must_use]
    pub fn nominal_def(&self, id: TypeId) -> Option<DefId> {
        match self.get(id) {
            ResolvedType::Struct { def, .. } => def.decl(),
            ResolvedType::Enum { def }
            | ResolvedType::Variant { def, .. }
            | ResolvedType::Resource { def, .. }
            | ResolvedType::Flags { def }
            | ResolvedType::Newtype { def, .. } => Some(*def),
            ResolvedType::Tuple(_) => Some(self.tuple_def()),
            _ => None,
        }
    }

    /// The declaration of the tuple family, which every tuple's methods are
    /// declared on.
    fn tuple_def(&self) -> DefId {
        self.require_compiler_item_def(CompilerItem::Tuple)
    }

    /// The module a type's own trait impls live in: a nominal type's, or the
    /// built-in module of a primitive, `()`, `!` or an array.
    #[must_use]
    pub fn impl_home(&self, id: TypeId) -> Option<ModuleSource> {
        match self.get(id) {
            ResolvedType::Primitive(prim) => Some(ModuleSource::of_primitive(*prim)),
            ResolvedType::Unit | ResolvedType::Never => Some(ModuleSource::primitive()),
            ResolvedType::BuiltinArray(_) => Some(ModuleSource::array()),
            ResolvedType::Shared(_) => Some(
                self.compiler_items
                    .require(CompilerItem::Shared)
                    .module_source()
                    .clone(),
            ),
            ResolvedType::Struct { .. }
            | ResolvedType::Enum { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Newtype { .. }
            | ResolvedType::Tuple(_) => self.nominal_head(id).map(|(_, module)| module),
            ResolvedType::Ref(_)
            | ResolvedType::MutRef(_)
            | ResolvedType::Function { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocParam(_)
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => None,
        }
    }

    /// What a nominal type's head renders to — for a diagnostic, a mangle, or
    /// a consumer still keyed on the pair. A rendering out of an identity, and
    /// never a way back to one.
    #[must_use]
    pub fn nominal_head(&self, id: TypeId) -> Option<(String, ModuleSource)> {
        match self.get(id) {
            ResolvedType::Struct { def, .. } => Some((
                self.struct_head_mangled_name(*def),
                self.struct_head_module(*def).clone(),
            )),
            ResolvedType::Enum { def }
            | ResolvedType::Variant { def, .. }
            | ResolvedType::Resource { def, .. }
            | ResolvedType::Flags { def }
            | ResolvedType::Newtype { def, .. } => {
                Some((self.decl_mangled_name(*def), self.def_module(*def).clone()))
            }
            ResolvedType::Tuple(_) => {
                let def = self.tuple_def();
                Some((self.decl_mangled_name(def), self.def_module(def).clone()))
            }
            _ => None,
        }
    }

    pub fn register_decl_type(&mut self, key: AstId, type_id: TypeId) {
        self.type_by_symbol.insert(key, type_id);
        self.symbol_by_type.set_growing(type_id, key);
    }

    /// Register a monomorphized `TypeId` as pointing at its generic base symbol.
    ///
    /// Monomorphized types do not have their own `AstId` — they are synthesized
    /// from a generic declaration. Registering `(mono_type_id -> base_key)` on
    /// `symbol_by_type` lets LSP queries walk any decl-backed `TypeId` back to
    /// the declaring AST node. The forward `type_by_symbol` index is NOT
    /// updated: that keeps the base generic's `TypeId` as the canonical entry.
    pub fn register_mono_type(&mut self, base_key: AstId, type_id: TypeId) {
        self.symbol_by_type.set_growing(type_id, base_key);
    }

    /// Canonical `TypeId` for a declared-type [`AstId`](crate::ast::AstId).
    ///
    /// Returns `None` if the symbol is not a decl-backed type, or if the
    /// elaborator has not yet created a `TypeId` for it.
    pub fn type_of_symbol(&self, key: &AstId) -> Option<TypeId> {
        self.type_by_symbol.get(key).copied()
    }

    /// Canonical `TypeId` for a declared-type [`AstId`](crate::ast::AstId).
    /// Prefer this over re-deriving one from `(name, module_source)`: the
    /// `AstId` is a cheap `Copy` key, and it stays unique even where name+module
    /// does not — a local type can share another's name.
    ///
    /// Panics if `collect_types` has not run for this declaration; both that and
    /// a non-decl-backed `AstId` are compiler bugs, not recoverable conditions.
    pub fn type_id_of_decl(&self, key: AstId) -> TypeId {
        self.type_of_symbol(&key).unwrap_or_else(|| {
            panic!(
                "type_id_of_decl: no TypeId registered for {key:?} — \
                 collect_types must run before type resolution queries it"
            )
        })
    }

    /// Walk a decl-backed `TypeId` (including monomorphizations) back to the
    /// declaring [`AstId`](crate::ast::AstId).
    pub fn symbol_of_type(&self, type_id: TypeId) -> Option<&AstId> {
        self.symbol_by_type.get(type_id)
    }

    /// The declaring [`AstId`](crate::ast::AstId) behind `type_id`, whether it
    /// is a plain declaration or an instance.
    ///
    /// `Node<i32>` and `Node<String>` answer with the one `Node` they were
    /// spelled from; a `Node` in another module answers with a different id.
    pub fn decl_of_type(&self, type_id: TypeId) -> Option<AstId> {
        let type_id = self.peel_refs(type_id);
        if let Some(key) = self.symbol_by_type.get(type_id) {
            return Some(*key);
        }
        // `Array<T>` is declared definitionless (`type Array<T>;`), so an
        // instantiation is a `BuiltinArray` that carries no `def` and that
        // `symbol_by_type` does not key. The `array` compiler item names its
        // declaration by identity — a primitive needs no such step because its
        // declaration and its instantiation are the same type.
        match self.get(type_id) {
            ResolvedType::BuiltinArray(_) => return self.compiler_items.decl(CompilerItem::Array),
            ResolvedType::Shared(_) => return self.compiler_items.decl(CompilerItem::Shared),
            _ => {}
        }
        // An instantiation records the declaration it came from, so the
        // answer is read off the type rather than re-derived from a spelling
        // whose base may already have been pruned.
        let (def, _) = self.instance_parts(type_id)?;
        Some(self.defs.ast_id(def))
    }

    /// The declaration a generic instance instantiates, and its arguments: a
    /// tuple's is the tuple family's, and a struct, variant or resource is one
    /// with arguments. A declaration's own type is none.
    #[must_use]
    pub fn instance_parts(&self, id: TypeId) -> Option<(DefId, &[TypeId])> {
        match self.get(id) {
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            }
            | ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args }
                if !type_args.is_empty() =>
            {
                Some((*def, type_args))
            }
            ResolvedType::Tuple(elems) => Some((self.tuple_def(), elems)),
            _ => None,
        }
    }

    /// Whether `decl` is one of the four reflection member handles, whose own
    /// `Members` would mention `StructField<Self, …>` and grow `Self` without
    /// bound (WEP 2026-06-13).
    ///
    /// Matched by declaration, so a user type spelled `StructField` stays
    /// reflectable.
    pub fn is_sealed_reflect_member(&self, decl: AstId) -> bool {
        [
            CompilerItem::ReflectStructField,
            CompilerItem::ReflectVariantCase,
            CompilerItem::ReflectEnumCase,
            CompilerItem::ReflectFlagsBit,
            CompilerItem::ReflectTemplateHole,
        ]
        .into_iter()
        .any(|item| self.compiler_items.decl(item) == Some(decl))
    }

    /// The `TypeId` of `Array<element>`, when the program already has one.
    /// Lookup only: a reader holds the table by shared reference and cannot
    /// mint a type, and an array a constant describes is one the program
    /// declared.
    #[must_use]
    pub fn find_builtin_array(&self, element: TypeId) -> Option<TypeId> {
        self.intern_map
            .get(&ResolvedType::BuiltinArray(element))
            .copied()
    }

    /// Whether `type_id` is the `String` / `List` container the lower phase
    /// writes as `{ repr, used }`. Shape does not identify one: a struct over
    /// an array and an `i32` looks the same and means something else, so the
    /// answer comes from the registered item rather than the field positions.
    ///
    /// By declared name, as everywhere else the compiler asks this — a
    /// monomorphized instance carries the instantiation's module, not the one
    /// the generic was declared in.
    #[must_use]
    pub fn is_seq_container(&self, type_id: TypeId) -> bool {
        self.is_string(type_id) || self.is_list(type_id)
    }

    /// Every type the registries answer each associated type with, and the
    /// trait arguments each answer is filed under, by declaring trait and name.
    fn registered_answers(&self) -> IndexMap<(DefId, String), Vec<TypeId>> {
        let concrete = self
            .assoc_type_resolutions
            .iter()
            .map(|(key, answers)| ((key.trait_decl, key.assoc_name.clone()), answers));
        let generic = self
            .generic_assoc_type_defs
            .iter()
            .map(|(key, answers)| ((key.trait_decl, key.assoc_name.clone()), answers));
        let mut out: IndexMap<(DefId, String), Vec<TypeId>> = IndexMap::default();
        for (key, answers) in concrete.chain(generic) {
            out.entry(key).or_default().extend(answers.types());
        }
        out
    }

    /// Remove all type entries whose `TypeId` is not in `keep`. Erased entries
    /// become `None` holes rather than being renumbered away, so surviving ids
    /// keep their indices, and the intern map and secondary indices are rebuilt.
    /// `get(id)` must not panic for a surviving id, so `keep` is implicitly
    /// closed under what each kept type is built from.
    pub fn retain(&mut self, keep: &IndexSet<TypeId>) {
        // Built where a family's projection first needs it.
        let mut registered: Option<IndexMap<(DefId, String), Vec<TypeId>>> = None;
        let mut effective_keep: IndexSet<TypeId> = keep.clone();
        let mut queue: Vec<TypeId> = keep.iter().copied().collect();
        let keep_id = |set: &mut IndexSet<TypeId>, queue: &mut Vec<TypeId>, id: TypeId| {
            if set.insert(id) {
                queue.push(id);
            }
        };
        // A surviving type spells itself with the ids it is built from, and the
        // reachability walk reaches it through its erased view alone. Whatever
        // reads one back, `contains_type_param` over a `Function`'s params
        // say, needs them to resolve.
        while let Some(id) = queue.pop() {
            let mut components: Vec<TypeId> = Vec::new();
            if let Some(wrapper) = self.slot_box(id) {
                components.push(wrapper);
            }
            if let Some(&erased) = self.erasures.get(id) {
                components.push(erased);
            }
            if let Some(ty) = self.types.get(id) {
                match ty {
                    ResolvedType::Struct {
                        def: StructDef::Anon(shape),
                        ..
                    } => {
                        self.any_anon_shape_type(*shape, &mut |t| {
                            components.push(t);
                            false
                        });
                    }
                    // A declaration's members are answered from what it
                    // registered, which an optimization that drops a field
                    // from the NIR struct leaves as declared.
                    ResolvedType::Struct {
                        def: StructDef::Decl(def),
                        type_args,
                    }
                    | ResolvedType::Variant { def, type_args } => {
                        components.extend(type_args.iter().copied());
                        if let Some(members) = self.declared_members(*def, type_args) {
                            components.extend(members.types);
                        }
                    }
                    ResolvedType::Tuple(type_args) | ResolvedType::Resource { type_args, .. } => {
                        components.extend(type_args.iter().copied());
                    }
                    ResolvedType::Newtype {
                        type_args,
                        base_type,
                        ..
                    } => {
                        components.extend(type_args.iter().copied());
                        components.push(*base_type);
                    }
                    ResolvedType::BuiltinArray(inner) | ResolvedType::Shared(inner) => {
                        components.push(*inner);
                    }
                    ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                        components.push(*inner);
                        components.push(self.immutable_form(id));
                    }
                    ResolvedType::Function {
                        params,
                        return_type,
                        ..
                    } => {
                        components.extend(params.iter().copied());
                        components.push(*return_type);
                    }
                    ResolvedType::TypePack { mapped_elem, .. } => {
                        components.extend(mapped_elem.iter().copied());
                    }
                    ResolvedType::InferVar(_) | ResolvedType::PackVar { .. } => {
                        unreachable!("an inference variable never outlives the body minting it")
                    }
                    ResolvedType::PackElement { pack, .. } => components.push(*pack),
                    ResolvedType::AssocTypeProjection {
                        param_id,
                        args,
                        owning_trait,
                        trait_args,
                        assoc_name,
                        assoc_type_bindings,
                    } => {
                        components.push(*param_id);
                        components.extend(projection_arguments(args, trait_args));
                        components.extend(assoc_type_bindings.iter().map(|(_, t)| *t));
                        // What a substitution will answer a family's
                        // projection with: the binding over the family's own
                        // parameters, which no instantiated type reaches.
                        if !args.is_empty()
                            && let Some(answers) = registered
                                .get_or_insert_with(|| self.registered_answers())
                                .get(&(*owning_trait, assoc_name.clone()))
                        {
                            components.extend(answers.iter().copied());
                        }
                    }
                    ResolvedType::Primitive(_)
                    | ResolvedType::Unit
                    | ResolvedType::Never
                    | ResolvedType::Enum { .. }
                    | ResolvedType::Flags { .. }
                    | ResolvedType::TypeParam { .. }
                    | ResolvedType::AssocParam { .. }
                    | ResolvedType::Unknown
                    | ResolvedType::Error => {}
                }
            }
            for component in components {
                keep_id(&mut effective_keep, &mut queue, component);
            }
        }

        // Punch holes for dropped ids; `TypeId`s are never renumbered, so
        // surviving entries keep their indices.
        self.types.retain(|id, _| effective_keep.contains(&id));
        // Read off the types just pruned, so asked again where needed.
        self.projection_bounds_cache.clear();
        self.slot_boxes
            .retain(|_, wrapper| effective_keep.contains(wrapper));
        self.erasures.retain(|id, _| effective_keep.contains(&id));
        // Retain symbol indices to surviving TypeIds only.
        self.symbol_by_type
            .retain(|id, _| effective_keep.contains(&id));
        self.type_by_symbol
            .retain(|_, id| effective_keep.contains(id));
        // Rebuild intern map from the surviving entries.
        self.intern_map.clear();
        self.newtype_decls.clear();
        for (id, ty) in self.types.iter() {
            self.intern_map.insert(ty.clone(), id);
        }
        let indexed: Vec<(TypeId, ResolvedType)> =
            self.types.iter().map(|(id, ty)| (id, ty.clone())).collect();
        for (id, ty) in indexed {
            self.index_type(id, &ty);
        }
    }

    /// Create a raw GC array type (`Array<T>`)
    pub fn make_builtin_array(&mut self, element: TypeId) -> TypeId {
        self.intern(ResolvedType::BuiltinArray(element))
    }

    /// Create a shared cell type (`Shared<T>`)
    pub fn make_shared(&mut self, held: TypeId) -> TypeId {
        self.intern(ResolvedType::Shared(held))
    }

    /// Access the registry of compiler-recognised stdlib items.
    pub fn compiler_items(&self) -> &CompilerItems {
        &self.compiler_items
    }

    /// Mutable handle on the registry. Used by the elaborator during the
    /// annotate pass to register each `#[compiler_item("...")]`
    /// declaration.
    pub fn compiler_items_mut(&mut self) -> &mut CompilerItems {
        &mut self.compiler_items
    }

    /// Record that `head` satisfied a `T: <trait>` bound structurally. A no-op if
    /// already recorded — the same type is rediscovered from many call sites.
    ///
    /// The head is the identity synthesis compares: a declaration by its
    /// [`crate::defs::DefId`], a shape by its rendering.
    pub fn record_bound_driven_synth_request(
        &mut self,
        head: &TypeHead,
        module_source: &ModuleSource,
        trait_key: &DefId,
    ) {
        let already_recorded = self
            .bound_driven_synth_requests
            .iter()
            .any(|(h, m, t)| h == head && m == module_source && t == trait_key);
        if !already_recorded {
            self.bound_driven_synth_requests.insert((
                head.clone(),
                module_source.clone(),
                *trait_key,
            ));
        }
    }

    /// [`Self::record_bound_driven_synth_request`] for a receiver held as a
    /// type: the head comes off the type itself, so it is the same head
    /// synthesis builds for that receiver.
    pub fn record_bound_driven_synth_request_for(
        &mut self,
        receiver: TypeId,
        module_source: &ModuleSource,
        trait_key: &DefId,
    ) {
        let head = self.fq_base_type_name(receiver).head().clone();
        self.record_bound_driven_synth_request(&head, module_source, trait_key);
    }

    /// Requests recorded by [`Self::record_bound_driven_synth_request`] so
    /// far whose trait name satisfies `matches`. A snapshot, not a drain:
    /// `synthesize_serde` and `synthesize_traits` each read this same
    /// shared set and filter for the trait names they own, so consuming it
    /// here would drop whichever runs second. Filtering before cloning
    /// means each caller only clones the entries it keeps.
    pub fn bound_driven_synth_requests(
        &self,
        mut matches: impl FnMut(&DefId) -> bool,
    ) -> Vec<(TypeHead, ModuleSource, DefId)> {
        self.bound_driven_synth_requests
            .iter()
            .filter(|(_, _, trait_key)| matches(trait_key))
            .cloned()
            .collect()
    }

    /// Canonical name of a registered struct / trait / variant / enum
    /// [`CompilerItem`](crate::compiler_item::CompilerItem), forwarded from the
    /// registry so call sites read `tt.compiler_struct_name(item)` instead of
    /// chaining through `compiler_items()`.
    pub fn compiler_struct_name(&self, item: CompilerItem) -> &str {
        self.compiler_items.struct_name(item)
    }

    /// The fq name of a compiler-item struct: its declaring module plus its
    /// name, the form any name that embeds a receiver expects.
    pub fn compiler_struct_fq_name(&self, item: CompilerItem) -> FqTypeName {
        let decl = self
            .compiler_items
            .struct_decl(item)
            .expect("a registered struct item records its declaring node");
        let def = self.defs.def_at(decl);
        FqTypeName::declared(&self.defs, def)
    }

    pub fn compiler_trait_name(&self, item: CompilerItem) -> &str {
        self.compiler_items.trait_name(item)
    }

    /// Whether `type_id` is an unsigned integer, `u128` included. An integer
    /// literal pattern asks this to pick the `u128` over the `i128` comparison.
    #[must_use]
    pub fn is_unsigned_int(&self, type_id: TypeId) -> bool {
        // Through the newtype chain: a newtype over `u32` compares unsigned, or
        // a bound past `i32::MAX` never matches.
        matches!(
            self.primitive_head(type_id),
            Some(PrimitiveType::U8 | PrimitiveType::U16 | PrimitiveType::U32 | PrimitiveType::U64)
        ) || self.wide_int_item(type_id) == Some(CompilerItem::U128)
    }

    /// Which wide-integer prelude struct `type_id` is stored as, through any
    /// newtype chain; `None` for anything else. By declaration identity: a
    /// name match also answers for a user type.
    #[must_use]
    pub fn wide_int_item(&self, type_id: TypeId) -> Option<CompilerItem> {
        let ResolvedType::Struct {
            def: StructDef::Decl(def),
            ..
        } = self.get(self.representation_head(type_id))
        else {
            return None;
        };
        self.compiler_type_item(*def)
            .filter(|item| matches!(item, CompilerItem::I128 | CompilerItem::U128))
    }

    /// Which compiler item declares the type `def`; `None` for a trait.
    #[must_use]
    pub fn compiler_type_item(&self, def: DefId) -> Option<CompilerItem> {
        self.compiler_items.type_item_of_decl(self.defs.ast_id(def))
    }

    /// How the compiler builds an application of `def`, for the generic heads
    /// it builds a type of its own for.
    #[must_use]
    pub fn compiler_generic_builder(&self, def: DefId) -> Option<fn(&mut Self, TypeId) -> TypeId> {
        match self.compiler_type_item(def)? {
            CompilerItem::Option => Some(Self::make_option),
            CompilerItem::Stream => Some(Self::make_stream),
            CompilerItem::StreamWritable => Some(Self::make_stream_writable),
            CompilerItem::Future => Some(Self::make_future),
            CompilerItem::FutureWritable => Some(Self::make_future_writable),
            CompilerItem::Array => Some(Self::make_builtin_array),
            CompilerItem::Shared => Some(Self::make_shared),
            _ => None,
        }
    }

    /// The compiler trait item as a mangled method name embeds it — named by
    /// the module that declares it.
    #[must_use]
    pub fn compiler_trait_fq(&self, item: CompilerItem) -> FqTraitName {
        self.compiler_items.trait_fq(item)
    }

    pub fn compiler_variant_name(&self, item: CompilerItem) -> &str {
        self.compiler_items.variant_name(item)
    }

    /// Whether `id` resolves to an instance of the compiler `Result` variant.
    pub fn is_result(&self, id: TypeId) -> bool {
        self.is_compiler_item_type(id, CompilerItem::Result)
    }

    /// Whether `id` is an instance of the compiler's `List` struct.
    pub fn is_list(&self, id: TypeId) -> bool {
        self.is_compiler_item_type(id, CompilerItem::List)
    }

    /// Whether `id` is the compiler's `String` struct.
    pub fn is_string(&self, id: TypeId) -> bool {
        self.is_compiler_item_type(id, CompilerItem::String)
    }

    /// Whether `id`, refs peeled, is the type a compiler item declares, compared
    /// by the `def` it carries (WEP 2026-08-12).
    pub fn is_compiler_item_type(&self, id: TypeId, item: CompilerItem) -> bool {
        // A dead declaration's body is cleared in place and its signature types
        // go with the prune, so an optimizer pass reading one off a function
        // record holds an id this table no longer carries.
        let Some(id) = self.try_peel_refs(id) else {
            return false;
        };
        self.nominal_def(id)
            .is_some_and(|def| self.is_compiler_item(def, item))
    }

    /// Case name of a registered variant-case item (e.g. `Option::Some`).
    pub fn compiler_variant_case_name(&self, item: CompilerItem) -> &str {
        self.compiler_items.variant_case_name(item)
    }

    /// Module + variant name + case name + discriminant of a registered
    /// variant-case item.
    pub fn compiler_variant_case(&self, item: CompilerItem) -> (&ModuleSource, &str, &str, u32) {
        self.compiler_items.require_variant_case(item)
    }

    /// Make the struct type for a registered `CompilerItem` variant
    /// of kind `CompilerItemKind::Struct`. Reads both the module
    /// source and the struct name from the registry so the call site
    /// does not hard-code either. Panics with a clear ICE message when
    /// the item is not registered or has the wrong kind.
    pub fn make_compiler_struct(&mut self, item: CompilerItem) -> TypeId {
        let decl = self
            .compiler_items
            .struct_decl(item)
            .and_then(|ast| self.defs.of_ast_id(ast))
            .unwrap_or_else(|| panic!("compiler item {item:?} is not a registered struct"));
        self.make_struct(StructDef::Decl(decl))
    }

    /// Make the enum type for a registered `CompilerItem` variant
    /// of kind `CompilerItemKind::Enum` (currently `Ordering`).
    /// Same shape as [`Self::make_compiler_struct`]: routes both name
    /// and module through the registry.
    pub fn make_compiler_enum(&mut self, item: CompilerItem) -> TypeId {
        let def = self.require_compiler_item_def(item);
        self.make_enum(def)
    }

    /// Create an `Option<T>` type using the module source registered
    /// via `#[compiler_item("option")]`.
    pub fn make_option(&mut self, inner: TypeId) -> TypeId {
        let def = self
            .compiler_item_def(CompilerItem::Option)
            .expect("the Option declaration is a registered compiler item");
        self.make_generic_instance(def, vec![inner])
    }

    /// Create a `Result<T, E>` type using the module source registered
    /// via `#[compiler_item("result")]`.
    pub fn make_result(&mut self, ok: TypeId, err: TypeId) -> TypeId {
        let def = self
            .compiler_item_def(CompilerItem::Result)
            .expect("the Result declaration is a registered compiler item");
        self.make_generic_instance(def, vec![ok, err])
    }

    pub fn make_future(&mut self, inner: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::Future);
        self.make_generic_instance(def, vec![inner])
    }

    pub fn make_future_writable(&mut self, inner: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::FutureWritable);
        self.make_generic_instance(def, vec![inner])
    }

    pub fn make_stream(&mut self, inner: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::Stream);
        self.make_generic_instance(def, vec![inner])
    }

    pub fn make_stream_writable(&mut self, inner: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::StreamWritable);
        self.make_generic_instance(def, vec![inner])
    }

    pub fn make_started_read(&mut self, elem: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::StartedRead);
        self.make_generic_instance(def, vec![elem])
    }

    pub fn make_started_write(&mut self, elem: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::StartedWrite);
        self.make_generic_instance(def, vec![elem])
    }

    pub fn make_future_write(&mut self, payload: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::FutureWrite);
        self.make_generic_instance(def, vec![payload])
    }

    /// Any extern handle, whatever resource declares it.
    pub fn make_extern_object(&mut self) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::ExternObject);
        self.make_resource(def)
    }

    pub fn make_subtask(&mut self) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::Subtask);
        self.make_resource(def)
    }

    /// Unlike `Future<T>` and `Stream<T>` (which are CM handle resources),
    /// `AsyncCall<T>` is a Wado-level struct carrying both the raw subtask
    /// handle and the result buffer.
    pub fn make_async_call(&mut self, inner: TypeId) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::AsyncCall);
        self.make_generic_instance(def, vec![inner])
    }

    pub fn make_result_buffer(&mut self) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::ResultBuffer);
        self.make_struct(StructDef::Decl(def))
    }

    pub fn make_arg_buffer(&mut self) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::ArgBuffer);
        self.make_struct(StructDef::Decl(def))
    }

    pub fn make_copy_buffer(&mut self) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::CopyBuffer);
        self.make_struct(StructDef::Decl(def))
    }

    pub fn make_read_into(&mut self) -> TypeId {
        let def = self.require_compiler_item_def(CompilerItem::ReadInto);
        self.make_struct(StructDef::Decl(def))
    }

    /// If `type_id` is an `AsyncCall<T>`, return `T`.
    pub fn as_async_call(&self, type_id: TypeId) -> Option<TypeId> {
        self.single_arg_of(type_id, CompilerItem::AsyncCall)
    }

    /// The one argument of an instance of the compiler generic `item`.
    fn single_arg_of(&self, type_id: TypeId, item: CompilerItem) -> Option<TypeId> {
        match self.get(type_id) {
            ResolvedType::Struct { type_args, .. } | ResolvedType::Variant { type_args, .. }
                if type_args.len() == 1 && self.is_compiler_item_type(type_id, item) =>
            {
                Some(type_args[0])
            }
            _ => None,
        }
    }

    /// Check if a type is `Option<T>`, returning the inner type if so.
    pub fn as_option(&self, type_id: TypeId) -> Option<TypeId> {
        self.single_arg_of(type_id, CompilerItem::Option)
    }

    /// The case a `null` of `type_id` builds: `Option`'s `None`. Of any other
    /// type it is a bare `ref.null`, which builds no case.
    pub fn null_case(&self, type_id: TypeId) -> Option<u32> {
        self.as_option(type_id)
            .map(|_| self.compiler_variant_case(CompilerItem::OptionNone).3)
    }

    /// `HashMap<K, V>`'s key and value types, keyed by the declaration as
    /// [`Self::as_option`] is.
    pub fn as_hash_map(&self, type_id: TypeId) -> Option<(TypeId, TypeId)> {
        let ResolvedType::Struct { type_args, .. } = self.get(type_id) else {
            return None;
        };
        let [key, value] = type_args[..] else {
            return None;
        };
        self.is_compiler_item_type(type_id, CompilerItem::HashMap)
            .then_some((key, value))
    }

    /// `Result<T, E>`'s two arguments, keyed by the declaration the registry
    /// records rather than the spelling `Result` (WEP 2026-08-12). A newtype
    /// over one answers through its representation.
    pub fn as_result(&self, type_id: TypeId) -> Option<(TypeId, TypeId)> {
        let head = self.representation_head(type_id);
        let ResolvedType::Variant { type_args, .. } = self.get(head) else {
            return None;
        };
        let [ok, err] = type_args[..] else {
            return None;
        };
        self.is_compiler_item_type(head, CompilerItem::Result)
            .then_some((ok, err))
    }

    pub fn make_tuple(&mut self, elements: Vec<TypeId>) -> TypeId {
        self.intern(ResolvedType::Tuple(elements))
    }

    /// Whether a type is a built-in tuple.
    pub fn is_tuple(&self, id: TypeId) -> bool {
        matches!(self.get(id), ResolvedType::Tuple(_))
    }

    /// Which parameter `id` is, where it is a type parameter or pack: a pack's
    /// element placeholder is its pack's.
    #[must_use]
    pub fn type_param_id(&self, id: TypeId) -> Option<TypeParamId> {
        match self.get(id) {
            ResolvedType::TypeParam { id, .. } | ResolvedType::TypePack { id, .. } => Some(*id),
            _ => None,
        }
    }

    /// The slot a substitution fills `id` under: a parameter's or a pack's
    /// own, and a pack element's walk slot, which unrolling its walk fills.
    pub fn substitution_slot(&self, id: TypeId) -> Option<TypeParamId> {
        match self.get(id) {
            ResolvedType::PackElement { pack, walk } => Some(self.pack_id(*pack).walk_slot(*walk)),
            _ => self.type_param_id(id),
        }
    }

    /// Whether a type is a declared type pack, as opposed to one of the
    /// tuples a pack stands for.
    pub fn is_type_pack(&self, id: TypeId) -> bool {
        matches!(self.get(id), ResolvedType::TypePack { .. })
    }

    /// Whether `id` stands for a run of a tuple's elements: a pack, or a
    /// variable standing for one.
    pub fn is_pack_like(&self, id: TypeId) -> bool {
        matches!(
            self.get(id),
            ResolvedType::TypePack { .. } | ResolvedType::PackVar { .. }
        )
    }

    /// The variable `id` is, where it is a pack variable standing for the
    /// list itself rather than mapping it.
    pub fn pack_var_list(&self, id: TypeId) -> Option<TypeId> {
        match self.pack_var_run(id) {
            Some((var, None)) => Some(var),
            Some((_, Some(_))) | None => None,
        }
    }

    /// The variable `id` is, where it is a pack variable a run of elements
    /// answers, with the one type each element is where it repeats one: the
    /// list itself, or a repeat whose element does not mention it.
    pub fn pack_var_run(&self, id: TypeId) -> Option<(TypeId, Option<TypeId>)> {
        let ResolvedType::PackVar { var, mapped_elem } = *self.get(id) else {
            return None;
        };
        let var = self.infer_var_type(var);
        match mapped_elem {
            None => Some((var, None)),
            Some(elem) if !self.infer_vars_in(elem).contains(&var) => Some((var, Some(elem))),
            Some(_) => None,
        }
    }

    /// How a tuple's positions divide into packs and single slots, or `None`
    /// where `id` is no tuple. Equal layouts are the same shape for a value.
    pub fn tuple_layout(&self, id: TypeId) -> Option<Vec<TupleSlot>> {
        Some(
            self.as_tuple(id)?
                .into_iter()
                .map(|e| match self.get(e) {
                    ResolvedType::TypePack { id, .. } => TupleSlot::Pack(*id),
                    _ => TupleSlot::Fixed,
                })
                .collect(),
        )
    }

    /// The type of `t.zip()`: the tuple-of-tuples `t` transposed column by
    /// column, or `None` where its rows share no layout to transpose.
    pub fn transposed_tuple(&mut self, id: TypeId) -> Option<TypeId> {
        let row_ids = self.as_tuple(id)?;
        let layout = self.tuple_layout(*row_ids.first()?)?;
        let mut rows = Vec::with_capacity(row_ids.len());
        for &row in &row_ids {
            if self.tuple_layout(row).as_ref() != Some(&layout) {
                return None;
            }
            rows.push(self.as_tuple(row).expect("a row with a layout is a tuple"));
        }
        let columns: Vec<TypeId> = layout
            .iter()
            .enumerate()
            .map(|(col, slot)| {
                let cells: Vec<TypeId> = rows.iter().map(|row| row[col]).collect();
                match slot {
                    TupleSlot::Fixed => self.make_tuple(cells),
                    // A pack slot stands for a run, so its column is a pack too:
                    // element `k` is the cells with the pack bound to its `k`-th.
                    TupleSlot::Pack(_) => {
                        let elem = cells.iter().map(|&c| self.pack_element(c)).collect();
                        let elem = self.make_tuple(elem);
                        self.map_pack(cells[0], elem)
                    }
                }
            })
            .collect();
        Some(self.make_tuple(columns))
    }

    /// What one row contributes at a pack slot: its mapped element, or the
    /// scalar placeholder an identity pack stands for.
    fn pack_element(&mut self, cell: TypeId) -> TypeId {
        let ResolvedType::TypePack { mapped_elem, .. } = self.get(cell).clone() else {
            unreachable!("`tuple_layout` marks a slot a pack only for a `TypePack`")
        };
        mapped_elem.unwrap_or_else(|| self.pack_placeholder(cell))
    }

    /// Like [`Self::as_tuple`], but also looks through `&`/`&mut` wrappers
    /// (any nesting depth, via [`Self::peel_refs`]). Returns the element types
    /// together with a `by_ref` flag that is `true` when the tuple was reached
    /// through at least one reference. Used by for-of to iterate `&[..T]`
    /// element-by-reference (`&T_k`), mirroring the `for v of &list` refiter
    /// semantics. Peels to the same depth as tuple `.len()` / `.zip()`
    /// (`peel_refs`) so a `&&tuple` is recognised consistently across both.
    pub fn as_tuple_through_ref(&self, id: TypeId) -> Option<(Vec<TypeId>, bool)> {
        if let Some(elems) = self.as_tuple(id) {
            return Some((elems, false));
        }
        let peeled = self.peel_refs(id);
        if peeled != id
            && let Some(elems) = self.as_tuple(peeled)
        {
            return Some((elems, true));
        }
        None
    }

    /// If the type is a built-in tuple, return its element types.
    pub fn as_tuple(&self, id: TypeId) -> Option<Vec<TypeId>> {
        match self.get(id) {
            ResolvedType::Tuple(elems) => Some(elems.clone()),
            _ => None,
        }
    }

    /// The elements of a tuple, or of the tuple a newtype wraps.
    pub fn tuple_representation(&self, id: TypeId) -> Option<Vec<TypeId>> {
        self.as_tuple(self.representation_head(id))
    }

    /// The element types `id` stands for: a tuple's own, and otherwise the one
    /// type itself. This is what a spread splices into the tuple holding it.
    pub fn elem_types_or_self(&self, id: TypeId) -> Vec<TypeId> {
        self.as_tuple(id).unwrap_or_else(|| vec![id])
    }

    pub fn make_function(
        &mut self,
        params: Vec<TypeId>,
        return_type: TypeId,
        effects: Vec<EffectRef>,
    ) -> TypeId {
        self.make_function_with_mut(false, params, return_type, effects)
    }

    pub fn make_function_with_mut(
        &mut self,
        is_mut: bool,
        params: Vec<TypeId>,
        return_type: TypeId,
        effects: Vec<EffectRef>,
    ) -> TypeId {
        self.intern(ResolvedType::Function {
            is_mut,
            params,
            return_type,
            effects,
        })
    }

    pub fn make_struct(&mut self, def: StructDef) -> TypeId {
        self.intern(ResolvedType::Struct {
            def,
            type_args: Vec::new(),
        })
    }

    /// A struct type's mangled spelling: the declaration alone, or the
    /// declaration with its arguments applied. Derived rather than stored, so
    /// there is no fused name for a declaration lookup to mistake for one.
    #[must_use]
    pub fn struct_mangled_name(&self, head: StructDef, type_args: &[TypeId]) -> String {
        self.mangled_name(&self.struct_head_mangled_name(head), type_args)
    }

    /// The mangled spelling of the struct type `id`, which a struct literal
    /// of it carries as its name.
    #[must_use]
    pub fn struct_type_mangled_name(&self, id: TypeId) -> String {
        match self.get(id) {
            ResolvedType::Struct { def, type_args } => self.struct_mangled_name(*def, type_args),
            ResolvedType::Variant { def, type_args } => self.generic_mangled_name(*def, type_args),
            ResolvedType::Tuple(elems) => self.generic_mangled_name(self.tuple_def(), elems),
            other => panic!("`{other:?}` is not a struct type"),
        }
    }

    /// The mangled spelling of an instantiation of `def`: the sibling of
    /// [`Self::struct_mangled_name`] for a declaration named by `DefId`.
    #[must_use]
    pub fn generic_mangled_name(&self, def: DefId, type_args: &[TypeId]) -> String {
        self.mangled_name(&self.decl_mangled_name(def), type_args)
    }

    fn mangled_name(&self, decl_name: &str, type_args: &[TypeId]) -> String {
        let args: Vec<String> = type_args
            .iter()
            .map(|&a| self.mangle_type_arg_solved(a))
            .collect();
        mangle_generic_name(decl_name, &args)
    }

    /// Intern the instantiation of `def` with `type_args`, deriving its
    /// mangled spelling rather than taking one from the caller. An empty
    /// `type_args` interns the *declaration* — a different type.
    pub fn make_monomorphized_struct_from_args(
        &mut self,
        def: StructDef,
        type_args: Vec<TypeId>,
    ) -> TypeId {
        self.intern(ResolvedType::Struct { def, type_args })
    }

    pub fn make_variant(&mut self, def: DefId) -> TypeId {
        self.intern(ResolvedType::Variant {
            def,
            type_args: Vec::new(),
        })
    }

    /// The `TypeId` of the declaration itself — not of any instantiation of it.
    pub fn find_struct_type(&self, def: StructDef) -> Option<TypeId> {
        self.find_struct_instance(def, &[])
    }

    /// The type of struct `def` at `type_args`, if the table holds it.
    pub fn find_struct_instance(&self, def: StructDef, type_args: &[TypeId]) -> Option<TypeId> {
        let key = ResolvedType::Struct {
            def,
            type_args: type_args.to_vec(),
        };
        self.intern_map.get(&key).copied()
    }

    /// Register a variant declaration's case templates for
    /// [`Self::variant_template_cases`].
    pub fn register_variant_cases(&mut self, def: DefId, cases: Vec<(String, u32, TypeId)>) {
        self.variant_case_index.insert(def, cases);
    }

    /// Case templates of a variant declaration (see `variant_case_index`).
    pub fn variant_template_cases(&self, def: DefId) -> Option<&[(String, u32, TypeId)]> {
        self.variant_case_index.get(&def).map(Vec::as_slice)
    }

    /// The payloads of variant `def` applied to `type_args`, a payload that is
    /// one of its parameters read as the argument there. A declaration's own
    /// (no arguments) keep its parameters.
    pub fn variant_instance_payloads(
        &self,
        def: DefId,
        type_args: &[TypeId],
    ) -> Option<Vec<TypeId>> {
        let cases = self.variant_template_cases(def)?;
        Some(
            cases
                .iter()
                .map(|&(_, _, payload)| match self.get(payload) {
                    ResolvedType::TypeParam { id, .. } if !type_args.is_empty() => {
                        assert_eq!(id.owner, def, "a payload mentions its variant's parameters");
                        type_args[id.index as usize]
                    }
                    _ => payload,
                })
                .collect(),
        )
    }

    /// Register the field types of struct `def` instantiated with `args` (none
    /// for a declared template).
    pub fn register_struct_fields(
        &mut self,
        def: StructDef,
        args: Vec<TypeId>,
        fields: Vec<TypeId>,
    ) {
        self.struct_field_index.insert((def, args), fields);
    }

    /// The field types of struct `ty`, where they were registered.
    #[must_use]
    pub fn struct_field_types(&self, ty: TypeId) -> Option<&[TypeId]> {
        let ResolvedType::Struct { def, type_args } = self.get(ty) else {
            unreachable!("a struct type")
        };
        self.struct_field_index
            .get(&(*def, type_args.clone()))
            .map(Vec::as_slice)
    }

    /// Whether a value of `ty` is, or holds at any depth, an affine resource:
    /// what makes each place holding one a nullable reference to its object
    /// (WEP: Affine Types). A reference, a function and an unrestricted
    /// handle hold none.
    #[must_use]
    pub fn holds_affine_resource(&self, ty: TypeId) -> bool {
        self.holds_affine_in(ty, &[], &mut Vec::new(), &mut CutMemo::new(false))
    }

    /// [`Self::holds_affine_resource`] inside a template whose type parameters
    /// hold one where `params` says. `open` is the declarations the walk is
    /// inside, each with its `params`: one reached again with the same answers
    /// adds nothing, which ends polymorphic recursion.
    fn holds_affine_in(
        &self,
        ty: TypeId,
        params: &[bool],
        open: &mut Vec<(DefId, Vec<bool>)>,
        memo: &mut CutMemo<(TypeId, Vec<bool>)>,
    ) -> bool {
        let key = (ty, params.to_vec());
        if let Some(held) = memo.get(&key) {
            return held;
        }
        let depth = memo.depth();
        let outer_cuts = memo.begin();
        let held = self.walk_affine_in(ty, params, open, memo);
        memo.end(key, depth, held, outer_cuts);
        held
    }

    fn walk_affine_in(
        &self,
        ty: TypeId,
        params: &[bool],
        open: &mut Vec<(DefId, Vec<bool>)>,
        memo: &mut CutMemo<(TypeId, Vec<bool>)>,
    ) -> bool {
        let ty = self.representation_head(ty);
        // `List` is the compiler's, so no struct registers its fields.
        if let Some(elem) = self.list_element(ty) {
            return self.holds_affine_in(elem, params, open, memo);
        }
        let (def, args, members): (Option<DefId>, &[TypeId], Vec<TypeId>) = match self.get(ty) {
            // `params` are the answers for the template `open` is inside. The
            // declaration's own type (no arguments) binds none of its
            // parameters, which are free there as they are outside any template.
            ResolvedType::TypeParam { id, .. } => {
                return open.last().is_some_and(|(template, _)| {
                    assert_eq!(
                        id.owner, *template,
                        "a member names its template's parameters"
                    );
                    !params.is_empty() && params[id.index as usize]
                });
            }
            ResolvedType::Resource { .. } => return self.is_resource_object(ty),
            ResolvedType::BuiltinArray(elem) => {
                return self.holds_affine_in(*elem, params, open, memo);
            }
            ResolvedType::Tuple(elems) => (None, &[], elems.clone()),
            ResolvedType::Struct {
                def: StructDef::Anon(shape),
                ..
            } => (
                None,
                &[],
                self.anon_struct_fields(*shape)
                    .iter()
                    .map(|(_, ty)| *ty)
                    .collect(),
            ),
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            }
            | ResolvedType::Variant { def, type_args } => {
                if self.is_affine_decl(*def) {
                    return true;
                }
                let Some(members) = self.declared_members(*def, type_args) else {
                    return false;
                };
                // An instance's own fields are concrete, so the arguments its
                // template would read are only the recursion guard's.
                (Some(*def), type_args.as_slice(), members.types)
            }
            _ => return false,
        };
        let Some(def) = def else {
            return members
                .into_iter()
                .any(|member| self.holds_affine_in(member, params, open, memo));
        };
        if self.is_affine_decl(def) {
            return true;
        }
        let inner: Vec<bool> = args
            .iter()
            .map(|&arg| self.holds_affine_in(arg, params, open, memo))
            .collect();
        if let Some(at) = open.iter().position(|(d, p)| *d == def && *p == inner) {
            return memo.cut(at);
        }
        open.push((def, inner.clone()));
        memo.open();
        let held = members
            .into_iter()
            .any(|member| self.holds_affine_in(member, &inner, open, memo));
        memo.close(held);
        open.pop();
        held
    }

    /// The member types of declaration `def` instantiated with `type_args`: a
    /// struct's fields, a variant's payloads. `None` where nothing registered
    /// them.
    fn declared_members(&self, def: DefId, type_args: &[TypeId]) -> Option<DeclaredMembers> {
        let decl = StructDef::Decl(def);
        if let Some(fields) = self.struct_field_index.get(&(decl, type_args.to_vec())) {
            return Some(DeclaredMembers {
                types: fields.clone(),
                of_template: false,
            });
        }
        let types = match self.struct_field_index.get(&(decl, Vec::new())) {
            Some(fields) => fields.clone(),
            None => self
                .variant_case_index
                .get(&def)?
                .iter()
                .map(|(_, _, payload)| *payload)
                .collect(),
        };
        Some(DeclaredMembers {
            types,
            of_template: true,
        })
    }

    /// Whether a value of `ty` reaches what its holder may write through: a
    /// `&mut` it is or holds at any depth short of a `&`, which grants reading
    /// alone; a cell; or a function or resource, whose captures and state no
    /// type shows. A type whose members are not registered may hold anything,
    /// so it does.
    #[must_use]
    pub fn reaches_mut_ref(&self, ty: TypeId) -> bool {
        self.reaches_in(ty, Reach::MutRef, None, &mut IndexSet::default())
    }

    /// The kind of GC object a place of `ty` reads its fields or elements
    /// from: a reference names its referent's object, and a newtype its base's.
    /// Two places of different kinds are two objects.
    #[must_use]
    pub fn object_kind(&self, ty: TypeId) -> TypeId {
        self.representation_head(self.peel_refs(ty))
    }

    /// Whether a value of `ty` is, holds or references, at any depth, an object
    /// of `kind` (an [`Self::object_kind`]): what a callee handed one may write.
    /// A type whose members are not registered may hold anything, so it does.
    #[must_use]
    pub fn reaches_object(&self, ty: TypeId, kind: TypeId) -> bool {
        self.reaches_in(ty, Reach::Object(kind), None, &mut IndexSet::default())
    }

    /// Whether a value of `ty` holds, at any depth of its data, an object of
    /// `kind`: what a callee handed one may read without running other code.
    /// A function's captures and a resource's state are behind code of their
    /// own. A type whose members are not registered may hold anything, so it
    /// does.
    #[must_use]
    pub fn reaches_object_data(&self, ty: TypeId, kind: TypeId) -> bool {
        self.reaches_in(ty, Reach::Data(kind), None, &mut IndexSet::default())
    }

    /// Whether `ty`, as written inside the template `frame` instantiates,
    /// reaches `target`. `walked` holds what the walk is already inside, which
    /// adds nothing.
    fn reaches_in(
        &self,
        ty: TypeId,
        target: Reach,
        frame: Option<(DefId, &[TypeId])>,
        walked: &mut IndexSet<(TypeId, Reach, Option<DefId>, Vec<TypeId>)>,
    ) -> bool {
        let bind = |ty: TypeId| match self.get(self.representation_head(ty)) {
            // A parameter `frame` does not bind is free here.
            ResolvedType::TypeParam { id, .. } => frame
                .filter(|&(template, _)| template == id.owner)
                .and_then(|(_, args)| args.get(id.index as usize).copied()),
            _ => Some(ty),
        };
        let Some(ty) = bind(ty) else {
            return true;
        };
        let ty = self.representation_head(ty);
        if let Reach::Object(kind) | Reach::Data(kind) = target
            && self.object_kind(ty) == kind
        {
            return true;
        }
        let (template, args) = frame.unzip();
        if !walked.insert((ty, target, template, args.unwrap_or_default().to_vec())) {
            return false;
        }
        // `List` is the compiler's, so no struct registers its fields: it is
        // its backing array and the elements.
        if let Some(elem) = self.list_element(ty) {
            let backs = |kind: TypeId| {
                matches!(self.get(kind), ResolvedType::BuiltinArray(array_elem)
                    if *array_elem == elem)
            };
            return matches!(target, Reach::Object(kind) | Reach::Data(kind) if backs(kind))
                || self.reaches_in(elem, target, frame, walked);
        }
        let (template, members): (Option<(DefId, Vec<TypeId>)>, Vec<TypeId>) = match self.get(ty) {
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. } => return false,
            ResolvedType::MutRef(_) | ResolvedType::Shared(_) if target == Reach::MutRef => {
                return true;
            }
            ResolvedType::Shared(_) if target == Reach::BeneathRef => return true,
            ResolvedType::Ref(inner) if target == Reach::MutRef => {
                return self.reaches_in(*inner, Reach::BeneathRef, frame, walked);
            }
            ResolvedType::Ref(inner)
            | ResolvedType::MutRef(inner)
            | ResolvedType::Shared(inner)
            | ResolvedType::BuiltinArray(inner) => {
                return self.reaches_in(*inner, target, frame, walked);
            }
            ResolvedType::Tuple(elems) => match elems.iter().map(|&e| bind(e)).collect() {
                Some(bound) => (None, bound),
                None => return true,
            },
            ResolvedType::Struct {
                def: StructDef::Anon(shape),
                ..
            } => (
                frame.map(|(template, args)| (template, args.to_vec())),
                self.anon_struct_fields(*shape)
                    .iter()
                    .map(|(_, ty)| *ty)
                    .collect(),
            ),
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            }
            | ResolvedType::Variant { def, type_args } => {
                let Some(bound) = type_args
                    .iter()
                    .map(|&arg| bind(arg))
                    .collect::<Option<Vec<_>>>()
                else {
                    return true;
                };
                let Some(members) = self.declared_members(*def, &bound) else {
                    return true;
                };
                (members.of_template.then_some((*def, bound)), members.types)
            }
            ResolvedType::Newtype { base_type, .. } => {
                return self.reaches_in(*base_type, target, frame, walked);
            }
            ResolvedType::Function { .. } | ResolvedType::Resource { .. } => {
                return !matches!(target, Reach::Data(_));
            }
            ResolvedType::TypeParam { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => return true,
        };
        members.into_iter().any(|member| {
            let frame = template.as_ref().map(|(def, args)| (*def, args.as_slice()));
            self.reaches_in(member, target, frame, walked)
        })
    }

    /// The interned type of variant `def` itself, applied to no arguments.
    pub fn find_variant_type(&self, def: DefId) -> Option<TypeId> {
        self.intern_map
            .get(&ResolvedType::Variant {
                def,
                type_args: Vec::new(),
            })
            .copied()
    }

    /// The interned type of resource `def` itself, applied to no arguments.
    pub fn find_resource_type(&self, def: DefId) -> Option<TypeId> {
        self.intern_map
            .get(&ResolvedType::Resource {
                def,
                type_args: Vec::new(),
            })
            .copied()
    }

    /// Find an enum type by (name, `module_source`) pair via `intern_map` (O(1)).
    /// Collision-safe across modules when two enum types share a name.
    pub fn find_enum_type(&self, def: DefId) -> Option<TypeId> {
        self.intern_map.get(&ResolvedType::Enum { def }).copied()
    }

    /// Find a flags type by (name, `module_source`) pair via `intern_map` (O(1)).
    /// Collision-safe across modules when two flags types share a name.
    pub fn find_flags_type(&self, def: DefId) -> Option<TypeId> {
        self.intern_map.get(&ResolvedType::Flags { def }).copied()
    }

    /// The declaration `module` declares under the WIT name `name`.
    ///
    /// The one place a name still reaches an identity. §9 of the
    /// declaration-identity WEP says why that is unavoidable here alone.
    ///
    /// It cannot mis-identify: `wado-from-idl` generates one module per
    /// interface and each declares a WIT name once, so `module` picks the
    /// generated module and `name` the single declaration in it. A name that
    /// declares nothing answers `None`.
    ///
    /// Only [`crate::component_model::cm_decl_in_interface`] may ask it. A Wado name
    /// resolves through [`crate::resolve::Resolutions`] and a stdlib type
    /// through [`Self::compiler_item_def`].
    #[must_use]
    pub(crate) fn cm_decl_in(&self, name: &str, module: &ModuleSource) -> Option<DefId> {
        self.decl_index
            .get(&(name.to_string(), module.clone()))
            .copied()
    }

    /// The type `def` declares, of any nominal kind.
    pub fn find_named_type_by_def(&self, def: DefId) -> Option<TypeId> {
        self.find_struct_type(StructDef::Decl(def))
            .or_else(|| self.find_variant_type(def))
            .or_else(|| self.find_enum_type(def))
            .or_else(|| self.find_flags_type(def))
            .or_else(|| self.find_resource_type(def))
            .or_else(|| self.find_newtype_type(def))
    }

    fn find_newtype_type(&self, def: DefId) -> Option<TypeId> {
        self.newtype_decls.get(&def).copied()
    }

    /// [`Self::cm_decl_in`] addressed by the module's path rather than by a
    /// `ModuleSource` value, for a caller holding an interface FQ and no
    /// interner. Answers for a declaration whose type was never interned.
    #[must_use]
    pub fn cm_decl_in_module_named(
        &self,
        name: &str,
        module_name: &str,
        namespace: Option<CmNamespace>,
    ) -> Option<DefId> {
        self.cm_decl_index
            .get(&(name.to_string(), namespace, module_name.to_string()))
            .copied()
    }

    /// The interned instance of `def` at `type_args`, if one exists: what
    /// [`Self::make_generic_instance`] would answer without interning.
    pub fn find_generic_instance(&mut self, def: DefId, type_args: &[TypeId]) -> Option<TypeId> {
        let spelling = self.instance_spelling(def, type_args.to_vec());
        self.intern_map.get(&spelling).copied()
    }

    /// `def` applied to `type_args`, in the kind that carries its arguments.
    fn instance_spelling(&self, def: DefId, type_args: Vec<TypeId>) -> ResolvedType {
        match self.defs.kind(def) {
            DefKind::Resource => ResolvedType::Resource { def, type_args },
            DefKind::Variant => ResolvedType::Variant { def, type_args },
            DefKind::Struct => ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            },
            kind => unreachable!("a {kind:?} declaration has no instances"),
        }
    }

    /// The instance of declaration `def` at `type_args`, for a declaration
    /// spelled by its arguments alone; `None` for a newtype, whose instance
    /// also carries its base.
    pub fn make_decl_instance(&mut self, def: DefId, type_args: Vec<TypeId>) -> Option<TypeId> {
        Some(match self.defs.kind(def) {
            DefKind::Resource | DefKind::Variant | DefKind::Struct => {
                let spelling = self.instance_spelling(def, type_args);
                self.intern(spelling)
            }
            DefKind::Enum if type_args.is_empty() => self.make_enum(def),
            DefKind::Flags if type_args.is_empty() => self.intern(ResolvedType::Flags { def }),
            _ => return None,
        })
    }

    pub fn make_enum(&mut self, def: DefId) -> TypeId {
        self.intern(ResolvedType::Enum { def })
    }

    pub fn make_resource(&mut self, def: DefId) -> TypeId {
        self.intern(ResolvedType::Resource {
            def,
            type_args: Vec::new(),
        })
    }

    /// Whether `id` bottoms out in a primitive, through any newtype chain.
    pub fn is_primitive_like(&self, id: TypeId) -> bool {
        self.primitive_head(id).is_some()
    }

    /// Whether `id` bottoms out in a primitive that carries Wasm arithmetic.
    /// `v128`'s belongs to the lane type's own impl, and the half types carry
    /// none at all.
    pub fn is_scalar_primitive_like(&self, id: TypeId) -> bool {
        matches!(self.primitive_head(id), Some(p) if p != PrimitiveType::V128 && !p.is_half())
    }

    /// Whether a value of this type leaves nothing on the Wasm stack: unit or
    /// never, or a reference to either — `&x` is transparent at the WIR level.
    /// `type_id_to_wir_type` asserts it answers `WirType::Unit` for exactly these.
    pub fn is_stackless(&self, type_id: TypeId) -> bool {
        let head = self.representation_head(self.peel_refs(type_id));
        matches!(self.get(head), ResolvedType::Unit | ResolvedType::Never)
    }

    /// The referents a cast of `source` to `target` reads through, outermost
    /// first: a cast to anything but a reference converts what its operand's
    /// references point at, and the last of these is the type it converts.
    #[must_use]
    pub fn cast_read_through(&self, source: TypeId, target: TypeId) -> Vec<TypeId> {
        let mut referents = Vec::new();
        if RefKind::from_resolved(self.get(self.representation_head(target))).is_some()
            || self.cast_makes_cell(source, target)
        {
            return referents;
        }
        let mut operand = source;
        while let ResolvedType::Ref(referent) | ResolvedType::MutRef(referent) =
            self.get(self.representation_head(operand))
        {
            operand = *referent;
            referents.push(operand);
        }
        referents
    }

    /// Whether `type_id` is a `Shared<T>`, or a newtype over one.
    #[must_use]
    pub fn is_cell(&self, type_id: TypeId) -> bool {
        matches!(
            self.get(self.representation_head(type_id)),
            ResolvedType::Shared(_)
        )
    }

    /// The `&mut T` the cell `type_id` (a `Shared<T>` or a newtype over one)
    /// is stored as, or `None` for any other type.
    pub fn cell_mut_ref(&mut self, type_id: TypeId) -> Option<TypeId> {
        match *self.get(self.representation_head(type_id)) {
            ResolvedType::Shared(held) => Some(self.make_mut_ref(held)),
            _ => None,
        }
    }

    /// Whether a cast of `source` to `target` turns a `&mut T` into the
    /// `Shared<T>` it is stored as: the step `Shared::new` is written with.
    #[must_use]
    pub fn cast_makes_cell(&self, source: TypeId, target: TypeId) -> bool {
        matches!(
            (self.get(source), self.get(self.representation_head(target))),
            (ResolvedType::MutRef(referent), ResolvedType::Shared(held)) if referent == held
        )
    }

    /// The type a cast of `source` to `target` converts: the last referent it
    /// reads through, or `source` itself.
    #[must_use]
    pub fn cast_operand_type(&self, source: TypeId, target: TypeId) -> TypeId {
        self.cast_read_through(source, target)
            .last()
            .copied()
            .unwrap_or(source)
    }

    /// What `type_id` points at through every `&` and `&mut`. A cell is a type
    /// of its own here, as the receiver its own impls are written for.
    pub fn peel_refs(&self, mut type_id: TypeId) -> TypeId {
        while let ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) = self.get(type_id) {
            type_id = *inner;
        }
        type_id
    }

    /// Which reference `type_id` is, or `None` for a non-reference.
    pub fn ref_kind(&self, type_id: TypeId) -> Option<RefKind> {
        match self.get(type_id) {
            ResolvedType::Ref(_) => Some(RefKind::ImmutableReference),
            ResolvedType::MutRef(_) => Some(RefKind::Mut),
            _ => None,
        }
    }

    /// Whether `type_id` is a `&mut`, the one handle a holder can write through.
    pub fn is_mut_ref(&self, type_id: TypeId) -> bool {
        matches!(self.get(type_id), ResolvedType::MutRef(_))
    }

    /// [`Self::ref_kind`] of what `type_id` is represented as: a newtype over
    /// a reference is that reference to anything asking what it can reach.
    pub fn represented_ref_kind(&self, type_id: TypeId) -> Option<RefKind> {
        self.ref_kind(self.representation_head(type_id))
    }

    /// Whether `type_id` is represented as a `&mut`.
    pub fn represents_mut_ref(&self, type_id: TypeId) -> bool {
        self.represented_ref_kind(type_id) == Some(RefKind::Mut)
    }

    /// The references holding `type_id`'s pointee, outermost first, and the
    /// pointee: `&&mut X` is `[ImmutableReference, Mut]` and `X`. A newtype over a
    /// reference is that reference, at any depth.
    pub fn reference_path(&self, mut type_id: TypeId) -> (Vec<RefKind>, TypeId) {
        let mut kinds = Vec::new();
        loop {
            let head = self.representation_head(type_id);
            let Some((kind, inner)) = self.ref_kind(head).zip(self.ref_pointee(head)) else {
                return (kinds, type_id);
            };
            kinds.push(kind);
            type_id = inner;
        }
    }

    /// The type the reference `type_id` points at. A cell is a reference to
    /// what it holds.
    pub fn ref_pointee(&self, type_id: TypeId) -> Option<TypeId> {
        match self.get(type_id) {
            ResolvedType::Ref(inner)
            | ResolvedType::MutRef(inner)
            | ResolvedType::Shared(inner) => Some(*inner),
            _ => None,
        }
    }

    /// How many references hold the pointee: `&&mut X` → 2.
    pub fn ref_depth(&self, mut type_id: TypeId) -> usize {
        let mut depth = 0;
        while let Some(inner) = self.ref_pointee(type_id) {
            type_id = inner;
            depth += 1;
        }
        depth
    }

    /// The types a value of `type_id` passes for through its references,
    /// outermost first, each with the dereferences reaching it: every layer,
    /// and after a `&mut` layer the `&` to its pointee. `&&mut X` →
    /// `(0, &&mut X)`, `(1, &mut X)`, `(1, &X)`, `(2, X)`.
    pub fn reference_layers(&mut self, mut type_id: TypeId) -> Vec<(usize, TypeId)> {
        let mut layers = vec![(0, type_id)];
        while let Some(pointee) = self.ref_pointee(type_id) {
            let depth = layers.last().expect("the first layer is pushed").0;
            if self.ref_kind(type_id) == Some(RefKind::Mut) {
                layers.push((depth, self.make_ref(pointee)));
            }
            layers.push((depth + 1, pointee));
            type_id = pointee;
        }
        layers
    }

    /// `type_id` with its outer references stripped until at most `layers`
    /// hold the pointee: `&&mut X` at 1 → `&mut X`, the layer holding it.
    pub fn ref_layers(&self, mut type_id: TypeId, layers: usize) -> TypeId {
        for _ in layers..self.ref_depth(type_id) {
            type_id = self
                .ref_pointee(type_id)
                .expect("a type deeper than `layers` is a reference");
        }
        type_id
    }

    /// [`Self::peel_refs`] as [`Self::get_pruned`] is to [`Self::get`]: an id this
    /// table does not carry answers `None` rather than panicking.
    pub fn try_peel_refs(&self, mut type_id: TypeId) -> Option<TypeId> {
        loop {
            match self.get_pruned(type_id)? {
                ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => type_id = *inner,
                _ => return Some(type_id),
            }
        }
    }

    /// What the cell `ty` holds, where `ty` is a reference to a cell: a
    /// reference whose target [`Self::is_boxed_reference_target`] names. Such a
    /// reference points at an object of one field, `value`, which holds `T`.
    #[must_use]
    pub fn cell_payload(&self, ty: TypeId) -> Option<TypeId> {
        self.cell_field_types(ty).map(|fields| fields[0])
    }

    /// The WIR struct the cell `cell` lowers to, named by its payload's
    /// representation: `&X` and `&mut X` share one, and so do the cells of two
    /// extern handles.
    #[must_use]
    pub fn cell_struct_name(&self, cell: TypeId) -> String {
        let payload = self.representation_head(self.cell_payload(cell).expect("a cell reference"));
        let spelled = match self.get(payload) {
            ResolvedType::Resource { .. } => name::CELL_EXTERN_PAYLOAD.to_string(),
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                match self.cell_payload(payload) {
                    Some(_) => self.cell_struct_name(payload),
                    None => self.mangle_type_arg_solved(self.representation_head(*inner)),
                }
            }
            _ => self.mangle_type_arg_solved(payload),
        };
        name::cell_struct_name(&spelled)
    }

    /// [`Self::cell_payload`] as the field types of the cell.
    #[must_use]
    pub fn cell_field_types(&self, ty: TypeId) -> Option<&[TypeId]> {
        match self.get(ty) {
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner)
                if self.is_boxed_reference_target(*inner) =>
            {
                Some(std::slice::from_ref(inner))
            }
            _ => None,
        }
    }

    /// Whether a slot (a field, a tuple element, a payload or an array element)
    /// holds a `ty` in a cell: an affine variant. A variant value is
    /// immutable, so only a cell makes the slot a place that `&mut` writes
    /// (WEP: Affine Types).
    pub fn boxes_slot(&self, ty: TypeId) -> bool {
        self.is_variant_value(ty) && self.holds_affine_resource(ty)
    }

    /// Whether a value of `ty` is a variant's, generic or not, through any
    /// newtype.
    pub fn is_variant_value(&self, ty: TypeId) -> bool {
        matches!(
            self.get(self.representation_head(ty)),
            ResolvedType::Variant { .. }
        )
    }

    /// Mint the `&mut T` cell a slot holds each `ty` in, for the types
    /// [`Self::boxes_slot`] names.
    pub fn register_slot_box(&mut self, ty: TypeId) {
        assert!(self.boxes_slot(ty), "a slot of this type holds a cell");
        let cell = self.make_mut_ref(ty);
        self.slot_boxes.insert(ty, cell);
    }

    /// The `&mut T` cell a slot holds each `ty` in, where [`Self::boxes_slot`]
    /// says it does.
    pub fn slot_box(&self, ty: TypeId) -> Option<TypeId> {
        self.slot_boxes.get(&ty).copied()
    }

    /// Whether `type_id` names storage rather than holding a value: a `&T` or
    /// a `&mut T`.
    pub fn is_reference(&self, type_id: TypeId) -> bool {
        RefKind::from_resolved(self.get(type_id)).is_some()
    }

    /// Whether a value of `type_id` names an object stored elsewhere: a
    /// reference or a cell, read through newtypes.
    pub fn names_elsewhere(&self, type_id: TypeId) -> bool {
        self.reference_mutability(type_id).is_some()
    }

    /// Whether the pointee of `ty` can be written through it: every reference
    /// layer `&mut`, read through newtypes at each. One `&` anywhere, as in
    /// `&mut &T` or `&&mut T`, makes it immutable. A cell is a layer too, and
    /// starts the answer again: what it holds is written whatever reached the
    /// cell, so `&Shared<T>` is mutable and `Shared<&T>` is not. `None` for a
    /// type that is neither a reference nor a cell.
    pub fn reference_mutability(&self, ty: TypeId) -> Option<bool> {
        let mut mutable = None;
        let mut layer = self.representation_head(ty);
        loop {
            let inner = match self.get(layer) {
                ResolvedType::Ref(inner) => {
                    mutable = Some(false);
                    *inner
                }
                ResolvedType::MutRef(inner) => {
                    mutable = Some(mutable.unwrap_or(true));
                    *inner
                }
                ResolvedType::Shared(inner) => {
                    mutable = Some(true);
                    *inner
                }
                _ => return mutable,
            };
            layer = self.representation_head(inner);
        }
    }

    pub fn make_ref(&mut self, inner: TypeId) -> TypeId {
        self.intern(ResolvedType::Ref(inner))
    }

    pub fn make_mut_ref(&mut self, inner: TypeId) -> TypeId {
        self.intern(ResolvedType::MutRef(inner))
    }

    /// A reference of `kind` to `inner`.
    pub fn make_ref_of(&mut self, kind: RefKind, inner: TypeId) -> TypeId {
        match kind {
            RefKind::ImmutableReference => self.make_ref(inner),
            RefKind::Mut => self.make_mut_ref(inner),
        }
    }

    /// Build the `(binding_type, value)` for one unrolled tuple-for-of element.
    ///
    /// By value (`by_ref == false`), the element is the field access itself,
    /// typed `T_k`. By reference (`for v of &tuple`), the field access is
    /// wrapped in `&` so the binding is `&T_k` — a reference to a fresh copy of
    /// the element, the same semantics as `for v of &list` (refiter). Shared by
    /// the annotate (`resolve_tuple_for_of`), reify (`reify_tuple_for_of`), and
    /// monomorphize (`expand_variadic_for_of`) paths so the three stay in step.
    pub fn tuple_element_binding(
        &mut self,
        field_access: TirExpr,
        elem_type: TypeId,
        by_ref: bool,
        span: Span,
    ) -> (TypeId, TirExpr) {
        if by_ref {
            let ref_type = self.make_ref(elem_type);
            let value = TirExpr::new(
                TirExprKind::Unary {
                    op: TirUnaryOp::Ref,
                    expr: Box::new(field_access),
                },
                ref_type,
                span,
            );
            (ref_type, value)
        } else {
            (elem_type, field_access)
        }
    }

    /// Create the type parameter `owner` declares at `index` (`T` in
    /// `struct Box<T>`).
    pub fn make_type_param(&mut self, owner: DefId, name: String, index: u32) -> TypeId {
        let id = TypeParamId { owner, index };
        self.name_param(id, name);
        self.intern(ResolvedType::TypeParam { id })
    }

    fn name_param(&mut self, id: TypeParamId, name: String) {
        spell(&mut self.param_names, id, name);
    }

    /// How `id`'s declaration spells it.
    #[must_use]
    pub fn param_name(&self, id: TypeParamId) -> &str {
        self.param_names
            .get(&id)
            .unwrap_or_else(|| panic!("a parameter is named where it is declared: {id:?}"))
    }

    /// Record that `id` is bounded by the closure type `bound`, read in the
    /// frame being entered. The first frame to record it is the declaration's.
    pub fn bound_by_fn(&mut self, id: TypeParamId, bound: TypeId) {
        self.declared_fn_bounds.entry(id).or_insert(bound);
        self.fn_bounds.insert(id, bound);
    }

    /// Record that `id`, a use site's slot, is bounded by `bound` there.
    pub fn bound_at_use(&mut self, id: TypeParamId, bound: TypeId) {
        self.declared_fn_bounds.insert(id, bound);
        self.fn_bounds.insert(id, bound);
    }

    /// The closure type bounding `id` in the frame walked now, where it is
    /// declared `<F: fn(...)>`: what a call through a value of it reads.
    #[must_use]
    pub fn fn_bound(&self, id: TypeParamId) -> Option<TypeId> {
        self.fn_bounds.get(&id).copied()
    }

    /// The closure type bounding `id` in its declaration's frame: what a use
    /// site instantiates.
    #[must_use]
    pub fn declared_fn_bound(&self, id: TypeParamId) -> Option<TypeId> {
        self.declared_fn_bounds.get(&id).copied()
    }

    /// How the trait declaring `id` spells it.
    #[must_use]
    pub fn assoc_param_name(&self, id: &AssocParamId) -> &str {
        self.assoc_param_names
            .get(id)
            .unwrap_or_else(|| panic!("a parameter is named where it is declared: {id:?}"))
    }

    /// The parameters of `owning_trait`'s generic associated type
    /// `assoc_name`, named as the declaration names them: the family's own
    /// arguments, which a binding is written over.
    pub fn family_params(
        &mut self,
        owning_trait: DefId,
        assoc_name: &str,
        names: &[String],
    ) -> Vec<TypeId> {
        names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let id = AssocParamId {
                    owning_trait,
                    assoc_name: assoc_name.to_string(),
                    index: index as u32,
                };
                spell(&mut self.assoc_param_names, id.clone(), name.clone());
                self.intern(ResolvedType::AssocParam(id))
            })
            .collect()
    }

    /// The id a declaration's parameter at `index` interns to. A pack holds a
    /// tuple in its one slot, so it is a `TypePack` and not a `TypeParam`.
    pub fn make_declared_param(
        &mut self,
        owner: DefId,
        name: String,
        index: u32,
        is_pack: bool,
    ) -> TypeId {
        if is_pack {
            self.make_type_pack(owner, name, index)
        } else {
            self.make_type_param(owner, name, index)
        }
    }

    /// Create an inference variable (see [`ResolvedType::InferVar`]).
    pub fn make_infer_var(&mut self, id: InferVarId) -> TypeId {
        self.intern(ResolvedType::InferVar(id))
    }

    pub fn record_row_flow(&mut self, flow: RowFlow) {
        self.row_flows.insert(flow);
    }

    pub fn row_flows(&self) -> &IndexSet<RowFlow> {
        &self.row_flows
    }

    /// A fresh effect row for the effect check to solve. Ids are unique across
    /// the program, which the check solves as one.
    pub fn mint_effect_var(&mut self) -> EffectRef {
        let id = self.next_effect_var;
        self.next_effect_var += 1;
        EffectRef::Var {
            id,
            name: minted_name("e", id),
        }
    }

    /// Solve `var`, minted by the closure literal at `site`, to `row` while
    /// the bodies are walked. A variable is solved once, before any question
    /// reads it.
    pub fn solve_effect_var(&mut self, var: RowVar, row: Vec<EffectRef>, site: RowClosing) {
        let previous = self.early_effect_rows.insert(var, row);
        assert!(previous.is_none(), "a row variable is solved once");
        self.early_effect_sites.insert(var, site);
    }

    /// What each effect row variable is solved to while the bodies are walked.
    pub fn early_effect_rows(&self) -> &EffectRows {
        &self.early_effect_rows
    }

    /// `effects` with each variable solved so far replaced by its solution,
    /// noted as read: a question answered from it holds only if the solution
    /// stays what it was.
    pub fn read_effect_row(&self, effects: &[EffectRef]) -> Vec<EffectRef> {
        self.effect_row_so_far(effects, &mut |var| {
            if self.early_effect_rows.contains_key(&var) {
                self.read_effect_vars.note(var);
            }
        })
    }

    /// [`Self::read_effect_row`] for a reader whose answer nothing decides
    /// on, so it closes no row.
    pub fn peek_effect_row(&self, effects: &[EffectRef]) -> Vec<EffectRef> {
        self.effect_row_so_far(effects, &mut |_| {})
    }

    fn effect_row_so_far(
        &self,
        effects: &[EffectRef],
        read: &mut impl FnMut(RowVar),
    ) -> Vec<EffectRef> {
        let mut row = solve_row(effects, &self.early_effect_rows, read);
        canonicalize_row(&mut row);
        row
    }

    /// `id` with each variable solved so far replaced by its solution, noted
    /// as read as [`Self::read_effect_row`] notes it.
    pub fn read_effect_rows_in(&mut self, id: TypeId) -> TypeId {
        self.effect_rows_in(id, Self::read_effect_row)
    }

    /// [`Self::read_effect_rows_in`] for a reader whose answer nothing
    /// decides on, so it closes no row.
    pub fn peek_effect_rows_in(&mut self, id: TypeId) -> TypeId {
        self.effect_rows_in(id, Self::peek_effect_row)
    }

    fn effect_rows_in(
        &mut self,
        id: TypeId,
        row_of: fn(&Self, &[EffectRef]) -> Vec<EffectRef>,
    ) -> TypeId {
        let mut vars: IndexSet<EffectRef> = IndexSet::default();
        self.zip_rows(id, id, true, &mut |row, _| {
            vars.extend(row.iter().filter(|e| e.is_var()).cloned());
        });
        let rows: EffectRows = vars
            .into_iter()
            .map(|effect| {
                let row = row_of(self, std::slice::from_ref(&effect));
                (effect.as_var().expect("a variable"), row)
            })
            .collect();
        self.substitute_effect_rows(id, &rows)
    }

    /// How many variables a question has read so far, to pass to
    /// [`Self::close_effect_rows_read_since`].
    pub fn effect_vars_read(&self) -> usize {
        self.read_effect_vars.count()
    }

    /// Close at `closing` each variable first read after `count` were.
    pub fn close_effect_rows_read_since(&mut self, count: usize, closing: &RowClosing) {
        for var in self.read_effect_vars.since(count) {
            self.effect_row_closings
                .entry(var)
                .or_insert_with(|| closing.clone());
        }
    }

    /// Where each variable a question read was closed: the expression whose
    /// resolution read it, or, for a read outside any expression, the closure
    /// literal that minted it.
    pub fn effect_row_closings(&self) -> IndexMap<RowVar, RowClosing> {
        self.read_effect_vars
            .all()
            .into_iter()
            .map(|var| {
                let closing = self
                    .effect_row_closings
                    .get(&var)
                    .unwrap_or(&self.early_effect_sites[&var])
                    .clone();
                (var, closing)
            })
            .collect()
    }

    /// Record the slot `id` stands for, for diagnostics. Called on every mint,
    /// `None` included: ids restart per module, so a reused id must not read
    /// its last holder's name.
    pub fn set_infer_var_name(&mut self, id: InferVarId, name: Option<String>) {
        match name {
            Some(name) => self.infer_var_names.insert(id, name),
            None => self.infer_var_names.swap_remove(&id),
        };
    }

    /// How `id` reads in a message: its slot's name, else its own.
    fn infer_var_name(&self, id: InferVarId) -> String {
        self.infer_var_names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| id.to_string())
    }

    /// Create a type pack parameter (e.g., `..T` in `fn foo<..T>(x: [..T])`)
    pub fn make_type_pack(&mut self, owner: DefId, name: String, index: u32) -> TypeId {
        let id = TypeParamId { owner, index };
        self.name_param(id, name);
        self.intern(ResolvedType::TypePack {
            id,
            mapped_elem: None,
        })
    }

    /// What `for let v of iterable` binds `v` to, `iterable` being a tuple
    /// that carries a pack, and whether it reads through a reference
    /// (`for v of &[..T]` binds `&T_k`). A mapped pack binds its mapped
    /// element. A `.zip()` binds its one element, the pair `[..A, ..B]`, whose
    /// packs sit a level down. `None` where `iterable` is no tuple.
    pub fn pack_walk_binding(&mut self, iterable: TypeId, walk: u32) -> Option<(TypeId, bool)> {
        let (elems, by_ref) = self.as_tuple_through_ref(iterable)?;
        let element = match self.pack_in(&elems) {
            Some(pack) => self.pack_step_type(pack, walk),
            None => elems[0],
        };
        let bound = if by_ref {
            self.make_ref(element)
        } else {
            element
        };
        Some((bound, by_ref))
    }

    /// The pack among a tuple's `elems`.
    pub fn pack_in(&self, elems: &[TypeId]) -> Option<TypeId> {
        elems.iter().copied().find(|&e| self.is_type_pack(e))
    }

    /// The type one step of walk `walk` over `pack` binds: a mapped pack's
    /// (`[..Option<F>]`) mapped element, or an element of an identity pack.
    pub fn pack_step_type(&mut self, pack: TypeId, walk: u32) -> TypeId {
        match self.get(pack) {
            ResolvedType::TypePack {
                mapped_elem: Some(elem),
                ..
            } => *elem,
            _ => self.make_pack_element(pack, walk),
        }
    }

    /// The `Holes` tuple of a template whose holes have types `holes`. A hole
    /// typed by a pack holds one step of a walk over it, where a pack in a
    /// tuple would splice the whole of it. A pack names the element of the
    /// walk unrolling substitutes it in, which is the outermost one.
    pub fn template_holes_tuple(&mut self, holes: &[TypeId]) -> TypeId {
        let elems: Vec<TypeId> = holes
            .iter()
            .map(|&hole| {
                if self.is_type_pack(hole) {
                    self.pack_step_type(hole, 0)
                } else {
                    hole
                }
            })
            .collect();
        self.make_tuple(elems)
    }

    pub fn make_pack_element(&mut self, pack: TypeId, walk: u32) -> TypeId {
        assert!(self.is_type_pack(pack), "a pack element names a type pack");
        self.intern(ResolvedType::PackElement { pack, walk })
    }

    /// Where `pack` is a mapped pack whose element does not mention it, the
    /// identity pack driving its length and the one type every element is.
    pub fn repeated_element(&mut self, pack: TypeId) -> Option<(TypeId, TypeId)> {
        let ResolvedType::TypePack {
            id,
            mapped_elem: Some(element),
            ..
        } = *self.get(pack)
        else {
            return None;
        };
        if self.mentions_param(element, id) {
            return None;
        }
        Some((self.plain_pack(pack), element))
    }

    /// Whether `ty` (recursively) names the error type: a diagnostic already
    /// covers it.
    pub fn mentions_error(&self, ty: TypeId) -> bool {
        ty == Self::ERROR || self.any_constituent(ty, &mut |t| self.mentions_error(t))
    }

    /// The one type every element of the run `pack` stands for is, where the
    /// run repeats one: a declared repeat, or a variable standing for it.
    pub fn run_element(&mut self, pack: TypeId) -> Option<TypeId> {
        if let Some((_, element)) = self.repeated_element(pack) {
            return Some(element);
        }
        self.pack_var_run(pack).and_then(|(_, element)| element)
    }

    /// Whether `ty` (recursively) mentions parameter `param`, projections
    /// included.
    pub fn mentions_param(&self, ty: TypeId, param: TypeParamId) -> bool {
        self.type_param_id(ty) == Some(param)
            || self.any_constituent(ty, &mut |t| self.mentions_param(t, param))
    }

    /// [`Self::mentions_param`], where an associated type projected off
    /// `param` itself does not count, though its arguments do.
    pub fn mentions_param_unprojected(&self, ty: TypeId, param: TypeParamId) -> bool {
        if let ResolvedType::AssocTypeProjection {
            param_id,
            args,
            trait_args,
            assoc_type_bindings,
            ..
        } = self.get(ty)
            && self.type_param_id(*param_id) == Some(param)
        {
            return projection_arguments(args, trait_args)
                .chain(assoc_type_bindings.iter().map(|(_, t)| *t))
                .any(|t| self.mentions_param_unprojected(t, param));
        }
        self.type_param_id(ty) == Some(param)
            || self.any_constituent(ty, &mut |t| self.mentions_param_unprojected(t, param))
    }

    /// Create a mapped type pack: element `i` is `elem[F := F_i]`, where the
    /// pack param may recur in `elem` as a scalar `TypeParam` placeholder.
    /// Drives its arity from pack `id`. See [`ResolvedType::TypePack`].
    pub fn make_mapped_type_pack(&mut self, id: TypeParamId, elem: TypeId) -> TypeId {
        self.declared(id);
        self.intern(ResolvedType::TypePack {
            id,
            mapped_elem: Some(elem),
        })
    }

    /// `id` again, as a parameter its declaration already made.
    pub fn type_param_of(&mut self, id: TypeParamId) -> TypeId {
        self.declared(id);
        self.intern(ResolvedType::TypeParam { id })
    }

    /// `id` again, as an identity pack its declaration already made.
    pub fn type_pack_of(&mut self, id: TypeParamId) -> TypeId {
        self.declared(id);
        self.intern(ResolvedType::TypePack {
            id,
            mapped_elem: None,
        })
    }

    /// Spell the slot `to` a parameter moves into as the parameter itself.
    pub fn move_param(&mut self, from: TypeParamId, to: TypeParamId) {
        let name = self.param_name(from).to_string();
        self.name_param(to, name);
    }

    fn declared(&self, id: TypeParamId) {
        assert!(
            self.param_names.contains_key(&id),
            "a parameter is made again only after its declaration made it: {id:?}"
        );
    }

    /// Which pack `pack` is.
    fn pack_id(&self, pack: TypeId) -> TypeParamId {
        let ResolvedType::TypePack { id, .. } = self.get(pack) else {
            unreachable!("expected a type pack, found {:?}", self.get(pack))
        };
        *id
    }

    /// `pack` mapped through `elem`: the mapped pack of `pack`'s declaration and
    /// slot.
    pub fn map_pack(&mut self, pack: TypeId, elem: TypeId) -> TypeId {
        let id = self.pack_id(pack);
        self.make_mapped_type_pack(id, elem)
    }

    /// The scalar placeholder an identity pack's element stands as: a type
    /// parameter at the pack's declaration and slot, which per-element
    /// substitution binds to `P_k`.
    pub fn pack_placeholder(&mut self, pack: TypeId) -> TypeId {
        let id = self.pack_id(pack);
        self.type_param_of(id)
    }

    /// The identity pack `pack`'s declaration binds at `pack`'s slot.
    pub fn plain_pack(&mut self, pack: TypeId) -> TypeId {
        let id = self.pack_id(pack);
        self.type_pack_of(id)
    }

    /// Create the projection `<param_id as owning_trait<trait_args>>::assoc_name<args>`,
    /// carrying `assoc_type_bindings` as its builder read them. The declaring
    /// trait is required: without it the projection has no identity to compare.
    pub fn make_assoc_type_projection(
        &mut self,
        param_id: TypeId,
        owning_trait: DefId,
        trait_args: Option<Vec<TypeId>>,
        assoc_name: String,
        args: Vec<TypeId>,
        assoc_type_bindings: Vec<(String, TypeId)>,
    ) -> TypeId {
        self.intern(ResolvedType::AssocTypeProjection {
            param_id,
            assoc_name,
            args,
            owning_trait,
            trait_args,
            assoc_type_bindings,
        })
    }

    /// Record what `owning_trait` declares of its associated type `assoc_name`.
    pub fn register_assoc_type_sig(
        &mut self,
        owning_trait: DefId,
        assoc_name: String,
        sig: Arc<AssocTypeSig>,
    ) {
        self.assoc_type_sigs
            .entry(owning_trait)
            .or_default()
            .insert(assoc_name, sig);
    }

    /// What `owning_trait` declares of its associated type `assoc_name`.
    pub fn assoc_type_sig(
        &self,
        owning_trait: DefId,
        assoc_name: &str,
    ) -> Option<&Arc<AssocTypeSig>> {
        self.assoc_type_sigs.get(&owning_trait)?.get(assoc_name)
    }

    /// `refs`, written in `sig`'s trait frame, at a site: `Self` standing for
    /// `base`, each trait parameter for its argument in `trait_args`, the
    /// associated type's own parameters for `args`. Where the site does not
    /// know the trait's arguments, a ref that reads one says nothing there and
    /// is left out: kept bare, it would claim the trait's defaults.
    pub fn instantiate_trait_refs(
        &mut self,
        sig: &AssocTypeSig,
        refs: &[TraitRef],
        base: TypeId,
        trait_args: Option<&[TypeId]>,
        args: &[TypeId],
    ) -> Vec<TraitRef> {
        let frame = self.frame_slots(&sig.frame, base, trait_args.unwrap_or_default());
        let said: Vec<&TraitRef> = refs
            .iter()
            .filter(|written| self.says_at(sig, written, trait_args.is_some()))
            .collect();
        said.into_iter()
            .map(|written| {
                let at_site = written
                    .args
                    .iter()
                    .map(|&arg| {
                        let in_frame = self.substitute_type_params(arg, &frame);
                        self.instantiate_family(sig.owning_trait, &sig.assoc_name, in_frame, args)
                    })
                    .collect();
                TraitRef::new(written.decl, at_site)
            })
            .collect()
    }

    /// Whether `written`, one of `sig`'s refs, says anything at a site that
    /// knows the trait's arguments where `trait_args_known`: one reading them
    /// says nothing where they are not known. The one rule both readings of a
    /// projection's bounds apply.
    pub fn says_at(&self, sig: &AssocTypeSig, written: &TraitRef, trait_args_known: bool) -> bool {
        trait_args_known || !self.reads_trait_params(sig, written)
    }

    /// Whether `written`, one of `sig`'s refs, reads a parameter of the trait
    /// declaring it, and so means nothing where its arguments are unknown.
    pub fn reads_trait_params(&self, sig: &AssocTypeSig, written: &TraitRef) -> bool {
        let params: Vec<TypeId> = sig.frame.params.iter().flatten().copied().collect();
        written
            .args
            .iter()
            .any(|&arg| self.mentions_any(arg, &params))
    }

    /// The substitution reading `frame` at a reference: `Self` as `base`, each
    /// parameter as its argument in `args`, which name a prefix of them.
    pub fn frame_slots(&mut self, frame: &TraitFrame, base: TypeId, args: &[TypeId]) -> TypeArgMap {
        assert!(
            frame.pack.is_some() || args.len() <= frame.params.len(),
            "a trait is reached at no more arguments than it has parameters"
        );
        // Written flat: a pack's run is one tuple.
        let per_param = args_per_param(args, frame.params.len(), frame.pack, |run| {
            self.make_tuple(run)
        });
        let mut slots = IndexMap::from_iter([(self.declared_param(frame.self_param), base)]);
        for (param, arg) in frame.params.iter().zip(per_param) {
            if let (Some(param), Some(arg)) = (param, arg) {
                slots.insert(self.declared_param(*param), arg);
            }
        }
        slots
    }

    /// Which parameter `param`, a declaration's own parameter, is.
    pub fn declared_param(&self, param: TypeId) -> TypeParamId {
        self.type_param_id(param).unwrap_or_else(|| {
            unreachable!("expected a type parameter, found {:?}", self.get(param))
        })
    }

    /// `args` filling `params`, a declaration's own parameters, pairwise.
    /// Parameters past the end of `args` stay unfilled.
    pub fn bind_params(&self, params: &[TypeId], args: &[TypeId]) -> TypeArgMap {
        params
            .iter()
            .zip(args)
            .map(|(&param, &arg)| (self.declared_param(param), arg))
            .collect()
    }

    /// `written`, a reference's arguments to the trait of `frame` reached on
    /// `receiver`, with the defaults filling the rest, each read with `Self`
    /// the receiver and the arguments before it. `None` where a parameter left
    /// out has no default.
    pub fn fill_trait_args(
        &mut self,
        frame: &TraitFrame,
        receiver: TypeId,
        written: &[TypeId],
    ) -> Option<Vec<TypeId>> {
        // Written flat: a pack takes the run past the parameters before it,
        // so only those can be left to a default, and a run is never short.
        let defaulted = frame.pack.unwrap_or(frame.defaults.len());
        let mut filled = written.to_vec();
        for &default in &frame.defaults[written.len().min(defaulted)..defaulted] {
            let slots = self.frame_slots(frame, receiver, &filled);
            filled.push(self.substitute_type_params(default?, &slots));
        }
        Some(filled)
    }

    /// `trait_ref` as a name, its arguments spelled.
    pub fn trait_ref_name(&self, trait_ref: &TraitRef) -> FqTraitName {
        FqTraitName::declared(&self.defs, trait_ref.decl).with_args(
            trait_ref
                .args
                .iter()
                .map(|&arg| self.fq_type_name(arg))
                .collect(),
        )
    }

    /// Whether `a` and `b` project one associated type off one base at one
    /// list of arguments: the same type, whatever bindings each carries from
    /// the frame that built it.
    pub fn projects_alike(&self, a: TypeId, b: TypeId) -> bool {
        match (self.get(a), self.get(b)) {
            (
                ResolvedType::AssocTypeProjection {
                    param_id: base_a,
                    assoc_name: name_a,
                    args: args_a,
                    owning_trait: trait_a,
                    trait_args: trait_args_a,
                    ..
                },
                ResolvedType::AssocTypeProjection {
                    param_id: base_b,
                    assoc_name: name_b,
                    args: args_b,
                    owning_trait: trait_b,
                    trait_args: trait_args_b,
                    ..
                },
            ) => {
                base_a == base_b
                    && name_a == name_b
                    && args_a == args_b
                    && trait_a == trait_b
                    && Self::trait_args_agree(trait_args_a.as_deref(), trait_args_b.as_deref())
            }
            _ => a == b,
        }
    }

    /// The bounds the declaration puts on projection `id` (`type A: Bound`),
    /// read at it: `Self` its base, the trait's parameters its trait arguments,
    /// the family's its arguments. `None` while its signature is still being
    /// built, which a reader inside that build meets.
    pub fn projection_bounds(&mut self, id: TypeId) -> Option<Arc<[TraitRef]>> {
        if let Some(bounds) = self.projection_bounds_cache.get(&id) {
            return Some(Arc::clone(bounds));
        }
        let ResolvedType::AssocTypeProjection {
            param_id,
            assoc_name,
            args,
            owning_trait,
            trait_args,
            ..
        } = self.get(id).clone()
        else {
            panic!(
                "projection_bounds asked of {:?}, not a projection",
                self.get(id)
            );
        };
        let sig = Arc::clone(self.assoc_type_sig(owning_trait, &assoc_name)?);
        let bounds: Arc<[TraitRef]> = self
            .instantiate_trait_refs(&sig, &sig.bounds, param_id, trait_args.as_deref(), &args)
            .into();
        self.projection_bounds_cache.insert(id, Arc::clone(&bounds));
        Some(bounds)
    }

    /// What `<base as owning_trait>::assoc_name<args>` is, or `None` where
    /// nothing binds it.
    pub fn answer_projection(
        &mut self,
        base: TypeId,
        owning_trait: &DefId,
        trait_args: Option<&[TypeId]>,
        assoc_name: &str,
        args: &[TypeId],
    ) -> Option<TypeId> {
        // A blanket over a reference answers whatever the reference points
        // to, so it does not wait for the referent to settle. An impl written
        // for the reference itself outranks it, as it does in dispatch.
        let on_reference = if self.ref_kind(base).is_some() {
            self.resolve_assoc_type_of_trait_at(base, owning_trait, trait_args, assoc_name)
                .or_else(|| self.ref_blanket_projection(base, owning_trait, trait_args, assoc_name))
        } else {
            None
        };
        let family = match on_reference {
            Some(family) => family,
            None if self.projection_base_is_rigid(base) => {
                self.projection_family(base, owning_trait, trait_args, assoc_name)?
            }
            None => return None,
        };
        Some(self.instantiate_family(*owning_trait, assoc_name, family, args))
    }

    /// The binding [`Self::answer_projection`] instantiates, its own
    /// parameters still open.
    fn projection_family(
        &mut self,
        base: TypeId,
        owning_trait: &DefId,
        trait_args: Option<&[TypeId]>,
        assoc_name: &str,
    ) -> Option<TypeId> {
        // An impl on the reference answers first, then the referent's, as
        // method-call auto-deref does: `&mut MyDe` projects `MyDe`'s.
        let concrete = self.peel_refs(base);
        if concrete != base
            && let Some(resolved) =
                self.resolve_assoc_type_of_trait_at(base, owning_trait, trait_args, assoc_name)
        {
            return Some(resolved);
        }
        // A newtype inherits its immediate base's impls, a link at a time as
        // `inheriting` reads them, a generic impl among them: `ByteList`
        // answers `List<u8>`'s `AsSlice::Elem`.
        let mut receiver = concrete;
        loop {
            if let Some(resolved) =
                self.receiver_projection_family(receiver, owning_trait, trait_args, assoc_name)
            {
                return Some(resolved);
            }
            // A scalar primitive's arithmetic is compiler-supplied, so nothing
            // registered its `Output`: it is the receiver itself, a newtype
            // over one included. `v128` is not one — only a lane type's own
            // impl names its output. A right-hand side other than the receiver
            // is its base's impl, unchanged: `Meters: Add<i32>` is `i32`'s.
            if assoc_name == "Output"
                && self.is_scalar_primitive_like(receiver)
                && trait_args.is_none_or(|args| args.iter().all(|&arg| arg == receiver))
            {
                return Some(receiver);
            }
            let ResolvedType::Newtype { base_type, .. } = self.get(receiver) else {
                return None;
            };
            receiver = *base_type;
        }
    }

    /// [`Self::projection_family`] answered by an impl on `receiver` itself.
    fn receiver_projection_family(
        &mut self,
        receiver: TypeId,
        owning_trait: &DefId,
        trait_args: Option<&[TypeId]>,
        assoc_name: &str,
    ) -> Option<TypeId> {
        if let Some(resolved) =
            self.resolve_assoc_type_of_trait_at(receiver, owning_trait, trait_args, assoc_name)
        {
            return Some(resolved);
        }
        // Identity before spelling: a projection that names its trait is
        // answered exactly, so two traits declaring the same associated-type
        // name on one implementor stay apart (WEP-2026-08-12). The name-keyed
        // forms below give up on that case rather than choosing.
        if let Some(resolved) = self.resolve_trait_assoc_type_of_instance(
            receiver,
            owning_trait,
            trait_args,
            assoc_name,
        ) {
            return Some(resolved);
        }
        if let Some(resolved) =
            self.resolve_assoc_type_qualified(receiver, owning_trait, trait_args, assoc_name)
        {
            return Some(resolved);
        }
        self.resolve_generic_assoc_type_mono(receiver, assoc_name)
    }

    /// Register `<concrete_id as trait_ref>::assoc_name` → `resolved_id`: for
    /// `impl Serializer for JsonSerializer`, `"StructSerializer"` →
    /// `JsonStructSerializer`.
    pub fn register_assoc_type_resolution(
        &mut self,
        concrete_id: TypeId,
        trait_ref: TraitRef,
        assoc_name: String,
        resolved_id: TypeId,
    ) {
        let filled = self.filled_trait_args(&trait_ref, concrete_id);
        self.assoc_type_resolutions
            .entry(AssocTypeKey {
                receiver: self.instance_key(concrete_id),
                trait_decl: trait_ref.decl,
                assoc_name,
            })
            .or_default()
            .insert(trait_ref.args, filled, resolved_id, None);
    }

    /// Each associated type `receiver` answers: what synthesis registered for
    /// an open shape, for [`Self::instantiate_assoc_types`] to instantiate at
    /// every shape substituted from it.
    #[must_use]
    pub fn assoc_types_of(&self, receiver: TypeId) -> ReceiverAssocTypes {
        let from = self.instance_key(receiver);
        ReceiverAssocTypes(
            self.assoc_type_resolutions
                .iter()
                .filter(|(key, _)| key.receiver == from)
                .map(|(key, answers)| (key.clone(), answers.clone()))
                .collect(),
        )
    }

    /// Register for `instance` each of `origin`'s associated types under
    /// `substitution`, where `instance` answers none of its own: a literal
    /// writing `instance` gave it its own.
    pub fn instantiate_assoc_types(
        &mut self,
        origin: &ReceiverAssocTypes,
        instance: TypeId,
        substitution: &TypeArgMap,
    ) {
        let to = self.instance_key(instance);
        for (key, answers) in &origin.0 {
            let key = AssocTypeKey {
                receiver: to.clone(),
                ..key.clone()
            };
            if self.assoc_type_resolutions.contains_key(&key) {
                continue;
            }
            let mut subst = |ty: TypeId| self.substitute_type_params(ty, substitution);
            let mut instantiated = AssocAnswers::default();
            for entry in answers.0.iter().cloned() {
                let written = entry.written.into_iter().map(&mut subst).collect();
                let filled = entry
                    .filled
                    .map(|args| args.into_iter().map(&mut subst).collect());
                instantiated.insert(written, filled, subst(entry.answer), entry.impl_def);
            }
            self.assoc_type_resolutions.insert(key, instantiated);
        }
    }

    /// `trait_ref`'s arguments with the trait's defaults filled where it
    /// leaves them out, read with `Self` the `receiver`. `None` where the
    /// trait's frame is not built, or a parameter it leaves out has no
    /// default.
    fn filled_trait_args(&mut self, trait_ref: &TraitRef, receiver: TypeId) -> Option<Vec<TypeId>> {
        let frame = Arc::clone(self.trait_frames.get(&trait_ref.decl)?);
        self.fill_trait_args(&frame, receiver, &trait_ref.args)
    }

    /// Record `trait_`'s frame.
    pub fn register_trait_frame(&mut self, trait_: DefId, frame: Arc<TraitFrame>) {
        self.trait_frames.insert(trait_, frame);
    }

    /// `trait_`'s frame, where it is built.
    pub fn trait_frame(&self, trait_: DefId) -> Option<&Arc<TraitFrame>> {
        self.trait_frames.get(&trait_)
    }

    /// The [`InstanceKey`] of `id`.
    pub fn instance_key(&self, id: TypeId) -> InstanceKey {
        let args = |type_args: &[TypeId]| type_args.iter().map(|a| self.instance_key(*a)).collect();
        match self.get(id) {
            ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args }
            | ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            } if !type_args.is_empty() => InstanceKey::Nominal(*def, args(type_args)),
            ResolvedType::Tuple(elems) if !elems.is_empty() => {
                InstanceKey::Nominal(self.tuple_def(), args(elems))
            }
            ResolvedType::Ref(inner) => InstanceKey::Ref(Box::new(self.instance_key(*inner))),
            ResolvedType::MutRef(inner) => InstanceKey::MutRef(Box::new(self.instance_key(*inner))),
            // A row solved while the bodies are walked is the row the type
            // has, so the key is the function type that writes it.
            ResolvedType::Function {
                is_mut,
                params,
                return_type,
                effects,
            } if effects.iter().any(|e| {
                e.as_var()
                    .is_some_and(|var| self.early_effect_rows.contains_key(&var))
            }) =>
            {
                let solved = ResolvedType::Function {
                    is_mut: *is_mut,
                    params: params.clone(),
                    return_type: *return_type,
                    effects: self.read_effect_row(effects),
                };
                InstanceKey::Other(self.intern_map.get(&solved).copied().unwrap_or(id))
            }
            unerased => InstanceKey::Other(self.intern_map.get(unerased).copied().unwrap_or(id)),
        }
    }

    /// Resolve `<concrete_id as trait_key>::assoc_name` for a caller that knows
    /// which trait the projection came from. Writing no trait arguments, it
    /// names the defaulted instantiation, else what the rest agree on.
    pub fn resolve_assoc_type_of_trait(
        &self,
        concrete_id: TypeId,
        trait_key: &DefId,
        assoc_name: &str,
    ) -> Option<TypeId> {
        self.resolve_assoc_type_of_trait_at(concrete_id, trait_key, None, assoc_name)
    }

    /// [`Self::resolve_assoc_type_of_trait`] for a projection that knows the
    /// arguments its trait is reached at, which pick the impl among several.
    pub fn resolve_assoc_type_of_trait_at(
        &self,
        concrete_id: TypeId,
        trait_key: &DefId,
        trait_args: Option<&[TypeId]>,
        assoc_name: &str,
    ) -> Option<TypeId> {
        // `ReflectNewtype::Base` is the type itself: every newtype carries what
        // it wraps, instantiation included, so reading it there answers for one
        // written `type N = T` and for `N<i32>` alike.
        if assoc_name == REFLECT_NEWTYPE_BASE
            && let ResolvedType::Newtype { base_type, .. } = self.get(concrete_id)
            && self
                .compiler_items()
                .trait_def(CompilerItem::ReflectNewtype)
                == Some(*trait_key)
        {
            return Some(*base_type);
        }
        self.inheriting(concrete_id, |receiver| {
            self.assoc_type_resolutions
                .get(&AssocTypeKey {
                    receiver: self.instance_key(receiver),
                    trait_decl: *trait_key,
                    assoc_name: assoc_name.to_string(),
                })?
                .at(trait_args)
        })
        .or_else(|| self.is_never(concrete_id).then_some(Self::NEVER))
    }

    /// Answer a receiver-keyed lookup, falling back to what a newtype inherits.
    /// A newtype inherits its *immediate* base's impls (WEP 2026-01-29), so the
    /// chain answers a link at a time: a middle link carrying its own impl is
    /// what a jump to the base would step over.
    fn inheriting<T>(&self, receiver: TypeId, lookup: impl Fn(TypeId) -> Option<T>) -> Option<T> {
        let mut current = receiver;
        loop {
            if let Some(found) = lookup(current) {
                return Some(found);
            }
            let ResolvedType::Newtype { base_type, .. } = self.get(current) else {
                return None;
            };
            current = *base_type;
        }
    }

    /// Resolve `assoc_name` on `concrete_id`, qualified by `owning_trait`,
    /// falling back to the unqualified rule where that trait registered nothing.
    // A projection built under a bound can name the trait that *declared* the
    // associated type while the impl registered it under a subtrait.
    pub fn resolve_assoc_type_qualified(
        &self,
        concrete_id: TypeId,
        owning_trait: &DefId,
        trait_args: Option<&[TypeId]>,
        assoc_name: &str,
    ) -> Option<TypeId> {
        if let Some(resolved) =
            self.resolve_assoc_type_of_trait_at(concrete_id, owning_trait, trait_args, assoc_name)
        {
            return Some(resolved);
        }
        self.resolve_assoc_type(concrete_id, assoc_name)
    }

    /// Resolve an associated type named `assoc_name` on `concrete_id`
    /// without naming a trait.
    ///
    /// Answers only when exactly one implemented trait declares the name;
    /// two make it a coin flip, so the caller must qualify with
    /// [`Self::resolve_assoc_type_of_trait`] instead.
    pub fn resolve_assoc_type(&self, concrete_id: TypeId, assoc_name: &str) -> Option<TypeId> {
        self.inheriting(concrete_id, |receiver| {
            let receiver = self.instance_key(receiver);
            one_assoc_answer(
                self.assoc_type_resolutions
                    .iter()
                    .filter(move |(key, _)| {
                        key.receiver == receiver && key.assoc_name == assoc_name
                    })
                    .flat_map(|(_, answers)| answers.tagged()),
            )
        })
    }

    /// Register a generic associated type definition.
    /// E.g., for `impl Iterator for ListIter<T> { type Item = T; }`,
    /// register `(ListIter's ``AstId``, "Item") → TypeParam(0, "T")`, written
    /// over the parameters of `impl_def`, or of `ListIter` itself where `None`.
    ///
    /// Keyed by the declaring [`AstId`](crate::ast::AstId): two modules may
    /// each declare a `Node<T>`, and their definitions must not overwrite one
    /// another.
    pub fn register_generic_assoc_type_def(
        &mut self,
        base_decl: AstId,
        target_ref: Option<RefKind>,
        trait_ref: TraitRef,
        assoc_name: String,
        type_param_id: TypeId,
        impl_def: Option<DefId>,
    ) {
        self.generic_assoc_type_defs
            .entry(GenericAssocTypeKey {
                target_decl: base_decl,
                target_ref,
                trait_decl: trait_ref.decl,
                assoc_name,
            })
            .or_default()
            .insert(trait_ref.args, None, type_param_id, impl_def);
    }

    /// Register what a blanket over a reference to `param` binds `assoc_name`
    /// to: for `impl<I: Iterator> Iterator for &mut I`, `"Item"` → `I::Item`.
    pub fn register_ref_blanket_assoc_type_def(
        &mut self,
        trait_ref: TraitRef,
        target_ref: RefKind,
        assoc_name: String,
        param: TypeId,
        binding: TypeId,
        impl_def: DefId,
    ) {
        let blankets = self
            .ref_blanket_assoc_type_defs
            .entry(RefBlanketAssocTypeKey {
                trait_decl: trait_ref.decl,
                target_ref,
                assoc_name,
            })
            .or_default();
        let def = RefBlanketAssocType {
            trait_args: trait_ref.args,
            param,
            binding,
            impl_def,
        };
        match blankets.iter_mut().find(|known| known.impl_def == impl_def) {
            Some(known) => *known = def,
            None => blankets.push(def),
        }
    }

    /// What a blanket over a reference binds `assoc_name` to for `base`, its
    /// parameter standing for what `base` points to: the blanket whose trait
    /// arguments, defaults filled, are `trait_args`, or else the one a bare
    /// bound names. Blankets that differ only in their bounds answer nothing
    /// here: no bound is checked, so what the elaborator registered for the
    /// reference is the answer.
    fn ref_blanket_projection(
        &mut self,
        base: TypeId,
        owning_trait: &DefId,
        trait_args: Option<&[TypeId]>,
        assoc_name: &str,
    ) -> Option<TypeId> {
        let key = RefBlanketAssocTypeKey {
            trait_decl: *owning_trait,
            target_ref: self.ref_kind(base)?,
            assoc_name: assoc_name.to_string(),
        };
        let blankets = self.ref_blanket_assoc_type_defs.get(&key)?.clone();
        let referent = self.ref_pointee(base)?;
        let mut answers = AssocAnswers::default();
        for def in blankets {
            let substitution = self.bind_params(&[def.param], &[referent]);
            let written: Vec<TypeId> = def
                .trait_args
                .iter()
                .map(|&arg| self.substitute_type_params(arg, &substitution))
                .collect();
            let filled = self.filled_trait_args(
                &TraitRef {
                    decl: *owning_trait,
                    args: written.clone(),
                },
                base,
            );
            let answer = self.substitute_type_params(def.binding, &substitution);
            answers.0.push(AssocAnswer {
                written,
                filled,
                answer,
                impl_def: Some(def.impl_def),
            });
        }
        let at_wanted: Vec<(bool, TypeId)> = answers
            .0
            .iter()
            .filter(|entry| trait_args.is_some() && entry.filled.as_deref() == trait_args)
            .map(|entry| (true, entry.answer))
            .collect();
        if at_wanted.is_empty() {
            answers.bare()
        } else {
            one_assoc_answer(at_wanted.into_iter())
        }
    }

    /// The generic definition of `assoc_name` on `base_decl`, together with
    /// the trait that declares it. `None` when no trait declares the name, or
    /// when two disagree — the same unambiguity rule
    /// [`Self::resolve_assoc_type`] applies to resolved types. With
    /// `type_args`, only an impl whose target binds at them takes part.
    fn generic_assoc_type_def(
        &mut self,
        base_decl: AstId,
        target_ref: Option<RefKind>,
        assoc_name: &str,
        type_args: Option<&[TypeId]>,
    ) -> Option<(DefId, AssocAnswer)> {
        let mut candidates: Vec<(DefId, AssocAnswer)> = self
            .generic_assoc_type_defs
            .iter()
            .filter(|(key, _)| {
                key.target_decl == base_decl
                    && key.target_ref == target_ref
                    && key.assoc_name == assoc_name
            })
            .flat_map(|(key, answers)| answers.0.iter().map(move |entry| (key.trait_decl, entry)))
            .filter(|(_, entry)| type_args.is_none_or(|args| self.entry_reaches(entry, args)))
            .map(|(trait_decl, entry)| (trait_decl, entry.clone()))
            .collect();
        if candidates.iter().any(|(_, entry)| entry.written.is_empty()) {
            candidates.retain(|(_, entry)| entry.written.is_empty());
        }
        // Several traits may declare one name over a single definition —
        // `IterFilter` answers `Item` as both `Iterator` and `IntoIterator` —
        // so the definitions decide agreement. Each impl writes its answer over
        // its own parameters, so the answers are compared at one instance: the
        // call's, else the target one of the impls writes.
        let (trait_decl, last) = candidates.last()?.clone();
        let frame = type_args.map(<[TypeId]>::to_vec).or_else(|| {
            candidates
                .iter()
                .find_map(|(_, entry)| entry.impl_def)
                .map(|def| self.impl_target_args(def).to_vec())
        });
        let Some(frame) = frame else {
            // Every answer is written over the declaration's own parameters.
            return candidates
                .iter()
                .all(|(_, entry)| entry.answer == last.answer)
                .then_some((trait_decl, last));
        };
        let mut answers = candidates.iter().map(|(_, entry)| {
            let slots = self.entry_slots(entry, base_decl, &frame)?;
            Some(self.at_entry(entry, entry.answer, &slots, &frame))
        });
        let first = answers.next()??;
        answers
            .all(|answer| answer == Some(first))
            .then_some((trait_decl, last))
    }

    /// Install the solver elaboration built, or one a body's declarations
    /// extended.
    pub(crate) fn set_solver(&mut self, solver: Arc<SolverBridge>) {
        self.solver = Some(solver);
    }

    /// Take the solver back, so its holder is its only owner while it extends
    /// it.
    pub(crate) fn take_solver(&mut self) -> Option<Arc<SolverBridge>> {
        self.solver.take()
    }

    /// The solver [`Self::set_solver`] installed. Every associated type
    /// resolved through an impl is resolved once elaboration has built it.
    pub(crate) fn solver(&self) -> Arc<SolverBridge> {
        Arc::clone(
            self.solver
                .as_ref()
                .expect("an associated type is resolved through an impl once the solver is built"),
        )
    }

    /// The parameters a generic `entry` is written over, at an instance of
    /// declaration `decl` taking `type_args`, as the solver binds its impl
    /// there; `None` where the impl misses the instance. An impl's parameters
    /// need not stand at the declaration's positions: one is nested in an
    /// argument (`impl<T> Tr for W<List<T>>`), written only in an
    /// `<F: fn(...)>` signature, or projected (`impl<T: Tr<Out = U>, U>`).
    fn entry_slots(
        &mut self,
        entry: &AssocAnswer,
        decl: AstId,
        type_args: &[TypeId],
    ) -> Option<TypeArgMap> {
        let Some(def) = entry.impl_def else {
            return Some(positional_substitution(self.defs().def_at(decl), type_args));
        };
        let solver = self.solver();
        let ask = ImplAsk::Positions(type_args);
        match solver.impl_binding_at(self, None, def, ask) {
            ImplReach::Binds(slots) => Some(slots),
            ImplReach::Misses => None,
        }
    }

    /// [`Self::entry_slots`] of an entry [`Self::entry_reaches`] kept.
    fn reaching_entry_slots(
        &mut self,
        entry: &AssocAnswer,
        decl: AstId,
        type_args: &[TypeId],
    ) -> TypeArgMap {
        self.entry_slots(entry, decl, type_args)
            .expect("an entry kept for reaching the instance binds there")
    }

    /// `type_id`, written over `entry`'s impl, at an instance taking
    /// `type_args`: its parameters filled from `slots`, and each effect
    /// parameter its target writes by the row the instance has there.
    fn at_entry(
        &mut self,
        entry: &AssocAnswer,
        type_id: TypeId,
        slots: &TypeArgMap,
        type_args: &[TypeId],
    ) -> TypeId {
        let filled = self.substitute_type_params(type_id, slots);
        match entry.impl_def {
            Some(def) => {
                let rows = self.impl_effect_binding(def, type_args);
                self.substitute_effect_rows(filled, &rows)
            }
            None => filled,
        }
    }

    /// Whether `entry`'s impl reaches the instance taking `type_args`, as the
    /// solver matches it: `impl<T> Tr for W<List<T>>` answers nothing at
    /// `W<i32>`, nor at `W<?n>` until `?n` is known. An impl whose header is
    /// still being resolved answers nothing
    /// yet, so a header naming its own associated type (`impl Conv<Self::Item>
    /// for X`) finds none.
    fn entry_reaches(&self, entry: &AssocAnswer, type_args: &[TypeId]) -> bool {
        entry.impl_def.is_none_or(|def| {
            let ask = ImplAsk::Positions(type_args);
            self.impl_targets.contains_key(&def)
                && self
                    .solver()
                    .impl_reaches_every_instance_at(self, None, def, ask)
        })
    }

    fn answers_reaching(&self, answers: &AssocAnswers, type_args: &[TypeId]) -> AssocAnswers {
        AssocAnswers(
            answers
                .0
                .iter()
                .filter(|entry| self.entry_reaches(entry, type_args))
                .cloned()
                .collect(),
        )
    }

    /// Register associated-type resolutions for a freshly monomorphized struct:
    /// each definition on `base_decl` is resolved eagerly at `type_args` and
    /// recorded under `concrete_id` for later [`Self::resolve_assoc_type`]
    /// hits.
    pub fn register_monomorphized_assoc_types(
        &mut self,
        concrete_id: TypeId,
        base_decl: AstId,
        type_args: &[TypeId],
    ) {
        let defs: Vec<(DefId, String, AssocAnswer)> = self
            .generic_assoc_type_defs
            .iter()
            .filter(|(key, _)| key.target_decl == base_decl && key.target_ref.is_none())
            .flat_map(|(key, answers)| {
                self.answers_reaching(answers, type_args)
                    .0
                    .into_iter()
                    .map(move |entry| (key.trait_decl, key.assoc_name.clone(), entry))
            })
            .collect();
        for (trait_decl, assoc_name, entry) in defs {
            let slots = self.reaching_entry_slots(&entry, base_decl, type_args);
            // The header's arguments are written over the impl's parameters too.
            let args = entry
                .written
                .iter()
                .map(|&arg| self.at_entry(&entry, arg, &slots, type_args))
                .collect();
            let trait_ref = TraitRef::new(trait_decl, args);
            let resolved = self.at_entry(&entry, entry.answer, &slots, type_args);
            if self.binding_is_concrete(resolved) {
                self.register_assoc_type_resolution(concrete_id, trait_ref, assoc_name, resolved);
            }
        }
    }

    /// The type arguments a nominal instantiation binds to its declaration's
    /// parameters — the companion to [`Self::decl_of_type`], which names the
    /// declaration. Every query that reasons "declaration plus arguments" asks
    /// here, so each shape is handled once.
    ///
    /// `Array<T>` is declared definitionless, so it interns as a `BuiltinArray`
    /// carrying its element type alone.
    pub fn nominal_type_args(&self, type_id: TypeId) -> Option<Vec<TypeId>> {
        if let Some((_, type_args)) = self.instance_parts(type_id) {
            return Some(type_args.to_vec());
        }
        match self.get(type_id) {
            ResolvedType::BuiltinArray(arg) | ResolvedType::Shared(arg) => Some(vec![*arg]),
            _ => None,
        }
    }

    /// The arguments `type_id`'s own declaration is instantiated with, a
    /// newtype's included: what an `impl` header naming that declaration binds.
    /// [`Self::nominal_type_args`] leaves a newtype out, since a newtype's
    /// representation is its base's.
    pub fn declared_type_args(&self, type_id: TypeId) -> Option<Vec<TypeId>> {
        match self.get(type_id) {
            ResolvedType::Newtype { type_args, .. } => Some(type_args.clone()),
            _ => self.nominal_type_args(type_id),
        }
    }

    /// Monomorphization-time associated-type resolution for a generic instance:
    /// the impl's definition substituted through [`Self::substitute_type_params`],
    /// so a composite or nested definition (`&T`, `I::Item`) becomes fully
    /// concrete one level per recursion.
    pub fn resolve_generic_assoc_type_mono(
        &mut self,
        concrete_id: TypeId,
        assoc_name: &str,
    ) -> Option<TypeId> {
        self.resolve_generic_assoc_type_of_owner(concrete_id, assoc_name)
            .map(|(_, resolved)| resolved)
    }

    /// Whether the declaration behind `type_id` can be reflected — every
    /// declaration but a sealed member handle.
    ///
    /// The bound check and reflect synthesis both read this, so synthesis
    /// covers exactly what the bound accepts without a demand channel between
    /// them.
    pub fn is_reflect_eligible(&self, type_id: TypeId) -> bool {
        !self
            .decl_of_type(type_id)
            .is_some_and(|decl| self.is_sealed_reflect_member(decl))
    }

    /// Whether a generic definition of `assoc_name` is registered for the
    /// declaration behind `type_id` — i.e. the generic type carries a
    /// synthesized impl binding that associated type.
    pub fn has_generic_assoc_type_def(&mut self, type_id: TypeId, assoc_name: &str) -> bool {
        let ref_kind = self.ref_kind(type_id);
        self.decl_of_type(type_id).is_some_and(|decl| {
            self.generic_assoc_type_def(decl, ref_kind, assoc_name, None)
                .is_some()
        })
    }

    /// [`Self::has_generic_assoc_type_def`] for a caller that already holds the
    /// declaring [`AstId`](crate::ast::AstId) of a type it names bare.
    pub fn has_generic_assoc_type_def_for_decl(&mut self, decl: AstId, assoc_name: &str) -> bool {
        self.generic_assoc_type_def(decl, None, assoc_name, None)
            .is_some()
    }

    /// Resolve an associated type of `concrete_id`: the resolution registered
    /// for it, a plain type's or one monomorphization registered for an
    /// instance, else the generic impl's definition substituted, which serves
    /// an instance monomorphization has not reached.
    pub fn resolve_assoc_type_of_instance(
        &mut self,
        concrete_id: TypeId,
        assoc_name: &str,
    ) -> Option<TypeId> {
        self.resolve_assoc_type_of_owner(concrete_id, assoc_name)
            .map(|(_, resolved)| resolved)
    }

    /// [`Self::resolve_assoc_type_of_instance`] with the trait whose impl binds
    /// it, which says how many arguments its own parameters take.
    pub fn resolve_assoc_type_of_owner(
        &mut self,
        concrete_id: TypeId,
        assoc_name: &str,
    ) -> Option<(DefId, TypeId)> {
        // Traits agreeing on the answer agree on the type, so any of them names
        // its owner: the answer mentions the parameters of one family at most.
        let resolved = self.inheriting(concrete_id, |receiver| {
            let receiver = self.instance_key(receiver);
            let candidates = self
                .assoc_type_resolutions
                .iter()
                .filter(move |(key, _)| key.receiver == receiver && key.assoc_name == assoc_name)
                .flat_map(|(key, answers)| {
                    answers
                        .tagged()
                        .map(|(bare, answer)| (bare, (key.trait_decl, answer)))
                });
            let answer = one_assoc_answer(candidates.clone().map(|(bare, (_, a))| (bare, a)))?;
            candidates
                .map(|(_, candidate)| candidate)
                .find(|&(_, a)| a == answer)
        });
        resolved.or_else(|| self.resolve_generic_assoc_type_of_owner(concrete_id, assoc_name))
    }

    /// [`Self::resolve_generic_assoc_type_mono`] with the trait whose generic
    /// impl binds it.
    pub fn resolve_generic_assoc_type_of_owner(
        &mut self,
        concrete_id: TypeId,
        assoc_name: &str,
    ) -> Option<(DefId, TypeId)> {
        let type_args = self.nominal_type_args(concrete_id)?;
        let decl = self.decl_of_type(concrete_id)?;
        let (owner, entry) = self.generic_assoc_type_def(
            decl,
            self.ref_kind(concrete_id),
            assoc_name,
            Some(&type_args),
        )?;
        let slots = self.reaching_entry_slots(&entry, decl, &type_args);
        Some((
            owner,
            self.at_entry(&entry, entry.answer, &slots, &type_args),
        ))
    }

    /// [`Self::resolve_assoc_type_of_instance`] for a caller that knows which
    /// trait declares the associated type. The untyped form scans every trait
    /// and gives up when two disagree, so a name several traits share — the
    /// reflection kinds all spell their member channel `Members` — is only
    /// unambiguous here. `trait_args`, where known, pick the impl among the
    /// trait's instantiations, as [`Self::resolve_assoc_type_of_trait_at`]
    /// does.
    pub fn resolve_trait_assoc_type_of_instance(
        &mut self,
        concrete_id: TypeId,
        trait_key: &DefId,
        trait_args: Option<&[TypeId]>,
        assoc_name: &str,
    ) -> Option<TypeId> {
        if let Some(resolved) =
            self.resolve_assoc_type_of_trait_at(concrete_id, trait_key, trait_args, assoc_name)
        {
            return Some(resolved);
        }
        let decl = self.decl_of_type(concrete_id)?;
        // A declaration taking no parameters is no instance, and its impls
        // read no arguments off it.
        let type_args = self.nominal_type_args(concrete_id).unwrap_or_default();
        let answers = self.answers_reaching(
            self.generic_assoc_type_defs.get(&GenericAssocTypeKey {
                target_decl: decl,
                target_ref: self.ref_kind(concrete_id),
                trait_decl: *trait_key,
                assoc_name: assoc_name.to_string(),
            })?,
            &type_args,
        );
        // A generic impl records the arguments it writes, which may read its
        // own parameters (`impl<T> Mix<T> for G<T>`), so each is compared at
        // the instance's arguments, defaults filled as `wanted`'s are.
        // A slot only the trait reference binds (`T` in `impl<T> Tr<T> for
        // Host`) is read off `wanted`.
        let reached = trait_args.and_then(|wanted| {
            answers.0.iter().find_map(|entry| {
                let slots = match entry.impl_def {
                    Some(def) => {
                        let ask = ImplAsk::Whole {
                            receiver: Some(concrete_id),
                            trait_args: wanted,
                        };
                        let solver = self.solver();
                        let bound = solver.impl_binding_at(self, None, def, ask);
                        match bound {
                            ImplReach::Binds(slots) => slots,
                            ImplReach::Misses => return None,
                        }
                    }
                    None => self.reaching_entry_slots(entry, decl, &type_args),
                };
                let at = TraitRef::new(
                    *trait_key,
                    entry
                        .written
                        .iter()
                        .map(|&arg| self.at_entry(entry, arg, &slots, &type_args))
                        .collect(),
                );
                self.filled_trait_args(&at, concrete_id)
                    .is_some_and(|filled| filled == wanted)
                    .then(|| self.at_entry(entry, entry.answer, &slots, &type_args))
            })
        });
        if reached.is_some() {
            return reached;
        }
        let entry = answers.bare_entry()?.clone();
        let slots = self.reaching_entry_slots(&entry, decl, &type_args);
        Some(self.at_entry(&entry, entry.answer, &slots, &type_args))
    }

    /// [`Self::substitute_type_params`] with `args` filling `owner`'s
    /// parameters in declaration order.
    pub fn substitute_positional(
        &mut self,
        type_id: TypeId,
        owner: DefId,
        args: &[TypeId],
    ) -> TypeId {
        self.substitute_type_params(type_id, &positional_substitution(owner, args))
    }

    /// Substitute `TypeParam`s and `TypePack`s in `type_id`, descending
    /// through every container form, expanding a `TypePack` inside a tuple, and
    /// resolving an `AssocTypeProjection` once its parameter turns concrete.
    /// A parameter `substitution` misses stays put, so callers can substitute
    /// partially during inference.
    pub fn substitute_type_params(&mut self, type_id: TypeId, substitution: &TypeArgMap) -> TypeId {
        self.substitute_type_params_with(type_id, substitution, &SlotProjections::default())
    }

    /// [`Self::substitute_type_params`], additionally answering the
    /// projections rooted at a slot.
    ///
    /// A declaration frame is abstract over its slots *and* over what
    /// `Self::X` means. Only the use site knows the second — it is written at
    /// the caller — so it supplies the answers here.
    pub fn substitute_type_params_with(
        &mut self,
        type_id: TypeId,
        substitution: &TypeArgMap,
        projections: &SlotProjections,
    ) -> TypeId {
        self.substitute_type_params_moving(type_id, substitution, projections, &NO_RENAMES)
    }

    /// [`Self::substitute_type_params_with`], moving each parameter `renames`
    /// names and `substitution` does not fill to its new place in the same
    /// pass.
    pub fn substitute_type_params_moving(
        &mut self,
        type_id: TypeId,
        substitution: &TypeArgMap,
        projections: &SlotProjections,
        renames: &IndexMap<TypeParamId, TypeParamId>,
    ) -> TypeId {
        self.subst_rec(
            type_id,
            &Leaves {
                params: substitution,
                projections,
                renames,
                ..Leaves::NONE
            },
        )
    }

    /// Substitute solved inference variables into `type_id`.
    ///
    /// The flexible counterpart of [`Self::substitute_type_params`]: that one
    /// fills a declaration's slots positionally, this one answers variables the
    /// solver has determined. They share one traversal, differing only in which
    /// leaf they replace.
    pub fn substitute_infer_vars(
        &mut self,
        type_id: TypeId,
        solutions: &IndexMap<InferVarId, TypeId>,
    ) -> TypeId {
        self.subst_rec(
            type_id,
            &Leaves {
                vars: solutions,
                ..Leaves::NONE
            },
        )
    }

    /// `type_id` with each type `replacements` names replaced by its value,
    /// wherever it stands.
    pub fn replace_subterms(
        &mut self,
        type_id: TypeId,
        replacements: &IndexMap<TypeId, TypeId>,
    ) -> TypeId {
        self.subst_rec(
            type_id,
            &Leaves {
                subterms: replacements,
                ..Leaves::NONE
            },
        )
    }

    /// `type_id` with each effect parameter or variable `rows` names replaced
    /// by its row, wherever a function type in it carries one.
    pub fn substitute_effect_rows(&mut self, type_id: TypeId, rows: &EffectRows) -> TypeId {
        self.subst_rec(
            type_id,
            &Leaves {
                rows,
                ..Leaves::NONE
            },
        )
    }

    /// `type_id` once the effect check is done: each variable replaced by
    /// what [`Self::solved_effect_rows`] answered for it.
    pub fn close_type(&mut self, type_id: TypeId, rows: &EffectRows) -> TypeId {
        assert!(self.effect_vars_solved);
        self.substitute_effect_rows(type_id, rows)
    }

    /// A declared type with each effect parameter its rows name replaced by a
    /// fresh variable, for the effect check to solve at one use. Applied
    /// before its type arguments are, which may name the use site's own.
    pub fn instantiate_effect_params(&mut self, type_id: TypeId) -> TypeId {
        let mut params = IndexSet::default();
        self.effect_params_in(type_id, &mut params);
        let rows = self.fresh_effect_vars(params.iter());
        self.substitute_effect_rows(type_id, &rows)
    }

    /// A fresh variable for each of the effect parameters `params`, or none
    /// once the effect check has solved the variables: no check is left to
    /// solve a new one.
    pub fn fresh_effect_vars<'p>(
        &mut self,
        params: impl IntoIterator<Item = &'p EffectParam>,
    ) -> EffectRows {
        if self.effect_vars_solved {
            return EffectRows::default();
        }
        params
            .into_iter()
            .map(|param| (RowVar::Param(param.binder), vec![self.mint_effect_var()]))
            .collect()
    }

    /// The effect parameters impl block `def`'s target writes in its function
    /// types' rows, which [`Self::impl_effect_binding`] binds.
    pub fn impl_effect_params(&self, def: DefId) -> Vec<EffectParam> {
        let mut params = IndexSet::default();
        for &written in self.impl_target_args(def) {
            self.effect_params_in(written, &mut params);
        }
        params.into_iter().collect()
    }

    /// What the effect parameters an impl's target writes in its function
    /// types' rows stand for at a receiver with `receiver_args`: the row the
    /// receiver's argument has at the same place, less what the target names
    /// outright there.
    pub fn impl_effect_binding(&self, def: DefId, receiver_args: &[TypeId]) -> EffectRows {
        self.call_effect_binding(self.impl_target_args(def), receiver_args)
    }

    /// What each of the effect parameters `params` stands for where `declared`
    /// meets `actual`: the row `actual` has at the same place, less what
    /// `declared` names outright there. A parameter no row reaches is empty.
    pub fn effect_binding(
        &self,
        declared: TypeId,
        actual: TypeId,
        params: &[EffectParam],
    ) -> EffectRows {
        let mut rows: EffectRows = params
            .iter()
            .map(|param| (RowVar::Param(param.binder), Vec::new()))
            .collect();
        self.bind_rows(declared, actual, &mut rows);
        rows.retain(|var, _| {
            params
                .iter()
                .any(|param| *var == RowVar::Param(param.binder))
        });
        rows
    }

    /// What each effect parameter a callee's `declared` parameter types name
    /// stands for where the call's argument types `actual` meet them.
    pub fn call_effect_binding(&self, declared: &[TypeId], actual: &[TypeId]) -> EffectRows {
        let mut rows = EffectRows::default();
        for (&declared, &actual) in declared.iter().zip(actual) {
            self.bind_rows(declared, actual, &mut rows);
        }
        rows
    }

    /// `trait_` with each parameter or variable `rows` names, in any of its
    /// arguments' rows, replaced by its row.
    #[must_use]
    pub fn trait_at_rows(trait_: &FqTraitName, rows: &EffectRows) -> FqTraitName {
        let leaves = Leaves {
            rows,
            ..Leaves::NONE
        };
        trait_.map_rows(&|row| leaves.row(row))
    }

    /// [`Self::call_effect_binding`] for one written type beside the type
    /// that meets it. Where `written` names a parameter, the actual row is read
    /// through its variables first, so one solved to an effect `written` names
    /// outright adds nothing; a row meeting no parameter is not read, which
    /// would close it.
    fn bind_rows(&self, written: TypeId, actual: TypeId, rows: &mut EffectRows) {
        self.zip_rows(written, actual, true, &mut |we, ae| {
            if !we.iter().any(EffectRef::is_param) {
                return;
            }
            let met: Vec<EffectRef> = self
                .read_effect_row(ae)
                .into_iter()
                .filter(|e| !e.named_outright_in(we))
                .collect();
            for param in we.iter().filter_map(EffectRef::as_param) {
                let row = rows.entry(RowVar::Param(param.binder)).or_default();
                for e in &met {
                    if !row.contains(e) {
                        row.push(e.clone());
                    }
                }
            }
        });
    }

    /// Walk a declared type beside a type that meets it, calling `each` with
    /// every function type's row in `declared` and the same row in `actual`.
    /// A function's parameters are walked only `through_params`: a value
    /// hands its row on everywhere else, and there the row flows the other way.
    pub fn zip_rows(
        &self,
        declared: TypeId,
        actual: TypeId,
        through_params: bool,
        each: &mut impl FnMut(&[EffectRef], &[EffectRef]),
    ) {
        self.zip_rows_crossing(declared, actual, through_params, &mut Vec::new(), each);
    }

    /// [`Self::zip_rows`], `crossing` the closure-bound parameters whose
    /// bounds the walk is inside. A bound may name its own parameter
    /// (`F: fn(F)`), so one met again stands for itself.
    fn zip_rows_crossing(
        &self,
        declared: TypeId,
        actual: TypeId,
        through_params: bool,
        crossing: &mut Vec<TypeParamId>,
        each: &mut impl FnMut(&[EffectRef], &[EffectRef]),
    ) {
        let depth = crossing.len();
        let all = |d: &[TypeId], a: &[TypeId], crossing: &mut Vec<_>, each: &mut _| {
            for (&d, &a) in d.iter().zip(a) {
                self.zip_rows_crossing(d, a, through_params, crossing, each);
            }
        };
        // Two instances of one newtype meet at their own arguments, which a
        // row may sit in that the base never mentions.
        if let (
            ResolvedType::Newtype {
                def: dd,
                type_args: da,
                ..
            },
            ResolvedType::Newtype {
                def: ad,
                type_args: aa,
                ..
            },
        ) = (self.get(declared), self.get(actual))
            && dd == ad
            && !da.is_empty()
        {
            all(da, aa, crossing, each);
            return;
        }
        // A parameter bounded `<F: fn(...)>` carries its rows in the bound,
        // which the argument's own function type fits under. Each side is
        // read through its own bound before either is marked crossed.
        let through_bound = |ty: TypeId| {
            let head = self.representation_head(ty);
            self.type_param_id(head)
                .filter(|id| !crossing.contains(id))
                .and_then(|id| Some((self.declared_fn_bound(id)?, id)))
                .map_or((head, None), |(bound, id)| (bound, Some(id)))
        };
        let (declared, declared_crossed) = through_bound(declared);
        let (actual, actual_crossed) = through_bound(actual);
        crossing.extend(declared_crossed);
        crossing.extend(actual_crossed);
        match (self.get(declared), self.get(actual)) {
            (
                ResolvedType::Function {
                    params: dp,
                    return_type: dr,
                    effects: de,
                    ..
                },
                ResolvedType::Function {
                    params: ap,
                    return_type: ar,
                    effects: ae,
                    ..
                },
            ) => {
                each(de, ae);
                if through_params {
                    all(dp, ap, crossing, each);
                }
                all(&[*dr], &[*ar], crossing, each);
            }
            (
                ResolvedType::Ref(d)
                | ResolvedType::MutRef(d)
                | ResolvedType::Shared(d)
                | ResolvedType::BuiltinArray(d),
                ResolvedType::Ref(a)
                | ResolvedType::MutRef(a)
                | ResolvedType::Shared(a)
                | ResolvedType::BuiltinArray(a),
            ) => all(&[*d], &[*a], crossing, each),
            _ => {
                if let (Some(d), Some(a)) = (
                    self.generic_type_args(declared),
                    self.generic_type_args(actual),
                ) {
                    all(&d, &a, crossing, each);
                }
            }
        }
        crossing.truncate(depth);
    }

    /// Every effect parameter named in a row of `type_id` that
    /// [`Self::zip_rows`] reaches: those an argument's type can determine, and
    /// no other.
    pub fn effect_params_in(&self, type_id: TypeId, out: &mut IndexSet<EffectParam>) {
        self.zip_rows(type_id, type_id, true, &mut |row, _| {
            out.extend(row.iter().filter_map(EffectRef::as_param).cloned());
        });
    }

    /// `owning_trait`'s generic associated type `assoc_name`, bound to
    /// `family`, at a projection's `args`: each of that family's
    /// [`ResolvedType::AssocParam`]s replaced by the argument at its index.
    /// Another family's parameters, which `family` may mention, stay.
    pub fn instantiate_family(
        &mut self,
        owning_trait: DefId,
        assoc_name: &str,
        family: TypeId,
        args: &[TypeId],
    ) -> TypeId {
        self.subst_rec(
            family,
            &Leaves {
                family: Some(FamilyAt {
                    owning_trait,
                    assoc_name,
                    args,
                }),
                ..Leaves::NONE
            },
        )
    }

    /// [`Self::instantiate_family`] at arguments given as names, for a reader
    /// that names types without interning them, as mangling does: each
    /// parameter replaced by its argument, all at once.
    pub fn family_name_at(
        &self,
        owning_trait: DefId,
        assoc_name: &str,
        family: TypeId,
        args: &[FqTypeName],
    ) -> FqTypeName {
        let mut params = Vec::new();
        self.collect_assoc_params(family, &mut params);
        let at_args: IndexMap<FqTypeName, FqTypeName> = params
            .into_iter()
            .filter_map(|param| {
                let index = self.family_param_index(param, owning_trait, assoc_name)?;
                Some((self.fq_type_name(param), args[index as usize].clone()))
            })
            .collect();
        self.fq_type_name(family)
            .rewrite(&|node| at_args.get(node).cloned())
    }

    /// The position of `id` among `owning_trait`'s `assoc_name` parameters, or
    /// `None` where it is no parameter of that family.
    fn family_param_index(&self, id: TypeId, owning_trait: DefId, assoc_name: &str) -> Option<u32> {
        match self.get(id) {
            ResolvedType::AssocParam(param)
                if param.owning_trait == owning_trait && param.assoc_name == assoc_name =>
            {
                Some(param.index)
            }
            _ => None,
        }
    }

    fn collect_assoc_params(&self, id: TypeId, out: &mut Vec<TypeId>) {
        if let ResolvedType::AssocParam { .. } = self.get(id) {
            if !out.contains(&id) {
                out.push(id);
            }
            return;
        }
        self.any_constituent(id, &mut |t| {
            self.collect_assoc_params(t, out);
            false
        });
    }

    /// Push to `out` what the pack variable `var`, answered with `answer`,
    /// stands for in a tuple: each element of a tuple answer, mapped through
    /// `mapped_elem`, or the variable whose class it joined, still a pack.
    fn splice_pack_var(
        &mut self,
        var: InferVarId,
        mapped_elem: Option<TypeId>,
        answer: TypeId,
        leaves: &Leaves<'_>,
        out: &mut Vec<TypeId>,
    ) {
        let each = |this: &mut Self, element: TypeId| match mapped_elem {
            Some(elem) => {
                let mut vars = leaves.vars.clone();
                vars.insert(var, element);
                this.subst_rec(
                    elem,
                    &Leaves {
                        vars: &vars,
                        ..*leaves
                    },
                )
            }
            None => element,
        };
        if self.is_infer_var(answer) {
            let mapped_elem = mapped_elem.map(|_| each(self, answer));
            out.push(self.make_pack_var(answer, mapped_elem));
            return;
        }
        // An error says nothing of the run's length, so it maps to no element.
        if answer == Self::ERROR {
            out.push(answer);
            return;
        }
        for element in self.elem_types_or_self(answer) {
            out.push(each(self, element));
        }
    }

    /// The shared traversal behind [`Self::substitute_type_params_with`],
    /// [`Self::substitute_infer_vars`] and [`Self::instantiate_family`].
    fn subst_rec(&mut self, type_id: TypeId, leaves: &Leaves<'_>) -> TypeId {
        if leaves.is_empty() {
            return type_id;
        }
        if !leaves.subterms.is_empty()
            && let Some(&replaced) = leaves.subterms.get(&type_id)
        {
            return replaced;
        }
        match self.get(type_id).clone() {
            ResolvedType::TypeParam { id } => match leaves.params.get(&id) {
                Some(&filled) => filled,
                None => match leaves.renames.get(&id) {
                    Some(&moved) => self.type_param_of(moved),
                    None => type_id,
                },
            },
            ResolvedType::TypePack { id, mapped_elem } => match leaves.params.get(&id) {
                Some(&filled) => filled,
                None => match (leaves.renames.get(&id), mapped_elem) {
                    (Some(&moved), Some(elem)) => {
                        let elem = self.subst_rec(elem, leaves);
                        self.make_mapped_type_pack(moved, elem)
                    }
                    (Some(&moved), None) => self.type_pack_of(moved),
                    // A mapped pack the substitution leaves keeps its length,
                    // its element substituted.
                    (None, Some(elem)) => {
                        let substituted = self.subst_rec(elem, leaves);
                        if substituted == elem {
                            type_id
                        } else {
                            self.make_mapped_type_pack(id, substituted)
                        }
                    }
                    (None, None) => type_id,
                },
            },
            // Unrolling its walk fills the element's slot; a renaming into
            // another pack keeps it an element of that pack. Anything else the
            // pack becomes leaves it to its own walk's unroll: an enclosing
            // walk binds the pack to that walk's element.
            ResolvedType::PackElement { pack, walk } => {
                if let Some(&element) = leaves.params.get(&self.pack_id(pack).walk_slot(walk)) {
                    return element;
                }
                let substituted = self.subst_rec(pack, leaves);
                if substituted != pack && self.is_type_pack(substituted) {
                    self.make_pack_element(substituted, walk)
                } else {
                    type_id
                }
            }
            ResolvedType::AssocParam(id) => match leaves.family {
                Some(at)
                    if at.owning_trait == id.owning_trait && at.assoc_name == id.assoc_name =>
                {
                    at.args[id.index as usize]
                }
                _ => type_id,
            },
            ResolvedType::InferVar(var) => leaves.vars.get(&var).copied().unwrap_or(type_id),
            // An answered one is spliced by the tuple holding it.
            ResolvedType::PackVar { var, mapped_elem } => match mapped_elem {
                Some(elem) => {
                    let substituted = self.subst_rec(elem, leaves);
                    if substituted == elem {
                        type_id
                    } else {
                        self.intern(ResolvedType::PackVar {
                            var,
                            mapped_elem: Some(substituted),
                        })
                    }
                }
                None => type_id,
            },
            ResolvedType::BuiltinArray(elem) => {
                let new_elem = self.subst_rec(elem, leaves);
                if new_elem == elem {
                    type_id
                } else {
                    self.intern(ResolvedType::BuiltinArray(new_elem))
                }
            }
            ResolvedType::Shared(held) => {
                let new_held = self.subst_rec(held, leaves);
                if new_held == held {
                    type_id
                } else {
                    self.make_shared(new_held)
                }
            }
            ResolvedType::Ref(inner) => {
                let new_inner = self.subst_rec(inner, leaves);
                if new_inner == inner {
                    type_id
                } else {
                    self.make_ref(new_inner)
                }
            }
            ResolvedType::MutRef(inner) => {
                let new_inner = self.subst_rec(inner, leaves);
                if new_inner == inner {
                    type_id
                } else {
                    self.make_mut_ref(new_inner)
                }
            }
            ResolvedType::Function {
                is_mut,
                params,
                return_type,
                effects,
            } => {
                let new_params: Vec<TypeId> =
                    params.iter().map(|&p| self.subst_rec(p, leaves)).collect();
                let new_return_type = self.subst_rec(return_type, leaves);
                let new_effects = leaves.row(&effects);
                if new_params == params && new_return_type == return_type && new_effects == effects
                {
                    type_id
                } else {
                    self.make_function_with_mut(is_mut, new_params, new_return_type, new_effects)
                }
            }
            // A pack among the elements splices what it stands for.
            ResolvedType::Tuple(elems) => {
                let mut new_elems: Vec<TypeId> = Vec::new();
                for &e in &elems {
                    if let ResolvedType::PackVar { var, mapped_elem } = *self.get(e)
                        && let Some(&answer) = leaves.vars.get(&var)
                    {
                        self.splice_pack_var(var, mapped_elem, answer, leaves, &mut new_elems);
                        continue;
                    }
                    let bound_pack = match self.get(e) {
                        ResolvedType::TypePack {
                            id, mapped_elem, ..
                        } => leaves
                            .params
                            .get(id)
                            .map(|&pack_type| (*id, *mapped_elem, pack_type)),
                        _ => None,
                    };
                    let Some((pack, mapped_elem, pack_type)) = bound_pack else {
                        new_elems.push(self.subst_rec(e, leaves));
                        continue;
                    };
                    // A use site's variable for the pack: the tuple it is
                    // answered with is spliced then.
                    if self.is_infer_var(pack_type) {
                        let mapped_elem = mapped_elem.map(|elem| {
                            let mut elem_substitution = leaves.params.clone();
                            elem_substitution.insert(pack, pack_type);
                            self.subst_rec(
                                elem,
                                &Leaves {
                                    params: &elem_substitution,
                                    ..*leaves
                                },
                            )
                        });
                        new_elems.push(self.make_pack_var(pack_type, mapped_elem));
                        continue;
                    }
                    match mapped_elem {
                        // Mapped pack: substitute the element once per source
                        // pack element, binding the pack param to that element
                        // — a constructor map `[..Case<T, P>]` yields
                        // `Case<T, P_k>` at position k; a pack-independent
                        // `..F::method()` repeats its return type `|F|` times.
                        // A pack nothing answered is as unknown mapped as
                        // spliced: no length to repeat.
                        Some(_) if pack_type == Self::UNKNOWN => {
                            new_elems.push(Self::UNKNOWN);
                        }
                        Some(elem) => {
                            for pe in self.elem_types_or_self(pack_type) {
                                let mut elem_substitution = leaves.params.clone();
                                elem_substitution.insert(pack, pe);
                                new_elems.push(self.subst_rec(
                                    elem,
                                    &Leaves {
                                        params: &elem_substitution,
                                        ..*leaves
                                    },
                                ));
                            }
                        }
                        None => new_elems.extend(self.elem_types_or_self(pack_type)),
                    }
                }
                if new_elems == elems {
                    type_id
                } else {
                    self.make_tuple(new_elems)
                }
            }
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            }
            | ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args } => {
                let new_args: Vec<TypeId> = type_args
                    .iter()
                    .map(|&a| self.subst_rec(a, leaves))
                    .collect();
                if new_args == type_args {
                    type_id
                } else {
                    self.make_generic_instance(def, new_args)
                }
            }
            ResolvedType::AssocTypeProjection {
                param_id,
                assoc_name,
                args,
                owning_trait,
                trait_args,
                assoc_type_bindings,
            } => {
                let new_args: Vec<TypeId> =
                    args.iter().map(|&a| self.subst_rec(a, leaves)).collect();
                let new_trait_args: Option<Vec<TypeId>> = trait_args
                    .as_ref()
                    .map(|given| given.iter().map(|&a| self.subst_rec(a, leaves)).collect());
                // The use site's answer wins: a rebuilt projection cannot
                // re-derive what `Self::X` means there.
                if let Some(slot) = self.type_param_id(param_id)
                    && let Some(answer) = leaves.projections.get(&slot).and_then(|answers| {
                        answers
                            .iter()
                            .find(|answer| {
                                answer.owning_trait == owning_trait
                                    && answer.assoc_name == assoc_name
                                    && Self::trait_args_agree(
                                        answer.trait_args.as_deref(),
                                        new_trait_args.as_deref(),
                                    )
                            })
                            .map(|answer| answer.answer)
                    })
                {
                    return self.instantiate_family(owning_trait, &assoc_name, answer, &new_args);
                }
                let substituted_base = self.subst_rec(param_id, leaves);
                // A projection over a projection is answered by what the base
                // carries: `IntoIterator::Iter: Iterator<Item = Self::Item>`
                // makes `C::Iter::Item` the `C::Item` the frame already named.
                if let ResolvedType::AssocTypeProjection {
                    assoc_type_bindings: base_bindings,
                    ..
                } = self.get(substituted_base)
                    && let Some((_, answer)) =
                        base_bindings.iter().find(|(name, _)| *name == assoc_name)
                {
                    let answer = *answer;
                    return self.instantiate_family(owning_trait, &assoc_name, answer, &new_args);
                }
                if let Some(resolved) = self.answer_projection(
                    substituted_base,
                    &owning_trait,
                    new_trait_args.as_deref(),
                    &assoc_name,
                    &new_args,
                ) {
                    return resolved;
                }
                // Bindings are resolved in the same frame as the rest of the
                // signature, so they carry its slots too.
                let mut new_bindings: Vec<(String, TypeId)> =
                    Vec::with_capacity(assoc_type_bindings.len());
                for (name, bound) in &assoc_type_bindings {
                    let substituted = self.subst_rec(*bound, leaves);
                    new_bindings.push((name.clone(), substituted));
                }
                if substituted_base == param_id
                    && new_args == args
                    && new_trait_args == trait_args
                    && new_bindings == assoc_type_bindings
                {
                    type_id
                } else {
                    self.make_assoc_type_projection(
                        substituted_base,
                        owning_trait,
                        new_trait_args,
                        assoc_name,
                        new_args,
                        new_bindings,
                    )
                }
            }
            ResolvedType::Newtype {
                def,
                type_args,
                base_type,
            } => {
                let new_args: Vec<TypeId> = type_args
                    .iter()
                    .map(|&a| self.subst_rec(a, leaves))
                    .collect();
                if new_args == type_args {
                    type_id
                } else {
                    let new_base = self.subst_rec(base_type, leaves);
                    self.make_newtype_instance(def, new_args, new_base)
                }
            }
            ResolvedType::Struct {
                def: StructDef::Anon(id),
                ..
            } => self.subst_anon_shape(type_id, id, leaves),
            // Primitives, Unit, Never, Unknown, Error, Enum, Flags name no
            // parameter.
            _ => type_id,
        }
    }

    /// Create a generic instance (e.g., `Box<i32>`)
    pub fn make_generic_instance(&mut self, def: DefId, type_args: Vec<TypeId>) -> TypeId {
        assert!(
            !self.is_compiler_item(def, CompilerItem::Tuple),
            "a tuple is interned by `make_tuple`"
        );
        let spelling = self.instance_spelling(def, type_args);
        self.intern(spelling)
    }

    /// Create a `List<T>` type.
    pub fn make_list(&mut self, element: TypeId) -> TypeId {
        let def = self
            .compiler_item_def(CompilerItem::List)
            .expect("the List declaration is a registered compiler item");
        self.make_generic_instance(def, vec![element])
    }

    /// Create a `core:linear::ListView<T>` type.
    pub fn make_list_view(&mut self, element: TypeId) -> TypeId {
        let def = self
            .compiler_item_def(CompilerItem::ListView)
            .expect("a `&ListView<T>` parameter's module imports `core:linear`");
        self.make_generic_instance(def, vec![element])
    }

    /// The `T` of a `&ListView<T>`, the parameter type a `ListArg<T>` argument
    /// converts to, or `None` for any other type.
    pub fn list_view_ref_element(&self, id: TypeId) -> Option<TypeId> {
        let ResolvedType::Ref(view) = *self.get(id) else {
            return None;
        };
        if !self.is_compiler_item_type(view, CompilerItem::ListView) {
            return None;
        }
        let args = self.declared_type_args(view)?;
        let [element] = args[..] else {
            unreachable!("`ListView` declares one type parameter");
        };
        Some(element)
    }

    /// Create a `HashMap<K, V>` type — the Wado spelling of CM `map<K, V>`.
    pub fn make_hash_map(&mut self, key: TypeId, value: TypeId) -> TypeId {
        let def = self
            .compiler_item_def(CompilerItem::HashMap)
            .expect("the HashMap declaration is a registered compiler item");
        self.make_generic_instance(def, vec![key, value])
    }

    /// Create the `ByteList` newtype (`type ByteList = List<u8>`).
    pub fn make_byte_list(&mut self) -> TypeId {
        let base = self.make_list(TypeTable::U8);
        let def = self.require_compiler_item_def(CompilerItem::ByteList);
        self.make_newtype(def, base)
    }

    /// Create a newtype wrapping a base type
    pub fn make_newtype(&mut self, def: DefId, base_type: TypeId) -> TypeId {
        self.intern(ResolvedType::Newtype {
            def,
            type_args: Vec::new(),
            base_type,
        })
    }

    /// A generic newtype's instantiation: the declaration with what it was
    /// applied to, so the head stays the one an `impl` header writes.
    pub fn make_newtype_instance(
        &mut self,
        def: DefId,
        type_args: Vec<TypeId>,
        base_type: TypeId,
    ) -> TypeId {
        self.intern(ResolvedType::Newtype {
            def,
            type_args,
            base_type,
        })
    }

    /// Create a flags type (bitmask over u32)
    pub fn make_flags(&mut self, def: DefId) -> TypeId {
        self.intern(ResolvedType::Flags { def })
    }

    /// Map every type, and the members of every declaration and shape, to what
    /// it erases to: from here on the IR holds no newtype and no `flags`. A
    /// cell stays a `Shared<T>` until [`Self::erase_cells`].
    ///
    /// Must be called after monomorphize, whose dispatch reads the identities
    /// this replaces.
    pub fn erase_newtypes_and_flags(&mut self) {
        self.erased = true;
        self.erase_all();
    }

    /// Map every cell to the `&mut T` it is stored as: from here on the IR
    /// holds no `Shared<T>`. Until then `wado lean` tells a cell from a `&mut`.
    pub fn erase_cells(&mut self) {
        assert!(self.erased, "newtypes and flags are erased first");
        self.cells_erased = true;
        self.erasures = TypeMap::default();
        self.erase_all();
    }

    fn erase_all(&mut self) {
        let ids: Vec<TypeId> = self.types.ids().collect();
        for id in ids {
            self.erase_type(id);
        }
        self.erase_member_tables();
    }

    /// Rewrite the members of declarations and shapes to erased ids, keyed by
    /// erased arguments, as the IR's are.
    fn erase_member_tables(&mut self) {
        let fields = std::mem::take(&mut self.struct_field_index);
        for ((def, args), types) in fields {
            let args: Vec<TypeId> = args.iter().map(|&arg| self.erase_type(arg)).collect();
            let types = types.iter().map(|&ty| self.erase_type(ty)).collect();
            self.register_struct_fields(def, args, types);
        }
        let mut cases = std::mem::take(&mut self.variant_case_index);
        for (_, _, payload) in cases.values_mut().flatten() {
            *payload = self.erase_type(*payload);
        }
        self.variant_case_index = cases;
        // A shape keeps its id, so its struct keeps its declaration; two that
        // erase alike stay two structs, as two declarations would.
        let mut shapes = std::mem::take(&mut self.anon_structs);
        for entry in &mut shapes {
            match &mut entry.shape {
                AnonShape::Fields(fields) => {
                    for (_, ty) in fields {
                        *ty = self.erase_type(*ty);
                    }
                }
                AnonShape::Template(shape) => {
                    for hole in &mut shape.holes {
                        hole.ty = self.erase_type(hole.ty);
                    }
                }
                AnonShape::Synthetic(_) => {}
            }
        }
        self.anon_struct_index.clear();
        for (index, entry) in shapes.iter().enumerate() {
            let id = AnonStructId(u32::try_from(index).expect("anon struct space"));
            self.anon_struct_index
                .entry((entry.module.clone(), entry.shape.clone()))
                .or_insert(id);
        }
        self.anon_structs = shapes;
    }

    /// What each effect variable stands for once the effect check has solved
    /// them: what `solved` says, and the empty row for one nothing solved. No
    /// row it answers names a variable.
    pub fn solved_effect_rows(&self, solved: &EffectRows) -> EffectRows {
        let mut rows = solved.clone();
        for id in self.iter_type_ids() {
            self.unsolved_vars_in(id, &mut rows);
        }
        // A solution may name another variable, which stands for what that one
        // is solved to, or for nothing where it is solved nowhere.
        rows.iter()
            .map(|(var, solution)| {
                let mut solved = solve_row(solution, &rows, &mut |_| {});
                solved.retain(|effect| !effect.is_var());
                (*var, solved)
            })
            .collect()
    }

    /// Ends the effect check's part: no variable is minted from here on.
    pub fn close_effect_rows(&mut self) {
        self.effect_vars_solved = true;
    }

    /// Note each effect variable in `id`'s rows that `rows` holds no solution
    /// for, as standing for the empty row.
    fn unsolved_vars_in(&self, id: TypeId, rows: &mut EffectRows) {
        if let ResolvedType::Function { effects, .. } = self.types.get(id).unwrap() {
            for var in effects.iter().filter_map(EffectRef::as_var) {
                rows.entry(var).or_default();
            }
        }
    }

    /// Get the base type if this is a newtype, or None otherwise
    pub fn get_newtype_base(&self, id: TypeId) -> Option<TypeId> {
        if let ResolvedType::Newtype { base_type, .. } = self.get(id) {
            Some(*base_type)
        } else {
            None
        }
    }

    /// Whether `target::from(value: source)` converts with no impl body behind
    /// it: `source` is `target`, or one lies down the other's newtype chain
    /// (WEP: Conversion Traits).
    #[must_use]
    pub fn converts_without_impl(&self, target: TypeId, source: TypeId) -> bool {
        self.newtype_chain_holds(target, source) || self.newtype_chain_holds(source, target)
    }

    /// Whether `link` is `id` or lies down its newtype chain. A reference is a
    /// type of its own here, never stepped over: `&Meters` does not wrap `i64`
    /// the way `Meters` does.
    #[must_use]
    pub fn newtype_chain_holds(&self, id: TypeId, link: TypeId) -> bool {
        self.newtype_chain(id).any(|t| t == link)
    }

    /// A newtype's representation head, or `None` for anything else. The head
    /// rather than one peel, which on a chain lands on another newtype.
    #[must_use]
    pub fn newtype_representation(&self, id: TypeId) -> Option<TypeId> {
        matches!(self.get(id), ResolvedType::Newtype { .. }).then(|| self.representation_head(id))
    }

    /// The first link of `id`'s newtype chain that `owns` accepts, outermost
    /// first: a link's impl serves every level above it, so the chain — not the
    /// receiver alone — says which type a call dispatches to (WEP 2026-01-29).
    /// References are stepped over. `None` when no link owns.
    pub fn newtype_link_owning(&self, id: TypeId, owns: impl Fn(TypeId) -> bool) -> Option<TypeId> {
        let mut current = id;
        loop {
            match self.get(current) {
                ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => current = *inner,
                ResolvedType::Newtype { base_type, .. } => {
                    if owns(current) {
                        return Some(current);
                    }
                    current = *base_type;
                }
                _ => return None,
            }
        }
    }

    /// Whether `link` is a base anywhere in `id`'s newtype chain, rather than
    /// one peel down, which a longer chain steps past.
    #[must_use]
    pub fn newtype_chain_reaches(&self, id: TypeId, link: TypeId) -> bool {
        self.newtype_link_owning(id, |tid| self.get_newtype_base(tid) == Some(link))
            .is_some()
    }

    /// The declaration a newtype inherits from: its chain peeled to what it
    /// wraps, any other type unchanged (WEP 2026-01-29). That is where its
    /// impls live, and so where a `Reflect*` kind reads its members.
    ///
    /// Unlike [`Self::representation_head`] the walk stops at a `flags`
    /// type, which is a declaration carrying its own impls rather than a
    /// stand-in for `u32`. Identity is *not* inherited — a newtype names itself
    /// through `Reflect` — so this never answers for a type's name.
    pub fn reflect_structure_head(&self, id: TypeId) -> TypeId {
        self.newtype_chain(id)
            .last()
            .expect("a chain holds the type it starts at")
    }

    /// The type whose declaration answers `Reflect::wire_name_policy` for `id`.
    /// The policy names members, and a newtype inherits its members, so it
    /// answers with the declaration it wraps. A newtype over a type with no
    /// `Reflect` kind (a primitive) answers for itself.
    pub fn wire_policy_subject(&self, id: TypeId) -> TypeId {
        let head = self.reflect_structure_head(id);
        if self.reflect_kind(head).is_some() {
            head
        } else {
            id
        }
    }

    /// `id` and every type its newtype chain wraps, nearest first.
    fn newtype_chain(&self, id: TypeId) -> impl Iterator<Item = TypeId> {
        std::iter::successors(Some(id), |&current| match self.get(current) {
            ResolvedType::Newtype { base_type, .. } => Some(*base_type),
            _ => None,
        })
    }

    /// The structure a match takes its cases from: references peeled for match
    /// ergonomics, then newtypes, a newtype's cases being its base's.
    pub fn scrutinee_structure_head(&self, id: TypeId) -> TypeId {
        self.reflect_structure_head(self.peel_refs(id))
    }

    /// Every declaration on `id`'s newtype chain, its head's included: the names
    /// that stand for one structure, so any of them names `id`'s cases.
    pub fn structure_chain_defs(&self, id: TypeId) -> Vec<DefId> {
        self.newtype_chain(self.peel_refs(id))
            .filter_map(|t| self.nominal_def(t))
            .collect()
    }

    /// The reflection kind `id` is, or `None` where reflection does not cover
    /// it: the one answer to which `Reflect*` the compiler synthesizes for a
    /// type, and so to which kind bound can hold for it. A generic instance
    /// takes its declaration's kind — `Pair<i32>` is a struct because `Pair` is.
    ///
    /// The sealed member handles are the one declared struct it withholds.
    pub fn reflect_kind(&self, id: TypeId) -> Option<CompilerItem> {
        if self
            .decl_of_type(id)
            .is_some_and(|decl| self.is_sealed_reflect_member(decl))
        {
            return None;
        }
        match self.get(id) {
            ResolvedType::Struct {
                def: StructDef::Anon(shape),
                ..
            } if self.template_shape(*shape).is_some() => Some(CompilerItem::ReflectTemplate),
            ResolvedType::Struct { .. } => Some(CompilerItem::ReflectStruct),
            ResolvedType::Variant { .. } => Some(CompilerItem::ReflectVariant),
            ResolvedType::Enum { .. } => Some(CompilerItem::ReflectEnum),
            ResolvedType::Flags { .. } => Some(CompilerItem::ReflectFlags),
            ResolvedType::Newtype { .. } => Some(CompilerItem::ReflectNewtype),
            _ => None,
        }
    }

    /// The type `id` is represented by: its newtype chain followed to the end
    /// and a `flags` type answered as `u32`, anything else unchanged.
    /// [`Self::reflect_structure_head`] answers the other question — where a
    /// declaration's impls live — and so stops at `flags`, which writes its own.
    pub fn representation_head(&self, id: TypeId) -> TypeId {
        let mut current = id;
        while let Some(below) = self.link_below(current) {
            current = below;
        }
        current
    }

    /// The parameters and result of the function type `id` is, read through
    /// the newtypes naming it. `None` for any other type.
    pub fn function_signature(&self, id: TypeId) -> Option<(&[TypeId], TypeId)> {
        match self.get(self.representation_head(id)) {
            ResolvedType::Function {
                params,
                return_type,
                ..
            } => Some((params, *return_type)),
            _ => None,
        }
    }

    /// The function type `receiver` is, read through references and newtypes:
    /// what fills the one position a function-type impl target writes, which
    /// is itself. `None` for a receiver of any other shape.
    pub fn function_position(&self, receiver: TypeId) -> Option<TypeId> {
        let mut current = receiver;
        loop {
            let below = self.representation_head(self.peel_refs(current));
            if below == current {
                break;
            }
            current = below;
        }
        matches!(self.get(current), ResolvedType::Function { .. }).then_some(current)
    }

    /// The type one link down the chain [`Self::representation_head`] walks:
    /// a newtype's base, and `u32` under a `flags`.
    pub fn link_below(&self, id: TypeId) -> Option<TypeId> {
        match self.get(id) {
            ResolvedType::Newtype { base_type, .. } => Some(*base_type),
            ResolvedType::Flags { .. } => Some(TypeTable::U32),
            _ => None,
        }
    }

    /// The link below `newtype` on its chain that `declared_on` declares: the
    /// base an inherited method's signature names, which alone becomes
    /// `newtype` (`spec-types`, "Method Signature Substitution").
    pub fn link_declared_on(&self, newtype: TypeId, declared_on: DefId) -> Option<TypeId> {
        self.newtype_chain(newtype)
            .skip(1)
            .find(|&link| self.nominal_def(link) == Some(declared_on))
    }

    /// [`Self::link_declared_on`], else the chain's end, where a method no
    /// link's own impl declares is inherited from.
    pub fn inherited_base(&self, newtype: TypeId, declared_on: Option<DefId>) -> TypeId {
        declared_on
            .and_then(|decl| self.link_declared_on(newtype, decl))
            .unwrap_or_else(|| self.reflect_structure_head(newtype))
    }

    /// Check if two types share a common base type (for cast validation).
    /// Types share a common base if:
    /// - They are the same type
    /// - One is a newtype of the other
    /// - Both are newtypes with the same ultimate base type
    pub fn share_common_base(&self, a: TypeId, b: TypeId) -> bool {
        self.representation_head(a) == self.representation_head(b)
    }

    /// Whether `source as target` keeps the representation: under the same
    /// references, the two share a base, or either is still generic, where the
    /// checker admits only a newtype step (`cast_needs_no_judgment`). A cast of
    /// a reference that does reaches the place the reference does.
    #[must_use]
    pub fn reinterprets(&self, source: TypeId, target: TypeId) -> bool {
        let (source_refs, source) = self.reference_path(source);
        let (target_refs, target) = self.reference_path(target);
        source_refs == target_refs
            && (self.share_common_base(source, target)
                || self.representation_awaits_substitution(source)
                || self.representation_awaits_substitution(target))
    }

    /// Whether `id` is `List<u8>` or a newtype chain over it (`ByteList`): what
    /// a byte-string literal coerces to.
    pub fn is_byte_list_representation(&self, id: TypeId) -> bool {
        self.list_element(self.representation_head(id)) == Some(TypeTable::U8)
    }

    /// Whether `id` is a `List` whose element is still open, which a
    /// byte-string literal settles as `u8`.
    pub fn is_list_of_open_element(&self, id: TypeId) -> bool {
        self.list_element(id).is_some_and(|element| {
            matches!(
                self.get(element),
                ResolvedType::TypeParam { .. } | ResolvedType::InferVar(_)
            )
        })
    }

    /// The fixed-width primitive a sequence type (`Array<T>`, `List<T>`, or a
    /// newtype over either) reads from little-endian data; `None` for the rest.
    pub fn packed_element(&self, seq: TypeId) -> Option<PrimitiveType> {
        self.primitive_head(self.seq_element(seq)?)
            .filter(|p| p.data_width().is_some())
    }

    /// The element type of `Array<T>`, `List<T>`, or a newtype over either.
    pub fn seq_element(&self, seq: TypeId) -> Option<TypeId> {
        let head = self.representation_head(seq);
        match self.get(head) {
            ResolvedType::BuiltinArray(elem) => Some(*elem),
            _ => self.as_list(head),
        }
    }

    /// Check if a type is `List<T>` and return the element type if so.
    /// Also unwraps Ref/MutRef types to check the inner type.
    pub fn as_list(&self, id: TypeId) -> Option<TypeId> {
        match self.get(id) {
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => self.as_list(*inner),
            _ => self.list_element(id),
        }
    }

    /// The element type of `id` when it is a `List` itself, not a reference to one.
    pub fn list_element(&self, id: TypeId) -> Option<TypeId> {
        self.single_arg_of(id, CompilerItem::List)
    }

    /// The element type of `id` when it is the range struct a `kind` range
    /// literal builds.
    pub fn range_element(&self, id: TypeId, kind: RangeKind) -> Option<TypeId> {
        self.single_arg_of(id, range_item(kind))
    }

    /// Check if a type contains UNKNOWN (undefined type that was not resolved).
    pub fn contains_unknown(&self, id: TypeId) -> bool {
        match self.get(id) {
            ResolvedType::Unknown => true,
            _ => self.any_constituent(id, &mut |t| self.contains_unknown(t)),
        }
    }

    /// Whether `id` carries `!` in an argument position — `Option<!>`, a bare
    /// `null`'s type, names a value of every `Option` and so decides nothing.
    /// `!` itself is not an argument position and answers `false`; callers that
    /// mean "diverges" compare against [`Self::NEVER`].
    pub fn contains_never_arg(&self, id: TypeId) -> bool {
        fn mentions(tt: &TypeTable, id: TypeId) -> bool {
            id == TypeTable::NEVER || tt.any_constituent(id, &mut |t| mentions(tt, t))
        }
        id != TypeTable::NEVER && mentions(self, id)
    }

    /// [`Self::contains_never_arg`] where the value holds the `!` itself: not
    /// in a function type, which a function computes, nor behind a reference.
    pub fn holds_never_arg_by_value(&self, id: TypeId) -> bool {
        match self.get(id) {
            ResolvedType::Function { .. } | ResolvedType::Ref(_) | ResolvedType::MutRef(_) => false,
            _ => self.any_constituent(id, &mut |t| {
                t == TypeTable::NEVER || self.holds_never_arg_by_value(t)
            }),
        }
    }

    /// Whether `id` names no type of its own: it still holds UNKNOWN, or it is
    /// a bare `null`'s `Option<!>`. Such a type never decides a branch
    /// construct's result — a sibling with a definite type does.
    pub fn is_indefinite(&self, id: TypeId) -> bool {
        self.contains_unknown(id) || self.contains_never_arg(id)
    }

    /// Whether `id` (recursively) mentions anything a type check cannot decide
    /// yet: an inference variable, a type pack, or an unresolved / error type.
    /// A rigid type parameter is decided, and so is a projection over one.
    pub fn contains_undecided(&self, id: TypeId) -> bool {
        self.contains_hole(id, true)
    }

    /// [`Self::contains_undecided`] without the packs. A pack is decided
    /// wherever its own declaration is in scope, so a rule about shape must not
    /// read it as the hole an `InferVar` is.
    pub fn awaits_inference(&self, id: TypeId) -> bool {
        self.contains_hole(id, false)
    }

    /// The walk both of the above are, differing only in whether a declared
    /// pack counts as a hole.
    fn contains_hole(&self, id: TypeId, packs_count: bool) -> bool {
        match self.get(id) {
            ResolvedType::TypePack { .. } => packs_count,
            // One step's element is as rigid as a type parameter.
            ResolvedType::PackElement { .. } => false,
            ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => true,
            // Its arguments are holes of their own: `S::Buf<?0>` awaits `?0`.
            ResolvedType::AssocTypeProjection {
                param_id,
                args,
                trait_args,
                ..
            } => {
                !self.projects_from_param(*param_id)
                    || projection_arguments(args, trait_args)
                        .any(|arg| self.contains_hole(arg, packs_count))
            }
            _ => self.any_constituent(id, &mut |t| self.contains_hole(t, packs_count)),
        }
    }

    /// Which pack each type pack `id` mentions is, a mapped pack's element's
    /// included.
    pub fn packs(&self, id: TypeId) -> Vec<TypeParamId> {
        self.pack_types(id)
            .into_iter()
            .map(|pack| self.pack_id(pack))
            .collect()
    }

    fn pack_types(&self, id: TypeId) -> Vec<TypeId> {
        let mut out = Vec::new();
        self.collect_packs(id, &mut out);
        out
    }

    fn collect_packs(&self, id: TypeId, out: &mut Vec<TypeId>) {
        match self.get(id) {
            ResolvedType::TypePack { mapped_elem, .. } => {
                out.push(id);
                if let Some(elem) = mapped_elem {
                    self.collect_packs(*elem, out);
                }
            }
            _ => {
                self.any_constituent(id, &mut |t| {
                    self.collect_packs(t, out);
                    false
                });
            }
        }
    }

    /// Whether a projection over `base` bottoms out at a rigid type parameter,
    /// a family's own included, chaining through nested projections
    /// (`I::Iter::Item`).
    fn projects_from_param(&self, base: TypeId) -> bool {
        match self.get(base) {
            ResolvedType::TypeParam { .. } | ResolvedType::AssocParam { .. } => true,
            ResolvedType::AssocTypeProjection { param_id, .. } => {
                self.projects_from_param(*param_id)
            }
            _ => false,
        }
    }

    /// Whether `id` (recursively) mentions a *rigid* type parameter — a slot
    /// of some declaration's own frame, as opposed to an inference variable a
    /// solver still owns.
    pub fn contains_rigid_param(&self, id: TypeId) -> bool {
        self.mentions_slot(id, Through::Projection)
    }

    /// Whether `id` mentions a slot a value assigned to it could still fill.
    /// [`Self::contains_rigid_param`] stopping at a projection's base: `I::Item`
    /// mentions a slot without being one, and inference cannot invert it. Its
    /// arguments it can, since two projections of one family meet argument by
    /// argument.
    pub fn contains_fillable_slot(&self, id: TypeId) -> bool {
        self.mentions_slot(id, Through::ProjectionStops)
    }

    fn mentions_slot(&self, id: TypeId, through: Through) -> bool {
        match self.get(id) {
            ResolvedType::TypeParam { .. } | ResolvedType::TypePack { .. } => true,
            ResolvedType::AssocTypeProjection {
                param_id,
                args,
                trait_args,
                ..
            } => {
                let base = match through {
                    Through::Projection => self.mentions_slot(*param_id, through),
                    Through::ProjectionStops => false,
                };
                base || projection_arguments(args, trait_args)
                    .any(|arg| self.mentions_slot(arg, through))
            }
            _ => self.any_constituent(id, &mut |t| self.mentions_slot(t, through)),
        }
    }

    /// Whether `id` is fully determined: no type parameter, no inference
    /// variable, no projection awaiting a bound's impl, nothing unresolved —
    /// anywhere inside it. A type that can be named, monomorphized, and
    /// emitted. The negation of [`Self::contains_type_param`], spelled
    /// positively so a caller filtering for real types need not reinvent the
    /// recursion.
    pub fn is_concrete(&self, id: TypeId) -> bool {
        !self.contains_type_param(id)
    }

    /// Whether `id` is a `TypePack` or a tuple whose elements transitively
    /// contain one.
    pub fn contains_type_pack(&self, id: TypeId) -> bool {
        self.any_type_pack(id, &|_| true)
    }

    /// Whether `id` mentions a `TypePack` anywhere, under any constructor.
    pub fn mentions_type_pack(&self, id: TypeId) -> bool {
        match self.get(id) {
            ResolvedType::TypePack { .. } => true,
            _ => self.any_constituent(id, &mut |t| self.mentions_type_pack(t)),
        }
    }

    /// Whether `id` mentions one step's element of a pack walk.
    pub fn mentions_pack_element(&self, id: TypeId) -> bool {
        match self.get(id) {
            ResolvedType::PackElement { .. } => true,
            _ => self.any_constituent(id, &mut |t| self.mentions_pack_element(t)),
        }
    }

    /// Whether `id` is, or is a tuple spreading, a pack `pred` holds of.
    pub fn any_type_pack(&self, id: TypeId, pred: &impl Fn(TypeId) -> bool) -> bool {
        match self.get(id) {
            ResolvedType::TypePack { .. } => pred(id),
            ResolvedType::Tuple(elems) => elems.iter().any(|e| self.any_type_pack(*e, pred)),
            _ => false,
        }
    }

    /// Check if a type is or contains type parameters or unresolved types (Unknown/Error)
    pub fn contains_type_param(&self, id: TypeId) -> bool {
        self.contains_open(id, true)
    }

    /// Whether an impl's associated-type binding `id` is concrete for every
    /// argument its own parameters take: open in nothing else.
    pub fn binding_is_concrete(&self, id: TypeId) -> bool {
        !self.contains_open(id, false)
    }

    /// [`Self::contains_type_param`], counting a generic associated type's own
    /// parameters as open only where `family_is_open`.
    fn contains_open(&self, id: TypeId, family_is_open: bool) -> bool {
        match self.get(id) {
            ResolvedType::TypeParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => true,
            ResolvedType::AssocParam { .. } => family_is_open,
            // One off a family's parameter (`E::Inner`) is as settled as the
            // parameter: the projection's arguments fill it, as they fill `E`.
            ResolvedType::AssocTypeProjection {
                param_id,
                args,
                trait_args,
                ..
            } => {
                family_is_open
                    || !self.rooted_in_family(*param_id)
                    || projection_arguments(args, trait_args)
                        .any(|arg| self.contains_open(arg, false))
            }
            _ => self.any_constituent(id, &mut |t| self.contains_open(t, family_is_open)),
        }
    }

    /// Whether `id` is a family's parameter, or a projection chain off one.
    fn rooted_in_family(&self, id: TypeId) -> bool {
        match self.get(id) {
            ResolvedType::AssocParam { .. } => true,
            ResolvedType::AssocTypeProjection { param_id, .. } => self.rooted_in_family(*param_id),
            _ => false,
        }
    }

    /// Whether `id`, unfolded into a tree, nests more than `max_depth` types on
    /// one path or holds more than `max_size` in all. A shared constituent
    /// counts once per use, as naming the type spells it, and the walk stops
    /// at the first type past either bound.
    pub fn outgrows(&self, id: TypeId, max_depth: usize, max_size: usize) -> bool {
        let mut size_room = max_size;
        self.outgrows_from(id, max_depth, &mut size_room)
    }

    fn outgrows_from(&self, id: TypeId, depth_room: usize, size_room: &mut usize) -> bool {
        if depth_room == 0 || *size_room == 0 {
            return true;
        }
        *size_room -= 1;
        self.any_constituent(id, &mut |t| {
            self.outgrows_from(t, depth_room - 1, size_room)
        })
    }

    /// Whether `f` holds of any type `id` is built over, through the
    /// constructors a use site substitutes into (`Self::subst_rec`).
    pub(crate) fn any_constituent(&self, id: TypeId, f: &mut dyn FnMut(TypeId) -> bool) -> bool {
        match self.get(id) {
            ResolvedType::BuiltinArray(inner)
            | ResolvedType::Shared(inner)
            | ResolvedType::Ref(inner)
            | ResolvedType::MutRef(inner) => f(*inner),
            ResolvedType::PackElement { pack, .. } => f(*pack),
            ResolvedType::TypePack {
                mapped_elem: Some(element),
                ..
            }
            | ResolvedType::PackVar {
                mapped_elem: Some(element),
                ..
            } => f(*element),
            ResolvedType::Function {
                params,
                return_type,
                ..
            } => params.iter().any(|&p| f(p)) || f(*return_type),
            ResolvedType::Tuple(type_args)
            | ResolvedType::Struct {
                def: StructDef::Decl(_),
                type_args,
            }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Variant { type_args, .. }
            | ResolvedType::Newtype { type_args, .. } => type_args.iter().any(|&t| f(t)),
            ResolvedType::AssocTypeProjection {
                param_id,
                args,
                trait_args,
                assoc_type_bindings,
                ..
            } => {
                f(*param_id)
                    || projection_arguments(args, trait_args).any(&mut *f)
                    || assoc_type_bindings.iter().any(|(_, t)| f(*t))
            }
            ResolvedType::Struct {
                def: StructDef::Anon(id),
                ..
            } => self.any_anon_shape_type(*id, f),
            _ => false,
        }
    }

    /// Mark `info` as received by a value of type `receiver`: whether its head
    /// awaits substitution, and the parameter it is.
    pub fn mark_receiver(&self, info: &mut name::LocalMethodName, receiver: TypeId) {
        info.is_type_param_receiver = self.receiver_head_awaits_substitution(receiver);
        info.receiver_param = self.substitution_slot(receiver);
    }

    /// Whether a receiver of type `id` names no dispatch head until
    /// substitution, which is what
    /// [`crate::name::LocalMethodName::is_type_param_receiver`] marks.
    pub fn receiver_head_awaits_substitution(&self, id: TypeId) -> bool {
        matches!(
            self.get(id),
            ResolvedType::TypeParam { .. }
                | ResolvedType::TypePack { .. }
                | ResolvedType::PackElement { .. }
                | ResolvedType::AssocTypeProjection { .. }
        )
    }

    /// Whether an impl answering a projection off `base` is chosen by `base`'s
    /// head alone: `SliceRefIter<T>::Item` is `&T` whatever `T` is.
    fn projection_base_is_rigid(&self, base: TypeId) -> bool {
        let head = self.peel_refs(base);
        !self.receiver_head_awaits_substitution(head)
            && !matches!(
                self.get(head),
                ResolvedType::InferVar(_) | ResolvedType::Unknown | ResolvedType::Error
            )
    }

    /// Whether `id`'s representation is known only once substitution settles
    /// it: a type parameter or a projection, read through newtypes.
    pub fn representation_awaits_substitution(&self, id: TypeId) -> bool {
        matches!(
            self.get(self.representation_head(id)),
            ResolvedType::TypeParam { .. } | ResolvedType::AssocTypeProjection { .. }
        )
    }

    /// Whether `id` (recursively) mentions an associated-type projection
    /// (`I::Item`), i.e. still needs a bound's impl to become concrete.
    pub fn contains_assoc_type_projection(&self, id: TypeId) -> bool {
        !self.assoc_type_projections(id).is_empty()
    }

    /// Every associated-type projection `id` mentions, outermost first.
    pub fn assoc_type_projections(&self, id: TypeId) -> Vec<TypeId> {
        let mut out = Vec::new();
        self.collect_assoc_type_projections(id, &mut out);
        out
    }

    fn collect_assoc_type_projections(&self, id: TypeId, out: &mut Vec<TypeId>) {
        if let ResolvedType::AssocTypeProjection {
            args, trait_args, ..
        } = self.get(id)
        {
            out.push(id);
            for arg in projection_arguments(args, trait_args) {
                self.collect_assoc_type_projections(arg, out);
            }
            return;
        }
        self.any_constituent(id, &mut |t| {
            self.collect_assoc_type_projections(t, out);
            false
        });
    }

    /// Whether `id` is one of `slots` or is built over one.
    pub fn mentions_any(&self, id: TypeId, slots: &[TypeId]) -> bool {
        slots.contains(&id) || self.any_constituent(id, &mut |t| self.mentions_any(t, slots))
    }

    /// The parameters `id` (recursively) mentions, projections included.
    pub fn type_params_in(&self, id: TypeId) -> IndexSet<TypeParamId> {
        let mut params = IndexSet::default();
        self.collect_type_params_in(id, &mut params);
        params
    }

    fn collect_type_params_in(&self, id: TypeId, params: &mut IndexSet<TypeParamId>) {
        if let Some(param) = self.type_param_id(id) {
            params.insert(param);
        }
        // A mapped pack's element is a constituent too: `[..T]` over a scalar
        // `T` mentions `T` as well as the pack repeating it.
        self.any_constituent(id, &mut |t| {
            self.collect_type_params_in(t, params);
            false
        });
    }

    /// The parameters matching `id` against a type binds: those
    /// [`Self::type_params_in`] finds outside any projection, which names no
    /// type to match until its base is bound.
    fn type_params_matched_in(&self, id: TypeId, params: &mut IndexSet<TypeParamId>) {
        if self.is_projection(id) {
            return;
        }
        if let Some(param) = self.type_param_id(id) {
            params.insert(param);
        }
        self.any_constituent(id, &mut |t| {
            self.type_params_matched_in(t, params);
            false
        });
    }

    /// The parameters matching `id` binds, in the order `id` places them, each
    /// as the type that spells it: a pack as its identity pack.
    pub fn matched_param_types(&mut self, id: TypeId) -> Vec<TypeId> {
        let mut params = IndexSet::default();
        self.type_params_matched_in(id, &mut params);
        let packs = self.packs(id);
        params
            .into_iter()
            .map(|param| {
                if packs.contains(&param) {
                    self.type_pack_of(param)
                } else {
                    self.type_param_of(param)
                }
            })
            .collect()
    }

    /// Whether `id` names a parameter `owner` does not declare, looking also
    /// into a newtype's base, which no argument of the newtype shows: a local
    /// newtype reaches the enclosing function's parameter there. An instance's
    /// base is resolved against its arguments, so it names none of the
    /// newtype's own.
    #[must_use]
    pub fn reaches_foreign_param(&self, id: TypeId, owner: DefId) -> bool {
        if self
            .type_param_id(id)
            .is_some_and(|param| param.owner != owner)
        {
            return true;
        }
        if let ResolvedType::Newtype { base_type, .. } = *self.get(id)
            && self.reaches_foreign_param(base_type, owner)
        {
            return true;
        }
        self.any_constituent(id, &mut |t| self.reaches_foreign_param(t, owner))
    }

    /// Whether every `TypeParam` / `TypePack` `id` (recursively) mentions is in
    /// `allowed`. A type with no type parameters trivially holds.
    /// Used to decide whether an inference hole may be solved against an
    /// expected type: only when that type's parameters are outer-scope generics
    /// (not a callee's own, still-being-inferred method parameters).
    pub fn type_params_all_in(&self, id: TypeId, allowed: &[TypeParamId]) -> bool {
        match self.get(id) {
            ResolvedType::TypeParam { id, .. } | ResolvedType::TypePack { id, .. } => {
                allowed.contains(id)
            }
            ResolvedType::InferVar(_) => false,
            _ => !self.any_constituent(id, &mut |t| !self.type_params_all_in(t, allowed)),
        }
    }

    /// Whether `id` is an inference variable or is built over one — through the
    /// constructors a use site instantiates and substitutes through.
    ///
    /// A projection's base is: `?I::Item` is answered once `?I` is. A pack's
    /// mapped element and the bindings a projection carries to be answered are
    /// not what a use site is still waiting on. Reading them as such left
    /// `Ok(v)` in `f32::from_str_lenient` with no resolved type.
    pub fn contains_infer_var(&self, id: TypeId) -> bool {
        self.any_infer_var(id, &mut |_| true)
    }

    /// The type the variable `var` is, which minting it interned.
    fn infer_var_type(&self, var: InferVarId) -> TypeId {
        *self
            .intern_map
            .get(&ResolvedType::InferVar(var))
            .expect("a pack variable is minted as a variable first")
    }

    /// The pack variable `var` written inside a tuple, each element `elem`
    /// with `var` standing for it, or the list itself where `elem` is `None`.
    pub fn make_pack_var(&mut self, var: TypeId, mapped_elem: Option<TypeId>) -> TypeId {
        let ResolvedType::InferVar(var) = *self.get(var) else {
            panic!("a pack variable is an inference variable");
        };
        self.intern(ResolvedType::PackVar { var, mapped_elem })
    }

    /// Whether `id` is an inference variable itself, not a type naming one.
    pub fn is_infer_var(&self, id: TypeId) -> bool {
        matches!(self.get(id), ResolvedType::InferVar(_))
    }

    /// Whether `id` names its head, below any references: neither a variable
    /// nor a type a substitution or projection is yet to answer.
    pub fn head_is_known(&self, id: TypeId) -> bool {
        let head = self.peel_refs(id);
        !self.is_infer_var(head) && !self.receiver_head_awaits_substitution(head)
    }

    /// The inference variables [`Self::contains_infer_var`] finds in `id`,
    /// each once, in the order it meets them.
    pub fn infer_vars_in(&self, id: TypeId) -> Vec<TypeId> {
        let mut out = Vec::new();
        self.any_infer_var(id, &mut |var| {
            if !out.contains(&var) {
                out.push(var);
            }
            false
        });
        out
    }

    /// Whether `pred` holds of an inference variable
    /// [`Self::contains_infer_var`] reaches in `id`, visiting them in order.
    fn any_infer_var(&self, id: TypeId, pred: &mut impl FnMut(TypeId) -> bool) -> bool {
        match self.get(id) {
            ResolvedType::InferVar(_) => pred(id),
            ResolvedType::PackVar { var, .. } => {
                pred(self.infer_var_type(*var))
                    || self.any_constituent(id, &mut |t| self.any_infer_var(t, pred))
            }
            ResolvedType::AssocTypeProjection {
                param_id,
                args,
                trait_args,
                ..
            } => {
                self.any_infer_var(*param_id, pred)
                    || projection_arguments(args, trait_args)
                        .any(|arg| self.any_infer_var(arg, pred))
            }
            _ => self.any_constituent(id, &mut |t| self.any_infer_var(t, pred)),
        }
    }

    /// The type as a reader writes it, its arguments included: `Pair<i32>`.
    #[must_use]
    pub fn name(&self, id: TypeId) -> String {
        self.render_name(id, false)
    }

    /// [`Self::name`] with every declared head written in the spec's
    /// `MODULE#SYMBOL` notation.
    ///
    /// Ask [`Self::names_for_mismatch`] rather than this directly:
    /// qualifying a name that was already unambiguous only makes the message
    /// longer.
    #[must_use]
    pub fn canonical_name(&self, id: TypeId) -> String {
        self.render_name(id, true)
    }

    /// The two spellings a mismatch message prints.
    ///
    /// Equal renderings mean two declarations of one name — the only case a
    /// reader cannot settle from the message — and only then is each qualified.
    /// Every other mismatch keeps the short form it prints today.
    #[must_use]
    pub fn names_for_mismatch(&self, expected: TypeId, found: TypeId) -> (String, String) {
        let (a, b) = (self.name(expected), self.name(found));
        if a != b {
            return (a, b);
        }
        let (qa, qb) = (self.canonical_name(expected), self.canonical_name(found));
        // Two renderings that stay equal even qualified are the same type, or
        // two shapes no module names. Neither is helped by the longer form.
        if qa == qb { (a, b) } else { (qa, qb) }
    }

    /// The declared name of `def`, qualified by its module when `qualified`.
    fn head_name(&self, def: DefId, qualified: bool) -> String {
        let name = self.decl_name(def);
        if qualified {
            render(&self.def_module(def).to_string(), name)
        } else {
            name.to_string()
        }
    }

    fn render_name(&self, id: TypeId, qualified: bool) -> String {
        let render = |t: TypeId| self.render_name(t, qualified);
        match self.get(id) {
            ResolvedType::Primitive(p) => p.as_str().to_string(),
            ResolvedType::Unit => UNIT_TYPE_NAME.to_string(),
            ResolvedType::Never => NEVER_TYPE_NAME.to_string(),
            ResolvedType::Unknown => "<unknown>".to_string(),
            ResolvedType::Error => "<error>".to_string(),
            ResolvedType::BuiltinArray(elem) => {
                display_generic_name(ARRAY_TYPE_NAME, &[render(*elem)])
            }
            ResolvedType::Shared(held) => display_generic_name(SHARED_TYPE_NAME, &[render(*held)]),
            ResolvedType::Struct {
                def: StructDef::Anon(id),
                ..
            } => self.render_anon_struct(*id, &render),
            ResolvedType::Struct { def, type_args } => {
                // The declared head, not the mangled one: a message shows
                // `Box<i32>`, never the `Box@<local>` a local declaration is
                // stored under.
                let head = match (qualified, def.decl()) {
                    (true, Some(decl)) => self.head_name(decl, true),
                    _ => self.struct_head_decl_name(*def),
                };
                let args: Vec<String> = type_args.iter().map(|t| render(*t)).collect();
                display_generic_name(&head, &args)
            }
            ResolvedType::Enum { def } => self.head_name(*def, qualified),
            ResolvedType::Function {
                is_mut,
                params,
                return_type,
                effects,
            } => {
                let param_names: Vec<String> = params.iter().map(|p| render(*p)).collect();
                // A variable shows as what it is solved to so far. One not
                // solved yet is nothing the source wrote, so nothing to show.
                let effect_names: Vec<String> =
                    solve_row(effects, &self.early_effect_rows, &mut |_| {})
                        .iter()
                        .filter(|e| !e.is_var())
                        .map(|e| e.display_name(qualified))
                        .collect();
                name::display_fn_type(
                    *is_mut,
                    &param_names,
                    &render(*return_type),
                    matches!(self.get(*return_type), ResolvedType::Function { .. }),
                    &effect_names,
                )
            }
            ResolvedType::Ref(inner) => ref_type_name(RefKind::ImmutableReference, &render(*inner)),
            ResolvedType::MutRef(inner) => ref_type_name(RefKind::Mut, &render(*inner)),
            ResolvedType::TypeParam { id } => self.param_name(*id).to_string(),
            ResolvedType::AssocParam(id) => self.assoc_param_name(id).to_string(),
            ResolvedType::InferVar(var) => self.infer_var_name(*var),
            ResolvedType::AssocTypeProjection {
                param_id,
                assoc_name,
                args,
                owning_trait,
                trait_args,
                ..
            } => {
                let names =
                    |ids: &[TypeId]| -> Vec<String> { ids.iter().map(|a| render(*a)).collect() };
                // The owning trait and its arguments are part of a
                // projection's identity, so two that differ only there render
                // the same without them.
                let owner = qualified.then(|| {
                    display_generic_name(
                        &self.head_name(*owning_trait, true),
                        &trait_args.as_deref().map(names).unwrap_or_default(),
                    )
                });
                display_assoc_type_projection(
                    &render(*param_id),
                    assoc_name,
                    &names(args),
                    owner.as_deref(),
                )
            }
            // A tuple is module-independent, so it has nothing to qualify.
            ResolvedType::Tuple(elems) => {
                display_tuple_type(&elems.iter().map(|t| render(*t)).collect::<Vec<_>>())
            }
            ResolvedType::Newtype { def, type_args, .. }
            | ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args } => {
                let args: Vec<String> = type_args.iter().map(|t| render(*t)).collect();
                display_generic_name(&self.head_name(*def, qualified), &args)
            }
            ResolvedType::Flags { def } => self.head_name(*def, qualified),
            // A repeat reads as the source spells it, its length unnamed.
            ResolvedType::TypePack {
                id,
                mapped_elem: Some(element),
            } if repeated_element(self.param_name(*id)).is_some() => {
                type_pack_name(&render(*element))
            }
            ResolvedType::TypePack { id, .. } => type_pack_name(self.param_name(*id)),
            ResolvedType::PackVar { var, .. } => type_pack_name(&self.infer_var_name(*var)),
            ResolvedType::PackElement { pack, walk } => {
                pack_element_name(self.param_name(self.pack_id(*pack)), *walk)
            }
        }
    }

    /// Mangle a type for use inside struct / function names — `Tuple<i32,String>`
    /// where [`Self::name`] would give the human-readable `[i32, String]`.
    /// A generic renders as `Name<T1,T2,…>`, a function as [`crate::name::mangle_fn_type`]
    /// spells it, and references are stripped.
    #[must_use]
    pub fn mangle_type_name(&self, id: TypeId) -> String {
        let info = self.get_type_name_info(id);
        format_type_name(info)
    }

    /// Mangle `id` as a type argument inside a generic instance's identity — the
    /// `T` in `Result<unit, T>`. Unlike [`Self::mangle_type_name`], every named
    /// head is qualified by its declaring module, or two same-named types collapse.
    ///
    /// Delegates to [`crate::name::FqTypeName::to_mangled`], the one renderer, so
    /// a definition's name and a lookup's cannot disagree.
    #[must_use]
    pub fn mangle_type_arg_for_generic(&self, id: TypeId) -> String {
        self.fq_type_name(id).to_mangled()
    }

    /// [`Self::mangle_type_arg_for_generic`] as [`Self::fq_type_name_solved`]
    /// spells it.
    pub fn mangle_type_arg_solved(&self, id: TypeId) -> String {
        self.fq_type_name_solved(id).to_mangled()
    }

    fn mangle_type_args_solved(&self, ids: &[TypeId]) -> Vec<String> {
        ids.iter()
            .map(|&t| self.mangle_type_arg_solved(t))
            .collect()
    }

    /// [`Self::mangle_type_arg_for_generic`] as it reads *after*
    /// [`Self::erase_newtypes_and_flags`]: every `Newtype` collapses to its
    /// ultimate base, every `Flags` to `u32`, every `Shared<T>` to `&mut T`
    /// and every function row to none, recursively through composite types. Lets pre-erasure synthesis (the `StructField::get` bridge helpers) mint a
    /// name that matches the post-erasure call site, whose `field_ty` is
    /// erased.
    pub fn mangle_type_arg_erased(&self, id: TypeId) -> String {
        match self.get(id) {
            ResolvedType::Newtype { .. } | ResolvedType::Flags { .. } => {
                self.mangle_type_arg_erased(self.representation_head(id))
            }
            ResolvedType::Tuple(elems) => mangle_tuple_type(
                &elems
                    .iter()
                    .map(|t| self.mangle_type_arg_erased(*t))
                    .collect::<Vec<_>>(),
            ),
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            }
            | ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args } => {
                let args: Vec<String> = type_args
                    .iter()
                    .map(|t| self.mangle_type_arg_erased(*t))
                    .collect();
                let unqualified = mangle_generic_name(&self.decl_mangled_name(*def), &args);
                mangle_declared(self.def_module(*def), &unqualified)
            }
            ResolvedType::Ref(inner) => ref_type_name(
                RefKind::ImmutableReference,
                &self.mangle_type_arg_erased(*inner),
            ),
            ResolvedType::MutRef(inner) | ResolvedType::Shared(inner) => {
                ref_type_name(RefKind::Mut, &self.mangle_type_arg_erased(*inner))
            }
            ResolvedType::BuiltinArray(elem) => {
                mangle_builtin_array_type(&self.mangle_type_arg_erased(*elem))
            }
            _ => self
                .fq_type_name_spelled_in(id, RowSpelling::Erased)
                .to_mangled(),
        }
    }

    /// The base type name without type arguments: the head's own name, so
    /// `Option<String>` answers `"Option"`. Everything else falls back to
    /// `mangle_type_name`.
    #[must_use]
    pub fn base_type_name(&self, id: TypeId) -> String {
        match self.get(id) {
            // A generic resource heads its methods bare, like a generic struct:
            // spelling the argument into the head applies it twice
            // (`StreamWritable<u8><u8>::write_all`) and resolves to nothing.
            ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args }
                if !type_args.is_empty() =>
            {
                self.decl_name(*def).to_string()
            }
            ResolvedType::Tuple(_) => TUPLE_TYPE_NAME.to_string(),
            ResolvedType::Struct { def, .. } => self.struct_head_mangled_name(*def),
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => self.base_type_name(*inner),
            _ => self.mangle_type_name(id),
        }
    }

    /// The name a struct is *stored* under in the package's struct list: the
    /// head left bare, with module disambiguation carried alongside as a
    /// `ModuleSource` rather than folded in — unlike every mangler, because that
    /// is how the list is keyed. It holds one entry per instantiation, so an
    /// instantiation is spelled with its arguments. `None` if not struct-shaped.
    #[must_use]
    pub fn struct_list_name(&self, id: TypeId) -> Option<String> {
        match self.get(id) {
            ResolvedType::Struct { def, type_args } => {
                Some(self.struct_mangled_name(*def, type_args))
            }
            ResolvedType::Tuple(elems) => Some(mangle_tuple_type(
                &elems
                    .iter()
                    .map(|t| self.mangle_type_arg_solved(*t))
                    .collect::<Vec<_>>(),
            )),
            _ => None,
        }
    }

    /// The receiver `id`'s impl blocks are indexed under, with the reference
    /// kind lifted out.
    ///
    /// The head carries its declaring module, so two modules declaring the same
    /// simple name index apart. Consumers pick the namespace they need:
    /// [`Receiver::decl_key`] for the name an `impl` header writes,
    /// [`Receiver::head_key`] for the mangled identity.
    #[must_use]
    pub fn impl_receiver_key(&self, id: TypeId) -> Receiver {
        let declared = |def: DefId| Receiver::Type(FqTypeName::declared(&self.defs, def));
        let builtin = |name: &str| Receiver::Type(FqTypeName::builtin(name));
        match self.get(id) {
            resolved @ (ResolvedType::Ref(_) | ResolvedType::MutRef(_)) => Receiver::Ref(
                RefKind::from_resolved(resolved).expect("a reference has a reference kind"),
            ),
            ResolvedType::Struct { def, .. } => Receiver::Type(self.fq_struct_head(*def)),
            // The head is the declaration, arguments never spelled into it — an
            // `impl` header writes `MyArray`, not `MyArray<i32>`, and
            // `impl Stream<T>`, not `Stream<u8>`. A call keyed the other way
            // mangles under a second head and never meets the impl's methods.
            ResolvedType::Enum { def }
            | ResolvedType::Variant { def, .. }
            | ResolvedType::Flags { def }
            | ResolvedType::Resource { def, .. }
            | ResolvedType::Newtype { def, .. } => declared(*def),
            ResolvedType::Tuple(_) => declared(self.tuple_def()),
            ResolvedType::TypeParam { id } => Receiver::Type(FqTypeName::binder_of(
                &self.defs,
                id.owner,
                self.param_name(*id),
            )),
            ResolvedType::BuiltinArray(_) => builtin(ARRAY_TYPE_NAME),
            ResolvedType::Shared(_) => builtin(SHARED_TYPE_NAME),
            ResolvedType::Unit => builtin(UNIT_TYPE_NAME),
            ResolvedType::Primitive(prim) => builtin(prim.as_str()),
            ResolvedType::Function { .. } => Receiver::Type(self.fn_receiver_name(self.get(id))),
            _ => builtin(&self.base_type_name(id)),
        }
    }

    /// A `fn(..)` type's name, each component named by `name_of`.
    fn fq_fn_name(
        &self,
        resolved: &ResolvedType,
        name_of: impl Fn(TypeId) -> FqTypeName,
    ) -> FqTypeName {
        let ResolvedType::Function {
            is_mut,
            params,
            return_type,
            effects,
        } = resolved
        else {
            panic!("fq_fn_name expects a function type");
        };
        FqTypeName::function(
            *is_mut,
            params.iter().map(|&p| name_of(p)).collect(),
            name_of(*return_type),
            effects.clone(),
        )
    }

    /// The receiver a `fn(..)` value dispatches through: its own name.
    #[must_use]
    pub fn fn_receiver_name(&self, resolved: &ResolvedType) -> FqTypeName {
        self.fq_fn_name(resolved, |t| self.fq_type_name(t))
    }

    /// The declaration a type's head names, with any arguments dropped: the
    /// head an `impl` header writes.
    #[must_use]
    pub fn fq_base_type_name(&self, id: TypeId) -> FqTypeName {
        match self.get(id) {
            ResolvedType::Struct { def, .. } => self.fq_struct_head(*def),
            ResolvedType::Enum { def }
            | ResolvedType::Variant { def, .. }
            | ResolvedType::Newtype { def, .. }
            | ResolvedType::Flags { def }
            | ResolvedType::Resource { def, .. } => FqTypeName::declared(&self.defs, *def),
            ResolvedType::Tuple(_) => FqTypeName::declared(&self.defs, self.tuple_def()),
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                self.fq_base_type_name(*inner)
            }
            ResolvedType::BuiltinArray(_) => FqTypeName::builtin(ARRAY_TYPE_NAME),
            ResolvedType::Shared(_) => FqTypeName::builtin(SHARED_TYPE_NAME),
            ResolvedType::Unit => FqTypeName::builtin(UNIT_TYPE_NAME),
            ResolvedType::Function { .. } => self.fn_receiver_name(self.get(id)),
            // Primitives are builtin shapes: no module declares them and every
            // mangler spells them bare.
            _ => FqTypeName::builtin(&self.base_type_name(id)),
        }
    }

    /// The arguments an instantiation carries; `None` if `id` is not one.
    #[must_use]
    pub fn generic_type_args(&self, id: TypeId) -> Option<Vec<TypeId>> {
        match self.get(id) {
            ResolvedType::Tuple(type_args) => Some(type_args.clone()),
            // No fallback search: an empty list is a declaration, not an instantiation.
            ResolvedType::Struct { type_args, .. }
            | ResolvedType::Newtype { type_args, .. }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Variant { type_args, .. }
                if !type_args.is_empty() =>
            {
                Some(type_args.clone())
            }
            _ => None,
        }
    }

    /// The structured fq name of `id`. The type table is the only thing that
    /// knows a declaration's module, so it hands back structure and lets the
    /// caller render or inspect. Rendering here would be one-way — a
    /// `ModuleSource` cannot be rebuilt from a string without the interner — so
    /// the name stays structured all the way to its consumers.
    #[must_use]
    pub fn fq_type_name(&self, id: TypeId) -> FqTypeName {
        self.fq_type_name_spelled_in(id, RowSpelling::Full)
    }

    /// [`Self::fq_type_name`] with no effect variable spelled: the name of an
    /// instance whose rows the effect check has yet to solve, which a variable
    /// solved to nothing would otherwise tell apart from the instance it is.
    pub fn fq_type_name_solved(&self, id: TypeId) -> FqTypeName {
        self.fq_type_name_spelled_in(id, RowSpelling::Solved)
    }

    /// [`Self::fq_type_name`], with function types' rows spelled as `rows`
    /// says.
    fn fq_type_name_spelled_in(&self, id: TypeId, rows: RowSpelling) -> FqTypeName {
        let args_of = |type_args: &[TypeId]| -> Vec<FqTypeName> {
            type_args
                .iter()
                .map(|t| self.fq_type_name_spelled_in(*t, rows))
                .collect()
        };
        // The erased view, unlike [`Self::fq_base_type_name`]: this spelling
        // also names representation-level functions minted after erasure — a
        // canonical `$case_extract$` among them — where two ids that erase
        // together must answer one name.
        match self.get(id) {
            ResolvedType::Primitive(prim) => FqTypeName::builtin(prim.as_str()),
            ResolvedType::Unit => FqTypeName::builtin(UNIT_TYPE_NAME),
            ResolvedType::Never => FqTypeName::builtin(NEVER_TYPE_NAME),
            // Head and arguments come straight off the type — the same shape
            // every other instantiated type has. No recovery step, because
            // there is no fused spelling left to recover them from.
            ResolvedType::Struct { def, type_args } => {
                self.fq_struct_head(*def).with_args(args_of(type_args))
            }
            ResolvedType::Enum { def } | ResolvedType::Flags { def } => {
                FqTypeName::declared(&self.defs, *def)
            }
            // `MyArray<i32>` and `MyArray<String>` are two instantiations; the
            // head alone names them the same.
            ResolvedType::Newtype { def, type_args, .. }
            | ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args } => {
                FqTypeName::declared(&self.defs, *def).with_args(args_of(type_args))
            }
            ResolvedType::TypeParam { id } => {
                FqTypeName::binder_of(&self.defs, id.owner, self.param_name(*id))
            }
            ResolvedType::AssocParam(id) => FqTypeName::binder_of_family(
                &self.defs,
                id.owning_trait,
                &id.assoc_name,
                self.assoc_param_name(id),
            ),
            ResolvedType::TypePack { id, mapped_elem } => {
                let pack = FqTypeName::pack_spread(&self.defs, id.owner, self.param_name(*id));
                match mapped_elem {
                    Some(element) => pack.with_args(args_of(&[*element])),
                    None => pack,
                }
            }
            ResolvedType::Tuple(elems) => FqTypeName::tuple(args_of(elems)),
            ResolvedType::BuiltinArray(elem) => FqTypeName::builtin(ARRAY_TYPE_NAME)
                .with_args(vec![self.fq_type_name_spelled_in(*elem, rows)]),
            ResolvedType::Shared(held) => FqTypeName::builtin(SHARED_TYPE_NAME)
                .with_args(vec![self.fq_type_name_spelled_in(*held, rows)]),
            ResolvedType::Ref(inner) => self
                .fq_type_name_spelled_in(*inner, rows)
                .with_reference(RefKind::ImmutableReference),
            ResolvedType::MutRef(inner) => self
                .fq_type_name_spelled_in(*inner, rows)
                .with_reference(RefKind::Mut),
            // Structural, so substituting the base reaches it: the base is what
            // a monomorphized call answers, and the projection follows.
            ResolvedType::AssocTypeProjection {
                param_id,
                assoc_name,
                args,
                owning_trait,
                trait_args,
                ..
            } => FqTypeName::projection(
                self.fq_type_name(*param_id),
                assoc_name,
                &self.defs,
                *owning_trait,
                trait_args.as_ref().map(|given| args_of(given)),
            )
            .with_args(args_of(args)),
            ResolvedType::Function {
                is_mut,
                params,
                return_type,
                effects,
            } => FqTypeName::function(
                *is_mut,
                params
                    .iter()
                    .map(|&p| self.fq_type_name_spelled_in(p, rows))
                    .collect(),
                self.fq_type_name_spelled_in(*return_type, rows),
                match rows {
                    RowSpelling::Full => effects.clone(),
                    RowSpelling::Solved => {
                        effects.iter().filter(|e| !e.is_var()).cloned().collect()
                    }
                    RowSpelling::Erased => Vec::new(),
                },
            ),
            ResolvedType::InferVar(var) | ResolvedType::PackVar { var, .. } => {
                FqTypeName::infer(*var)
            }
            // What the solver reads as failed where a type id carries it.
            ResolvedType::Unknown | ResolvedType::Error => {
                FqTypeName::unresolved(&self.mangle_type_name(id))
            }
            ResolvedType::PackElement { pack, walk } => {
                let pack = self.pack_id(*pack);
                let name = pack_element_name(self.param_name(pack), *walk);
                FqTypeName::binder_of(&self.defs, pack.owner, &name)
            }
        }
    }

    fn get_type_name_info(&self, id: TypeId) -> TypeNameInfo {
        match self.get(id) {
            ResolvedType::Primitive(prim) => TypeNameInfo::Primitive(prim.as_str().to_string()),
            ResolvedType::Unit => TypeNameInfo::Unit,
            // A declared type is named by its declaring module too: two modules
            // may declare the same simple name, and a mangled name that omits
            // the module collapses them onto one identity — the hazard
            // `mangle_type_arg_for_generic` documents, reached from here as
            // well.
            // The identity every mangled name embeds, so the mangled
            // spelling: each instantiation is its own type.
            ResolvedType::Struct { def, type_args } => TypeNameInfo::Named(mangle_declared(
                self.struct_head_module(*def),
                &self.struct_mangled_name(*def, type_args),
            )),
            // A generic resource heads its instance bare.
            ResolvedType::Resource { def, type_args } if !type_args.is_empty() => {
                TypeNameInfo::Generic {
                    name: self.decl_name(*def).to_string(),
                    args: self.mangle_type_args_solved(type_args),
                }
            }
            ResolvedType::Variant { def, type_args } if !type_args.is_empty() => {
                TypeNameInfo::Generic {
                    name: mangle_declared(self.def_module(*def), &self.decl_mangled_name(*def)),
                    args: self.mangle_type_args_solved(type_args),
                }
            }
            ResolvedType::Enum { def }
            | ResolvedType::Resource { def, .. }
            | ResolvedType::Variant { def, .. }
            | ResolvedType::Newtype { def, .. }
            | ResolvedType::Flags { def } => {
                TypeNameInfo::Named(mangle_declared(self.def_module(*def), self.decl_name(*def)))
            }
            // A type parameter is a template's own binder, not a declaration.
            ResolvedType::TypeParam { id } => TypeNameInfo::Named(self.param_name(*id).to_string()),
            ResolvedType::AssocParam { .. } => {
                TypeNameInfo::Named(self.fq_type_name(id).to_mangled())
            }
            // A mangled name is an identity, so two unsolved slots sharing a
            // spelling must not collapse. The slot's name is for reading.
            ResolvedType::InferVar(var) => TypeNameInfo::Named(var.to_string()),
            // A tuple is module-independent; its elements stay qualified.
            ResolvedType::Tuple(elems) => TypeNameInfo::Tuple(
                elems
                    .iter()
                    .map(|t| self.mangle_type_arg_solved(*t))
                    .collect(),
            ),
            // One spelling with the receiver's, so a stub's name and a call
            // site's are one.
            resolved @ ResolvedType::Function { .. } => {
                TypeNameInfo::Named(self.fn_receiver_name(resolved).to_mangled())
            }
            ResolvedType::BuiltinArray(elem) => {
                TypeNameInfo::BuiltinArray(self.mangle_type_name(*elem))
            }
            ResolvedType::Shared(held) => TypeNameInfo::Generic {
                name: SHARED_TYPE_NAME.to_string(),
                args: self.mangle_type_args_solved(&[*held]),
            },
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => {
                // For references, use the inner type's name (strip reference)
                TypeNameInfo::Ref(self.mangle_type_name(*inner))
            }
            ResolvedType::AssocTypeProjection {
                param_id,
                assoc_name,
                args,
                ..
            } => {
                let base =
                    assoc_type_projection_name(&self.mangle_type_name(*param_id), assoc_name);
                if args.is_empty() {
                    TypeNameInfo::Named(base)
                } else {
                    TypeNameInfo::Generic {
                        name: base,
                        args: args
                            .iter()
                            .map(|t| self.mangle_type_arg_for_generic(*t))
                            .collect(),
                    }
                }
            }
            ResolvedType::TypePack { id, .. } => {
                TypeNameInfo::Named(type_pack_name(self.param_name(*id)))
            }
            ResolvedType::PackVar { var, .. } => {
                TypeNameInfo::Named(type_pack_name(&var.to_string()))
            }
            // One parameter list cannot name a pack and a parameter alike, so
            // the bare name is unique to the element of the outermost walk.
            ResolvedType::PackElement { pack, walk } => TypeNameInfo::Named(pack_element_name(
                self.param_name(self.pack_id(*pack)),
                *walk,
            )),
            ResolvedType::Never => TypeNameInfo::Named(NEVER_TYPE_NAME.to_string()),
            ResolvedType::Unknown | ResolvedType::Error => TypeNameInfo::Unknown,
        }
    }
}

/// Record how a declaration spells parameter `id`. It spells each of its
/// parameters once, so a second spelling is two parameters taken for one.
fn spell<K: Hash + Eq>(names: &mut IndexMap<K, String>, id: K, name: String) {
    match names.get(&id) {
        Some(held) => assert_eq!(*held, name, "one parameter has one spelling"),
        None => {
            names.insert(id, name);
        }
    }
}

/// What an impl block's target writes.
#[derive(Debug, Clone)]
struct ImplTarget {
    /// The target as a whole, its reference included.
    whole: TypeId,
    /// The arguments of the head it names past any reference, a binder as its
    /// own `TypeParam`.
    args: Vec<TypeId>,
    /// The arguments the block's trait reference writes, empty for an
    /// inherent block.
    trait_args: Vec<TypeId>,
    /// The slots only `trait_args` determine (`G` in `impl<G: Back> Shown<G>
    /// for i32`), each the call's to bind or infer.
    trait_arg_slots: Vec<TypeParamId>,
}

/// What an impl target binds at a receiver's arguments.
#[derive(Debug, Default, Clone)]
pub struct TargetBinding {
    /// The type each of the target's parameters takes.
    pub slots: TypeArgMap,
    /// The type each open receiver variable must take for the target to match.
    pub answers: IndexMap<TypeId, TypeId>,
    /// The elements each pack spread among fixed neighbours takes, which
    /// [`TypeTable::settle_runs`] makes the tuple its slot holds.
    runs: IndexMap<TypeParamId, Vec<TypeId>>,
}

impl TargetBinding {
    /// A binding whose packs' runs are already settled into their slots.
    #[must_use]
    pub fn settled(slots: TypeArgMap, answers: IndexMap<TypeId, TypeId>) -> Self {
        Self {
            slots,
            answers,
            runs: IndexMap::default(),
        }
    }
}

impl TypeTable {
    /// Record what impl block `def`'s target writes: `whole`, and `args` for
    /// the head it names, with what its bounds pin an associated type to
    /// (`pinned`, the `List<X>` of `T: Tr<Assoc = List<X>>`), which determines
    /// the slots it names, and the arguments its trait reference writes.
    pub fn record_impl_target(
        &mut self,
        def: DefId,
        whole: TypeId,
        args: Vec<TypeId>,
        pinned: &[TypeId],
        trait_args: Vec<TypeId>,
    ) {
        // The whole target, since a value blanket's receiver is a parameter no
        // head argument names. One only under a projection there (`G` in
        // `Pair<G::Two<i32>>`) is the trait reference's to bind.
        let mut determined = IndexSet::default();
        self.type_params_matched_in(whole, &mut determined);
        determined.extend(pinned.iter().flat_map(|&ty| self.type_params_in(ty)));
        let trait_arg_slots: Vec<TypeParamId> = trait_args
            .iter()
            .flat_map(|&ty| self.type_params_in(ty))
            .filter(|slot| slot.owner == def && !determined.contains(slot))
            .collect::<IndexSet<_>>()
            .into_iter()
            .collect();
        self.impl_targets.insert(
            def,
            ImplTarget {
                whole,
                args,
                trait_args,
                trait_arg_slots,
            },
        );
    }

    /// The slots of impl block `def` only its trait arguments determine: `G`
    /// in `impl<G: Back> Shown<G> for i32`, or one the target names only under
    /// a projection, `impl<G: Back> Shown<G> for G::T`.
    pub fn impl_trait_arg_slots(&self, def: DefId) -> &[TypeParamId] {
        &self.impl_target(def).trait_arg_slots
    }

    /// Whether impl block `def` has a slot only its trait arguments determine
    /// ([`Self::impl_trait_arg_slots`]). Its instances differ by them alone, so
    /// one is keyed by every slot in slot order rather than by the receiver's
    /// arguments.
    pub fn impl_trait_sets_params(&self, def: DefId) -> bool {
        !self.impl_trait_arg_slots(def).is_empty()
    }

    /// The arguments impl block `def`'s trait reference writes, empty for an
    /// inherent block.
    pub fn impl_trait_args(&self, def: DefId) -> &[TypeId] {
        &self.impl_target(def).trait_args
    }

    /// Impl block `def`'s target head at `head_args`; `None` where the target
    /// is no generic head of that arity.
    pub fn impl_target_at(&mut self, def: DefId, head_args: &[TypeId]) -> Option<TypeId> {
        match self.get(self.impl_target(def).whole) {
            ResolvedType::Struct {
                def: StructDef::Decl(head),
                type_args,
            }
            | ResolvedType::Resource {
                def: head,
                type_args,
            }
            | ResolvedType::Variant {
                def: head,
                type_args,
            } if !type_args.is_empty() && type_args.len() == head_args.len() => {
                let head = *head;
                Some(self.make_generic_instance(head, head_args.to_vec()))
            }
            ResolvedType::Tuple(elems) if elems.len() == head_args.len() => {
                Some(self.make_tuple(head_args.to_vec()))
            }
            _ => None,
        }
    }

    /// Impl block `def`'s target as a whole, its reference included.
    pub fn impl_target_whole(&self, def: DefId) -> TypeId {
        self.impl_target(def).whole
    }

    /// The arguments of the head impl block `def`'s target names past any
    /// reference, a binder as its own `TypeParam`; empty for a non-generic one.
    pub fn impl_target_args(&self, def: DefId) -> &[TypeId] {
        &self.impl_target(def).args
    }

    /// Bind each of `written` against the one in `concrete` at its position
    /// into `slots`, keeping a slot already filled.
    pub fn bind_each_into(
        &mut self,
        written: &[TypeId],
        concrete: &[TypeId],
        slots: &mut TypeArgMap,
    ) {
        for (&written, &concrete) in written.iter().zip(concrete) {
            if let Some(bound) = self.bind_type_params(&[written], &[concrete]) {
                for (slot, ty) in bound {
                    slots.entry(slot).or_insert(ty);
                }
            }
        }
    }

    /// Impl block `def`'s receiver and trait arguments at the instance `args`
    /// key, one argument per slot in slot order.
    pub fn impl_instance_at(&mut self, def: DefId, args: &[TypeId]) -> (TypeId, Vec<TypeId>) {
        let slots = slots_from_impl_args(def, args);
        let receiver = self.substitute_type_params(self.impl_target_whole(def), &slots);
        (receiver, self.impl_trait_args_at(def, &slots))
    }

    /// The arguments impl block `def`'s trait reference writes, at `slots`.
    pub fn impl_trait_args_at(&mut self, def: DefId, slots: &TypeArgMap) -> Vec<TypeId> {
        self.impl_target(def)
            .trait_args
            .clone()
            .into_iter()
            .map(|arg| self.substitute_type_params(arg, slots))
            .collect()
    }

    /// Whether impl block `def` is written for a projection (`G::Of<E>`),
    /// which a receiver matches only through the block's other slots.
    pub fn impl_targets_projection(&self, def: DefId) -> bool {
        matches!(
            self.get(self.impl_target_whole(def)),
            ResolvedType::AssocTypeProjection { .. }
        )
    }

    /// The declaration impl block `def` targets, past any reference.
    pub fn impl_target_decl(&self, def: DefId) -> Option<DefId> {
        self.nominal_def(self.peel_refs(self.impl_target(def).whole))
    }

    /// `receiver`'s arguments as declaration `decl` names them, read at the
    /// link of its newtype chain that `decl` declares: a newtype's own impls
    /// take the newtype's arguments, its base's impls the base's, and a
    /// re-shaping newtype (`type Pair<T> = List<[T, i32]>`) differs on the two.
    /// `None` where no link is `decl`.
    pub fn args_at_decl(&self, receiver: TypeId, decl: DefId) -> Option<Vec<TypeId>> {
        let mut link = self.peel_refs(receiver);
        loop {
            if self.nominal_def(link) == Some(decl) {
                return self.declared_type_args(link);
            }
            let ResolvedType::Newtype { base_type, .. } = self.get(link) else {
                return None;
            };
            link = *base_type;
        }
    }

    /// The link of `receiver`'s newtype chain that impl block `def`'s target
    /// names, the level a newtype inheriting the block is matched at; the
    /// receiver itself where no link is the declaration the target names.
    pub fn link_at_impl_target(&self, def: DefId, receiver: TypeId) -> TypeId {
        let Some(decl) = self.impl_target_decl(def) else {
            return receiver;
        };
        let mut link = receiver;
        loop {
            if self.nominal_def(self.peel_refs(link)) == Some(decl) {
                return link;
            }
            let ResolvedType::Newtype { base_type, .. } = self.get(link) else {
                return receiver;
            };
            link = *base_type;
        }
    }

    /// What `ty` is called as: its representation head, and for a parameter
    /// declared `<F: fn(...)>`, the bound the frame walked now reads it under.
    #[must_use]
    pub fn callable_head(&self, ty: TypeId) -> TypeId {
        let head = self.representation_head(ty);
        self.type_param_id(head)
            .and_then(|id| self.fn_bound(id))
            .unwrap_or(head)
    }

    /// Where `answer` and the closure type `bound` are function types of one
    /// arity, as [`Self::callable_head`] reads them: their parameter and
    /// return types, paired.
    #[must_use]
    pub fn fn_parts_paired(&self, answer: TypeId, bound: TypeId) -> Option<Vec<(TypeId, TypeId)>> {
        let (_, _, parts) = self.function_shape(answer)?;
        let (_, _, bound_parts) = self.function_shape(bound)?;
        (parts.len() == bound_parts.len()).then(|| parts.into_iter().zip(bound_parts).collect())
    }

    /// A function type as [`Self::callable_head`] reads it: whether it is a
    /// `fn mut`, its row, and its parameter types and then its return type.
    /// `None` for any other type.
    fn function_shape(&self, ty: TypeId) -> Option<(bool, Vec<EffectRef>, Vec<TypeId>)> {
        match self.get(self.callable_head(ty)) {
            ResolvedType::Function {
                is_mut,
                params,
                return_type,
                effects,
            } => Some((
                *is_mut,
                self.read_effect_row(effects),
                params.iter().copied().chain([*return_type]).collect(),
            )),
            _ => None,
        }
    }

    fn impl_target(&self, def: DefId) -> &ImplTarget {
        self.impl_targets.get(&def).unwrap_or_else(|| {
            panic!("impl block {def:?} is asked about before its target is recorded")
        })
    }

    /// What `receiver` fills impl block `def`'s one position with where the
    /// block targets a function type: [`Self::function_position`]. `None` for a
    /// block targeting anything else, even a newtype a function type underlies.
    pub fn function_target_position(&self, def: DefId, receiver: TypeId) -> Option<TypeId> {
        let target = self.peel_refs(self.impl_target_whole(def));
        matches!(self.get(target), ResolvedType::Function { .. })
            .then(|| self.function_position(receiver))
            .flatten()
    }

    /// The positions impl block `def`'s target reads off the receiver type
    /// `instance`, or `None` where a reference target's referent names another
    /// declaration than any link of the receiver's referent does: reference
    /// targets share one `&` head, so their referents' heads must agree too.
    pub fn impl_instance_positions(&self, def: DefId, instance: TypeId) -> Option<Vec<TypeId>> {
        let target = self.impl_target(def);
        if let ResolvedType::Ref(written) | ResolvedType::MutRef(written) = self.get(target.whole)
            && let ResolvedType::Ref(asked) | ResolvedType::MutRef(asked) = self.get(instance)
            && self.type_param_id(*written).is_none()
        {
            let head = self.impl_receiver_key(*written);
            let mut link = self.peel_refs(*asked);
            while self.impl_receiver_key(link) != head {
                let ResolvedType::Newtype { base_type, .. } = self.get(link) else {
                    return None;
                };
                link = *base_type;
            }
        }
        let instance = self.peel_refs(instance);
        Some(match self.function_target_position(def, instance) {
            Some(function) => vec![function],
            None => match self.get(instance) {
                ResolvedType::Struct { type_args, .. } => type_args.clone(),
                _ => self.declared_type_args(instance).unwrap_or_default(),
            },
<<<<<<< HEAD
        };
        self.impl_target_reaches(written, &args)
    }

    /// Whether impl block `def` reaches every instance of its head: its target
    /// names a head, not a shape, over distinct binders.
    pub fn impl_covers_every_instance(&self, def: DefId) -> bool {
        let target = self.impl_target(def);
        let names_a_head = match self.get(target.whole) {
            ResolvedType::Ref(_)
            | ResolvedType::MutRef(_)
            | ResolvedType::Unit
            | ResolvedType::Function { .. }
            | ResolvedType::Tuple(_) => false,
            ResolvedType::Primitive(_)
            | ResolvedType::Never
            | ResolvedType::Struct { .. }
            | ResolvedType::Enum { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::BuiltinArray(_)
            | ResolvedType::Shared(_)
            | ResolvedType::Newtype { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => true,
        };
        let mut seen = IndexSet::default();
        names_a_head
            && target.args.iter().all(|&arg| {
                self.type_param_id(arg)
                    .is_some_and(|param| seen.insert(param))
            })
    }

    /// Every recorded impl block reaching only some instances of its head.
    pub fn partial_impls(&self) -> IndexSet<DefId> {
        self.impl_targets
            .keys()
            .copied()
            .filter(|&def| !self.impl_covers_every_instance(def))
            .collect()
    }

    /// What a target writing `written` binds at a receiver with `receiver_args`,
    /// or `None` where it misses it. Unknown arguments pin none. A projection
    /// the target writes meets anything until its base is bound; bound, it
    /// answers the one type the receiver must hold there.
    pub fn impl_target_binding(
        &mut self,
        written: &[TypeId],
        receiver_args: &[TypeId],
    ) -> Option<TypeArgMap> {
        let binding = self.open_impl_target_binding(written, receiver_args, &|_| false)?;
        let slots = self.settle_runs(binding).slots;
        if written
            .iter()
            .any(|&arg| self.contains_assoc_type_projection(arg))
        {
            let answered: Vec<TypeId> = written
                .iter()
                .map(|&arg| self.substitute_type_params(arg, &slots))
                .collect();
            if !self.impl_target_reaches(&answered, receiver_args) {
                return None;
            }
        }
        Some(slots)
    }

    /// Whether impl block `def` reaches a receiver with `receiver_args`, as
    /// [`Self::impl_target_binding`] binds it.
    pub fn impl_binds_receiver(&mut self, def: DefId, receiver_args: &[TypeId]) -> bool {
        let written = self.impl_target_args(def).to_vec();
        self.impl_target_binding(&written, receiver_args).is_some()
    }

    /// Whether a target writing `written` reaches a receiver with
    /// `receiver_args`, as [`Self::impl_target_binding`] binds it.
    pub fn impl_target_reaches(&self, written: &[TypeId], receiver_args: &[TypeId]) -> bool {
        self.open_impl_target_binding(written, receiver_args, &|_| false)
            .is_some()
||||||| 80190d95330
        };
        self.impl_target_reaches(written, &args)
    }

    /// Whether impl block `def` reaches every instance of its head: its target
    /// names a head, not a shape, over distinct binders.
    pub fn impl_covers_every_instance(&self, def: DefId) -> bool {
        let target = self.impl_target(def);
        let names_a_head = match self.get(target.whole) {
            ResolvedType::Ref(_)
            | ResolvedType::MutRef(_)
            | ResolvedType::Unit
            | ResolvedType::Function { .. }
            | ResolvedType::Tuple(_) => false,
            ResolvedType::Primitive(_)
            | ResolvedType::Never
            | ResolvedType::Struct { .. }
            | ResolvedType::Enum { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Variant { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::BuiltinArray(_)
            | ResolvedType::Shared(_)
            | ResolvedType::Newtype { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => true,
        };
        let mut seen = IndexSet::default();
        names_a_head
            && target.args.iter().all(|&arg| {
                self.type_param_id(arg)
                    .is_some_and(|param| seen.insert(param))
            })
    }

    /// Every recorded impl block reaching only some instances of its head.
    pub fn partial_impls(&self) -> IndexSet<DefId> {
        self.impl_targets
            .keys()
            .copied()
            .filter(|&def| !self.impl_covers_every_instance(def))
            .collect()
    }

    /// What a target writing `written` binds at a receiver with `receiver_args`,
    /// or `None` where it misses it. Unknown arguments pin none.
    pub fn impl_target_binding(
        &mut self,
        written: &[TypeId],
        receiver_args: &[TypeId],
    ) -> Option<TypeArgMap> {
        let binding = self.open_impl_target_binding(written, receiver_args, &|_| false)?;
        Some(self.settle_runs(binding).slots)
    }

    /// Whether a target writing `written` reaches a receiver with
    /// `receiver_args`, as [`Self::impl_target_binding`] binds it.
    pub fn impl_target_reaches(&self, written: &[TypeId], receiver_args: &[TypeId]) -> bool {
        self.open_impl_target_binding(written, receiver_args, &|_| false)
            .is_some()
=======
        })
>>>>>>> origin/main
    }

    /// `binding` with each pack's run held in its slot as one tuple.
    pub fn settle_runs(&mut self, mut binding: TargetBinding) -> TargetBinding {
        for (slot, run) in std::mem::take(&mut binding.runs) {
            let tuple = self.make_tuple(run);
            binding.slots.insert(slot, tuple);
        }
        binding
    }

    /// The type parameters `concrete` fills in `written`, at any depth; `None`
    /// where they differ outside a parameter or one would take two types.
    pub fn bind_type_params(
        &mut self,
        written: &[TypeId],
        concrete: &[TypeId],
    ) -> Option<TypeArgMap> {
        let binding = self.matched_type_params(written, concrete)?;
        Some(self.settle_runs(binding).slots)
    }

    fn matched_type_params(
        &self,
        written: &[TypeId],
        concrete: &[TypeId],
    ) -> Option<TargetBinding> {
        let mut binding = TargetBinding::default();
        self.bind_all(written, concrete, &mut binding)
            .then_some(binding)
    }

    fn bind_all(
        &self,
        written: &[TypeId],
        concrete: &[TypeId],
        binding: &mut TargetBinding,
    ) -> bool {
        written.len() == concrete.len()
            && written
                .iter()
                .zip(concrete)
                .all(|(&w, &c)| self.bind_one(w, c, binding))
    }

    fn bind_one(&self, written: TypeId, concrete: TypeId, binding: &mut TargetBinding) -> bool {
        if let Some(slot) = self.type_param_id(written) {
            if let Some(&prior) = binding.slots.get(&slot) {
                return self.agree(prior, concrete, RowBinders::Neither);
            }
            binding.slots.insert(slot, concrete);
            return true;
        }
        // An `_` or an unresolvable name: nothing written to match against.
        if matches!(
            self.get(written),
            ResolvedType::Unknown | ResolvedType::Error
        ) {
            return true;
        }
<<<<<<< HEAD
        // A projection, written inside an `<F: fn(...)>` signature or as a
        // block's target, is its base's binding's, which the solver and
        // `impl_target_binding` check once the base is bound. One still
        // standing off a parameter names no type yet, so the same projection
        // binds what its parts agree on; a part that disagrees leaves the
        // answer to the solver, as two projections can still name one type.
        if self.is_projection(written) {
||||||| 80190d95330
        // A projection, written inside an `<F: fn(...)>` signature or as a
        // block's target, is its base's binding's, which the solver checks
        // once the base is bound. One still standing off a parameter names no
        // type yet, so the same projection binds what its parts agree on; a
        // part that disagrees leaves the answer to the solver, as two
        // projections can still name one type.
        if matches!(self.get(written), ResolvedType::AssocTypeProjection { .. }) {
=======
        // A projection, written inside a closure bound or as a block's target,
        // is its base's binding's, which the solver checks once the base is
        // bound. One still standing off a parameter names no
        // type yet, so the same projection binds what its parts agree on; a
        // part that disagrees leaves the answer to the solver, as two
        // projections can still name one type.
        if matches!(self.get(written), ResolvedType::AssocTypeProjection { .. }) {
>>>>>>> origin/main
            if let Some((written, concrete)) = self.projection_parts(written, concrete) {
                let mut trial = binding.clone();
                if self.bind_all(&written, &concrete, &mut trial) {
                    *binding = trial;
                }
            }
            return true;
        }
        if let Some(agrees) = self.bind_spread(written, concrete, binding) {
            return agrees;
        }
        if let Some(agrees) = self.zip_shapes(written, concrete, RowBinders::Left, |w, c| {
            self.bind_one(w, c, binding)
        }) {
            return agrees;
        }
        // A head written bare (`impl Slot<Box>`) constrains the head alone.
        if self.peel_refs(written) == written
            && self.decl_of_type(written).is_some()
            && self.generic_type_args(written).is_none()
            && self.generic_type_args(concrete).is_some()
        {
            return self.fq_base_type_name(written).head()
                == self.fq_base_type_name(concrete).head();
        }
        written == concrete
    }

    /// A tuple spreading a pack among fixed neighbours (`[A, ..P, B]`) against
    /// a tuple: the neighbours take the ends, and the pack the run between
    /// them. `None` where `written` is no tuple spreading a pack.
    fn bind_spread(
        &self,
        written: TypeId,
        concrete: TypeId,
        binding: &mut TargetBinding,
    ) -> Option<bool> {
        let ResolvedType::Tuple(written) = self.get(written) else {
            return None;
        };
        let at = written.iter().position(|&w| self.is_type_pack(w))?;
        let ResolvedType::Tuple(elements) = self.get(concrete) else {
            return Some(false);
        };
        Some(self.bind_run(written, at, elements, concrete, binding))
    }

    /// `written`, spreading a pack at `at` among fixed neighbours, against
    /// `elements`: the neighbours take the ends, and the pack the run between
    /// them. `whole` is the tuple `elements` make, which a pack with no
    /// neighbours takes as it stands.
    fn bind_run(
        &self,
        written: &[TypeId],
        at: usize,
        elements: &[TypeId],
        whole: TypeId,
        binding: &mut TargetBinding,
    ) -> bool {
        assert!(
            matches!(
                self.get(written[at]),
                ResolvedType::TypePack {
                    mapped_elem: None,
                    ..
                }
            ),
            "a written target spreads a declared pack; a repeat appears only in a signature"
        );
        // A second spread leaves no count to split the elements by.
        if written[at + 1..].iter().any(|&w| self.is_type_pack(w)) {
            return false;
        }
        let after = written.len() - at - 1;
        let Some(end) = elements.len().checked_sub(after).filter(|&end| end >= at) else {
            return false;
        };
        let ends: Vec<TypeId> = elements[..at]
            .iter()
            .chain(&elements[end..])
            .copied()
            .collect();
        // A neighbour takes one element, and a spread in the receiver stands
        // for any number of them.
        if ends.iter().any(|&e| self.is_type_pack(e)) {
            return false;
        }
        let neighbours = written[..at].iter().chain(&written[at + 1..]);
        if !neighbours
            .zip(&ends)
            .all(|(&w, &e)| self.bind_one(w, e, binding))
        {
            return false;
        }
        let slot = self.declared_param(written[at]);
        let run = &elements[at..end];
        let whole = ends.is_empty().then_some(whole);
        let prior = match binding.slots.get(&slot) {
            Some(&prior) => match (self.as_tuple(prior), whole) {
                (Some(prior), _) => Some(prior),
                (None, Some(whole)) => return self.agree(prior, whole, RowBinders::Neither),
                (None, None) => return false,
            },
            None => binding.runs.get(&slot).cloned(),
        };
        if let Some(prior) = prior {
            return prior.len() == run.len()
                && prior
                    .iter()
                    .zip(run)
                    .all(|(&p, &r)| self.agree(p, r, RowBinders::Neither));
        }
        match whole {
            Some(whole) => {
                binding.slots.insert(slot, whole);
            }
            None => {
                binding.runs.insert(slot, run.to_vec());
            }
        }
        true
    }

    /// The base, trait arguments and arguments of `a` and of `b` where both
    /// project one associated type of one trait at as many of each; `None`
    /// otherwise. Trait arguments one side leaves unwritten are not compared.
    fn projection_parts(&self, a: TypeId, b: TypeId) -> Option<(Vec<TypeId>, Vec<TypeId>)> {
        let (
            ResolvedType::AssocTypeProjection {
                param_id: base_a,
                assoc_name: name_a,
                args: args_a,
                owning_trait: trait_a,
                trait_args: trait_args_a,
                ..
            },
            ResolvedType::AssocTypeProjection {
                param_id: base_b,
                assoc_name: name_b,
                args: args_b,
                owning_trait: trait_b,
                trait_args: trait_args_b,
                ..
            },
        ) = (self.get(a), self.get(b))
        else {
            return None;
        };
        let (trait_args_a, trait_args_b) = match (trait_args_a, trait_args_b) {
            (Some(x), Some(y)) => (x.as_slice(), y.as_slice()),
            _ => (&[][..], &[][..]),
        };
        let alike = name_a == name_b
            && trait_a == trait_b
            && args_a.len() == args_b.len()
            && trait_args_a.len() == trait_args_b.len();
        let parts = |base: TypeId, trait_args: &[TypeId], args: &[TypeId]| -> Vec<TypeId> {
            [base]
                .into_iter()
                .chain(trait_args.iter().copied())
                .chain(args.iter().copied())
                .collect()
        };
        alike.then(|| {
            (
                parts(*base_a, trait_args_a, args_a),
                parts(*base_b, trait_args_b, args_b),
            )
        })
    }

    /// Whether two receiver-side types are one.
    fn agree(&self, a: TypeId, b: TypeId, binders: RowBinders) -> bool {
        a == b
            || self
                .zip_shapes(a, b, binders, |x, y| self.agree(x, y, binders))
                .unwrap_or(false)
    }

    /// Whether `each` holds of every pair of parts `a` and `b` line up, or
    /// `None` where they share no outer shape to line parts up by. Two
    /// function types' rows are compared here, `binders` telling which side's
    /// effect parameters are binders.
    fn zip_shapes(
        &self,
        a: TypeId,
        b: TypeId,
        binders: RowBinders,
        mut each: impl FnMut(TypeId, TypeId) -> bool,
    ) -> Option<bool> {
        let mut all = |xs: &[TypeId], ys: &[TypeId]| {
            xs.len() == ys.len() && xs.iter().zip(ys).all(|(&x, &y)| each(x, y))
        };
        match (self.get(a), self.get(b)) {
            (ResolvedType::Ref(x), ResolvedType::Ref(y))
            | (ResolvedType::MutRef(x), ResolvedType::MutRef(y))
            | (ResolvedType::Shared(x), ResolvedType::Shared(y))
            | (ResolvedType::BuiltinArray(x), ResolvedType::BuiltinArray(y)) => {
                Some(all(&[*x], &[*y]))
            }
            (
                ResolvedType::Function {
                    is_mut: x_mut,
                    params: x_params,
                    return_type: x_ret,
                    effects: x_effects,
                },
                ResolvedType::Function {
                    is_mut: y_mut,
                    params: y_params,
                    return_type: y_ret,
                    effects: y_effects,
                },
            ) => Some(
                x_mut == y_mut
                    && rows_agree(
                        &self.read_effect_row(x_effects),
                        &self.read_effect_row(y_effects),
                        binders,
                    )
                    && all(x_params, y_params)
                    && all(&[*x_ret], &[*y_ret]),
            ),
            (
                ResolvedType::AssocTypeProjection {
                    param_id: x_param,
                    assoc_name: x_name,
                    args: x_args,
                    owning_trait: x_trait,
                    trait_args: x_trait_args,
                    assoc_type_bindings: x_bindings,
                },
                ResolvedType::AssocTypeProjection {
                    param_id: y_param,
                    assoc_name: y_name,
                    args: y_args,
                    owning_trait: y_trait,
                    trait_args: y_trait_args,
                    assoc_type_bindings: y_bindings,
                },
            ) => {
                let names = |bindings: &[(String, TypeId)]| -> Vec<String> {
                    bindings.iter().map(|(name, _)| name.clone()).collect()
                };
                let types = |bindings: &[(String, TypeId)]| -> Vec<TypeId> {
                    bindings.iter().map(|&(_, ty)| ty).collect()
                };
                Some(
                    x_name == y_name
                        && x_trait == y_trait
                        && x_trait_args.is_some() == y_trait_args.is_some()
                        && names(x_bindings) == names(y_bindings)
                        && all(&[*x_param], &[*y_param])
                        && all(x_args, y_args)
                        && all(
                            x_trait_args.as_deref().unwrap_or_default(),
                            y_trait_args.as_deref().unwrap_or_default(),
                        )
                        && all(&types(x_bindings), &types(y_bindings)),
                )
            }
            _ => match (self.generic_type_args(a), self.generic_type_args(b)) {
                (Some(x), Some(y)) => Some(
                    self.fq_base_type_name(a).head() == self.fq_base_type_name(b).head()
                        && all(&x, &y),
                ),
                _ => None,
            },
        }
    }

    /// Whether some type instantiates both targets `a` and `b`, their type
    /// parameters kept apart even where they share an id.
<<<<<<< HEAD
    pub fn targets_overlap(&mut self, a: TypeId, b: TypeId) -> bool {
        self.meet_heads([a], [b], Unanswered::MayMeet).is_some()
||||||| 80190d95330
    pub fn targets_overlap(&self, a: TypeId, b: TypeId) -> bool {
        let mut subst = IndexMap::default();
        self.unify_apart((Side::Left, a), (Side::Right, b), &mut subst)
=======
    pub fn targets_overlap(&self, a: TypeId, b: TypeId) -> bool {
        let mut subst = IndexMap::default();
        self.unify_apart((Side::Left, a), (Side::Right, b), &mut subst)
            && self.bounds_hold(&mut subst)
    }

    /// Whether the closure bounds the substitution brings together admit one
    /// type, read once the whole unification is known: a bound checked as it
    /// binds would miss a later binding of the type it met. The closure-bounded
    /// parameters that reach one type meet it and each other. Checking a bound
    /// unifies its parts, so the check repeats until it binds nothing new.
    fn bounds_hold(&self, subst: &mut IndexMap<(Side, TypeParamId), Term>) -> bool {
        loop {
            let bound = subst.len();
            let mut reaching: IndexMap<Term, Vec<(Side, TypeId)>> = IndexMap::default();
            for (&(side, var), &term) in subst.iter() {
                if let Some(fn_bound) = self.declared_fn_bound(var) {
                    reaching
                        .entry(self.walk_term(term, subst))
                        .or_default()
                        .push((side, fn_bound));
                }
            }
            for (reached, bounds) in reaching {
                for (at, &bound) in bounds.iter().enumerate() {
                    let met = self.bound_meets(bound, reached, subst)
                        && bounds[..at]
                            .iter()
                            .all(|&other| self.bounds_meet(bound, other, true, subst));
                    if !met {
                        return false;
                    }
                }
            }
            if subst.len() == bound {
                return true;
            }
        }
>>>>>>> origin/main
    }

    /// Whether every instance of the types `specific` is one of `general`, the
    /// two sides' type parameters kept apart: matching binds only `general`'s,
    /// each parameter once across the list.
    pub fn covers<const N: usize>(&mut self, general: [TypeId; N], specific: [TypeId; N]) -> bool {
        self.meet_heads(general, specific, Unanswered::Apart)
            .is_some_and(|meet| {
                !meet
                    .0
                    .keys()
                    .any(|&(_, param)| specific.iter().any(|&ty| self.mentions_param(ty, param)))
            })
    }

    /// Where the types `a` and `b` of two declarations' heads meet: the most
    /// general instance of both, their type parameters kept apart. `None`
    /// where no type instantiates both.
    pub fn meet<const N: usize>(&mut self, a: [TypeId; N], b: [TypeId; N]) -> Option<Meet> {
        self.meet_heads(a, b, Unanswered::MayMeet)
    }

    /// The meet of two heads, a projection in either compared as the type it
    /// answers where the rest meets. One whose base the meet leaves a
    /// parameter answers nothing yet, and `unanswered` says what it meets.
    fn meet_heads<const N: usize>(
        &mut self,
        a: [TypeId; N],
        b: [TypeId; N],
        unanswered: Unanswered,
    ) -> Option<Meet> {
        let mut meet = Meet(IndexMap::default());
        let mut deferred = Vec::new();
        for (a, b) in a.into_iter().zip(b) {
            if !self.unify_apart(
                (Side::Left, a),
                (Side::Right, b),
                &mut meet.0,
                Some(&mut deferred),
            ) {
                return None;
            }
        }
        // Read where the heads meet, a type tells its parameters apart by
        // their declarations, as `at_meet` does, so both sides are one.
        while let Some(((_, x), (_, y))) = deferred.pop() {
            let [x, y] = [x, y].map(|ty| self.at_meet(&meet, ty));
            let deferring = match unanswered {
                _ if !self.is_projection(x) && !self.is_projection(y) => Some(&mut deferred),
                Unanswered::MayMeet => continue,
                Unanswered::Apart => None,
            };
            if !self.unify_apart((Side::Left, x), (Side::Left, y), &mut meet.0, deferring) {
                return None;
            }
        }
        Some(meet)
    }

    /// Whether `a`, of the first head's declaration, and `b`, of the second's,
    /// are one type wherever the heads meet: read there, a projection the
    /// meet settles answered, they are one without binding a parameter.
    pub fn one_at(&mut self, meet: &Meet, a: TypeId, b: TypeId) -> bool {
        let [a, b] = [a, b].map(|ty| self.at_meet(meet, ty));
        let mut subst = IndexMap::default();
        self.unify_apart((Side::Left, a), (Side::Left, b), &mut subst, None) && subst.is_empty()
    }

    /// What the parameters of the declaration `owner` are where the heads
    /// meet, each one the meet binds.
    pub fn slots_at_meet(&mut self, meet: &Meet, owner: DefId) -> TypeArgMap {
        let bound: Vec<(TypeParamId, TypeId)> = meet
            .0
            .iter()
            .filter(|&(&(_, param), _)| param.owner == owner)
            .map(|(&(_, param), &(_, value))| (param, value))
            .collect();
        bound
            .into_iter()
            .map(|(param, value)| (param, self.at_meet(meet, value)))
            .collect()
    }

    /// `ty`, of either head's declaration, where the heads meet. A parameter
    /// is told apart by its declaration, so two declarations' do not clash.
    pub fn at_meet(&mut self, meet: &Meet, mut ty: TypeId) -> TypeId {
        let values: TypeArgMap = meet
            .0
            .iter()
            .map(|(&(_, param), &(_, value))| (param, value))
            .collect();
        // A value may name a parameter bound in turn; the occurs check keeps
        // the chain finite.
        loop {
            let next = self.substitute_type_params(ty, &values);
            if next == ty {
                return ty;
            }
            ty = next;
        }
    }

    fn is_projection(&self, id: TypeId) -> bool {
        matches!(self.get(id), ResolvedType::AssocTypeProjection { .. })
    }

    /// Unify `a` and `b` into `subst`. A projection is compared by its
    /// spelling, unless `deferred` takes the pair to compare once the rest
    /// has met.
    fn unify_apart(
        &self,
        a: Term,
        b: Term,
        subst: &mut IndexMap<(Side, TypeParamId), Term>,
        mut deferred: Option<&mut Vec<(Term, Term)>>,
    ) -> bool {
        let (a, b) = (self.walk_term(a, subst), self.walk_term(b, subst));
        let var = |(side, id): Term| self.type_param_id(id).map(|param| (side, param));
        match (var(a), var(b)) {
            (Some(x), Some(y)) if x == y => return true,
            (Some(x), _) => return !self.occurs(x, b, subst) && subst.insert(x, b).is_none(),
            (_, Some(y)) => return !self.occurs(y, a, subst) && subst.insert(y, a).is_none(),
            (None, None) => {}
        }
        if self.stands_for_any(a.1) || self.stands_for_any(b.1) {
            return true;
        }
        if a.1 != b.1
            && (self.is_projection(a.1) || self.is_projection(b.1))
            && let Some(deferred) = deferred.as_deref_mut()
        {
            deferred.push((a, b));
            return true;
        }
        self.zip_shapes(a.1, b.1, RowBinders::Both, |x, y| {
            self.unify_apart((a.0, x), (b.0, y), subst, deferred.as_deref_mut())
        })
        .unwrap_or(a.1 == b.1)
    }

    /// Whether `id` may be any type as far as this table can tell: unknown,
    /// an error, or a projection only an instantiation answers.
    fn stands_for_any(&self, id: TypeId) -> bool {
        matches!(
            self.get(id),
            ResolvedType::Unknown | ResolvedType::Error | ResolvedType::AssocTypeProjection { .. }
        )
    }

    /// Whether some instance of the projections and undecided types in `a`
    /// and `b` makes them one type, each parameter standing for itself.
    #[must_use]
    pub fn may_be_one_type(&self, a: TypeId, b: TypeId) -> bool {
        a == b
            || self.stands_for_any(a)
            || self.stands_for_any(b)
            || self.awaits_inference(a)
            || self.awaits_inference(b)
            || self
                .zip_shapes(a, b, RowBinders::Both, |x, y| self.may_be_one_type(x, y))
                .unwrap_or(false)
    }

    /// Whether some function type fits under the closure bound `bound` and is
    /// `reached`, a type the substitution has walked to. A parameter it
    /// reaches stands for any type, or for one under its own closure bound.
    fn bound_meets(
        &self,
        bound: Term,
        reached: Term,
        subst: &mut IndexMap<(Side, TypeParamId), Term>,
    ) -> bool {
        match self.type_param_id(reached.1) {
            Some(param) => self
                .declared_fn_bound(param)
                .is_none_or(|other| self.bounds_meet(bound, (reached.0, other), true, subst)),
            None => self.bounds_meet(bound, reached, false, subst),
        }
    }

    /// Whether some function type fits under the closure bound `bound` and is
    /// `other`: a closure bound itself where `other_is_bound`, else a type.
    /// Against another closure bound, one with the two bounds' parameter and
    /// return types does: a `fn` performing nothing fits under every bound of
    /// those parts. A function type itself fits as a closure bound admits it.
    fn bounds_meet(
        &self,
        (side, bound): Term,
        (other_side, other): Term,
        other_is_bound: bool,
        subst: &mut IndexMap<(Side, TypeParamId), Term>,
    ) -> bool {
        if matches!(self.get(other), ResolvedType::Unknown | ResolvedType::Error) {
            return true;
        }
        let (Some((bound_mut, bound_row, bound_parts)), Some((other_mut, other_row, other_parts))) =
            (self.function_shape(bound), self.function_shape(other))
        else {
            return false;
        };
        let fits = other_is_bound || fn_head_fits((other_mut, &other_row), (bound_mut, &bound_row));
        fits && bound_parts.len() == other_parts.len()
            && bound_parts
                .into_iter()
                .zip(other_parts)
                .all(|(x, y)| self.unify_apart((side, x), (other_side, y), subst))
    }

    /// `term` past every parameter the substitution has bound.
    fn walk_term(&self, mut term: Term, subst: &IndexMap<(Side, TypeParamId), Term>) -> Term {
        while let Some(slot) = self.type_param_id(term.1)
            && let Some(&next) = subst.get(&(term.0, slot))
        {
            term = next;
        }
        term
    }

    /// Whether the parameter `var` appears in `term`, bindings followed: binding
    /// it there would make a type contain itself.
    fn occurs(
        &self,
        var: (Side, TypeParamId),
        term: Term,
        subst: &IndexMap<(Side, TypeParamId), Term>,
    ) -> bool {
        let (side, id) = self.walk_term(term, subst);
        if let Some(slot) = self.type_param_id(id) {
            return (side, slot) == var;
        }
        self.any_constituent(id, &mut |inner| self.occurs(var, (side, inner), subst))
    }
}

/// Which of two impl targets a type parameter belongs to, in
/// [`TypeTable::targets_overlap`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Side {
    Left,
    Right,
}

type Term = (Side, TypeId);

/// What a projection meets in [`TypeTable::meet_heads`] where the meet leaves
/// its base a parameter, so it answers nothing yet.
#[derive(Clone, Copy)]
enum Unanswered {
    /// Any type: some instance of the base may answer it.
    MayMeet,
    /// Only itself: no instance is known to answer it.
    Apart,
}

/// The most general instance of two declarations' heads, as
/// [`TypeTable::meet`] finds it.
pub struct Meet(IndexMap<(Side, TypeParamId), Term>);

/// How many characters of a template's text its type name shows.
const TEMPLATE_NAME_MAX_CHARS: usize = 50;

/// An interned shape with the mangle it was minted under. The mangle renders
/// the shape's field types, and erasure later rewrites a newtype among them
/// to its base: rendering again would spell a different name from the one the
/// `TirStruct` was registered under, so the name is fixed at interning.
#[derive(Debug, Clone)]
struct AnonEntry {
    module: ModuleSource,
    shape: AnonShape,
    mangle: String,
    /// Whether the shape mentions a type parameter, which its types fix.
    open: bool,
    /// Whether a literal wrote the shape, so elaboration emitted its struct.
    written: bool,
    /// The substitutions that make this shape, one per written origin: a
    /// concrete shape is where any number of open ones, and a literal, meet.
    substitutions: Vec<ShapeSubstitution>,
}

/// A dense map from [`TypeId`] to `V`, backed by a `Vec` indexed by `TypeId.0`.
/// `TypeId`s are dense and sequential, so every access is a hash-free array
/// index — [`TypeTable::get`] is the compiler's hottest accessor. The newtype
/// keeps the lone `TypeId`→`usize` conversion in one place. Erased entries are
/// `None`: [`TypeMap::retain`] punches holes rather than renumbering.
#[derive(Debug, Clone)]
pub(crate) struct TypeMap<V> {
    slots: Vec<Option<V>>,
}

impl<V> Default for TypeMap<V> {
    fn default() -> Self {
        Self { slots: Vec::new() }
    }
}

impl<V> TypeMap<V> {
    /// The `TypeId` the next [`Self::push`] will occupy.
    pub(crate) fn next_id(&self) -> TypeId {
        TypeId(self.slots.len() as u32)
    }

    /// Live value at `id`, or `None` if absent, erased, or out of range.
    pub(crate) fn get(&self, id: TypeId) -> Option<&V> {
        self.slots.get(id.0 as usize).and_then(Option::as_ref)
    }

    /// Append a value at the next dense `TypeId` (== [`Self::next_id`]).
    pub(crate) fn push(&mut self, value: V) {
        self.slots.push(Some(value));
    }

    /// Set `id`'s value, growing the backing storage with empty slots as
    /// needed, for a sparse map such as `erasures`.
    pub(crate) fn set_growing(&mut self, id: TypeId, value: V) {
        let idx = id.0 as usize;
        if idx >= self.slots.len() {
            self.slots.resize_with(idx + 1, || None);
        }
        self.slots[idx] = Some(value);
    }

    /// Drop every live slot for which `keep(id, &value)` returns false.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(TypeId, &V) -> bool) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if let Some(value) = slot
                && !keep(TypeId(i as u32), value)
            {
                *slot = None;
            }
        }
    }

    /// Iterate live `(TypeId, &value)` pairs, skipping erased holes.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (TypeId, &V)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| slot.as_ref().map(|v| (TypeId(i as u32), v)))
    }

    /// Iterate the `TypeId`s of every live slot.
    pub(crate) fn ids(&self) -> impl Iterator<Item = TypeId> + '_ {
        self.iter().map(|(id, _)| id)
    }
}

/// A dense set of [`TypeId`], backed by a bitset — the set-shaped companion to
/// [`TypeMap`]. One bit per type, so a transient "visited" set over the type
/// graph costs a small `Vec<u64>` instead of a hash set that reallocates as it
/// grows. Iteration yields ascending `TypeId` order, *not* insertion order.
#[derive(Debug, Clone, Default)]
pub(crate) struct TypeSet {
    words: Vec<u64>,
}

impl TypeSet {
    fn slot(id: TypeId) -> (usize, u64) {
        ((id.0 / 64) as usize, 1u64 << (id.0 % 64))
    }

    /// Insert `id`, returning `true` if it was not already present.
    pub(crate) fn insert(&mut self, id: TypeId) -> bool {
        let (word, mask) = Self::slot(id);
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        let newly = self.words[word] & mask == 0;
        self.words[word] |= mask;
        newly
    }
}

/// [`AssocTypeKey`] for a blanket impl over a reference to its parameter.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RefBlanketAssocTypeKey {
    trait_decl: DefId,
    target_ref: RefKind,
    assoc_name: String,
}

/// A blanket's binding, the trait arguments its impl wrote, and the parameter
/// its target refers to.
#[derive(Debug, Clone)]
struct RefBlanketAssocType {
    trait_args: Vec<TypeId>,
    param: TypeId,
    binding: TypeId,
    impl_def: DefId,
}

/// [`AssocTypeKey`] for a generic impl, whose target is a declaration rather
/// than an instantiated type. `List<T>`, `&List<T>` and `&mut List<T>` each
/// bind `IntoIter` their own way, so the target's reference kind is part of it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GenericAssocTypeKey {
    target_decl: AstId,
    target_ref: Option<RefKind>,
    trait_decl: DefId,
    assoc_name: String,
}

/// What an associated type belongs to. The trait's arguments are not part of
/// it: a bound writes none, so every lookup names them all and
/// [`AssocAnswers`] picks between them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AssocTypeKey {
    receiver: InstanceKey,
    trait_decl: DefId,
    assoc_name: String,
}

/// A type keyed by its declaration and arguments: one key whatever ids spell
/// the arguments.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum InstanceKey {
    Nominal(DefId, Vec<InstanceKey>),
    Ref(Box<InstanceKey>),
    MutRef(Box<InstanceKey>),
    /// The interned slot of the unerased type: a newtype keeps its own impls.
    Other(TypeId),
}

/// The answers registered under one key, by the arguments the impl wrote
/// beyond the declared defaults: `impl Add for Cm` and `impl Add<Inch> for Cm`
/// both give `Output`.
#[derive(Debug, Clone, Default)]
struct AssocAnswers(Vec<AssocAnswer>);

/// The associated types one receiver answers, from
/// [`TypeTable::assoc_types_of`].
#[derive(Debug, Clone)]
pub struct ReceiverAssocTypes(Vec<(AssocTypeKey, AssocAnswers)>);

/// One impl's answer: the trait arguments its header writes, which a bare
/// bound tells apart by their absence, and those with the trait's defaults
/// filled, which a projection reached at full arguments compares. A generic
/// impl's answer is written over the parameters of `impl_def`, whose target
/// binds them at an instance; one with no impl block, a synthesized impl's, is
/// written over the declaration's own parameters.
#[derive(Debug, Clone, Default)]
struct AssocAnswer {
    written: Vec<TypeId>,
    filled: Option<Vec<TypeId>>,
    answer: TypeId,
    impl_def: Option<DefId>,
}

impl AssocAnswers {
    fn insert(
        &mut self,
        written: Vec<TypeId>,
        filled: Option<Vec<TypeId>>,
        answer: TypeId,
        impl_def: Option<DefId>,
    ) {
        let entry = AssocAnswer {
            written,
            filled,
            answer,
            impl_def,
        };
        match self.0.iter_mut().find(|slot| slot.written == entry.written) {
            Some(slot) => *slot = entry,
            None => self.0.push(entry),
        }
    }

    /// The one answer a bound names: the bare instantiation where one is
    /// registered, else whatever the arguments-writing impls agree on. A bound
    /// writes no arguments, so it cannot pick between impls that disagree.
    fn bare(&self) -> Option<TypeId> {
        one_assoc_answer(self.tagged())
    }

    /// The entry [`Self::bare`] answers from, whose impl frame its answer is
    /// written in: a bare one where one is registered.
    fn bare_entry(&self) -> Option<&AssocAnswer> {
        let answer = self.bare()?;
        let any_bare = self.0.iter().any(|entry| entry.written.is_empty());
        self.0
            .iter()
            .find(|entry| (entry.written.is_empty() || !any_bare) && entry.answer == answer)
    }

    /// The answer of the impl reached at `trait_args`, where they are known
    /// and an impl's, defaults filled, are exactly them; else [`Self::bare`].
    fn at(&self, trait_args: Option<&[TypeId]>) -> Option<TypeId> {
        trait_args
            .and_then(|wanted| {
                self.0
                    .iter()
                    .find(|entry| {
                        entry
                            .filled
                            .as_deref()
                            .is_some_and(|filled| filled == wanted)
                    })
                    .map(|entry| entry.answer)
            })
            .or_else(|| self.bare())
    }

    /// Each answer paired with whether a bare bound names it, for a caller
    /// weighing answers from several traits at once.
    fn tagged(&self) -> impl Iterator<Item = (bool, TypeId)> + Clone {
        self.0
            .iter()
            .map(|entry| (entry.written.is_empty(), entry.answer))
    }

    /// Every type the answers hold: the answers and the arguments filing them.
    fn types(&self) -> impl Iterator<Item = TypeId> + '_ {
        self.0.iter().flat_map(|entry| {
            entry
                .written
                .iter()
                .chain(entry.filled.iter().flatten())
                .copied()
                .chain([entry.answer])
        })
    }
}

/// The Component Model coordinate `module` is addressed by, or `None` where it
/// declares nothing at that boundary. A `core:` module carries no namespace.
fn cm_module_key(
    name: &str,
    module: &ModuleSource,
) -> Option<(String, Option<CmNamespace>, String)> {
    match module {
        ModuleSource::Binding {
            namespace,
            interface,
        } => Some((
            name.to_string(),
            Some(*namespace),
            interface.as_str().to_string(),
        )),
        ModuleSource::Core { name: cm_name } => {
            Some((name.to_string(), None, cm_name.as_str().to_string()))
        }
        _ => None,
    }
}

/// The one answer among `candidates`, preferring those a bare bound names when
/// any is registered: a bound writes no trait arguments, so an impl that does
/// is consulted only when nothing else answers. `None` when they disagree.
fn one_assoc_answer<T: Copy + PartialEq>(
    candidates: impl Iterator<Item = (bool, T)> + Clone,
) -> Option<T> {
    let bare = candidates.clone().any(|(bare, _)| bare);
    let mut answers = candidates
        .filter(|(is_bare, _)| *is_bare || !bare)
        .map(|(_, answer)| answer);
    let first = answers.next()?;
    answers.all(|answer| answer == first).then_some(first)
}

/// Whether a slot search descends into a projection's base or stops there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Through {
    Projection,
    ProjectionStops,
}

static NO_PARAMS: TypeArgMap = IndexMap::with_hasher(FxBuildHasher);
static NO_VARS: IndexMap<InferVarId, TypeId> = IndexMap::with_hasher(FxBuildHasher);
static NO_PROJECTIONS: SlotProjections = IndexMap::with_hasher(FxBuildHasher);
static NO_ROWS: EffectRows = IndexMap::with_hasher(FxBuildHasher);
static NO_SUBTERMS: IndexMap<TypeId, TypeId> = IndexMap::with_hasher(FxBuildHasher);
static NO_RENAMES: IndexMap<TypeParamId, TypeParamId> = IndexMap::with_hasher(FxBuildHasher);

/// Which effects a type's spelling writes in its function types' rows. A row
/// selects an impl, so instances whose arguments differ only there answer
/// different names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowSpelling {
    /// Every effect, variables included.
    Full,
    /// Every effect but a variable.
    Solved,
    /// No effect: a function type as [`TypeTable::erase_type`] leaves it.
    Erased,
}

/// Which of two types matched against each other writes binders. An effect
/// parameter on that side stands for whatever row meets what is named beside
/// it; one on the other side is rigid, an effect of its own.
#[derive(Clone, Copy)]
enum RowBinders {
    Left,
    Both,
    Neither,
}

impl RowBinders {
    fn on(self, left: bool) -> bool {
        match self {
            Self::Left => left,
            Self::Both => true,
            Self::Neither => false,
        }
    }
}

/// Whether two function types' rows can be one: equal, or an open one holding
/// what the other names. A binder is open, and so is a variable, which stands
/// for the row the effect check solves it to, and that only grows.
fn rows_agree(a: &[EffectRef], b: &[EffectRef], binders: RowBinders) -> bool {
    let opens = |e: &EffectRef, left: bool| e.is_var() || (e.is_param() && binders.on(left));
    let is_open = |row: &[EffectRef], left: bool| row.iter().any(|e| opens(e, left));
    let named_in = |row: &[EffectRef], left: bool, other: &[EffectRef]| {
        row.iter()
            .filter(|e| !opens(e, left))
            .all(|e| other.contains(e))
    };
    match (is_open(a, true), is_open(b, false)) {
        (false, false) => a == b,
        (true, false) => named_in(a, true, b),
        (false, true) => named_in(b, false, a),
        (true, true) => true,
    }
}

/// What one substitution replaces, leaf by leaf: a declaration's slots, solved
/// inference variables, a generic associated type's own parameters, the
/// projections a use site answers, and the effect parameters and variables in
/// a function type's row.
#[derive(Clone, Copy)]
struct Leaves<'s> {
    params: &'s TypeArgMap,
    vars: &'s IndexMap<InferVarId, TypeId>,
    family: Option<FamilyAt<'s>>,
    projections: &'s SlotProjections,
    rows: &'s EffectRows,
    /// Whole types replaced wherever they stand, before any leaf inside them.
    subterms: &'s IndexMap<TypeId, TypeId>,
    /// Parameters moved to another place, name and pack shape kept, where
    /// `params` fills none.
    renames: &'s IndexMap<TypeParamId, TypeParamId>,
}

/// One generic associated type's parameters, and the arguments a projection
/// gives them.
#[derive(Clone, Copy)]
struct FamilyAt<'s> {
    owning_trait: DefId,
    assoc_name: &'s str,
    args: &'s [TypeId],
}

impl Leaves<'static> {
    const NONE: Self = Self {
        params: &NO_PARAMS,
        vars: &NO_VARS,
        family: None,
        projections: &NO_PROJECTIONS,
        rows: &NO_ROWS,
        subterms: &NO_SUBTERMS,
        renames: &NO_RENAMES,
    };
}

impl Leaves<'_> {
    fn is_empty(&self) -> bool {
        self.params.is_empty()
            && self.vars.is_empty()
            && self.family.is_none_or(|at| at.args.is_empty())
            && self.projections.is_empty()
            && self.rows.is_empty()
            && self.subterms.is_empty()
            && self.renames.is_empty()
    }

    /// `effects` with each parameter or variable this substitution names
    /// replaced by its row, each effect once.
    fn row(&self, effects: &[EffectRef]) -> Vec<EffectRef> {
        let mut out: Vec<EffectRef> = Vec::new();
        for effect in effects {
            let replaced = effect.row_var().and_then(|var| self.rows.get(&var));
            for e in replaced.map_or(std::slice::from_ref(effect), Vec::as_slice) {
                if !out.contains(e) {
                    out.push(e.clone());
                }
            }
        }
        out
    }
}

/// What [`TypeTable::reaches_in`] looks for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Reach {
    /// What a callee handed the value may write through: a `&mut`, and what
    /// [`Self::BeneathRef`] finds beneath a `&`.
    MutRef,
    /// What a `&` still lets a callee write through: a cell, or a function's
    /// captures. A `&mut` beneath it grants reading alone.
    BeneathRef,
    /// An object of this [`TypeTable::object_kind`].
    Object(TypeId),
    /// An object of this kind among the value's data, which a reader reaches
    /// without running code: a function's captures and a resource's state are
    /// reached only by the code behind them.
    Data(TypeId),
}

/// An answer about each type, computed once. Valid while the facts the answer
/// reads stay fixed.
pub struct TypeMemo<V> {
    answers: RefCell<IndexMap<TypeId, V>>,
}

impl<V> Default for TypeMemo<V> {
    fn default() -> Self {
        Self {
            answers: RefCell::default(),
        }
    }
}

impl<V: Copy> TypeMemo<V> {
    /// `compute` may ask this memo of other types: no borrow is held across it.
    pub fn get_or_compute(&self, key: TypeId, compute: impl FnOnce() -> V) -> V {
        if let Some(&answer) = self.answers.borrow().get(&key) {
            return answer;
        }
        let answer = compute();
        self.answers.borrow_mut().insert(key, answer);
        answer
    }
}

/// An anonymous struct's shape, interned by its field list.
///
/// Minted only by [`TypeTable::intern_anon_struct`]. Two literals of the same
/// shape reach one of these, which is why the shape is the identity and no
/// declaration is involved.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AnonStructId(u32);

impl std::fmt::Debug for AnonStructId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Anon({})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{AstId, AstIdSpace};
    use crate::intern::StringInterner;
    use crate::tir::ProjectionAnswer;
    use std::assert_matches;

    #[test]
    fn test_primitive_constants() {
        let table = TypeTable::new();
        assert_matches!(
            table.get(TypeTable::I32),
            ResolvedType::Primitive(PrimitiveType::I32)
        );
        assert_matches!(
            table.get(TypeTable::BOOL),
            ResolvedType::Primitive(PrimitiveType::Bool)
        );
        // Note: String is now a user-defined struct, not a builtin type
        assert_matches!(table.get(TypeTable::UNIT), ResolvedType::Unit);
    }

    #[test]
    fn erasure_keeps_every_type_that_is_its_own_erasure() {
        let mut table = TypeTable::new();
        let cell = table.intern(ResolvedType::Shared(TypeTable::I32));
        table.erase_newtypes_and_flags();
        assert!(table.iter_type_ids().any(|id| id == TypeTable::BOOL));
        assert!(table.iter_type_ids().any(|id| id == cell));
        table.erase_cells();
        assert!(table.iter_type_ids().any(|id| id == TypeTable::BOOL));
        assert!(table.iter_type_ids().all(|id| id != cell));
    }

    /// A `&X` and a `&mut X` name one cell at any depth, and stay two types.
    #[test]
    fn references_to_one_cell_share_its_key() {
        let mut table = TypeTable::new();
        let shared = table.make_ref(TypeTable::I32);
        let mutable = table.make_mut_ref(TypeTable::I32);
        let deep_shared = table.make_ref(shared);
        let deep_mutable = table.make_ref(mutable);

        assert_ne!(shared, mutable);
        assert_eq!(table.cell_payload(mutable), Some(TypeTable::I32));
        assert_eq!(table.cell_key(shared), table.cell_key(mutable));
        assert_eq!(table.cell_key(deep_shared), table.cell_key(deep_mutable));
        assert_ne!(table.cell_key(shared), table.cell_key(deep_shared));
        assert_eq!(table.heap_object_key(mutable), Some(table.cell_key(shared)));
        assert_ne!(table.cell_key(shared), TypeTable::I32);
        assert_eq!(table.heap_object_key(TypeTable::I32), None);
    }

    /// A surviving anonymous struct spells itself with its field types, which
    /// nothing else may keep alive once the optimizer has split the value.
    #[test]
    fn retain_keeps_an_anonymous_shapes_field_types() {
        let mut table = TypeTable::new();
        let field = table.intern(ResolvedType::Ref(TypeTable::I64));
        let module = ModuleSource::Core {
            name: StringInterner::new().intern("test"),
        };
        let shape = table.intern_anon_struct(module, vec![("a".to_string(), field)]);
        let anon = table.make_struct(StructDef::Anon(shape));
        let mut keep = IndexSet::default();
        keep.insert(anon);
        table.retain(&keep);

        assert_eq!(table.name(anon), "{ a: &i64 }");
    }

    /// A closure-bound parameter's rows are its bound's, a bound naming its
    /// own parameter (`G: fn(G) with E`) included, where the walk ends.
    #[test]
    fn a_closure_bound_carries_its_row_to_the_parameter_it_bounds() {
        let mut table = TypeTable::new();
        let effect = |name: &str| EffectParam {
            binder: AstId::new(AstIdSpace::next(), 0),
            name: name.to_string(),
        };
        let (e, d) = (effect("E"), effect("D"));
        let f = table.make_type_param(DefId::for_test(0), "F".to_string(), 0);
        let g = table.make_type_param(DefId::for_test(0), "G".to_string(), 1);
        let f_bound = table.make_function_with_mut(
            false,
            vec![],
            TypeTable::UNIT,
            vec![EffectRef::Param(e.clone())],
        );
        let g_bound = table.make_function_with_mut(
            false,
            vec![g],
            TypeTable::UNIT,
            vec![EffectRef::Param(d.clone())],
        );
        for (param, bound) in [(f, f_bound), (g, g_bound)] {
            let id = table.type_param_id(param).expect("a parameter");
            table.bound_by_fn(id, bound);
        }
        for (param, row) in [(f, e), (g, d)] {
            let mut found = IndexSet::default();
            table.effect_params_in(param, &mut found);
            assert!(found.contains(&row), "{found:?}");
        }
    }

    #[test]
    #[should_panic(expected = "type_id_of_decl")]
    fn type_id_of_decl_panics_when_unregistered() {
        let table = TypeTable::new();
        let unregistered = AstId::new(AstIdSpace::next(), 0);
        let _ = table.type_id_of_decl(unregistered);
    }

    fn make_projection(table: &mut TypeTable, base: TypeId, assoc: &str) -> TypeId {
        table.make_assoc_type_projection(
            base,
            DefId::for_test(0),
            None,
            assoc.to_string(),
            vec![],
            vec![],
        )
    }

    /// A use site's answer for a generic associated type is the binding, its
    /// own parameters open, so the projection's arguments fill them; the
    /// arguments themselves take the substitution first.
    #[test]
    fn a_family_answer_is_instantiated_at_the_projection_arguments() {
        let mut table = TypeTable::new();
        let self_param = table.make_type_param(DefId::for_test(0), "Self".to_string(), 0);
        let method_param = table.make_type_param(DefId::for_test(0), "E".to_string(), 1);
        let projection = table.make_assoc_type_projection(
            self_param,
            DefId::for_test(0),
            None,
            "Item".to_string(),
            vec![method_param],
            vec![],
        );
        let open = table.family_params(DefId::for_test(0), "Item", &["E".to_string()]);
        let family = table.make_builtin_array(open[0]);

        let substituted = table.substitute_type_params_with(
            projection,
            &TypeArgMap::from_iter([(test_param(1), TypeTable::U8)]),
            &answer_item(DefId::for_test(0), family),
        );

        assert_eq!(substituted, table.make_builtin_array(TypeTable::U8));
    }

    /// Instantiating one family leaves another's parameters standing: a
    /// binding of `Buf<E>` may mention `Thing`'s parameter at the same index.
    #[test]
    fn instantiating_a_family_leaves_another_familys_parameters() {
        let mut table = TypeTable::new();
        let buf = table.family_params(DefId::for_test(0), "Buf", &["E".to_string()])[0];
        let thing = table.family_params(DefId::for_test(0), "Thing", &["X".to_string()])[0];
        let of_buf = table.make_builtin_array(buf);
        let of_thing = table.make_builtin_array(thing);

        let at = |table: &mut TypeTable, family| {
            table.instantiate_family(DefId::for_test(0), "Buf", family, &[TypeTable::U8])
        };

        assert_eq!(
            at(&mut table, of_buf),
            table.make_builtin_array(TypeTable::U8)
        );
        assert_eq!(at(&mut table, of_thing), of_thing);
    }

    /// Substituting a projection's base rewrites the projection even when the
    /// replacement is itself a parameter. `Self::Item` under `Self := I` is
    /// `I::Item`, not `Self::Item` — a trait signature instantiated for an
    /// impl's receiver slot is the case that needs it.
    #[test]
    fn substitute_rewrites_projection_base_to_another_param() {
        let mut table = TypeTable::new();
        let self_param = table.make_type_param(DefId::for_test(0), "Self".to_string(), 0);
        let projection = make_projection(&mut table, self_param, "Item");

        let receiver = table.make_type_param(DefId::for_test(2), "I".to_string(), 1);
        let substitution = TypeArgMap::from_iter([(test_param(0), receiver)]);
        let substituted = table.substitute_type_params(projection, &substitution);

        let ResolvedType::AssocTypeProjection {
            param_id,
            assoc_name,
            ..
        } = table.get(substituted).clone()
        else {
            panic!("expected a projection, got {:?}", table.get(substituted));
        };
        assert_eq!(param_id, receiver);
        assert_eq!(assoc_name, "Item");
    }

    /// A frame is abstract over what `Self::X` means as well as over its
    /// slots, and only the use site can say. Given the answer, the projection
    /// is replaced by it rather than rebuilt over the substituted base.
    #[test]
    fn a_projection_answer_replaces_the_projection() {
        let mut table = TypeTable::new();
        let self_param = table.make_type_param(DefId::for_test(0), "Self".to_string(), 0);
        let projection = make_projection(&mut table, self_param, "Item");

        let receiver = table.make_type_param(DefId::for_test(2), "I".to_string(), 1);
        let substituted = table.substitute_type_params_with(
            projection,
            &TypeArgMap::from_iter([(test_param(0), receiver)]),
            &answer_item(DefId::for_test(0), TypeTable::U8),
        );

        assert_eq!(substituted, TypeTable::U8);
    }

    /// Parameter `index` of the declaration these tests write in.
    fn test_param(index: u32) -> TypeParamId {
        TypeParamId {
            owner: DefId::for_test(0),
            index,
        }
    }

    fn answer_item(trait_: DefId, answer: TypeId) -> SlotProjections {
        SlotProjections::from_iter([(
            test_param(0),
            vec![ProjectionAnswer::at_any(trait_, "Item".to_string(), answer)],
        )])
    }

    /// An answer is for one trait's associated type: another trait declaring
    /// the same name on the same slot is a different projection.
    #[test]
    fn an_answer_for_another_trait_leaves_the_projection() {
        let mut table = TypeTable::new();
        let self_param = table.make_type_param(DefId::for_test(0), "Self".to_string(), 0);
        let projection = make_projection(&mut table, self_param, "Item");

        let receiver = table.make_type_param(DefId::for_test(2), "I".to_string(), 1);
        let substituted = table.substitute_type_params_with(
            projection,
            &TypeArgMap::from_iter([(test_param(0), receiver)]),
            &answer_item(DefId::for_test(1), TypeTable::U8),
        );

        let ResolvedType::AssocTypeProjection { param_id, .. } = table.get(substituted).clone()
        else {
            panic!("expected a projection, got {:?}", table.get(substituted));
        };
        assert_eq!(param_id, receiver);
    }

    /// An unanswered name leaves the projection abstract over the substituted
    /// base — the frame simply does not know, and inventing an answer would
    /// be worse than deferring to monomorphization.
    #[test]
    fn an_unanswered_projection_stays_abstract() {
        let mut table = TypeTable::new();
        let self_param = table.make_type_param(DefId::for_test(0), "Self".to_string(), 0);
        let projection = make_projection(&mut table, self_param, "Iter");

        let receiver = table.make_type_param(DefId::for_test(2), "I".to_string(), 1);
        let substituted = table.substitute_type_params_with(
            projection,
            &TypeArgMap::from_iter([(test_param(0), receiver)]),
            &answer_item(DefId::for_test(0), TypeTable::U8),
        );

        let ResolvedType::AssocTypeProjection { param_id, .. } = table.get(substituted).clone()
        else {
            panic!("expected a projection");
        };
        assert_eq!(param_id, receiver);
    }

    /// A substitution that misses the base leaves the projection interned as
    /// it was, so callers keeping `TypeId` identity are unaffected.
    #[test]
    fn substitute_leaves_unrelated_projection_untouched() {
        let mut table = TypeTable::new();
        let self_param = table.make_type_param(DefId::for_test(0), "Self".to_string(), 0);
        let projection = make_projection(&mut table, self_param, "Item");

        let substitution = TypeArgMap::from_iter([(test_param(7), TypeTable::I32)]);
        assert_eq!(
            table.substitute_type_params(projection, &substitution),
            projection
        );
    }
}
