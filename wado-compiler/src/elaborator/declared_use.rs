//! What a declaration bounds its type parameters by, read where a use fills
//! them.
//!
//! A bound is resolved once, in the frame of the declaration writing it
//! ([`TypeTable::declare_param`]). Every use reads that one answer by
//! substitution, so what inference draws from a bound and what a check holds
//! an argument to are one reading of it.

use std::rc::Rc;

use crate::ast::GenericParam;
use crate::compiler_host::CompilerHost;
use crate::defs::DefId;
use crate::hashmap::IndexSet;
use crate::tir::{ResolvedType, TraitRef, TypeArgMap, TypeId, TypeParamId};
use crate::type_table::{DeclaredAsk, DeclaredBound, DeclaredMember, TypeTable};

use super::Elaborator;
use super::infer_hole::{BoundRows, BoundSite, SlotBound};
use super::scope::ParamRef;
use super::sig::HeaderFill;
use super::tysys::TypeSystem;

/// What a use fills the parameters a declaration's bounds may name with.
pub(super) struct DeclUse<'a> {
    slots: TypeArgMap,
    /// The target of the block writing the bounds, and the newtype over it the
    /// use reaches the block through, which `Self` is there.
    inherited_by: Option<(TypeId, TypeId)>,
    rows: BoundRows<'a>,
}

/// The slots and rows a declared type is read at.
#[derive(Clone, Copy)]
struct Fill<'a> {
    slots: &'a TypeArgMap,
    rows: BoundRows<'a>,
}

impl Fill<'_> {
    /// `run`, a list of types a bound writes, at the use. `None` where the use
    /// fills no parameter one names, or leaves its rows out.
    fn run(self, table: &mut TypeTable, run: &[TypeId]) -> Option<Vec<TypeId>> {
        let run = self.rows.types_at(table, run)?;
        let filled = (run.iter())
            .all(|&ty| (table.type_params_in(ty).iter()).all(|id| self.slots.contains_key(id)));
        filled.then(|| table.substitute_type_run(&run, self.slots))
    }

    /// `ty`, what a bound pins an associated type to, at the use.
    fn pinned(self, table: &mut TypeTable, ty: TypeId) -> Option<TypeId> {
        // `[..M]` is whatever fills `M`, a variable or the tuple itself.
        if let Some(param) = table.pinned_param(ty) {
            return self.slots.get(&param).copied();
        }
        self.run(table, &[ty]).map(|run| run[0])
    }

    /// `bound` at the use, each member the use cannot read left out. `None`
    /// where it cannot read the trait.
    fn bound(self, table: &mut TypeTable, bound: &DeclaredBound) -> Option<DeclaredBound> {
        let args = self.run(table, &bound.trait_.args)?;
        let members = (bound.members.iter())
            .filter_map(|member| {
                let asks = match &member.asks {
                    &DeclaredAsk::Pin { ty, spreads_pack } => DeclaredAsk::Pin {
                        ty: self.pinned(table, ty)?,
                        spreads_pack,
                    },
                    DeclaredAsk::Bounds(bounds) => DeclaredAsk::Bounds(
                        (bounds.iter())
                            .filter_map(|bound| self.bound(table, bound))
                            .collect(),
                    ),
                };
                Some(DeclaredMember {
                    declaring: member.declaring,
                    name: member.name.clone(),
                    asks,
                })
            })
            .collect();
        Some(DeclaredBound {
            trait_: TraitRef::new(bound.trait_.decl, args),
            written: bound.written.clone(),
            members,
        })
    }
}

impl TypeSystem {
    /// Whether a pin answers with `answer`: one spreading a pack (`[..F]`)
    /// takes a tuple's elements, and anything else leaves the pack open, for
    /// the pin's check to refute.
    pub(super) fn pin_reads(&self, spreads_pack: bool, answer: TypeId) -> bool {
        !spreads_pack || self.type_table.borrow().is_tuple(answer)
    }

    /// What `param`'s declaration bounds it by where a use fills the
    /// parameters around it with `slots`. A bound naming one it leaves unfilled
    /// is left out: whatever fills that one asks it.
    pub(super) fn bounds_at_slots(
        &self,
        param: TypeParamId,
        slots: &TypeArgMap,
        rows: BoundRows<'_>,
    ) -> Vec<DeclaredBound> {
        let mut table = self.type_table.borrow_mut();
        let Some(declared) = table.param_declaration(param) else {
            return Vec::new();
        };
        let bounds = declared.bounds.clone();
        let fill = Fill { slots, rows };
        (bounds.iter())
            .filter_map(|bound| fill.bound(&mut table, bound))
            .collect()
    }

    /// The type each parameter of `space` is filled with, by its identity.
    fn slots_of(&self, space: &[(ParamRef, TypeId)]) -> TypeArgMap {
        let table = self.type_table.borrow();
        let mut slots = TypeArgMap::default();
        for (param, arg) in space {
            if let Some(id) = declared_id(&table, param)
                && !table.contains_unknown(*arg)
            {
                slots.entry(id).or_insert(*arg);
            }
        }
        slots
    }
}

fn declared_id(table: &TypeTable, param: &ParamRef) -> Option<TypeParamId> {
    table.declared_param_named(param.owner?, &param.name)
}

impl<H: CompilerHost> Elaborator<'_, H> {
    /// The use giving `params`, a declaration's own, `args` at `site`.
    pub(super) fn decl_use<'s>(
        &mut self,
        params: &[GenericParam],
        args: &[TypeId],
        site: BoundSite<'s>,
    ) -> DeclUse<'s> {
        let own = ParamRef::space(params, args, &self.tysys.resolutions);
        let mut slots = self.tysys.slots_of(&own);
        for (id, arg) in self.tysys.slots_of(site.impl_args) {
            slots.entry(id).or_insert(arg);
        }
        let mut decl_use = DeclUse {
            slots,
            inherited_by: None,
            rows: site.rows,
        };
        let Some(binding) = site.self_binding else {
            return decl_use;
        };
        // The bounds are a block's own, a method's it declares, or, on a method
        // it inherits, both the block's and the trait's.
        let blocks: IndexSet<DefId> = {
            let defs = self.tysys.resolutions.defs();
            (own.iter().filter_map(|(param, _)| param.owner))
                .flat_map(|owner| [Some(owner), defs.parent(owner)])
                .flatten()
                .collect()
        };
        for block in blocks {
            if let Some(frame) = self.trait_frame(block) {
                let mut table = self.tysys.type_table.borrow_mut();
                let given = (binding.declaring_trait == Some(block))
                    .then(|| binding.trait_args_in(&table))
                    .flatten()
                    .unwrap_or_default();
                for (id, arg) in table.frame_slots(&frame, binding.type_id, &given) {
                    decl_use.slots.entry(id).or_insert(arg);
                }
            } else if self.tysys.type_table.borrow().is_impl_block(block) {
                decl_use.inherited_by =
                    self.inherited_target(block, binding.type_id, &decl_use.slots);
            }
        }
        decl_use
    }

    /// The use settling an impl block's header to `fill`.
    pub(super) fn block_use<'s>(&self, fill: &'s HeaderFill) -> DeclUse<'s> {
        let slots = fill
            .slots()
            .iter()
            .map(|(&slot, &arg)| (slot, self.apply_infer_holes(arg)))
            .collect();
        DeclUse {
            slots,
            inherited_by: None,
            rows: BoundRows::All(fill.rows()),
        }
    }

    /// `block`'s target at `slots` with `receiver`, where that is a newtype
    /// inheriting what the block declares.
    fn inherited_target(
        &self,
        block: DefId,
        receiver: TypeId,
        slots: &TypeArgMap,
    ) -> Option<(TypeId, TypeId)> {
        let mut table = self.tysys.type_table.borrow_mut();
        if !matches!(table.get(receiver), ResolvedType::Newtype { .. }) {
            return None;
        }
        let whole = table.impl_target_whole(block);
        let target = Fill {
            slots,
            rows: BoundRows::AsWritten,
        }
        .run(&mut table, &[whole])?[0];
        (target != receiver).then_some((target, receiver))
    }

    /// Every supertrait clause `subject` owes for meeting `of`: those `of`
    /// lists, each followed by those its own trait lists in turn.
    pub(super) fn inherited_at(&mut self, of: &TraitRef, subject: TypeId) -> Vec<DeclaredBound> {
        let mut owed = Vec::new();
        self.collect_inherited(of, subject, &mut vec![of.decl], &mut owed);
        owed
    }

    fn collect_inherited(
        &mut self,
        of: &TraitRef,
        subject: TypeId,
        path: &mut Vec<DefId>,
        owed: &mut Vec<DeclaredBound>,
    ) {
        for clause in self.supertraits_at(of, subject) {
            let supertrait = clause.trait_.clone();
            // A trait reaching itself is reported at its declaration.
            if path.contains(&supertrait.decl) {
                continue;
            }
            owed.push(clause);
            path.push(supertrait.decl);
            self.collect_inherited(&supertrait, subject, path, owed);
            path.pop();
        }
    }

    /// The supertraits `of` lists, as `subject` owes them. None where an
    /// argument `of` leaves out has no default, which is reported where it is
    /// written.
    fn supertraits_at(&mut self, of: &TraitRef, subject: TypeId) -> Vec<DeclaredBound> {
        let args = self.trait_args_at(of.decl, subject, &of.args);
        let (Some(args), Some(frame)) = (args, self.trait_frame(of.decl)) else {
            return Vec::new();
        };
        let signatures = Rc::clone(&self.tysys.signatures);
        let sig = (signatures.trait_sig(of.decl)).expect("a trait with a frame has a signature");
        let clauses: Vec<DeclaredBound> = {
            let mut table = self.tysys.type_table.borrow_mut();
            let slots = &table.frame_slots(&frame, subject, &args);
            let rows = BoundRows::AsWritten;
            (sig.supertraits.iter())
                .filter_map(|clause| Fill { slots, rows }.bound(&mut table, clause))
                .collect()
        };
        (clauses.into_iter())
            .map(|clause| clause.map_types(&mut |ty| self.answer_frame_projections(ty)))
            .collect()
    }

    /// The bounds `param` declares, as `at` reads them. A projection one writes
    /// off a parameter of this frame is what the bounds in force say it is.
    pub(super) fn bounds_at_use(
        &mut self,
        param: &GenericParam,
        at: &DeclUse<'_>,
    ) -> Vec<DeclaredBound> {
        let Some(id) = self.declared_id_of(param) else {
            return Vec::new();
        };
        let bounds = self.tysys.bounds_at_slots(id, &at.slots, at.rows);
        (bounds.into_iter())
            .map(|bound| bound.map_types(&mut |ty| self.read_here(ty, at)))
            .collect()
    }

    /// The closure type bounding `param`, as `at` reads it.
    pub(super) fn fn_bound_at_use(
        &mut self,
        param: &GenericParam,
        at: &DeclUse<'_>,
    ) -> Option<TypeId> {
        let id = self.declared_id_of(param)?;
        let bound = {
            let mut table = self.tysys.type_table.borrow_mut();
            let bound = table.declared_fn_bound(id)?;
            let bound = at.rows.type_at(&mut table, bound)?;
            table.substitute_type_params(bound, &at.slots)
        };
        Some(self.read_here(bound, at))
    }

    pub(super) fn declared_id_of(&self, param: &GenericParam) -> Option<TypeParamId> {
        let param = ParamRef::declared(param, &self.tysys.resolutions);
        declared_id(&self.tysys.type_table.borrow(), &param)
    }

    fn read_here(&mut self, ty: TypeId, at: &DeclUse<'_>) -> TypeId {
        let ty = match at.inherited_by {
            Some((target, newtype)) => (self.tysys).substitute_newtype_in_type(ty, target, newtype),
            None => ty,
        };
        self.answer_frame_projections(ty)
    }
}

impl SlotBound {
    /// `bound` as a slot's variable carries it, its trait alone.
    pub(super) fn of(table: &TypeTable, bound: &DeclaredBound, param: &GenericParam) -> Self {
        Self {
            trait_: table.trait_ref_name(&bound.trait_),
            written: bound.written.clone(),
            each_element: param.is_pack,
        }
    }
}
