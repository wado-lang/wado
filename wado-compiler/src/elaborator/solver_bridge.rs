//! The lowering from the compiler's tables into the solver's [`Program`], and
//! the solver's answers read back as the compiler keys them.

use std::cell::{Cell, RefCell};

<<<<<<< HEAD
use crate::ast::{self, AstId, GenericParam, NamedType, Type};
||||||| 4d0464ba83c
use crate::ast::{AstId, GenericParam, NamedType, Type};
=======
use crate::ast::AstId;
>>>>>>> origin/main
use crate::compiler_item::CompilerItem;
use crate::defs::{DefId, DefKind, DefTable};
use crate::elaborator::ImplParamSlots;
use crate::hashmap::{IndexMap, IndexSet};
use crate::module_source::ModuleSource;
use crate::name::{
    ARRAY_TYPE_NAME, FqTraitName, FqTypeName, NEVER_TYPE_NAME, RefKind, SHARED_TYPE_NAME, TypeHead,
    UNIT_TYPE_NAME,
};
use crate::primitive::PrimitiveType;
use crate::synthesis::traits::{
    REFLECT_FIELD_INPUTS_ASSOC, REFLECT_FIELD_SLOTS_ASSOC, REFLECT_MEMBERS_ASSOC,
};
use crate::tir::{
    EffectRef, InferVarId, REFLECT_NEWTYPE_BASE, ResolvedType, TypeArgMap, TypeId, TypeParamId,
};
use crate::trait_solver::{
<<<<<<< HEAD
    ArgDefault, Asked, Asking, AssocId, CLAUSE_SELF, Candidate, Candidates, CoherenceError,
    Declaration, Env, Fact, FnBound, ImplBinding, ImplDef, ImplId, ImplOrigin, MemberBound,
    MemberRead, MethodId, ModuleId, ModuleScope, ParamArgs, ParamBound, ParamDef, Program, RefRule,
    Said, Selection, SolverType, Source, TraitDeclId, TypeDeclId, TypeDef, Var, Verdict,
    WrittenArgs, answering_link, assoc_is, bound_candidates, bound_candidates_at_any_args,
    candidates, cmp_giving_eq, comparison_row, derive, derive_alongside, holds_with_args,
    impl_binding, instance_candidates, mark_rejected, member, members_refuted, names_unanswered,
    newtype_base, owed, pair_comparisons, rank, rank_open, sourced, written_comparison,
    written_over,
||||||| 4d0464ba83c
    ArgDefault, Asking, AssocEquality, AssocId, CLAUSE_SELF, Candidate, Candidates, CoherenceError,
    Declaration, Env, Fact, FnBound, ImplBinding, ImplDef, ImplId, ImplOrigin, MemberRead,
    MethodId, ModuleId, ModuleScope, ParamArgs, ParamBound, ParamDef, Pin, Program, RefRule, Said,
    Selection, SolverType, Source, TraitDeclId, TypeDeclId, TypeDef, Var, Verdict, WrittenArgs,
    answering_link, assoc_is, bound_candidates, bound_candidates_at_any_args, candidates,
    cmp_giving_eq, comparison_row, derive, derive_alongside, holds_with_args, impl_binding,
    instance_candidates, mark_rejected, member, names_unanswered, newtype_base, owed,
    pair_comparisons, rank, rank_open, sourced, written_comparison, written_over,
=======
    ArgDefault, Asking, AssocEquality, AssocId, CLAUSE_SELF, Candidate, Candidates, CoherenceError,
    Declaration, Env, Fact, FnBound, ImplBinding, ImplDef, ImplId, ImplOrigin, MemberRead,
    MethodId, ModuleId, ModuleScope, ParamArgs, ParamBound, ParamDef, Pin, Program, RefRule, Said,
    Selection, SolverType, Source, TraitDeclId, TypeDeclId, TypeDef, Var, Verdict, WrittenArgs,
    answering_link, args_at_members, assoc_is, bound_candidates, bound_candidates_at_any_args,
    candidates, cmp_giving_eq, comparison_row, derive, derive_alongside, holds_with_args,
    impl_binding, instance_candidates, mark_rejected, member, names_unanswered, newtype_base, owed,
    pair_comparisons, rank, rank_open, sourced, written_comparison, written_over,
>>>>>>> origin/main
};
<<<<<<< HEAD
use crate::type_table::{AnonStructId, DeclaredAsk, DeclaredBound, DeclaredMember, TypeTable};
||||||| 4d0464ba83c
use crate::type_table::{AnonStructId, TypeTable};
=======
use crate::type_table::{AnonStructId, DeclaredBound, TypeTable};
>>>>>>> origin/main

use super::trait_env::{BlanketReceiver, ImplHeader, ImplTargetKey, TraitDeclHeader};
use super::trait_query::{OnBoundTrait, primitive_has_operator};
use super::tysys::TypeSystem;
use crate::elaborator::scope;
use crate::elaborator::types::DataDecls;
use crate::resolve::Resolutions;
use crate::tir::StructDef;

/// What a [`TypeDeclId`] stands for: a declaration, or a shape no module
/// declares — a primitive, which the compiler answers for by name, or an
/// anonymous struct.
#[derive(Clone, PartialEq, Eq, Hash)]
enum DeclKey {
    Def(DefId),
    Builtin(String),
    /// One head for every anonymous struct, its field types as its one
    /// argument, a tuple. A literal mints its shape after the program is
    /// built, and no impl can name one, so what reaches it — its `Reflect*`
    /// facts, and the structural traits it derives over that tuple — reads the
    /// same of every shape.
    AnonymousStruct,
    /// One head for every tagged template literal's type, its hole types and
    /// then the fields holding them as its arguments, on the same terms as
    /// [`Self::AnonymousStruct`].
    TemplateShape,
    /// A function type's head; `fn mut` is a shape of its own, since a closure
    /// that may write its captures is not the other.
    FnShape {
        is_mut: bool,
    },
    /// One head for every effect a function type names that reached nothing.
    UndeclaredEffect,
    /// An effect parameter of the asking frame, by its binder: rigid, so it is
    /// an effect of its own.
    EffectParam(AstId),
}

/// What reads an answer the solver gives in an asked type's parts back as the
/// type it is.
#[derive(Default)]
struct Noted {
    /// Each part, as the solver says it, with the type it was lowered from.
    parts: IndexMap<SolverType, TypeId>,
    /// The types met lowering as another one does: two anonymous shapes of one
    /// field-type list. Any other two types lowering alike differ only where
    /// the solver does not look, a pack and one of its elements or two
    /// closures apart in their effect variables, and the part reads back as the
    /// first one met. Asking one as a variable would leave a bound such as
    /// `F: fn()` unchecked on it.
    alike: IndexSet<TypeId>,
    /// The variable each of `alike` is asked as instead, so each reads back as
    /// itself.
    stand_ins: IndexMap<TypeId, Var>,
}

/// Why the lowering states nothing about a type, most telling first: a type
/// holding several reasons answers to the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Unsaid {
    /// It names a type that failed to resolve or to infer, which was reported
    /// where it failed.
    Failed,
    /// It names an inference variable, or a binder the scope does not declare.
    Open,
    /// A shape the solver has no way to say.
    Unsayable,
}

/// Every part lowered, or the most telling reason one was not.
fn said<C: FromIterator<SolverType>>(
    parts: impl IntoIterator<Item = Result<SolverType, Unsaid>>,
) -> Result<C, Unsaid> {
    let mut out = Vec::new();
    let mut unsaid: Option<Unsaid> = None;
    for part in parts {
        match part {
            Ok(ty) => out.push(ty),
            Err(Unsaid::Failed) => return Err(Unsaid::Failed),
            Err(reason) => unsaid = Some(unsaid.map_or(reason, |u| u.min(reason))),
        }
    }
    unsaid.map_or_else(|| Ok(out.into_iter().collect()), Err)
}

/// A rigid binder a resolved type names, for the caller to place.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Binder {
    /// A type parameter or pack.
    Param(TypeParamId),
    /// A generic associated type's own parameter, by its identity: an impl
    /// may write it under a name of its own.
    Family(TypeId),
}

/// Whether a lowering hands the solver the elaborator's inference variables.
/// Only a question whose answer is checked again once inference settles may
/// ask with them.
#[derive(Clone, Copy)]
enum Variables<'a> {
    Refused,
    /// `literal` says which variables stand for a numeric literal's type.
    /// `refused`, where given, is the variable a part already refused asks
    /// as, so it constrains nothing while the parts beside it still do.
    Asked {
        literal: &'a dyn Fn(TypeId) -> bool,
        refused: Option<&'a dyn Fn(TypeId) -> Var>,
    },
    /// An impl header's: an effect parameter leaves its row open, and a part
    /// already refused is `wildcard`, a parameter of the impl's own that
    /// answers any type, where one is given.
    Header {
        wildcard: Option<&'a dyn Fn() -> SolverType>,
    },
}

/// The interning both directions share, so an impl lowered from its header
/// and a receiver lowered from the type table name one declaration by one id.
#[derive(Clone)]
struct Lowering {
    decls: IndexMap<DeclKey, u32>,
    /// Each declared effect's head, by the reference a function type carries
    /// it by.
    effects: IndexMap<EffectRef, TypeDeclId>,
    modules: IndexMap<ModuleSource, u32>,
    /// The tuple family's declaration, which every tuple's methods are declared
    /// on.
    tuple: Option<DefId>,
    /// A trait's associated types, by the trait and the name.
    assocs: IndexMap<(TraitDeclId, String), u32>,
    /// Method names, interned across traits: two traits declaring `describe`
    /// share one id, which is what makes their collision one question.
    methods: IndexMap<String, u32>,
    /// The impl block each lowered impl came from, so a selection the compiler
    /// made and one the solver made name the same thing. A derived impl names
    /// the blanket its body comes from; a primitive's impl, or a body the
    /// compiler supplies with no blanket, is written by no block and is absent.
    impl_defs: IndexMap<ImplId, DefId>,
    /// The impl each written block lowered to: [`Self::impl_defs`] the other
    /// way, for a written block alone.
    written_impls: IndexMap<DefId, ImplId>,
    /// The `Reflect*`-bounded blanket a derived body comes from, by the trait
    /// and the reflection kind it bounds on. Lookup collects that block for a
    /// derived body, so a `Derived` impl is named to it.
    derivation_source: IndexMap<(TraitDeclId, CompilerItem), DefId>,
    /// Each derivation source's header as an impl would state it. The program
    /// holds none of them, the derivation answering for each declaration, but
    /// its target is matched as any block's is.
    source_impls: IndexMap<DefId, ImplDef>,
    /// The slot each of an impl block's parameters fills, in the order the
    /// lowered impl numbers them; `None` for one no slot holds.
    param_slots: IndexMap<DefId, Vec<Option<u32>>>,
    /// Heads the program names before it knows their members: a struct or
    /// newtype declared in a body, until annotate resolves its block
    /// ([`SolverBridge::state_local`]). Only the compiler answers for one.
    unstated: IndexSet<TypeDeclId>,
}

/// The id `key` has in `map`, minted at the next index when it has none.
fn intern<K: std::hash::Hash + Eq>(map: &mut IndexMap<K, u32>, key: K) -> u32 {
    let next = u32::try_from(map.len()).expect("a program declares fewer than 2^32 items");
    *map.entry(key).or_insert(next)
}

impl Lowering {
    /// A lowering with the heads every function type lowers under interned:
    /// an impl header and a resolved type alike name them, and coherence
    /// lowers headers alone.
    pub(super) fn new() -> Self {
        let mut lowering = Self {
            decls: IndexMap::default(),
            effects: IndexMap::default(),
            modules: IndexMap::default(),
            tuple: None,
            assocs: IndexMap::default(),
            methods: IndexMap::default(),
            impl_defs: IndexMap::default(),
            written_impls: IndexMap::default(),
            derivation_source: IndexMap::default(),
            source_impls: IndexMap::default(),
            param_slots: IndexMap::default(),
            unstated: IndexSet::default(),
        };
        for key in [
            DeclKey::FnShape { is_mut: false },
            DeclKey::FnShape { is_mut: true },
            DeclKey::UndeclaredEffect,
        ] {
            intern(&mut lowering.decls, key);
        }
        lowering
    }

    /// A lowering with every head a resolved type can stand under interned:
    /// each type, trait and effect declaration, and each builtin shape.
    fn over(resolutions: &Resolutions) -> Self {
        let mut lowering = Self::new();
        let defs = resolutions.defs();
        for def in defs.iter() {
            match defs.kind(def) {
                DefKind::Struct
                | DefKind::Enum
                | DefKind::Flags
                | DefKind::Variant
                | DefKind::Newtype
                | DefKind::BuiltinType => {
                    lowering.head_of(defs, def);
                }
                DefKind::Trait => {
                    lowering.trait_decl(def);
                }
                // A resource is also an effect to a function type's `with`
                // clause, under its own head.
                DefKind::Resource => {
                    let head = lowering.head_of(defs, def);
                    lowering.effect_named(resolutions, def, head);
                }
                // An interface is a trait to a bound, and an effect to a
                // function type's `with` clause.
                DefKind::Effect => {
                    let head = lowering.type_decl(def);
                    lowering.effect_named(resolutions, def, head);
                }
                DefKind::Function
                | DefKind::World
                | DefKind::Global
                | DefKind::Variable
                | DefKind::Field
                | DefKind::EnumCase
                | DefKind::VariantCase
                | DefKind::FlagsMember
                | DefKind::Impl
                | DefKind::Method
                | DefKind::Constant => {}
            }
        }
        // `type_id` spells a type under these heads, which no declaration
        // above interns.
        for name in [
            ARRAY_TYPE_NAME,
            SHARED_TYPE_NAME,
            UNIT_TYPE_NAME,
            NEVER_TYPE_NAME,
        ]
        .into_iter()
        .chain(PrimitiveType::all_primitive_names())
        {
            lowering.builtin(name);
        }
        for param in resolutions.effect_params() {
            let head = TypeDeclId(intern(
                &mut lowering.decls,
                DeclKey::EffectParam(param.binder),
            ));
            lowering.effects.insert(EffectRef::Param(param), head);
        }
        lowering
    }

    /// `head` as the effect `def` declares.
    fn effect_named(&mut self, resolutions: &Resolutions, def: DefId, head: TypeDeclId) {
        let effect = resolutions
            .effect_decl(def)
            .expect("an interface or a resource is an effect");
        self.effects.insert(effect, head);
    }

    /// Every trait's associated types, which a projection reads by the
    /// declaring trait.
    fn intern_assocs(&mut self, trait_headers: &IndexMap<DefId, TraitDeclHeader>) {
        for (&trait_, header) in trait_headers {
            let id = self.trait_decl(trait_);
            for assoc in &header.assoc_types {
                self.assoc(id, &assoc.name);
            }
        }
    }

    fn type_decl(&mut self, def: DefId) -> TypeDeclId {
        TypeDeclId(intern(&mut self.decls, DeclKey::Def(def)))
    }

    fn builtin(&mut self, name: &str) -> TypeDeclId {
        TypeDeclId(intern(&mut self.decls, DeclKey::Builtin(name.to_string())))
    }

    /// The head a type `def` declares lowers under, keyed as the impl index
    /// keys it.
    fn head_of(&mut self, defs: &DefTable, def: DefId) -> TypeDeclId {
        match ImplTargetKey::of_decl(defs, def) {
            ImplTargetKey::Builtin(name) => self.builtin(&name),
            ImplTargetKey::Decl(def) => self.type_decl(def),
            key => unreachable!("a declaration keys as itself or a builtin, not {key:?}"),
        }
    }

    fn anonymous_struct(&mut self) -> TypeDeclId {
        TypeDeclId(intern(&mut self.decls, DeclKey::AnonymousStruct))
    }

    /// The head every anonymous struct lowers under, interned by `build`.
    fn anonymous_head(&self) -> TypeDeclId {
        self.known_type(&DeclKey::AnonymousStruct)
            .expect("the anonymous head is interned before the program is read")
    }

    fn template_shape(&mut self) -> TypeDeclId {
        TypeDeclId(intern(&mut self.decls, DeclKey::TemplateShape))
    }

    /// The head every template shape lowers under, interned by `build`.
    fn template_head(&self) -> TypeDeclId {
        self.known_type(&DeclKey::TemplateShape)
            .expect("the template head is interned before the program is read")
    }

    /// A function type as the solver reads it: the shape, whose arguments are
    /// its parameters, its return, then its effects as one tuple, so two
    /// signatures differing only in a `with` clause are two types, and no two
    /// arities collide.
    fn fn_type(&self, is_mut: bool, mut signature: Vec<SolverType>, row: SolverType) -> SolverType {
        signature.push(row);
        SolverType::Decl(self.fn_head(is_mut), signature)
    }

    fn fn_head(&self, is_mut: bool) -> TypeDeclId {
        self.known_type(&DeclKey::FnShape { is_mut })
            .expect("`Lowering::new` interns both function heads")
    }

    /// A row of named effects as the solver spells it, each variable read as
    /// what `table` has it solved to ([`TypeTable::read_effect_row`]). An
    /// effect parameter here is the asking frame's own, rigid: a body generic
    /// over it holds for every row, so it meets only an impl's row binder
    /// ([`SolverType::OpenRow`]), never a row an impl writes out. A variable
    /// not solved yet selects nothing here: an impl is chosen as if it
    /// performed nothing.
    fn effect_row(&self, table: &TypeTable, effects: &[EffectRef]) -> SolverType {
        let row = table.read_effect_row(effects);
        closed_row(
            row.iter()
                .filter(|e| !e.is_var())
                .map(|e| self.effect_head(e))
                .collect(),
        )
    }

    /// [`Self::effect_row`] as an impl header states it: one naming an effect
    /// parameter, or an effect already refused, is open, admitting any effects
    /// beside the declared ones it names.
    fn header_row(&self, table: &TypeTable, effects: &[EffectRef]) -> SolverType {
        let row = table.read_effect_row(effects);
        let (declared, open): (Vec<&EffectRef>, Vec<&EffectRef>) = row
            .iter()
            .partition(|e| matches!(e, EffectRef::Concrete(_)));
        let heads = declared.into_iter().map(|e| self.effect_head(e)).collect();
        if open.is_empty() {
            closed_row(heads)
        } else {
            SolverType::OpenRow(as_set(heads))
        }
    }

    /// The bound `F: fn(..)` states over `shape`: a plain function meets it,
    /// and a mutating one too where the bound is `fn mut`.
    fn fn_bound(&self, shape: SolverType, is_mut: bool) -> FnBound {
        let mut admits = vec![self.fn_head(false)];
        if is_mut {
            admits.push(self.fn_head(true));
        }
        FnBound { shape, admits }
    }

    /// The methods `header`'s body declares.
    fn declared_methods(&mut self, header: &ImplHeader) -> Vec<MethodId> {
        header
            .methods
            .iter()
            .map(|m| self.method(&m.name))
            .collect()
    }

    fn effect_head(&self, effect: &EffectRef) -> TypeDeclId {
        self.effects
            .get(effect)
            .copied()
            .unwrap_or_else(|| self.undeclared_effect())
    }

    fn undeclared_effect(&self) -> TypeDeclId {
        self.known_type(&DeclKey::UndeclaredEffect)
            .expect("`Lowering::new` interns the undeclared effect head")
    }

    fn trait_decl(&mut self, def: DefId) -> TraitDeclId {
        TraitDeclId(intern(&mut self.decls, DeclKey::Def(def)))
    }

    fn assoc(&mut self, trait_: TraitDeclId, name: &str) -> AssocId {
        AssocId(intern(&mut self.assocs, (trait_, name.to_string())))
    }

    fn method(&mut self, name: &str) -> MethodId {
        MethodId(intern(&mut self.methods, name.to_string()))
    }

    fn module(&mut self, module: &ModuleSource) -> ModuleId {
        ModuleId(intern(&mut self.modules, module.clone()))
    }

    /// The id a declaration was given, if it was ever lowered.
    fn known_trait(&self, def: DefId) -> Option<TraitDeclId> {
        self.decls.get(&DeclKey::Def(def)).map(|&i| TraitDeclId(i))
    }

    fn known_type(&self, key: &DeclKey) -> Option<TypeDeclId> {
        self.decls.get(key).map(|&i| TypeDeclId(i))
    }

    /// A written trait argument as the solver spells it, `param` placing the
    /// binder heads of the space it is written in.
    fn named_arg(
        &self,
        table: &TypeTable,
        name: &FqTypeName,
        param: &dyn Fn(&TypeHead) -> Option<u32>,
    ) -> Result<SolverType, Unsaid> {
        let args = said(
            name.args()
                .iter()
                .map(|arg| self.named_arg(table, arg, param)),
        )?;
        let pointee = match name.head() {
            binder @ TypeHead::Binder { .. } => {
                SolverType::Param(param(binder).ok_or(Unsaid::Open)?)
            }
            TypeHead::Tuple => SolverType::Tuple(args),
            TypeHead::Builtin(builtin) => SolverType::Decl(
                self.known_type(&DeclKey::Builtin(builtin.clone()))
                    .ok_or(Unsaid::Unsayable)?,
                args,
            ),
            TypeHead::Unresolved(_) => return Err(Unsaid::Failed),
            TypeHead::Infer { .. } => return Err(Unsaid::Open),
            TypeHead::Function {
                is_mut,
                signature,
                effects,
            } => self.fn_type(
                *is_mut,
                said(signature.iter().map(|ty| self.named_arg(table, ty, param)))?,
                self.effect_row(table, effects),
            ),
            TypeHead::Projection(_) => {
                let projected = name.projected().expect("a projection head projects");
                // A projection written with no trait settled names no member.
                let trait_ = projected
                    .owning_trait
                    .and_then(|owning| self.known_trait(owning))
                    .ok_or(Unsaid::Unsayable)?;
                let trait_args = projected
                    .trait_args
                    .map(|at| said(at.iter().map(|arg| self.named_arg(table, arg, param))))
                    .transpose()?;
                SolverType::Projection {
                    base: Box::new(self.named_arg(table, projected.base, param)?),
                    trait_,
                    trait_args,
                    assoc: self
                        .known_assoc(trait_, projected.assoc)
                        .ok_or(Unsaid::Unsayable)?,
                    args,
                }
            }
            head => SolverType::Decl(
                head.def()
                    .and_then(|def| self.known_type(&DeclKey::Def(def)))
                    .ok_or(Unsaid::Unsayable)?,
                args,
            ),
        };
        Ok(name
            .references()
            .iter()
            .rev()
            .fold(pointee, |inner, kind| SolverType::Ref {
                is_mut: *kind == RefKind::Mut,
                inner: Box::new(inner),
            }))
    }

    /// A trait reference as the solver spells a bound, `param` placing the
    /// binders its arguments are written in.
    fn bound_named(
        &self,
        table: &TypeTable,
        named: &FqTraitName,
        param: &dyn Fn(&TypeHead) -> Option<u32>,
    ) -> Result<ParamBound, Unsaid> {
        let trait_ = named
            .canonical()
            .and_then(|def| self.known_trait(def))
            .ok_or(Unsaid::Unsayable)?;
        let args = said(
            named
                .args()
                .iter()
                .map(|arg| self.named_arg(table, arg, param)),
        )?;
        Ok(ParamBound::new(trait_, args))
    }

    /// [`Self::bound_named`] with what `bound` says of its trait's associated
    /// types, a pinned type lowered by `pinned`.
    fn resolved_bound(
        &self,
        table: &TypeTable,
        bound: &scope::ResolvedBound,
        param: &dyn Fn(&TypeHead) -> Option<ParamKind>,
        pinned: &dyn Fn(TypeId) -> Result<SolverType, Unsaid>,
    ) -> Result<ParamBound, Unsaid> {
        let members = self.members(
            &bound.members,
            |&ty| pinned(ty),
            |bound| self.resolved_bound(table, bound, param, pinned),
        )?;
        Ok(ParamBound {
            members,
            ..self.bound_named(table, &bound.trait_, param)?
        })
    }

    /// The ids of the associated type `name` that `declaring` declares.
    fn known_member(&self, declaring: DefId, name: &str) -> Option<(TraitDeclId, AssocId)> {
        let trait_ = self.known_trait(declaring)?;
        Some((trait_, self.known_assoc(trait_, name)?))
    }

    /// `members` with each pinned type lowered by `pinned` and each bound on
    /// one by `lower`. A pin the lowering cannot spell states nothing: the
    /// bound itself still holds.
    fn members<T, B>(
        &self,
        members: &[DeclaredMember<T, B>],
        pinned: impl Fn(&T) -> Result<SolverType, Unsaid>,
        lower: impl Fn(&B) -> Result<ParamBound, Unsaid>,
    ) -> Result<Vec<MemberBound>, Unsaid> {
        (members.iter())
            .filter_map(|member| {
                let known = self.known_member(member.declaring, &member.name);
                let asks = match &member.asks {
                    DeclaredAsk::Pin { ty, .. } => Asked::Pin(pinned(ty).ok()?),
                    DeclaredAsk::Bounds(bounds) => {
                        match bounds.iter().map(&lower).collect::<Result<_, _>>() {
                            Ok(bounds) => Asked::Bounds(bounds),
                            Err(unsaid) => return Some(Err(unsaid)),
                        }
                    }
                };
                let Some((trait_, assoc)) = known else {
                    return Some(Err(Unsaid::Unsayable));
                };
                Some(Ok(MemberBound {
                    trait_,
                    assoc,
                    asks,
                }))
            })
            .collect()
    }

    /// `bound` as written in `space`, what it asks of its trait's associated
    /// types included.
    fn written_bound(
        &self,
        trait_env: &TraitEnv,
        bound: &ast::TraitBound,
        space: &Written<'_>,
    ) -> Result<ParamBound, Unsaid> {
        let resolutions = space.resolutions;
        // One naming no trait was reported where it is written.
        let decl = resolutions.bound_decl(bound).ok_or(Unsaid::Failed)?;
        let args = said(bound.type_args.iter().map(|arg| self.ast_type(arg, space)))?;
        let members = trait_env.asked_members(&decl, bound);
        Ok(ParamBound {
            trait_: self.known_trait(decl).ok_or(Unsaid::Unsayable)?,
            args,
            members: self.members(
                &members,
                |ty| self.ast_type(ty, space),
                |bound| self.written_bound(trait_env, bound, space),
            )?,
        })
    }

    /// `bound` as resolved, its types lowered by `lower`. `None` where `lower`
    /// answers none for one.
    fn declared_bound(
        &self,
        bound: &DeclaredBound,
        lower: &dyn Fn(TypeId) -> Result<SolverType, Unsaid>,
    ) -> Result<ParamBound, Unsaid> {
        Ok(ParamBound {
            trait_: (self.known_trait(bound.trait_.decl)).ok_or(Unsaid::Unsayable)?,
            args: said(bound.trait_.args.iter().map(|&arg| lower(arg)))?,
            members: self.members(
                &bound.members,
                |&ty| lower(ty),
                |bound| self.declared_bound(bound, lower),
            )?,
        })
    }

    /// The declaration a trait id was given for. Every trait id is minted from
    /// one, so a builtin key here is a lowering bug.
    fn trait_def_of(&self, id: TraitDeclId) -> DefId {
        let Some((DeclKey::Def(def), _)) = self.decls.get_index(id.0 as usize) else {
            panic!("trait {id:?} was not minted from a declaration");
        };
        *def
    }

    fn decl_key(&self, head: TypeDeclId) -> &DeclKey {
        let (key, _) = self
            .decls
            .get_index(head.0 as usize)
            .expect("a lowered head is interned");
        key
    }

    fn known_assoc(&self, trait_: TraitDeclId, name: &str) -> Option<AssocId> {
        self.assocs
            .get(&(trait_, name.to_string()))
            .map(|&i| AssocId(i))
    }

    fn known_module(&self, module: &ModuleSource) -> Option<ModuleId> {
        self.modules.get(module).map(|&i| ModuleId(i))
    }

    /// The id of a declaration `build` interned up front.
    fn declared_type(&self, def: DefId) -> TypeDeclId {
        self.known_type(&DeclKey::Def(def))
            .expect("every declaration is interned before the program is read")
    }

    /// One resolved type as the solver reads it. `param` gives a rigid binder
    /// its position. An inference variable is open.
    fn type_id(
        &self,
        table: &TypeTable,
        id: TypeId,
        param: &dyn Fn(Binder) -> Option<u32>,
    ) -> Result<SolverType, Unsaid> {
        self.lower_type(table, id, param, Variables::Refused)
    }

    fn lower_type(
        &self,
        table: &TypeTable,
        id: TypeId,
        param: &dyn Fn(Binder) -> Option<u32>,
        variables: Variables,
    ) -> Result<SolverType, Unsaid> {
        self.lower_noting(table, id, param, variables, None)
    }

    /// [`Self::lower_type`], noting in `noted` the type each part of the
    /// answer was lowered from: what reads an answer the solver gives in these
    /// parts back as the type it is.
    fn lower_noting(
        &self,
        table: &TypeTable,
        id: TypeId,
        param: &dyn Fn(Binder) -> Option<u32>,
        variables: Variables,
        noted: Option<&RefCell<Noted>>,
    ) -> Result<SolverType, Unsaid> {
        let Some(noted) = noted else {
            return self.lower_shape(table, id, param, variables, None);
        };
        if let Some(&var) = noted.borrow().stand_ins.get(&id) {
            return Ok(SolverType::Var(var));
        }
        let lowered = self.lower_shape(table, id, param, variables, Some(noted))?;
        let mut noted = noted.borrow_mut();
        match noted.parts.get(&lowered) {
            Some(&other) if other != id && self.is_shape_head(&lowered) => {
                noted.alike.extend([other, id]);
            }
            Some(_) => {}
            None => {
                noted.parts.insert(lowered.clone(), id);
            }
        }
        Ok(lowered)
    }

    /// Whether `ty` is headed by the anonymous struct's or the template's head,
    /// under which two shapes apart in their names lower alike.
    fn is_shape_head(&self, ty: &SolverType) -> bool {
        matches!(ty, SolverType::Decl(head, _)
            if *head == self.anonymous_head() || *head == self.template_head())
    }

    fn lower_shape(
        &self,
        table: &TypeTable,
        id: TypeId,
        param: &dyn Fn(Binder) -> Option<u32>,
        variables: Variables,
        noted: Option<&RefCell<Noted>>,
    ) -> Result<SolverType, Unsaid> {
        let lower = |a: TypeId| self.lower_noting(table, a, param, variables, noted);
        let decl = |key: DeclKey, args: Vec<SolverType>| {
            self.known_type(&key)
                .map(|id| SolverType::Decl(id, args))
                .ok_or(Unsaid::Unsayable)
        };
        let placed = |id: TypeParamId| param(Binder::Param(id)).ok_or(Unsaid::Open);
        // A pack spliced into a tuple is the pack; a mapped one (`R[F := F_i]`
        // per element) is a shape the solver has no way to say.
        let tuple_elem = |a: TypeId| {
            let ResolvedType::TypePack {
                id, mapped_elem, ..
            } = table.get(a)
            else {
                return lower(a);
            };
            let pack = placed(*id)?;
            match mapped_elem {
                None => Ok(SolverType::Pack(pack)),
                Some(_) => Err(Unsaid::Unsayable),
            }
        };
        let instance = |def: DefId, type_args: &[TypeId]| {
            decl(
                DeclKey::Def(def),
                said(type_args.iter().map(|&a| lower(a)))?,
            )
        };
        match table.get(id) {
            ResolvedType::Primitive(p) => decl(DeclKey::Builtin(p.as_str().to_string()), vec![]),
            ResolvedType::BuiltinArray(elem) => decl(
                DeclKey::Builtin(ARRAY_TYPE_NAME.to_string()),
                vec![lower(*elem)?],
            ),
            ResolvedType::Shared(held) => decl(
                DeclKey::Builtin(SHARED_TYPE_NAME.to_string()),
                vec![lower(*held)?],
            ),
            // `()` is the unit declaration, not the empty tuple
            // (WEP 2026-09-01, "The candidates").
            ResolvedType::Unit => decl(DeclKey::Builtin(UNIT_TYPE_NAME.into()), vec![]),
            ResolvedType::Struct {
                def: StructDef::Decl(def),
                type_args,
            } => instance(*def, type_args),
            // A literal's shape lowers under the one anonymous head, its field
            // types as the argument. A template's lowers under its own, its
            // hole types and then the fields holding them as the arguments: a
            // field holds a hole by `&` where `hole_held_by_ref`, so the two
            // differ. A synthetic shape — a closure
            // environment — declares no fields the compiler reflects, so it
            // stays unsaid.
            ResolvedType::Struct {
                def: StructDef::Anon(shape),
                ..
            } => {
                if let Some(template) = table.template_shape(*shape) {
                    let holes: Vec<SolverType> =
                        said(template.holes.iter().map(|hole| lower(hole.ty)))?;
                    let fields = (template.holes.iter().zip(&holes))
                        .map(|(hole, held)| {
                            if table.hole_held_by_ref(hole.ty) {
                                SolverType::Ref {
                                    is_mut: false,
                                    inner: Box::new(held.clone()),
                                }
                            } else {
                                held.clone()
                            }
                        })
                        .collect();
                    return decl(
                        DeclKey::TemplateShape,
                        vec![SolverType::Tuple(holes), SolverType::Tuple(fields)],
                    );
                }
                if table.anon_struct_is_synthetic(*shape) {
                    return Err(Unsaid::Unsayable);
                }
                let fields = said(
                    table
                        .anon_struct_fields(*shape)
                        .iter()
                        .map(|(_, ty)| lower(*ty)),
                )?;
                decl(DeclKey::AnonymousStruct, vec![SolverType::Tuple(fields)])
            }
            ResolvedType::Enum { def } | ResolvedType::Flags { def } => instance(*def, &[]),
            ResolvedType::Resource { def, type_args }
            | ResolvedType::Variant { def, type_args }
            | ResolvedType::Newtype { def, type_args, .. } => instance(*def, type_args),
            ResolvedType::Tuple(elems) => {
                said(elems.iter().map(|&a| tuple_elem(a))).map(SolverType::Tuple)
            }
            ResolvedType::Ref(inner) | ResolvedType::MutRef(inner) => Ok(SolverType::Ref {
                is_mut: table.is_spelled_mut_ref(id),
                inner: Box::new(lower(*inner)?),
            }),
            ResolvedType::TypeParam { id, .. } => placed(*id).map(SolverType::Param),
            // Outside a tuple, a pack stands for one of its elements: a rigid
            // type carrying the pack's bounds, at the pack's slot. A mapped
            // one is `R` at that element.
            ResolvedType::TypePack {
                id,
                mapped_elem: None,
                ..
            } => placed(*id).map(SolverType::Param),
            ResolvedType::TypePack {
                mapped_elem: Some(mapped),
                ..
            } => lower(*mapped),
            ResolvedType::PackElement { pack, .. } => lower(*pack),
            ResolvedType::Function {
                is_mut,
                params,
                return_type,
                effects,
            } => {
                let signature = said(
                    params
                        .iter()
                        .chain(std::iter::once(return_type))
                        .map(|&a| lower(a)),
                )?;
                let row = match variables {
                    Variables::Header { .. } => self.header_row(table, effects),
                    _ => self.effect_row(table, effects),
                };
                Ok(self.fn_type(*is_mut, signature, row))
            }
            // `impl Inspect for !` is written in the prelude, so the receiver
            // side names the same shape.
            ResolvedType::Never => decl(DeclKey::Builtin(NEVER_TYPE_NAME.into()), vec![]),
            // A projection on a rigid parameter, satisfying what its trait
            // declares of the associated type.
            ResolvedType::AssocTypeProjection {
                param_id,
                assoc_name,
                args,
                owning_trait,
                trait_args,
                ..
            } => {
                let base = lower(*param_id)?;
                let args = said(args.iter().map(|&a| lower(a)))?;
                let trait_ = self.known_trait(*owning_trait).ok_or(Unsaid::Unsayable)?;
                let trait_args = Some(said(trait_args.iter().map(|&a| lower(a)))?);
                Ok(SolverType::Projection {
                    base: Box::new(base),
                    trait_,
                    trait_args,
                    assoc: self
                        .known_assoc(trait_, assoc_name)
                        .ok_or(Unsaid::Unsayable)?,
                    args,
                })
            }
            ResolvedType::AssocParam { .. } => param(Binder::Family(id))
                .map(SolverType::Param)
                .ok_or(Unsaid::Open),
            ResolvedType::InferVar(var) => match variables {
                Variables::Refused | Variables::Header { .. } => Err(Unsaid::Open),
                Variables::Asked { literal, .. } => Ok(SolverType::Var(Var::Infer {
                    id: var.0,
                    literal: literal(id),
                })),
            },
            // A run of elements no answer has a length for yet.
            ResolvedType::PackVar { .. } => Err(Unsaid::Open),
            // A type refused was reported where it is written.
            ResolvedType::Error => match variables {
                Variables::Asked {
                    refused: Some(refused),
                    ..
                } => Ok(SolverType::Var(refused(id))),
                Variables::Header {
                    wildcard: Some(wildcard),
                } => Ok(wildcard()),
                _ => Err(Unsaid::Failed),
            },
            ResolvedType::Unknown => Err(Unsaid::Failed),
        }
    }
}

/// Lower the impl headers into the program. A header the lowering cannot
/// express is dropped, never approximated.
fn lower_impls<'a>(
    lowering: &mut Lowering,
    program: &mut Program,
    impl_headers: impl IntoIterator<Item = (&'a DefId, &'a ImplHeader)>,
    tysys: &TypeSystem,
) {
    for (&def, header) in impl_headers {
        let Some(lowered) = lower_header(lowering, tysys, def, header) else {
            continue;
        };
        let id = program.push_impl(lowered.def);
        lowering.impl_defs.insert(id, def);
        lowering.written_impls.insert(def, id);
        if let Some(methods) = lowered.methods {
            program.impl_methods.insert(id, methods);
            if !lowered.assoc.is_empty() {
                program.assoc_bindings.insert(id, lowered.assoc);
            }
        }
    }
}

/// A row naming the effects `heads`, as a set: one order, each once, so rows
/// written in different orders are one type.
fn closed_row(heads: Vec<TypeDeclId>) -> SolverType {
    SolverType::Tuple(
        as_set(heads)
            .into_iter()
            .map(|head| SolverType::Decl(head, Vec::new()))
            .collect(),
    )
}

fn as_set(mut heads: Vec<TypeDeclId>) -> Vec<TypeDeclId> {
    heads.sort_unstable();
    heads.dedup();
    heads
}

/// An impl header as the program states it.
struct LoweredImpl {
    def: ImplDef,
    /// The methods its body declares, for a trait impl.
    methods: Option<Vec<MethodId>>,
    assoc: Vec<(AssocId, SolverType)>,
}

<<<<<<< HEAD
/// `header` lowered, or `None` where its target, its trait's arguments or a
/// bound cannot be said.
fn lower_header(
    lowering: &mut Lowering,
    header: &ImplHeader,
    env: &TraitEnv,
    resolutions: &Resolutions,
) -> Option<LoweredImpl> {
    let param = |_, name: &str| ParamKind::of(&header.type_params, name);
    let declaring_here = |_, base: &str, assoc: &str| {
        if base == "Self" {
            let implemented: Vec<DefId> = header.trait_def().into_iter().collect();
            return env
                .trait_among_declaring_assoc_type(&implemented, assoc)
                .or_else(|| env.impl_trait_binding_assoc(&header.target, assoc));
        }
        let traits: Vec<DefId> = header
            .type_params
            .iter()
            .filter(|p| p.name == base)
            .flat_map(|p| p.bounds.iter().filter_map(|b| resolutions.bound_decl(b)))
            .collect();
        env.trait_among_declaring_assoc_type(&traits, assoc)
    };
    let mut space = Written {
        resolutions,
        param: &param,
        declaring: &declaring_here,
        self_type: None,
        row_params: RowParams::Binders,
    };
    let target = lowering.ast_type(&header.ty, &space).ok()?;
    space.self_type = Some(&target);
    let written = header.trait_ty().map_or(&[][..], written_arg_nodes);
    let trait_args = said(written.iter().map(|arg| lowering.ast_type(arg, &space))).ok()?;
    let implemented = header.trait_def().map(|t| lowering.trait_decl(t));
    let params = header
        .type_params
        .iter()
        .map(|p| {
            let mut def = ParamDef {
                copyable: !p.is_affine,
                ..ParamDef::default()
            };
            if let Some(signature) = p.fn_bound() {
                let shape = lowering
                    .ast_type(&Type::Function(Box::new(signature.clone())), &space)
                    .ok()?;
                def.fn_bound = Some(lowering.fn_bound(shape, signature.is_mut));
            }
            for b in &p.bounds {
                if resolutions.bound_decl(b).is_none() {
                    continue;
                }
                // A bound the lowering cannot spell drops the header: any
                // other reading says more or less than it writes.
                def.bounds
                    .push(lowering.written_bound(env, b, &space).ok()?);
            }
            Some(def)
        })
        .collect::<Option<Vec<_>>>()?;
    let methods = implemented.map(|_| lowering.declared_methods(header));
    let mut assoc = Vec::new();
    if let Some(implemented) = implemented {
        let past = u32::try_from(header.type_params.len()).expect("fewer than 2^32 params");
        for binding in &header.associated_types {
            // A family's own parameters follow the impl's, as
            // `Program::assoc_bindings` spells them.
            let in_family = |site, name: &str| match ParamKind::of(&binding.type_params, name) {
                Some(ParamKind::Type(j)) => Some(ParamKind::Type(past + j)),
                Some(ParamKind::Pack(j)) => Some(ParamKind::Pack(past + j)),
                None => param(site, name),
            };
            let family = Written {
                param: &in_family,
                ..space
            };
            let Ok(ty) = lowering.ast_type(&binding.ty, &family) else {
                continue;
            };
            assoc.push((lowering.assoc(implemented, &binding.name), ty));
        }
    }
    Some(LoweredImpl {
        def: ImplDef {
            trait_: implemented,
            trait_args,
            target,
            params,
            origin: origin_of(header),
        },
        methods,
        assoc,
    })
}

||||||| 4d0464ba83c
/// `header` lowered, or `None` where its target, its trait's arguments or a
/// bound cannot be said.
fn lower_header(
    lowering: &mut Lowering,
    header: &ImplHeader,
    env: &TraitEnv,
    resolutions: &Resolutions,
) -> Option<LoweredImpl> {
    let param = |_, name: &str| ParamKind::of(&header.type_params, name);
    let declaring_here = |_, base: &str, assoc: &str| {
        if base == "Self" {
            let implemented: Vec<DefId> = header.trait_def().into_iter().collect();
            return env
                .trait_among_declaring_assoc_type(&implemented, assoc)
                .or_else(|| env.impl_trait_binding_assoc(&header.target, assoc));
        }
        let traits: Vec<DefId> = header
            .type_params
            .iter()
            .filter(|p| p.name == base)
            .flat_map(|p| p.bounds.iter().filter_map(|b| resolutions.bound_decl(b)))
            .collect();
        env.trait_among_declaring_assoc_type(&traits, assoc)
    };
    let mut space = Written {
        resolutions,
        param: &param,
        declaring: &declaring_here,
        self_type: None,
        row_params: RowParams::Binders,
    };
    let target = lowering.ast_type(&header.ty, &space).ok()?;
    space.self_type = Some(&target);
    let written = header.trait_ty().map_or(&[][..], written_arg_nodes);
    let trait_args = said(written.iter().map(|arg| lowering.ast_type(arg, &space))).ok()?;
    let implemented = header.trait_def().map(|t| lowering.trait_decl(t));
    let params = header
        .type_params
        .iter()
        .map(|p| {
            let mut def = ParamDef {
                copyable: !p.is_affine,
                ..ParamDef::default()
            };
            if let Some(signature) = p.fn_bound() {
                let shape = lowering
                    .ast_type(&Type::Function(Box::new(signature.clone())), &space)
                    .ok()?;
                def.fn_bound = Some(lowering.fn_bound(shape, signature.is_mut));
            }
            for b in &p.bounds {
                let Some(bound) = resolutions.bound_decl(b) else {
                    continue;
                };
                let bound = lowering.trait_decl(bound);
                // A bound the lowering cannot spell drops the header: any
                // other reading says more or less than it writes.
                let args: WrittenArgs =
                    said(b.type_args.iter().map(|arg| lowering.ast_type(arg, &space))).ok()?;
                // A pin the lowering cannot spell is dropped, as the
                // compiler's own check drops one to anything but the
                // receiver.
                for constraint in &b.assoc_types {
                    let Ok(ty) = lowering.ast_type(&constraint.ty, &space) else {
                        continue;
                    };
                    def.pins.push(Pin {
                        trait_: bound,
                        args: args.clone(),
                        assoc: lowering.assoc(bound, &constraint.name),
                        ty,
                    });
                }
                def.bounds.push(ParamBound {
                    trait_: bound,
                    args,
                });
            }
            Some(def)
        })
        .collect::<Option<Vec<_>>>()?;
    let methods = implemented.map(|_| lowering.declared_methods(header));
    let mut assoc = Vec::new();
    if let Some(implemented) = implemented {
        let past = u32::try_from(header.type_params.len()).expect("fewer than 2^32 params");
        for binding in &header.associated_types {
            // A family's own parameters follow the impl's, as
            // `Program::assoc_bindings` spells them.
            let in_family = |site, name: &str| match ParamKind::of(&binding.type_params, name) {
                Some(ParamKind::Type(j)) => Some(ParamKind::Type(past + j)),
                Some(ParamKind::Pack(j)) => Some(ParamKind::Pack(past + j)),
                None => param(site, name),
            };
            let family = Written {
                param: &in_family,
                ..space
            };
            let Ok(ty) = lowering.ast_type(&binding.ty, &family) else {
                continue;
            };
            assoc.push((lowering.assoc(implemented, &binding.name), ty));
        }
    }
    Some(LoweredImpl {
        def: ImplDef {
            trait_: implemented,
            trait_args,
            target,
            params,
            origin: origin_of(header),
        },
        methods,
        assoc,
    })
}

=======
>>>>>>> origin/main
/// Whether `header` is written out or a marker asking for a derivation.
fn origin_of(header: &ImplHeader) -> ImplOrigin {
    if header.is_synthesize_request {
        ImplOrigin::Marker
    } else {
        ImplOrigin::Written
    }
}

/// Impl block `block`'s header as the type table resolved it. A part already
/// refused is a parameter of the impl's own, answering any type. `None` where
/// its target or its trait's arguments cannot be said.
fn lower_header(
    lowering: &mut Lowering,
    tysys: &TypeSystem,
    block: DefId,
    header: &ImplHeader,
) -> Option<LoweredImpl> {
    let table = tysys.type_table.borrow();
    let sig = tysys.signatures.impl_sig(block);
    let implemented = sig.trait_decl.map(|t| lowering.trait_decl(t));
    let methods = implemented.map(|_| lowering.declared_methods(header));
    let assoc_ids: Vec<AssocId> = implemented.map_or_else(Vec::new, |implemented| {
        let names = sig.associated_types.keys();
        names
            .map(|name| lowering.assoc(implemented, name))
            .collect()
    });
    let lowering = &*lowering;
    let slots = &lowering.param_slots[&block];
    let declared = u32::try_from(header.type_params.len()).expect("fewer than 2^32 params");
    let wildcards = Cell::new(0);
    let wildcard = || {
        let at = declared + wildcards.get();
        wildcards.set(wildcards.get() + 1);
        SolverType::Param(at)
    };
    let header_vars = Variables::Header {
        wildcard: Some(&wildcard),
    };
    let place = |binder: Binder| match binder {
        Binder::Param(id) if id.owner == block => slots
            .iter()
            .position(|&slot| slot == Some(id.index))
            .map(|at| u32::try_from(at).expect("fewer than 2^32 params")),
        Binder::Param(_) | Binder::Family(_) => None,
    };
    let lower = |id: TypeId| lowering.lower_type(&table, id, &place, header_vars);
    let target = lower(table.impl_target_whole(block)).ok()?;
    let trait_args: WrittenArgs = said(sig.trait_type_args.iter().map(|&arg| lower(arg))).ok()?;
    let mut params = Vec::with_capacity(header.type_params.len());
    for (param, bounds) in header.type_params.iter().zip(&sig.param_bounds) {
        let mut def = ParamDef {
            copyable: !param.is_affine,
            ..ParamDef::default()
        };
        let fn_bound = slots[params.len()]
            .map(|index| TypeParamId {
                owner: block,
                index,
            })
            .and_then(|id| table.fn_bound(id));
        if let Some(signature) = fn_bound {
            let shape = lower(signature).ok()?;
            let is_mut = matches!(
                table.get(signature),
                ResolvedType::Function { is_mut: true, .. }
            );
            def.fn_bound = Some(lowering.fn_bound(shape, is_mut));
        }
        for bound in bounds {
            // A bound the lowering cannot spell drops the header: any other
            // reading says more or less than it writes.
            def.bounds
                .push(lowering.declared_bound(bound, &lower).ok()?);
        }
        params.push(def);
    }
    params.extend((0..wildcards.get()).map(|_| ParamDef {
        refused: true,
        ..ParamDef::default()
    }));
    // A family's own parameters follow the impl's, as
    // `Program::assoc_bindings` spells them.
    let past = u32::try_from(params.len()).expect("fewer than 2^32 params");
    let in_family = |binder: Binder| match binder {
        Binder::Family(id) => match table.get(id) {
            ResolvedType::AssocParam(param) => Some(past + param.index),
            _ => None,
        },
        Binder::Param(_) => place(binder),
    };
    // A binding over a part already refused binds nothing: the impl's
    // parameters are settled, so none is left to stand in.
    let binding_vars = Variables::Header { wildcard: None };
    let assoc: Vec<(AssocId, SolverType)> = (sig.associated_types.values().zip(assoc_ids))
        .filter_map(|(&ty, assoc)| {
            let ty = lowering.lower_type(&table, ty, &in_family, binding_vars);
            Some((assoc, ty.ok()?))
        })
        .collect();
    Some(LoweredImpl {
        def: ImplDef {
            trait_: implemented,
            trait_args,
            target,
            params,
            origin: origin_of(header),
        },
        methods,
        assoc,
    })
}

/// A type standing for a lowered head, for what the compiler reads off a type
/// rather than off an impl. `None` for a head that is no type (a trait), or
/// whose type is minted after the program is built (a body-local struct).
fn representative(
    tysys: &TypeSystem,
    table: &TypeTable,
    tuple: Option<DefId>,
    key: &DeclKey,
) -> Option<ResolvedType> {
    match key {
        // The tuple declaration registers no type of its own.
        DeclKey::Def(def) if Some(*def) == tuple => Some(ResolvedType::Tuple(Vec::new())),
        DeclKey::Def(def) => {
            let defs = tysys.resolutions.defs();
            match defs.kind(*def) {
                DefKind::Struct
                | DefKind::Enum
                | DefKind::Flags
                | DefKind::Variant
                | DefKind::Newtype
                | DefKind::BuiltinType
                | DefKind::Resource => table
                    .type_of_symbol(&defs.ast_id(*def))
                    .map(|id| table.get(id).clone()),
                DefKind::Function
                | DefKind::Effect
                | DefKind::Trait
                | DefKind::Impl
                | DefKind::Method
                | DefKind::Constant
                | DefKind::World
                | DefKind::Global
                | DefKind::Variable
                | DefKind::Field
                | DefKind::EnumCase
                | DefKind::VariantCase
                | DefKind::FlagsMember => None,
            }
        }
        DeclKey::Builtin(name) => {
            if let Some(id) = TypeTable::primitive_by_name(name) {
                return Some(table.get(id).clone());
            }
            match name.as_str() {
                ARRAY_TYPE_NAME => Some(ResolvedType::BuiltinArray(TypeTable::UNIT)),
                SHARED_TYPE_NAME => Some(ResolvedType::Shared(TypeTable::UNIT)),
                _ => None,
            }
        }
        DeclKey::FnShape { is_mut } => Some(ResolvedType::Function {
            is_mut: *is_mut,
            params: Vec::new(),
            return_type: TypeTable::UNIT,
            effects: Vec::new(),
        }),
        DeclKey::AnonymousStruct
        | DeclKey::TemplateShape
        | DeclKey::UndeclaredEffect
        | DeclKey::EffectParam(_) => None,
    }
}

/// The newtype declarations with their base types. A `flags` type sits in the
/// same table and is not one.
fn newtype_decls<'a>(
    data: &'a DataDecls,
    table: &'a TypeTable,
) -> impl Iterator<Item = (DefId, &'a [TypeId], TypeId)> + 'a {
    data.newtypes
        .iter()
        .filter_map(|(&def, &id)| match table.get(id) {
            ResolvedType::Newtype {
                type_args,
                base_type,
                ..
            } => Some((def, type_args.as_slice(), *base_type)),
            _ => None,
        })
}

/// What a trait's declaration says in types: the default of each parameter, and
/// the bounds on each associated type.
type TraitTypes = (Vec<Option<ArgDefault>>, IndexMap<AssocId, Vec<ParamBound>>);

/// The solver's view of the whole program.
#[derive(Clone)]
pub(crate) struct SolverBridge {
    program: Program,
    lowering: Lowering,
}

impl std::fmt::Debug for SolverBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SolverBridge").finish_non_exhaustive()
    }
}

impl SolverBridge {
    /// The structural traits [`derive`] generates impls for.
    const DERIVED: [CompilerItem; 5] = [
        CompilerItem::Eq,
        CompilerItem::Ord,
        CompilerItem::Hash,
        CompilerItem::Serialize,
        CompilerItem::Deserialize,
    ];

    /// The declarations a numeric literal may be: the numeric primitives,
    /// the halves, and the wide integers.
    fn literal_types(table: &TypeTable, lowering: &mut Lowering) -> IndexSet<TypeDeclId> {
        let mut types: IndexSet<TypeDeclId> = PrimitiveType::all_primitive_names()
            .into_iter()
            .filter(|name| {
                PrimitiveType::from_name(name).is_some_and(|p| {
                    !matches!(
                        p,
                        PrimitiveType::Bool | PrimitiveType::Char | PrimitiveType::V128
                    )
                })
            })
            .map(|name| lowering.builtin(name))
            .collect();
        types.extend(
            [CompilerItem::I128, CompilerItem::U128]
                .into_iter()
                .filter_map(|item| table.compiler_item_def(item))
                .map(|def| lowering.type_decl(def)),
        );
        types
    }

    /// The solver over every declaration, as the type table resolved them.
    pub(crate) fn build(tysys: &TypeSystem, modules: &[ModuleSource]) -> Self {
        let mut lowering = Lowering::over(&tysys.resolutions);
        let mut program = Program::default();
        let table = tysys.type_table.borrow();
        lowering.tuple = table.compiler_item_def(CompilerItem::Tuple);
        program.tuple = lowering.tuple.map(|def| lowering.type_decl(def));
        Self::intern_declarations(tysys, modules, &mut lowering);
        program.copyable = Self::derived_trait(tysys, &mut lowering, CompilerItem::Copyable);
        program.never = Some(lowering.builtin(NEVER_TYPE_NAME));
        program.literal_types = Self::literal_types(&table, &mut lowering);
        lowering.param_slots = tysys
            .trait_env
            .impl_headers
            .iter()
            .map(|(&def, header)| {
                let slots = ImplParamSlots::of(&header.ty, &header.type_params);
                let params = header.type_params.iter();
                (def, params.map(|p| slots.of_name(&p.name)).collect())
            })
            .collect();
        // Before the impls, which drop the arguments they write as the
        // trait's defaults.
        Self::state_traits(tysys, &table, &mut lowering, &mut program);
        let derivation_sources = Self::derivation_sources(tysys);
        for (&def, &kind) in &derivation_sources {
            let header = &tysys.trait_env.impl_headers[&def];
            if let Some(trait_) = header.trait_def() {
                let trait_ = lowering.trait_decl(trait_);
                lowering.derivation_source.insert((trait_, kind), def);
                let kind = tysys
                    .compiler_trait_def(kind)
                    .map(|def| lowering.trait_decl(def))
                    .expect("a source's kind is the trait it bounds on");
                if let Some(source) = Self::source(&mut lowering, tysys, def, header, kind) {
                    program.sources.entry(trait_).or_default().push(source);
                }
            }
        }
        lower_impls(
            &mut lowering,
            &mut program,
            tysys
                .trait_env
                .impl_headers
                .iter()
                .filter(|(def, _)| !derivation_sources.contains_key(*def)),
            tysys,
        );
        Self::state_primitive_impls(tysys, &mut lowering, &mut program);
        mark_rejected(&mut program);
        // Stated past coherence: they overlap the derived impls they stand
        // for, and answer only where those cannot.
        lower_impls(
            &mut lowering,
            &mut program,
            derivation_sources
                .keys()
                .map(|def| (def, &tysys.trait_env.impl_headers[def])),
            tysys,
        );
        for def in derivation_sources.keys() {
            if let Some(&id) = lowering.written_impls.get(def) {
                program.undeclared_only.insert(id);
            }
        }
        // Stated past coherence: as a blanket with no bound it would be
        // rejected, and the source cannot write it.
        Self::state_reflexive_from(tysys, &mut lowering, &mut program);
        Self::state_scopes(tysys, modules, &mut lowering, &mut program);
        if let (Some(eq), Some(ord)) = (
            Self::derived_trait(tysys, &mut lowering, CompilerItem::Eq),
            Self::derived_trait(tysys, &mut lowering, CompilerItem::Ord),
        ) {
            pair_comparisons(&mut program, eq, ord);
        }
        program.hash = Self::derived_trait(tysys, &mut lowering, CompilerItem::Hash);
        let mut bridge = Self { program, lowering };
        // Before the declarations, whose derived `Copyable` reads them.
        bridge.state_copyable_facts();
        bridge.state_any_bits_facts(tysys);
        let shapes = bridge.shapes();
        bridge.state_declarations(tysys, &tysys.data, &table, shapes, ImplId(0));
        let heads: Vec<TypeDeclId> = (0..bridge.lowering.decls.len())
            .map(|id| TypeDeclId(u32::try_from(id).expect("fewer than 2^32 declarations")))
            .collect();
        bridge.state_ref_facts(tysys, &table, &heads);
        bridge
    }

    /// A primitive and a function value copy. An `Array` copies where its
    /// element does, which the prelude states as an impl. Every builtin head
    /// is interned with the lowering.
    fn state_copyable_facts(&mut self) {
        let Some(copyable) = self.program.copyable else {
            return;
        };
        for index in 0..self.lowering.decls.len() {
            let head = TypeDeclId(u32::try_from(index).expect("fewer than 2^32 declarations"));
            let copies = match self.lowering.decl_key(head) {
                DeclKey::Builtin(name) => name != ARRAY_TYPE_NAME,
                DeclKey::FnShape { .. } => true,
                DeclKey::Def(_)
                | DeclKey::AnonymousStruct
                | DeclKey::TemplateShape
                | DeclKey::UndeclaredEffect
                | DeclKey::EffectParam(_) => false,
            };
            if copies {
                self.program.facts.insert((head, copyable), Fact::default());
            }
        }
    }

    /// The primitives whose every bit pattern is a value. A newtype or `flags`
    /// type inherits the fact from its base.
    fn state_any_bits_facts(&mut self, tysys: &TypeSystem) {
        let Some(any_bits) = tysys
            .compiler_trait_def(CompilerItem::AnyBits)
            .map(|def| self.lowering.trait_decl(def))
        else {
            return;
        };
        for index in 0..self.lowering.decls.len() {
            let head = TypeDeclId(u32::try_from(index).expect("fewer than 2^32 declarations"));
            if let DeclKey::Builtin(name) = self.lowering.decl_key(head)
                && PrimitiveType::from_name(name).is_some_and(|p| p.any_bits_width().is_some())
            {
                self.program.facts.insert((head, any_bits), Fact::default());
            }
        }
    }

    /// State the structs and newtypes a block declares, once annotate has
    /// resolved them. One stated already — a body walked again, standing in
    /// another module — is left as it is.
    pub(crate) fn state_local(&mut self, tysys: &TypeSystem, local: &DataDecls, defs: &[DefId]) {
        let pending: Vec<DefId> = defs
            .iter()
            .copied()
            .filter(|&def| {
                self.lowering
                    .unstated
                    .contains(&self.lowering.declared_type(def))
            })
            .collect();
        if pending.is_empty() {
            return;
        }
        let data = local.restricted_to(&pending);
        let table = tysys.type_table.borrow();
        let named_from = self.program.next_impl_id();
        let stated = self.state_declarations(tysys, &data, &table, Vec::new(), named_from);
        self.state_ref_facts(tysys, &table, &stated);
        for head in stated {
            self.lowering.unstated.shift_remove(&head);
        }
    }

    /// The `trait_` a structural item names, interned.
    fn derived_trait(
        tysys: &TypeSystem,
        lowering: &mut Lowering,
        item: CompilerItem,
    ) -> Option<TraitDeclId> {
        Some(lowering.trait_decl(tysys.compiler_trait_def(item)?))
    }

    /// The two shapes no module declares, as `derive` reads them: an anonymous
    /// struct's members are its fields, its one tuple argument, and a
    /// template's the fields holding its holes, its second; so each derives a
    /// structural trait where every element does.
    fn shapes(&self) -> Vec<(Declaration, OnBoundTrait)> {
        [
            (
                self.lowering.anonymous_head(),
                OnBoundTrait::ReflectStruct,
                1,
            ),
            (
                self.lowering.template_head(),
                OnBoundTrait::ReflectTemplate,
                2,
            ),
        ]
        .into_iter()
        .map(|(id, kind, params)| {
            let shape = Declaration {
                id,
                params,
                variadic: true,
                members: vec![SolverType::Pack(params - 1)],
            };
            (shape, kind)
        })
        .collect()
    }

    /// State what `data` declares, with `shapes` among its structs: newtype
    /// bases, the impls the declarations derive, their reflection kinds, and
    /// the facts read off their shape. Answers the heads it stated, each a
    /// declaration whose members the lowering can say. The impls from
    /// `named_from` on are `data`'s, a marker among them.
    fn state_declarations(
        &mut self,
        tysys: &TypeSystem,
        data: &DataDecls,
        table: &TypeTable,
        shapes: Vec<(Declaration, OnBoundTrait)>,
        named_from: ImplId,
    ) -> Vec<TypeDeclId> {
        let Self { program, lowering } = self;
        let mut stated = Self::state_newtype_bases(tysys, data, table, lowering, program);
        let (mut members, handles) = Self::declarations(data, table, lowering);
        let shape_kinds: Vec<(TypeDeclId, OnBoundTrait)> = shapes
            .iter()
            .map(|(shape, kind)| (shape.id, *kind))
            .collect();
        members.extend(shapes.into_iter().map(|(shape, _)| shape));
        stated.extend(members.iter().chain(&handles).map(|decl| decl.id));
        // Before the derivations, whose sources ask them.
        Self::state_reflect_facts(tysys, data, &shape_kinds, table, lowering, program);
        Self::derive_all(tysys, data, table, lowering, program, members, handles);
        Self::name_derived_impls(data, lowering, program, named_from);
        Self::state_type_facts(tysys, data, table, lowering, program);
        stated
    }

    /// The `Reflect*`-bounded value blankets of the structural traits, each
    /// with the reflection kind it bounds on: each is the derived body's source,
    /// which [`derive`] answers for per declaration.
    fn derivation_sources(tysys: &TypeSystem) -> IndexMap<DefId, CompilerItem> {
        let reflect: IndexMap<DefId, CompilerItem> = CompilerItem::REFLECT_KINDS
            .into_iter()
            .filter_map(|item| Some((tysys.compiler_trait_def(item)?, item)))
            .collect();
        Self::DERIVED
            .into_iter()
            .filter_map(|item| tysys.compiler_trait_def(item))
            .flat_map(|trait_| {
                tysys
                    .trait_env
                    .blanket_impls
                    .get(&trait_)
                    .into_iter()
                    .flatten()
            })
            .filter(|blanket| blanket.receiver == BlanketReceiver::Value)
            .filter_map(|blanket| {
                let kind = blanket
                    .bounds
                    .iter()
                    .find_map(|bound| reflect.get(&bound.decl()?).copied())?;
                Some((blanket.def, kind))
            })
            .collect()
    }

    /// What the derivation source `header` asks of its receiver: its bound on
    /// `kind`, with that bound's pins. Its other bounds are the derivation's
    /// own: those on the members are [`derive`]'s fixpoint, and one on the
    /// receiver (`+ FieldSchema`, `+ Eq`) is derived alongside or withheld by
    /// the comparison table. `None` where the header cannot be said, which
    /// [`lower_impls`] drops too.
    fn source(
        lowering: &mut Lowering,
        tysys: &TypeSystem,
        block: DefId,
        header: &ImplHeader,
        kind: TraitDeclId,
    ) -> Option<Source> {
        let def = lower_header(lowering, tysys, block, header)?;
        let SolverType::Param(receiver) = def.def.target else {
            unreachable!("a derivation source is a value blanket");
        };
        lowering.source_impls.insert(block, def.def.clone());
        let bounds = &def.def.params[receiver as usize].bounds;
        Some(Source {
            bounds: (bounds.iter())
                .filter(|b| b.trait_ == kind)
                .cloned()
                .collect(),
            params: def.def.params.len(),
        })
    }

    /// Name each derived impl, and each marker demanding one, to the blanket
    /// lookup collects for its body: the source of its trait at the
    /// declaration's reflection kind. A marker block declares no method, so
    /// lookup never collects it. A trait the compiler derives without a blanket
    /// (`Eq`, `Ord`) stays unnamed. Only the impls from `first` on are `data`'s.
    fn name_derived_impls(
        data: &DataDecls,
        lowering: &mut Lowering,
        program: &Program,
        first: ImplId,
    ) {
        let kind_of = |key: &DeclKey| match key {
            DeclKey::Def(def) if data.struct_fields.contains_key(def) => {
                Some(CompilerItem::ReflectStruct)
            }
            DeclKey::Def(def) if data.variant_cases.contains_key(def) => {
                Some(CompilerItem::ReflectVariant)
            }
            DeclKey::Def(def) if data.enum_cases.contains_key(def) => {
                Some(CompilerItem::ReflectEnum)
            }
            DeclKey::Def(def) if data.flags_cases.contains_key(def) => {
                Some(CompilerItem::ReflectFlags)
            }
            DeclKey::Def(_) => Some(CompilerItem::ReflectNewtype),
            DeclKey::AnonymousStruct => Some(CompilerItem::ReflectStruct),
            DeclKey::TemplateShape => Some(CompilerItem::ReflectTemplate),
            DeclKey::Builtin(_)
            | DeclKey::FnShape { .. }
            | DeclKey::UndeclaredEffect
            | DeclKey::EffectParam(_) => None,
        };
        for (&id, def) in program.impls().iter().filter(|(id, _)| **id >= first) {
            if !matches!(def.origin, ImplOrigin::Derived | ImplOrigin::Marker) {
                continue;
            }
            let (Some(trait_), SolverType::Decl(head, _)) = (def.trait_, &def.target) else {
                continue;
            };
            if let Some(&source) = kind_of(lowering.decl_key(*head))
                .and_then(|kind| lowering.derivation_source.get(&(trait_, kind)))
            {
                lowering.impl_defs.insert(id, source);
            }
        }
    }

    /// Intern every declaration and module up front, so a query lowers without
    /// interning and a shape nothing lowered is unknown to it.
    fn intern_declarations(tysys: &TypeSystem, modules: &[ModuleSource], lowering: &mut Lowering) {
        for def in tysys.data.declarations() {
            lowering.type_decl(def);
        }
        lowering.anonymous_struct();
        lowering.template_shape();
        let defs = tysys.resolutions.defs();
        lowering.intern_assocs(&tysys.trait_env.trait_decl_headers);
        // A struct or newtype declared in a body has its identity here and its
        // members only once annotate reaches the body.
        for def in defs.iter().filter(|&def| {
            matches!(defs.kind(def), DefKind::Struct | DefKind::Newtype)
                && defs.is_function_local(def)
        }) {
            let head = lowering.type_decl(def);
            lowering.unstated.insert(head);
        }
        for module in modules {
            lowering.module(module);
        }
    }

    /// A primitive carries `Eq`, `Ord` and its operator items without an impl
    /// anyone wrote.
    fn state_primitive_impls(tysys: &TypeSystem, lowering: &mut Lowering, program: &mut Program) {
        let eq_ord: Vec<DefId> = [CompilerItem::Eq, CompilerItem::Ord]
            .into_iter()
            .filter_map(|item| tysys.compiler_trait_def(item))
            .collect();
        let operators: Vec<(CompilerItem, DefId)> = CompilerItem::OPERATORS
            .into_iter()
            .filter_map(|op| Some((op, tysys.compiler_trait_def(op)?)))
            .collect();
        for name in PrimitiveType::all_primitive_names() {
            let target = SolverType::Decl(lowering.builtin(name), vec![]);
            let carried = operators
                .iter()
                .filter(|(op, _)| primitive_has_operator(name, *op))
                .map(|(_, def)| *def);
            for trait_ in eq_ord.iter().copied().chain(carried) {
                let trait_ = lowering.trait_decl(trait_);
                // A prelude impl of the trait on the primitive, at any trait
                // arguments, already states it.
                let written = program
                    .impls()
                    .values()
                    .any(|def| def.trait_ == Some(trait_) && def.target == target);
                if written {
                    continue;
                }
                let id = program.push_impl(ImplDef {
                    trait_: Some(trait_),
                    trait_args: WrittenArgs::default(),
                    target: target.clone(),
                    params: vec![],
                    origin: ImplOrigin::Written,
                });
                // An operator on a primitive gives the primitive back, as a
                // written impl would state: `<i32 as Add>::Output` is `i32`.
                if let Some(output) = lowering.known_assoc(trait_, "Output") {
                    program
                        .assoc_bindings
                        .insert(id, vec![(output, target.clone())]);
                }
            }
        }
    }

    /// Every type converts to itself: `impl<T> From<T> for T`, which no source
    /// can write, since a blanket needs a bound to say what it covers. Nothing
    /// inherits it: a `flags` type wraps `u32` with no conversion between them,
    /// and a newtype's conversions are stated per chain level instead.
    fn state_reflexive_from(tysys: &TypeSystem, lowering: &mut Lowering, program: &mut Program) {
        let Some(from) = tysys.compiler_trait_def(CompilerItem::From) else {
            return;
        };
        let id = program.push_impl(ImplDef {
            trait_: Some(lowering.trait_decl(from)),
            trait_args: vec![SolverType::Param(0)].into(),
            target: SolverType::Param(0),
            params: vec![ParamDef::default()],
            origin: ImplOrigin::Written,
        });
        program.not_inherited.insert(id);
    }

    /// Each trait's supertraits as the type table resolved them. An edge whose
    /// arguments the lowering cannot say states nothing: answering it at the
    /// supertrait's defaults would be a guess.
    fn state_supertraits(
        tysys: &TypeSystem,
        table: &TypeTable,
        lowering: &mut Lowering,
        program: &mut Program,
    ) {
        for (&trait_, sig) in &tysys.signatures.trait_sigs {
            let slot = slot_of(trait_);
            // `Self` takes the trait's first slot, and is the bounded type, as
            // `Program::clause_at` reads it.
            let place = |binder| slot(binder).map(|at| at.checked_sub(1).unwrap_or(CLAUSE_SELF));
            let id = lowering.trait_decl(trait_);
            program.traits.entry(id).or_default().supertraits = sig
                .supertraits
                .iter()
                .filter_map(|bound| {
                    lowering
                        .declared_bound(bound, &|ty| lowering.type_id(table, ty, &place))
                        .ok()
                })
                .collect();
        }
    }

    /// `trait_`'s argument defaults and the bounds on its associated types, as
    /// the type table resolved them in the trait's frame. The parameters come
    /// first, then `Self`, then the associated type's own, as
    /// `TraitDef::assoc_bounds` places them.
    fn trait_types(
        table: &TypeTable,
        lowering: &mut Lowering,
<<<<<<< HEAD
        program: &mut Program,
    ) {
        for (trait_, closure) in tysys.trait_env.supertrait_closures_in_own_space() {
            let id = lowering.trait_decl(*trait_);
            let own = tysys.trait_env.trait_type_params(*trait_);
            let place = |_, name: &str| ParamKind::of(own.iter().copied(), name);
            let bounded = SolverType::Param(CLAUSE_SELF);
            let space = Written {
                resolutions: &tysys.resolutions,
                param: &place,
                declaring: &|_, base, assoc| {
                    declaring_among(tysys, own.iter().copied(), base, assoc)
                },
                self_type: Some(&bounded),
                row_params: RowParams::Binders,
            };
            program.traits.entry(id).or_default().supertraits = closure
                .iter()
                .filter(|b| b.via.is_empty())
                .filter_map(|b| {
                    let trait_env = &tysys.trait_env;
                    lowering.written_bound(trait_env, &b.bound, &space).ok()
||||||| 4d0464ba83c
        program: &mut Program,
    ) {
        for (trait_, closure) in tysys.trait_env.supertrait_closures_in_own_space() {
            let id = lowering.trait_decl(*trait_);
            let own = tysys.trait_env.trait_type_params(*trait_);
            let place = |_, name: &str| ParamKind::of(own.iter().copied(), name);
            let bounded = SolverType::Param(CLAUSE_SELF);
            let space = Written {
                resolutions: &tysys.resolutions,
                param: &place,
                declaring: &|_, base, assoc| {
                    declaring_among(tysys, own.iter().copied(), base, assoc)
                },
                self_type: Some(&bounded),
                row_params: RowParams::Binders,
            };
            program.traits.entry(id).or_default().supertraits = closure
                .iter()
                .filter(|b| b.via.is_empty())
                .filter_map(|b| {
                    let args = said(
                        b.bound
                            .type_args
                            .iter()
                            .map(|arg| lowering.ast_type(arg, &space)),
                    )
                    .ok()?;
                    Some(ParamBound {
                        trait_: lowering.trait_decl(b.decl),
                        args,
                    })
=======
        trait_: DefId,
        header: &TraitDeclHeader,
        arity: usize,
    ) -> TraitTypes {
        let self_at = u32::try_from(arity).expect("fewer than 2^32 params");
        let own_slot = slot_of(trait_);
        let place = |binder: Binder| match binder {
            Binder::Param(_) => own_slot(binder).map(|at| at.checked_sub(1).unwrap_or(self_at)),
            Binder::Family(id) => match table.get(id) {
                ResolvedType::AssocParam(param) => Some(self_at + 1 + param.index),
                _ => unreachable!("a family binder is an associated type's parameter"),
            },
        };
        // A default naming `Self` within a larger type has no position to take.
        let in_default = |binder| own_slot(binder)?.checked_sub(1);
        let vars = Variables::Header { wildcard: None };
        let frame = table
            .trait_frame(trait_)
            .expect("every trait's frame resolves before the solver states it");
        let defaults = frame
            .defaults
            .iter()
            .map(|default| {
                default.map(|default| {
                    if default == frame.self_param {
                        return ArgDefault::SelfType;
                    }
                    lowering
                        .lower_type(table, default, &in_default, vars)
                        .map_or(ArgDefault::Opaque, ArgDefault::Type)
>>>>>>> origin/main
                })
            })
            .collect();
        let id = lowering.trait_decl(trait_);
        let assoc_bounds = header
            .assoc_types
            .iter()
            .map(|assoc| {
                let sig = table
                    .assoc_type_sig(trait_, &assoc.name)
                    .expect("every associated type's signature resolves with its trait");
                // A bound whose arguments the lowering cannot say states
                // nothing: answering it at any arguments would be a guess.
                let bounds = sig
                    .bounds
                    .iter()
                    .filter_map(|bound| {
                        let args = said(
                            bound
                                .args
                                .iter()
                                .map(|&arg| lowering.lower_type(table, arg, &place, vars)),
                        )
                        .ok()?;
                        Some(ParamBound {
                            trait_: lowering.trait_decl(bound.decl),
                            args,
                        })
                    })
                    .collect();
                (lowering.assoc(id, &assoc.name), bounds)
            })
            .collect();
        (defaults, assoc_bounds)
    }

    /// Each trait's supertraits, argument defaults and reference rule;
    /// `Inspect` holds for all.
    fn state_traits(
        tysys: &TypeSystem,
        table: &TypeTable,
        lowering: &mut Lowering,
        program: &mut Program,
    ) {
        Self::state_supertraits(tysys, table, lowering, program);
        if let Some(inspect) = tysys.compiler_trait_def(CompilerItem::Inspect) {
            let id = lowering.trait_decl(inspect);
            program.traits.entry(id).or_default().holds_for_all = true;
        }
        // A reference is itself the thing a `Ref` bound asks for, and copies
        // whatever it points to. It is no `RefMut`: as a referent it is
        // replaced on assign, so a `&mut` to one is a box (WEP 2026-06-13).
        let holds_of_a_reference: Vec<DefId> = [CompilerItem::Ref, CompilerItem::Copyable]
            .into_iter()
            .filter_map(|item| tysys.compiler_trait_def(item))
            .collect();
        let ref_mut = tysys.compiler_trait_def(CompilerItem::RefMut);
        for (&trait_, header) in &tysys.trait_env.trait_decl_headers {
            let id = lowering.trait_decl(trait_);
            let own = tysys.trait_env.trait_type_params(trait_);
            let (defaults, mut assoc_bounds) =
                Self::trait_types(table, lowering, trait_, header, own.len());
            for assoc in &header.assoc_types {
                if let Some(copyable) = program.copyable.filter(|_| !assoc.is_affine) {
                    assoc_bounds[&lowering.assoc(id, &assoc.name)].push(ParamBound::bare(copyable));
                }
            }
            let on_ref = if holds_of_a_reference.contains(&trait_) {
                RefRule::Always
            } else if ref_mut == Some(trait_)
                || tysys.ref_denies_bound(tysys.on_bound_of(trait_), trait_)
            {
                RefRule::Never
            } else {
                RefRule::Inherits
            };
            let (reserved, methods): (Vec<_>, Vec<_>) =
                header.methods.iter().partition(|m| m.is_reserved);
            let methods = methods.iter().map(|m| lowering.method(&m.name)).collect();
            let reserved = reserved.iter().map(|m| lowering.method(&m.name)).collect();
<<<<<<< HEAD
            let id = lowering.trait_decl(trait_);
            // The trait's parameters, then `Self`, then the associated type's
            // own, as `TraitDef::assoc_bounds` places them.
            let self_at = u32::try_from(own.len()).expect("fewer than 2^32 params");
            let self_type = SolverType::Param(self_at);
            let assoc_bounds = header
                .assoc_types
                .iter()
                .map(|assoc| {
                    let place = |_, name: &str| {
                        ParamKind::of(own.iter().copied(), name).or_else(|| {
                            match ParamKind::of(&assoc.type_params, name)? {
                                ParamKind::Type(at) => Some(ParamKind::Type(self_at + 1 + at)),
                                ParamKind::Pack(at) => Some(ParamKind::Pack(self_at + 1 + at)),
                            }
                        })
                    };
                    let declaring = |_, base: &str, name: &str| {
                        if base == "Self" {
                            return tysys
                                .trait_env
                                .trait_among_declaring_assoc_type(&[trait_], name);
                        }
                        declaring_among(tysys, own.iter().copied(), base, name)
                            .or_else(|| declaring_among(tysys, &assoc.type_params, base, name))
                    };
                    let space = Written {
                        resolutions: &tysys.resolutions,
                        param: &place,
                        declaring: &declaring,
                        self_type: Some(&self_type),
                        row_params: RowParams::Binders,
                    };
                    let copyable = program
                        .copyable
                        .filter(|_| !assoc.is_affine)
                        .map(ParamBound::bare);
                    // A bound whose arguments the lowering cannot say states
                    // nothing: answering it at any arguments would be a guess.
                    let bounds = assoc
                        .bounds
                        .iter()
                        .filter_map(|b| lowering.written_bound(&tysys.trait_env, b, &space).ok())
                        .chain(copyable)
                        .collect();
                    (lowering.assoc(id, &assoc.name), bounds)
                })
                .collect();
||||||| 4d0464ba83c
            let id = lowering.trait_decl(trait_);
            // The trait's parameters, then `Self`, then the associated type's
            // own, as `TraitDef::assoc_bounds` places them.
            let self_at = u32::try_from(own.len()).expect("fewer than 2^32 params");
            let self_type = SolverType::Param(self_at);
            let assoc_bounds = header
                .assoc_types
                .iter()
                .map(|assoc| {
                    let place = |_, name: &str| {
                        ParamKind::of(own.iter().copied(), name).or_else(|| {
                            match ParamKind::of(&assoc.type_params, name)? {
                                ParamKind::Type(at) => Some(ParamKind::Type(self_at + 1 + at)),
                                ParamKind::Pack(at) => Some(ParamKind::Pack(self_at + 1 + at)),
                            }
                        })
                    };
                    let declaring = |_, base: &str, name: &str| {
                        if base == "Self" {
                            return tysys
                                .trait_env
                                .trait_among_declaring_assoc_type(&[trait_], name);
                        }
                        declaring_among(tysys, own.iter().copied(), base, name)
                            .or_else(|| declaring_among(tysys, &assoc.type_params, base, name))
                    };
                    let space = Written {
                        resolutions: &tysys.resolutions,
                        param: &place,
                        declaring: &declaring,
                        self_type: Some(&self_type),
                        row_params: RowParams::Binders,
                    };
                    let copyable = program
                        .copyable
                        .filter(|_| !assoc.is_affine)
                        .map(ParamBound::bare);
                    // A bound whose arguments the lowering cannot say states
                    // nothing: answering it at any arguments would be a guess.
                    let bounds = assoc
                        .bounds
                        .iter()
                        .filter_map(|b| {
                            let trait_ = lowering.trait_decl(tysys.resolutions.bound_decl(b)?);
                            let args =
                                said(b.type_args.iter().map(|arg| lowering.ast_type(arg, &space)))
                                    .ok()?;
                            Some(ParamBound { trait_, args })
                        })
                        .chain(copyable)
                        .collect();
                    (lowering.assoc(id, &assoc.name), bounds)
                })
                .collect();
=======
>>>>>>> origin/main
            let def = program.traits.entry(id).or_default();
            def.arg_defaults = defaults;
            def.pack = own.iter().position(|p| p.is_pack);
            def.on_ref = on_ref;
            def.methods = methods;
            def.reserved = reserved;
            def.assoc_bounds = assoc_bounds;
        }
    }

    /// What each module may name. A trait's methods are candidates at a call
    /// site only where that trait's declaration is in scope there
    /// (WEP 2026-09-01); where its impls were written does not enter.
    fn state_scopes(
        tysys: &TypeSystem,
        modules: &[ModuleSource],
        lowering: &mut Lowering,
        program: &mut Program,
    ) {
        for module in modules {
            // A declaration reachable under two names is in scope once.
            let traits_in_scope: IndexSet<TraitDeclId> = tysys
                .resolutions
                .decls_in_scope(module)
                .into_iter()
                .filter(|def| tysys.trait_env.declares_trait(def))
                .map(|def| lowering.trait_decl(def))
                .collect();
            let id = lowering.module(module);
            program.scopes.insert(
                id,
                ModuleScope {
                    traits_in_scope: traits_in_scope.into_iter().collect(),
                },
            );
        }
    }

    /// A newtype inherits its base's impls, and a `flags` type its primitive's.
    /// A newtype's conversions along its chain are stated here, since none of
    /// them is inherited. Answers the heads whose base it stated.
    fn state_newtype_bases(
        tysys: &TypeSystem,
        data: &DataDecls,
        table: &TypeTable,
        lowering: &mut Lowering,
        program: &mut Program,
    ) -> Vec<TypeDeclId> {
        let u32_ = SolverType::Decl(lowering.builtin(TypeTable::FLAGS_BASE_NAME), vec![]);
        let mut stated = Vec::new();
        // Each newtype head, and how many type parameters it declares.
        let mut newtypes: Vec<(TypeDeclId, usize)> = Vec::new();
        let mut newtype_base = |head: TypeDeclId, base: SolverType| {
            program.types.insert(
                head,
                TypeDef {
                    newtype_base: Some(base),
                },
            );
            stated.push(head);
        };
        // A local newtype's arguments are the outer parameters its base names,
        // so they are its parameters here.
        for (def, args, base_type) in newtype_decls(data, table) {
            if let Ok(base) = lowering.type_id(table, base_type, &place_binder(args, table)) {
                let head = lowering.declared_type(def);
                newtypes.push((head, args.len()));
                newtype_base(head, base);
            }
        }
        for (&def, info) in &data.generic_newtypes {
            let base = (info.base_type)
                .expect("a generic newtype's base resolves before the solver states it");
            if let Ok(base) = lowering.type_id(table, base, &slot_of(def)) {
                let head = lowering.declared_type(def);
                newtypes.push((head, info.type_params.len()));
                newtype_base(head, base);
            }
        }
        for &def in data.flags_cases.keys() {
            newtype_base(lowering.declared_type(def), u32_.clone());
        }
        if let Some(from) = tysys.compiler_trait_def(CompilerItem::From) {
            let from = lowering.trait_decl(from);
            for (head, params) in newtypes {
                Self::state_from_newtype(program, from, head, params);
            }
        }
        stated
    }

    /// `From<N> for B` and `From<B> for N` for every `B` down newtype `N`'s
    /// chain of bases, none of which a newtype of `B` inherits: `Meters`
    /// converts to and from `i64`, and `Feet`, another newtype of `i64`, does
    /// not convert from `Meters`.
    fn state_from_newtype(
        program: &mut Program,
        from: TraitDeclId,
        head: TypeDeclId,
        params: usize,
    ) {
        let own = SolverType::Decl(
            head,
            (0..params)
                .map(|i| SolverType::Param(u32::try_from(i).expect("fewer than 2^32 parameters")))
                .collect(),
        );
        let mut level = own.clone();
        let mut seen = vec![own.clone()];
        while let SolverType::Decl(at, args) = &level
            && let Some(base) = program.types.get(at).and_then(|def| def.newtype_base.as_ref())
            && let Some(base) = base.map_params(&|i| args.get(i as usize).cloned())
            // A newtype cycle is reported where it is declared.
            && !seen.contains(&base)
        {
            for [source, target] in [[&own, &base], [&base, &own]] {
                let id = program.push_impl(ImplDef {
                    trait_: Some(from),
                    trait_args: vec![source.clone()].into(),
                    target: target.clone(),
                    params: vec![ParamDef::default(); params],
                    origin: ImplOrigin::Written,
                });
                program.not_inherited.insert(id);
            }
            seen.push(base.clone());
            level = base;
        }
    }

    /// The impls the declarations derive, each only where a source of its
    /// trait holds ([`Program::sources`]). A handle derives `Eq` alone, so the
    /// handles come last and `Ord`, which has no source, stops before them. `Eq`
    /// and `Ord` derive from each other before from the members, by the impls
    /// `pair_comparisons` stated: a written `cmp` gives `Eq`, and a written
    /// `eq` gives no `Ord` (spec-traits.md §Derivation Policy).
    fn derive_all(
        tysys: &TypeSystem,
        data: &DataDecls,
        table: &TypeTable,
        lowering: &mut Lowering,
        program: &mut Program,
        mut declarations: Vec<Declaration>,
        handles: Vec<Declaration>,
    ) {
        let handles_from = declarations.len();
        declarations.extend(handles);
        // First: the other derivations ask it of their members' instances.
        if let Some(copyable) = program.copyable {
            let unrestricted: Vec<Declaration> = declarations
                .iter()
                .filter(|decl| {
                    !matches!(lowering.decl_key(decl.id), DeclKey::Def(def) if table.is_affine_decl(*def))
                })
                .cloned()
                .collect();
            derive(program, copyable, &unrestricted);
        }
        let traits: Vec<(CompilerItem, TraitDeclId)> = Self::DERIVED
            .into_iter()
            .filter_map(|item| Some((item, Self::derived_trait(tysys, lowering, item)?)))
            .collect();
        let first = program.next_impl_id();
        for &(item, trait_) in &traits {
            // A handle has no reflection kind, so no source of the other
            // traits holds of one.
            let eligible = match item {
                CompilerItem::Ord => &declarations[..handles_from],
                CompilerItem::Eq
                | CompilerItem::Hash
                | CompilerItem::Serialize
                | CompilerItem::Deserialize => &declarations[..],
                other => unreachable!("{other:?} is not derived"),
            };
            derive(program, trait_, eligible);
        }
        if let Some(&(_, deserialize)) = traits
            .iter()
            .find(|(item, _)| *item == CompilerItem::Deserialize)
            && let Some(schema) = Self::derived_trait(tysys, lowering, CompilerItem::FieldSchema)
        {
            Self::derive_field_schemas(data, lowering, program, deserialize, schema, first);
        }
    }

    /// The `FieldSchema` a struct's derived `Deserialize` reads its keys by, at
    /// the same arguments: the body is synthesized with the derivation's, so
    /// one holds exactly where the other does. Only the impls from `first` on
    /// are this round's.
    fn derive_field_schemas(
        data: &DataDecls,
        lowering: &Lowering,
        program: &mut Program,
        deserialize: TraitDeclId,
        schema: TraitDeclId,
        first: ImplId,
    ) {
        let structs: Vec<ImplDef> = program
            .impls_of(deserialize)
            .filter(|(id, def)| {
                *id >= first
                    && matches!(def.origin, ImplOrigin::Derived)
                    && matches!(
                        &def.target,
                        SolverType::Decl(head, _) if matches!(
                            lowering.decl_key(*head),
                            DeclKey::Def(def) if data.struct_fields.contains_key(def)
                        )
                    )
            })
            .map(|(_, def)| def.clone())
            .collect();
        derive_alongside(program, schema, structs);
    }

    /// State each declaration's reflection kinds as facts. A struct's
    /// `FieldInputs` is its members when it is open and `!` when it is closed
    /// (`StructFieldInfo::closure`); an enum's or flags type's `Members` is a
    /// handle per case or bit; a newtype's `Base` is what it wraps.
    fn state_reflect_facts(
        tysys: &TypeSystem,
        data: &DataDecls,
        shapes: &[(TypeDeclId, OnBoundTrait)],
        table: &TypeTable,
        lowering: &Lowering,
        program: &mut Program,
    ) {
        let kinds: Vec<(TraitDeclId, OnBoundTrait)> = CompilerItem::REFLECT_KINDS
            .into_iter()
            .filter_map(|item| {
                let def = tysys.compiler_trait_def(item)?;
                let kind = OnBoundTrait::of_compiler_item(item)
                    .expect("every reflection kind drives bound-time synthesis");
                Some((lowering.known_trait(def)?, kind))
            })
            .collect();
        let defs = tysys.resolutions.defs();
        let eligible = |def: DefId| !table.is_sealed_reflect_member(defs.ast_id(def));
        // The member channel a pin reads, spelled with the declaration's own
        // parameters. One the lowering cannot say is left out, and a pin on it
        // waits for monomorphization.
        let channel = |members: &mut dyn Iterator<Item = TypeId>| {
            said(members.map(|ty| lowering.type_id(table, ty, &by_position)))
                .ok()
                .map(SolverType::Tuple)
        };
        let never = SolverType::Decl(
            program.never.expect("`!` is interned before the facts"),
            Vec::new(),
        );
        let bases: IndexMap<TypeDeclId, SolverType> = program
            .types
            .iter()
            .filter_map(|(&head, def)| Some((head, def.newtype_base.clone()?)))
            .collect();
        // `named` is the kind's other associated types: a struct's
        // `FieldInputs`, `Members` and `FieldSlots`, a kind's `Members`, a
        // newtype's `Base`.
        let mut state = |head: TypeDeclId,
                         kind: OnBoundTrait,
                         members: Option<SolverType>,
                         named: Vec<(&str, SolverType)>| {
            for &(trait_, stated) in &kinds {
                if stated == OnBoundTrait::Reflect {
                    program.facts.insert((head, trait_), Fact::default());
                    continue;
                }
                if stated != kind {
                    continue;
                }
                let member_assoc = kind
                    .member_channel()
                    .and_then(|name| lowering.known_assoc(trait_, name));
                program.member_channels.extend(member_assoc);
                let named = named.iter().filter_map(|(name, ty)| {
                    Some((lowering.known_assoc(trait_, name)?, ty.clone()))
                });
                let fact = Fact {
                    assoc: member_assoc
                        .zip(members.clone())
                        .into_iter()
                        .chain(named)
                        .collect(),
                };
                program.facts.insert((head, trait_), fact);
            }
        };
        // The type a kind is read at, the `Self` a member handle names: the
        // parameter past a declaration's `params` own ([`Fact::assoc`]).
        let this = |params: usize| {
            SolverType::Param(u32::try_from(params).expect("fewer than 2^32 parameters"))
        };
        // The compiler item's struct over each member, after `lead`:
        // `[StructField<Self, F_0>, …]`, `[Option<F_0>, …]`.
        let over_each = |item: CompilerItem, lead: Option<SolverType>, members: &SolverType| {
            let SolverType::Tuple(members) = members else {
                unreachable!("`channel` states members as a tuple")
            };
            let handle = lowering.declared_type(table.compiler_item_def(item)?);
            let one = |member: &SolverType| {
                SolverType::Decl(handle, lead.iter().chain([member]).cloned().collect())
            };
            Some(SolverType::Tuple(members.iter().map(one).collect()))
        };
        // A payload kind's associated types other than its member channel, for
        // a declaration of `params` parameters over `members`.
        let payload_named = |kind: OnBoundTrait,
                             params: usize,
                             members: &SolverType,
                             closed: bool|
         -> Vec<(&str, SolverType)> {
            let mut named = Vec::new();
            let handle = match kind {
                OnBoundTrait::ReflectStruct => {
                    let inputs = if closed {
                        never.clone()
                    } else {
                        members.clone()
                    };
                    named.push((REFLECT_FIELD_INPUTS_ASSOC, inputs));
                    let slots = over_each(CompilerItem::Option, None, members);
                    named.extend(slots.map(|slots| (REFLECT_FIELD_SLOTS_ASSOC, slots)));
                    CompilerItem::ReflectStructField
                }
                OnBoundTrait::ReflectVariant => CompilerItem::ReflectVariantCase,
                _ => unreachable!("only a struct or a variant reflects payloads"),
            };
            let handles = over_each(handle, Some(this(params)), members);
            named.extend(handles.map(|handles| (REFLECT_MEMBERS_ASSOC, handles)));
            named
        };
        for (&def, info) in &data.struct_fields {
            if !eligible(def) {
                continue;
            }
            let head = lowering.declared_type(def);
            let members = channel(&mut info.fields.iter().map(|(_, ty, _)| *ty));
            let closed = info.closure(defs.reaches()).is_some();
            let named = members.as_ref().map_or_else(
                || {
                    closed
                        .then(|| (REFLECT_FIELD_INPUTS_ASSOC, never.clone()))
                        .into_iter()
                        .collect()
                },
                |members| {
                    let params = info.type_param_type_ids.len();
                    payload_named(OnBoundTrait::ReflectStruct, params, members, closed)
                },
            );
            state(head, OnBoundTrait::ReflectStruct, members, named);
        }
        // An anonymous struct's members are its one argument, the tuple of
        // them, and a template's `Holes` its first, the hole types. Every field
        // of a shape is as visible as the shape, so it is open.
        for &(head, kind) in shapes {
            let members = match kind {
                OnBoundTrait::ReflectTemplate => SolverType::Param(0),
                _ => SolverType::Tuple(vec![SolverType::Pack(0)]),
            };
            let inputs = (kind == OnBoundTrait::ReflectStruct)
                .then(|| (REFLECT_FIELD_INPUTS_ASSOC, members.clone()));
            state(head, kind, Some(members), inputs.into_iter().collect());
        }
        for (&def, info) in &data.variant_cases {
            if eligible(def) {
                let head = lowering.declared_type(def);
                let members = channel(&mut info.cases.iter().map(|case| case.payload));
                let named = members.as_ref().map_or_else(Vec::new, |members| {
                    let params = info.type_param_type_ids.len();
                    payload_named(OnBoundTrait::ReflectVariant, params, members, false)
                });
                state(head, OnBoundTrait::ReflectVariant, members, named);
            }
        }
        // A payload-free kind's members are one handle per case or bit, each
        // the compiler item's struct at the type the kind is read at.
        let handles = |item: CompilerItem, count: usize| {
            let handle = lowering.declared_type(table.compiler_item_def(item)?);
            let one = SolverType::Decl(handle, vec![this(0)]);
            Some((REFLECT_MEMBERS_ASSOC, SolverType::Tuple(vec![one; count])))
        };
        for (&def, info) in &data.enum_cases {
            if eligible(def) {
                let head = lowering.declared_type(def);
                let members = handles(CompilerItem::ReflectEnumCase, info.cases.len());
                state(
                    head,
                    OnBoundTrait::ReflectEnum,
                    None,
                    members.into_iter().collect(),
                );
            }
        }
        for (&def, info) in &data.flags_cases {
            if eligible(def) {
                let head = lowering.declared_type(def);
                let members = handles(CompilerItem::ReflectFlagsBit, info.members.len());
                state(
                    head,
                    OnBoundTrait::ReflectFlags,
                    None,
                    members.into_iter().collect(),
                );
            }
        }
        let newtypes = newtype_decls(data, table)
            .map(|(def, ..)| def)
            .chain(data.generic_newtypes.keys().copied());
        for def in newtypes {
            if eligible(def) {
                let head = lowering.declared_type(def);
                let base = bases
                    .get(&head)
                    .map(|base| (REFLECT_NEWTYPE_BASE, base.clone()));
                state(
                    head,
                    OnBoundTrait::ReflectNewtype,
                    None,
                    base.into_iter().collect(),
                );
            }
        }
    }

    /// The things the compiler reads off a type rather than off an impl: a
    /// plain `enum`'s `Display`, a defaulted struct's `Default`, and an affine
    /// resource's `AffineResource`. Each is a fact stated of a declaration, so
    /// it answers for every instance and from every module.
    fn state_type_facts(
        tysys: &TypeSystem,
        data: &DataDecls,
        table: &TypeTable,
        lowering: &Lowering,
        program: &mut Program,
    ) {
        let mut fact = |def: DefId, item| {
            if let Some(trait_) = tysys
                .compiler_trait_def(item)
                .and_then(|def| lowering.known_trait(def))
            {
                program
                    .facts
                    .insert((lowering.declared_type(def), trait_), Fact::default());
            }
        };

        // A plain `enum` derives `Display` over the bare case name, so the
        // bound holds before `synthesize_traits` emits the body.
        for &def in data.enum_cases.keys() {
            fact(def, CompilerItem::Display);
        }

        // A struct every one of whose fields has a default derives `Default`
        // from the defaults alone, so the bound holds with no impl written and
        // with no member's own `Default` asked for. A generic one does not:
        // a default is elaborated against the declaration, not an instance.
        for (&def, info) in &data.struct_fields {
            if info.auto_derives_default() {
                fact(def, CompilerItem::Default);
            }
        }

        for &def in data.resource_types.keys() {
            fact(def, CompilerItem::Resource);
            fact(
                def,
                if table.is_unrestricted_resource(def) {
                    CompilerItem::ExternHandle
                } else {
                    CompilerItem::AffineResource
                },
            );
        }
    }

    /// The `Ref` / `RefMut` identities of `heads`: what `is_ref_identity` and
    /// `is_ref_mut_identity` read off a type, stated as facts. Each head is
    /// asked through a type standing for it, so the two paths share the one
    /// predicate; a head standing for no type (a trait, a head whose type is
    /// minted later) states nothing.
    fn state_ref_facts(&mut self, tysys: &TypeSystem, table: &TypeTable, heads: &[TypeDeclId]) {
        let lowering = &self.lowering;
        let trait_of = |item| {
            tysys
                .compiler_trait_def(item)
                .and_then(|def| lowering.known_trait(def))
        };
        let (Some(ref_), Some(ref_mut)) =
            (trait_of(CompilerItem::Ref), trait_of(CompilerItem::RefMut))
        else {
            return;
        };
        for &head in heads {
            let key = lowering.decl_key(head);
            let (is_ref, is_ref_mut) = match key {
                DeclKey::Def(_)
                | DeclKey::Builtin(_)
                | DeclKey::FnShape { .. }
                | DeclKey::UndeclaredEffect
                | DeclKey::EffectParam(_) => {
                    let Some(shape) = representative(tysys, table, lowering.tuple, key) else {
                        continue;
                    };
                    (
                        tysys.is_ref_identity(&shape),
                        tysys.is_ref_mut_identity(&shape),
                    )
                }
                // A literal's shape is a struct, which both predicates read as
                // `Struct { .. }`; none is minted when the program is built.
                // A template shape is a struct too.
                DeclKey::AnonymousStruct | DeclKey::TemplateShape => (true, true),
            };
            for (holds, trait_) in [(is_ref, ref_), (is_ref_mut, ref_mut)] {
                if holds {
                    self.program.facts.insert((head, trait_), Fact::default());
                }
            }
        }
    }

    /// Every declaration of `data` as [`derive`] reads it: the structs, plain
    /// enums, flags and variants, and apart from them the unrestricted
    /// resources. One with a member the lowering cannot express is left out.
    fn declarations(
        data: &DataDecls,
        table: &TypeTable,
        lowering: &Lowering,
    ) -> (Vec<Declaration>, Vec<Declaration>) {
        let lowered = |def: DefId,
                       params: usize,
                       members: &mut dyn Iterator<Item = TypeId>|
         -> Option<Declaration> {
            let members = said(members.map(|ty| lowering.type_id(table, ty, &by_position))).ok()?;
            Some(Declaration {
                id: lowering.declared_type(def),
                params: u32::try_from(params).expect("fewer than 2^32 params"),
                variadic: false,
                members,
            })
        };
        let mut out = Vec::new();
        for (&def, info) in &data.struct_fields {
            out.extend(lowered(
                def,
                info.type_param_type_ids.len(),
                &mut info.fields.iter().map(|(_, ty, _)| *ty),
            ));
        }
        let memberless = data.enum_cases.keys().chain(data.flags_cases.keys());
        for &def in memberless {
            out.extend(lowered(def, 0, &mut std::iter::empty()));
        }
        for (&def, info) in &data.variant_cases {
            out.extend(lowered(
                def,
                info.type_param_type_ids.len(),
                &mut info
                    .cases
                    .iter()
                    .filter(|c| c.has_payload(table))
                    .map(|c| c.payload),
            ));
        }
        let handles = data
            .resource_types
            .iter()
            .filter(|(def, _)| table.is_unrestricted_resource(**def))
            .filter_map(|(&def, info)| {
                lowered(def, info.type_params.len(), &mut std::iter::empty())
            })
            .collect();
        (out, handles)
    }

    /// `type_id` lowered, and the bounds in force around it. Unsaid where a
    /// bound the lowering cannot state is on a parameter this receiver mentions:
    /// its list is short of what the source declares, and answering from a short
    /// list says more than the lowering saw.
    fn env_for(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        variables: Variables,
    ) -> Result<(Env, SolverType), Unsaid> {
        let frame = self.frame_env(tysys, ctx);
        let table = tysys.type_table.borrow();
        let placed = place_binder(&frame.binders, &table);
        let ty = self
            .lowering
            .lower_type(&table, type_id, &placed, variables)?;
        frame.said_of(&ty)?;
        Ok((frame.env, ty))
    }

    /// The bounds in force in `ctx`, each binder in scope at its position.
    pub(super) fn frame_env(&self, tysys: &TypeSystem, ctx: &scope::Scope) -> FrameEnv {
        // Every parameter in scope takes a position, bounded or not: an
        // unbounded `T` still appears in a receiver such as `Array<T>`, and a
        // receiver the environment cannot place lowers to nothing.
        let table = tysys.type_table.borrow();
        let binders = ctx.trait_ctx.binders();
        let binder_ids: Vec<TypeId> = binders.iter().map(|binder| binder.type_id).collect();
        let placed = place_binder(&binder_ids, &table);
        let state = |bound: &DeclaredBound| -> Result<(ParamBound, Vec<AssocEquality>), Unsaid> {
            let args: WrittenArgs = said(
                (bound.trait_.args.iter()).map(|&arg| self.lowering.type_id(&table, arg, &placed)),
            )?;
            let trait_ = self
                .lowering
                .known_trait(bound.trait_.decl)
                .ok_or(Unsaid::Unsayable)?;
            // A pin the solver cannot say states nothing to it; the bound
            // itself still holds.
            let equalities = bound
                .pins
                .iter()
                .filter_map(|(name, ty)| {
                    Some(AssocEquality {
                        trait_,
                        args: args.clone(),
                        assoc: self.lowering.known_assoc(trait_, name)?,
                        ty: self.lowering.type_id(&table, *ty, &placed).ok()?,
                    })
                })
                .collect();
            Ok((ParamBound { trait_, args }, equalities))
        };
        let mut env = Env::default();
        let mut unstated = Vec::new();
        for (position, binder) in binders.into_iter().enumerate() {
            // A family parameter also carries what its declaration bounds it
            // by, which an impl writing it need not restate.
            let declared = ctx
                .trait_ctx
                .resolved_bounds
                .get(&binder.type_id)
                .into_iter()
                .flatten()
<<<<<<< HEAD
                .map(|declared| {
                    (self.lowering).resolved_bound(&table, declared, &named, &|ty| {
                        self.lowering.type_id(&table, ty, &placed)
                    })
                });
||||||| 4d0464ba83c
                .map(|declared| {
                    let bound = self
                        .lowering
                        .bound_named(&table, &declared.trait_, &named)?;
                    // A pin the solver cannot say states nothing to it, as
                    // one written in the frame does.
                    let equalities = declared
                        .pins
                        .iter()
                        .filter_map(|(name, ty)| {
                            Some(AssocEquality {
                                trait_: bound.trait_,
                                args: bound.args.clone(),
                                assoc: self.lowering.known_assoc(bound.trait_, name)?,
                                ty: self.lowering.type_id(&table, *ty, &placed).ok()?,
                            })
                        })
                        .collect();
                    Ok((bound, equalities))
                });
=======
                .map(&state);
>>>>>>> origin/main
            // A closure bound names no trait: it is what the function type the
            // parameter stands for is known to be. One the lowering cannot say
            // leaves the question unsaid, as a trait bound does.
            let fn_bound = table
                .type_param_id(binder.type_id)
                .and_then(|id| table.fn_bound(id))
                .and_then(
                    |bound| match self.lowering.type_id(&table, bound, &placed) {
                        Ok(bound) => Some(bound),
                        Err(unsaid) => {
                            unstated.push((position as u32, unsaid));
                            None
                        }
                    },
                );
            env.param_fn_bounds.push(fn_bound);
<<<<<<< HEAD
            let traits = binder
                .bounds
                .iter()
                .filter(|scoped| scoped.bound.names_a_trait());
            let scoped = traits.map(|scoped| {
                let self_type = scoped
                    .self_binding
                    .filter(|_| scoped.bound.writes_self())
                    .map(|binding| self.lowering.type_id(&table, binding.type_id, &placed))
                    .transpose()?;
                let space = Written {
                    resolutions: &tysys.resolutions,
                    param: &param,
                    declaring: &declaring,
                    self_type: self_type.as_ref(),
                    row_params: RowParams::Rigid,
                };
                (self.lowering).written_bound(&tysys.trait_env, &scoped.bound, &space)
            });
||||||| 4d0464ba83c
            let traits = binder
                .bounds
                .iter()
                .filter(|scoped| scoped.bound.names_a_trait());
            let scoped = traits.map(|scoped| {
                let self_type = scoped
                    .self_binding
                    .filter(|_| scoped.bound.writes_self())
                    .map(|binding| self.lowering.type_id(&table, binding.type_id, &placed))
                    .transpose();
                // A bound naming no trait was reported where it is written.
                tysys
                    .resolutions
                    .bound_decl(&scoped.bound)
                    .ok_or(Unsaid::Failed)
                    .and_then(|def| {
                        let self_type = self_type?;
                        let space = Written {
                            resolutions: &tysys.resolutions,
                            param: &param,
                            declaring: &declaring,
                            self_type: self_type.as_ref(),
                            row_params: RowParams::Rigid,
                        };
                        let args: WrittenArgs = said(
                            scoped
                                .bound
                                .type_args
                                .iter()
                                .map(|arg| self.lowering.ast_type(arg, &space)),
                        )?;
                        let trait_ = self.lowering.known_trait(def).ok_or(Unsaid::Unsayable)?;
                        // A binding the solver cannot say states nothing to
                        // it; the bound itself still holds.
                        let equalities: Vec<AssocEquality> = scoped
                            .bound
                            .assoc_types
                            .iter()
                            .filter_map(|binding| {
                                Some(AssocEquality {
                                    trait_,
                                    args: args.clone(),
                                    assoc: self.lowering.known_assoc(trait_, &binding.name)?,
                                    ty: self.lowering.ast_type(&binding.ty, &space).ok()?,
                                })
                            })
                            .collect();
                        Ok((ParamBound { trait_, args }, equalities))
                    })
            });
=======
            let scoped = (binder.bounds.iter())
                .filter(|scoped| scoped.bound.names_a_trait())
                .map(|scoped| {
                    if let Some(bound) = &scoped.resolved {
                        return state(bound);
                    }
                    // It names no declared trait, which is reported where it
                    // is written.
                    assert!(
                        tysys.resolutions.bound_decl(&scoped.bound).is_none(),
                        "a frame asks once its bounds are resolved"
                    );
                    Err(Unsaid::Failed)
                });
>>>>>>> origin/main
            let mut ids = Vec::new();
            if !binder.is_affine
                && let Some(copyable) = self.program.copyable
            {
                ids.push(ParamBound::bare(copyable));
            }
            for stated in declared.chain(scoped) {
                match stated {
                    Ok(bound) => ids.push(bound),
                    Err(unsaid) => unstated.push((position as u32, unsaid)),
                }
            }
            env.param_bounds.push(ids);
        }
        FrameEnv {
            env,
            binders: binder_ids.clone(),
            unstated,
        }
    }

    /// Whether `type_id` is one type in `ctx`: no resolution or inference left
    /// it open, and it names no binder `ctx` does not declare, nor a pack,
    /// which stands for many.
    pub(super) fn is_rigid(&self, tysys: &TypeSystem, ctx: &scope::Scope, type_id: TypeId) -> bool {
        let table = tysys.type_table.borrow();
        let binders = binder_types(ctx);
        let place = place_binder(&binders, &table);
        let rigid = |binder: Binder| {
            let at = place(binder)?;
            (!table.is_type_pack(binders[at as usize])).then_some(at)
        };
        matches!(
            self.lowering.type_id(&table, type_id, &rigid),
            Ok(_) | Err(Unsaid::Unsayable)
        )
    }

    /// The question `type_implements_trait` answered, as the solver reads it.
    fn question(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
        variables: Variables<'_>,
    ) -> Result<Question, Unsaid> {
        let (env, ty) = self.env_for(tysys, ctx, type_id, variables)?;
        if ty.mentions_decl(&|h| self.lowering.unstated.contains(&h)) {
            return Err(Unsaid::Unsayable);
        }
        let table = tysys.type_table.borrow();
        let binders = binder_types(ctx);
        let ParamBound { trait_, args, .. } =
            self.lowering
                .bound_named(&table, asked, &place_head(&binders, &table))?;
        let args = args_at_members(&self.program, &env, &args);
        Ok(Question {
            env,
            ty,
            trait_,
            args,
        })
    }

    /// `asked` of `type_id` with each argument naming a projection as the type
    /// the projection reads, where it reads one the table can name.
    pub(super) fn named_at_members(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
    ) -> FqTraitName {
        let Ok(q) = self.question(tysys, ctx, type_id, asked, Variables::Refused) else {
            return asked.clone();
        };
        let mut table = tysys.type_table.borrow_mut();
        let args = (asked.args().iter().zip(q.args.iter()))
            .map(|(written, read)| {
                written
                    .mentions(&|head| matches!(head, TypeHead::Projection(_)))
                    .then(|| {
                        self.readback(&q.env, &Noted::default(), &[])
                            .raise(read, &mut table)
                    })
                    .flatten()
                    .map_or_else(|| written.clone(), |read| table.fq_type_name(read))
            })
            .collect();
        asked.clone().with_args(args)
    }

    /// Whether `type_id`'s `asked` binds its `assoc` to `expected`, as the
    /// bounds in force here read it, and where not, the member it binds
    /// instead where it can be read back. `None` where the solver cannot say,
    /// or where `type_id` does not hold `asked`, which its bound reports.
    pub(super) fn assoc_is(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
        assoc: &str,
        expected: TypeId,
    ) -> Option<Result<(), Option<TypeId>>> {
        let q = self
            .question(tysys, ctx, type_id, asked, Variables::Refused)
            .ok()?;
        let (trait_, args, assoc) = self.declaring_trait(q.trait_, q.args, assoc, &q.ty)?;
        let expected = {
            let table = tysys.type_table.borrow();
            let binders = binder_types(ctx);
            self.lowering
                .type_id(&table, expected, &place_binder(&binders, &table))
                .ok()?
        };
        let met = assoc_is(
            &self.program,
            &q.env,
            &q.ty,
            trait_,
            &args,
            assoc,
            &expected,
        )?;
        Some(met.map_err(|actual| {
            // A member the bounds leave standing reads back as no type.
            let mut table = tysys.type_table.borrow_mut();
            (!matches!(actual, SolverType::Projection { .. }))
                .then(|| {
                    self.readback(&q.env, &Noted::default(), &[])
                        .raise(&actual, &mut table)
                })
                .flatten()
        }))
    }

    /// Whether a source of `trait_` holds of `decl`, as [`derive`] asks before
    /// deriving it there. A marker on a declaration none holds of asks for a
    /// body that cannot be built. A declaration or trait the program does not
    /// derive over has no source to ask.
    pub(super) fn sourced(&self, decl: DefId, trait_: DefId) -> bool {
        let (Some(head), Some(trait_)) = (
            self.lowering.known_type(&DeclKey::Def(decl)),
            self.lowering.known_trait(trait_),
        ) else {
            return true;
        };
        self.program
            .declarations
            .get(&head)
            .is_none_or(|declaration| sourced(&self.program, trait_, declaration))
    }

    /// [`written_over`] at `decl`.
    pub(super) fn written_over(&self, decl: DefId, trait_: DefId) -> Option<Vec<(usize, DefId)>> {
        let bounds = written_over(
            &self.program,
            self.lowering.known_trait(trait_)?,
            self.lowering.known_type(&DeclKey::Def(decl))?,
        )?;
        Some(
            bounds
                .into_iter()
                .map(|(position, bound)| (position, self.lowering.trait_def_of(bound)))
                .collect(),
        )
    }

    /// Whether `type_id` satisfies `asked`, with the bodies the answer owes,
    /// each keyed as synthesis keys one: the head, its module, and the trait.
    /// `None` where it does not hold.
    pub(super) fn answer_owing(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
    ) -> Option<Vec<OwedBody>> {
        let q = match self.question(tysys, ctx, type_id, asked, Variables::Refused) {
            Ok(q) => q,
            // Its failure was reported where it failed, so it meets every
            // bound rather than failing them over again.
            Err(Unsaid::Failed) => return Some(Vec::new()),
            // No impl answers for a type still open, so it holds what every
            // type holds.
            Err(Unsaid::Open) => {
                let holds = asked
                    .canonical()
                    .and_then(|decl| self.lowering.known_trait(decl))
                    .and_then(|trait_| self.program.traits.get(&trait_))
                    .is_some_and(|def| def.holds_for_all);
                return holds.then(Vec::new);
            }
            Err(Unsaid::Unsayable) => panic!(
                "the lowering states no `{}: {asked}`",
                tysys.type_table.borrow().name(type_id)
            ),
        };
        self.answer(tysys, || binder_types(ctx), type_id, &q)
    }

    /// Whether `q` holds, with the bodies the answer owes. `binders` are the
    /// asking scope's [`binder_types`].
    fn answer(
        &self,
        tysys: &TypeSystem,
        binders: impl FnOnce() -> Vec<TypeId>,
        type_id: TypeId,
        q: &Question,
    ) -> Option<Vec<OwedBody>> {
        let held = holds_with_args(&self.program, &q.env, &q.ty, q.trait_, &q.args).settled()?;
        let owed = owed(&self.program, &q.env, held.requests);
        let table = tysys.type_table.borrow();
        let shape_heads = [
            self.lowering.anonymous_head(),
            self.lowering.template_head(),
        ];
        let mut shapes = Vec::new();
        if owed
            .iter()
            .any(|r| matches!(&r.ty, SolverType::Decl(head, _) if shape_heads.contains(head)))
        {
            let binders = binders();
            self.shapes_in(
                &table,
                type_id,
                &place_binder(&binders, &table),
                &mut shapes,
            );
        }
        let defs = tysys.resolutions.defs();
        let bodies = owed
            .into_iter()
            .flat_map(|request| {
                let trait_ = self.lowering.trait_def_of(request.trait_);
                let SolverType::Decl(head, _) = &request.ty else {
                    return Vec::new();
                };
                let (key, _) = self
                    .lowering
                    .decls
                    .get_index(head.0 as usize)
                    .expect("a lowered head is interned");
                match key {
                    DeclKey::Def(def) => vec![OwedBody {
                        head: FqTypeName::declared(defs, *def).head().clone(),
                        module: table.def_module(*def).clone(),
                        trait_,
                    }],
                    // Two shapes of one field-type list lower alike, so each
                    // is owed the body.
                    DeclKey::AnonymousStruct | DeclKey::TemplateShape => shapes
                        .iter()
                        .filter(|(lowered, _)| *lowered == request.ty)
                        .map(|&(_, shape)| OwedBody {
                            head: table.fq_struct_head(StructDef::Anon(shape)).head().clone(),
                            module: table.anon_struct_module(shape).clone(),
                            trait_,
                        })
                        .collect(),
                    DeclKey::Builtin(_)
                    | DeclKey::FnShape { .. }
                    | DeclKey::UndeclaredEffect
                    | DeclKey::EffectParam(_) => Vec::new(),
                }
            })
            .collect();
        Some(bodies)
    }

    /// Whether `type_id` may satisfy `asked` once its variables settle: the
    /// solver's answer in three values, where only a refutation says no. A
    /// type the lowering cannot say keeps the two-valued answer, which is no.
    pub(super) fn may_hold(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
    ) -> bool {
        let literal = |var: TypeId| ctx.awaits_literal(var);
        match self.question(
            tysys,
            ctx,
            type_id,
            asked,
            Variables::Asked {
                literal: &literal,
                refused: None,
            },
        ) {
            Ok(q) => !matches!(
                holds_with_args(&self.program, &q.env, &q.ty, q.trait_, &q.args),
                Verdict::Fails
            ),
            Err(Unsaid::Failed) => true,
            Err(Unsaid::Open) => self.may_hold_at_some_args(tysys, ctx, type_id, asked),
            Err(Unsaid::Unsayable) => false,
        }
    }

<<<<<<< HEAD
    /// Whether `subject`, given for `param` of an impl block, meets the traits
    /// `param` is bounded by but not what a bound says of their associated
    /// types. `slots` is what a use settles the block's parameters to. A type
    /// the lowering cannot say, and a variable yet to settle, refute nothing.
    pub(super) fn members_refuted(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        param: TypeParamId,
        slots: &TypeArgMap,
        subject: TypeId,
    ) -> bool {
        let Some((def, param_slots, at)) = self.impl_param(param) else {
            return false;
        };
        if (def.params[at].bounds.iter()).all(|bound| bound.members.is_empty()) {
            return false;
        }
        let literal = |var: TypeId| ctx.awaits_literal(var);
        let variables = Variables::Asked {
            literal: &literal,
            refused: None,
        };
        let Ok((env, subject)) = self.env_for(tysys, ctx, subject, variables) else {
            return false;
        };
        let params: Vec<Option<SolverType>> = (param_slots.iter())
            .map(|slot| {
                let owner = param.owner;
                let index = (*slot)?;
                let &given = slots.get(&TypeParamId { owner, index })?;
                Some(self.env_for(tysys, ctx, given, variables).ok()?.1)
            })
            .collect();
        members_refuted(&self.program, &env, def, &params, at, &subject)
||||||| 4d0464ba83c
=======
    /// [`Self::may_hold`] where an argument `asked` writes is still open: no
    /// answer to it helps a type with no impl of the trait at any argument.
    fn may_hold_at_some_args(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
    ) -> bool {
        let Ok(q) = self.question(tysys, ctx, type_id, &asked.head_only(), Variables::Refused)
        else {
            return true;
        };
        // A bound in force answers for a parameter, and is no candidate.
        q.ty.mentions(&|_| true)
            || !bound_candidates_at_any_args(&self.program, &q.env, &q.ty, q.trait_).is_empty()
>>>>>>> origin/main
    }

    /// Each anonymous shape `id` is built over, with its lowering: what a
    /// body owed at a shape names it by.
    fn shapes_in(
        &self,
        table: &TypeTable,
        id: TypeId,
        param: &dyn Fn(Binder) -> Option<u32>,
        out: &mut Vec<(SolverType, AnonStructId)>,
    ) {
        let mut each = |ids: &[TypeId]| {
            for &inner in ids {
                self.shapes_in(table, inner, param, out);
            }
        };
        match table.get(id) {
            ResolvedType::Struct {
                def: StructDef::Anon(shape),
                ..
            } => {
                let shape = *shape;
                let members: Vec<TypeId> = match table.template_shape(shape) {
                    Some(template) => template.hole_types(),
                    None => table
                        .anon_struct_fields(shape)
                        .iter()
                        .map(|&(_, ty)| ty)
                        .collect(),
                };
                each(&members);
                if let Ok(lowered) = self.lowering.type_id(table, id, param) {
                    out.push((lowered, shape));
                }
            }
            ResolvedType::Struct {
                def: StructDef::Decl(_),
                type_args,
            }
            | ResolvedType::Resource { type_args, .. }
            | ResolvedType::Variant { type_args, .. }
            | ResolvedType::Tuple(type_args)
            | ResolvedType::Newtype { type_args, .. } => each(type_args),
            ResolvedType::BuiltinArray(inner)
            | ResolvedType::Ref(inner)
            | ResolvedType::MutRef(inner) => each(&[*inner]),
            ResolvedType::Function {
                params,
                return_type,
                ..
            } => {
                each(params);
                each(&[*return_type]);
            }
            _ => {}
        }
    }

    /// The impls the order ties for a bound: a bound reaches them as a call
    /// does, so neither may win by declaration order, and the bound holds
    /// through neither.
    pub(super) fn tied_through_bound(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
    ) -> Vec<Option<DefId>> {
        self.bound_order(tysys, ctx, type_id, asked, tied_blankets)
    }

    /// The blocks the order selects to answer a bound `asked` on `type_id`:
    /// one, or the duplicates coherence reports where they are written.
    /// A derived answer, or a type parameter's, names no block.
    pub(super) fn bound_impls(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
    ) -> Vec<DefId> {
        self.bound_order(tysys, ctx, type_id, asked, |selection| match selection {
            Selection::One(index) => vec![index],
            Selection::Duplicated(live) => live,
            Selection::None
            | Selection::AmbiguousTraits(_)
            | Selection::AmbiguousBlankets(_)
            | Selection::Overloaded(_) => Vec::new(),
            Selection::Undecided(_) => unreachable!("`rank` decides every candidate"),
        })
        .into_iter()
        .flatten()
        .collect()
    }

    /// The impls that answer a bound on `type_id` naming `trait_` at whatever
    /// arguments.
    pub(super) fn bound_impls_at_any_args(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        trait_: &FqTraitName,
    ) -> BoundImpls {
        let Ok(q) = self.question(tysys, ctx, type_id, &trait_.head_only(), Variables::Refused)
        else {
            return BoundImpls::Several;
        };
        let found = bound_candidates_at_any_args(&self.program, &q.env, &q.ty, q.trait_);
        match rank(&found) {
            Selection::None => BoundImpls::None,
            // The order's loser still answers the bound at its own arguments.
            Selection::One(index) => found
                .iter()
                .all(|other| other.rank_args == found[index].rank_args)
                .then(|| self.impl_def_of(found[index].impl_))
                .flatten()
                .map_or(BoundImpls::Several, BoundImpls::One),
            Selection::Duplicated(_)
            | Selection::AmbiguousTraits(_)
            | Selection::AmbiguousBlankets(_)
            | Selection::Overloaded(_) => BoundImpls::Several,
            Selection::Undecided(_) => unreachable!("`rank` decides every candidate"),
        }
    }

    /// The blocks of the candidates `pick` keeps from the order's selection
    /// for a bound `asked` on `type_id`.
    fn bound_order(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        type_id: TypeId,
        asked: &FqTraitName,
        pick: impl FnOnce(Selection) -> Vec<usize>,
    ) -> Vec<Option<DefId>> {
        let Ok(q) = self.question(tysys, ctx, type_id, asked, Variables::Refused) else {
            return Vec::new();
        };
        self.order_of(&q, pick)
    }

    fn order_of(
        &self,
        q: &Question,
        pick: impl FnOnce(Selection) -> Vec<usize>,
    ) -> Vec<Option<DefId>> {
        let found = bound_candidates(&self.program, &q.env, &q.ty, q.trait_, &q.args);
        pick(rank(&found))
            .into_iter()
            .map(|i| self.impl_def_of(found[i].impl_))
            .collect()
    }

    /// What the order selects for a call of `method_name` on `type_id` made in
    /// `module`; `None` where the question is outside what the lowering states.
    ///
    /// A receiver mentioning a type parameter is one of those: the bounds in
    /// force at the call site reach here as an `Env`, and the selection path
    /// carries no annotate-time scope to build one from. Such a call is skipped
    /// rather than answered wrongly.
    pub(super) fn select(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        module: &ModuleSource,
        type_id: TypeId,
        through_ref: Option<bool>,
        method_name: &str,
        required_trait: Option<DefId>,
        required_args: &[TypeId],
    ) -> Option<(Ordered, Option<Commitment>)> {
        let question = self.call_question(
            tysys,
            ctx,
            module,
            type_id,
            through_ref,
            method_name,
            required_trait,
            required_args,
        )?;
        let found = self.question_candidates(tysys, &question);
        let named = |live: &[usize]| {
            live.iter()
                .map(|&i| self.impl_def_of(found.in_scope[i].impl_))
                .collect()
        };
        let selection = rank_open(&found.in_scope);
        let commitment = match &selection {
            Selection::One(index) if question.ty.is_open() => Some(Commitment {
                chosen: found.in_scope[*index].impl_,
                question,
            }),
            Selection::One(_)
            | Selection::None
            | Selection::AmbiguousTraits(_)
            | Selection::AmbiguousBlankets(_)
            | Selection::Overloaded(_)
            | Selection::Duplicated(_)
            | Selection::Undecided(_) => None,
        };
        let ordered = match selection {
            Selection::One(index) => Ordered::One(self.impl_def_of(found.in_scope[index].impl_)),
            Selection::None if !found.out_of_scope.is_empty() => {
                let mut traits: Vec<DefId> = Vec::new();
                for c in &found.out_of_scope {
                    let trait_ = self.lowering.trait_def_of(c.trait_);
                    if !traits.contains(&trait_) {
                        traits.push(trait_);
                    }
                }
                Ordered::OutOfScope {
                    traits,
                    impls: found
                        .out_of_scope
                        .iter()
                        .map(|c| self.impl_def_of(c.impl_))
                        .collect(),
                }
            }
            Selection::None => Ordered::Nothing,
            Selection::AmbiguousTraits(live) => Ordered::AmbiguousTraits(named(&live)),
            Selection::AmbiguousBlankets(live) => Ordered::AmbiguousBlankets(named(&live)),
            // Coherence rejects these where they are written, so the order has
            // nothing to add and the caller keeps whichever it collected.
            Selection::Duplicated(live) => Ordered::Duplicated(named(&live)),
            // One trait at several argument lists is the call's arguments to
            // settle (WEP 2026-07-31), which the order does not answer.
            Selection::Overloaded(live) => Ordered::Overloaded(named(&live)),
            Selection::Undecided(live) => Ordered::Undecided(named(&live)),
        };
        Some((ordered, commitment))
    }

    /// The link of `type_id`'s newtype chain where an impl the call site can
    /// name answers `method_name`, as [`Self::select`] asks it: where rank 1
    /// stops. An inherent method at that link or a nearer one shadows it.
    /// `required_trait` keeps to that trait's impls.
    pub(super) fn answering_link(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        module: &ModuleSource,
        type_id: TypeId,
        through_ref: Option<bool>,
        method_name: &str,
        required_trait: Option<DefId>,
    ) -> Option<u32> {
        let (found, q) = self.call_candidates(
            tysys,
            ctx,
            module,
            type_id,
            through_ref,
            method_name,
            required_trait,
            &[],
        )?;
        answering_link(&self.program, &q.env, &q.ty, &found.in_scope).map(|(link, _)| link)
    }

    /// Whether an impl of a trait in scope may answer `method_name` on
    /// `type_id` at some instance of its variables.
    pub(super) fn may_answer(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        module: &ModuleSource,
        type_id: TypeId,
        method_name: &str,
        required_trait: Option<DefId>,
        required_args: &[TypeId],
    ) -> bool {
        self.call_candidates(
            tysys,
            ctx,
            module,
            type_id,
            None,
            method_name,
            required_trait,
            required_args,
        )
        .is_some_and(|(found, _)| !found.in_scope.is_empty())
    }

    /// The impl blocks answering `method_name` on `type_id` at the nearest
    /// link any does, with that link, among those `reach` names. A block
    /// answers whether its declaration takes a receiver or not, so the caller
    /// reads which kind it names.
    pub(super) fn nearest_impls(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        module: &ModuleSource,
        type_id: TypeId,
        through_ref: Option<bool>,
        method_name: &str,
        reach: Reach,
    ) -> Option<(u32, Vec<DefId>)> {
        let (found, q) = self.call_candidates(
            tysys,
            ctx,
            module,
            type_id,
            through_ref,
            method_name,
            None,
            &[],
        )?;
        let set = match reach {
            Reach::InScope => &found.in_scope,
            Reach::OutOfScope => &found.out_of_scope,
        };
        let (link, at) = answering_link(&self.program, &q.env, &q.ty, set)?;
        let blocks = at
            .into_iter()
            .filter_map(|i| self.impl_def_of(set[i].impl_))
            .collect();
        Some((link, blocks))
    }

    /// The candidates [`Self::select`] ranks, with the receiver they were
    /// collected on.
    fn call_candidates(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        module: &ModuleSource,
        type_id: TypeId,
        through_ref: Option<bool>,
        method_name: &str,
        required_trait: Option<DefId>,
        required_args: &[TypeId],
    ) -> Option<(Candidates, CallQuestion)> {
        let q = self.call_question(
            tysys,
            ctx,
            module,
            type_id,
            through_ref,
            method_name,
            required_trait,
            required_args,
        )?;
        Some((self.question_candidates(tysys, &q), q))
    }

    /// The question [`Self::call_candidates`] asks, as the solver reads it.
    fn call_question(
        &self,
        tysys: &TypeSystem,
        ctx: &scope::Scope,
        module: &ModuleSource,
        type_id: TypeId,
        through_ref: Option<bool>,
        method_name: &str,
        required_trait: Option<DefId>,
        required_args: &[TypeId],
    ) -> Option<CallQuestion> {
        let method = MethodId(*self.lowering.methods.get(method_name)?);
        // A trait-qualified call named its trait, so the order runs within it:
        // every rank still applies, and the cross-trait question does not.
        let required = match required_trait {
            Some(def) => Some(self.lowering.known_trait(def)?),
            None => None,
        };
        let literal = |var: TypeId| ctx.awaits_literal(var);
        let (env, ty) = self
            .env_for(
                tysys,
                ctx,
                type_id,
                Variables::Asked {
                    literal: &literal,
                    refused: None,
                },
            )
            .ok()?;
        let ty = match through_ref {
            Some(is_mut) => SolverType::Ref {
                is_mut,
                inner: Box::new(ty),
            },
            None => ty,
        };
        let scope = self.lowering.known_module(module)?;
        // The arguments only bind what the impl leaves to its trait reference,
        // so one the lowering cannot say, a `_` among them, is asked as none,
        // as an unqualified call asks, and the rest still are.
        let binders = binder_types(ctx);
        let written: Vec<Option<SolverType>> = {
            let table = tysys.type_table.borrow();
            let place = place_binder(&binders, &table);
            required_args
                .iter()
                .map(|&arg| self.lowering.type_id(&table, arg, &place).ok())
                .collect()
        };
        let asked = self.program.asked_per_param(required, &written);
        Some(CallQuestion {
            env,
            binders,
            ty,
            method,
            scope,
            module: module.clone(),
            required,
            asked,
            through_ref,
        })
    }

    /// The candidates `q` collects, kept to what the call can name.
    fn question_candidates(&self, tysys: &TypeSystem, q: &CallQuestion) -> Candidates {
        let CallQuestion {
            env,
            ty,
            method,
            scope,
            module,
            required,
            asked,
            through_ref,
            binders: _,
        } = q;
        let mut found = candidates(&self.program, env, ty, *method, *scope, asked);
        // An out-of-scope candidate suggests importing its trait, so a trait the
        // call site cannot name is dropped and the call reads as a missing method.
        let defs = tysys.resolutions.defs();
        found
            .out_of_scope
            .retain(|c| defs.nameable_from(self.lowering.trait_def_of(c.trait_), module));
        // Both sets: an out-of-scope candidate of another trait would otherwise
        // stand in for the named one, asking for an import that cannot make the
        // named trait apply.
        if let Some(required) = *required {
            found.in_scope.retain(|c| c.trait_ == required);
            found.out_of_scope.retain(|c| c.trait_ == required);
        }
        // The caller asks a reference receiver in two passes — its `&T` impls
        // first, the pointee's after (`method_call.rs`) — so the reference pass
        // answers with a reference level only nearer than every pointee level
        // that answers: `&N`, `N`, `&B`, `B` takes `N`'s impl before `&B`'s.
        if through_ref.is_some() {
            let on_ref = |c: &Candidate| {
                matches!(
                    self.program.impls()[&c.impl_].target,
                    SolverType::Ref { .. }
                )
            };
            for list in [&mut found.in_scope, &mut found.out_of_scope] {
                let pointee_from = list
                    .iter()
                    .filter(|c| !on_ref(c))
                    .map(|c| c.depth)
                    .min()
                    .unwrap_or(u32::MAX);
                list.retain(|c| on_ref(c) && c.depth < pointee_from);
            }
        }
        found
    }

    /// Ask `commitment` again with its variables settled as `solution` says,
    /// and require the impl it committed to. A variable left unsettled, or
    /// settled to a type the lowering cannot say, was reported where it
    /// failed, so there is nothing to ask.
    pub(super) fn check_commitment(
        &self,
        tysys: &TypeSystem,
        commitment: &Commitment,
        solution: &dyn Fn(InferVarId) -> TypeId,
    ) {
        let Commitment { question, chosen } = commitment;
        let settled = {
            let table = tysys.type_table.borrow();
            let place = place_binder(&question.binders, &table);
            question.ty.try_map_vars(&mut |var| match var {
                Var::Infer { id, .. } => self
                    .lowering
                    .type_id(&table, solution(InferVarId(id)), &place)
                    .ok(),
                Var::Local { .. } => unreachable!("a question's own variables end with it"),
            })
        };
        let Some(ty) = settled else {
            return;
        };
        let again = CallQuestion {
            ty,
            ..question.clone()
        };
        let found = self.question_candidates(tysys, &again);
        let answer = match rank(&found.in_scope) {
            Selection::One(index) => Some(found.in_scope[index].impl_),
            Selection::None
            | Selection::AmbiguousTraits(_)
            | Selection::AmbiguousBlankets(_)
            | Selection::Overloaded(_)
            | Selection::Duplicated(_)
            | Selection::Undecided(_) => None,
        };
        assert_eq!(
            answer,
            Some(*chosen),
            "a call committed to an impl with its receiver's variables open must \
             select that impl once they settle: {question:?} at {:?}",
            again.ty
        );
    }

    /// Which of `Eq` and `Ord` is written for `instance` without the other,
    /// with the block writing it: the row of the comparison table `instance`
    /// reads, by [`comparison_row`]. A type parameter is rigid, so only an impl
    /// reaching every instance reaches it.
    pub(crate) fn comparison_written_alone(
        &self,
        table: &TypeTable,
        instance: TypeId,
    ) -> Option<(CompilerItem, DefId)> {
        let (ty, env) = self.comparison_subject(table, instance)?;
        let (written, impl_) = comparison_row(&self.program, Asking::first(&env), &ty)?;
        Some((
            self.comparison_item(written),
            self.impl_def_of(impl_)
                .expect("a written impl names its block"),
        ))
    }

    /// Which of `Eq` and `Ord` a written impl reaching `instance` implements,
    /// withholding its derived `Hash`, by [`written_comparison`].
    pub(crate) fn hash_withheld_by(
        &self,
        table: &TypeTable,
        instance: TypeId,
    ) -> Option<CompilerItem> {
        let (ty, env) = self.comparison_subject(table, instance)?;
        let written = written_comparison(&self.program, Asking::first(&env), &ty)?;
        Some(self.comparison_item(written))
    }

    /// `instance` lowered, where the comparison table pairs `Eq` with `Ord`,
    /// with the closure bound each parameter it names carries, by the position
    /// the parameter is lowered at. A shape the lowering cannot say is one no
    /// source names, so no written impl reaches it.
    fn comparison_subject(&self, table: &TypeTable, instance: TypeId) -> Option<(SolverType, Env)> {
        self.program.comparisons?;
        let placed: RefCell<IndexMap<Binder, u32>> = RefCell::new(IndexMap::default());
        let place = |binder: Binder| {
            let mut placed = placed.borrow_mut();
            let next = u32::try_from(placed.len()).expect("fewer than 2^32 binders");
            Some(*placed.entry(binder).or_insert(next))
        };
        let ty = self.lowering.type_id(table, instance, &place).ok()?;
        let mut env = Env::default();
        let fn_bounds = &mut env.param_fn_bounds;
        loop {
            // Read apart from the loop: lowering a bound places its own binders.
            let next = placed.borrow().get_index(fn_bounds.len()).map(|(&b, _)| b);
            let Some(binder) = next else {
                break;
            };
            let bound = match binder {
                Binder::Param(param) => table.fn_bound(param),
                Binder::Family(_) => None,
            };
            fn_bounds
                .push(bound.and_then(|bound| self.lowering.type_id(table, bound, &place).ok()));
        }
        Some((ty, env))
    }

    fn comparison_item(&self, trait_: TraitDeclId) -> CompilerItem {
        let (eq, ord) = self.program.comparisons.expect("comparisons are paired");
        if trait_ == eq {
            CompilerItem::Eq
        } else {
            assert_eq!(trait_, ord);
            CompilerItem::Ord
        }
    }

    /// What the order selects for `trait_<args>` on `instance`, every parameter
    /// settled: the question a generic body's instance asks of a call through a
    /// bound. An argument naming a binder of the call's own frame is open.
    /// `None` where the lowering cannot say the instance or the trait.
    pub(crate) fn instance_order(
        &self,
        table: &TypeTable,
        instance: TypeId,
        trait_: DefId,
        args: &[FqTypeName],
    ) -> Option<InstanceOrder> {
        let trait_ = self.lowering.known_trait(trait_)?;
        let ty = self.lowering.type_id(table, instance, &|_| None).ok()?;
        let args = args
            .iter()
            .map(|arg| self.lowering.named_arg(table, arg, &|_| Some(0)).ok())
            .collect::<Option<WrittenArgs>>()?;
        let found = instance_candidates(&self.program, &ty, trait_, &args);
        Some(match rank(&found) {
            Selection::One(index) => InstanceOrder::One(self.instance_impl(&ty, &found[index])),
            Selection::None => InstanceOrder::Nothing,
            Selection::AmbiguousTraits(live)
            | Selection::AmbiguousBlankets(live)
            | Selection::Overloaded(live)
            | Selection::Duplicated(live) => InstanceOrder::Tied(
                live.iter()
                    .map(|&i| self.impl_def_of(found[i].impl_))
                    .collect(),
            ),
            Selection::Undecided(_) => unreachable!("`rank` decides every candidate"),
        })
    }

    fn instance_impl(&self, receiver: &SolverType, chosen: &Candidate) -> InstanceImpl {
        let body = if let Some(ord) = cmp_giving_eq(&self.program, receiver, chosen) {
            InstanceBody::EqFromCmp(
                self.impl_def_of(ord)
                    .expect("an `Ord` written for a declaration has a block"),
            )
        } else {
            match self.program.impls()[&chosen.impl_].origin {
                ImplOrigin::Written => self
                    .impl_def_of(chosen.impl_)
                    .map_or(InstanceBody::Supplied, InstanceBody::Block),
                ImplOrigin::Derived | ImplOrigin::Marker | ImplOrigin::Paired => {
                    match self.impl_def_of(chosen.impl_) {
                        // A marker no blanket derives for keeps its own block,
                        // which declares no method.
                        Some(source)
                            if self.lowering.written_impls.get(&source) != Some(&chosen.impl_) =>
                        {
                            InstanceBody::Block(source)
                        }
                        _ => InstanceBody::Supplied,
                    }
                }
            }
        };
        InstanceImpl {
            body,
            depth: chosen.depth,
        }
    }

    /// The impl block a candidate names: the one it was lowered from, or for a
    /// derived body the `Reflect*` blanket lookup collects for it. `None` for a
    /// body the compiler supplies with no block at all, which is how a
    /// `TraitMethodMatch` says it too.
    pub(super) fn impl_def_of(&self, impl_: ImplId) -> Option<DefId> {
        self.lowering.impl_defs.get(&impl_).copied()
    }

    /// Why coherence rejects each impl it keeps out of every answer.
    pub(super) fn coherence_errors(&self) -> impl Iterator<Item = &CoherenceError> {
        self.program.rejected.values()
    }

    /// The solver's match of the written impl block `block` against the
    /// receiver `ask` names, its answers in the solver's terms.
    fn matched_at(
        &self,
        table: &TypeTable,
        frame: Option<&FrameEnv>,
        block: DefId,
        ask: ImplAsk<'_>,
    ) -> Matched {
        let reached = || Matched::Reaches {
            binding: ImplBinding::default(),
            env: Env::default(),
            noted: Box::default(),
            unknowns: Vec::new(),
        };
        // No position asks anything of the target.
        if matches!(
            ask,
            ImplAsk::Positions([])
                | ImplAsk::Whole {
                    receiver: None,
                    trait_args: []
                }
        ) {
            return reached();
        }
        // A header the lowering dropped is in no program, so selection never
        // reaches it either.
        let def = match self.lowering.written_impls.get(&block) {
            Some(&id) => self.program.impl_def(id),
            None => match self.lowering.source_impls.get(&block) {
                Some(def) => def,
                None => return Matched::Misses,
            },
        };
        let positions: Vec<TypeId> = match ask {
            ImplAsk::Positions(positions) => positions.to_vec(),
            // A newtype asked at the link its inherited impl answers at is that
            // link in the trait's arguments too where the impl spells it
            // `Self`, as selection reads it. An argument the impl writes stays
            // as the ask names it.
            ImplAsk::Whole {
                receiver: Some(receiver),
                trait_args,
            } => {
                let link = table.link_at_impl_target(block, receiver);
                let said = self.program.said_args(def, &def.trait_args);
                let at_self = |at: usize| said.get(at) == Some(&Said::SelfDefault);
                std::iter::once(link)
                    .chain(trait_args.iter().enumerate().map(|(at, &arg)| {
                        if arg == receiver && at_self(at) {
                            link
                        } else {
                            arg
                        }
                    }))
                    .collect()
            }
            ImplAsk::Whole {
                receiver: None,
                trait_args,
            } => trait_args.to_vec(),
        };
        let lowered = self.lower_ask(table, frame, &positions);
        let (asked, trait_args) = match ask {
            ImplAsk::Positions(_) => (
                self.lowering.asked_at_positions(
                    &def.target,
                    lowered.positions.clone(),
                    &mut || SolverType::Var(lowered.unknown(None)),
                ),
                ParamArgs::default(),
            ),
            ImplAsk::Whole { receiver, .. } => {
                let mut positions = lowered.positions.iter().cloned();
                // Any receiver: a variable past every position's.
                let asked = match receiver {
                    Some(_) => positions
                        .next()
                        .expect("the receiver is the first position"),
                    None => SolverType::Var(lowered.unknown(None)),
                };
                let written: Vec<Option<SolverType>> = positions.map(Some).collect();
                (asked, self.program.asked_per_param(def.trait_, &written))
            }
        };
        let LoweredAsk {
            env,
            noted,
            unknowns,
            ..
        } = lowered;
        let noted = noted.into_inner();
        match impl_binding(&self.program, &env, def, &asked, &trait_args) {
            // A stand-in names a type the asker knows, so a match answering
            // it equates that type with another the lowering could not tell
            // apart from it.
            Some(binding)
                if binding
                    .answered
                    .iter()
                    .any(|(var, _)| noted.stand_ins.values().any(|stand_in| stand_in == var)) =>
            {
                Matched::Misses
            }
            Some(binding) => Matched::Reaches {
                binding,
                env,
                noted: Box::new(noted),
                unknowns: unknowns.into_inner(),
            },
            None => Matched::Misses,
        }
    }

    /// `positions` as the solver says them in `frame`, or in none, with the
    /// environment of every binder they name. The asking frame's binders keep
    /// their positions, and any other binder a position names is placed past
    /// them, where it is first met, known by what its declaration states.
    fn lower_ask(
        &self,
        table: &TypeTable,
        frame: Option<&FrameEnv>,
        positions: &[TypeId],
    ) -> LoweredAsk {
        let ask = LoweredAsk::default();
        let in_frame = frame.map_or(&[][..], |frame| frame.binders.as_slice());
        let frame_place = place_binder(in_frame, table);
        let past = u32::try_from(in_frame.len()).expect("fewer than 2^32 binders");
        let others: RefCell<IndexMap<Binder, u32>> = RefCell::new(IndexMap::default());
        let place = |binder: Binder| {
            frame_place(binder).or_else(|| {
                let mut others = others.borrow_mut();
                let next = past + u32::try_from(others.len()).expect("fewer than 2^32 binders");
                Some(*others.entry(binder).or_insert(next))
            })
        };
        let literal = |_| false;
        let refused = |id| ask.unknown(Some(id));
        let variables = Variables::Asked {
            literal: &literal,
            refused: Some(&refused),
        };
        // A position not known yet, or one the lowering cannot say (a run of
        // elements whose length is not known, a reported failure, a shape it
        // has no words for), constrains nothing, and so does a reported
        // failure inside one. A slot it binds holds it as it is, and nothing
        // where it is not known.
        let mut lowered: Vec<SolverType> = Vec::with_capacity(positions.len());
        // A second pass asks each type met lowering as another one does as a
        // variable standing for it, so the slot it binds reads it back as
        // itself.
        loop {
            lowered.clear();
            for &position in positions {
                let said = (position != TypeTable::UNKNOWN)
                    .then(|| {
                        (self.lowering)
                            .lower_noting(table, position, &place, variables, Some(&ask.noted))
                            .ok()
                    })
                    .flatten();
                lowered.push(match said {
                    Some(said) => said,
                    None => SolverType::Var(
                        ask.unknown((position != TypeTable::UNKNOWN).then_some(position)),
                    ),
                });
            }
            let alike = std::mem::take(&mut ask.noted.borrow_mut().alike);
            if alike.is_empty() {
                break;
            }
            ask.noted.borrow_mut().parts.clear();
            ask.unknowns.borrow_mut().clear();
            for id in alike {
                let var = ask.unknown(Some(id));
                ask.noted.borrow_mut().stand_ins.insert(id, var);
            }
        }
        let mut env = frame.map_or_else(Env::default, |frame| frame.env.clone());
        let mut at = 0;
        loop {
            // Read apart from the loop: placing the bound's own binders
            // appends to the list.
            let next = others.borrow().get_index(at).map(|(&binder, _)| binder);
            let Some(binder) = next else {
                break;
            };
            at += 1;
            let lower = |ty: TypeId| {
                (self.lowering).lower_noting(table, ty, &place, variables, Some(&ask.noted))
            };
            let mut bounds = Vec::new();
            // An impl's parameter is known by what the program states of it.
            if let Binder::Param(param) = binder
                && let Some((def, slots, at)) = self.impl_param(param)
            {
                let declared = &def.params[at];
                // Each parameter it names reads back as the type it is.
                let place_at = |k: u32| {
                    let id = TypeParamId {
                        owner: param.owner,
                        index: (*slots.get(k as usize)?)?,
                    };
                    let at = place(Binder::Param(id))?;
                    if let Some(ty) = table.param_type(id) {
                        let spelled = if table.is_type_pack(ty) {
                            SolverType::Pack(at)
                        } else {
                            SolverType::Param(at)
                        };
                        ask.noted.borrow_mut().parts.entry(spelled).or_insert(ty);
                    }
                    Some(at)
                };
                if declared.copyable
                    && let Some(copyable) = self.program.copyable
                {
                    bounds.push(ParamBound::bare(copyable));
                }
                for bound in &declared.bounds {
                    bounds.extend(
                        bound.try_map(&|args| args.try_map(|a| a.renumbered(&place_at)), &|ty| {
                            ty.renumbered(&place_at)
                        }),
                    );
                }
                let fn_bound =
                    (declared.fn_bound.as_ref()).and_then(|b| b.shape.renumbered(&place_at));
                env.param_bounds.push(bounds);
                env.param_fn_bounds.push(fn_bound);
                continue;
            }
            let (fn_bound, declared) = match binder {
                Binder::Param(param) => (table.fn_bound(param), table.param_declaration(param)),
                Binder::Family(_) => (None, None),
            };
            // One the lowering cannot say leaves the binder unknown.
            let fn_bound = fn_bound.and_then(|ty| lower(ty).ok());
            if let Some(declared) = declared {
                if !declared.affine
                    && let Some(copyable) = self.program.copyable
                {
                    bounds.push(ParamBound::bare(copyable));
                }
                // A bound the lowering cannot say states nothing, as one a
                // frame cannot say states nothing there.
                bounds.extend(
                    (declared.bounds.iter())
                        .filter_map(|bound| self.lowering.declared_bound(bound, &lower).ok()),
                );
            }
            env.param_bounds.push(bounds);
            env.param_fn_bounds.push(fn_bound);
        }
        LoweredAsk {
            positions: lowered,
            env,
            ..ask
        }
    }

    /// The impl `param` is a parameter of, as the program states it, with its
    /// parameters' slots in declaration order and `param`'s position there.
    fn impl_param(&self, param: TypeParamId) -> Option<(&ImplDef, &[Option<u32>], usize)> {
        let def = match self.lowering.written_impls.get(&param.owner) {
            Some(&id) => self.program.impl_def(id),
            None => self.lowering.source_impls.get(&param.owner)?,
        };
        let slots = self.lowering.param_slots.get(&param.owner)?;
        let at = slots.iter().position(|&slot| slot == Some(param.index))?;
        Some((def, slots, at))
    }

    /// What `receiver`'s impl of `trait_` binds `assoc` to, in no frame: at
    /// `trait_args` where they are written, else at the trait's defaults, and
    /// for a family at `family_args`. `None` where the trait does not hold, or
    /// where the solver cannot say the receiver or build its answer back.
    pub(crate) fn member_at(
        &self,
        table: &mut TypeTable,
        receiver: TypeId,
        trait_: DefId,
        trait_args: Option<&[TypeId]>,
        assoc: &str,
        family_args: &[TypeId],
    ) -> Option<TypeId> {
        match self.member_reading(table, receiver, trait_, trait_args, assoc, family_args) {
            Member::Answered(answer) => Some(answer),
            Member::NotHeld | Member::Unreadable => None,
        }
    }

    /// [`Self::member_at`], telling a trait that answers nothing from an
    /// answer that cannot be read back.
    fn member_reading(
        &self,
        table: &mut TypeTable,
        receiver: TypeId,
        trait_: DefId,
        trait_args: Option<&[TypeId]>,
        assoc: &str,
        family_args: &[TypeId],
    ) -> Member {
        // No arguments for a family ask for the family itself, over its own
        // parameters.
        let own_params;
        let family_args = match family_args {
            [] => {
                own_params = table.made_family_params(trait_, assoc);
                &own_params[..]
            }
            given => given,
        };
        let Some(trait_) = self.lowering.known_trait(trait_) else {
            return Member::NotHeld;
        };
        let written = trait_args.unwrap_or_default();
        let positions: Vec<TypeId> = (std::iter::once(receiver))
            .chain(written.iter().copied())
            .chain(family_args.iter().copied())
            .collect();
        let ask = self.lower_ask(table, None, &positions);
        let (ty, rest) = ask
            .positions
            .split_first()
            .expect("the receiver is a position");
        // Arguments left unwritten ask for the trait's defaults.
        let (written, family) = rest.split_at(written.len());
        let Some((trait_, args, assoc)) =
            self.declaring_trait(trait_, written.iter().cloned().collect(), assoc, ty)
        else {
            return Member::NotHeld;
        };
        let answer = match member(&self.program, &ask.env, ty, trait_, &args, assoc, family) {
            MemberRead::NotHeld => return Member::NotHeld,
            MemberRead::NoOneAnswer => return Member::Unreadable,
            MemberRead::Answered(answer) => answer,
        };
        let unknowns = ask.unknowns.into_inner();
        let noted = ask.noted.into_inner();
        match (self.readback(&ask.env, &noted, &unknowns)).raise(&answer, table) {
            Some(answer) => Member::Answered(answer),
            None => Member::Unreadable,
        }
    }

    /// What `receiver` binds the associated type named `assoc` to, at each
    /// trait's defaults, and the trait answering: an answer only where every
    /// trait declaring the name that `receiver` implements agrees. One whose
    /// answer cannot be read is no agreement.
    pub(crate) fn member_by_name(
        &self,
        table: &mut TypeTable,
        receiver: TypeId,
        assoc: &str,
    ) -> Option<(DefId, TypeId)> {
        let declaring: Vec<DefId> = (self.lowering.assocs.keys())
            .filter(|(_, name)| name == assoc)
            .map(|&(trait_, _)| self.lowering.trait_def_of(trait_))
            .collect();
        let mut answers: Vec<(DefId, TypeId)> = Vec::new();
        for trait_ in declaring {
            match self.member_reading(table, receiver, trait_, None, assoc, &[]) {
                Member::Answered(answer) => answers.push((trait_, answer)),
                Member::NotHeld => {}
                Member::Unreadable => return None,
            }
        }
        let &(owner, first) = answers.first()?;
        (answers.iter())
            .all(|&(_, answer)| answer == first)
            .then_some((owner, first))
    }

    /// The trait among `trait_` and its supertraits that declares `assoc`, at
    /// the one argument list a bound on `ty` writing `trait_` at `args`
    /// reaches it with: `AsSlice::Elem` is the `Sequence::Elem` `AsSlice`
    /// requires, and `Stacked: Base<Self>` reaches `Base` at the receiver.
    fn declaring_trait(
        &self,
        trait_: TraitDeclId,
        args: WrittenArgs,
        assoc: &str,
        ty: &SolverType,
    ) -> Option<(TraitDeclId, WrittenArgs, AssocId)> {
        if let Some(id) = self.lowering.known_assoc(trait_, assoc) {
            return Some((trait_, args, id));
        }
        // Two supertraits declaring the name are a coin toss the bound never
        // made, whichever was declared first.
        let asked = ParamBound::new(trait_, args);
        let reached: Vec<(TraitDeclId, WrittenArgs, AssocId)> = (self.lowering.assocs.keys())
            .filter(|(_, name)| name == assoc)
            .filter_map(|&(declaring, _)| {
                let [args] = &self.program.args_reaching(&asked, declaring, ty)[..] else {
                    return None;
                };
                Some((
                    declaring,
                    args.clone(),
                    self.lowering.known_assoc(declaring, assoc)?,
                ))
            })
            .collect();
        let [one] = <[_; 1]>::try_from(reached).ok()?;
        Some(one)
    }

    /// Whether the written impl block `block` reaches the receiver `ask`
    /// names, as [`Self::impl_binding_at`] matches it.
    pub(crate) fn impl_reaches_at(
        &self,
        table: &TypeTable,
        frame: Option<&FrameEnv>,
        block: DefId,
        ask: ImplAsk<'_>,
    ) -> bool {
        matches!(
            self.matched_at(table, frame, block, ask),
            Matched::Reaches { .. }
        )
    }

    /// The slots impl block `block` binds at a receiver with `receiver_args`,
    /// as [`Self::impl_binding_at`] binds them. A block that misses the
    /// receiver binds none of them.
    pub(crate) fn impl_slots(
        &self,
        table: &mut TypeTable,
        frame: Option<&FrameEnv>,
        block: DefId,
        receiver_args: &[TypeId],
    ) -> TypeArgMap {
        let ask = ImplAsk::Positions(receiver_args);
        match self.impl_binding_at(table, frame, block, ask) {
            ImplReach::Binds(slots) => slots,
            ImplReach::Misses => TypeArgMap::default(),
        }
    }

    /// Whether the impl block `block` reaches the receiver type `instance`,
    /// its positions read off it as the block's target reads them.
    pub(crate) fn impl_reaches_instance(
        &self,
        table: &TypeTable,
        frame: Option<&FrameEnv>,
        block: DefId,
        instance: TypeId,
    ) -> bool {
        table
            .impl_instance_positions(block, instance)
            .is_some_and(|positions| {
                self.impl_reaches_at(table, frame, block, ImplAsk::Positions(&positions))
            })
    }

    /// What each slot of the written impl block `block` binds to at the
    /// receiver `ask` names, as the solver matches the block's target, closure
    /// bounds and projections against it. A position holding
    /// [`TypeTable::UNKNOWN`] constrains nothing.
    pub(crate) fn impl_binding_at(
        &self,
        table: &mut TypeTable,
        frame: Option<&FrameEnv>,
        block: DefId,
        ask: ImplAsk<'_>,
    ) -> ImplReach {
        match self.impl_bound_at(table, frame, block, ask) {
            ImplReach::Binds(bound) => ImplReach::Binds(bound.slots),
            ImplReach::Misses => ImplReach::Misses,
        }
    }

    /// [`Self::impl_binding_at`], with the type each variable of the receiver
    /// must take for the block to match it.
    pub(crate) fn impl_bound_at(
        &self,
        table: &mut TypeTable,
        frame: Option<&FrameEnv>,
        block: DefId,
        ask: ImplAsk<'_>,
    ) -> ImplReach<ImplBound> {
        let Matched::Reaches {
            binding,
            env,
            noted,
            unknowns,
        } = self.matched_at(table, frame, block, ask)
        else {
            return ImplReach::Misses;
        };
        let slots = &self.lowering.param_slots[&block];
        let readback = self.readback(&env, &noted, &unknowns);
        let mut raise = |answer: &SolverType| readback.raise(answer, table);
        let mut bound = ImplBound::default();
        for (&slot, answer) in slots.iter().zip(&binding.params) {
            let (Some(answer), Some(slot)) = (answer, slot) else {
                continue;
            };
            // An answer naming a position not known, or one built in a
            // shape the lowering does not build back, leaves the slot open.
            let Some(read) = raise(answer) else {
                continue;
            };
            bound.slots.insert(
                TypeParamId {
                    owner: block,
                    index: slot,
                },
                read,
            );
        }
        for (var, answer) in &binding.answered {
            if unknowns.contains(var) {
                continue;
            }
            // A variable whose answer is not built back stays open.
            let (Some(var), Some(answer)) = (raise(&SolverType::Var(*var)), raise(answer)) else {
                continue;
            };
            if var != answer {
                bound.answers.insert(var, answer);
            }
        }
        ImplReach::Binds(bound)
    }

    /// Whether the written impl block `block` reaches every instance of its
    /// target's head, as the derivation reads it. A block the lowering could
    /// not say reaches none the solver knows of.
    pub(crate) fn impl_covers_every_instance(&self, block: DefId) -> bool {
        self.lowering
            .written_impls
            .get(&block)
            .is_some_and(|&id| self.program.impl_covers_every_instance(id))
    }

    /// Every written impl block reaching only some instances of its head.
    pub(crate) fn partial_impls(&self) -> IndexSet<DefId> {
        self.lowering
            .written_impls
            .keys()
            .copied()
            .filter(|&block| !self.impl_covers_every_instance(block))
            .collect()
    }
}

/// Reads the solver's answers to one question back as types.
struct Readback<'a> {
    lowering: &'a Lowering,
    program: &'a Program,
    noted: &'a Noted,
    /// The variables standing for positions not known yet.
    unknowns: &'a [Var],
    /// The bounds the question was asked under, and how many newtypes' bases
    /// are being read. One whose base names an associated type bound back to
    /// it nests without end: `type Batch<T: Src> = List<T::Item>` at `N`,
    /// whose `Item` is `Batch<N>`.
    asking: Asking<'a>,
}

impl SolverBridge {
    fn readback<'a>(&'a self, env: &'a Env, noted: &'a Noted, unknowns: &'a [Var]) -> Readback<'a> {
        Readback {
            lowering: &self.lowering,
            program: &self.program,
            noted,
            unknowns,
            asking: Asking::first(env),
        }
    }
}

impl Readback<'_> {
    /// `answer` as the type it is: a part of the asked type as the type it was
    /// lowered from, anything else built from its parts. `None` for an answer
    /// naming one of `unknowns`, a newtype whose base never ends, or a
    /// shape the lowering does not build back: a binder, an effect row left
    /// open or undeclared.
    fn raise(&self, answer: &SolverType, table: &mut TypeTable) -> Option<TypeId> {
        if let Some(&read) = self.noted.parts.get(answer) {
            return Some(read);
        }
        let raise_all = |parts: &[SolverType], table: &mut TypeTable| {
            parts
                .iter()
                .map(|part| self.raise(part, table))
                .collect::<Option<Vec<_>>>()
        };
        match answer {
            // An element that reads back as a pack was said as one element of
            // it (`Param`): the spliced pack (`Pack`) is never noted apart
            // from the tuple holding it.
            SolverType::Tuple(elements) => {
                let elements = raise_all(elements, table)?;
                Some(table.make_tuple_of_steps(&elements))
            }
            SolverType::Ref { is_mut, inner } => {
                let inner = self.raise(inner, table)?;
                Some(if *is_mut {
                    table.make_mut_ref(inner)
                } else {
                    table.make_ref(inner)
                })
            }
            SolverType::Var(var @ Var::Infer { id, .. }) if !self.unknowns.contains(var) => {
                Some(table.make_infer_var(InferVarId(*id)))
            }
            SolverType::Decl(head, written) => {
                let (key, _) = self.lowering.decls.get_index(head.0 as usize)?;
                // A function type's last argument is its row of effects.
                if let DeclKey::FnShape { is_mut } = key {
                    let (SolverType::Tuple(row), signature) = written.split_last()? else {
                        return None;
                    };
                    let effects = row
                        .iter()
                        .map(|effect| {
                            let SolverType::Decl(effect, _) = effect else {
                                return None;
                            };
                            (self.lowering.effects)
                                .iter()
                                .find(|&(_, head)| head == effect)
                                .map(|(effect, _)| effect.clone())
                        })
                        .collect::<Option<Vec<_>>>()?;
                    let mut params = raise_all(signature, table)?;
                    let return_type = params.pop()?;
                    return Some(table.intern(ResolvedType::Function {
                        is_mut: *is_mut,
                        params,
                        return_type,
                        effects,
                    }));
                }
                let args = raise_all(written, table)?;
                match key {
                    DeclKey::Def(def) if table.defs().kind(*def) == DefKind::Newtype => {
                        let base = self.raise_newtype_base(answer, table)?;
                        Some(table.make_newtype_instance(*def, args, base))
                    }
                    DeclKey::Def(def) => table.make_decl_instance(*def, args),
                    DeclKey::Builtin(name) => match (name.as_str(), &args[..]) {
                        (ARRAY_TYPE_NAME, &[element]) => Some(table.make_builtin_array(element)),
                        (SHARED_TYPE_NAME, &[held]) => Some(table.make_shared(held)),
                        (UNIT_TYPE_NAME, []) => Some(TypeTable::UNIT),
                        (NEVER_TYPE_NAME, []) => Some(TypeTable::NEVER),
                        (name, []) => PrimitiveType::from_name(name)
                            .map(|p| table.intern(ResolvedType::Primitive(p))),
                        _ => None,
                    },
                    _ => None,
                }
            }
            // A member the normalizer leaves standing, off one of the caller's
            // binders.
            SolverType::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => {
                let base = self.raise(base, table)?;
                let (&DeclKey::Def(trait_def), _) =
                    self.lowering.decls.get_index(trait_.0 as usize)?
                else {
                    return None;
                };
                let ((_, name), _) = self.lowering.assocs.get_index(assoc.0 as usize)?;
                let args = raise_all(args, table)?;
                // A trait taking no parameters is reached at its one argument
                // list, whether the projection carries it or not; one taking
                // some is no type until the projection says at which.
                let trait_args = match trait_args {
                    Some(at) => raise_all(at, table)?,
                    None => (self.program.traits)
                        .get(trait_)
                        .is_some_and(|def| def.arg_defaults.is_empty())
                        .then(Vec::new)?,
                };
                Some(table.make_assoc_type_projection(
                    base,
                    trait_def,
                    trait_args,
                    name.clone(),
                    args,
                    Vec::new(),
                ))
            }
            _ => None,
        }
    }

    /// The type the newtype `newtype` wraps. `None` where it holds a projection
    /// no impl answers.
    fn raise_newtype_base(&self, newtype: &SolverType, table: &mut TypeTable) -> Option<TypeId> {
        let base = newtype_base(self.program, self.asking.clone(), newtype)?;
        if names_unanswered(&base) {
            return None;
        }
        let nested = Readback {
            asking: self.asking.under(),
            ..*self
        };
        nested.raise(&base, table)
    }
}

impl Lowering {
    /// The type an impl `target` is asked at, from the receiver `positions`
    /// its caller read: a declaration's arguments, and behind a reference its
    /// pointee's; a tuple's elements; or, where the target is a binder or a
    /// function type, the receiver itself. Positions past those the target
    /// spells are its trait's arguments, which the target does not read.
    fn asked_at_positions(
        &self,
        target: &SolverType,
        mut positions: Vec<SolverType>,
        unknown: &mut dyn FnMut() -> SolverType,
    ) -> SolverType {
        let fn_head = |head: TypeDeclId| {
            [false, true]
                .into_iter()
                .any(|is_mut| self.known_type(&DeclKey::FnShape { is_mut }) == Some(head))
        };
        match target {
            // A position the caller left off constrains nothing.
            SolverType::Decl(head, written) if !fn_head(*head) => {
                positions.truncate(written.len());
                while positions.len() < written.len() {
                    positions.push(unknown());
                }
                SolverType::Decl(*head, positions)
            }
            SolverType::Ref { is_mut, inner } => SolverType::Ref {
                is_mut: *is_mut,
                inner: Box::new(self.asked_at_positions(inner, positions, unknown)),
            },
            // A pack takes the run of whatever positions there are.
            SolverType::Tuple(written)
                if written.iter().any(|w| matches!(w, SolverType::Pack(_))) =>
            {
                SolverType::Tuple(positions)
            }
            SolverType::Tuple(written) => {
                positions.truncate(written.len());
                SolverType::Tuple(positions)
            }
            _ => positions.into_iter().next().unwrap_or_else(unknown),
        }
    }
}

/// The variable a receiver position the caller does not know yet stands for,
/// counting down from here: past any variable the elaborator mints.
const UNKNOWN_POSITION_VAR: u32 = u32::MAX;

/// The bounds in force in one frame, as the solver reads them.
#[derive(Clone)]
pub(crate) struct FrameEnv {
    env: Env,
    /// The type of each binder in scope, at its position.
    binders: Vec<TypeId>,
    /// The positions whose bounds the lowering could not state, with why.
    unstated: Vec<(u32, Unsaid)>,
}

impl FrameEnv {
    /// `Err` where `ty` mentions a binder whose bounds went unstated: its
    /// list is short of what the source declares, and answering from a short
    /// list says more than the lowering saw.
    fn said_of(&self, ty: &SolverType) -> Result<(), Unsaid> {
        said::<Vec<_>>(
            self.unstated
                .iter()
                .filter(|&&(position, _)| ty.mentions_param(position))
                .map(|&(_, unsaid)| Err(unsaid)),
        )?;
        Ok(())
    }
}

/// The receiver an impl block is asked at.
#[derive(Clone, Copy)]
pub(crate) enum ImplAsk<'a> {
    /// The receiver's positions, as the block's target reads them: the
    /// arguments of the declaration it names, then its trait's.
    Positions(&'a [TypeId]),
    /// The receiver itself, matched at the link of its newtype chain the
    /// target names, or any where `None`, and the arguments the block's trait
    /// is asked at, from the first; an inference variable among them stands
    /// for any type.
    Whole {
        receiver: Option<TypeId>,
        trait_args: &'a [TypeId],
    },
}

impl ImplAsk<'_> {
    /// The receiver itself, asking nothing of the trait's arguments.
    pub(crate) fn receiver(receiver: TypeId) -> Self {
        ImplAsk::Whole {
            receiver: Some(receiver),
            trait_args: &[],
        }
    }
}

/// An ask's positions as the solver says them, and what reads its answers
/// back as types, from [`SolverBridge::lower_ask`].
#[derive(Default)]
struct LoweredAsk {
    positions: Vec<SolverType>,
    env: Env,
    noted: RefCell<Noted>,
    /// The variables standing for positions not known yet.
    unknowns: RefCell<Vec<Var>>,
    /// How many variables the ask minted, counting down from
    /// [`UNKNOWN_POSITION_VAR`], so each is new.
    fresh: Cell<u32>,
}

impl LoweredAsk {
    /// A variable for a position not known yet (`None`), or for one the
    /// lowering cannot say, which reads back as the type it stands for.
    fn unknown(&self, position: Option<TypeId>) -> Var {
        let fresh = self.fresh.get();
        let var = Var::Infer {
            id: UNKNOWN_POSITION_VAR - fresh,
            literal: false,
        };
        self.fresh.set(fresh + 1);
        match position {
            Some(position) => {
                (self.noted.borrow_mut().parts).insert(SolverType::Var(var), position);
            }
            None => self.unknowns.borrow_mut().push(var),
        }
        var
    }
}

/// What one trait answers of a receiver's associated type.
enum Member {
    /// The trait does not hold, or binds nothing one impl answers.
    NotHeld,
    Answered(TypeId),
    /// An impl answers, but in no type the lowering builds back, or no one
    /// answer is the question's.
    Unreadable,
}

/// The solver's match of one impl block at one receiver, before its answers
/// are read back as types.
enum Matched {
    Reaches {
        /// What the match binds, in the solver's terms.
        binding: ImplBinding,
        /// The bounds the match read.
        env: Env,
        /// The type each part of the asked type was lowered from.
        noted: Box<Noted>,
        /// The variables standing for positions not known yet.
        unknowns: Vec<Var>,
    },
    Misses,
}

/// What an impl block binds at a receiver whose arguments hold variables.
#[derive(Debug, Default)]
pub(crate) struct ImplBound {
    /// The type each of the block's slots takes.
    pub(crate) slots: TypeArgMap,
    /// The type each of the receiver's variables must take.
    pub(crate) answers: IndexMap<TypeId, TypeId>,
}

/// What the solver says of one impl block at one receiver.
#[derive(Debug)]
pub(crate) enum ImplReach<B = TypeArgMap> {
    /// The block reaches the receiver, binding these.
    Binds(B),
    /// The block reaches no instance of the receiver.
    Misses,
}

/// The impl the order selects for an instance: where its body comes from, and
/// the level of the receiver's chain it answers at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct InstanceImpl {
    pub(crate) body: InstanceBody,
    pub(crate) depth: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum InstanceBody {
    /// The written block's own method, or the trait default it inherits. A
    /// derived body's block is the `Reflect*` blanket it comes from.
    Block(DefId),
    /// A body the compiler supplies with no block: a primitive's, or one it
    /// derives with no blanket, a marker's included.
    Supplied,
    /// The `==` a `cmp` written alone gives, in that `Ord` block.
    EqFromCmp(DefId),
}

/// What the order answers an instance.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum InstanceOrder {
    One(InstanceImpl),
    Nothing,
    /// Impls the order cannot tell apart, by their blocks.
    Tied(Vec<Option<DefId>>),
}

/// How many impls answer a bound at whatever arguments
/// ([`SolverBridge::bound_impls_at_any_args`]).
pub(super) enum BoundImpls {
    None,
    /// One block answers, at one argument list.
    One(DefId),
    /// Several argument lists answer, or the one answer names no block.
    Several,
}

/// What the order answers, naming each candidate by the impl block it came
/// from — `None` where a derived body answers and no block was written, which
/// is how a [`TraitMethodMatch`](super::types::TraitMethodMatch) says it too.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Reach {
    /// Impls of traits the call site can name.
    InScope,
    /// Impls an import would enable.
    OutOfScope,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Ordered {
    /// Exactly one impl answers.
    One(Option<DefId>),
    /// No impl applied at all.
    Nothing,
    /// Impls applied and the call site had imported none of their traits. The
    /// scope gate working, not a candidate lost: the message names the traits
    /// an import would choose between, and one of the impls stands in so the
    /// call does not also read as a missing method.
    OutOfScope {
        traits: Vec<DefId>,
        impls: Vec<Option<DefId>>,
    },
    /// Several trait declarations declare the method; the call must name one.
    AmbiguousTraits(Vec<Option<DefId>>),
    /// Several impls of one trait, none written for the receiver.
    AmbiguousBlankets(Vec<Option<DefId>>),
    /// One trait at several argument lists — the call's arguments choose.
    Overloaded(Vec<Option<DefId>>),
    /// Several impls written for the receiver at one argument list, kept apart
    /// only by bounds that all hold here.
    Duplicated(Vec<Option<DefId>>),
    /// The impls that may answer would answer differently at different
    /// instances of the receiver's inference variables.
    Undecided(Vec<Option<DefId>>),
}

/// A method call's question as the solver reads it.
#[derive(Clone, Debug)]
struct CallQuestion {
    env: Env,
    /// The binders the lowering placed the receiver's parameters among.
    binders: Vec<TypeId>,
    ty: SolverType,
    method: MethodId,
    scope: ModuleId,
    module: ModuleSource,
    required: Option<TraitDeclId>,
    asked: ParamArgs,
    through_ref: Option<bool>,
}

/// An impl a call committed to while its receiver held inference variables,
/// asked again once they settle ([`SolverBridge::check_commitment`]).
#[derive(Debug)]
pub(super) struct Commitment {
    question: CallQuestion,
    chosen: ImplId,
}

/// Where the binder a [`TypeHead::Binder`] names sits among `binders` (a
/// scope's [`binder_types`]): the one spelled with that head, which carries
/// the declaration owning the parameter as well as its name.
fn place_head(binders: &[TypeId], table: &TypeTable) -> impl Fn(&TypeHead) -> Option<u32> {
    let heads: Vec<TypeHead> = binders
        .iter()
        .map(|&binder| table.fq_type_name(binder).head().clone())
        .collect();
    move |head| position_among(&heads, |held| held == head)
}

/// The type of each of `ctx`'s binders, at its position.
fn binder_types(ctx: &scope::Scope) -> Vec<TypeId> {
    ctx.trait_ctx
        .binders()
        .into_iter()
        .map(|binder| binder.type_id)
        .collect()
}

fn position_among<B>(binders: &[B], is: impl Fn(&B) -> bool) -> Option<u32> {
    binders
        .iter()
        .position(is)
        .map(|i| u32::try_from(i).expect("fewer than 2^32 params"))
}

/// A type parameter at its declared position, where no scope places binders:
/// a declaration's members, or a type read with its parameters rigid. A family
/// parameter has no declared position.
fn by_position(binder: Binder) -> Option<u32> {
    match binder {
        Binder::Param(id) => Some(id.index),
        Binder::Family(_) => None,
    }
}

/// Where the binder a resolved type names sits among `binders` (a scope's
/// [`binder_types`]), by its identity: a parameter of the declaration that
/// binds it, or a family parameter, under whatever name either is written.
fn place_binder<'a>(
    binders: &'a [TypeId],
    table: &'a TypeTable,
) -> impl Fn(Binder) -> Option<u32> + 'a {
    move |binder| {
        position_among(binders, |&held| match binder {
            Binder::Param(id) => table.type_param_id(held) == Some(id),
            Binder::Family(id) => held == id,
        })
    }
}

/// The slot of `owner`'s own that a binder names.
fn slot_of(owner: DefId) -> impl Fn(Binder) -> Option<u32> {
    move |binder| match binder {
        Binder::Param(id) if id.owner == owner => Some(id.index),
        Binder::Param(_) | Binder::Family(_) => None,
    }
}

/// A body an answer owes, keyed as synthesis keys the request for it.
pub(super) struct OwedBody {
    pub(super) head: TypeHead,
    pub(super) module: ModuleSource,
    pub(super) trait_: DefId,
}

/// The candidates a selection leaves tied as value blankets.
fn tied_blankets(selection: Selection) -> Vec<usize> {
    match selection {
        Selection::AmbiguousBlankets(live) => live,
        Selection::None
        | Selection::One(_)
        | Selection::AmbiguousTraits(_)
        | Selection::Overloaded(_)
        | Selection::Duplicated(_) => Vec::new(),
        Selection::Undecided(_) => unreachable!("`rank` decides every candidate"),
    }
}

/// A `type_implements_trait` question as the solver reads it.
struct Question {
    env: Env,
    ty: SolverType,
    trait_: TraitDeclId,
    /// The arguments the asking bound writes for the trait's own parameters.
    args: WrittenArgs,
}
