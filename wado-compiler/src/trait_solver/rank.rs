//! Ranks 0-3 of `docs/wep-2026-09-01-trait-resolution.md`, over candidates
//! that already exist. Where an impl was written is not read.

use super::program::{ImplId, TraitDeclId, WrittenArgs};

/// How much of the general case an impl's target covers, least first. Rank 2
/// keeps the least general, which is `spec-traits.md`'s "Specific Impls Win" and
/// "a concrete impl beats a blanket" at once.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Generality {
    /// Written for the type itself: `impl Tr for Point`, `impl Tag for
    /// Box<i32>`, `impl Tr for &Point`. Names the exact function the call
    /// wants.
    Exact,
    /// Written for the type's head, or for a reference to a bounded parameter:
    /// `impl<T> Tag for Box<T>`, `impl<T: Bound> Tr for &T`.
    Head,
    /// A value blanket, `impl<T: Bound> Tr for T`: every type the bound holds
    /// of.
    Any,
}

/// One impl that could answer a call, reduced to what the order reads.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Candidate {
    pub impl_: ImplId,
    pub trait_: TraitDeclId,
    /// The trait's arguments as the impl answers them at the receiver, the
    /// defaults it leaves unwritten.
    pub trait_args: WrittenArgs,
    /// [`Self::trait_args`] with those defaults filled at the receiver: what
    /// the call gets, which the overload set groups on, however the impl
    /// spelled it.
    pub rank_args: WrittenArgs,
    /// The level of the receiver's chain this candidate was selected at: 0 for
    /// the receiver itself, 1 for what it dereferences or newtype-unwraps to,
    /// and so on.
    pub depth: u32,
    pub generality: Generality,
    /// Whether the impl writes a parameter among the trait's arguments
    /// (`impl<R> Eq<R> for Tag`), covering every argument list it admits.
    pub opens_trait_args: bool,
    /// Whether the impl's target is a bare pack (`impl<..T> Tr for [..T]`).
    pub is_variadic: bool,
    /// Whether it applies at every instance of the receiver's inference
    /// variables, rather than at some.
    pub known: bool,
    /// Whether its target meets the receiver at every instance of those
    /// variables, so that committing to it settles none of them. One not
    /// [`Self::known`] for a bound alone does.
    pub settles_nothing: bool,
}

impl Candidate {
    /// Whether its trait arguments are answered only once the variables
    /// settle: one not [`Self::known`] reports them as the impl wrote them,
    /// over its own parameters, which name no argument list yet.
    #[must_use]
    pub fn names_open_args(&self) -> bool {
        (self.trait_args.iter()).any(|arg| arg.is_open() || arg.mentions(&|_| true))
    }
}

/// What the order says about a candidate set. Every variant but [`Self::One`]
/// names the candidates it is about, so the caller can report them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Selection {
    /// No candidate at all.
    None,
    /// Exactly one answers, by its index in the slice.
    One(usize),
    /// Several trait declarations declare the method. They share no contract,
    /// so nothing selects and the call must name one.
    AmbiguousTraits(Vec<usize>),
    /// Several impls of one trait at one argument list, none written for the
    /// receiver. A blanket has no name, so only an impl written for the
    /// receiver settles it (rank 2).
    AmbiguousBlankets(Vec<usize>),
    /// One trait declaration at several argument lists. The call's arguments
    /// choose (WEP 2026-07-31), which is not this function's question.
    Overloaded(Vec<usize>),
    /// Several impls written for the receiver at one argument list, kept apart
    /// only by their bounds, which hold together here. A copy of one impl never
    /// gets here: [`Program::rejected`] keeps it out of the candidates.
    ///
    /// [`Program::rejected`]: super::Program::rejected
    Duplicated(Vec<usize>),
    /// The order answers differently at different instances of the receiver's
    /// inference variables, so the call waits on an annotation.
    Undecided(Vec<usize>),
}

impl Selection {
    /// `self` over a subset of candidates, its indices replaced by the
    /// positions `indices` gives them in the whole set.
    fn at(self, indices: &[usize]) -> Self {
        let each = |live: Vec<usize>| live.into_iter().map(|i| indices[i]).collect();
        match self {
            Self::None => Self::None,
            Self::One(i) => Self::One(indices[i]),
            Self::AmbiguousTraits(live) => Self::AmbiguousTraits(each(live)),
            Self::AmbiguousBlankets(live) => Self::AmbiguousBlankets(each(live)),
            Self::Overloaded(live) => Self::Overloaded(each(live)),
            Self::Duplicated(live) => Self::Duplicated(each(live)),
            Self::Undecided(live) => Self::Undecided(each(live)),
        }
    }
}

/// [`rank`] where some candidates apply only at some instances of the
/// receiver's variables. Every such instance applies the known ones and some
/// of the rest, so the call answers only what the known ones with any of the
/// rest answer alike.
///
/// Adding candidates only drops more: each step of the order drops for a
/// survivor or by a minimum, and a survivor of the larger set survives the
/// smaller one. So the known ones with any of the rest answer what the known
/// ones answer exactly where the known ones with each of the rest alone do.
#[must_use]
pub fn rank_open(candidates: &[Candidate]) -> Selection {
    // Whatever its arguments, a candidate a known one outranks at rank 1 or 2
    // loses wherever it applies, so nothing it leaves open decides the call.
    // Rank 2 is reached only where its level holds one trait, and a loser
    // still drops a variadic impl of its trait at rank 0, whatever its level.
    let one_trait_at = |c: &Candidate| {
        candidates
            .iter()
            .all(|o| o.depth != c.depth || o.trait_ == c.trait_)
    };
    let drops_variadic = |c: &Candidate| {
        !c.is_variadic
            && candidates
                .iter()
                .any(|o| o.is_variadic && o.trait_ == c.trait_)
    };
    let outranked = |c: &Candidate| {
        !drops_variadic(c)
            && candidates.iter().any(|k| {
                k.known
                    && !k.is_variadic
                    && (k.depth < c.depth
                        || (k.depth == c.depth && k.generality < c.generality && one_trait_at(c)))
            })
    };
    let contending: Vec<usize> = (0..candidates.len())
        .filter(|&i| candidates[i].known || !outranked(&candidates[i]))
        .collect();
    if contending.len() < candidates.len() {
        let subset: Vec<Candidate> = contending.iter().map(|&i| candidates[i].clone()).collect();
        let selection = rank_open(&subset);
        return if matches!(selection, Selection::Undecided(_)) {
            Selection::Undecided((0..candidates.len()).collect())
        } else {
            selection.at(&contending)
        };
    }
    let (known, unknown): (Vec<usize>, Vec<usize>) =
        (0..candidates.len()).partition(|&i| candidates[i].known);
    if unknown.is_empty() {
        return rank(candidates);
    }
    let undecided = Selection::Undecided((0..candidates.len()).collect());
    // The one impl that may answer is committed to only where that settles no
    // variable: choosing one from it would let an impl written elsewhere turn
    // the call into an error.
    if let [only] = candidates {
        return if only.settles_nothing {
            Selection::One(0)
        } else {
            undecided
        };
    }
    // An argument list an impl answers at only once the variables settle
    // names no overload set yet.
    if unknown.iter().any(|&i| candidates[i].names_open_args()) {
        return undecided;
    }
    let ranked = |extra: Option<usize>| {
        let indices: Vec<usize> = known.iter().copied().chain(extra).collect();
        let set: Vec<Candidate> = indices.iter().map(|&i| candidates[i].clone()).collect();
        rank(&set).at(&indices)
    };
    // With no known candidate, each one not yet known answers alone at some
    // instance, and there are several.
    let answer = ranked(None);
    if answer != Selection::None && unknown.iter().all(|&u| ranked(Some(u)) == answer) {
        answer
    } else {
        undecided
    }
}

/// Apply the order to `candidates`.
#[must_use]
pub fn rank(candidates: &[Candidate]) -> Selection {
    let mut live: Vec<usize> = (0..candidates.len()).collect();
    drop_variadic_where_non_variadic_exists(candidates, &mut live);
    keep_shallowest(candidates, &mut live);
    // Two traits share no contract, so how much of the receiver each impl
    // names cannot choose between them: only the level can.
    if live
        .iter()
        .any(|&i| candidates[i].trait_ != candidates[live[0]].trait_)
    {
        return Selection::AmbiguousTraits(live);
    }
    keep_least_general(candidates, &mut live);
    keep_written_trait_args(candidates, &mut live);
    classify(candidates, live)
}

/// Rank 0. Within one trait at one argument list, a variadic impl yields to a
/// non-variadic one.
fn drop_variadic_where_non_variadic_exists(candidates: &[Candidate], live: &mut Vec<usize>) {
    yield_at_one_argument_list(candidates, live, |c| c.is_variadic);
}

/// Drop each candidate `yields` marks where one it does not mark answers the
/// same trait at the same argument list.
fn yield_at_one_argument_list(
    candidates: &[Candidate],
    live: &mut Vec<usize>,
    yields: impl Fn(&Candidate) -> bool,
) {
    let covered: Vec<(TraitDeclId, &WrittenArgs)> = live
        .iter()
        .map(|&i| &candidates[i])
        .filter(|c| !yields(c))
        .map(|c| (c.trait_, &c.rank_args))
        .collect();
    live.retain(|&i| {
        let c = &candidates[i];
        !yields(c)
            || !covered
                .iter()
                .any(|(trait_, args)| *trait_ == c.trait_ && **args == c.rank_args)
    });
}

/// Rank 1. The search stops at the first level of the newtype chain that
/// answers, so nothing written for the base competes with the newtype's own.
fn keep_shallowest(candidates: &[Candidate], live: &mut Vec<usize>) {
    let Some(shallowest) = live.iter().map(|&i| candidates[i].depth).min() else {
        return;
    };
    live.retain(|&i| candidates[i].depth == shallowest);
}

/// Rank 2. Within one level, an impl written for the receiver defines the exact
/// function the call names and a more general one only covers the case.
fn keep_least_general(candidates: &[Candidate], live: &mut Vec<usize>) {
    let Some(least) = live.iter().map(|&i| candidates[i].generality).min() else {
        return;
    };
    live.retain(|&i| candidates[i].generality == least);
}

/// Rank 2 over the trait's arguments. At one argument list, an impl writing
/// them (`impl Eq<String> for Tag`) defines the exact function and one writing
/// a parameter there (`impl<R> Eq<R> for Tag`) only covers it.
fn keep_written_trait_args(candidates: &[Candidate], live: &mut Vec<usize>) {
    yield_at_one_argument_list(candidates, live, |c| c.opens_trait_args);
}

/// Rank 3. What survives is one answer, or one of the shapes the caller
/// reports; two traits never form an overload set, whatever their arguments.
fn classify(candidates: &[Candidate], live: Vec<usize>) -> Selection {
    match live.as_slice() {
        [] => return Selection::None,
        [only] => return Selection::One(*only),
        [_, _, ..] => {}
    }
    let first = &candidates[live[0]];
    if live
        .iter()
        .any(|&i| candidates[i].rank_args != first.rank_args)
    {
        return Selection::Overloaded(live);
    }
    // Rank 2 left one generality standing, so either every survivor was written
    // for the receiver, their bounds all holding, or none was.
    if first.generality == Generality::Exact {
        return Selection::Duplicated(live);
    }
    Selection::AmbiguousBlankets(live)
}

#[cfg(test)]
mod tests {
    use super::super::program::{SolverType, TypeDeclId};
    use super::super::testing::decl as arg;
    use super::*;

    const TR: TraitDeclId = TraitDeclId(0);
    const OTHER: TraitDeclId = TraitDeclId(1);
    const I32: TypeDeclId = TypeDeclId(0);
    const STRING: TypeDeclId = TypeDeclId(1);

    struct Build(Vec<Candidate>);

    impl Build {
        fn new() -> Self {
            Self(Vec::new())
        }

        fn add(
            mut self,
            trait_: TraitDeclId,
            depth: u32,
            generality: Generality,
            is_variadic: bool,
        ) -> Self {
            let impl_ = ImplId(u32::try_from(self.0.len()).expect("test candidate count"));
            self.0.push(Candidate {
                impl_,
                trait_,
                trait_args: WrittenArgs::default(),
                rank_args: WrittenArgs::default(),
                depth,
                generality,
                opens_trait_args: false,
                is_variadic,
                known: true,
                settles_nothing: true,
            });
            self
        }

        fn concrete(self, trait_: TraitDeclId, depth: u32) -> Self {
            self.add(trait_, depth, Generality::Exact, false)
        }

        fn head(self, trait_: TraitDeclId, depth: u32) -> Self {
            self.add(trait_, depth, Generality::Head, false)
        }

        fn blanket(self, trait_: TraitDeclId, depth: u32) -> Self {
            self.add(trait_, depth, Generality::Any, false)
        }

        fn variadic(self, trait_: TraitDeclId) -> Self {
            self.add(trait_, 0, Generality::Exact, true)
        }

        fn with_args(mut self, args: Vec<SolverType>) -> Self {
            let candidate = self.0.last_mut().expect("a candidate to arm");
            candidate.rank_args = WrittenArgs(args);
            candidate.trait_args = candidate.rank_args.clone();
            self
        }

        fn opening_trait_args(mut self) -> Self {
            self.0
                .last_mut()
                .expect("a candidate to arm")
                .opens_trait_args = true;
            self
        }

        fn unknown(mut self) -> Self {
            self.0.last_mut().expect("a candidate to arm").known = false;
            self
        }

        /// Not yet known because its target meets the receiver only where a
        /// variable becomes a particular type.
        fn settling(mut self) -> Self {
            let last = self.0.last_mut().expect("a candidate to arm");
            last.known = false;
            last.settles_nothing = false;
            self
        }

        fn done(self) -> Vec<Candidate> {
            self.0
        }
    }

    #[test]
    fn a_candidate_outranking_at_every_instance_answers() {
        let found = Build::new().concrete(TR, 0).blanket(TR, 0).unknown().done();
        assert_eq!(rank_open(&found), Selection::One(0));
    }

    #[test]
    fn the_only_candidate_answers_though_its_bound_is_not_yet_known() {
        let found = Build::new().concrete(TR, 0).unknown().done();
        assert_eq!(rank_open(&found), Selection::One(0));
    }

    #[test]
    fn the_only_candidate_settling_a_variable_leaves_the_call_undecided() {
        let found = Build::new().concrete(TR, 0).settling().done();
        assert_eq!(rank_open(&found), Selection::Undecided(vec![0]));
    }

    #[test]
    fn candidates_answering_at_different_instances_are_undecided() {
        let found = Build::new()
            .concrete(TR, 0)
            .unknown()
            .concrete(OTHER, 0)
            .unknown()
            .done();
        assert_eq!(rank_open(&found), Selection::Undecided(vec![0, 1]));
    }

    #[test]
    fn a_nearer_candidate_not_yet_known_leaves_the_call_undecided() {
        let found = Build::new()
            .concrete(TR, 1)
            .concrete(OTHER, 0)
            .unknown()
            .done();
        assert_eq!(rank_open(&found), Selection::Undecided(vec![0, 1]));
    }

    #[test]
    fn a_candidate_losing_at_every_instance_leaves_no_argument_list_open() {
        let found = Build::new()
            .head(TR, 0)
            .with_args(vec![arg(I32)])
            .blanket(TR, 0)
            .with_args(vec![SolverType::Param(0)])
            .opening_trait_args()
            .unknown()
            .done();
        assert_eq!(rank_open(&found), Selection::One(0));
    }

    #[test]
    fn an_argument_list_not_yet_known_names_no_overload_set() {
        let found = Build::new()
            .concrete(TR, 0)
            .with_args(vec![arg(I32)])
            .concrete(TR, 0)
            .with_args(vec![SolverType::Param(0)])
            .unknown()
            .done();
        assert_eq!(rank_open(&found), Selection::Undecided(vec![0, 1]));
    }

    /// What `rank_open` decides by definition: every set of the candidates not
    /// yet known, with the known ones, ranks alike or the call is undecided.
    fn rank_every_instance(candidates: &[Candidate]) -> Selection {
        let unknown: Vec<usize> = (0..candidates.len())
            .filter(|&i| !candidates[i].known)
            .collect();
        let mut decided: Option<Selection> = None;
        for mask in 0..1_u32 << unknown.len() {
            let applying: Vec<usize> = (0..candidates.len())
                .filter(|&i| {
                    unknown
                        .iter()
                        .position(|&u| u == i)
                        .is_none_or(|bit| mask & (1 << bit) != 0)
                })
                .collect();
            let subset: Vec<Candidate> = applying.iter().map(|&i| candidates[i].clone()).collect();
            let selection = rank(&subset).at(&applying);
            match selection {
                Selection::None => continue,
                Selection::Undecided(_) => unreachable!("`rank` decides every candidate"),
                Selection::One(_)
                | Selection::AmbiguousTraits(_)
                | Selection::AmbiguousBlankets(_)
                | Selection::Overloaded(_)
                | Selection::Duplicated(_) => {}
            }
            match &decided {
                None => decided = Some(selection),
                Some(earlier) if *earlier == selection => {}
                Some(_) => return Selection::Undecided((0..candidates.len()).collect()),
            }
        }
        decided.unwrap_or(Selection::None)
    }

    #[test]
    fn ranking_each_unknown_alone_decides_as_every_instance_does() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = |bound: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % bound
        };
        for _ in 0..50_000 {
            let mut build = Build::new();
            for _ in 0..=next(5) {
                let trait_ = if next(2) == 0 { TR } else { OTHER };
                let generality = match next(3) {
                    0 => Generality::Exact,
                    1 => Generality::Head,
                    _ => Generality::Any,
                };
                build = build.add(
                    trait_,
                    u32::try_from(next(2)).unwrap(),
                    generality,
                    next(4) == 0,
                );
                build = build.with_args(match next(3) {
                    0 => vec![],
                    1 => vec![arg(I32)],
                    _ => vec![arg(STRING)],
                });
                if next(3) == 0 {
                    build = build.opening_trait_args();
                }
                if next(2) == 0 {
                    build = build.unknown();
                }
            }
            let found = build.done();
            assert_eq!(rank_open(&found), rank_every_instance(&found), "{found:?}");
        }
    }

    #[test]
    fn no_candidate_selects_nothing() {
        assert_eq!(rank(&[]), Selection::None);
    }

    #[test]
    fn one_candidate_answers() {
        assert_eq!(
            rank(&Build::new().concrete(TR, 0).done()),
            Selection::One(0)
        );
    }

    #[test]
    fn rank0_drops_a_variadic_impl_beside_a_non_variadic_one() {
        assert_eq!(
            rank(&Build::new().variadic(TR).concrete(TR, 0).done()),
            Selection::One(1)
        );
    }

    /// Rank 0 stays inside one trait: a non-variadic impl of another trait must
    /// not displace a variadic one.
    #[test]
    fn rank0_does_not_reach_across_traits() {
        assert_eq!(
            rank(&Build::new().variadic(TR).concrete(OTHER, 0).done()),
            Selection::AmbiguousTraits(vec![0, 1])
        );
    }

    #[test]
    fn rank1_stops_at_the_shallowest_level() {
        assert_eq!(
            rank(&Build::new().concrete(TR, 1).concrete(TR, 0).done()),
            Selection::One(1)
        );
    }

    /// Rank 1 runs before rank 2, so a blanket holding at the newtype answers
    /// before an impl written for the base.
    #[test]
    fn rank1_outranks_rank2() {
        assert_eq!(
            rank(&Build::new().concrete(TR, 1).blanket(TR, 0).done()),
            Selection::One(1)
        );
    }

    #[test]
    fn rank2_prefers_a_concrete_impl_within_one_level() {
        assert_eq!(
            rank(&Build::new().blanket(TR, 0).concrete(TR, 0).done()),
            Selection::One(1)
        );
    }

    /// `spec-traits.md`'s "Specific Impls Win": `impl Tag for Box<i32>` beside
    /// `impl<T> Tag for Box<T>` is the same rank one level finer.
    #[test]
    fn rank2_prefers_one_instantiation_over_the_head_impl() {
        assert_eq!(
            rank(&Build::new().head(TR, 0).concrete(TR, 0).done()),
            Selection::One(1)
        );
    }

    /// An impl for the head is still written for the receiver's own type, so it
    /// answers over a blanket that only knows a bound the receiver satisfies.
    #[test]
    fn rank2_prefers_the_head_impl_over_a_value_blanket() {
        assert_eq!(
            rank(&Build::new().blanket(TR, 0).head(TR, 0).done()),
            Selection::One(1)
        );
    }

    /// Rank 2 keeps one generality, so what survives is never a mix: two head
    /// impls of one trait have no impl written for the receiver to settle them.
    #[test]
    fn two_head_impls_at_one_level_are_the_blanket_ambiguity() {
        assert_eq!(
            rank(&Build::new().head(TR, 0).head(TR, 0).done()),
            Selection::AmbiguousBlankets(vec![0, 1])
        );
    }

    /// Where an impl was written is not a rank, so two blankets holding at the
    /// same level are ambiguous however the caller's module relates to them.
    #[test]
    fn two_blankets_at_one_level_are_ambiguous() {
        assert_eq!(
            rank(&Build::new().blanket(TR, 0).blanket(TR, 0).done()),
            Selection::AmbiguousBlankets(vec![0, 1])
        );
    }

    /// Blankets join the cross-trait collision like any other candidate.
    #[test]
    fn two_traits_blankets_are_the_cross_trait_ambiguity() {
        assert_eq!(
            rank(&Build::new().blanket(TR, 0).blanket(OTHER, 0).done()),
            Selection::AmbiguousTraits(vec![0, 1])
        );
    }

    #[test]
    fn two_traits_concrete_impls_are_ambiguous() {
        assert_eq!(
            rank(&Build::new().concrete(TR, 0).concrete(OTHER, 0).done()),
            Selection::AmbiguousTraits(vec![0, 1])
        );
    }

    /// Two traits never form an overload set, whatever their arguments.
    #[test]
    fn distinct_traits_beat_the_argument_reading() {
        let candidates = Build::new()
            .concrete(TR, 0)
            .with_args(vec![arg(I32)])
            .concrete(OTHER, 0)
            .with_args(vec![arg(STRING)])
            .done();
        assert_eq!(rank(&candidates), Selection::AmbiguousTraits(vec![0, 1]));
    }

    /// One declaration at two argument lists is the overload set the call's
    /// arguments choose from — not an ambiguity of the order.
    #[test]
    fn one_trait_at_two_argument_lists_is_an_overload_set() {
        let candidates = Build::new()
            .concrete(TR, 0)
            .with_args(vec![arg(I32)])
            .concrete(TR, 0)
            .with_args(vec![arg(STRING)])
            .done();
        assert_eq!(rank(&candidates), Selection::Overloaded(vec![0, 1]));
    }

    /// Rank 0 separates argument lists too: a variadic impl of `Conv<i32>` is
    /// not covered by a non-variadic `Conv<String>`.
    #[test]
    fn rank0_separates_argument_lists() {
        let candidates = Build::new()
            .variadic(TR)
            .with_args(vec![arg(I32)])
            .concrete(TR, 0)
            .with_args(vec![arg(STRING)])
            .done();
        assert_eq!(rank(&candidates), Selection::Overloaded(vec![0, 1]));
    }

    /// `impl Eq<String> for Tag` beside `impl<R> Eq<R> for Tag`, asked at
    /// `String`: the one writing the argument answers.
    #[test]
    fn rank2_prefers_written_trait_args_at_one_argument_list() {
        let candidates = Build::new()
            .concrete(TR, 0)
            .with_args(vec![arg(STRING)])
            .opening_trait_args()
            .concrete(TR, 0)
            .with_args(vec![arg(STRING)])
            .done();
        assert_eq!(rank(&candidates), Selection::One(1));
    }

    /// Only one argument list is covered: at another, the open impl is an
    /// overload beside the written one.
    #[test]
    fn open_trait_args_at_another_argument_list_stay_an_overload() {
        let candidates = Build::new()
            .concrete(TR, 0)
            .with_args(vec![arg(I32)])
            .opening_trait_args()
            .concrete(TR, 0)
            .with_args(vec![arg(STRING)])
            .done();
        assert_eq!(rank(&candidates), Selection::Overloaded(vec![0, 1]));
    }

    /// Two impls written for the receiver at one argument list tie at every rank.
    #[test]
    fn two_impls_written_for_the_receiver_are_reported_as_duplicated() {
        assert_eq!(
            rank(&Build::new().concrete(TR, 0).concrete(TR, 0).done()),
            Selection::Duplicated(vec![0, 1])
        );
    }

    /// Rank 1 runs before the ambiguity rules, so a deeper collision never
    /// reports over an answer the newtype's own level already gave.
    #[test]
    fn a_deeper_collision_does_not_reach_the_ambiguity_rules() {
        let candidates = Build::new()
            .concrete(TR, 1)
            .concrete(OTHER, 1)
            .concrete(TR, 0)
            .done();
        assert_eq!(rank(&candidates), Selection::One(2));
    }

    /// Rank 2 reads one trait's impls only: an impl written for the receiver
    /// does not settle a collision with another trait at its level.
    #[test]
    fn a_concrete_impl_does_not_settle_a_cross_trait_collision() {
        let candidates = Build::new()
            .blanket(TR, 0)
            .blanket(OTHER, 0)
            .concrete(TR, 0)
            .done();
        assert_eq!(rank(&candidates), Selection::AmbiguousTraits(vec![0, 1, 2]));
    }

    #[test]
    fn an_exact_impl_and_another_traits_head_impl_are_ambiguous() {
        let candidates = Build::new().concrete(TR, 0).head(OTHER, 0).done();
        assert_eq!(rank(&candidates), Selection::AmbiguousTraits(vec![0, 1]));
    }
}
