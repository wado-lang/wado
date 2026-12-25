//! Trait resolution as functions of a self-contained [`Program`], which
//! `elaborator::solver_bridge` lowers the compiler's tables into.

mod candidates;
mod coherence;
mod derive;
mod holds;
mod open;
mod program;
mod rank;
#[cfg(test)]
mod testing;

pub use candidates::{
    Candidates, answering_link, bound_candidates, bound_candidates_at_any_args, candidates,
    cmp_giving_eq, instance_candidates,
};
pub use coherence::{CoherenceError, mark_rejected};
pub use derive::{derive, derive_alongside, pair_comparisons, sourced, written_over};
pub use holds::{
    Asking, Holds, ImplBinding, MemberRead, Verdict, args_at_members, comparison_row, holds,
    holds_with_args, impl_binding, member, members_refuted, names_unanswered, newtype_base, owed,
    same_type, written_comparison,
};
pub use program::{
<<<<<<< HEAD
    ArgDefault, AssocEquality, AssocId, CLAUSE_SELF, Declaration, DerivationRequest, Env, Fact,
    ImplDef, ImplId, ImplOrigin, MethodId, ModuleId, ModuleScope, ParamArgs, ParamBound, ParamDef,
    Pin, Program, RefRule, Said, SolverType, Source, TraitDeclId, TraitDef, TypeDeclId, TypeDef,
    Var, WrittenArgs, args_per_param, param_runs,
||||||| bacc2deddb0
    ArgDefault, AssocEquality, AssocId, CLAUSE_SELF, Declaration, DerivationRequest, Env, Fact,
    FnBound, ImplDef, ImplId, ImplOrigin, MethodId, ModuleId, ModuleScope, ParamArgs, ParamBound,
    ParamDef, Pin, Program, RefRule, Said, SolverType, Source, TraitDeclId, TraitDef, TypeDeclId,
    TypeDef, Var, WrittenArgs, args_per_param, param_runs,
=======
    ArgDefault, Asked, AssocId, CLAUSE_SELF, Declaration, DerivationRequest, Env, Fact, FnBound,
    ImplDef, ImplId, ImplOrigin, MemberBound, MethodId, ModuleId, ModuleScope, ParamArgs,
    ParamBound, ParamDef, Program, RefRule, Said, SolverType, Source, TraitDeclId, TraitDef,
    TypeDeclId, TypeDef, Var, WrittenArgs, args_per_param, param_runs,
>>>>>>> origin/main
};
pub use rank::{Candidate, Generality, Selection, rank, rank_open};
