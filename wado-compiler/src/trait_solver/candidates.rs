//! Which impls could answer `recv.m(args)`, and at what depth
//! (`docs/wep-2026-09-01-trait-resolution.md`, "The candidates"). What picks
//! between them is [`rank`](super::rank).

use super::holds::{
    AppliedArgs, Asking, Verdict, answers_args, answers_named_args, comparison_row, impl_applies,
    newtype_base, peels_to_never, settles_nothing, withheld_at, written_only_at,
};
use super::program::{
    Env, ImplDef, ImplId, ImplOrigin, MethodId, ModuleId, ParamArgs, Program, SolverType,
    TraitDeclId, WrittenArgs,
};
use super::rank::{Candidate, Generality};

/// The candidates at one call site, and what the diagnostic needs where there
/// are none.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Candidates {
    /// What [`rank`](super::rank::rank) orders: the impls of a trait the call
    /// site can name.
    pub in_scope: Vec<Candidate>,
    /// The candidates that would have answered had the call site imported
    /// their traits, kept only where `in_scope` came out empty. The caller
    /// names their traits in the "not imported here" message.
    pub out_of_scope: Vec<Candidate>,
}

/// Whose impls a call may be answered by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CallScope {
    /// Those of every trait in scope in the calling module.
    Module(ModuleId),
    /// Those of the one trait the call names, or that its syntax stands for,
    /// which needs no import.
    Trait(TraitDeclId),
}

/// Every impl that could answer a call of `method` on `receiver` within
/// `scope`, a trait-qualified call naming the trait's arguments `asked`, `None`
/// at one it leaves open.
#[must_use]
pub fn candidates(
    program: &Program,
    env: &Env,
    receiver: &SolverType,
    method: MethodId,
    scope: CallScope,
    asked: &ParamArgs,
) -> Candidates {
    let in_scope: &[TraitDeclId] = match &scope {
        CallScope::Module(module) => program
            .scopes
            .get(module)
            .map_or(&[], |module| &module.traits_in_scope),
        CallScope::Trait(trait_) => std::slice::from_ref(trait_),
    };
    // Another trait is no import to suggest to a call that names its own.
    let may_answer = |trait_: TraitDeclId| match scope {
        CallScope::Module(_) => true,
        CallScope::Trait(named) => named == trait_,
    };
    let decl = |trait_: TraitDeclId| program.traits.get(&trait_);
    let answered = collect(program, env, receiver, in_scope, asked, |trait_, own| {
        may_answer(trait_)
            && (decl(trait_).is_some_and(|d| d.methods.contains(&method)) || own.contains(&method))
    });
    if !answered.in_scope.is_empty() {
        return answered;
    }
    // A method the call site cannot name answers nothing, so an imported
    // reservation speaks before the "not imported" hint does.
    let reserved = collect(program, env, receiver, in_scope, asked, |trait_, _| {
        may_answer(trait_) && decl(trait_).is_some_and(|d| d.reserved.contains(&method))
    });
    if !reserved.in_scope.is_empty() || answered.out_of_scope.is_empty() {
        return reserved;
    }
    answered
}

/// The link of `receiver`'s chain that `candidates` answer at, the nearest any
/// of them sits on, which is where rank 1 stops, and the indices of those
/// sitting there. `None` where there are none.
#[must_use]
pub fn answering_link(
    program: &Program,
    env: &Env,
    receiver: &SolverType,
    candidates: &[Candidate],
) -> Option<(u32, Vec<usize>)> {
    let levels = linked_chain(program, env, receiver);
    let link_of = |c: &Candidate| levels[c.depth as usize].1;
    let link = candidates.iter().map(link_of).min()?;
    let at = (0..candidates.len())
        .filter(|&i| link_of(&candidates[i]) == link)
        .collect();
    Some((link, at))
}

/// The impls of `trait_` that could answer a bound on `ty` writing `args`, for
/// [`rank`](super::rank) to order as it orders a call's. A bound needs no import.
#[must_use]
pub fn bound_candidates(
    program: &Program,
    env: &Env,
    ty: &SolverType,
    trait_: TraitDeclId,
    args: &WrittenArgs,
) -> Vec<Candidate> {
    let levels = chain(program, env, ty);
    let asked = program.per_param(Some(trait_), args);
    collect(program, env, ty, &[trait_], &asked, |t, _| t == trait_)
        .in_scope
        .into_iter()
        .filter(|c| {
            let level = &levels[c.depth as usize];
            answers_args(
                program,
                &program.impls()[&c.impl_],
                level,
                Some(ty),
                &c.trait_args,
                args,
            )
            .settled()
            .is_some()
        })
        .collect()
}

/// The impls of `trait_` that could answer a bound on `ty` at any arguments,
/// for [`rank`](super::rank) to order: more than one argument list among them
/// is an overload set.
#[must_use]
pub fn bound_candidates_at_any_args(
    program: &Program,
    env: &Env,
    ty: &SolverType,
    trait_: TraitDeclId,
) -> Vec<Candidate> {
    collect(
        program,
        env,
        ty,
        &[trait_],
        &ParamArgs::default(),
        |t, _| t == trait_,
    )
    .in_scope
}

/// The impls of `trait_` that could answer on `ty` for an instance of a generic
/// body, a call there naming `args`, for [`rank`](super::rank) to order. A
/// parameter in `args` is a binder the call's own frame leaves open. An
/// instance needs no import.
#[must_use]
pub fn instance_candidates(
    program: &Program,
    ty: &SolverType,
    trait_: TraitDeclId,
    args: &WrittenArgs,
) -> Vec<Candidate> {
    let env = Env::default();
    let levels = chain(program, &env, ty);
    // A binder the call leaves open fits any type, so it determines nothing.
    let asked = program
        .args_at(trait_, args, ty)
        .leaving(|arg| arg.bounded_at().is_some());
    collect(program, &env, ty, &[trait_], &asked, |t, _| t == trait_)
        .in_scope
        .into_iter()
        .filter(|c| {
            answers_named_args(
                program,
                &program.impls()[&c.impl_],
                &levels[c.depth as usize],
                ty,
                &c.trait_args,
                args,
            )
        })
        .collect()
}

/// The written `Ord` impl whose `cmp` the `==` that `c` answers on `receiver`
/// calls: a paired impl's, or an `Eq` marker's at a written `Ord`'s target.
/// `receiver` is an instance, which names no parameter.
#[must_use]
pub fn cmp_giving_eq(program: &Program, receiver: &SolverType, c: &Candidate) -> Option<ImplId> {
    let (eq, ord) = program.comparisons?;
    if c.trait_ != eq || program.impls()[&c.impl_].origin == ImplOrigin::Written {
        return None;
    }
    let env = Env::default();
    let level = &chain(program, &env, receiver)[c.depth as usize];
    match comparison_row(program, Asking::first(&env), level)? {
        (row, written) if row == ord => Some(written),
        _ => None,
    }
}

/// The impls whose trait or own body `declares` the method, asked at what
/// `asked` writes for each of the trait's parameters.
fn collect(
    program: &Program,
    env: &Env,
    receiver: &SolverType,
    in_scope: &[TraitDeclId],
    asked: &ParamArgs,
    declares: impl Fn(TraitDeclId, &[MethodId]) -> bool,
) -> Candidates {
    let mut found = Candidates::default();
    // What a level withholds, no impl on it answers and no level below it
    // lends; what it may withhold, at some instances of the receiver's
    // variables, no impl answers at every instance.
    let mut withheld: Vec<TraitDeclId> = Vec::new();
    let mut maybe_withheld: Vec<TraitDeclId> = Vec::new();
    let withhold = |verdict: Verdict<TraitDeclId>,
                    unknown: Option<TraitDeclId>,
                    withheld: &mut Vec<TraitDeclId>,
                    maybe_withheld: &mut Vec<TraitDeclId>| match verdict {
        Verdict::Holds(trait_) => withheld.push(trait_),
        Verdict::Unknown => maybe_withheld.extend(unknown),
        Verdict::Fails => {}
    };
    let own_levels = own_levels(receiver);
    // Each is a question of its own: one that ran too deep refutes no other.
    let asking = || Asking::first(env);
    for (depth, ty) in chain(program, env, receiver).iter().enumerate() {
        // `!` holds every trait with no impl answering, so not even a blanket
        // does (spec-types.md § Trait Bounds on `!`).
        if peels_to_never(program, asking(), ty) {
            break;
        }
        let depth = u32::try_from(depth).expect("a chain shorter than 2^32");
        withhold(
            withheld_at(program, asking(), ty),
            program.comparisons.map(|(_, ord)| ord),
            &mut withheld,
            &mut maybe_withheld,
        );
        for (impl_, def) in program.trait_impls_for(ty) {
            let Some(trait_) = def.trait_ else {
                continue;
            };
            if depth >= own_levels && program.not_inherited.contains(&impl_) {
                continue;
            }
            let own = program
                .impl_methods
                .get(&impl_)
                .map_or(&[][..], Vec::as_slice);
            if withheld.contains(&trait_) || !declares(trait_, own) {
                continue;
            }
            let (AppliedArgs { trait_args, open }, applies_everywhere) =
                match impl_applies(program, env, impl_, def, ty, asked) {
                    Verdict::Holds(applied) => (applied, true),
                    // Not yet known, the impl reports its arguments as it
                    // wrote them, so any parameter there is its own.
                    Verdict::Unknown => {
                        let applied = AppliedArgs {
                            open: def
                                .trait_args
                                .iter()
                                .any(|arg| arg.is_open() || arg.contents().param),
                            trait_args: def.trait_args.clone(),
                        };
                        (applied, false)
                    }
                    Verdict::Fails => continue,
                };
            let rank_args = program.effective_args(trait_, &trait_args, ty);
            let Precedence {
                is_variadic,
                generality,
                opens_trait_args,
            } = precedence(def);
            let candidate = Candidate {
                impl_,
                trait_,
                trait_args,
                open_args: open,
                rank_args,
                depth,
                generality,
                opens_trait_args,
                is_variadic,
                known: applies_everywhere && !maybe_withheld.contains(&trait_),
                settles_nothing: applies_everywhere || settles_nothing(program, asking(), def, ty),
            };
            if in_scope.contains(&trait_) {
                found.in_scope.push(candidate);
            } else if !found.out_of_scope.iter().any(|c| c.impl_ == impl_) {
                found.out_of_scope.push(candidate);
            }
        }
        withhold(
            written_only_at(program, asking(), ty),
            program.hash,
            &mut withheld,
            &mut maybe_withheld,
        );
    }
    // A marker asks for a body, which any other impl answering at its level
    // at every instance already gives: beside one it is a no-op.
    let answered_besides = |c: &Candidate, all: &[Candidate]| {
        all.iter().any(|o| {
            o.known && o.trait_ == c.trait_ && o.depth == c.depth && !is_marker(program, o)
        })
    };
    for list in [&mut found.in_scope, &mut found.out_of_scope] {
        let all = list.clone();
        list.retain(|c| !is_marker(program, c) || !answered_besides(c, &all));
    }
    if !found.in_scope.is_empty() {
        found.out_of_scope.clear();
    }
    found
}

fn is_marker(program: &Program, c: &Candidate) -> bool {
    program.impls()[&c.impl_].origin == ImplOrigin::Marker
}

/// How many of [`chain`]'s levels are the receiver's own, before any newtype
/// base: `&W` and `W` under a reference, else the receiver alone.
fn own_levels(receiver: &SolverType) -> u32 {
    if matches!(receiver, SolverType::Ref { .. }) {
        2
    } else {
        1
    }
}

/// The levels of the receiver, nearest first. The index of a type here is the
/// depth rank 1 reads.
///
/// A newtype is a type distinct from its base, so the walk finishes with the
/// newtype before it reaches the base at all: under a reference, `&W` and `W`
/// both come before `&Inner`. Within one level a reference precedes its
/// pointee, which is what ranks a `&T` impl ahead of the pointee's.
///
/// A newtype over a reference (`type W = &mut T`) is called as that reference
/// is, so the walk goes on from `&mut T` to `T`. Any other reference ends it:
/// the receiver's own is the caller's to peel, in a pass of its own.
fn chain(program: &Program, env: &Env, receiver: &SolverType) -> Vec<SolverType> {
    linked_chain(program, env, receiver)
        .into_iter()
        .map(|(ty, _)| ty)
        .collect()
}

/// [`chain`]'s levels, each with its link: the newtype of the receiver's chain
/// it belongs to, counted from the receiver's own as 0. A reference shares its
/// pointee's link, and so does the pointee a newtype over a reference reaches,
/// so a link is everything one newtype declaration's inherent impls answer
/// beside.
fn linked_chain(program: &Program, env: &Env, receiver: &SolverType) -> Vec<(SolverType, u32)> {
    let (through_ref, mut level) = match receiver {
        SolverType::Ref { is_mut, inner } => (Some(*is_mut), Some((**inner).clone())),
        SolverType::Decl(..)
        | SolverType::Param(_)
        | SolverType::Pack(_)
        | SolverType::Element(..)
        | SolverType::MappedPack(..)
        | SolverType::Tuple(_)
        | SolverType::Projection { .. }
        | SolverType::OpenRow(_)
        | SolverType::Var(_) => (None, Some(receiver.clone())),
    };
    let mut chain: Vec<(SolverType, u32)> = Vec::new();
    let mut wrapped = false;
    let mut link = 0;
    let mut asking = Asking::first(env);
    while let Some(ty) = level {
        // A newtype cycle is rejected where it is declared; refusing to walk one
        // twice keeps a malformed program from hanging the query.
        if chain.iter().any(|(seen, _)| *seen == ty) {
            break;
        }
        let base = newtype_base(program, asking.clone(), &ty);
        asking = asking.under();
        level = match (&base, &ty) {
            (Some(base), _) => Some(base.clone()),
            (None, SolverType::Ref { inner, .. }) if wrapped => Some((**inner).clone()),
            (None, _) => None,
        };
        wrapped = base.is_some();
        if let Some(is_mut) = through_ref {
            chain.push((
                SolverType::Ref {
                    is_mut,
                    inner: Box::new(ty.clone()),
                },
                link,
            ));
        }
        chain.push((ty, link));
        if wrapped {
            link += 1;
        }
    }
    chain
}

/// What `rank` reads off an impl's own declaration, in the order it reads
/// them: of two impls of one trait for one type, the lesser is preferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Precedence {
    is_variadic: bool,
    generality: Generality,
    opens_trait_args: bool,
}

pub(super) fn precedence(def: &ImplDef) -> Precedence {
    Precedence {
        is_variadic: is_variadic(&def.target),
        generality: generality(&def.target),
        opens_trait_args: def
            .trait_args
            .iter()
            .any(|arg| arg.mentions(&|p| !def.target.binds(&|q| q.bounded_at() == p.bounded_at()))),
    }
}

/// How much of the general case a target covers: rank 2's question, read off
/// the target alone.
fn generality(target: &SolverType) -> Generality {
    match target {
        SolverType::Param(_) | SolverType::Pack(_) => Generality::Any,
        SolverType::Decl(..)
        | SolverType::Element(..)
        | SolverType::MappedPack(..)
        | SolverType::Ref { .. }
        | SolverType::Tuple(_)
        | SolverType::Projection { .. }
        | SolverType::OpenRow(_) => {
            if target.contents().param {
                Generality::Head
            } else {
                Generality::Exact
            }
        }
        SolverType::Var(_) => unreachable!("an impl target holds no inference variable"),
    }
}

/// Whether the target is the bare `[..T]` a variadic impl is written for.
fn is_variadic(target: &SolverType) -> bool {
    matches!(target, SolverType::Tuple(elems) if matches!(**elems, [SolverType::Pack(_)]))
}

#[cfg(test)]
mod tests {
    use super::super::program::{
        ArgDefault, Asked, AssocId, ImplDef, ImplId, ImplOrigin, ModuleScope, ParamBound, ParamDef,
        TypeDeclId, TypeDef,
    };
    use super::super::rank::{Selection, rank};
    use super::super::testing::{Builder, concrete, decl, generic, ref_to};
    use super::*;

    const M: MethodId = MethodId(0);
    const OTHER_M: MethodId = MethodId(1);
    const TR: TraitDeclId = TraitDeclId(0);
    const OTHER: TraitDeclId = TraitDeclId(1);
    const LIMIT: TraitDeclId = TraitDeclId(2);
    const POINT: TypeDeclId = TypeDeclId(0);
    const WRAPPER: TypeDeclId = TypeDeclId(1);
    const BOX: TypeDeclId = TypeDeclId(2);
    const I32: TypeDeclId = TypeDeclId(3);
    const HERE: ModuleId = ModuleId(0);
    const ELSEWHERE: ModuleId = ModuleId(1);

    /// A program where `TR` and `OTHER` declare `M`, `LIMIT` declares nothing
    /// and only bounds a blanket, and all three are in scope in `HERE`. A test
    /// then states only what it is about.
    fn program(build: Builder) -> Program {
        let mut program = build.build();
        for trait_ in [TR, OTHER] {
            program.traits.entry(trait_).or_default().methods = vec![M];
        }
        program.traits.entry(LIMIT).or_default();
        program.scopes.insert(
            HERE,
            ModuleScope {
                traits_in_scope: vec![TR, OTHER, LIMIT],
            },
        );
        program
    }

    fn ask(program: &Program, receiver: &SolverType) -> Candidates {
        candidates(
            program,
            &Env::default(),
            receiver,
            M,
            CallScope::Module(HERE),
            &ParamArgs::default(),
        )
    }

    /// The traits the out-of-scope candidates would have answered through.
    fn out_of_scope(found: &Candidates) -> Vec<TraitDeclId> {
        found.out_of_scope.iter().map(|c| c.trait_).collect()
    }

    /// The winner's impl, so a test states the answer rather than an index.
    fn selected(found: &Candidates) -> Option<ImplId> {
        match rank(&found.in_scope) {
            Selection::One(index) => Some(found.in_scope[index].impl_),
            Selection::None
            | Selection::AmbiguousTraits(_)
            | Selection::AmbiguousBlankets(_)
            | Selection::Overloaded(_)
            | Selection::Duplicated(_)
            | Selection::Undecided(_) => None,
        }
    }

    #[test]
    fn nothing_is_a_candidate_in_an_empty_program() {
        assert_eq!(
            ask(&program(Builder::default()), &decl(POINT)),
            Candidates::default()
        );
    }

    #[test]
    fn an_impl_written_for_the_receiver_is_a_candidate() {
        let p = program(Builder::default().concrete(TR, decl(POINT)));
        let found = ask(&p, &decl(POINT));
        assert_eq!(selected(&found), Some(ImplId(0)));
        assert_eq!(found.in_scope[0].generality, Generality::Exact);
        assert_eq!(found.in_scope[0].depth, 0);
    }

    #[test]
    fn an_impl_for_another_type_is_not_a_candidate() {
        let p = program(Builder::default().concrete(TR, decl(POINT)));
        assert_eq!(ask(&p, &decl(BOX)), Candidates::default());
    }

    /// The method name is what a call site matches on, so a trait declaring
    /// another name contributes nothing however well its impl matches.
    #[test]
    fn a_trait_that_declares_another_method_contributes_nothing() {
        let mut p = program(Builder::default().concrete(TR, decl(POINT)));
        p.traits.entry(TR).or_default().methods = vec![OTHER_M];
        assert_eq!(ask(&p, &decl(POINT)), Candidates::default());
    }

    /// A method the impl block declares beyond its trait's is a candidate
    /// through that impl alone: another impl of the trait never answers for it.
    #[test]
    fn an_impl_only_method_is_a_candidate_through_its_impl_alone() {
        let mut p = program(
            Builder::default()
                .concrete(TR, decl(POINT))
                .concrete(TR, decl(BOX)),
        );
        p.traits.entry(TR).or_default().methods = vec![OTHER_M];
        p.impl_methods.insert(ImplId(0), vec![M]);
        assert_eq!(selected(&ask(&p, &decl(POINT))), Some(ImplId(0)));
        assert_eq!(ask(&p, &decl(BOX)), Candidates::default());
    }

    /// A value blanket is a candidate for every receiver its bound holds of,
    /// and rank 2 places it under an impl written for the receiver.
    #[test]
    fn a_value_blanket_is_a_candidate_where_its_bound_holds() {
        let p = program(Builder::default().concrete(LIMIT, decl(POINT)).bounded(
            TR,
            SolverType::Param(0),
            vec![LIMIT],
        ));
        let found = ask(&p, &decl(POINT));
        assert_eq!(selected(&found), Some(ImplId(1)));
        assert_eq!(found.in_scope[0].generality, Generality::Any);
    }

    #[test]
    fn a_value_blanket_whose_bound_fails_is_no_candidate() {
        let p = program(Builder::default().bounded(TR, SolverType::Param(0), vec![LIMIT]));
        assert_eq!(ask(&p, &decl(POINT)), Candidates::default());
    }

    /// The WEP's third list. A reference blanket answers a reference receiver,
    /// which no dispatch path reached before.
    #[test]
    fn a_reference_blanket_is_a_candidate_for_a_reference_receiver() {
        let p = program(Builder::default().concrete(LIMIT, decl(POINT)).bounded(
            TR,
            ref_to(SolverType::Param(0)),
            vec![LIMIT],
        ));
        let found = ask(&p, &ref_to(decl(POINT)));
        assert_eq!(selected(&found), Some(ImplId(1)));
        assert_eq!(found.in_scope[0].depth, 0);
        assert_eq!(found.in_scope[0].generality, Generality::Head);
    }

    /// It ranks below a concrete `&T` impl.
    #[test]
    fn a_concrete_reference_impl_beats_a_reference_blanket() {
        let p = program(
            Builder::default()
                .concrete(LIMIT, decl(POINT))
                .bounded(TR, ref_to(SolverType::Param(0)), vec![LIMIT])
                .concrete(TR, ref_to(decl(POINT))),
        );
        assert_eq!(selected(&ask(&p, &ref_to(decl(POINT)))), Some(ImplId(2)));
    }

    /// A newtype is always preferred to its base, so a reference to one visits
    /// `&W` and `W` before it reaches the base at all. Only then does the base's
    /// own reference impl answer — which is how `for let b of &bag` over a
    /// newtype of `List<u8>` reaches `impl<T> IntoIterator for &List<T>`
    /// (`newtype_for_of_iteration.wado`).
    #[test]
    fn a_reference_to_a_newtype_finishes_the_newtype_before_the_base() {
        let mut p = program(
            Builder::default()
                .concrete(TR, ref_to(decl(POINT)))
                .concrete(TR, decl(WRAPPER)),
        );
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(decl(POINT)),
            },
        );
        let found = ask(&p, &ref_to(decl(WRAPPER)));
        // &Wrapper, Wrapper, &Point, Point — the newtype's own impl at 1, the
        // base's reference impl at 2.
        assert_eq!(found.in_scope[0].depth, 1);
        assert_eq!(found.in_scope[1].depth, 2);
        assert_eq!(selected(&found), Some(ImplId(1)));
    }

    /// And above any impl on the base type, which sits one level down.
    #[test]
    fn a_reference_blanket_beats_an_impl_on_the_pointee() {
        let p = program(
            Builder::default()
                .concrete(LIMIT, decl(POINT))
                .bounded(TR, ref_to(SolverType::Param(0)), vec![LIMIT])
                .concrete(TR, decl(POINT)),
        );
        let found = ask(&p, &ref_to(decl(POINT)));
        assert_eq!(found.in_scope[1].depth, 1);
        assert_eq!(selected(&found), Some(ImplId(1)));
    }

    /// Rank 1's question. A newtype's own impl sits at 0 and its base's at 1,
    /// so the newtype answers whatever the base carries.
    #[test]
    fn a_newtype_own_impl_outranks_its_base_s() {
        let mut p = program(
            Builder::default()
                .concrete(TR, decl(POINT))
                .concrete(TR, decl(WRAPPER)),
        );
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(decl(POINT)),
            },
        );
        let found = ask(&p, &decl(WRAPPER));
        assert_eq!(selected(&found), Some(ImplId(1)));
        assert_eq!(found.in_scope[0].depth, 0);
        assert_eq!(found.in_scope[1].depth, 1);
    }

    /// `type Wrapper = Point` and `impl Tr for Point`, where `Tr<R = Self>`: a
    /// bound writing `Tr<Wrapper>` takes the impl the newtype inherits, as a
    /// bare `Tr` does, since the impl's `Self` default reads as `Wrapper`.
    #[test]
    fn a_bound_writing_the_newtype_keeps_the_impl_it_inherits() {
        let mut p = program(Builder::default().concrete(TR, decl(POINT)));
        p.traits.entry(TR).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(decl(POINT)),
            },
        );
        let found = bound_candidates(
            &p,
            &Env::default(),
            &decl(WRAPPER),
            TR,
            &vec![decl(WRAPPER)].into(),
        );
        assert_eq!(found.len(), 1);
    }

    /// `type Wrapper = &Point`: a call through the newtype is the reference's,
    /// so `Point`'s impl answers it, as it answers a call on `&Point`.
    #[test]
    fn a_newtype_over_a_reference_reaches_the_pointee_s_impl() {
        let mut p = program(Builder::default().concrete(TR, decl(POINT)));
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(ref_to(decl(POINT))),
            },
        );
        let found = ask(&p, &decl(WRAPPER));
        assert_eq!(selected(&found), Some(ImplId(0)));
        assert_eq!(found.in_scope[0].depth, 2);
    }

    /// The order down a newtype over a reference: the newtype's own impl, then
    /// the reference's, then the pointee's.
    #[test]
    fn a_newtype_over_a_reference_ranks_its_own_then_the_reference_s_impl() {
        let build = |impls: &[SolverType]| {
            let mut p = program(impls.iter().fold(Builder::default(), |b, target| {
                b.concrete(TR, target.clone())
            }));
            p.types.insert(
                WRAPPER,
                TypeDef {
                    newtype_base: Some(ref_to(decl(POINT))),
                },
            );
            p
        };
        let all = build(&[decl(POINT), ref_to(decl(POINT)), decl(WRAPPER)]);
        assert_eq!(selected(&ask(&all, &decl(WRAPPER))), Some(ImplId(2)));
        let below = build(&[decl(POINT), ref_to(decl(POINT))]);
        assert_eq!(selected(&ask(&below, &decl(WRAPPER))), Some(ImplId(1)));
    }

    /// Only a reference a newtype wraps leads on to its pointee: in `&&Point`
    /// the inner `&` is a plain one, so `Point`'s impl stays out of reach.
    #[test]
    fn a_plain_reference_is_not_walked_to_its_pointee() {
        let p = program(Builder::default().concrete(TR, decl(POINT)));
        let found = ask(&p, &ref_to(ref_to(decl(POINT))));
        assert_eq!(found, Candidates::default());
    }

    /// A trait the newtype withholds, by writing the other comparison trait
    /// alone, offers no candidate from below it.
    #[test]
    fn a_withheld_trait_offers_nothing_from_the_base() {
        let mut p = program(Builder::default().concrete(TR, decl(POINT)));
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(decl(POINT)),
            },
        );
        p.comparisons = Some((OTHER, TR));
        p.push_impl(concrete(OTHER, decl(WRAPPER)));
        assert!(
            ask(&p, &decl(WRAPPER))
                .in_scope
                .iter()
                .all(|c| c.trait_ != TR)
        );
        assert_eq!(selected(&ask(&p, &decl(POINT))), Some(ImplId(0)));
    }

    /// The gap the WEP records closed: depth is read off an impl's target too,
    /// so a blanket holding at the newtype outranks a concrete impl on the base
    /// rather than losing to it.
    #[test]
    fn a_blanket_at_the_newtype_outranks_a_concrete_impl_on_the_base() {
        let mut p = program(
            Builder::default()
                .concrete(LIMIT, decl(WRAPPER))
                .bounded(TR, SolverType::Param(0), vec![LIMIT])
                .concrete(TR, decl(POINT)),
        );
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(decl(POINT)),
            },
        );
        assert_eq!(selected(&ask(&p, &decl(WRAPPER))), Some(ImplId(1)));
    }

    /// The other half of rank 1: a blanket sits at the level its bound holds
    /// at. A newtype inherits its base's impls, so the bound would answer at the
    /// newtype too if the walk let it — and then two blankets, one keyed on the
    /// newtype and one on the base, would tie at depth 0 and report. Selection
    /// asks about each level at the type itself, so this one lands at the base.
    #[test]
    fn a_blanket_keyed_on_a_bound_only_the_base_carries_sits_at_the_base() {
        let mut p = program(Builder::default().concrete(LIMIT, decl(POINT)).bounded(
            TR,
            SolverType::Param(0),
            vec![LIMIT],
        ));
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(decl(POINT)),
            },
        );
        let found = ask(&p, &decl(WRAPPER));
        assert_eq!(found.in_scope.len(), 1);
        assert_eq!(found.in_scope[0].depth, 1);
        assert_eq!(selected(&found), Some(ImplId(1)));
    }

    /// `spec-traits.md`'s "Specific Impls Win", assembled end to end.
    #[test]
    fn an_impl_for_one_instantiation_outranks_the_head_impl() {
        let p = program(
            Builder::default()
                .impl_(generic(
                    1,
                    concrete(TR, SolverType::Decl(BOX, vec![SolverType::Param(0)].into())),
                ))
                .concrete(TR, SolverType::Decl(BOX, vec![decl(I32)].into())),
        );
        let found = ask(&p, &SolverType::Decl(BOX, vec![decl(I32)].into()));
        assert_eq!(found.in_scope[0].generality, Generality::Head);
        assert_eq!(selected(&found), Some(ImplId(1)));
    }

    #[test]
    fn the_head_impl_answers_every_other_instantiation() {
        let p = program(
            Builder::default()
                .impl_(generic(
                    1,
                    concrete(TR, SolverType::Decl(BOX, vec![SolverType::Param(0)].into())),
                ))
                .concrete(TR, SolverType::Decl(BOX, vec![decl(I32)].into())),
        );
        assert_eq!(
            selected(&ask(&p, &SolverType::Decl(BOX, vec![decl(POINT)].into()))),
            Some(ImplId(0))
        );
    }

    /// Assembled end to end: an impl written for the receiver's head, beside a
    /// value blanket whose bound the receiver also satisfies, and rank 2 is
    /// what separates them.
    #[test]
    fn the_head_impl_outranks_a_value_blanket_the_receiver_also_answers() {
        let boxed = |arg| SolverType::Decl(BOX, vec![arg].into());
        let p = program(
            Builder::default()
                .concrete(LIMIT, boxed(decl(I32)))
                .impl_(generic(1, concrete(TR, boxed(SolverType::Param(0)))))
                .bounded(TR, SolverType::Param(0), vec![LIMIT]),
        );
        let found = ask(&p, &boxed(decl(I32)));
        assert_eq!(found.in_scope[0].generality, Generality::Head);
        assert_eq!(found.in_scope[1].generality, Generality::Any);
        assert_eq!(selected(&found), Some(ImplId(1)));
    }

    /// Selection names the trait, so unlike a bound it takes an impl at any
    /// argument list — the two form the overload set the call's arguments
    /// choose from (WEP 2026-07-31).
    #[test]
    fn one_trait_at_two_argument_lists_yields_both_candidates() {
        let mut p = program(Builder::default());
        p.traits.entry(TR).or_default().arg_defaults = vec![None];
        for arg in [decl(I32), decl(POINT)] {
            p.push_impl(ImplDef {
                trait_args: vec![arg].into(),
                ..concrete(TR, decl(BOX))
            });
        }
        let found = ask(&p, &decl(BOX));
        assert_eq!(
            found
                .in_scope
                .iter()
                .map(|c| &c.trait_args[..])
                .collect::<Vec<_>>(),
            vec![&[decl(I32)][..], &[decl(POINT)][..]]
        );
        assert_eq!(rank(&found.in_scope), Selection::Overloaded(vec![0, 1]));
    }

    /// The arguments a candidate reports are the trait's at the receiver, not
    /// as the impl spelled them, so two impls compare on what the call gets.
    #[test]
    fn a_candidate_reports_its_trait_arguments_at_the_receiver() {
        let mut p = program(Builder::default());
        p.traits.entry(TR).or_default().arg_defaults = vec![None];
        p.push_impl(ImplDef {
            trait_args: vec![SolverType::Param(0)].into(),
            params: vec![ParamDef::default()],
            ..concrete(TR, SolverType::Decl(BOX, vec![SolverType::Param(0)].into()))
        });
        let found = ask(&p, &SolverType::Decl(BOX, vec![decl(I32)].into()));
        assert_eq!(found.in_scope[0].trait_args[..], [decl(I32)]);
    }

    /// `impl<R> Tr<R> for Box` beside `impl Tr<Box> for Box`, whose argument
    /// is the `Self` default it leaves: both report `[Box]`, so the impl
    /// writing the argument outranks the one opening it, not a tie.
    #[test]
    fn a_candidate_reports_the_defaults_its_impl_left() {
        let mut p = program(Builder::default());
        p.traits.entry(TR).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        p.push_impl(ImplDef {
            trait_args: vec![SolverType::Param(0)].into(),
            params: vec![ParamDef::default()],
            ..concrete(TR, decl(BOX))
        });
        p.push_impl(ImplDef {
            trait_args: vec![decl(BOX)].into(),
            ..concrete(TR, decl(BOX))
        });
        let found = instance_candidates(&p, &decl(BOX), TR, &vec![decl(BOX)].into());
        assert_eq!(found[1].rank_args[..], [decl(BOX)]);
        assert_eq!(rank(&found), Selection::One(1));
    }

    /// Two traits declaring one method name both contribute, which is what
    /// makes the collision reportable.
    #[test]
    fn two_traits_declaring_the_method_both_contribute() {
        let p = program(
            Builder::default()
                .concrete(TR, decl(POINT))
                .concrete(OTHER, decl(POINT)),
        );
        assert_eq!(
            rank(&ask(&p, &decl(POINT)).in_scope),
            Selection::AmbiguousTraits(vec![0, 1])
        );
    }

    /// The scope gate: a trait the calling module never imported answers no
    /// call there, wherever its impl was written.
    #[test]
    fn a_trait_out_of_scope_contributes_no_candidate() {
        let p = program(Builder::default().concrete(TR, decl(POINT)));
        let found = candidates(
            &p,
            &Env::default(),
            &decl(POINT),
            M,
            CallScope::Module(ELSEWHERE),
            &ParamArgs::default(),
        );
        assert_eq!(found.in_scope, vec![]);
        assert_eq!(out_of_scope(&found), vec![TR]);
    }

    /// A call naming its trait asks no module, and no other trait answers it or
    /// is suggested to it.
    #[test]
    fn a_named_trait_answers_alone_without_an_import() {
        let p = program(
            Builder::default()
                .concrete(TR, decl(POINT))
                .concrete(OTHER, decl(POINT)),
        );
        let ask = |trait_| {
            candidates(
                &p,
                &Env::default(),
                &decl(POINT),
                M,
                CallScope::Trait(trait_),
                &ParamArgs::default(),
            )
        };
        assert_eq!(selected(&ask(OTHER)), Some(ImplId(1)));
        assert_eq!(ask(LIMIT), Candidates::default());
    }

    /// The recovery path: the unscoped search runs for the diagnostic alone, so
    /// it reports nothing once a scoped candidate exists.
    #[test]
    fn the_unscoped_search_reports_only_where_nothing_was_in_scope() {
        let mut p = program(
            Builder::default()
                .concrete(TR, decl(POINT))
                .concrete(OTHER, decl(POINT)),
        );
        p.scopes.insert(
            HERE,
            ModuleScope {
                traits_in_scope: vec![TR],
            },
        );
        let found = ask(&p, &decl(POINT));
        assert_eq!(selected(&found), Some(ImplId(0)));
        assert_eq!(out_of_scope(&found), vec![]);
    }

    /// A module that imported nothing sees nothing, and the recovery path names
    /// every trait that would have answered.
    #[test]
    fn a_module_with_no_imports_sees_no_trait() {
        let p = program(
            Builder::default()
                .concrete(TR, decl(POINT))
                .concrete(OTHER, decl(POINT)),
        );
        let found = candidates(
            &p,
            &Env::default(),
            &decl(POINT),
            M,
            CallScope::Module(ModuleId(7)),
            &ParamArgs::default(),
        );
        assert_eq!(found.in_scope, vec![]);
        assert_eq!(out_of_scope(&found), vec![TR, OTHER]);
    }

    /// A variadic impl's target is the bare `[..T]`, which rank 0 reads.
    #[test]
    fn a_variadic_impl_is_marked_as_one() {
        let p = program(Builder::default().impl_(generic(
            1,
            concrete(TR, SolverType::Tuple(vec![SolverType::Pack(0)].into())),
        )));
        let found = ask(&p, &SolverType::Tuple(vec![decl(I32), decl(I32)].into()));
        assert!(found.in_scope[0].is_variadic);
    }

    #[test]
    fn a_non_variadic_tuple_impl_is_not_marked_variadic() {
        let p = program(Builder::default().concrete(TR, SolverType::Tuple(vec![decl(I32)].into())));
        let found = ask(&p, &SolverType::Tuple(vec![decl(I32)].into()));
        assert!(!found.in_scope[0].is_variadic);
    }

    /// An impl whose bound the environment supplies answers for a type
    /// parameter, so a generic body's call resolves by its own signature.
    #[test]
    fn a_bound_in_force_makes_a_blanket_a_candidate_for_a_parameter() {
        let p = program(Builder::default().bounded(TR, SolverType::Param(0), vec![LIMIT]));
        let env = Env {
            param_bounds: vec![vec![ParamBound::bare(LIMIT)]],
            param_fn_bounds: Vec::new(),
        };
        let found = candidates(
            &p,
            &env,
            &SolverType::Param(0),
            M,
            CallScope::Module(HERE),
            &ParamArgs::default(),
        );
        assert_eq!(found.in_scope.len(), 1);
    }

    /// A pin on the blanket's bound is checked against what the answering impl
    /// binds, so an impl binding it otherwise supplies no candidate.
    #[test]
    fn a_blanket_whose_pin_the_receiver_fails_is_no_candidate() {
        let mut p = program(
            Builder::default()
                .concrete(LIMIT, decl(POINT))
                .impl_(ImplDef {
                    params: vec![ParamDef {
                        bounds: vec![
                            ParamBound::bare(LIMIT).asking(AssocId(0), Asked::Pin(decl(I32))),
                        ],
                        ..ParamDef::default()
                    }],
                    ..concrete(TR, SolverType::Param(0))
                }),
        );
        p.assoc_bindings
            .insert(ImplId(0), vec![(AssocId(0), decl(POINT))]);
        assert_eq!(ask(&p, &decl(POINT)).in_scope, vec![]);
    }

    /// A derived impl is a candidate like any other: what it owes the caller is
    /// the body, which `holds` reports, not a place in the order.
    #[test]
    fn a_derived_impl_is_a_candidate() {
        let p = program(Builder::default().impl_(ImplDef {
            origin: ImplOrigin::Derived,
            ..concrete(TR, decl(POINT))
        }));
        assert_eq!(selected(&ask(&p, &decl(POINT))), Some(ImplId(0)));
    }

    /// An inherent impl declares no trait, so it never enters the trait order —
    /// the step above it in method lookup already shadowed the call.
    #[test]
    fn an_inherent_impl_is_no_trait_candidate() {
        let p = program(Builder::default().impl_(ImplDef {
            trait_: None,
            ..concrete(TR, decl(POINT))
        }));
        assert_eq!(ask(&p, &decl(POINT)), Candidates::default());
    }

    /// A newtype chain that closes on itself is rejected where it is declared;
    /// the walk refuses to hang on one.
    #[test]
    fn a_newtype_cycle_does_not_hang_the_walk() {
        let mut p = program(Builder::default().concrete(TR, decl(POINT)));
        p.types.insert(
            WRAPPER,
            TypeDef {
                newtype_base: Some(decl(WRAPPER)),
            },
        );
        assert_eq!(ask(&p, &decl(WRAPPER)), Candidates::default());
    }

    /// A trait's own declaration answers its supertrait's bound, but not its
    /// supertrait's methods: an implementor writes an impl of each.
    #[test]
    fn an_impl_of_a_subtrait_does_not_supply_the_supertrait_s_method() {
        let mut p = program(
            Builder::default()
                .supertrait(OTHER, TR)
                .concrete(OTHER, decl(POINT)),
        );
        p.traits.entry(TR).or_default().methods = vec![M];
        p.traits.entry(OTHER).or_default().methods = vec![OTHER_M];
        assert_eq!(ask(&p, &decl(POINT)), Candidates::default());
    }
}
