//! What a solver test states a program with.

use super::holds::{self, Holds};
use super::program::{
    Env, Fact, ImplDef, ImplOrigin, ParamBound, ParamDef, Program, SolverType, TraitDeclId,
    TraitDef, TypeDeclId, WrittenArgs,
};

/// [`holds::holds`] of a question holding no inference variable.
pub(super) fn holds(
    program: &Program,
    env: &Env,
    ty: &SolverType,
    trait_: TraitDeclId,
) -> Option<Holds> {
    holds::holds(program, env, ty, trait_).settled()
}

/// [`holds::holds_with_args`] of a question holding no inference variable.
pub(super) fn holds_with_args(
    program: &Program,
    env: &Env,
    ty: &SolverType,
    trait_: TraitDeclId,
    args: &[SolverType],
) -> Option<Holds> {
    holds::holds_with_args(program, env, ty, trait_, &args.to_vec().into()).settled()
}

pub(super) fn decl(id: TypeDeclId) -> SolverType {
    SolverType::Decl(id, vec![].into())
}

pub(super) fn ref_to(inner: SolverType) -> SolverType {
    SolverType::Ref {
        is_mut: false,
        inner: Box::new(inner),
    }
}

pub(super) fn concrete(trait_: TraitDeclId, target: SolverType) -> ImplDef {
    ImplDef {
        trait_: Some(trait_),
        trait_args: WrittenArgs::default(),
        target,
        params: vec![],
        origin: ImplOrigin::Written,
    }
}

/// `def` with `count` unbounded type parameters, so its target may mention
/// them: the `impl<T> Tag for Box<T>` written for a head.
pub(super) fn generic(count: usize, def: ImplDef) -> ImplDef {
    ImplDef {
        params: vec![ParamDef::default(); count],
        ..def
    }
}

/// `impl<T: bounds> trait_ for target`, where `target` mentions `T` as
/// parameter 0.
pub(super) fn bounded(
    trait_: TraitDeclId,
    target: SolverType,
    bounds: Vec<TraitDeclId>,
) -> ImplDef {
    ImplDef {
        params: vec![ParamDef::bounded(bounds)],
        ..concrete(trait_, target)
    }
}

#[derive(Default)]
pub(super) struct Builder {
    program: Program,
}

impl Builder {
    pub(super) fn impl_(mut self, def: ImplDef) -> Self {
        self.program.push_impl(def);
        self
    }

    pub(super) fn concrete(self, trait_: TraitDeclId, target: SolverType) -> Self {
        self.impl_(concrete(trait_, target))
    }

    pub(super) fn bounded(
        self,
        trait_: TraitDeclId,
        target: SolverType,
        bounds: Vec<TraitDeclId>,
    ) -> Self {
        self.impl_(bounded(trait_, target, bounds))
    }

    pub(super) fn fact(mut self, head: TypeDeclId, trait_: TraitDeclId, fact: Fact) -> Self {
        self.program.facts.insert((head, trait_), fact);
        self
    }

    pub(super) fn supertrait(self, sub: TraitDeclId, super_: TraitDeclId) -> Self {
        self.supertrait_args(sub, ParamBound::bare(super_))
    }

    /// [`Self::supertrait`] where the clause writes the supertrait's own
    /// arguments (`trait Gauge: Measure<String>`).
    pub(super) fn supertrait_args(mut self, sub: TraitDeclId, super_: ParamBound) -> Self {
        self.program.traits.insert(
            sub,
            TraitDef {
                supertraits: vec![super_],
                ..TraitDef::default()
            },
        );
        self
    }

    pub(super) fn build(self) -> Program {
        self.program
    }
}
