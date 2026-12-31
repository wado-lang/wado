//! [`TypeSystem`] — pipeline-wide type knowledge. Every field is `'static`,
//! [`Arc`]- or [`Rc`]-wrapped, so a `Clone` is a shallow copy each per-module
//! [`super::Elaborator`] holds. A field belongs here only if it fits the type
//! system itself: per-call mutable state does not, even when cache-shaped, since
//! sharing a recursion stack across module walks would leak frames between them.

use std::cell::RefCell;
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Arc;

use crate::affine_holding::{Held, HeldTypes, holds_affine};
use crate::ast::{BinaryOp, Expr, Literal, RangeKind};
use crate::builtin_registry::BuiltinRegistry;
use crate::compiler_item::CompilerItem;
use crate::component_model::CmInterfaceRegistry;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::synthesis::template::{eq_from_written_cmp, written_impl_reaches_where};
use crate::tir::{ResolvedType, StructDef, TypeId, TypeParamId, range_item};
use crate::type_table::TypeTable;

use super::sem::decls::ModuleDecls;
use super::trait_env::{NamespaceImports, TraitEnv};
use super::types::{DataDecls, TypeLookup};
use super::util::bound_param_name;
use crate::ast::{AstId, Function, GenericParam, SelfKind};
use crate::defs::DefId;
use crate::elaborator::sig::{self, DeclSig, MethodSig};
use crate::elaborator::solver_bridge::SolverBridge;
use crate::name::{ARRAY_TYPE_NAME, FqTypeName, RefKind, TUPLE_TYPE_NAME};
use crate::resolve::Resolutions;
use crate::semantics::ParamDestination;

/// Pipeline-wide type knowledge — the type arena, the cross-module decl
/// indices, the registries, and the read-only caches built once at
/// `annotate_modules` time.
///
/// See the module-level documentation for the membership rule and the
/// rationale for the `Elaborator` caches that were removed rather than
/// migrated here.
#[derive(Clone)]
pub(crate) struct TypeSystem {
    /// Shared type arena. Anonymous structs synthesised from struct
    /// literals and monomorphised instances created during reify intern
    /// through this same table; the `Rc<RefCell<…>>` is the one piece of
    /// shared interior mutability the WEP explicitly preserves.
    pub(crate) type_table: Rc<RefCell<TypeTable>>,

    /// Every loaded module's data declarations. Built during the
    /// annotate-decls pass; read-only afterwards.
    pub(crate) data: Rc<DataDecls>,

    /// What every type/trait reference site in the program refers to, resolved
    /// once from the module that wrote it. The single producer of declaration
    /// identity from written syntax (WEP 2026-08-12).
    pub(crate) resolutions: Rc<Resolutions>,

    /// Immutable trait knowledge base: impl indices, trait declarations,
    /// and blanket impls. Built once by [`TraitEnv::build`] and shared
    /// across every per-module elaborator via `Arc`.
    pub(crate) trait_env: Arc<TraitEnv>,
    /// Whether every declaration is resolved, which selection waits for before
    /// it asks the solver. It asks in every profile, so that a debug and a
    /// release build cannot choose different impls (WEP 2026-09-01). The type
    /// table holds the solver, since a body's own declarations reach it as
    /// annotate resolves them and every clone of this system shares the table.
    pub(crate) decls_resolved: bool,

    /// Registries the elaborator queries. The Component-Model
    /// `WorldRegistry` is built by the same `CmInterfaceRegistry::build_from_stdlib`
    /// call but lives on [`super::orchestration::AnnotateState`] instead
    /// of here — the elaborator never asks "what does world X export?",
    /// only post-elaborator stages (link, synthesis, DCE) do.
    pub(crate) cm_interface_registry: std::sync::Arc<CmInterfaceRegistry>,
    pub(crate) builtin_registry: Rc<BuiltinRegistry>,

    /// Pre-loaded file contents for `#include_str` / `#include_bytes`.
    /// Key: `[module_source_display, include_path]`, value: raw bytes.
    pub(crate) included_files: Rc<IndexMap<[String; 2], Vec<u8>>>,

    /// Per-module index from function name → position in `module.items`
    /// for O(1) lookup. Built globally during annotate; read-only
    /// afterwards.
    pub(crate) loaded_module_func_indices: Rc<IndexMap<ModuleSource, IndexMap<String, usize>>>,

    /// What a site naming an `#[unavailable]` declaration reports, by the
    /// declaration. The sentence is rendered once here, where the declaring
    /// `impl` or `trait` is in hand to qualify the name.
    /// See [WEP: Declared Absence](../../../docs/wep-2026-09-13-declared-absence.md).
    pub(crate) unavailable: Rc<IndexMap<DefId, String>>,

    /// Every source declaration's decl-pass facts — signatures, globals,
    /// associated constants, data sections. See [`super::sig::Signatures`]
    /// for the membership rule.
    pub(crate) signatures: Rc<sig::Signatures>,
}

impl TypeSystem {
    /// A [`TypeLookup`] standing in `module`, reading `walk`'s additions ahead
    /// of the program's declarations.
    pub(crate) fn type_lookup<'s>(
        &'s self,
        namespace_imports: &'s NamespaceImports,
        walk: &'s ModuleDecls,
    ) -> TypeLookup<'s> {
        TypeLookup {
            resolutions: &self.resolutions,
            namespace_imports,
            program: &self.data,
            walk,
        }
    }

    /// [`TypeTable::reference_mutability`].
    pub(crate) fn reference_mutability(&self, ty: TypeId) -> Option<bool> {
        self.type_table.borrow().reference_mutability(ty)
    }

    /// The `TypeId` of each field of the struct `type_id` names, in declaration
    /// order, or `None` if it names no registered struct. Keyed by the type
    /// itself rather than a spelling of it, which is what every caller holds:
    /// each reached one by destructuring a `ResolvedType`.
    ///
    /// An anonymous shape answers from its head: it has fields like any other
    /// struct, and no declaration to reach them through.
    pub(crate) fn struct_field_type_ids_of(&self, type_id: TypeId) -> Option<Vec<TypeId>> {
        {
            let table = self.type_table.borrow();
            if let ResolvedType::Struct {
                def: StructDef::Anon(shape),
                ..
            } = table.get(table.peel_spelled_refs(type_id))
            {
                return Some(
                    table
                        .anon_struct_fields(*shape)
                        .iter()
                        .map(|(_, ty)| *ty)
                        .collect(),
                );
            }
        }
        let info = self.data.struct_fields.get(&self.type_def(type_id)?)?;
        Some(info.fields.iter().map(|(_, tid, _)| *tid).collect())
    }

    /// Whether `type_id` is, or holds at any depth, an affine type: what
    /// makes a binding of it move-only.
    pub(crate) fn carries_affine(&self, type_id: TypeId) -> bool {
        holds_affine(self, type_id)
    }

    /// Whether a value of `type_id` is move-only in a body whose `affine`
    /// type parameters are `affine_params`: it holds an affine type, or one of
    /// those parameters, at any depth.
    pub(crate) fn is_affine(&self, type_id: TypeId, affine_params: &[TypeId]) -> bool {
        holds_affine(
            &AffineParams {
                types: self,
                affine_params,
            },
            type_id,
        )
    }

    /// Whether dropping a value of `type_id` acts on something, in a body
    /// whose `affine` type parameters are `affine_params`: what a reference
    /// into a local of it guards (`DropGlue`).
    pub(crate) fn carries_drop_glue(
        &self,
        type_id: TypeId,
        affine_params: &[TypeId],
        implements_drop: &dyn Fn(DefId) -> bool,
    ) -> bool {
        holds_affine(
            &DropGlue {
                params: AffineParams {
                    types: self,
                    affine_params,
                },
                implements_drop,
            },
            type_id,
        )
    }

    /// The index of the first field or case of the declaration `type_id` whose
    /// type is affine in every instantiation: one a type parameter reaches
    /// holds nothing here.
    pub(crate) fn first_affine_member(&self, type_id: TypeId) -> Option<usize> {
        let Held::Members { members, .. } = self.members_held(type_id) else {
            return None;
        };
        members
            .into_iter()
            .position(|member| holds_affine(self, member))
    }

    /// Whether a value of `type_id` reaches what a call handed it may write
    /// through without performing an effect: a `&mut` it is or holds at any
    /// depth short of a `&`, which grants reading alone; a cell; or a
    /// function, whose captures no type shows. A resource's state is reached
    /// only by its operations, which a callee declares.
    pub(crate) fn reaches_mut_ref(&self, type_id: TypeId) -> bool {
        self.reaches(type_id, &|ty, resolved| {
            matches!(resolved, ResolvedType::Function { .. })
                || self.type_table.borrow().is_cell(ty)
        }) || self.reaches_from(
            type_id,
            &|_, resolved| matches!(resolved, ResolvedType::MutRef(_)),
            Through::MutRefs,
            &mut IndexSet::default(),
        )
    }

    /// Whether a value of `type_id` may hold a reference: one it is or holds at
    /// any depth, a function's captures, or a type parameter, which a caller
    /// may bind to one.
    pub(crate) fn may_hold_reference(&self, type_id: TypeId) -> bool {
        self.may_hold_reference_from(type_id, true, None, &mut IndexSet::default())
    }

    /// The declaration `callee` is called by.
    fn callee_decl(&self, callee: DefId) -> Option<&DeclSig> {
        match self.callee_method_sig(callee) {
            Some(sig) => Some(&sig.decl),
            None => self.signatures.function_sig(callee).map(|sig| &sig.decl),
        }
    }

    /// How `expr` lends the place it names, where it calls a projection or is
    /// a name that was lent one. `names` answers how a name was lent, and
    /// `methods` and `statics` the declaration a dispatch recorded.
    pub(crate) fn lends(
        &self,
        expr: &Expr,
        names: impl FnOnce(AstId) -> Option<RefKind>,
        methods: impl FnOnce(AstId) -> Option<DefId>,
        statics: impl FnOnce(AstId) -> Option<DefId>,
    ) -> Option<RefKind> {
        if let Expr::Ident(ident) = expr {
            return names(ident.id);
        }
        self.callee_lends(called_by(expr, methods, statics)?)
    }

    /// How a call of `callee` lends its result, where it is a projection.
    pub(super) fn callee_lends(&self, callee: DefId) -> Option<RefKind> {
        self.builtin_registry
            .lends(callee)
            .or_else(|| self.callee_decl(callee)?.lends)
    }

    /// Whether a call of `callee` is a walk, which a `for` runs its body on.
    pub(super) fn callee_walks(&self, callee: DefId) -> bool {
        self.callee_decl(callee).is_some_and(|decl| decl.walks)
    }

    /// The method declaration `callee` is called by: an impl's, or a trait's.
    fn callee_method_sig(&self, callee: DefId) -> Option<&MethodSig> {
        let trait_method = || {
            let trait_ = self.resolutions.defs().parent(callee)?;
            Some(&self.signatures.trait_sig(trait_)?.method(callee)?.sig)
        };
        self.signatures.method_sig(callee).or_else(trait_method)
    }

    /// Whether `callee` is a method declared to take `&mut self`.
    pub(crate) fn takes_mut_receiver(&self, callee: DefId) -> bool {
        self.callee_method_sig(callee)
            .is_some_and(|sig| sig.self_kind == SelfKind::MutRef)
    }

    /// Whether a borrow passed at parameter `operand` of a call of `callee`
    /// may reach `destination`, the parameters counted the receiver first. It
    /// may not where the parameter is declared a reference and the declared
    /// destination type holds no reference that could point into the borrowed
    /// type: a body generic over the rest has no way to make such a reference
    /// of its own, so what it puts there holds only what the borrowed place
    /// already held. A parameter declared a type parameter takes the borrow as
    /// its argument, which the body may put anywhere.
    pub(crate) fn borrow_reaches_param(
        &self,
        callee: DefId,
        operand: usize,
        destination: ParamDestination,
    ) -> bool {
        let Some(decl) = self.callee_decl(callee) else {
            return true;
        };
        let param = |at: usize| {
            decl.param_types
                .get(at)
                .map(|&param| self.type_table.borrow().get(param).clone())
        };
        let Some(ResolvedType::Ref(borrowed) | ResolvedType::MutRef(borrowed)) = param(operand)
        else {
            return true;
        };
        let into = match destination {
            ParamDestination::Result => decl.written_return(&self.type_table),
            // A parameter declared `&` takes no write, whatever the caller
            // passed it.
            ParamDestination::Through(target) => match param(target) {
                Some(ResolvedType::MutRef(target)) => target,
                Some(ResolvedType::Ref(_)) => return false,
                _ => return true,
            },
        };
        self.may_hold_reference_from(into, false, Some(borrowed), &mut IndexSet::default())
    }

    /// Whether a reference to `pointee` may point into a value of `place`: at
    /// it or at what it holds at any depth, through a newtype either way. A
    /// type parameter on either side may be bound to anything.
    fn may_point_into(&self, pointee: TypeId, place: TypeId) -> bool {
        self.reaches(place, &|ty, resolved| {
            is_open(resolved) || may_name_one_type(&self.type_table.borrow(), ty, pointee)
        })
    }

    /// A declaration's fields name its own parameters, which its arguments
    /// answer for, so `params` is false below a field. With `into`, only a
    /// reference that may point into that type counts.
    fn may_hold_reference_from(
        &self,
        type_id: TypeId,
        params: bool,
        into: Option<TypeId>,
        walked: &mut IndexSet<(TypeId, bool)>,
    ) -> bool {
        let resolved = self.type_table.borrow().get(type_id).clone();
        let (args, members) = match resolved {
            ResolvedType::Ref(pointee) | ResolvedType::MutRef(pointee) => {
                return into.is_none_or(|place| self.may_point_into(pointee, place));
            }
            ResolvedType::Function { .. } => return true,
            ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. } => return params,
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => return false,
            ResolvedType::BuiltinArray(inner) => (vec![inner], Vec::new()),
            ResolvedType::Newtype { base_type, .. } => (vec![base_type], Vec::new()),
            ResolvedType::Tuple(elems) => (elems, Vec::new()),
            ResolvedType::Struct { type_args, .. } => (
                type_args,
                self.struct_field_type_ids_of(type_id).unwrap_or_default(),
            ),
            ResolvedType::Variant { type_args, .. } => (
                type_args,
                self.case_payload_types(type_id).unwrap_or_default(),
            ),
        };
        if !walked.insert((type_id, params)) {
            return false;
        }
        args.into_iter()
            .any(|arg| self.may_hold_reference_from(arg, params, into, walked))
            || members
                .into_iter()
                .any(|member| self.may_hold_reference_from(member, false, into, walked))
    }

    /// Whether a value of `type_id` is or holds a float, in a field, element or
    /// payload at any depth.
    pub(crate) fn holds_float(&self, type_id: TypeId) -> bool {
        self.reaches(type_id, &|ty, resolved| {
            let tt = self.type_table.borrow();
            matches!(resolved, ResolvedType::Primitive(_)) && (tt.is_float(ty) || tt.is_half(ty))
        })
    }

    /// Whether `type_id`, or a type a value of it holds at any depth, is one
    /// `target` picks.
    fn reaches(&self, type_id: TypeId, target: &dyn Fn(TypeId, &ResolvedType) -> bool) -> bool {
        self.reaches_from(type_id, target, Through::AllRefs, &mut IndexSet::default())
    }

    fn reaches_from(
        &self,
        type_id: TypeId,
        target: &dyn Fn(TypeId, &ResolvedType) -> bool,
        through: Through,
        walked: &mut IndexSet<TypeId>,
    ) -> bool {
        let resolved = self.type_table.borrow().get(type_id).clone();
        if target(type_id, &resolved) {
            return true;
        }
        let reached = match resolved {
            ResolvedType::MutRef(inner) => vec![inner],
            ResolvedType::Function { .. } | ResolvedType::Resource { .. } => return false,
            // A parameter is answered where it is bound: an instance walks its
            // arguments.
            ResolvedType::Primitive(_)
            | ResolvedType::Unit
            | ResolvedType::Never
            | ResolvedType::Enum { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. }
            | ResolvedType::InferVar(_)
            | ResolvedType::PackVar { .. }
            | ResolvedType::Unknown
            | ResolvedType::Error => return false,
            ResolvedType::Ref(_) if through == Through::MutRefs => return false,
            ResolvedType::Ref(inner) | ResolvedType::BuiltinArray(inner) => vec![inner],
            ResolvedType::Newtype { base_type, .. } => vec![base_type],
            ResolvedType::Tuple(elems) => elems,
            ResolvedType::Struct { type_args, .. } => {
                let mut reached = type_args;
                reached.extend(self.struct_field_type_ids_of(type_id).unwrap_or_default());
                reached
            }
            ResolvedType::Variant { type_args, .. } => {
                let mut reached = type_args;
                reached.extend(self.case_payload_types(type_id).unwrap_or_default());
                reached
            }
        };
        if !walked.insert(type_id) {
            return false;
        }
        reached
            .into_iter()
            .any(|member| self.reaches_from(member, target, through, walked))
    }

    /// The `Type::Case` spelling of the case the resolve walk names at a bare
    /// identifier site: the hint when no expected type supplies one.
    pub(crate) fn bare_case_at(&self, site: AstId) -> Option<String> {
        let case = self.resolutions.declared_if_walked(site)?;
        let defs = self.resolutions.defs();
        if !defs.kind(case).is_case() {
            return None;
        }
        let owner = defs
            .parent(case)
            .expect("a case is a member of the type declaring it");
        Some(self.qualified_case(owner, defs.name(case)))
    }

    /// `type_id` with `owner`'s parameter `i` replaced by `type_args[i]`.
    pub(crate) fn substitute_type_params(
        &self,
        type_id: TypeId,
        owner: DefId,
        type_args: &[TypeId],
    ) -> TypeId {
        if type_args.is_empty() {
            return type_id;
        }
        self.type_table
            .borrow_mut()
            .substitute_positional(type_id, owner, type_args)
    }

    /// The `Type::Case` spelling of `case` under `owner`.
    pub(crate) fn qualified_case(&self, owner: DefId, case: &str) -> String {
        format!("{}::{case}", self.resolutions.defs().name(owner))
    }

    /// The declaration of `owner` a call naming `name` reaches.
    pub(crate) fn answering_method(&self, owner: DefId, name: &str) -> Option<DefId> {
        self.resolutions.defs().answering_method(owner, name)
    }

    /// The signature of the operation a call naming `name` reaches on `owner`,
    /// where that is an `interface` or a `resource`.
    pub(crate) fn operation_sig(&self, owner: DefId, name: &str) -> Option<&MethodSig> {
        if !self.resolutions.defs().kind(owner).is_effect() {
            return None;
        }
        self.signatures
            .method_sig(self.answering_method(owner, name)?)
    }

    /// The signature of the operation of `handled` that `method`, written in a
    /// handler of it, answers.
    pub(crate) fn answered_operation_sig(
        &self,
        handled: DefId,
        method: AstId,
    ) -> Option<&MethodSig> {
        let defs = self.resolutions.defs();
        let operation = defs.answered_method(handled, defs.def_at(method))?;
        self.signatures.method_sig(operation)
    }

    /// Those of `methods`, the ones `owner` writes, a call can reach.
    pub(crate) fn answering_methods<'m>(
        &self,
        owner: DefId,
        methods: &'m [Function],
    ) -> Vec<&'m Function> {
        self.resolutions.defs().answering_methods(owner, methods)
    }

    /// Whether an impl target's generic argument names a type parameter of that
    /// impl rather than a concrete type. The block's own declaration list is the
    /// only way in and the whole of it: `String` in `impl Tr for Foo<String>`
    /// fills an argument position and binds no slot, and a name the block does
    /// declare is a slot however many modules name a type that.
    pub(crate) fn is_impl_target_param(&self, declared: &[GenericParam], name: &str) -> bool {
        declared.iter().any(|p| p.name == name)
    }

    /// Whether `expr` is the bare `null` literal. A bare `null` resolves to
    /// `Option<!>` — a value of every `Option` and of nothing else — and
    /// acquires its inner type from an expected-type context, so callers that
    /// can supply one (e.g. binary operands) check this to route the type
    /// through.
    pub(crate) fn is_null_literal(expr: &Expr) -> bool {
        matches!(expr, Expr::Literal(lit) if matches!(lit.value, Literal::Null))
    }
}

/// The links an impl search walks from `start`, nearest first, as the solver's
/// `chain` walks them: each newtype's base, and past a reference a newtype
/// wraps, its pointee. Any other reference ends the walk, `start` included: a
/// reference receiver is its caller's to deref.
fn links(tt: &TypeTable, start: TypeId) -> impl Iterator<Item = TypeId> + '_ {
    // Each link carries whether it is a newtype's base.
    std::iter::successors(Some((start, false)), |&(tid, wrapped)| {
        match (tt.get_newtype_base(tid), tt.get(tid)) {
            (Some(base), _) => Some((base, true)),
            (None, ResolvedType::Ref(inner) | ResolvedType::MutRef(inner)) if wrapped => {
                Some((*inner, false))
            }
            (None, _) => None,
        }
    })
    .map(|(tid, _)| tid)
}

/// The trait `op` dispatches through, or `None` for the short-circuit
/// operators, which dispatch through no trait. `And` / `Or` are explicit arms,
/// so a new [`BinaryOp`] variant fails the build here.
pub(crate) fn operator_compiler_item(op: &BinaryOp) -> Option<CompilerItem> {
    match op {
        BinaryOp::Add => Some(CompilerItem::Add),
        BinaryOp::Sub => Some(CompilerItem::Sub),
        BinaryOp::Mul => Some(CompilerItem::Mul),
        BinaryOp::Div => Some(CompilerItem::Div),
        BinaryOp::Mod => Some(CompilerItem::Rem),
        BinaryOp::BitAnd => Some(CompilerItem::BitAnd),
        BinaryOp::BitOr => Some(CompilerItem::BitOr),
        BinaryOp::BitXor => Some(CompilerItem::BitXor),
        BinaryOp::Shl => Some(CompilerItem::Shl),
        BinaryOp::Shr => Some(CompilerItem::Shr),
        BinaryOp::Eq | BinaryOp::NotEq => Some(CompilerItem::Eq),
        BinaryOp::Lt | BinaryOp::LtEq | BinaryOp::Gt | BinaryOp::GtEq => Some(CompilerItem::Ord),
        BinaryOp::And | BinaryOp::Or => None,
    }
}

/// Pure type-shape helpers answerable from the type table alone (peel
/// references, extract a declared type's name, newtype-base resolution, type
/// stringification). They touch only `self.type_table`; the body walk and
/// reify both reach them through `self.tysys`.
impl TypeSystem {
    /// Whether `type_id` is a struct, generic instance, newtype, flags or
    /// `Array`, the types [`Self::struct_name_for_type`] names.
    pub(crate) fn has_struct_head(&self, type_id: TypeId) -> bool {
        match self.type_table.borrow().get(type_id) {
            ResolvedType::Variant { type_args, .. } => !type_args.is_empty(),
            ResolvedType::Struct { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Tuple(_)
            | ResolvedType::Newtype { .. }
            | ResolvedType::Flags { .. }
            | ResolvedType::BuiltinArray(_) => true,
            _ => false,
        }
    }

    /// The name `type_id`'s impls are looked up under, where
    /// [`Self::has_struct_head`] holds.
    pub(crate) fn struct_name_for_type(&self, type_id: TypeId) -> Option<String> {
        if !self.has_struct_head(type_id) {
            return None;
        }
        let table = self.type_table.borrow();
        match table.get(type_id) {
            // `Array<T>` is declared definitionless, so it has no nominal head
            // to read; its declaration names it `Array` and carries its impls.
            ResolvedType::BuiltinArray(_) => Some(ARRAY_TYPE_NAME.to_string()),
            _ => Some(
                table
                    .nominal_head(type_id)
                    .expect("a struct head is nominal")
                    .0,
            ),
        }
    }

    /// The fq receiver name of `type_id`'s head: the name a method defined on
    /// this type is spelled with, module included and type arguments dropped
    /// (`List<i32>` → `core:prelude/list.wado/List`). Reading the module off
    /// the resolved type is what makes this exact — a written name would have
    /// to be re-resolved in the current scope, which the type already did.
    pub(crate) fn fq_receiver_head(&self, type_id: TypeId) -> FqTypeName {
        self.type_table.borrow().fq_base_type_name(type_id)
    }

    /// How a method dispatched through `impl` spells its receiver: an impl at
    /// one instantiation owns that instance's function, a parameterized one the
    /// base's, specialized per instance by monomorphization.
    pub(crate) fn fq_receiver_of_impl(
        &self,
        type_id: TypeId,
        at_one_instantiation: bool,
    ) -> FqTypeName {
        let table = self.type_table.borrow();
        if at_one_instantiation {
            table.fq_type_name(type_id)
        } else {
            table.fq_base_type_name(type_id)
        }
    }

    /// The solver, which the module passes ask once every declaration is
    /// resolved.
    pub(crate) fn solver(&self) -> Arc<SolverBridge> {
        self.selection_solver()
            .expect("the declarations resolve before the module passes")
    }

    /// The solver, once every declaration is resolved.
    pub(crate) fn selection_solver(&self) -> Option<Arc<SolverBridge>> {
        self.decls_resolved
            .then(|| self.type_table.borrow().solver())
    }

    /// The first link at or below `type_id` — itself included — owning an impl
    /// of `trait_`. A link owns what it writes where it reaches the link, and
    /// the `Eq` a `cmp` it writes alone gives it.
    pub(crate) fn impl_link(&self, type_id: TypeId, trait_: DefId) -> Option<TypeId> {
        self.link_where(type_id, trait_, |_| true)
    }

    /// [`Self::impl_link`] for the one impl block a call selected: a nearer
    /// link may implement the same trait at other arguments.
    pub(crate) fn block_link(
        &self,
        type_id: TypeId,
        trait_: DefId,
        block: DefId,
    ) -> Option<TypeId> {
        self.link_where(type_id, trait_, |b| b == block)
    }

    fn link_where(
        &self,
        type_id: TypeId,
        trait_: DefId,
        admits: impl Fn(DefId) -> bool,
    ) -> Option<TypeId> {
        let tt = self.type_table.borrow();
        links(&tt, type_id).find(|&tid| self.link_owns(&tt, tid, trait_, &admits))
    }

    /// Every link at or below `type_id` owning an impl of `trait_`, nearest
    /// first: a nearer link may implement it at other arguments than the
    /// operand asks.
    fn impl_links(&self, type_id: TypeId, trait_: DefId) -> Vec<TypeId> {
        let tt = self.type_table.borrow();
        links(&tt, type_id)
            .filter(|&tid| self.link_owns(&tt, tid, trait_, |_| true))
            .collect()
    }

    /// Whether `link` owns an impl block of `trait_` that `admits`: one it
    /// writes, or the `Eq` a `cmp` it writes alone gives it.
    fn link_owns(
        &self,
        tt: &TypeTable,
        link: TypeId,
        trait_: DefId,
        admits: impl Fn(DefId) -> bool,
    ) -> bool {
        written_impl_reaches_where(&self.trait_env, trait_, link, tt, &admits)
            || eq_from_written_cmp(trait_, link, tt).is_some_and(|paired| admits(paired.block))
    }

    /// Whether [`Self::impl_link`]'s walk from `type_id` crosses a reference
    /// before `link`: the method found there is the reference's own call, which
    /// re-types nothing to the receiver.
    pub(crate) fn link_behind_reference(&self, type_id: TypeId, link: TypeId) -> bool {
        let tt = self.type_table.borrow();
        links(&tt, type_id)
            .take_while(|&tid| tid != link)
            .any(|tid| tt.is_spelled_reference(tid))
    }

    /// [`Self::impl_link`], stopping above a scalar base: a primitive's
    /// operator impl *is* the instruction, not one a newtype inherits.
    pub(crate) fn own_impl_link(&self, type_id: TypeId, trait_: DefId) -> Option<TypeId> {
        self.impl_link(type_id, trait_)
            .filter(|&link| self.inherits_from(type_id, link))
    }

    /// Whether `type_id` inherits the impls `link`, one of its links, writes:
    /// not a scalar base's, which are the instruction itself.
    fn inherits_from(&self, type_id: TypeId, link: TypeId) -> bool {
        link == type_id
            || matches!(
                self.type_table.borrow().get(link),
                ResolvedType::Newtype { .. }
                    | ResolvedType::Struct { .. }
                    | ResolvedType::Resource { .. }
                    | ResolvedType::Tuple(_)
                    | ResolvedType::Variant { .. }
            )
    }

    /// The prelude struct a `kind` range literal builds: its name, and its
    /// instance over `element`.
    pub(crate) fn range_type(&self, kind: RangeKind, element: TypeId) -> (String, TypeId) {
        let item = range_item(kind);
        let mut type_table = self.type_table.borrow_mut();
        let name = type_table.compiler_items().struct_name(item).to_string();
        let def = type_table.require_compiler_item_def(item);
        (name, type_table.make_generic_instance(def, vec![element]))
    }

    /// The name an operator impl on `ty` is indexed under. `None` for a type no
    /// user impl can supply an operator for.
    pub(crate) fn operator_receiver_name(&self, ty: TypeId) -> Option<String> {
        let table = self.type_table.borrow();
        let receives = match table.get(ty) {
            ResolvedType::Variant { type_args, .. } => !type_args.is_empty(),
            ResolvedType::Struct { .. }
            | ResolvedType::Resource { .. }
            | ResolvedType::Tuple(_)
            | ResolvedType::Newtype { .. }
            | ResolvedType::Flags { .. } => true,
            _ => false,
        };
        receives.then(|| table.base_type_name(ty))
    }

    /// [`Self::newtype_base_lookup`] for a trait dispatch: an impl a link below
    /// the receiver wrote still answers for it, so ask each such link, nearest
    /// first, rather than one peel down, where a longer chain carries none.
    /// The caller takes the first whose impl admits its operands.
    pub(crate) fn trait_impl_base_lookups(
        &self,
        name: &str,
        type_id: TypeId,
        trait_: DefId,
    ) -> Vec<(String, TypeId)> {
        let below: Vec<(String, TypeId)> = self
            .impl_links(type_id, trait_)
            .into_iter()
            .take_while(|&link| self.inherits_from(type_id, link))
            .filter(|&link| link != type_id)
            .map(|link| (self.type_table.borrow().base_type_name(link), link))
            .collect();
        if !below.is_empty() {
            return below;
        }
        vec![match self.newtype_base_lookup(type_id) {
            base if base == type_id => (name.to_string(), type_id),
            base => (
                self.struct_name_for_type(base)
                    .expect("a newtype's lookup base names a struct"),
                base,
            ),
        }]
    }

    /// A newtype's representation head, for a trait-impl lookup fallback, else
    /// the type given.
    ///
    /// A middle link writes no impl of its own, or [`Self::own_impl_link`] would
    /// have stopped there.
    pub(crate) fn newtype_base_lookup(&self, type_id: TypeId) -> TypeId {
        match self.type_table.borrow().newtype_representation(type_id) {
            Some(base) if self.has_struct_head(base) => base,
            Some(_) | None => type_id,
        }
    }

    /// Peel a chain of trailing newtypes / generic instances down to the
    /// ultimate base struct (or builtin) name that owns its methods.
    pub(crate) fn get_ultimate_base_struct_name(&self, type_id: TypeId) -> String {
        let mut current = type_id;
        loop {
            match self.type_table.borrow().get(current).clone() {
                ResolvedType::Struct { def, .. } => {
                    return self.type_table.borrow().struct_head_mangled_name(def);
                }
                ResolvedType::Variant { type_args, .. } if type_args.is_empty() => {
                    return self.type_table.borrow().name(current);
                }
                ResolvedType::Variant { def, .. } | ResolvedType::Resource { def, .. } => {
                    return self.type_table.borrow().decl_name(def).to_string();
                }
                ResolvedType::Tuple(_) => return TUPLE_TYPE_NAME.to_string(),
                ResolvedType::Newtype { base_type, .. } => current = base_type,
                ResolvedType::Flags { .. } => return TypeTable::FLAGS_BASE_NAME.to_string(),
                // The raw GC array's base method-owner name is "Array"
                // (its type args are carried separately), not the full
                // `type_name` spelling `Array<T>`.
                ResolvedType::BuiltinArray(_) => return ARRAY_TYPE_NAME.to_string(),
                _ => return self.type_table.borrow().name(current),
            }
        }
    }

    /// Peel reference / mutable-reference wrappers to reach the underlying type.
    pub(crate) fn get_base_type(&self, type_id: TypeId) -> TypeId {
        self.type_table.borrow().peel_spelled_refs(type_id)
    }

    /// Whether `type_id` is a kind that participates in `Eq`/`Ord` auto-derive.
    pub(crate) fn auto_derive_eligible_kind(&self, type_id: TypeId) -> bool {
        matches!(
            self.type_table.borrow().get(type_id),
            ResolvedType::Struct { .. }
                | ResolvedType::Variant { .. }
                | ResolvedType::Enum { .. }
                | ResolvedType::Flags { .. }
                | ResolvedType::Tuple(_)
        )
    }

    /// Substitute every occurrence of `base_type` with `newtype` inside
    /// `type_id`, recursing through references and generic-instance args.
    /// Returns the original id unchanged when no occurrence is found.
    pub(crate) fn substitute_newtype_in_type(
        &self,
        type_id: TypeId,
        base_type: TypeId,
        newtype: TypeId,
    ) -> TypeId {
        self.substitute_in_type(type_id, &|t| (t == base_type).then_some(newtype))
    }

    /// `type_id` with every instance of the newtype `def` replaced by the link
    /// of its chain that `link` declares, or by the chain's end where `link`
    /// is `None` or names no link of it. Any instance: `Same<i32>` reads as
    /// `Wrap<i32>` whatever arguments the newtype was resolved at elsewhere.
    pub(crate) fn represent_newtype_in_type(
        &self,
        type_id: TypeId,
        def: DefId,
        link: Option<DefId>,
    ) -> TypeId {
        self.substitute_in_type(type_id, &|t| {
            let table = self.type_table.borrow();
            let ResolvedType::Newtype { def: of, .. } = table.get(t) else {
                return None;
            };
            if *of != def {
                return None;
            }
            Some(table.inherited_base(t, link))
        })
    }

    fn substitute_in_type(
        &self,
        type_id: TypeId,
        replace: &impl Fn(TypeId) -> Option<TypeId>,
    ) -> TypeId {
        if let Some(replaced) = replace(type_id) {
            return replaced;
        }
        let ty = self.type_table.borrow().get(type_id).clone();
        match ty {
            ResolvedType::Ref(inner) => {
                let new_inner = self.substitute_in_type(inner, replace);
                if new_inner == inner {
                    type_id
                } else {
                    self.type_table
                        .borrow_mut()
                        .intern(ResolvedType::Ref(new_inner))
                }
            }
            ResolvedType::MutRef(inner) => {
                let new_inner = self.substitute_in_type(inner, replace);
                if new_inner == inner {
                    type_id
                } else {
                    self.type_table
                        .borrow_mut()
                        .intern(ResolvedType::MutRef(new_inner))
                }
            }

            ResolvedType::Tuple(elems) => {
                let new_elems: Vec<TypeId> = elems
                    .iter()
                    .map(|&elem| self.substitute_in_type(elem, replace))
                    .collect();
                if new_elems == elems {
                    type_id
                } else {
                    self.type_table.borrow_mut().make_tuple(new_elems)
                }
            }

            // Generic instance (e.g., Option<T>, List<T>): substitute in type args
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            }
            | ResolvedType::Variant { def, type_args }
            | ResolvedType::Resource { def, type_args } => {
                let new_args: Vec<TypeId> = type_args
                    .iter()
                    .map(|&arg| self.substitute_in_type(arg, replace))
                    .collect();
                if new_args == type_args {
                    type_id
                } else {
                    self.type_table
                        .borrow_mut()
                        .make_generic_instance(def, new_args)
                }
            }

            ResolvedType::Function {
                params,
                return_type,
                effects,
            } => {
                let new_params: Vec<TypeId> = params
                    .iter()
                    .map(|&param| self.substitute_in_type(param, replace))
                    .collect();
                let new_return = self.substitute_in_type(return_type, replace);
                if new_params == params && new_return == return_type {
                    type_id
                } else {
                    self.type_table
                        .borrow_mut()
                        .make_function(new_params, new_return, effects)
                }
            }

            // Other types: no substitution
            _ => type_id,
        }
    }

    /// The name the type parameter or pack in this slot carries, `None` for a
    /// slot holding anything else.
    pub(crate) fn binder_name(&self, type_id: TypeId) -> Option<String> {
        bound_param_name(&self.type_table.borrow(), type_id).map(str::to_string)
    }

    /// [`TypeTable::name`], the one diagnostic spelling of a type.
    pub(crate) fn type_id_to_string(&self, type_id: TypeId) -> String {
        self.type_table.borrow().name(type_id)
    }

    /// Whether `==` / `!=` compares these operands as extern handles: whether
    /// they are one object, which `core:rt::handle_eq` answers.
    pub(super) fn compares_handles(&self, op: BinaryOp, left: TypeId, right: TypeId) -> bool {
        matches!(op, BinaryOp::Eq | BinaryOp::NotEq)
            && self.type_table.borrow().handles_compare(left, right)
    }
}

impl TypeSystem {
    /// The struct and variant declarations whose instances name ever larger
    /// instances of themselves, as `Nested<T>` holding a `Nested<List<T>>`
    /// does. Every instance is a type of its own, so a program using one would
    /// need infinitely many. A member's type argument is a step of
    /// [`ExpandingSteps`]. Only the declarations `among` admits are read: a
    /// cycle runs through declarations that name one another, so one through
    /// a block's local items stays among them.
    pub(crate) fn expanding_decls(&self, among: impl Fn(DefId) -> bool) -> IndexSet<DefId> {
        let table = self.type_table.borrow();
        let members =
            self.data
                .struct_fields
                .iter()
                .map(|(def, info)| (*def, info.fields.iter().map(|(_, ty, _)| *ty).collect()))
                .chain(self.data.variant_cases.iter().map(|(def, info)| {
                    (*def, info.cases.iter().map(|case| case.payload).collect())
                }))
                .filter(|(def, _)| among(*def));
        let mut steps = ExpandingSteps::default();
        for (def, member_types) in members {
            let member_types: Vec<TypeId> = member_types;
            for ty in member_types {
                for_each_application(&table, ty, &mut |head, args| {
                    for (position, &arg) in args.iter().enumerate() {
                        let to = TypeParamId {
                            owner: head,
                            index: position as u32,
                        };
                        steps.write(def, &table, (head, to), arg);
                    }
                });
            }
        }
        steps.refused()
    }
}

/// What the type arguments a set of declarations write make of their type
/// parameters, judged by ECMA-335's rule for expanding generic types
/// (§ II.9.2). A type parameter steps to the parameter whose argument it
/// appears in. The step expands where the argument holds the parameter without
/// being it, and a declaration writing an expanding step on a cycle is refused:
/// each instance of it needs a larger one, so they never end.
///
/// A parameter is a node of the declaration `K` instantiated with it: a type,
/// or a function template, whose impl block's parameters each of the block's
/// methods instantiates apart.
pub(crate) struct ExpandingSteps<K> {
    steps: IndexMap<(K, TypeParamId), Vec<(K, TypeParamId)>>,
    expanding: Vec<(K, TypeParamId, (K, TypeParamId))>,
}

impl<K> Default for ExpandingSteps<K> {
    fn default() -> Self {
        Self {
            steps: IndexMap::default(),
            expanding: Vec::new(),
        }
    }
}

impl<K: Clone + Eq + Hash> ExpandingSteps<K> {
    /// Record that `writer` gives the parameter `to` the argument `arg`, which
    /// it writes over its own parameters.
    pub(crate) fn write(
        &mut self,
        writer: K,
        table: &TypeTable,
        to: (K, TypeParamId),
        arg: TypeId,
    ) {
        // A projection (`K::Child`) is not counted: an impl settles what it
        // names, so it need not be larger than `K`.
        let mut params = IndexSet::default();
        table.type_params_matched_in(arg, &mut params);
        for from in params {
            let from_node = (writer.clone(), from);
            self.steps.entry(from_node).or_default().push(to.clone());
            if table.whole_type_param(arg) != Some(from) {
                self.expanding.push((writer.clone(), from, to.clone()));
            }
        }
    }

    /// The writers of an expanding step on a cycle.
    pub(crate) fn refused(self) -> IndexSet<K> {
        let steps = &self.steps;
        self.expanding
            .into_iter()
            .filter(|(writer, from, to)| reaches(steps, to.clone(), &(writer.clone(), *from)))
            .map(|(writer, _, _)| writer)
            .collect()
    }
}

/// The declaration `expr` calls, where it is a call. `methods` and `statics`
/// answer the declaration a dispatch recorded.
pub(super) fn called_by(
    expr: &Expr,
    methods: impl FnOnce(AstId) -> Option<DefId>,
    statics: impl FnOnce(AstId) -> Option<DefId>,
) -> Option<DefId> {
    match expr {
        Expr::MethodCall(call) => methods(call.id),
        Expr::StaticMethodCall(call) => statics(call.id),
        Expr::Call(call) => statics(call.id),
        Expr::TaggedTemplate(tagged) => statics(tagged.id),
        _ => None,
    }
}

/// Calls `visit` with the head and arguments of each nominal type `ty` is
/// built from, at any depth.
fn for_each_application(table: &TypeTable, ty: TypeId, visit: &mut dyn FnMut(DefId, &[TypeId])) {
    let (head, parts) = constituents(table, ty);
    if let Some(head) = head {
        visit(head, &parts);
    }
    for part in parts {
        for_each_application(table, part, visit);
    }
}

/// Whether a type parameter or projection stands where a type is, so a caller
/// may bind it to anything.
fn is_open(resolved: &ResolvedType) -> bool {
    matches!(
        resolved,
        ResolvedType::TypeParam { .. }
            | ResolvedType::AssocParam { .. }
            | ResolvedType::TypePack { .. }
            | ResolvedType::PackElement { .. }
            | ResolvedType::AssocTypeProjection { .. }
    )
}

/// Whether `a` and `b` may name one type once the parameters either is written
/// with are bound, through a newtype either way. A field is written with its
/// declaration's parameters, so its `&Owned<T>` names an `Owned<i32>`.
fn may_name_one_type(table: &TypeTable, a: TypeId, b: TypeId) -> bool {
    let (a, b) = (table.representation_head(a), table.representation_head(b));
    let (ra, rb) = (table.get(a), table.get(b));
    if a == b || is_open(ra) || is_open(rb) {
        return true;
    }
    let both = |x: Vec<TypeId>, y: Vec<TypeId>| {
        x.len() == y.len()
            && x.into_iter()
                .zip(y)
                .all(|(x, y)| may_name_one_type(table, x, y))
    };
    if let (
        ResolvedType::Struct {
            def: StructDef::Anon(x),
            ..
        },
        ResolvedType::Struct {
            def: StructDef::Anon(y),
            ..
        },
    ) = (ra, rb)
    {
        let (x, y) = (table.anon_struct_fields(*x), table.anon_struct_fields(*y));
        return !x.is_empty()
            && x.iter()
                .map(|(name, _)| name)
                .eq(y.iter().map(|(name, _)| name))
            && both(
                x.iter().map(|(_, ty)| *ty).collect(),
                y.iter().map(|(_, ty)| *ty).collect(),
            );
    }
    let ((x_head, x), (y_head, y)) = (constituents(table, a), constituents(table, b));
    match x_head {
        // A declaration written as such names every instance of itself.
        Some(_) => x_head == y_head && (x.is_empty() || y.is_empty() || both(x, y)),
        None => {
            y_head.is_none()
                && std::mem::discriminant(ra) == std::mem::discriminant(rb)
                && !x.is_empty()
                && both(x, y)
        }
    }
}

/// The types `ty` is built over, and the declaration it applies to them where
/// it is a nominal type.
fn constituents(table: &TypeTable, ty: TypeId) -> (Option<DefId>, Vec<TypeId>) {
    match table.get(ty) {
        ResolvedType::Struct {
            def: StructDef::Decl(def),
            type_args,
        }
        | ResolvedType::Newtype { def, type_args, .. } => (Some(*def), type_args.clone()),
        ResolvedType::Variant { def, type_args } | ResolvedType::Resource { def, type_args } => {
            (Some(*def), type_args.clone())
        }
        ResolvedType::Tuple(elems) => (None, elems.clone()),
        ResolvedType::Ref(inner)
        | ResolvedType::MutRef(inner)
        | ResolvedType::BuiltinArray(inner) => (None, vec![*inner]),
        ResolvedType::Function {
            params,
            return_type,
            ..
        } => {
            let mut parts = params.clone();
            parts.push(*return_type);
            (None, parts)
        }
        _ => (None, Vec::new()),
    }
}

/// Whether `steps` lead from `from` to `to`.
fn reaches<N: Clone + Eq + Hash>(steps: &IndexMap<N, Vec<N>>, from: N, to: &N) -> bool {
    let mut seen = IndexSet::default();
    let mut pending = vec![from];
    while let Some(at) = pending.pop() {
        if at == *to {
            return true;
        }
        if seen.insert(at.clone()) {
            pending.extend(steps.get(&at).into_iter().flatten().cloned());
        }
    }
    false
}

/// How far a walk of what a type holds goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Through {
    /// Into the referent of every reference.
    AllRefs,
    /// Into a `&mut`'s referent, and not a `&`'s.
    MutRefs,
}

/// What a type holds inside a body that declares `affine_params`: each of
/// them counts as affine.
struct AffineParams<'a> {
    types: &'a TypeSystem,
    affine_params: &'a [TypeId],
}

impl HeldTypes for AffineParams<'_> {
    fn held(&self, type_id: TypeId) -> Held {
        if self.is_affine_param(type_id) {
            Held::Affine
        } else {
            self.types.held(type_id)
        }
    }
}

/// What a type holds that dropping it acts on: an affine resource, a type
/// implementing `Drop`, or an `affine` parameter, which may be either. A
/// `&mut` drops nothing, and neither does a type affine only for one.
struct DropGlue<'a> {
    params: AffineParams<'a>,
    implements_drop: &'a dyn Fn(DefId) -> bool,
}

impl HeldTypes for DropGlue<'_> {
    fn held(&self, type_id: TypeId) -> Held {
        let types = self.params.types;
        let (mut_ref, nominal) = {
            let table = types.type_table.borrow();
            (
                table.is_mut_ref(type_id),
                table.nominal_def(table.representation_head(type_id)),
            )
        };
        if mut_ref {
            Held::Nothing
        } else if self.params.is_affine_param(type_id)
            || nominal.is_some_and(|def| (self.implements_drop)(def))
        {
            Held::Affine
        } else {
            types.members_held(type_id)
        }
    }
}

impl AffineParams<'_> {
    fn is_affine_param(&self, type_id: TypeId) -> bool {
        let table = self.types.type_table.borrow();
        let declared_affine = |param_id: TypeId| self.affine_params.contains(&param_id);
        match table.get(type_id) {
            // A pack mapped through a constructor (`[..TemplateHole<T, V>]`)
            // holds its element as a parameter of the pack's name and index.
            ResolvedType::TypeParam { .. } => {
                declared_affine(type_id)
                    || self.affine_params.iter().any(|&param| {
                        table.is_type_pack(param)
                            && table.type_param_id(param) == table.type_param_id(type_id)
                    })
            }
            ResolvedType::TypePack { .. } => declared_affine(type_id),
            // A walk's element is one of its pack's, as affine as the pack.
            ResolvedType::PackElement { pack, .. } => declared_affine(*pack),
            ResolvedType::AssocTypeProjection {
                owning_trait,
                assoc_name,
                ..
            } => self
                .types
                .trait_env
                .assoc_type_decl(owning_trait, assoc_name)
                .is_some_and(|decl| decl.is_affine),
            ResolvedType::AssocParam(id) => {
                self.types
                    .trait_env
                    .assoc_type_decl(&id.owning_trait, &id.assoc_name)
                    .expect("a family parameter is minted from its declaration")
                    .type_params[id.index as usize]
                    .is_affine
            }
            _ => false,
        }
    }
}

impl HeldTypes for TypeSystem {
    /// A type declared `affine` is move-only whatever its members hold, as a
    /// type implementing `Drop` is.
    fn held(&self, type_id: TypeId) -> Held {
        let declared_affine = {
            let table = self.type_table.borrow();
            table
                .nominal_def(table.representation_head(type_id))
                .is_some_and(|def| table.is_affine_decl(def))
        };
        if declared_affine {
            return Held::Affine;
        }
        self.members_held(type_id)
    }
}

impl TypeSystem {
    /// What `type_id` holds one level down, read from its members alone.
    fn members_held(&self, type_id: TypeId) -> Held {
        let (base, resolved) = {
            let table = self.type_table.borrow();
            let base = table.representation_head(type_id);
            (base, table.get(base).clone())
        };
        let resource = self.type_table.borrow().resource_def_of(base);
        if let Some(def) = resource {
            return if self.type_table.borrow().is_unrestricted_resource(def) {
                Held::Nothing
            } else {
                Held::Affine
            };
        }
        match resolved {
            // A `&mut` is never copied, so a read-only view never yields write
            // access.
            ResolvedType::MutRef(_) => Held::Affine,
            ResolvedType::Ref(_) => Held::Nothing,
            ResolvedType::BuiltinArray(element) => Held::Members {
                decl: None,
                args: Vec::new(),
                members: vec![element],
            },
            _ => {
                if let Some(elements) = self.type_table.borrow().as_tuple(base) {
                    return Held::Members {
                        decl: None,
                        args: Vec::new(),
                        members: elements,
                    };
                }
                let args = self
                    .type_table
                    .borrow()
                    .nominal_type_args(base)
                    .unwrap_or_default();
                let decl = self.type_def(base);
                let members = if let Some(templates) = self.struct_field_type_ids_of(base) {
                    if let Some(decl) = decl {
                        templates
                            .into_iter()
                            .map(|field_type| self.substitute_type_params(field_type, decl, &args))
                            .collect()
                    } else {
                        assert!(args.is_empty(), "an anonymous struct takes no arguments");
                        templates
                    }
                } else if let Some(payloads) = self.case_payload_types(base) {
                    payloads
                } else {
                    return Held::Nothing;
                };
                Held::Members {
                    decl,
                    args,
                    members,
                }
            }
        }
    }
}
