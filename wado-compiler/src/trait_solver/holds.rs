//! Does this type satisfy this trait? Every other question is asked on top of
//! this one, and every step it takes is through an impl's bounds.

use super::candidates::{bound_candidates, bound_candidates_at_any_args, precedence};
use super::open::{OpenQuestions, Question};
use super::program::{
    Asked, AssocId, DerivationRequest, Env, Fact, ImplDef, ImplId, ImplOrigin, ParamArgs,
    ParamBound, ParamDef, Program, RefRule, Said, SolverType, Source, TraitDeclId, TypeDeclId, Var,
    WrittenArgs,
};
use super::rank::{Selection, rank};
use super::type_list::TypeList;
use crate::hashmap::{IndexMap, IndexSet};
use std::cell::{Cell, RefCell};
use std::mem;
use std::rc::Rc;

/// A bound that holds, and the bodies its answer owes.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Holds {
    pub requests: Vec<DerivationRequest>,
    /// The associated types the answering impl binds; empty where no impl
    /// answered.
    assoc: Vec<(AssocId, Member)>,
    inherited: Inherited,
}

/// How the members of a [`Holds`] read at the type asked of.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
enum Inherited {
    /// The asked type's own impl answered.
    #[default]
    Own,
    /// A newtype inherits the answer of the impl on `link`, a link of its
    /// chain: each member names `receiver` where it named `link`, and no other
    /// link is replaced.
    Across {
        link: SolverType,
        receiver: SolverType,
    },
    /// The question named the link, so the link's own answer stands.
    Kept,
}

impl Holds {
    /// What the answering impl binds `assoc` to at the receiver, a family's
    /// member at `args`. `None` where it names an impl parameter the match
    /// left unbound.
    fn assoc_at(&self, assoc: AssocId, args: &[SolverType]) -> Option<SolverType> {
        let (_, member) = self.assoc.iter().find(|(a, _)| *a == assoc)?;
        // The link is replaced once the match is substituted, so a member
        // that only the substitution made the link names the receiver too.
        let member = member.at(args)?;
        Some(match &self.inherited {
            Inherited::Across { link, receiver } => member.replaced(link, receiver),
            Inherited::Own | Inherited::Kept => member,
        })
    }

    /// The answer `base` gave to `trait_args`, as the newtype over it
    /// inherits it: `Meters + Meters` is a `Meters`, and `Meters: Add<i32>`,
    /// whose question names the base, is `i32`'s.
    fn inherited_by(
        mut self,
        base: &SolverType,
        newtype: &SolverType,
        trait_args: &WrittenArgs,
    ) -> Self {
        if self.assoc.is_empty() {
            return self;
        }
        // A fact names the type it is stated of by a slot of its own, so the
        // newtype takes that slot, and a payload naming the base stays as the
        // declaration wrote it.
        if self
            .assoc
            .iter()
            .all(|(_, member)| member.receiver.is_some())
        {
            for (_, member) in &mut self.assoc {
                let slot = member.receiver.expect("checked above");
                member.matched[slot] = Some(newtype.clone());
            }
            return self;
        }
        let link = match self.inherited {
            Inherited::Own => base.clone(),
            Inherited::Across { link, .. } => link,
            Inherited::Kept => return self,
        };
        let names_link = (trait_args.iter()).any(|arg| arg.replaced(&link, newtype) != *arg);
        self.inherited = if names_link {
            Inherited::Kept
        } else {
            Inherited::Across {
                link,
                receiver: newtype.clone(),
            }
        };
        self
    }
}

/// An associated type as one impl binds it, in that impl's parameter space,
/// with what the match bound each parameter to. A family's own parameters
/// follow the impl's, and stay open for each projection's arguments: they
/// share no space with the receiver's parameters the match bound.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Member {
    binding: SolverType,
    matched: Vec<Option<SolverType>>,
    /// For a fact's member, the slot of `matched` standing for the type it is
    /// stated of ([`Fact::assoc`]).
    receiver: Option<usize>,
}

impl Member {
    /// The associated types `fact` binds, at the declaration instance `ty`.
    fn of_fact(program: &Program, fact: &Fact, ty: &SolverType) -> Vec<(AssocId, Self)> {
        let matched = || -> Vec<Option<SolverType>> {
            let SolverType::Decl(_, args) = ty else {
                unreachable!("only a declaration's fact binds an associated type");
            };
            let args = args.iter().map(|arg| program.elements_held(arg));
            args.chain([ty.clone()]).map(Some).collect()
        };
        fact.assoc
            .iter()
            .map(|(assoc, binding)| {
                let matched = matched();
                let member = Member {
                    binding: binding.clone(),
                    receiver: Some(matched.len() - 1),
                    matched,
                };
                (*assoc, member)
            })
            .collect()
    }

    fn at(&self, args: &[SolverType]) -> Option<SolverType> {
        let own = self.matched.len();
        self.binding
            .map_params(&|i| match (i as usize).checked_sub(own) {
                None => self.matched[i as usize].clone(),
                Some(j) => args.get(j).cloned(),
            })
    }
}

/// Whether a type satisfies a trait, at every instance its inference variables
/// may become.
#[must_use]
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Verdict<T = Holds> {
    Holds(T),
    /// At no instance, and the answer to a question reaching itself through
    /// bounds.
    Fails,
    /// At some instance and not at another.
    Unknown,
}

impl<T> Verdict<T> {
    /// The answer to a question holding no inference variable, which is
    /// always decided.
    pub fn settled(self) -> Option<T> {
        match self {
            Self::Holds(held) => Some(held),
            Self::Fails => None,
            Self::Unknown => unreachable!("a question holding no inference variable is decided"),
        }
    }

    fn map<U>(self, f: impl FnOnce(T) -> U) -> Verdict<U> {
        match self {
            Self::Holds(held) => Verdict::Holds(f(held)),
            Self::Fails => Verdict::Fails,
            Self::Unknown => Verdict::Unknown,
        }
    }
}

/// What a check failing after a bound not yet known answers: it may have
/// failed only for what that bound would have bound, so it refutes nothing.
fn refuted<T>(after_unknown: bool) -> Verdict<T> {
    if after_unknown {
        Verdict::Unknown
    } else {
        Verdict::Fails
    }
}

/// Whether `ty` satisfies `trait_`.
pub fn holds(program: &Program, env: &Env, ty: &SolverType, trait_: TraitDeclId) -> Verdict {
    holds_with_args(program, env, ty, trait_, &WrittenArgs::default())
}

/// [`holds`] where the asking bound writes arguments for the trait's own
/// parameters; an empty list asks for the declared defaults.
pub fn holds_with_args(
    program: &Program,
    env: &Env,
    ty: &SolverType,
    trait_: TraitDeclId,
    args: &WrittenArgs,
) -> Verdict {
    Query::new(program, env).holds(ty, trait_, args)
}

/// `args` with each projection they name replaced by the member it reads:
/// `Conv<<Ints as Src>::Item>` asks what `Conv<i32>` does.
#[must_use]
pub fn args_at_members(program: &Program, env: &Env, args: &WrittenArgs) -> WrittenArgs {
    let mut query = Query::new(program, env);
    args.map(|arg| query.normalized(arg))
}

/// Whether `a` and `b` are one type, each projection read as `env` answers it.
/// `None` where one is left standing that no impl answers.
#[must_use]
pub fn same_type(program: &Program, env: &Env, a: &SolverType, b: &SolverType) -> Option<bool> {
    let mut query = Query::new(program, env);
    let (a, b) = (query.normalized(a), query.normalized(b));
    if names_unanswered(&a) || names_unanswered(&b) {
        return None;
    }
    Some(Unifier::new(0).unify(&a, &b))
}

/// What a receiver's trait answers of one of its associated types.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum MemberRead {
    /// The trait does not hold: no impl, bound or fact reaches the receiver.
    NotHeld,
    /// The member, normalized.
    Answered(SolverType),
    /// The trait holds, or may, but no one answer is the question's: the
    /// order selects no one impl, the question is open, the answer has no
    /// member to read, or reads as a projection no impl answers (members
    /// naming each other).
    NoOneAnswer,
}

/// What `ty`'s `trait_` at `args` binds `assoc` to, a family's member at
/// `family_args`. No arguments read the trait at its defaults, or where none
/// reaches the receiver there, at the arguments of the one impl that does.
pub fn member(
    program: &Program,
    env: &Env,
    ty: &SolverType,
    trait_: TraitDeclId,
    args: &WrittenArgs,
    assoc: AssocId,
    family_args: &[SolverType],
) -> MemberRead {
    // An open question is the order's to settle once its variables are known,
    // which `holds` says by answering it as unknown.
    let open = ty.is_open() || args.iter().any(SolverType::is_open);
    let mut candidates = if open {
        Vec::new()
    } else {
        bound_candidates(program, env, ty, trait_, args)
    };
    let at_any_args = candidates.is_empty() && args.is_empty() && !open;
    if at_any_args {
        candidates = bound_candidates_at_any_args(program, env, ty, trait_);
    }
    // No impl answers a parameter's bound or a declaration's fact, which
    // `holds` reads on its own.
    let selected = match rank(&candidates) {
        Selection::One(at) => Some(candidates.swap_remove(at)),
        Selection::None => None,
        Selection::AmbiguousTraits(_)
        | Selection::AmbiguousBlankets(_)
        | Selection::Overloaded(_)
        | Selection::Duplicated(_)
        | Selection::Undecided(_) => return MemberRead::NoOneAnswer,
    };
    // Only where nothing reaches the receiver at the defaults does the one
    // impl's argument list stand in for them.
    let args = match &selected {
        Some(chosen) if at_any_args => {
            if chosen.open_args {
                return MemberRead::NoOneAnswer;
            }
            &chosen.trait_args
        }
        _ => args,
    };
    let mut query = Query::new(program, env);
    let held = match query.holds(ty, trait_, args) {
        Verdict::Holds(held) => held,
        Verdict::Fails => return MemberRead::NotHeld,
        Verdict::Unknown => return MemberRead::NoOneAnswer,
    };
    let Some(member) = held.assoc_at(assoc, family_args) else {
        return MemberRead::NoOneAnswer;
    };
    let member = query.normalized(&member);
    if names_unanswered(&member) {
        return MemberRead::NoOneAnswer;
    }
    MemberRead::Answered(member)
}

/// Whether `ty` holds a projection off a type naming no parameter or
/// variable: normalizing left it standing, so no impl answers it.
#[must_use]
pub fn names_unanswered(ty: &SolverType) -> bool {
    if !ty.contents().projection {
        return false;
    }
    match ty {
        SolverType::Projection { base, args, .. } => {
            !(base.contents().param || base.is_open()) || args.iter().any(names_unanswered)
        }
        SolverType::Decl(_, inner) | SolverType::Tuple(inner) => inner.iter().any(names_unanswered),
        SolverType::Ref { inner, .. } | SolverType::MappedPack(_, inner) => names_unanswered(inner),
        SolverType::Param(_)
        | SolverType::Pack(_)
        | SolverType::Element(..)
        | SolverType::OpenRow(_)
        | SolverType::Var(_) => false,
    }
}

/// `requests` with every body they owe in turn: a structural body calls its
/// trait on each member, so it owes each member's body at the instance, and an
/// impl owes one of each supertrait beside it, as `Ord` owes `Eq`. A recursive
/// type owes its own body once.
#[must_use]
pub fn owed(
    program: &Program,
    env: &Env,
    mut requests: Vec<DerivationRequest>,
) -> Vec<DerivationRequest> {
    let mut seen = IndexSet::default();
    let mut owed = Vec::new();
    while let Some(request) = requests.pop() {
        if !seen.insert((request.ty.clone(), request.trait_)) {
            continue;
        }
        if request.structural
            && let SolverType::Decl(head, args) = &request.ty
            && let Some(decl) = program.declarations.get(head)
        {
            for member in decl.members_at(args) {
                // A marker's bounds are written, so a member may not hold;
                // that is the marker's error, reported where it is written.
                if let Some(held) = holds(program, env, &member, request.trait_).settled() {
                    requests.extend(held.requests);
                }
            }
        }
        if let Some(def) = program.traits.get(&request.trait_) {
            // A derived body answers its trait at the defaults.
            let args = program.per_param(Some(request.trait_), &WrittenArgs::default());
            for clause in &def.supertraits {
                if let Some(clause) = program.clause_at(clause, request.trait_, &args, &request.ty)
                    && let Some(held) =
                        holds_with_args(program, env, &request.ty, clause.trait_, &clause.args)
                            .settled()
                {
                    requests.extend(held.requests);
                }
            }
        }
        owed.push(request);
    }
    owed
}

/// Whether a bound in force on `subject` answers `trait_` at `wanted`,
/// comparing what the walk to the trait writes for each parameter against
/// `wanted`, defaulted where it writes none.
fn bound_answers(
    program: &Program,
    subject: &SolverType,
    bound: &ParamBound,
    trait_: TraitDeclId,
    wanted: &WrittenArgs,
) -> Verdict<()> {
    let wanted = program.per_param(Some(trait_), wanted);
    any_of(
        program
            .args_reaching(bound, trait_, subject)
            .iter()
            .map(|args| {
                let args = program.args_at(trait_, args, subject);
                let mut pairs = Vec::new();
                for (i, want) in wanted.iter().enumerate() {
                    let Some(want) = want else {
                        continue;
                    };
                    let Some(arg) = args.get(i).and_then(Option::as_ref) else {
                        return Verdict::Fails;
                    };
                    pairs.push((arg.clone(), want.clone()));
                }
                same(&pairs)
            }),
    )
}

/// How many questions may be open under one: no program written to terminate
/// nests its bounds this deep. Past it a bound is unmet, and so is every one
/// the outermost question has left to ask: a question that grows by asking two
/// more would otherwise visit two to this many.
pub(super) const MAX_QUESTION_DEPTH: usize = 64;

/// What every question under one outermost question shares.
#[derive(Default)]
struct Shared {
    /// Whether one of them ran past [`MAX_QUESTION_DEPTH`].
    ran_deep: Cell<bool>,
    /// The answers already given. A type nested in itself asks one question
    /// from several places at each level, so answering it anew at each would
    /// take time exponential in the nesting.
    answers: Rc<RefCell<IndexMap<Question, Verdict>>>,
}

/// What `program` answers to many questions, each answer given once under the
/// bounds it was asked in.
pub(super) struct Answers<'a> {
    program: &'a Program,
    by_env: IndexMap<Env, Rc<RefCell<IndexMap<Question, Verdict>>>>,
}

impl<'a> Answers<'a> {
    pub(super) fn of(program: &'a Program) -> Self {
        Self {
            program,
            by_env: IndexMap::default(),
        }
    }

    /// [`holds`] of the program.
    pub(super) fn holds(&mut self, env: &Env, ty: &SolverType, trait_: TraitDeclId) -> Verdict {
        let answers = match self.by_env.get(env) {
            Some(answers) => Rc::clone(answers),
            None => Rc::clone(self.by_env.entry(env.clone()).or_default()),
        };
        let shared = Shared {
            ran_deep: Cell::default(),
            answers,
        };
        let asking = Asking {
            env,
            open: 0,
            shared: Rc::new(shared),
        };
        Query::within(self.program, asking).holds(ty, trait_, &WrittenArgs::default())
    }
}

/// The frame a question is asked in: the bounds in force, how many questions
/// are open around it, and what it shares with them.
#[derive(Clone)]
pub struct Asking<'a> {
    env: &'a Env,
    open: usize,
    shared: Rc<Shared>,
}

impl<'a> Asking<'a> {
    /// The frame of a question nothing is asking yet.
    #[must_use]
    pub fn first(env: &'a Env) -> Self {
        Self {
            env,
            open: 0,
            shared: Rc::default(),
        }
    }

    /// The frame one step under this one, as for the base of a newtype's base.
    #[must_use]
    pub fn under(&self) -> Self {
        Self {
            open: self.open + 1,
            ..self.clone()
        }
    }
}

/// One question and the questions open under it.
struct Query<'a> {
    program: &'a Program,
    env: &'a Env,
    /// How many questions are open around this one ([`Asking::open`]).
    around: usize,
    shared: Rc<Shared>,
    questions: OpenQuestions,
    /// Whether the next question asks about a member of the type a pin
    /// bound it from, rather than about a bound's subject.
    member_next: bool,
    /// A type this query answers about at the type itself, without inheriting
    /// its newtype base's impls: the level an impl is tried at, set by
    /// [`Self::answers_at_itself`]. A blanket whose bound only the base carries
    /// then answers at the base's level and not at the newtype's — rank 1's
    /// question (`docs/wep-2026-09-01-trait-resolution.md`). The subject stays
    /// the same through a chained blanket's bounds, so the restriction travels
    /// with it.
    at_itself: Option<SolverType>,
}

impl<'a> Query<'a> {
    fn new(program: &'a Program, env: &'a Env) -> Self {
        Self::within(program, Asking::first(env))
    }

    fn within(program: &'a Program, asking: Asking<'a>) -> Self {
        Query {
            program,
            env: asking.env,
            around: asking.open,
            shared: asking.shared,
            questions: OpenQuestions::new(),
            member_next: false,
            at_itself: None,
        }
    }

    fn holds(&mut self, ty: &SolverType, trait_: TraitDeclId, args: &WrittenArgs) -> Verdict {
        self.holds_at(ty, trait_, args, None)
    }

    /// Whether the outermost question has reached [`MAX_QUESTION_DEPTH`]. A
    /// bound whose question grows at each step never repeats one, so nothing
    /// else stops it.
    fn too_deep(&self) -> bool {
        if self.open() > MAX_QUESTION_DEPTH {
            self.shared.ran_deep.set(true);
        }
        self.shared.ran_deep.get()
    }

    /// How many questions are open around one asked under this one.
    fn open(&self) -> usize {
        self.around + self.questions.steps() + 1
    }

    /// The frame of a question asked under this one.
    fn frame(&self) -> Asking<'a> {
        Asking {
            env: self.env,
            open: self.open(),
            shared: Rc::clone(&self.shared),
        }
    }

    /// [`Self::holds`] carrying the type the question was first asked at: a
    /// newtype inherits its base's impl with itself put in for `Self`.
    fn holds_at(
        &mut self,
        ty: &SolverType,
        trait_: TraitDeclId,
        args: &WrittenArgs,
        subject: Option<&SolverType>,
    ) -> Verdict {
        let through_member = std::mem::take(&mut self.member_next);
        if self.too_deep() {
            return Verdict::Fails;
        }
        if let Some(answer) = self.questions.reopened(ty, trait_, args, through_member) {
            return answer;
        }
        let question = Question {
            ty: ty.clone(),
            trait_,
            args: args.clone(),
            subject: subject.cloned(),
            at_itself: self.at_itself.clone(),
        };
        if let Some(answer) = self.shared.answers.borrow().get(&question) {
            return answer.clone();
        }
        self.questions.open(question, through_member);
        let answer = self.decide(ty, trait_, args, subject);
        if let Some(question) = self.questions.close()
            && !self.shared.ran_deep.get()
        {
            (self.shared.answers.borrow_mut()).insert(question, answer.clone());
        }
        answer
    }

    /// [`Self::holds_at`] once the question is open: every step that asks
    /// another, a bound's projection normalized included, finds it asked.
    fn decide(
        &mut self,
        ty: &SolverType,
        trait_: TraitDeclId,
        args: &WrittenArgs,
        subject: Option<&SolverType>,
    ) -> Verdict {
        let program = self.program;
        let trait_def = program.traits.get(&trait_);
        if trait_def.is_some_and(|def| def.holds_for_all) {
            return Verdict::Holds(Holds::default());
        }
        // A projection a pin or an impl answers is that answer, which holds
        // more than the bounds on the projection say.
        if matches!(ty, SolverType::Projection { .. }) {
            let read = self.normalized(ty);
            if read != *ty {
                return self.holds_at(&read, trait_, args, subject);
            }
        }
        // Where a rule holds at some instance of the variables, no answer
        // fails; where one fails at some instance, none holds.
        let mut may_hold = is_opaque(ty);
        let mut may_fail = false;
        match withholds(program, self.frame(), trait_, ty) {
            Verdict::Holds(()) => return Verdict::Fails,
            Verdict::Unknown => may_fail = true,
            Verdict::Fails => {}
        }
        let answer = self.decide_by_rules(ty, trait_, args, subject, &mut may_hold, &mut may_fail);
        match answer {
            Verdict::Holds(_) if may_fail => Verdict::Unknown,
            Verdict::Fails if may_hold => Verdict::Unknown,
            Verdict::Holds(_) | Verdict::Fails | Verdict::Unknown => answer,
        }
    }

    /// [`Self::decide`]'s rules in order, the first to answer deciding: `ty`'s
    /// own level, then the levels past it in the order a call visits them. A
    /// reference visits its pointee's own level before the reference to the
    /// pointee's base: `&N`, `N`, `&B`, `B`.
    fn decide_by_rules(
        &mut self,
        ty: &SolverType,
        trait_: TraitDeclId,
        args: &WrittenArgs,
        subject: Option<&SolverType>,
        may_hold: &mut bool,
        may_fail: &mut bool,
    ) -> Verdict {
        let program = self.program;
        let pointee = pointee_answering(program, trait_, ty);
        if let Some(answer) = self.decide_at_level(ty, trait_, args, subject, may_hold) {
            return answer;
        }
        if let Some(inner) = pointee
            && stated_base(program, inner).is_some()
            && let Some(answer) = self.decide_at_level(inner, trait_, args, None, may_hold)
        {
            return answer;
        }
        // The base's levels are every level left, the pointee's base among
        // them, so its answer, a tie included, is the last word.
        if self.at_itself.as_ref() != Some(ty)
            && let Some((newtype, base, asked)) =
                newtype_base_through_ref(program, self.frame(), ty)
        {
            if program.hash == Some(trait_) {
                match written_comparison_reaches(program, self.frame(), newtype) {
                    Verdict::Holds(()) => return Verdict::Fails,
                    Verdict::Unknown => *may_fail = true,
                    Verdict::Fails => {}
                }
            }
            return self
                .holds_at(&asked, trait_, args, subject.or(Some(ty)))
                .map(|held| held.inherited_by(&base, newtype, args));
        }
        match pointee {
            Some(inner) => self.holds(inner, trait_, args),
            None => Verdict::Fails,
        }
    }

    /// The rules that answer at `ty` itself, before any level past it. `None`
    /// where nothing answers there, so the next level is asked; impls tied
    /// there answer that the bound fails, as `rank` stops at the level.
    fn decide_at_level(
        &mut self,
        ty: &SolverType,
        trait_: TraitDeclId,
        args: &WrittenArgs,
        subject: Option<&SolverType>,
        may_hold: &mut bool,
    ) -> Option<Verdict> {
        let program = self.program;
        let trait_def = program.traits.get(&trait_);
        let on_ref = trait_def.map_or(RefRule::default(), |def| def.on_ref);
        if matches!(ty, SolverType::Ref { .. }) && on_ref == RefRule::Always {
            return Some(Verdict::Holds(Holds::default()));
        }
        if let Some(holds) = never_holds(program, self.frame(), ty, trait_) {
            return Some(Verdict::Holds(holds));
        }
        let env = self.env;
        if let Some(index) = ty.bounded_at()
            && let Some(bounds) = env.param_bounds.get(index as usize)
        {
            match self.any_bound_answers(ty, bounds, trait_, args) {
                Verdict::Holds(()) => return Some(Verdict::Holds(Holds::default())),
                Verdict::Unknown => *may_hold = true,
                Verdict::Fails => {}
            }
        }
        // A projection satisfies what its trait declares of the associated
        // type, by the declaration alone, at the arguments it reaches the
        // trait at.
        if let SolverType::Projection { .. } = ty {
            match self.declared_of(ty, trait_, args) {
                Verdict::Holds(()) => return Some(Verdict::Holds(Holds::default())),
                Verdict::Unknown => *may_hold = true,
                Verdict::Fails => {}
            }
        }
        if let Some(head) = fact_head(program, ty)
            && let Some(fact) = program.facts.get(&(head, trait_))
        {
            return Some(Verdict::Holds(Holds {
                requests: vec![DerivationRequest {
                    ty: ty.clone(),
                    trait_,
                    structural: false,
                }],
                assoc: Member::of_fact(program, fact, ty),
                inherited: Inherited::Own,
            }));
        }
        // Only an impl of `trait_` itself answers. One of a subtrait owes an
        // impl of `trait_` beside it, and where that is missing the subtrait's
        // impl is the error, not this answer.
        // They are tried in the order `rank` prefers them, so what the answer
        // binds is what the impl selection picks binds: `impl Out for &Plain`
        // before `impl<T: Tagged> Out for &T`. The impls answering at the first
        // precedence any does are what `rank` reads: two at one argument list
        // tie, which leaves the bound with no impl to answer it, as a call
        // reports; at two lists they are an overload set, which holds with no
        // one member. One not yet known leaves which impl answers, and so what
        // it binds, unknown.
        let mut impls: Vec<(ImplId, &ImplDef)> = program.impls_for(trait_, ty).collect();
        impls.sort_by_key(|(_, def)| precedence(def));
        // Each impl not refuted at the first precedence any answers at:
        // whether it is a marker, which asks for a body another impl there
        // already gives, and the argument list it answers at.
        let mut answers: Vec<(bool, Option<WrittenArgs>, Verdict)> = Vec::new();
        let mut answered_at = None;
        for (id, def) in impls {
            if subject.is_some() && program.not_inherited.contains(&id) {
                continue;
            }
            let at = precedence(def);
            if answered_at.is_some_and(|answered| answered != at) {
                break;
            }
            // A default reads `Self` as the type asked about, which a newtype
            // inheriting this impl is.
            let asked = program.args_at(trait_, args, subject.unwrap_or(ty));
            let (answered, this) =
                match self.answers_at_itself(id, def, ty, &asked, OpenArguments::Unbound) {
                    // The bound's arguments are what the impl must answer at.
                    // Selection asks without this gate.
                    Verdict::Holds(answer) => (
                        Some(program.effective_args(trait_, &answer.args.trait_args, ty)),
                        answers_args(program, def, ty, subject, &answer.args.trait_args, args)
                            .map(|()| answer.holds),
                    ),
                    Verdict::Fails => (None, Verdict::Fails),
                    Verdict::Unknown => (None, Verdict::Unknown),
                };
            if this != Verdict::Fails {
                answered_at = Some(at);
                answers.push((def.origin == ImplOrigin::Marker, answered, this));
            }
        }
        if answers
            .iter()
            .any(|(marker, _, answer)| !marker && matches!(answer, Verdict::Holds(_)))
        {
            answers.retain(|(marker, _, _)| !marker);
        }
        let held = |answers: &[(bool, Option<WrittenArgs>, Verdict)]| {
            answers
                .iter()
                .all(|(_, _, answer)| matches!(answer, Verdict::Holds(_)))
        };
        match <[_; 1]>::try_from(answers) {
            Ok([(_, _, answer)]) => Some(answer),
            Err(answers) if answers.is_empty() => None,
            Err(answers) if !held(&answers) => Some(Verdict::Unknown),
            Err(answers) if answers.iter().all(|(_, at, _)| *at == answers[0].1) => {
                Some(Verdict::Fails)
            }
            Err(answers) => Some(Verdict::Holds(Holds {
                requests: (answers.into_iter())
                    .flat_map(|(_, _, answer)| match answer {
                        Verdict::Holds(held) => held.requests,
                        Verdict::Fails | Verdict::Unknown => unreachable!("every answer held"),
                    })
                    .collect(),
                ..Holds::default()
            })),
        }
    }

    /// [`Self::impl_answers`] at `ty`'s own level: a bound the impl puts on `ty`
    /// holds only of `ty` itself, not of its newtype base, so a blanket whose
    /// bound only the base carries counts at the base's level, where an impl
    /// of the base outranks it. Selection and `holds` both try an impl so.
    fn answers_at_itself(
        &mut self,
        id: ImplId,
        def: &ImplDef,
        ty: &SolverType,
        asked: &ParamArgs,
        open: OpenArguments,
    ) -> Verdict<Answer> {
        let outer = self.at_itself.replace(ty.clone());
        let answer = self.impl_answers(id, def, ty, asked, open);
        self.at_itself = outer;
        answer
    }

    /// Whether one impl applies to `ty`: its target and its trait reference
    /// match, and every bound holds of what the match bound. `asked` is what
    /// the question writes at each of the trait's parameters, `None` where it
    /// leaves one open. A parameter only the trait reference names, as `G` in
    /// `impl<G: Back> Shown<G> for G::T`, is bound by the arguments asked.
    fn impl_answers(
        &mut self,
        id: ImplId,
        def: &ImplDef,
        ty: &SolverType,
        asked: &ParamArgs,
        open_arguments: OpenArguments,
    ) -> Verdict<Answer> {
        let program = self.program;
        let Some(implemented) = def.trait_ else {
            return Verdict::Fails;
        };
        // A value blanket answers no reference; `&T` reaches it through the
        // pointee.
        let value_blanket = matches!(def.target, SolverType::Param(_));
        if value_blanket && matches!(ty, SolverType::Ref { .. }) {
            return Verdict::Fails;
        }
        let Some(TargetMatch {
            mut bindings,
            mut deferred,
            mut unifier,
            left_to_the_call,
            through,
        }) = self.match_impl(def, ty, asked, UnwrittenArgs::LeftToTheCall)
        else {
            return Verdict::Fails;
        };
        // A check failing where the match left a part undecided may have failed
        // for that part alone, and so may one asked without the binding a pin
        // of an answer not yet known would supply. Any other failure fails at
        // every instance, whatever else is not yet known.
        let mut after_unknown = unifier.undecided;
        let mut refutation_assumes = unifier.undecided;
        if !through || self.projections_refuted(&deferred, &bindings, &mut unifier) {
            return refuted(refutation_assumes);
        }
        let yielded = if def.origin == ImplOrigin::Written || program.hash != Some(implemented) {
            Verdict::Fails
        } else {
            written_comparison_reaches(program, self.frame(), ty)
        };
        match any_of([
            reached_by(
                program,
                self.frame(),
                implemented,
                ty,
                def.origin.yields_to(),
            ),
            yielded,
        ]) {
            Verdict::Holds(()) => return refuted(refutation_assumes),
            Verdict::Unknown => after_unknown = true,
            Verdict::Fails => {}
        }
        let mut requests = match def.origin {
            ImplOrigin::Written => Vec::new(),
            ImplOrigin::Derived | ImplOrigin::Marker | ImplOrigin::Paired => {
                vec![DerivationRequest {
                    ty: ty.clone(),
                    trait_: implemented,
                    // The `==` a written `cmp` gives calls `cmp`, a marker's
                    // included.
                    structural: program
                        .traits
                        .get(&implemented)
                        .is_some_and(|t| t.structural)
                        && match eq_from_cmp(program, self.frame(), implemented, ty) {
                            Verdict::Holds(()) => false,
                            Verdict::Fails => true,
                            // What the body owes is not known yet.
                            Verdict::Unknown => {
                                after_unknown = true;
                                true
                            }
                        },
                }]
            }
        };
        let pins_on = |index: usize| {
            def.params
                .iter()
                .flat_map(ParamDef::pins)
                .filter(move |(_, pinned)| pinned.mentions_param(index as u32))
        };
        // A bound may name a parameter only a pin supplies, wherever the
        // header writes the two, so the pins bind before any bound is asked.
        let from_pin: Vec<bool> = bindings.iter().map(Option::is_none).collect();
        if !self.settle_bindings(def, &mut bindings, &mut deferred, &mut unifier) {
            return refuted(refutation_assumes || unifier.undecided);
        }
        // One they leave open may yet be bound by the answer to the bound
        // carrying its pin, so it waits for the bound ones.
        let (bound, open): (Vec<usize>, Vec<usize>) =
            (0..def.params.len()).partition(|&index| bindings[index].is_some());
        for index in bound.into_iter().chain(open) {
            let param = &def.params[index];
            // Only a pin on a member channel descends into the type's members;
            // any other associated type is no part of it.
            let through_member = from_pin[index]
                && pins_on(index).any(|(assoc, _)| program.member_channels.contains(&assoc));
            // One the answers leave unbound reads a projection off a
            // parameter, and is bound at monomorphization with its bound
            // (WEP 2026-03-14).
            let Some(binding) = bindings[index].clone() else {
                if param.bounds.is_empty()
                    || pins_on(index).next().is_some()
                    || left_to_the_call[index]
                {
                    continue;
                }
                return refuted(refutation_assumes);
            };
            let elements: Vec<SolverType> = match binding {
                Binding::One(ty) => vec![unifier.resolve(&ty)],
                Binding::Pack(elems) => {
                    (elems.iter().map(|e| unifier.resolve(e).any_step())).collect()
                }
            };
            // The marker owes no body, so its answer's requests are dropped.
            if param.copyable
                && let Some(copyable) = program.copyable
            {
                for element in &elements {
                    self.member_next = through_member;
                    match self.holds(
                        &peel_newtypes(program, self.frame(), element),
                        copyable,
                        &WrittenArgs::default(),
                    ) {
                        Verdict::Holds(_) => {}
                        Verdict::Fails => return refuted(refutation_assumes),
                        Verdict::Unknown => after_unknown = true,
                    }
                }
            }
            for bound in &param.bounds {
                for element in &elements {
                    // The bound writes its arguments in the impl's own
                    // parameter space, so `T: Add<U>` under `U = String` asks
                    // about `Add<String>` and not about `Add<U>`.
                    // One naming a parameter left to the call is asked at a
                    // variable there: the call's inference settles it, and no
                    // impl at any argument refutes the block now.
                    let asks_call_var = Cell::new(false);
                    let at_call = |query: &mut Self,
                                   arg: &SolverType,
                                   bindings: &[Option<Binding>],
                                   unifier: &Unifier| {
                        query
                            .at_bindings(arg, bindings, unifier)
                            .unwrap_or_else(|| {
                                arg.map_params(&|i| {
                                    let own = bindings[i as usize].as_ref().map(Binding::as_type);
                                    own.or_else(|| {
                                        let owed = open_arguments == OpenArguments::OwedByTheCall
                                            && left_to_the_call[i as usize];
                                        owed.then(|| {
                                            asks_call_var.set(true);
                                            unifier.mint(i)
                                        })
                                    })
                                })
                                .map_or_else(|| arg.clone(), |ty| unifier.resolve(&ty))
                            })
                    };
                    let args: WrittenArgs = (bound.args.iter())
                        .map(|arg| at_call(self, arg, &bindings, &unifier))
                        .collect();
                    self.member_next = through_member;
                    match self.holds(element, bound.trait_, &args) {
                        Verdict::Holds(answer) => {
                            let met = self.meets_members(
                                bound,
                                element,
                                &args,
                                &answer,
                                &at_call,
                                &mut bindings,
                                &mut deferred,
                                &mut unifier,
                            );
                            requests.extend(answer.requests);
                            match met {
                                Verdict::Holds(owed) => requests.extend(owed),
                                Verdict::Fails => return refuted(refutation_assumes),
                                Verdict::Unknown if asks_call_var.get() && !element.is_open() => {}
                                Verdict::Unknown => after_unknown = true,
                            }
                        }
                        Verdict::Fails => return refuted(refutation_assumes),
                        // Which instance of the call's variable holds is the
                        // call's to settle and owe: on a closed subject the
                        // block applies, its trait arguments open.
                        Verdict::Unknown if asks_call_var.get() && !element.is_open() => {}
                        Verdict::Unknown => {
                            after_unknown = true;
                            refutation_assumes |= !bound.pins().is_empty();
                        }
                    }
                }
            }
        }
        // No bound on the parameters answers for a member projected off one,
        // so a derivation asks each at the instance.
        if def.origin == ImplOrigin::Derived
            && let SolverType::Decl(head, args) = ty
            && let Some(decl) = program.declarations.get(head)
        {
            for member in decl.projected_members_at(args, &program.projecting) {
                let member = self.normalized(&member);
                self.member_next = true;
                match self.holds(&member, implemented, &WrittenArgs::default()) {
                    Verdict::Holds(answer) => requests.extend(answer.requests),
                    Verdict::Fails => return refuted(refutation_assumes),
                    Verdict::Unknown => after_unknown = true,
                }
            }
        }
        // A projection may name a parameter only a later pin binds, so each is
        // read in full once every answer has bound what it binds, and so is a
        // closure bound on one. Fitting a closure bound meets projections of its
        // own, so the projections are read after it.
        if !self.fits_fn_bounds(def, &mut bindings, &mut deferred, &mut unifier)
            || !self.projections_met(&deferred, &bindings, &mut unifier)
        {
            return refuted(refutation_assumes || unifier.undecided);
        }
        // An impl applying only at some instances of the question's variables
        // answers only there.
        if after_unknown || unifier.constrains() {
            return Verdict::Unknown;
        }
        let matched = unifier.resolve_bindings(&bindings);
        let assoc = program
            .assoc_bindings
            .get(&id)
            .into_iter()
            .flatten()
            .map(|(assoc, binding)| {
                let member = Member {
                    binding: binding.clone(),
                    matched: matched.clone(),
                    receiver: None,
                };
                (*assoc, member)
            })
            .collect();
        let mut open = false;
        let trait_args = def.trait_args.map(|arg| {
            self.at_bindings(arg, &bindings, &unifier)
                .unwrap_or_else(|| {
                    open = true;
                    arg.clone()
                })
        });
        Verdict::Holds(Answer {
            holds: Holds {
                requests,
                assoc,
                inherited: Inherited::Own,
            },
            args: AppliedArgs { trait_args, open },
        })
    }

    /// Whether `answer`, to `bound` on `subject` at `args`, has the associated
    /// types `bound` asks for, and what answering that asks to be derived. The
    /// member is what the answer binds, or, for a type only the bounds in force
    /// describe, the projection off it as they state it: one stating another
    /// member, or none, is refuted. Any other answer binding nothing is not: a
    /// variable is judged by the call that settles it, and a rule answering
    /// without an impl (a trait every type holds) has no member to read. A pin
    /// naming a parameter still unbound binds it from the member. `at_call`
    /// reads an argument the bound writes at what the parameters bind so far.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a separate input of one check"
    )]
    fn meets_members(
        &mut self,
        bound: &ParamBound,
        subject: &SolverType,
        args: &WrittenArgs,
        answer: &Holds,
        at_call: &dyn Fn(&mut Self, &SolverType, &[Option<Binding>], &Unifier) -> SolverType,
        bindings: &mut [Option<Binding>],
        deferred: &mut Vec<(SolverType, SolverType)>,
        unifier: &mut Unifier,
    ) -> Verdict<Vec<DerivationRequest>> {
        let asked = ParamBound::new(bound.trait_, args.clone());
        let mut requests = Vec::new();
        let mut unknown = false;
        for member in &bound.members {
            for at in self.program.args_reaching(&asked, member.trait_, subject) {
                let inherited;
                let answer = if member.trait_ == bound.trait_ && at == *args {
                    answer
                } else {
                    match self.holds(subject, member.trait_, &at) {
                        Verdict::Holds(held) => {
                            inherited = held;
                            &inherited
                        }
                        Verdict::Fails => return Verdict::Fails,
                        Verdict::Unknown => {
                            unknown = true;
                            continue;
                        }
                    }
                };
                let Some(actual) =
                    self.member_of(subject, member.trait_, &at, member.assoc, answer)
                else {
                    continue;
                };
                let on_member = match &member.asks {
                    Asked::Pin(ty) => {
                        let met = if let Some(expected) = self.at_bindings(ty, bindings, unifier) {
                            unifier.unify(&expected, &actual)
                        } else {
                            let from = deferred.len();
                            match_target(ty, &actual, bindings, deferred, unifier)
                                && !self.projections_refuted(&deferred[from..], bindings, unifier)
                        };
                        if !met {
                            return Verdict::Fails;
                        }
                        continue;
                    }
                    Asked::Bounds(on_member) => on_member,
                };
                let actual = unifier.resolve(&actual);
                for asked in on_member {
                    let args = asked.args.map(|arg| at_call(self, arg, bindings, unifier));
                    let met = match self.holds(&actual, asked.trait_, &args) {
                        Verdict::Holds(held) => {
                            let met = self.meets_members(
                                asked, &actual, &args, &held, at_call, bindings, deferred, unifier,
                            );
                            requests.extend(held.requests);
                            met
                        }
                        Verdict::Fails => Verdict::Fails,
                        Verdict::Unknown => Verdict::Unknown,
                    };
                    match met {
                        Verdict::Holds(owed) => requests.extend(owed),
                        Verdict::Fails => return Verdict::Fails,
                        Verdict::Unknown => unknown = true,
                    }
                }
            }
        }
        if unknown {
            Verdict::Unknown
        } else {
            Verdict::Holds(requests)
        }
    }

    /// Whether one of `bounds` in force on `subject` answers `trait_` at
    /// `args`. A bound reads a projection the program answers as what it
    /// binds: `U: Conv<Self::Item>` in `impl Ints` is `U: Conv<i32>`.
    fn any_bound_answers(
        &mut self,
        subject: &SolverType,
        bounds: &[ParamBound],
        trait_: TraitDeclId,
        args: &WrittenArgs,
    ) -> Verdict<()> {
        let program = self.program;
        any_of(bounds.iter().map(|bound| {
            let read = bound.args.map(|arg| self.normalized(arg));
            let bound = ParamBound::new(bound.trait_, read);
            bound_answers(program, subject, &bound, trait_, args)
        }))
    }

    /// Whether what `projection`'s trait declares of its associated type, or
    /// what a bound in force on its base asks of it, answers `trait_` at
    /// `args`. Reached at the instance its base's bounds name, it holds only
    /// where each instance they name answers.
    fn declared_of(
        &mut self,
        projection: &SolverType,
        trait_: TraitDeclId,
        args: &WrittenArgs,
    ) -> Verdict<()> {
        let SolverType::Projection {
            base,
            trait_: of,
            trait_args,
            assoc,
            args: own,
        } = projection
        else {
            unreachable!("only a projection declares bounds of its own");
        };
        let program = self.program;
        let instances = self.instances_named(base, *of, trait_args.as_ref());
        // No instance named is one the bounds leave unsaid, which answers
        // nothing.
        if instances.is_empty() {
            return Verdict::Fails;
        }
        let mut answer = Verdict::Holds(());
        for instance in instances {
            let bounds = program.assoc_bounds_at(*of, *assoc, &instance, base, own);
            let declared = self.any_bound_answers(projection, &bounds, trait_, args);
            let asked = (self
                .asked_of_member(base, *of, &instance, *assoc)
                .into_iter())
            .map(|(reached, bounds)| {
                match self.any_bound_answers(projection, &bounds, trait_, args) {
                    Verdict::Holds(()) => reached,
                    unmet => unmet,
                }
            });
            match any_of(std::iter::once(declared).chain(asked)) {
                Verdict::Holds(()) => {}
                Verdict::Unknown => answer = Verdict::Unknown,
                Verdict::Fails => return Verdict::Fails,
            }
        }
        answer
    }

    /// What the bounds in force on `base` ask of `trait_`'s `assoc` at
    /// `instance`, each with whether the bound asking it reaches that instance.
    fn asked_of_member(
        &mut self,
        base: &SolverType,
        trait_: TraitDeclId,
        instance: &ParamArgs,
        assoc: AssocId,
    ) -> Vec<(Verdict<()>, Vec<ParamBound>)> {
        let program = self.program;
        let at = program.written(trait_, instance);
        let mut asked = Vec::new();
        for bound in self.bounds_in_force(base) {
            for reached in program.bounds_implied(&bound, base) {
                for member in &reached.members {
                    let Asked::Bounds(bounds) = &member.asks else {
                        continue;
                    };
                    if (member.trait_, member.assoc) != (trait_, assoc) {
                        continue;
                    }
                    match self.any_bound_answers(base, std::slice::from_ref(&reached), trait_, &at)
                    {
                        Verdict::Fails => {}
                        reaches => asked.push((reaches, bounds.clone())),
                    }
                }
            }
        }
        asked
    }

    /// What the bounds in force on `base` pin `trait_`'s `assoc` to, those
    /// reaching the trait at `args` alone where it is given: `None` where they
    /// pin none, or disagree.
    fn stated_pin(
        &mut self,
        base: &SolverType,
        trait_: TraitDeclId,
        assoc: AssocId,
        args: Option<&WrittenArgs>,
    ) -> Option<SolverType> {
        let program = self.program;
        let mut stated: Option<SolverType> = None;
        for bound in self.bounds_in_force(base) {
            for reached in program.bounds_implied(&bound, base) {
                for member in &reached.members {
                    let Asked::Pin(ty) = &member.asks else {
                        continue;
                    };
                    if (member.trait_, member.assoc) != (trait_, assoc)
                        || args.is_some_and(|args| {
                            bound_answers(program, base, &reached, trait_, args)
                                != Verdict::Holds(())
                        })
                    {
                        continue;
                    }
                    if stated.as_ref().is_some_and(|other| other != ty) {
                        return None;
                    }
                    stated = Some(ty.clone());
                }
            }
        }
        stated
    }

    /// The bounds in force on `ty`: a parameter's by the frame, a projection's
    /// by its trait's declaration and by the bounds on its base. A projection
    /// reaching its trait at several instances has none that is one of them.
    fn bounds_in_force(&mut self, ty: &SolverType) -> Vec<ParamBound> {
        let program = self.program;
        match ty {
            SolverType::Param(index) | SolverType::Pack(index) | SolverType::Element(index, _) => {
                (self.env.param_bounds)
                    .get(*index as usize)
                    .cloned()
                    .unwrap_or_default()
            }
            SolverType::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => {
                let instances = self.instances_named(base, *trait_, trait_args.as_ref());
                let [instance] = &instances[..] else {
                    return Vec::new();
                };
                let mut bounds = program.assoc_bounds_at(*trait_, *assoc, instance, base, args);
                for (reached, asked) in self.asked_of_member(base, *trait_, instance, *assoc) {
                    if reached == Verdict::Holds(()) {
                        bounds.extend(asked);
                    }
                }
                bounds
            }
            SolverType::Decl(..)
            | SolverType::MappedPack(..)
            | SolverType::Ref { .. }
            | SolverType::Tuple(_)
            | SolverType::OpenRow(_)
            | SolverType::Var(_) => Vec::new(),
        }
    }

    /// The instances of `trait_` a projection off `base` names, one argument
    /// per its parameter: the one at `written` where it writes the arguments.
    /// Else off a parameter, those its bounds reach the trait at, none where
    /// they reach it only through an edge they leave unsaid; off anything
    /// else, the trait's defaults, as a bare bound asks.
    fn instances_named(
        &self,
        base: &SolverType,
        trait_: TraitDeclId,
        written: Option<&WrittenArgs>,
    ) -> Vec<ParamArgs> {
        let program = self.program;
        if let Some(at) = written {
            return vec![program.args_at(trait_, at, base)];
        }
        let Some(index) = base.bounded_at() else {
            return vec![program.args_at(trait_, &WrittenArgs::default(), base)];
        };
        let mut instances = Vec::new();
        for bound in self
            .env
            .param_bounds
            .get(index as usize)
            .into_iter()
            .flatten()
        {
            for written in program.args_reaching(bound, trait_, base) {
                let instance = program.args_at(trait_, &written, base);
                if !instances.contains(&instance) {
                    instances.push(instance);
                }
            }
        }
        instances
    }

    /// What `answer`, `subject`'s `trait_` at `args`, binds `assoc` to: the
    /// impl's member, or for a parameter or a projection what the bounds in
    /// force at those arguments pin, the projection itself where they pin none.
    /// `None` where an answer binding nothing has no member to read.
    fn member_of(
        &mut self,
        subject: &SolverType,
        trait_: TraitDeclId,
        args: &WrittenArgs,
        assoc: AssocId,
        answer: &Holds,
    ) -> Option<SolverType> {
        if let Some(member) = answer.assoc_at(assoc, &[]) {
            return Some(self.normalized(&member));
        }
        if !subject.answers_by_bounds() || subject.is_open() {
            return None;
        }
        let program = self.program;
        Some(match self.stated_pin(subject, trait_, assoc, Some(args)) {
            Some(pin) => self.normalized(&pin),
            None => SolverType::Projection {
                base: Box::new(subject.clone()),
                trait_,
                trait_args: program.filled_args(trait_, args, subject),
                assoc,
                args: TypeList::default(),
            },
        })
    }

    /// `def`'s target matched against `ty`, then its trait arguments against
    /// `asked` and its closure bounds against what they hold, binding each
    /// parameter that any of them places. `None` where any of them misses.
    /// A parameter only a trait argument names that `asked` leaves open is
    /// left to the call.
    fn match_impl(
        &mut self,
        def: &ImplDef,
        ty: &SolverType,
        asked: &ParamArgs,
        defaults: UnwrittenArgs,
    ) -> Option<TargetMatch> {
        // Counted from the outermost question, whose own matches may be open.
        let depth = u32::try_from(self.open()).expect("fewer than 2^32 open questions");
        let mut unifier = Unifier::new(depth);
        // A variable may yet be a reference.
        unifier.undecided =
            matches!(def.target, SolverType::Param(_)) && matches!(ty, SolverType::Var(_));
        let mut bindings: Vec<Option<Binding>> = vec![None; def.params.len()];
        let mut deferred = Vec::new();
        if !match_target(&def.target, ty, &mut bindings, &mut deferred, &mut unifier) {
            return None;
        }
        // A parameter the trait reference alone determines, `impl<U> Tr<U>
        // for X`, is what the bound asks at its position. An argument the
        // reference leaves unwritten is left to the call, unless `defaults`
        // says it is the trait's default at the target.
        let offered = self.program.per_param(def.trait_, &def.trait_args);
        let offered = match def.trait_ {
            Some(trait_) if defaults == UnwrittenArgs::Defaulted => {
                self.program.filled(trait_, offered, &def.target)
            }
            _ => offered,
        };
        let mut left_to_the_call = vec![false; def.params.len()];
        for (at, offer) in offered.iter().enumerate() {
            let Some(offer) = offer else {
                continue;
            };
            match asked.get(at).and_then(Option::as_ref) {
                Some(ask) => {
                    if !match_target(offer, ask, &mut bindings, &mut deferred, &mut unifier) {
                        return None;
                    }
                }
                // A selection asking no argument there leaves what only that
                // argument names to the call's own inference.
                None => {
                    for (index, open) in left_to_the_call.iter_mut().enumerate() {
                        *open |= offer.mentions_param(index as u32);
                    }
                }
            }
        }
        if !self.fits_fn_bounds(def, &mut bindings, &mut deferred, &mut unifier) {
            return None;
        }
        let through = self.bound_through_projections(&mut deferred, &mut bindings, &mut unifier);
        Some(TargetMatch {
            bindings,
            deferred,
            unifier,
            left_to_the_call,
            through,
        })
    }

    /// Bind each parameter only a pin names, `U` in `impl<T: Tr<Out = U>, U>`,
    /// from the pinned member at what the pinned parameter binds, and fit each
    /// closure-bound parameter a pin binds, until neither binds more; whether
    /// every fit holds. A pin whose member does not match binds nothing: the
    /// impl's bounds judge it, not its binding.
    fn settle_bindings(
        &mut self,
        def: &ImplDef,
        bindings: &mut Vec<Option<Binding>>,
        deferred: &mut Vec<(SolverType, SolverType)>,
        unifier: &mut Unifier,
    ) -> bool {
        let bound = |bindings: &[Option<Binding>]| bindings.iter().flatten().count();
        loop {
            let before = bound(bindings);
            for (index, param) in def.params.iter().enumerate() {
                let base = SolverType::Param(index as u32);
                let pinned =
                    (param.bounds.iter()).flat_map(|bound| self.program.pinned_off(bound, &base));
                for (projection, ty) in pinned.collect::<Vec<_>>() {
                    if self.at_bindings(&ty, bindings, unifier).is_some() {
                        continue;
                    }
                    let Some(member) = self.at_bindings(&projection, bindings, unifier) else {
                        continue;
                    };
                    let mut tried = (bindings.clone(), deferred.clone(), unifier.clone());
                    if match_target(&ty, &member, &mut tried.0, &mut tried.1, &mut tried.2) {
                        (*bindings, *deferred, *unifier) = tried;
                    }
                }
            }
            if !self.fits_fn_bounds(def, bindings, deferred, unifier) {
                return false;
            }
            if bound(bindings) == before {
                return true;
            }
        }
    }

    /// [`fits_fn_bounds`] in this question's environment.
    fn fits_fn_bounds(
        &self,
        def: &ImplDef,
        bindings: &mut [Option<Binding>],
        deferred: &mut Vec<(SolverType, SolverType)>,
        unifier: &mut Unifier,
    ) -> bool {
        fits_fn_bounds(self.program, self.frame(), def, bindings, deferred, unifier)
    }

    /// Bind the parameters only a deferred projection's arguments name, from
    /// the type it met: once its base is bound, `G::Of<E>` reads as the member
    /// it names with `E` still open (`Boxed<E>`), which that type then matches.
    /// One binding can unlock another projection's base, so this repeats until
    /// nothing binds. False where a member does not match.
    fn bound_through_projections(
        &mut self,
        deferred: &mut Vec<(SolverType, SolverType)>,
        bindings: &mut [Option<Binding>],
        unifier: &mut Unifier,
    ) -> bool {
        loop {
            let mut bound_any = false;
            for (projection, met) in mem::take(deferred) {
                match self.bound_through(&projection, &met, bindings, unifier) {
                    Through::Bound(nested) => {
                        bound_any = true;
                        deferred.extend(nested);
                    }
                    Through::Open => deferred.push((projection, met)),
                    Through::Refuted => return false,
                }
            }
            if !bound_any {
                return true;
            }
        }
    }

    /// Match the member `projection` names against `met`, binding what it
    /// leaves open. The member holds the caller's parameters through what the
    /// bindings hold, so the open ones move past every caller index, and a
    /// caller's parameter matches only itself.
    fn bound_through(
        &mut self,
        projection: &SolverType,
        met: &SolverType,
        bindings: &mut [Option<Binding>],
        unifier: &mut Unifier,
    ) -> Through {
        let SolverType::Projection { base, .. } = projection else {
            unreachable!("only a projection is deferred");
        };
        let met = self.normalized(&unifier.resolve(met));
        // A projection the normalizer leaves standing reads off a caller's
        // parameter, which names no type yet: the impl's projection of the
        // same member meets it argument for argument, its base among them.
        let off_caller = projection_parts(projection, &met).is_some();
        if (!off_caller && self.at_bindings(base, bindings, unifier).is_none())
            || self.at_bindings(projection, bindings, unifier).is_some()
        {
            return Through::Open;
        }
        for binding in bindings.iter_mut().flatten() {
            *binding = unifier.resolved(binding);
        }
        // The member's parameters move past the caller's, where no variable
        // standing for one is minted, so a match meeting a variable is left to
        // the instance.
        if met.is_open() || bindings.iter().flatten().any(|b| b.as_type().is_open()) {
            unifier.undecided = true;
            return Through::Open;
        }
        let past = bindings
            .iter()
            .flatten()
            .map(|binding| params_past(&binding.as_type()))
            .fold(
                params_past(&met).max(self.env.param_bounds.len() as u32),
                u32::max,
            );
        let open = projection.map_params(&|i| {
            Some(match bindings.get(i as usize)? {
                Some(binding) => binding.as_type(),
                None => SolverType::Param(past + i),
            })
        });
        let member = self.normalized(&open.expect("every parameter maps"));
        let mut slots: Vec<Option<Binding>> = (0..past)
            .map(|caller| Some(Binding::One(SolverType::Param(caller))))
            .chain(bindings.iter().cloned())
            .collect();
        let mut nested = Vec::new();
        // Neither side holds a variable, so the match binds none.
        let mut closed = Unifier::standalone();
        let matched = match projection_parts(&member, &met) {
            Some(parts) => parts.into_iter().all(|(ours, theirs)| {
                match_target(ours, theirs, &mut slots, &mut nested, &mut closed)
            }),
            None if matches!(member, SolverType::Projection { .. }) => return Through::Open,
            None => match_target(&member, &met, &mut slots, &mut nested, &mut closed),
        };
        if !matched {
            return Through::Refuted;
        }
        // A projection nested in the member names the impl's parameters only
        // when it mentions no caller's.
        let nested: Option<Vec<(SolverType, SolverType)>> = nested
            .into_iter()
            .map(|(projection, met)| {
                Some((
                    projection.map_params(&|i| i.checked_sub(past).map(SolverType::Param))?,
                    met,
                ))
            })
            .collect();
        let Some(nested) = nested else {
            return Through::Open;
        };
        for (binding, slot) in bindings.iter_mut().zip(slots.split_off(past as usize)) {
            *binding = slot;
        }
        Through::Bound(nested)
    }

    /// Whether a projection a match met, readable at `bindings` already, holds
    /// something other than what it was matched against.
    fn projections_refuted(
        &mut self,
        deferred: &[(SolverType, SolverType)],
        bindings: &[Option<Binding>],
        unifier: &mut Unifier,
    ) -> bool {
        deferred.iter().any(|(projection, met)| {
            self.projection_holds(projection, met, bindings, unifier) == Some(false)
        })
    }

    /// Whether each projection a match met holds what it was matched against,
    /// read at `bindings`.
    fn projections_met(
        &mut self,
        deferred: &[(SolverType, SolverType)],
        bindings: &[Option<Binding>],
        unifier: &mut Unifier,
    ) -> bool {
        deferred.iter().all(|(projection, met)| {
            self.projection_holds(projection, met, bindings, unifier) == Some(true)
        })
    }

    /// Whether `projection` read at `bindings` is `met`; `None` where it names
    /// a parameter still unbound.
    fn projection_holds(
        &mut self,
        projection: &SolverType,
        met: &SolverType,
        bindings: &[Option<Binding>],
        unifier: &mut Unifier,
    ) -> Option<bool> {
        let expected = self.at_bindings(projection, bindings, unifier)?;
        let met = self.normalized(&unifier.resolve(met));
        Some(unifier.unify(&expected, &met))
    }

    /// `ty`, written in an impl's parameter space, at what the match bound
    /// each parameter to, normalized there. `None` where it names a parameter
    /// the match left unbound.
    fn at_bindings(
        &mut self,
        ty: &SolverType,
        bindings: &[Option<Binding>],
        unifier: &Unifier,
    ) -> Option<SolverType> {
        let bound = ty.map_params(&|i| bindings.get(i as usize)?.as_ref().map(Binding::as_type))?;
        Some(self.normalized(&unifier.resolve(&bound)))
    }

    /// `read`, what `projection` states, normalized while `projection` is
    /// followed. `None` where it is already followed, since an equality or
    /// member leading back to it states nothing for it
    /// (`I: Src<Item = I::Item>`, or `type A = Self::B; type B = Self::A`),
    /// and past [`MAX_QUESTION_DEPTH`].
    fn followed(&mut self, projection: &SolverType, read: &SolverType) -> Option<SolverType> {
        if self.questions.follows(projection) || self.too_deep() {
            return None;
        }
        self.questions.follow(projection.clone());
        let read = self.normalized(read);
        self.questions.followed();
        Some(read)
    }

    /// `ty` with each projection an impl answers replaced by what that impl
    /// binds: `<Ints as Src>::Item` is `i32` under `impl Src for Ints`, and a
    /// family's member is its binding at the projection's arguments. A
    /// projection off a parameter is what the parameter's bounds state for
    /// it at the arguments the projection reaches the trait at, and stays as
    /// written where they state nothing, or disagree: one reached at the
    /// instance its base's bounds name cannot pick between
    /// `C: Conv<i32, Out = A> + Conv<String, Out = B>`.
    fn normalized(&mut self, ty: &SolverType) -> SolverType {
        if !ty.contents().projection {
            return ty.clone();
        }
        match ty {
            SolverType::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => {
                let base = self.normalized(base);
                // Read as written, in the space the pins are written in.
                if base.answers_by_bounds()
                    && let Some(stated) =
                        self.stated_pin(&base, *trait_, *assoc, trait_args.as_ref())
                    && let Some(read) = self.followed(ty, &stated)
                {
                    return read;
                }
                let trait_args = trait_args.as_ref().map(|at| at.map(|a| self.normalized(a)));
                let args: TypeList = args.iter().map(|a| self.normalized(a)).collect();
                let asked = trait_args.clone().unwrap_or_default();
                let member = match self.holds(&base, *trait_, &asked) {
                    Verdict::Holds(held) => held.assoc_at(*assoc, &args),
                    Verdict::Fails | Verdict::Unknown => None,
                };
                match member.and_then(|member| self.followed(ty, &member)) {
                    Some(read) => read,
                    None => SolverType::Projection {
                        base: Box::new(base),
                        trait_: *trait_,
                        trait_args,
                        assoc: *assoc,
                        args,
                    },
                }
            }
            SolverType::Decl(head, args) => {
                SolverType::Decl(*head, args.iter().map(|a| self.normalized(a)).collect())
            }
            SolverType::Tuple(elems) => {
                SolverType::Tuple(elems.iter().map(|e| self.normalized(e)).collect())
            }
            SolverType::Ref { is_mut, inner } => SolverType::Ref {
                is_mut: *is_mut,
                inner: Box::new(self.normalized(inner)),
            },
            SolverType::MappedPack(index, elem) => {
                SolverType::remapped(*index, elem, 0, |elem| Some(self.normalized(elem)))
                    .expect("every element is normalized")
            }
            SolverType::Param(_)
            | SolverType::Pack(_)
            | SolverType::Element(..)
            | SolverType::OpenRow(_)
            | SolverType::Var(_) => ty.clone(),
        }
    }
}

/// Whether an impl of `trait_` at its defaults from one of `origins` names
/// `ty`'s own head and reaches it, whatever its bounds. A derived impl answers
/// only at the defaults, so only an impl there takes its place.
fn reached_by(
    program: &Program,
    asking: Asking<'_>,
    trait_: TraitDeclId,
    ty: &SolverType,
    origins: &[ImplOrigin],
) -> Verdict<()> {
    if origins.is_empty() {
        return Verdict::Fails;
    }
    any_of(
        program
            .impls_from(origins, trait_, ty)
            .filter(|(_, def)| at_self(program, def, trait_, origins))
            .map(|(_, def)| reaches_target(program, asking.clone(), def, ty)),
    )
}

/// Whether `def` is an impl of `trait_` at its defaults from one of `origins`,
/// targeting a declaration.
pub(super) fn at_self(
    program: &Program,
    def: &ImplDef,
    trait_: TraitDeclId,
    origins: &[ImplOrigin],
) -> bool {
    def.trait_ == Some(trait_)
        && origins.contains(&def.origin)
        && matches!(def.target, SolverType::Decl(..))
        && at_defaults(program, def)
}

/// The trait `ty` has none of, whatever answers it: `Ord`, where a written `eq`
/// reaches it alone.
pub(super) fn withheld_at(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
) -> Verdict<TraitDeclId> {
    let Some((eq, ord)) = program.comparisons else {
        return Verdict::Fails;
    };
    row_is(program, asking, ty, eq).map(|()| ord)
}

/// `!` and a newtype over it hold every trait, binding each associated type to
/// `!`, and no impl is written for either (spec-types.md § Trait Bounds on `!`).
fn never_holds(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
    trait_: TraitDeclId,
) -> Option<Holds> {
    if !peels_to_never(program, asking, ty) {
        return None;
    }
    let never = SolverType::Decl(program.never?, TypeList::default());
    let assoc = program.traits[&trait_]
        .assoc_bounds
        .keys()
        .map(|&assoc| {
            let member = Member {
                binding: never.clone(),
                matched: Vec::new(),
                receiver: None,
            };
            (assoc, member)
        })
        .collect();
    Some(Holds {
        requests: Vec::new(),
        assoc,
        inherited: Inherited::Own,
    })
}

/// Whether `ty` is `!` or a newtype over it.
pub(super) fn peels_to_never(program: &Program, asking: Asking<'_>, ty: &SolverType) -> bool {
    is_never(program, &peel_newtypes(program, asking, ty))
}

fn is_never(program: &Program, ty: &SolverType) -> bool {
    program.never.is_some_and(
        |never| matches!(ty, SolverType::Decl(id, args) if *id == never && args.is_empty()),
    )
}

/// Whether `ty` has no `trait_`, as `withheld_at` says, checking the trait
/// before the row: the row scans every impl.
fn withholds(
    program: &Program,
    asking: Asking<'_>,
    trait_: TraitDeclId,
    ty: &SolverType,
) -> Verdict<()> {
    match program.comparisons {
        Some((eq, ord)) if trait_ == ord => row_is(program, asking, ty, eq),
        Some(_) | None => Verdict::Fails,
    }
}

/// The trait only an impl written at `ty` itself answers: [`Program::hash`],
/// where a written comparison reaches `ty`. Neither a derived body nor a
/// newtype's base answers it there.
pub(super) fn written_only_at(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
) -> Verdict<TraitDeclId> {
    let Some(hash) = program.hash else {
        return Verdict::Fails;
    };
    written_comparison_reaches(program, asking, ty).map(|()| hash)
}

/// Whether a written impl of `Eq` or `Ord` reaches `ty`.
fn written_comparison_reaches(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
) -> Verdict<()> {
    let Some((eq, ord)) = program.comparisons else {
        return Verdict::Fails;
    };
    any_of(
        [eq, ord].into_iter().map(|written| {
            reached_by(program, asking.clone(), written, ty, &[ImplOrigin::Written])
        }),
    )
}

/// Which of `Eq` and `Ord` a written impl reaching `ty` implements, `Eq` first.
/// `asking` gives each parameter `ty` names the closure bound it carries.
#[must_use]
pub fn written_comparison(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
) -> Option<TraitDeclId> {
    let (eq, ord) = program.comparisons?;
    [eq, ord].into_iter().find(|&written| {
        reached_by(program, asking.clone(), written, ty, &[ImplOrigin::Written])
            .settled()
            .is_some()
    })
}

/// Whether `trait_`'s body at `ty` is the `==` a `cmp` written alone gives.
fn eq_from_cmp(
    program: &Program,
    asking: Asking<'_>,
    trait_: TraitDeclId,
    ty: &SolverType,
) -> Verdict<()> {
    match program.comparisons {
        Some((eq, ord)) if trait_ == eq => row_is(program, asking, ty, ord),
        Some(_) | None => Verdict::Fails,
    }
}

fn row_is(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
    written: TraitDeclId,
) -> Verdict<()> {
    match comparison_row_at(program, asking, ty) {
        Verdict::Holds((row, _)) if row == written => Verdict::Holds(()),
        Verdict::Holds(_) | Verdict::Fails => Verdict::Fails,
        Verdict::Unknown => Verdict::Unknown,
    }
}

/// The row of the comparison table `ty` reads (spec-traits.md §Derivation
/// Policy): which of `Eq` and `Ord` a written impl reaching `ty` implements
/// without the other, with that impl. `asking` gives each parameter `ty`
/// names the closure bound it carries.
#[must_use]
pub fn comparison_row(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
) -> Option<(TraitDeclId, ImplId)> {
    comparison_row_at(program, asking, ty).settled()
}

/// [`comparison_row`] at every instance of `ty`'s variables. A concrete impl
/// answers before a generic one, as coherence Rule 1 orders them.
fn comparison_row_at(
    program: &Program,
    asking: Asking<'_>,
    ty: &SolverType,
) -> Verdict<(TraitDeclId, ImplId)> {
    let Some((eq, ord)) = program.comparisons else {
        return Verdict::Fails;
    };
    let written = |trait_| -> Verdict<ImplId> {
        let mut reaching = Vec::new();
        for (id, def) in program.impls_from(&[ImplOrigin::Written], trait_, ty) {
            if !at_self(program, def, trait_, &[ImplOrigin::Written]) {
                continue;
            }
            match reaches_target(program, asking.clone(), def, ty) {
                Verdict::Holds(()) => reaching.push((id, def)),
                Verdict::Unknown => return Verdict::Unknown,
                Verdict::Fails => {}
            }
        }
        reaching
            .into_iter()
            .min_by_key(|(_, def)| !def.params.is_empty())
            .map_or(Verdict::Fails, |(id, _)| Verdict::Holds(id))
    };
    match (written(eq), written(ord)) {
        (Verdict::Holds(id), Verdict::Fails) => Verdict::Holds((eq, id)),
        (Verdict::Fails, Verdict::Holds(id)) => Verdict::Holds((ord, id)),
        (Verdict::Holds(_), Verdict::Holds(_)) | (Verdict::Fails, Verdict::Fails) => Verdict::Fails,
        (Verdict::Unknown, _) | (_, Verdict::Unknown) => Verdict::Unknown,
    }
}

/// How an impl's bound is asked where it reads a parameter that only a trait
/// argument the question left open would bind.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenArguments {
    /// At the parameter, which no impl answers: a bound has nobody to settle
    /// the argument, and the impl's bounds may agree on none.
    Unbound,
    /// At a variable the call settles and owes, so the impl stays a candidate.
    OwedByTheCall,
}

/// What an impl's trait reference says at an argument it leaves unwritten.
#[derive(Clone, Copy, PartialEq, Eq)]
enum UnwrittenArgs {
    /// Nothing: selection, whose question an inherited impl answers with
    /// `Self` read at the level asked, leaves it to the call.
    LeftToTheCall,
    /// The trait's declared default at the impl's own target: what the impl
    /// implements, asked of it alone.
    Defaulted,
}

/// What matching one impl against one type left: a binding for each parameter
/// the match placed, the projections still to read, and whether every
/// projection read so far met what it was matched against.
struct TargetMatch {
    bindings: Vec<Option<Binding>>,
    deferred: Vec<(SolverType, SolverType)>,
    unifier: Unifier,
    left_to_the_call: Vec<bool>,
    through: bool,
}

/// What matching one impl against one type binds.
#[derive(Debug, Default)]
pub struct ImplBinding {
    /// What each of the impl's parameters binds to; `None` for one the match
    /// leaves unplaced, which only a trait argument left open names.
    pub params: Vec<Option<SolverType>>,
    /// What each of the elaborator's variables in the type asked must be for
    /// the impl to match it.
    pub answered: Vec<(Var, SolverType)>,
    /// Whether the match left a part to be decided once a variable or a
    /// projection it met is known.
    pub undecided: bool,
}

/// What impl `def` binds where its target and trait arguments meet `ty` and
/// `asked`, as [`Query::impl_answers`] matches them before it asks the impl's
/// bounds, but with a trait argument the impl leaves unwritten read as the
/// trait's default at its target, and a parameter only a pin names read off
/// the pinned member; `None` where the impl misses `ty`.
#[must_use]
pub fn impl_binding(
    program: &Program,
    env: &Env,
    def: &ImplDef,
    ty: &SolverType,
    asked: &ParamArgs,
) -> Option<ImplBinding> {
    let mut query = Query::new(program, env);
    let TargetMatch {
        mut bindings,
        mut deferred,
        mut unifier,
        through,
        ..
    } = query.match_impl(def, ty, asked, UnwrittenArgs::Defaulted)?;
    if !query.settle_bindings(def, &mut bindings, &mut deferred, &mut unifier) {
        return None;
    }
    if !through || query.projections_refuted(&deferred, &bindings, &mut unifier) {
        return None;
    }
    let params = unifier.resolve_bindings(&bindings);
    let answered = unifier
        .subst
        .iter()
        .filter(|(var, _)| matches!(var, Var::Infer { .. }))
        .map(|(var, _)| (*var, unifier.resolve(&SolverType::Var(*var))))
        .collect();
    Some(ImplBinding {
        params,
        answered,
        undecided: unifier.undecided,
    })
}

/// Whether `subject`, given for impl `def`'s parameter `at`, meets the traits
/// that parameter is bounded by but not what a bound says of their associated
/// types. `params` is what each of the impl's parameters stands for, `None` for
/// one not known, which refutes nothing.
#[must_use]
pub fn members_refuted(
    program: &Program,
    env: &Env,
    def: &ImplDef,
    params: &[Option<SolverType>],
    at: usize,
    subject: &SolverType,
) -> bool {
    let mut query = Query::new(program, env);
    let mut unifier = Unifier::new(0);
    let mut bindings: Vec<Option<Binding>> = (params.iter())
        .map(|param| param.clone().map(Binding::One))
        .collect();
    let mut deferred = Vec::new();
    let at_call = |query: &mut Query<'_>,
                   arg: &SolverType,
                   bindings: &[Option<Binding>],
                   unifier: &Unifier| {
        let bound = |i: u32| bindings[i as usize].as_ref().map(Binding::as_type);
        let arg = arg
            .map_params(&|i| Some(bound(i).unwrap_or_else(|| unifier.mint(i))))
            .expect("every parameter is bound or minted");
        query.normalized(&unifier.resolve(&arg))
    };
    (def.params[at].bounds.iter()).any(|bound| {
        let args = (bound.args).map(|arg| at_call(&mut query, arg, &bindings, &unifier));
        let Verdict::Holds(held) = query.holds(subject, bound.trait_, &args) else {
            return false;
        };
        let met = query.meets_members(
            bound,
            subject,
            &args,
            &held,
            &at_call,
            &mut bindings,
            &mut deferred,
            &mut unifier,
        );
        matches!(met, Verdict::Fails)
    })
}

/// One impl applying to one type. `holds` reads the bound it answers; selection
/// reads the arguments it answers at.
struct Answer {
    holds: Holds,
    args: AppliedArgs,
}

/// The impl's trait arguments at the type it matched, so two impls of one
/// trait compare on what the call would get rather than on how each spelled
/// it.
pub(super) struct AppliedArgs {
    pub trait_args: WrittenArgs,
    /// Whether one names an impl parameter the match left unbound, as
    /// `impl<T> Mix<T> for Point` leaves `T`: the arguments are written in the
    /// impl's space there, and name no argument list of the receiver's.
    pub open: bool,
}

/// The trait arguments `def` applies to `ty` at. This is selection's question,
/// and it differs from a bound's in naming the trait, so it accepts an impl at
/// any argument list (WEP 2026-07-31).
pub(super) fn impl_applies(
    program: &Program,
    env: &Env,
    id: ImplId,
    def: &ImplDef,
    ty: &SolverType,
    asked: &ParamArgs,
) -> Verdict<AppliedArgs> {
    Query::new(program, env)
        .answers_at_itself(id, def, ty, asked, OpenArguments::OwedByTheCall)
        .map(|answer| answer.args)
}

/// The pointee `ty` reaches `trait_` through: a reference holds what its
/// pointee does, but for a trait with a rule of its own on references.
fn pointee_answering<'t>(
    program: &Program,
    trait_: TraitDeclId,
    ty: &'t SolverType,
) -> Option<&'t SolverType> {
    let on_ref = (program.traits.get(&trait_)).map_or(RefRule::default(), |def| def.on_ref);
    match ty {
        SolverType::Ref { inner, .. } if on_ref == RefRule::Inherits => Some(&**inner),
        _ => None,
    }
}

/// Whether value blanket `id` applies to `ty` itself, at any arguments of its
/// trait, a reference reaching it through the pointee. A newtype whose base
/// alone meets a bound does not meet it here.
pub fn blanket_applies_at_itself(
    program: &Program,
    env: &Env,
    id: ImplId,
    ty: &SolverType,
) -> Verdict {
    let def = program.impl_def(id);
    let trait_ = def.trait_.expect("a value blanket implements a trait");
    let mut ty = ty;
    while let Some(pointee) = pointee_answering(program, trait_, ty) {
        ty = pointee;
    }
    Query::new(program, env)
        .answers_at_itself(
            id,
            def,
            ty,
            &ParamArgs::default(),
            OpenArguments::OwedByTheCall,
        )
        .map(|answer| answer.holds)
}

/// Whether `def`'s target meets `ty` at every instance of `ty`'s variables, so
/// that committing to `def` settles none of them. A literal's variable may be
/// settled, to a type a literal may be: its type is a default the one impl
/// that could answer chooses.
#[must_use]
pub(super) fn settles_nothing(
    program: &Program,
    asking: Asking<'_>,
    def: &ImplDef,
    ty: &SolverType,
) -> bool {
    // A variable may yet be a reference, which a value blanket answers not.
    if matches!(def.target, SolverType::Param(_)) && matches!(ty, SolverType::Var(_)) {
        return false;
    }
    let mut unifier = Unifier::new(0);
    let mut bindings: Vec<Option<Binding>> = vec![None; def.params.len()];
    let mut deferred = Vec::new();
    match_target(&def.target, ty, &mut bindings, &mut deferred, &mut unifier)
        && !unifier.undecided
        && (deferred.is_empty() || !ty.is_open())
        && unifier.subst.iter().all(|(var, value)| {
            unifier.is_own(*var)
                || matches!(var, Var::Infer { literal: true, .. })
                    && may_be_literal(program, asking.clone(), value)
        })
        // A closure bound narrows what its parameter may be, so an open type
        // there may yet settle to one it does not fit.
        && def.params.iter().zip(&bindings).all(|(param, binding)| {
            param.fn_bound.is_none()
                || binding
                    .as_ref()
                    .is_none_or(|binding| !unifier.resolved(binding).as_type().is_open())
        })
}

/// Whether `ty` may be a numeric literal's type: one of the program's literal
/// types, a newtype over one, or a variable that may yet be one.
fn may_be_literal(program: &Program, asking: Asking<'_>, ty: &SolverType) -> bool {
    match peel_newtypes(program, asking, ty) {
        SolverType::Var(_) => true,
        SolverType::Decl(head, _) => program.literal_types.contains(&head),
        SolverType::Param(_)
        | SolverType::Pack(_)
        | SolverType::Element(..)
        | SolverType::MappedPack(..)
        | SolverType::Ref { .. }
        | SolverType::Tuple(_)
        | SolverType::Projection { .. }
        | SolverType::OpenRow(_) => false,
    }
}

/// Whether `source`'s bounds hold of `ty`, its pins met by one binding
/// of the source's parameters.
#[must_use]
pub(super) fn admits(program: &Program, env: &Env, source: &Source, ty: &SolverType) -> bool {
    let mut query = Query::new(program, env);
    let mut bindings: Vec<Option<Binding>> = vec![None; source.params];
    let mut deferred = Vec::new();
    let mut unifier = Unifier::standalone();
    source.bounds.iter().all(|bound| {
        query
            .holds(ty, bound.trait_, &bound.args)
            .settled()
            .and_then(|answer| {
                let met = query.meets_members(
                    bound,
                    ty,
                    &bound.args,
                    &answer,
                    &|_, arg, _, _| arg.clone(),
                    &mut bindings,
                    &mut deferred,
                    &mut unifier,
                );
                met.settled()
            })
            .is_some()
    }) && query.projections_met(&deferred, &bindings, &mut unifier)
}

/// What a target parameter matched: a pack takes every element past the
/// tuple's fixed prefix, and its bound holds of each.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Binding {
    One(SolverType),
    Pack(Vec<SolverType>),
}

impl Binding {
    fn as_type(&self) -> SolverType {
        match self {
            Self::One(ty) => ty.clone(),
            Self::Pack(elems) => SolverType::Tuple(elems.clone().into()),
        }
    }
}

/// The declaration a type instantiates, which a fact is stated of. A tuple is
/// an instance of the tuple declaration and lowers to its own shape rather than
/// to a `Decl`, because an impl spells one `[..T]`.
fn fact_head(program: &Program, ty: &SolverType) -> Option<TypeDeclId> {
    match ty {
        SolverType::Decl(head, _) => Some(*head),
        SolverType::Tuple(_) => program.tuple,
        SolverType::Param(_)
        | SolverType::Pack(_)
        | SolverType::Element(..)
        | SolverType::MappedPack(..)
        | SolverType::Ref { .. }
        | SolverType::Projection { .. }
        | SolverType::OpenRow(_)
        | SolverType::Var(_) => None,
    }
}

/// Whether `ty` names no type of its own until inference settles it: a
/// variable, or a projection off one. No rule refutes a trait of such a type,
/// since `!` holds every trait.
pub(super) fn is_opaque(ty: &SolverType) -> bool {
    matches!(ty, SolverType::Var(_) | SolverType::Projection { .. }) && ty.is_open()
}

/// The type the newtype `ty` wraps at its own arguments, normalized: `List<i32>`
/// for `Batch<Nums>` under `type Batch<T: Src> = List<T::Item>`. Every reader of
/// a base asks here. A projection off a concrete type stays where no impl
/// answers it. `None` past [`MAX_QUESTION_DEPTH`] too: a reader of a base's own
/// base asks [`Asking::under`] the first, since one an associated type leads to
/// a larger instance of itself never ends.
#[must_use]
pub fn newtype_base(program: &Program, asking: Asking<'_>, ty: &SolverType) -> Option<SolverType> {
    let base = stated_base(program, ty)?;
    let mut query = Query::within(program, asking);
    if query.too_deep() {
        return None;
    }
    Some(query.normalized(&base))
}

/// The base `ty`'s declaration writes, at `ty`'s arguments.
fn stated_base(program: &Program, ty: &SolverType) -> Option<SolverType> {
    let SolverType::Decl(head, args) = ty else {
        return None;
    };
    let base = program.types.get(head)?.newtype_base.as_ref()?;
    Some(
        base.map_params(&|i| args.get(i as usize).cloned())
            .unwrap_or_else(|| panic!("{base:?} mentions a parameter {ty:?} has no argument for")),
    )
}

/// The newtype `ty` is or refers to, its [`newtype_base`], and `ty` with the
/// base in the newtype's place: `&N` inherits what `&Base` implements as `N`
/// inherits `Base`'s, and withholds what `N` withholds.
fn newtype_base_through_ref<'t>(
    program: &Program,
    asking: Asking<'_>,
    ty: &'t SolverType,
) -> Option<(&'t SolverType, SolverType, SolverType)> {
    if let SolverType::Ref { is_mut, inner } = ty {
        let base = newtype_base(program, asking, inner)?;
        let asked = SolverType::Ref {
            is_mut: *is_mut,
            inner: Box::new(base.clone()),
        };
        Some((&**inner, base, asked))
    } else {
        let base = newtype_base(program, asking, ty)?;
        Some((ty, base.clone(), base))
    }
}

/// `ty` with every newtype level peeled. A newtype copies where its base does,
/// and the subject a newtype's base is asked under ranks impls, which a kind
/// does not. A newtype cycle is reported where it is declared.
fn peel_newtypes(program: &Program, mut asking: Asking<'_>, ty: &SolverType) -> SolverType {
    let mut seen = vec![ty.clone()];
    while let Some(base) = newtype_base(program, asking.clone(), seen.last().expect("seeded"))
        && !seen.contains(&base)
    {
        seen.push(base);
        asking = asking.under();
    }
    seen.pop().expect("seeded")
}

/// Whether the impl answers a bound writing `args`: at every parameter each
/// side says its written argument, or the trait's default at `ty` where it
/// wrote none.
pub(super) fn answers_args(
    program: &Program,
    def: &ImplDef,
    ty: &SolverType,
    subject: Option<&SolverType>,
    written: &WrittenArgs,
    args: &WrittenArgs,
) -> Verdict<()> {
    answers_args_by(program, def, ty, subject, written, args, |ask, offer| {
        same(&[(ask.clone(), offer.clone())])
    })
}

/// Whether the impl answers a call that names `args` at an instance, as
/// [`answers_args`] answers a bound. A parameter in `args` is a binder the
/// call's own frame leaves unsettled, and fits any type.
pub(super) fn answers_named_args(
    program: &Program,
    def: &ImplDef,
    ty: &SolverType,
    subject: &SolverType,
    written: &WrittenArgs,
    args: &WrittenArgs,
) -> bool {
    answers_args_by(
        program,
        def,
        ty,
        Some(subject),
        written,
        args,
        |ask, offer| decided(fits(ask, offer)),
    )
    .settled()
    .is_some()
}

/// The answer a question holding no variable gives.
fn decided(holds: bool) -> Verdict<()> {
    if holds {
        Verdict::Holds(())
    } else {
        Verdict::Fails
    }
}

/// At every parameter, whether an argument `args` says `fits` one `written`
/// says: each side its written argument, or the trait's default at `ty` where
/// it wrote none.
fn answers_args_by(
    program: &Program,
    def: &ImplDef,
    ty: &SolverType,
    subject: Option<&SolverType>,
    written: &WrittenArgs,
    args: &WrittenArgs,
    mut fits: impl FnMut(&SolverType, &SolverType) -> Verdict<()>,
) -> Verdict<()> {
    // A `Self` default lowers to the impl's target, which the match bound to
    // `ty` — and to the newtype a peeled question was asked at, which the
    // inherited impl also spells `Self`.
    let selves: Vec<SolverType> = [Some(ty), subject].into_iter().flatten().cloned().collect();
    // Each side fills its own defaults, so one reading an earlier argument
    // (`B = A`) reads that side's.
    let said = |args: &WrittenArgs| -> Vec<Vec<SolverType>> {
        program
            .said_args(def, args)
            .into_iter()
            .map(|said| match said {
                Said::Written(ty) | Said::Default(ty) => vec![ty],
                Said::SelfDefault => selves.clone(),
                Said::Unsaid => Vec::new(),
            })
            .collect()
    };
    let (asked, offered) = (said(args), said(written));
    let mut answer = Verdict::Holds(());
    for i in 0..asked.len().max(offered.len()) {
        let asks = asked.get(i).map_or(&[][..], Vec::as_slice);
        let offered = offered.get(i).map_or(&[][..], Vec::as_slice);
        // A position the bound leaves open and the trait gives no default is
        // one no bound can name, so every impl answers there.
        if asks.is_empty() {
            continue;
        }
        let pairs: Vec<Verdict<()>> = asks
            .iter()
            .flat_map(|ask| offered.iter().map(move |offer| (ask, offer)))
            .map(|(ask, offer)| fits(ask, offer))
            .collect();
        match any_of(pairs) {
            Verdict::Holds(()) => {}
            Verdict::Fails => return Verdict::Fails,
            Verdict::Unknown => answer = Verdict::Unknown,
        }
    }
    answer
}

/// Whether `offered` is `asked`, a parameter in `asked` fitting any type.
fn fits(asked: &SolverType, offered: &SolverType) -> bool {
    match (asked, offered) {
        (SolverType::Param(_) | SolverType::Pack(_), _) => true,
        (SolverType::Decl(head, args), SolverType::Decl(other, offered)) => {
            head == other && all_fit(args, offered)
        }
        (
            SolverType::Ref { is_mut, inner },
            SolverType::Ref {
                is_mut: other,
                inner: offered,
            },
        ) => is_mut == other && fits(inner, offered),
        (SolverType::Tuple(elems), SolverType::Tuple(offered)) => {
            elems.iter().any(|e| matches!(e, SolverType::Pack(_))) || all_fit(elems, offered)
        }
        (row, SolverType::OpenRow(written)) => SolverType::open_row_meets(written, row),
        _ => asked == offered,
    }
}

fn all_fit(asked: &[SolverType], offered: &[SolverType]) -> bool {
    asked.len() == offered.len() && asked.iter().zip(offered).all(|(a, o)| fits(a, o))
}

/// Whether the impl answers its trait at the declared defaults, as a derived
/// impl does: `impl Add for D` and `impl<R> Add<R> for D`, whose `R` the
/// default binds, but not `impl Add<String> for D`.
pub(super) fn at_defaults(program: &Program, def: &ImplDef) -> bool {
    if def.trait_args.is_empty() {
        return true;
    }
    // The target's own parameters stand for themselves; only one the trait
    // arguments alone name is free to take the default.
    let mut bindings: Vec<Option<Binding>> = (0..def.params.len())
        .map(|index| {
            let index = u32::try_from(index).expect("fewer than 2^32 impl parameters");
            def.target
                .mentions_param(index)
                .then_some(Binding::One(SolverType::Param(index)))
        })
        .collect();
    answers_args_by(
        program,
        def,
        &def.target,
        None,
        &def.trait_args,
        &WrittenArgs::default(),
        |default, written| {
            decided(match_target(
                written,
                default,
                &mut bindings,
                &mut Vec::new(),
                &mut Unifier::standalone(),
            ))
        },
    )
    .settled()
    .is_some()
}

/// What reading a deferred projection through its bound base came to.
enum Through {
    /// Its member matched, binding what it could; the projections nested in
    /// the member are deferred in its place.
    Bound(Vec<(SolverType, SolverType)>),
    /// Its base, or the member it names, is not known yet.
    Open,
    /// Its member does not match the type it met.
    Refuted,
}

/// The base and arguments of `a` and of `b`, paired, where both project one
/// associated type at as many arguments; `None` otherwise. The trait's
/// arguments pair where both spell them: one reached at the instance its
/// base's bounds name is the other's instance.
fn projection_parts<'t>(
    a: &'t SolverType,
    b: &'t SolverType,
) -> Option<Vec<(&'t SolverType, &'t SolverType)>> {
    let (
        SolverType::Projection {
            base,
            trait_,
            trait_args,
            assoc,
            args,
        },
        SolverType::Projection {
            base: b_base,
            trait_: b_trait,
            trait_args: b_trait_args,
            assoc: b_assoc,
            args: b_args,
        },
    ) = (a, b)
    else {
        return None;
    };
    let at: Vec<_> = match (trait_args, b_trait_args) {
        (Some(at), Some(b_at)) if at.len() != b_at.len() => return None,
        (Some(at), Some(b_at)) => at.iter().zip(b_at).collect(),
        (None, _) | (_, None) => Vec::new(),
    };
    (trait_ == b_trait && assoc == b_assoc && args.len() == b_args.len()).then(|| {
        [(&**base, &**b_base)]
            .into_iter()
            .chain(args.iter().zip(b_args))
            .chain(at)
            .collect()
    })
}

/// One past the highest parameter or pack index `ty` mentions.
fn params_past(ty: &SolverType) -> u32 {
    if !ty.contents().param {
        return 0;
    }
    match ty {
        SolverType::Param(index) | SolverType::Pack(index) | SolverType::Element(index, _) => {
            index + 1
        }
        SolverType::OpenRow(_) | SolverType::Var(_) => 0,
        SolverType::Decl(_, inner) | SolverType::Tuple(inner) => {
            inner.iter().map(params_past).max().unwrap_or(0)
        }
        SolverType::Ref { inner, .. } => params_past(inner),
        SolverType::MappedPack(index, elem) => params_past(elem).max(index + 1),
        SolverType::Projection {
            base,
            trait_args,
            args,
            ..
        } => trait_args
            .iter()
            .flatten()
            .chain(args)
            .map(params_past)
            .fold(params_past(base), u32::max),
    }
}

/// What one match binds the question's inference variables to. It is local to
/// the match, so asking a question changes no variable.
#[derive(Clone)]
struct Unifier {
    /// How deep the question whose impl is matched is: a variable minted there
    /// stands for an impl parameter, and binding it constrains nothing asked.
    depth: u32,
    subst: Vec<(Var, SolverType)>,
    /// Whether a part of the match meets a variable at a type no substitution
    /// spells: a pack, or a projection off a variable.
    undecided: bool,
}

impl Unifier {
    fn new(depth: u32) -> Self {
        Self {
            depth,
            subst: Vec::new(),
            undecided: false,
        }
    }

    /// One for a match no question runs, whose bindings nothing reads after it.
    fn standalone() -> Self {
        Self::new(u32::MAX)
    }

    /// What a match that `matched` says of the question's variables.
    fn verdict(&self, matched: bool) -> Verdict<()> {
        if !matched {
            Verdict::Fails
        } else if self.constrains() {
            Verdict::Unknown
        } else {
            Verdict::Holds(())
        }
    }

    /// What each of a match's `bindings` holds, resolved here.
    fn resolve_bindings(&self, bindings: &[Option<Binding>]) -> Vec<Option<SolverType>> {
        bindings
            .iter()
            .map(|binding| binding.as_ref().map(|b| self.resolve(&b.as_type())))
            .collect()
    }

    /// `ty` with every variable bound here replaced by its binding.
    fn resolve(&self, ty: &SolverType) -> SolverType {
        ty.map_vars(&|var| match self.binding(var) {
            Some(bound) => self.resolve(bound),
            None => SolverType::Var(var),
        })
    }

    fn resolved(&self, binding: &Binding) -> Binding {
        match binding {
            Binding::One(ty) => Binding::One(self.resolve(ty)),
            Binding::Pack(elems) => Binding::Pack(elems.iter().map(|e| self.resolve(e)).collect()),
        }
    }

    /// `ty`, read through the bindings of the variable it is.
    fn shallow(&self, ty: &SolverType) -> SolverType {
        match ty {
            SolverType::Var(var) => match self.binding(*var) {
                Some(bound) => self.shallow(bound),
                None => ty.clone(),
            },
            SolverType::Decl(..)
            | SolverType::Param(_)
            | SolverType::Pack(_)
            | SolverType::Element(..)
            | SolverType::MappedPack(..)
            | SolverType::Ref { .. }
            | SolverType::Tuple(_)
            | SolverType::Projection { .. }
            | SolverType::OpenRow(_) => ty.clone(),
        }
    }

    fn binding(&self, var: Var) -> Option<&SolverType> {
        self.subst
            .iter()
            .find(|(bound, _)| *bound == var)
            .map(|(_, ty)| ty)
    }

    /// The variable standing for the impl's parameter `param`.
    fn mint(&self, param: u32) -> SolverType {
        SolverType::Var(Var::Local {
            depth: self.depth,
            param,
        })
    }

    fn is_own(&self, var: Var) -> bool {
        matches!(var, Var::Local { depth, .. } if depth == self.depth)
    }

    /// Whether the match holds only at some instances of the question's
    /// variables: it bound one, or left a part undecided.
    fn constrains(&self) -> bool {
        self.undecided || self.subst.iter().any(|(var, _)| !self.is_own(*var))
    }

    /// Bind `var` to `ty`, unless `ty` holds it.
    fn bind(&mut self, var: Var, ty: &SolverType) -> bool {
        let ty = self.resolve(ty);
        if ty == SolverType::Var(var) {
            return true;
        }
        if ty.mentions_var(&|v| v == var) {
            return false;
        }
        self.subst.push((var, ty));
        true
    }

    /// Make `a` and `b`, both in the question's own space, one type. A
    /// parameter is rigid there, a caller's, and meets only itself.
    fn unify(&mut self, a: &SolverType, b: &SolverType) -> bool {
        let (a, b) = (self.shallow(a), self.shallow(b));
        if a == b {
            return true;
        }
        match (&a, &b) {
            (SolverType::Var(x), SolverType::Var(y)) if x == y => true,
            // An impl's own variable takes the other, so binding it stays its own.
            (SolverType::Var(x), SolverType::Var(y)) if self.is_own(*y) && !self.is_own(*x) => {
                self.bind(*y, &a)
            }
            (SolverType::Var(x), _) => self.bind(*x, &b),
            (_, SolverType::Var(y)) => self.bind(*y, &a),
            (SolverType::OpenRow(written), row) | (row, SolverType::OpenRow(written)) => {
                SolverType::open_row_meets(written, row)
            }
            (SolverType::Projection { .. }, _) | (_, SolverType::Projection { .. }) => {
                if a.agrees(&b) {
                    return true;
                }
                if a.is_open() || b.is_open() {
                    self.undecided = true;
                    return true;
                }
                false
            }
            (SolverType::Decl(head, args), SolverType::Decl(other, other_args)) => {
                head == other && self.unify_all(args, other_args)
            }
            (
                SolverType::Ref { is_mut, inner },
                SolverType::Ref {
                    is_mut: other_mut,
                    inner: other,
                },
            ) => is_mut == other_mut && self.unify(inner, other),
            (SolverType::Tuple(elems), SolverType::Tuple(others)) => self.unify_all(elems, others),
            (SolverType::Param(i), SolverType::Param(j))
            | (SolverType::Pack(i), SolverType::Pack(j)) => i == j,
            (SolverType::Element(i, step), SolverType::Element(j, other)) => {
                i == j && step == other
            }
            (SolverType::MappedPack(i, elem), SolverType::MappedPack(j, other)) => {
                i == j && self.unify(elem, other)
            }
            (
                SolverType::Decl(..)
                | SolverType::Ref { .. }
                | SolverType::Tuple(_)
                | SolverType::Param(_)
                | SolverType::Pack(_)
                | SolverType::Element(..)
                | SolverType::MappedPack(..),
                _,
            ) => false,
        }
    }

    fn unify_all(&mut self, a: &[SolverType], b: &[SolverType]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| self.unify(a, b))
    }
}

/// Whether each pair is one type at every instance of their variables.
fn same(pairs: &[(SolverType, SolverType)]) -> Verdict<()> {
    let mut unifier = Unifier::standalone();
    let matched = pairs.iter().all(|(a, b)| unifier.unify(a, b));
    unifier.verdict(matched)
}

/// Holds where one of `verdicts` holds, fails where each fails.
fn any_of(verdicts: impl IntoIterator<Item = Verdict<()>>) -> Verdict<()> {
    let mut answer = Verdict::Fails;
    for verdict in verdicts {
        match verdict {
            Verdict::Holds(()) => return Verdict::Holds(()),
            Verdict::Unknown => answer = Verdict::Unknown,
            Verdict::Fails => {}
        }
    }
    answer
}

/// Match an impl target against a type, binding the target's parameters by
/// position. A projection the target writes, inside a closure bound it is
/// matched against, is decided only once its base is bound, so it is left in
/// `deferred` beside the type it met. A variable the target meets is bound to
/// the target, its parameters minted as variables of their own.
fn match_target(
    target: &SolverType,
    ty: &SolverType,
    bindings: &mut [Option<Binding>],
    deferred: &mut Vec<(SolverType, SolverType)>,
    unifier: &mut Unifier,
) -> bool {
    let ty = &unifier.shallow(ty);
    let mut each = |a: &SolverType, b: &SolverType| match_target(a, b, bindings, deferred, unifier);
    match (target, ty) {
        (SolverType::Var(_), _) => unreachable!("an impl target holds no inference variable"),
        // A spread may hold no element, so one type never stands for it.
        (SolverType::Param(_), SolverType::Pack(_) | SolverType::MappedPack(..)) => false,
        (SolverType::Param(index), _) => match &bindings[*index as usize] {
            Some(Binding::One(bound)) => {
                let bound = bound.clone();
                unifier.unify(&bound, ty)
            }
            Some(Binding::Pack(_)) => false,
            None => {
                bindings[*index as usize] = Some(Binding::One(ty.clone()));
                true
            }
        },
        (SolverType::Projection { .. }, _) => {
            deferred.push((target.clone(), ty.clone()));
            true
        }
        (SolverType::OpenRow(written), row) | (row, SolverType::OpenRow(written)) => {
            SolverType::open_row_meets(written, row)
        }
        (
            SolverType::Decl(..)
            | SolverType::Ref { .. }
            | SolverType::Tuple(_)
            | SolverType::Pack(_)
            | SolverType::Element(..)
            | SolverType::MappedPack(..),
            SolverType::Var(var),
        ) => bind_to_target(target, *var, bindings, unifier),
        (
            SolverType::Decl(..)
            | SolverType::Ref { .. }
            | SolverType::Tuple(_)
            | SolverType::Pack(_)
            | SolverType::Element(..)
            | SolverType::MappedPack(..),
            SolverType::Projection { .. },
        ) if ty.is_open() => {
            unifier.undecided = true;
            true
        }
        (SolverType::Decl(head, args), SolverType::Decl(ty_head, ty_args)) => {
            head == ty_head
                && args.len() == ty_args.len()
                && args.iter().zip(ty_args).all(|(a, b)| each(a, b))
        }
        (
            SolverType::Ref { is_mut, inner },
            SolverType::Ref {
                is_mut: ty_mut,
                inner: ty_inner,
            },
        ) => is_mut == ty_mut && each(inner, ty_inner),
        // A pack takes the run between the elements written before and after
        // it.
        (SolverType::Tuple(elems), SolverType::Tuple(ty_elems)) => {
            match elems.iter().position(|e| matches!(e, SolverType::Pack(_))) {
                Some(at) => {
                    let SolverType::Pack(index) = elems[at] else {
                        unreachable!("the position found a pack")
                    };
                    let (prefix, suffix) = (&elems[..at], &elems[at + 1..]);
                    let Some(run_end) = ty_elems.len().checked_sub(suffix.len()) else {
                        return false;
                    };
                    run_end >= prefix.len()
                        && prefix.iter().zip(ty_elems).all(|(a, b)| each(a, b))
                        && suffix
                            .iter()
                            .zip(&ty_elems[run_end..])
                            .all(|(a, b)| each(a, b))
                        && bind_pack(bindings, index, &ty_elems[prefix.len()..run_end], unifier)
                }
                None => {
                    elems.len() == ty_elems.len()
                        && elems.iter().zip(ty_elems).all(|(a, b)| each(a, b))
                }
            }
        }
        (SolverType::Pack(index), SolverType::Tuple(ty_elems)) => {
            bind_pack(bindings, *index, ty_elems, unifier)
        }
        // A caller's own, in a member read past the caller's parameters.
        (SolverType::Element(..), SolverType::Element(..)) => target == ty,
        (
            SolverType::Decl(_, _)
            | SolverType::Ref { .. }
            | SolverType::Tuple(_)
            | SolverType::Pack(_)
            | SolverType::Element(..)
            | SolverType::MappedPack(..),
            SolverType::Decl(_, _)
            | SolverType::Param(_)
            | SolverType::Pack(_)
            | SolverType::Element(..)
            | SolverType::MappedPack(..)
            | SolverType::Ref { .. }
            | SolverType::Tuple(_)
            | SolverType::Projection { .. },
        ) => false,
    }
}

/// Bind the pack `index` to `run`, or, where the target already wrote it, meet
/// the run it holds element by element.
fn bind_pack(
    bindings: &mut [Option<Binding>],
    index: u32,
    run: &[SolverType],
    unifier: &mut Unifier,
) -> bool {
    match &bindings[index as usize] {
        None => {
            bindings[index as usize] = Some(Binding::Pack(run.to_vec()));
            true
        }
        Some(Binding::Pack(held)) => {
            let held = held.clone();
            held.len() == run.len() && held.iter().zip(run).all(|(a, b)| unifier.unify(a, b))
        }
        Some(Binding::One(_)) => false,
    }
}

/// Bind `var` to `target`, each of the target's parameters still unbound
/// minted as a variable of its own. A pack or a projection in the target has
/// no instance a substitution spells, so the match is left undecided there.
fn bind_to_target(
    target: &SolverType,
    var: Var,
    bindings: &mut [Option<Binding>],
    unifier: &mut Unifier,
) -> bool {
    if target.mentions(&|p| matches!(p, SolverType::Pack(_))) || target.contents().projection {
        unifier.undecided = true;
        return true;
    }
    let instance = target.map_params(&|index| match &bindings[index as usize] {
        Some(Binding::One(bound)) => Some(bound.clone()),
        Some(Binding::Pack(_)) => unreachable!("a target holding a pack is undecided"),
        None => Some(unifier.mint(index)),
    });
    for (index, slot) in bindings.iter_mut().enumerate() {
        let index = u32::try_from(index).expect("fewer than 2^32 impl parameters");
        if slot.is_none() && target.mentions_param(index) {
            *slot = Some(Binding::One(unifier.mint(index)));
        }
    }
    unifier.bind(var, &instance.expect("every parameter maps"))
}

/// Whether `def`'s target meets `ty` without a projection left to decide, at
/// every instance of `ty`'s variables. A projection is decided only against
/// the impl's bindings, which [`Query::impl_answers`] checks, so a target
/// writing one reaches nothing here.
fn reaches_target(
    program: &Program,
    asking: Asking<'_>,
    def: &ImplDef,
    ty: &SolverType,
) -> Verdict<()> {
    let mut deferred = Vec::new();
    let mut unifier = Unifier::standalone();
    let mut bindings = vec![None; def.params.len()];
    let matched = match_target(&def.target, ty, &mut bindings, &mut deferred, &mut unifier)
        && fits_fn_bounds(
            program,
            asking,
            def,
            &mut bindings,
            &mut deferred,
            &mut unifier,
        );
    unifier.verdict(matched && deferred.is_empty())
}

/// Whether what each closure-bound parameter of `def` is bound to fits under
/// its bound: a function type whose signature matches the bound's, binding what
/// the bound alone names (`U` in `F: fn(I::Item) -> U`). A newtype is read as
/// its base, and the asking frame's own parameter as the closure bound `asking`
/// gives it at its position, if any. A parameter one fit binds is fitted in
/// turn, whatever order the impl declares them in.
fn fits_fn_bounds(
    program: &Program,
    asking: Asking<'_>,
    def: &ImplDef,
    bindings: &mut [Option<Binding>],
    deferred: &mut Vec<(SolverType, SolverType)>,
    unifier: &mut Unifier,
) -> bool {
    let mut fitted = vec![false; def.params.len()];
    loop {
        let Some((index, fn_bound)) = def.params.iter().enumerate().find_map(|(index, param)| {
            let fn_bound = param.fn_bound.as_ref()?;
            (!fitted[index] && bindings[index].is_some()).then_some((index, fn_bound))
        }) else {
            return true;
        };
        fitted[index] = true;
        let Some(Binding::One(bound_to)) = bindings[index].clone() else {
            continue;
        };
        let met = match unifier.resolve(&bound_to) {
            SolverType::Param(at) | SolverType::Element(at, _) => (asking.env.param_fn_bounds)
                .get(at as usize)
                .cloned()
                .flatten(),
            // A newtype over a function type is that function type.
            met => Some(peel_newtypes(program, asking.clone(), &met)),
        };
        let SolverType::Decl(bound_head, bound_signature) = fn_bound else {
            unreachable!("a closure bound is a function type")
        };
        match met {
            Some(SolverType::Decl(head, signature)) if head == *bound_head => {
                let mut signature = signature.to_vec();
                // The row widens: a call through the bound may perform every
                // effect the bound's row names, so a function performing some
                // of them fits. A row an effect parameter opens covers any,
                // the parameter taking the rest.
                if let (Some(row @ SolverType::Tuple(_)), Some(bound_row)) =
                    (signature.last_mut(), bound_signature.last())
                {
                    let covered = match (&*row, bound_row) {
                        (SolverType::Tuple(effects), SolverType::Tuple(bound_effects)) => {
                            effects.iter().all(|effect| bound_effects.contains(effect))
                        }
                        (_, SolverType::OpenRow(_)) => true,
                        _ => false,
                    };
                    if covered {
                        row.clone_from(bound_row);
                    }
                }
                let fitted = SolverType::Decl(head, signature.into());
                if !match_target(fn_bound, &fitted, bindings, deferred, unifier) {
                    return false;
                }
            }
            // A projection asked of the frame's own parameters is rigid: the
            // frame states no closure bound on it, so it is no function type
            // the bound can be shown to admit.
            Some(ref projection @ SolverType::Projection { .. }) if !projection.is_open() => {
                return false;
            }
            Some(SolverType::Var(_) | SolverType::Projection { .. } | SolverType::OpenRow(_)) => {
                unifier.undecided = true;
            }
            Some(
                SolverType::Decl(..)
                | SolverType::Param(_)
                | SolverType::Pack(_)
                | SolverType::Element(..)
                | SolverType::MappedPack(..)
                | SolverType::Ref { .. }
                | SolverType::Tuple(_),
            )
            | None => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::program::{ArgDefault, CLAUSE_SELF, Fact, TraitDef, TypeDef};
    use super::super::testing::{Builder, concrete, decl, generic, holds, holds_with_args, ref_to};
    use super::holds as verdict_of;
    use super::*;
    use crate::tir::PackStep;

    const ALPHA: TraitDeclId = TraitDeclId(0);
    const BETA: TraitDeclId = TraitDeclId(1);
    const BASE: TraitDeclId = TraitDeclId(2);
    const SUB: TraitDeclId = TraitDeclId(3);
    const EQ: TraitDeclId = TraitDeclId(4);
    const MARKER: TraitDeclId = TraitDeclId(5);
    const POINT: TypeDeclId = TypeDeclId(0);
    const LIST: TypeDeclId = TypeDeclId(1);
    const I32: TypeDeclId = TypeDeclId(2);

    fn list_of(inner: SolverType) -> SolverType {
        SolverType::Decl(LIST, vec![inner].into())
    }

    fn env(bounds: Vec<Vec<TraitDeclId>>) -> Env {
        Env {
            param_bounds: bounds
                .into_iter()
                .map(|b| b.into_iter().map(ParamBound::bare).collect())
                .collect(),
            param_fn_bounds: Vec::new(),
        }
    }

    const PAIR: TypeDeclId = TypeDeclId(3);

    fn pair(a: SolverType, b: SolverType) -> SolverType {
        SolverType::Decl(PAIR, vec![a, b].into())
    }

    fn var(id: u32) -> SolverType {
        SolverType::Var(Var::Infer { id, literal: false })
    }

    fn verdict(p: &Program, ty: &SolverType, trait_: TraitDeclId) -> Verdict<()> {
        verdict_of(p, &Env::default(), ty, trait_).map(|_| ())
    }

    /// An impl written for one instance applies to a variable only where the
    /// variable becomes that instance.
    #[test]
    fn a_variable_meeting_a_written_instance_is_not_yet_known() {
        let p = Builder::default().concrete(ALPHA, decl(POINT)).build();
        assert_eq!(verdict(&p, &var(0), ALPHA), Verdict::Unknown);
        assert_eq!(
            verdict(&p, &list_of(var(0)), ALPHA),
            Verdict::Fails,
            "no instance of `List<?0>` is `Point`"
        );
    }

    /// A variable no impl answers is still not refuted: `!` holds every trait.
    #[test]
    fn a_bare_variable_is_never_refuted() {
        let p = Program::default();
        assert_eq!(verdict(&p, &var(0), ALPHA), Verdict::Unknown);
    }

    /// An impl at every instance of the head holds whatever the variable
    /// inside becomes, and a value blanket does not: the variable may yet be a
    /// reference, which a value blanket does not answer.
    #[test]
    fn an_impl_at_every_instance_holds_of_a_variable_inside() {
        let p = Builder::default()
            .impl_(generic(1, concrete(ALPHA, list_of(SolverType::Param(0)))))
            .impl_(generic(1, concrete(BETA, SolverType::Param(0))))
            .build();
        assert_eq!(verdict(&p, &list_of(var(0)), ALPHA), Verdict::Holds(()));
        assert_eq!(verdict(&p, &list_of(var(0)), BETA), Verdict::Holds(()));
        assert_eq!(verdict(&p, &var(0), BETA), Verdict::Unknown);
    }

    /// Two occurrences of one variable are one type, so a parameter the target
    /// writes twice binds once.
    #[test]
    fn a_variable_is_one_type_wherever_it_occurs() {
        let same = generic(
            1,
            concrete(ALPHA, pair(SolverType::Param(0), SolverType::Param(0))),
        );
        let p = Builder::default().impl_(same).build();
        assert_eq!(
            verdict(&p, &pair(var(0), var(0)), ALPHA),
            Verdict::Holds(())
        );
        assert_eq!(verdict(&p, &pair(var(0), var(1)), ALPHA), Verdict::Unknown);
        assert_eq!(
            verdict(&p, &pair(var(0), decl(POINT)), ALPHA),
            Verdict::Unknown
        );
        assert_eq!(
            verdict(&p, &pair(list_of(var(0)), decl(POINT)), ALPHA),
            Verdict::Fails
        );
    }

    /// A bound failing at every instance refutes the impl, whatever a bound
    /// asked before it left unknown: neither answer depends on the other.
    #[test]
    fn a_bound_failing_everywhere_refutes_past_one_not_yet_known() {
        let p = Builder::default()
            .concrete(BASE, pair(decl(POINT), decl(POINT)))
            .impl_(ImplDef {
                params: vec![ParamDef::bounded(vec![BASE, BETA])],
                ..concrete(ALPHA, SolverType::Param(0))
            })
            .build();
        assert_eq!(verdict(&p, &pair(var(0), var(1)), BASE), Verdict::Unknown);
        assert_eq!(verdict(&p, &pair(var(0), var(1)), ALPHA), Verdict::Fails);
    }

    /// A variable never becomes a type holding itself.
    #[test]
    fn a_variable_does_not_bind_to_a_type_holding_it() {
        let target = pair(SolverType::Param(0), list_of(SolverType::Param(0)));
        let p = Builder::default()
            .impl_(generic(1, concrete(ALPHA, target)))
            .build();
        assert_eq!(verdict(&p, &pair(var(0), var(0)), ALPHA), Verdict::Fails);
    }

    fn only_impl(p: &Program) -> &ImplDef {
        let [def] = p.impls().values().collect::<Vec<_>>()[..] else {
            panic!("the program writes one impl");
        };
        def
    }

    /// Committing to an impl settles a variable where its target meets the
    /// receiver only at some instances of it; a literal's may be settled, to a
    /// type a literal may be.
    #[test]
    fn an_impl_settles_a_variable_its_target_writes_a_type_at() {
        let settles_nothing = |program: &Program, def: &ImplDef, ty: &SolverType| {
            settles_nothing(program, Asking::first(&Env::default()), def, ty)
        };
        let mut written = Builder::default()
            .concrete(ALPHA, list_of(decl(I32)))
            .build();
        let literal = SolverType::Var(Var::Infer {
            id: 0,
            literal: true,
        });
        assert!(!settles_nothing(
            &written,
            only_impl(&written),
            &list_of(var(0))
        ));
        assert!(!settles_nothing(
            &written,
            only_impl(&written),
            &list_of(literal.clone())
        ));
        written.literal_types.insert(I32);
        assert!(settles_nothing(
            &written,
            only_impl(&written),
            &list_of(literal)
        ));
        let over_any = Builder::default()
            .impl_(generic(1, concrete(ALPHA, list_of(SolverType::Param(0)))))
            .build();
        assert!(settles_nothing(
            &over_any,
            only_impl(&over_any),
            &list_of(var(0))
        ));
        let twin = Builder::default()
            .impl_(generic(
                1,
                concrete(ALPHA, pair(SolverType::Param(0), SolverType::Param(0))),
            ))
            .build();
        assert!(!settles_nothing(
            &twin,
            only_impl(&twin),
            &pair(var(0), var(1))
        ));
    }

    /// `impl<T: Alpha> Alpha for List<T>` asks of `?0` what it asks of `T`,
    /// at a fresh variable each step down.
    #[test]
    fn a_question_repeating_at_fresh_variables_is_not_yet_known() {
        let p = Builder::default()
            .bounded(ALPHA, list_of(SolverType::Param(0)), vec![ALPHA])
            .build();
        assert_eq!(verdict(&p, &var(0), ALPHA), Verdict::Unknown);
    }

    /// A bound refutes the impl at the only instance it applies at.
    #[test]
    fn a_bound_refutes_at_the_instance_the_match_binds() {
        let p = Builder::default()
            .bounded(
                ALPHA,
                pair(SolverType::Param(0), SolverType::Param(0)),
                vec![BETA],
            )
            .concrete(BETA, decl(I32))
            .build();
        assert_eq!(
            verdict(&p, &pair(var(0), decl(POINT)), ALPHA),
            Verdict::Fails
        );
        assert_eq!(
            verdict(&p, &pair(var(0), decl(I32)), ALPHA),
            Verdict::Unknown
        );
    }

    /// A bound not yet known leaves the impl not yet known.
    #[test]
    fn a_bound_not_yet_known_leaves_the_impl_unknown() {
        let p = Builder::default()
            .bounded(ALPHA, list_of(SolverType::Param(0)), vec![BETA])
            .concrete(BETA, decl(I32))
            .build();
        assert_eq!(verdict(&p, &list_of(var(0)), ALPHA), Verdict::Unknown);
        assert_eq!(verdict(&p, &list_of(decl(I32)), ALPHA), Verdict::Holds(()));
    }

    /// Asking with a variable binds nothing the asker sees: the same question
    /// asked twice answers the same.
    #[test]
    fn asking_changes_no_variable() {
        let p = Builder::default().concrete(ALPHA, decl(POINT)).build();
        let ty = list_of(var(0));
        let first = verdict(&p, &ty, ALPHA);
        assert_eq!(verdict(&p, &ty, ALPHA), first);
        assert_eq!(verdict(&p, &var(0), ALPHA), Verdict::Unknown);
    }

    /// A bound writing no argument says the trait’s declared defaults, so a
    /// request writing one it does not say goes unanswered.
    #[test]
    fn a_bare_bound_does_not_answer_a_written_argument() {
        let mut p = Program::default();
        p.traits.entry(EQ).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        let env = Env {
            param_bounds: vec![vec![ParamBound::bare(EQ)]],
            param_fn_bounds: Vec::new(),
        };
        assert_eq!(
            holds_with_args(&p, &env, &SolverType::Param(0), EQ, &[]),
            Some(Holds::default())
        );
        assert_eq!(
            holds_with_args(&p, &env, &SolverType::Param(0), EQ, &[decl(I32)]),
            None
        );
    }

    /// An impl leaving the argument open answers a bare bound at the default
    /// it binds: `impl<R: Alpha> Add<R> for Point` answers `Point: Add` where
    /// `Point: Alpha`.
    #[test]
    fn an_open_impl_answers_a_bare_bound_at_the_default() {
        let open = |target| ImplDef {
            trait_args: vec![SolverType::Param(0)].into(),
            params: vec![ParamDef::bounded(vec![ALPHA])],
            ..concrete(EQ, target)
        };
        let mut p = Builder::default()
            .concrete(ALPHA, decl(POINT))
            .impl_(open(decl(POINT)))
            .impl_(open(decl(I32)))
            .build();
        p.traits.entry(EQ).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        let ask = |ty| holds_with_args(&p, &Env::default(), &decl(ty), EQ, &[]);
        assert_eq!(ask(POINT), Some(Holds::default()));
        assert_eq!(ask(I32), None);
    }

    /// The bound writing the argument answers it, and only it.
    #[test]
    fn a_written_bound_answers_its_own_argument() {
        let p = Program::default();
        let env = Env {
            param_bounds: vec![vec![ParamBound::new(EQ, vec![decl(I32)].into())]],
            param_fn_bounds: Vec::new(),
        };
        assert_eq!(
            holds_with_args(&p, &env, &SolverType::Param(0), EQ, &[decl(I32)]),
            Some(Holds::default())
        );
        assert_eq!(
            holds_with_args(&p, &env, &SolverType::Param(0), EQ, &[decl(POINT)]),
            None
        );
    }

    #[test]
    fn nothing_holds_in_an_empty_program() {
        let p = Program::default();
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), ALPHA), None);
    }

    #[test]
    fn an_impl_written_for_the_type_answers() {
        let p = Builder::default().concrete(ALPHA, decl(POINT)).build();
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), ALPHA),
            Some(Holds::default())
        );
        assert_eq!(holds(&p, &Env::default(), &decl(I32), ALPHA), None);
    }

    /// An impl of `Sub` owes one of `Base` beside it, and does not stand in
    /// for it: where that is missing, the `Sub` impl is the error.
    #[test]
    fn an_impl_of_a_subtrait_does_not_answer_its_supertrait() {
        let p = Builder::default()
            .supertrait(SUB, BASE)
            .concrete(SUB, decl(POINT))
            .build();
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), BASE), None);
    }

    /// A generic body's parameter holds by its own signature, not by any impl.
    #[test]
    fn a_bound_in_force_answers_for_a_parameter() {
        let p = Program::default();
        let e = env(vec![vec![ALPHA]]);
        assert_eq!(
            holds(&p, &e, &SolverType::Param(0), ALPHA),
            Some(Holds::default())
        );
        assert_eq!(holds(&p, &e, &SolverType::Param(0), BETA), None);
    }

    /// A pack's bound holds of each element, so inside a variadic body the
    /// pack's own tuple satisfies an impl bounding its elements.
    #[test]
    fn a_bound_in_force_answers_for_a_packs_elements() {
        let p = Builder::default()
            .bounded(
                BETA,
                SolverType::Tuple(vec![SolverType::Pack(0)].into()),
                vec![ALPHA],
            )
            .build();
        let own = SolverType::Tuple(vec![SolverType::Pack(0)].into());
        assert_eq!(
            holds(&p, &env(vec![vec![ALPHA]]), &own, BETA),
            Some(Holds::default())
        );
        assert_eq!(holds(&p, &env(vec![vec![]]), &own, BETA), None);
    }

    #[test]
    fn a_bound_in_force_answers_for_its_supertraits() {
        let p = Builder::default().supertrait(SUB, BASE).build();
        assert_eq!(
            holds(&p, &env(vec![vec![SUB]]), &SolverType::Param(0), BASE),
            Some(Holds::default())
        );
    }

    /// A supertrait clause writing an argument answers the supertrait at that
    /// argument, and only there — `trait Gauge: Measure<String>`.
    #[test]
    fn a_supertrait_clause_answers_at_the_arguments_it_writes() {
        let p = Builder::default()
            .supertrait_args(SUB, ParamBound::new(BASE, vec![decl(I32)].into()))
            .build();
        let bound = env(vec![vec![SUB]]);
        let ask =
            |args: &[SolverType]| holds_with_args(&p, &bound, &SolverType::Param(0), BASE, args);
        assert_eq!(ask(&[]), Some(Holds::default()));
        assert_eq!(ask(&[decl(I32)]), Some(Holds::default()));
        assert_eq!(ask(&[decl(POINT)]), None);
    }

    /// A clause writing the subtrait's own parameter answers at what the bound
    /// supplies for it, through every step of a chain:
    /// `trait Top<X>: Sub<X>`, `trait Sub<Y>: Base<Y>`, and `T: Top<i32>`.
    #[test]
    fn a_supertrait_clause_answers_at_the_bounds_arguments() {
        let p = Builder::default()
            .supertrait_args(
                ALPHA,
                ParamBound::new(SUB, vec![SolverType::Param(0)].into()),
            )
            .supertrait_args(
                SUB,
                ParamBound::new(BASE, vec![SolverType::Param(0)].into()),
            )
            .build();
        let bound = Env {
            param_bounds: vec![vec![ParamBound::new(ALPHA, vec![decl(I32)].into())]],
            param_fn_bounds: Vec::new(),
        };
        let ask = |trait_: TraitDeclId, args: &[SolverType]| {
            holds_with_args(&p, &bound, &SolverType::Param(0), trait_, args)
        };
        assert_eq!(ask(SUB, &[decl(I32)]), Some(Holds::default()));
        assert_eq!(ask(BASE, &[decl(I32)]), Some(Holds::default()));
        assert_eq!(ask(BASE, &[decl(POINT)]), None);
    }

    /// A clause writing `Self` writes the bounded type: `trait Top: Base<Self>`
    /// and `T: Top` answer `Base<T>`, and nothing else.
    #[test]
    fn a_clause_writing_self_answers_at_the_bounded_type() {
        let p = Builder::default()
            .supertrait_args(
                ALPHA,
                ParamBound::new(BASE, vec![SolverType::Param(CLAUSE_SELF)].into()),
            )
            .build();
        let bound = Env {
            param_bounds: vec![vec![ParamBound::bare(ALPHA)]],
            param_fn_bounds: Vec::new(),
        };
        let ask =
            |args: &[SolverType]| holds_with_args(&p, &bound, &SolverType::Param(0), BASE, args);
        assert_eq!(ask(&[SolverType::Param(0)]), Some(Holds::default()));
        assert_eq!(ask(&[decl(POINT)]), None);
    }

    /// A parameter the bound leaves at a `Self` default is the bounded type
    /// itself, down the clause: `trait Top<X = Self>: Sub<X>` and `T: Top`
    /// answer `Sub<T>`.
    #[test]
    fn a_self_default_reaches_a_clause_as_the_subject() {
        let mut p = Builder::default()
            .supertrait_args(
                ALPHA,
                ParamBound::new(SUB, vec![SolverType::Param(0)].into()),
            )
            .build();
        p.traits.entry(ALPHA).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        let bound = env(vec![vec![ALPHA]]);
        let ask =
            |args: &[SolverType]| holds_with_args(&p, &bound, &SolverType::Param(0), SUB, args);
        assert_eq!(ask(&[SolverType::Param(0)]), Some(Holds::default()));
        assert_eq!(ask(&[decl(I32)]), None);
    }

    /// A clause spreading the subtrait's pack reads the run of arguments the
    /// pack absorbs: `trait Alpha<..X>: Sub<[..X]>` and `T: Alpha<i32, Point>`
    /// answer `Sub<[i32, Point]>`.
    #[test]
    fn a_pack_spread_in_a_clause_reads_the_absorbed_arguments() {
        let mut p = Builder::default()
            .supertrait_args(
                ALPHA,
                ParamBound::new(
                    SUB,
                    vec![SolverType::Tuple(vec![SolverType::Pack(0)].into())].into(),
                ),
            )
            .build();
        let alpha = p.traits.entry(ALPHA).or_default();
        alpha.arg_defaults = vec![None];
        alpha.pack = Some(0);
        let bound = Env {
            param_bounds: vec![vec![ParamBound::new(
                ALPHA,
                vec![decl(I32), decl(POINT)].into(),
            )]],
            param_fn_bounds: Vec::new(),
        };
        let ask =
            |args: &[SolverType]| holds_with_args(&p, &bound, &SolverType::Param(0), SUB, args);
        let pair = SolverType::Tuple(vec![decl(I32), decl(POINT)].into());
        assert_eq!(ask(&[pair]), Some(Holds::default()));
        assert_eq!(ask(&[SolverType::Tuple(vec![decl(I32)].into())]), None);
    }

    /// A pack the bound stops short of absorbs nothing and moves no default:
    /// `trait Alpha<A = i32, ..P>: Sub<A>` and `T: Alpha` answer `Sub<i32>`.
    #[test]
    fn a_pack_past_the_written_arguments_leaves_the_defaults_in_place() {
        let mut p = Builder::default()
            .supertrait_args(
                ALPHA,
                ParamBound::new(SUB, vec![SolverType::Param(0)].into()),
            )
            .build();
        let alpha = p.traits.entry(ALPHA).or_default();
        alpha.arg_defaults = vec![Some(ArgDefault::Type(decl(I32))), None];
        alpha.pack = Some(1);
        let bound = env(vec![vec![ALPHA]]);
        let ask =
            |args: &[SolverType]| holds_with_args(&p, &bound, &SolverType::Param(0), SUB, args);
        assert_eq!(ask(&[decl(I32)]), Some(Holds::default()));
        assert_eq!(ask(&[SolverType::Tuple(Vec::new().into())]), None);
    }

    /// A clause writing no argument says the supertrait's declared defaults, so
    /// `T: Gauge` over `trait Gauge: Add` does not answer `Add<i32>`.
    #[test]
    fn a_bare_supertrait_clause_does_not_answer_a_written_argument() {
        let mut p = Builder::default().supertrait(SUB, BASE).build();
        p.traits.entry(BASE).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        let bound = env(vec![vec![SUB]]);
        let ask =
            |args: &[SolverType]| holds_with_args(&p, &bound, &SolverType::Param(0), BASE, args);
        assert_eq!(ask(&[]), Some(Holds::default()));
        assert_eq!(ask(&[decl(I32)]), None);
    }

    /// The ways a bound holds that are properties of the type arrive as facts,
    /// and a fact's answer owes the body, as a derived impl's does.
    #[test]
    fn a_fact_answers_and_owes_the_body() {
        let p = Builder::default().fact(POINT, EQ, Fact::default()).build();
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), EQ),
            Some(Holds {
                requests: vec![DerivationRequest {
                    ty: decl(POINT),
                    trait_: EQ,
                    structural: false,
                }],
                ..Holds::default()
            })
        );
        assert_eq!(holds(&p, &Env::default(), &decl(I32), EQ), None);
    }

    /// A template writes a hole its field holds by `&` under a head of its own,
    /// and `Holes` still names the hole.
    #[test]
    fn a_fact_reads_an_element_held_by_reference_as_the_element() {
        let holes = AssocId(0);
        let fact = Fact {
            assoc: vec![(holes, SolverType::Tuple(vec![SolverType::Pack(0)].into()))],
        };
        let mut p = Builder::default().fact(LIST, EQ, fact).build();
        p.held_by_ref = Some(POINT);
        let held = SolverType::Decl(POINT, vec![decl(I32)].into());
        let ty = list_of(SolverType::Tuple(vec![held, decl(I32)].into()));
        let answer = holds(&p, &Env::default(), &ty, EQ).expect("the fact answers");
        assert_eq!(
            answer.assoc_at(holes, &[]),
            Some(SolverType::Tuple(vec![decl(I32), decl(I32)].into()))
        );
    }

    /// A fact is stated of a declaration and answers for every instance:
    /// `Pair<String>` is a struct because `Pair` is.
    #[test]
    fn a_fact_answers_for_every_instance_of_its_declaration() {
        let p = Builder::default()
            .fact(LIST, ALPHA, Fact::default())
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &list_of(decl(I32)), ALPHA),
            Some(Holds {
                requests: vec![DerivationRequest {
                    ty: list_of(decl(I32)),
                    trait_: ALPHA,
                    structural: false,
                }],
                ..Holds::default()
            })
        );
    }

    /// `&T` holds a bound `T` holds, by auto-deref at the call — unless the
    /// trait says otherwise: the `Ref` markers hold of every reference, and
    /// `Ord` of none. A reference's own impl is asked first.
    #[test]
    fn a_reference_answers_by_the_trait_s_reference_rule() {
        let mut p = Builder::default()
            .concrete(ALPHA, decl(POINT))
            .concrete(BETA, decl(POINT))
            .concrete(SUB, ref_to(decl(I32)))
            .build();
        p.traits.insert(
            BETA,
            TraitDef {
                on_ref: RefRule::Never,
                ..TraitDef::default()
            },
        );
        p.traits.insert(
            MARKER,
            TraitDef {
                on_ref: RefRule::Always,
                ..TraitDef::default()
            },
        );
        let ask = |ty: SolverType, trait_: TraitDeclId| holds(&p, &Env::default(), &ty, trait_);
        assert_eq!(ask(ref_to(decl(POINT)), ALPHA), Some(Holds::default()));
        assert_eq!(ask(ref_to(decl(I32)), ALPHA), None);
        assert_eq!(ask(ref_to(decl(POINT)), BETA), None);
        assert_eq!(ask(ref_to(decl(I32)), MARKER), Some(Holds::default()));
        assert_eq!(ask(decl(I32), MARKER), None);
        assert_eq!(ask(ref_to(decl(I32)), SUB), Some(Holds::default()));
        assert_eq!(ask(decl(I32), SUB), None);
    }

    /// `impl<T: Alpha> Beta for T` answers `Point: Beta` exactly when
    /// `Point: Alpha` does.
    #[test]
    fn a_blanket_answers_through_its_bound() {
        let p = Builder::default()
            .bounded(BETA, SolverType::Param(0), vec![ALPHA])
            .build();
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), BETA), None);

        let p = Builder::default()
            .bounded(BETA, SolverType::Param(0), vec![ALPHA])
            .concrete(ALPHA, decl(POINT))
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), BETA),
            Some(Holds::default())
        );
    }

    /// `impl<T: Eq> Eq for List<T>` descends into the type argument the match
    /// bound, so the question changes subject and terminates.
    #[test]
    fn a_bounded_head_impl_asks_about_its_argument() {
        let p = Builder::default()
            .bounded(EQ, list_of(SolverType::Param(0)), vec![EQ])
            .concrete(EQ, decl(I32))
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &list_of(decl(I32)), EQ),
            Some(Holds::default())
        );
        assert_eq!(holds(&p, &Env::default(), &list_of(decl(POINT)), EQ), None);
    }

    /// Nested, so the recursion is more than one step deep.
    #[test]
    fn a_bounded_head_impl_descends_as_far_as_it_needs() {
        let p = Builder::default()
            .bounded(EQ, list_of(SolverType::Param(0)), vec![EQ])
            .concrete(EQ, decl(I32))
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &list_of(list_of(decl(I32))), EQ),
            Some(Holds::default())
        );
    }

    /// `impl<T: Alpha> Beta for T` beside `impl<T: Beta> Alpha for T` grounds
    /// neither trait; answering yes to the repeated goal would ground both.
    #[test]
    fn an_ungrounded_cycle_holds_of_nothing() {
        let p = Builder::default()
            .bounded(BETA, SolverType::Param(0), vec![ALPHA])
            .bounded(ALPHA, SolverType::Param(0), vec![BETA])
            .build();
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), ALPHA), None);
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), BETA), None);
    }

    /// A cycle grounded at one type holds there and nowhere else.
    #[test]
    fn a_cycle_grounded_by_an_impl_holds_where_it_is_grounded() {
        let p = Builder::default()
            .bounded(BETA, SolverType::Param(0), vec![ALPHA])
            .bounded(ALPHA, SolverType::Param(0), vec![BETA])
            .concrete(ALPHA, decl(POINT))
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), BETA),
            Some(Holds::default())
        );
        assert_eq!(holds(&p, &Env::default(), &decl(I32), BETA), None);
    }

    /// A blanket keyed on the trait it implements is its own cycle.
    #[test]
    fn a_blanket_bounded_by_its_own_trait_holds_of_nothing() {
        let p = Builder::default()
            .bounded(ALPHA, SolverType::Param(0), vec![ALPHA])
            .build();
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), ALPHA), None);
    }

    /// A request found behind a blanket reaches the caller: the body is owed
    /// whether the answer came directly or through a chain.
    #[test]
    fn a_request_travels_out_through_a_blanket() {
        let request = DerivationRequest {
            ty: decl(POINT),
            trait_: EQ,
            structural: false,
        };
        let p = Builder::default()
            .bounded(BETA, SolverType::Param(0), vec![EQ])
            .fact(POINT, EQ, Fact::default())
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), BETA),
            Some(Holds {
                requests: vec![request],
                ..Holds::default()
            })
        );
    }

    /// One parameter at two positions must be one type.
    #[test]
    fn a_repeated_parameter_must_match_one_type() {
        let pair = |a: SolverType, b: SolverType| SolverType::Decl(LIST, vec![a, b].into());
        let p = Builder::default()
            .bounded(
                ALPHA,
                pair(SolverType::Param(0), SolverType::Param(0)),
                vec![],
            )
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &pair(decl(I32), decl(I32)), ALPHA),
            Some(Holds::default())
        );
        assert_eq!(
            holds(&p, &Env::default(), &pair(decl(I32), decl(POINT)), ALPHA),
            None
        );
    }

    #[test]
    fn a_reference_impl_answers_only_for_a_reference() {
        let p = Builder::default()
            .bounded(ALPHA, ref_to(SolverType::Param(0)), vec![])
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &ref_to(decl(POINT)), ALPHA),
            Some(Holds::default())
        );
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), ALPHA), None);
        let mut_ref = SolverType::Ref {
            is_mut: true,
            inner: Box::new(decl(POINT)),
        };
        assert_eq!(holds(&p, &Env::default(), &mut_ref, ALPHA), None);
    }

    /// `impl Serialize for Handler;` is written to make the pair exist where no
    /// bound would have asked for it (WEP 2026-06-25), so it answers, and the
    /// body it asks for travels out with the answer.
    #[test]
    fn a_derivation_request_answers_and_owes_the_body() {
        let p = Builder::default()
            .impl_(ImplDef {
                origin: ImplOrigin::Marker,
                ..concrete(EQ, decl(POINT))
            })
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), EQ),
            Some(Holds {
                requests: vec![DerivationRequest {
                    ty: decl(POINT),
                    trait_: EQ,
                    structural: false,
                }],
                ..Holds::default()
            })
        );
    }

    /// A derived `Sub` body owes the derived `Base` body beside it, so a
    /// generic body bound by `Sub` finds `Base` there too.
    #[test]
    fn an_owed_body_owes_its_supertraits_body() {
        let derived = |trait_| ImplDef {
            origin: ImplOrigin::Derived,
            ..concrete(trait_, decl(POINT))
        };
        let p = Builder::default()
            .supertrait(SUB, BASE)
            .impl_(derived(SUB))
            .impl_(derived(BASE))
            .build();
        let env = Env::default();
        let held = holds(&p, &env, &decl(POINT), SUB).expect("`Sub` holds");
        let owed: Vec<TraitDeclId> = owed(&p, &env, held.requests)
            .into_iter()
            .map(|request| request.trait_)
            .collect();
        assert_eq!(owed, [SUB, BASE]);
    }

    /// `Inspect` holds of everything before any body exists. The unbounded
    /// blanket that would say so is rejected, so the trait says it itself.
    #[test]
    fn a_trait_that_holds_for_all_answers_for_anything() {
        let mut p = Program::default();
        p.traits.insert(
            ALPHA,
            TraitDef {
                holds_for_all: true,
                ..TraitDef::default()
            },
        );
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), ALPHA),
            Some(Holds::default())
        );
        assert_eq!(
            holds(&p, &Env::default(), &SolverType::Param(3), ALPHA),
            Some(Holds::default())
        );
    }

    /// `type Duration = u64`: the newtype has no impl of its own, so its base
    /// answers (WEP 2026-01-29).
    #[test]
    fn a_newtype_inherits_its_base_impls() {
        const DURATION: TypeDeclId = TypeDeclId(9);
        let mut p = Builder::default().concrete(ALPHA, decl(I32)).build();
        p.types.insert(
            DURATION,
            TypeDef {
                newtype_base: Some(decl(I32)),
            },
        );
        assert_eq!(
            holds(&p, &Env::default(), &decl(DURATION), ALPHA),
            Some(Holds::default())
        );
    }

    /// A newtype writing `eq` alone withholds its base's `Ord`, and only that.
    #[test]
    fn a_newtype_does_not_inherit_what_it_withholds() {
        const COARSE: TypeDeclId = TypeDeclId(9);
        let mut p = Builder::default()
            .concrete(ALPHA, decl(I32))
            .concrete(BETA, decl(I32))
            .build();
        p.types.insert(
            COARSE,
            TypeDef {
                newtype_base: Some(decl(I32)),
            },
        );
        p.comparisons = Some((EQ, ALPHA));
        p.push_impl(concrete(EQ, decl(COARSE)));
        assert_eq!(holds(&p, &Env::default(), &decl(COARSE), ALPHA), None);
        assert_eq!(
            holds(&p, &Env::default(), &decl(COARSE), BETA),
            Some(Holds::default())
        );
    }

    /// A withheld trait is not there, a marker asking for it included; a
    /// written impl is the one thing that answers it.
    #[test]
    fn only_a_written_impl_answers_what_is_withheld() {
        let mut p = Builder::default().build();
        p.comparisons = Some((EQ, ALPHA));
        p.push_impl(ImplDef {
            origin: ImplOrigin::Marker,
            ..concrete(ALPHA, decl(POINT))
        });
        assert!(holds(&p, &Env::default(), &decl(POINT), ALPHA).is_some());
        p.push_impl(concrete(EQ, decl(POINT)));
        assert_eq!(holds(&p, &Env::default(), &decl(POINT), ALPHA), None);
        p.push_impl(concrete(ALPHA, decl(POINT)));
        assert!(holds(&p, &Env::default(), &decl(POINT), ALPHA).is_some());
    }

    /// Each instance reads its own row, by the written impls reaching it; a
    /// concrete impl answers before a generic one.
    #[test]
    fn each_instance_reads_its_own_comparison_row() {
        const ORD: TraitDeclId = BETA;
        let row = |program: &Program, ty: SolverType| {
            comparison_row(program, Asking::first(&Env::default()), &ty)
        };
        let mut p = Builder::default().build();
        p.comparisons = Some((EQ, ORD));
        let ord_for_all = p.push_impl(generic(1, concrete(ORD, list_of(SolverType::Param(0)))));
        p.push_impl(concrete(EQ, list_of(decl(I32))));
        assert_eq!(row(&p, list_of(decl(POINT))), Some((ORD, ord_for_all)));
        assert_eq!(row(&p, list_of(decl(I32))), None);
        assert_eq!(row(&p, ref_to(list_of(decl(POINT)))), None);

        let mut p = Builder::default().build();
        p.comparisons = Some((EQ, ORD));
        p.push_impl(generic(1, concrete(EQ, list_of(SolverType::Param(0)))));
        let eq_for_i32 = p.push_impl(concrete(EQ, list_of(decl(I32))));
        assert_eq!(row(&p, list_of(decl(I32))), Some((EQ, eq_for_i32)));
    }

    /// `type MyList<T> = List<T>` inherits at its own arguments.
    #[test]
    fn a_generic_newtype_inherits_at_its_arguments() {
        const MY_LIST: TypeDeclId = TypeDeclId(9);
        let mut p = Builder::default()
            .bounded(EQ, list_of(SolverType::Param(0)), vec![EQ])
            .concrete(EQ, decl(I32))
            .build();
        p.types.insert(
            MY_LIST,
            TypeDef {
                newtype_base: Some(list_of(SolverType::Param(0))),
            },
        );
        assert_eq!(
            holds(
                &p,
                &Env::default(),
                &SolverType::Decl(MY_LIST, vec![decl(I32)].into()),
                EQ
            ),
            Some(Holds::default())
        );
        assert_eq!(
            holds(
                &p,
                &Env::default(),
                &SolverType::Decl(MY_LIST, vec![decl(POINT)].into()),
                EQ
            ),
            None
        );
    }

    /// The newtype's own impl answers before the base's is asked.
    #[test]
    fn a_newtype_own_impl_answers_first() {
        const DURATION: TypeDeclId = TypeDeclId(9);
        let mut p = Builder::default()
            .concrete(ALPHA, decl(I32))
            .impl_(ImplDef {
                origin: ImplOrigin::Marker,
                ..concrete(ALPHA, decl(DURATION))
            })
            .build();
        p.types.insert(
            DURATION,
            TypeDef {
                newtype_base: Some(decl(I32)),
            },
        );
        // Answered through the marker, so it owes the body; through the base
        // it would owe nothing.
        assert_eq!(
            holds(&p, &Env::default(), &decl(DURATION), ALPHA),
            Some(Holds {
                requests: vec![DerivationRequest {
                    ty: decl(DURATION),
                    trait_: ALPHA,
                    structural: false,
                }],
                ..Holds::default()
            })
        );
    }

    /// `impl<..T> Alpha for (..T)` answers for every tuple, the empty tuple
    /// `[]` included: the pack takes whatever the tuple has.
    #[test]
    fn a_pack_target_matches_a_tuple_of_any_arity() {
        let p = Builder::default()
            .bounded(
                ALPHA,
                SolverType::Tuple(vec![SolverType::Pack(0)].into()),
                vec![],
            )
            .build();
        for tuple in [
            SolverType::Tuple(vec![].into()),
            SolverType::Tuple(vec![decl(I32)].into()),
            SolverType::Tuple(vec![decl(I32), decl(POINT)].into()),
        ] {
            assert_eq!(
                holds(&p, &Env::default(), &tuple, ALPHA),
                Some(Holds::default()),
                "{tuple:?}"
            );
        }
        assert_eq!(holds(&p, &Env::default(), &decl(I32), ALPHA), None);
    }

    /// `impl<A, ..T> Alpha for (A, ..T)`: the fixed prefix must be there, and
    /// the pack takes the rest.
    #[test]
    fn a_pack_after_a_prefix_needs_the_prefix() {
        let p = Builder::default()
            .impl_(ImplDef {
                params: vec![ParamDef::bounded(vec![BETA]), ParamDef::default()],
                ..concrete(
                    ALPHA,
                    SolverType::Tuple(vec![SolverType::Param(0), SolverType::Pack(1)].into()),
                )
            })
            .concrete(BETA, decl(I32))
            .build();
        assert_eq!(
            holds(
                &p,
                &Env::default(),
                &SolverType::Tuple(vec![].into()),
                ALPHA
            ),
            None
        );
        assert_eq!(
            holds(
                &p,
                &Env::default(),
                &SolverType::Tuple(vec![decl(I32)].into()),
                ALPHA
            ),
            Some(Holds::default())
        );
        assert_eq!(
            holds(
                &p,
                &Env::default(),
                &SolverType::Tuple(vec![decl(I32), decl(POINT), decl(POINT)].into()),
                ALPHA
            ),
            Some(Holds::default())
        );
        // The prefix parameter's bound is checked: `Point` is not `Beta`.
        assert_eq!(
            holds(
                &p,
                &Env::default(),
                &SolverType::Tuple(vec![decl(POINT)].into()),
                ALPHA
            ),
            None
        );
    }

    /// `impl Alpha for Point` under `trait Alpha<Rhs = Self>` implements
    /// `Alpha<Point>`: the argument it leaves unwritten is the declared
    /// default at its target, so asking it at `i32` binds nothing.
    #[test]
    fn an_unwritten_trait_argument_is_its_default_at_the_target() {
        let mut p = Builder::default().concrete(ALPHA, decl(POINT)).build();
        p.traits.entry(ALPHA).or_default().arg_defaults = vec![Some(ArgDefault::SelfType)];
        let any = SolverType::Var(Var::Infer {
            id: 0,
            literal: false,
        });
        let at = |arg: SolverType| {
            impl_binding(
                &p,
                &Env::default(),
                p.impl_def(ImplId(0)),
                &any,
                &p.asked_per_param(Some(ALPHA), &[Some(arg)]),
            )
        };
        assert!(at(decl(POINT)).is_some());
        assert!(at(decl(I32)).is_none());
    }

    /// `impl<..T> Alpha for (..T, i32)`: the fixed suffix must be there, and
    /// the pack takes what precedes it.
    #[test]
    fn a_pack_before_a_suffix_needs_the_suffix() {
        let p = Builder::default()
            .bounded(
                ALPHA,
                SolverType::Tuple(vec![SolverType::Pack(0), decl(I32)].into()),
                vec![],
            )
            .build();
        for tuple in [
            SolverType::Tuple(vec![decl(I32)].into()),
            SolverType::Tuple(vec![decl(POINT), decl(POINT), decl(I32)].into()),
        ] {
            assert_eq!(
                holds(&p, &Env::default(), &tuple, ALPHA),
                Some(Holds::default()),
                "{tuple:?}"
            );
        }
        for tuple in [
            SolverType::Tuple(vec![].into()),
            SolverType::Tuple(vec![decl(I32), decl(POINT)].into()),
        ] {
            assert_eq!(holds(&p, &Env::default(), &tuple, ALPHA), None, "{tuple:?}");
        }
    }

    /// `impl<..T: Beta> Alpha for (..T)` asked of `(..&F)`: the bound is asked
    /// of `&F`, one step of the mapped pack, which `F: Beta` answers.
    #[test]
    fn a_bound_on_a_pack_asks_a_mapped_pack_at_one_step() {
        let p = Builder::default()
            .bounded(
                ALPHA,
                SolverType::Tuple(vec![SolverType::Pack(0)].into()),
                vec![BETA],
            )
            .build();
        let step = SolverType::Element(0, PackStep::Mapped(0));
        let mapped = SolverType::MappedPack(0, Box::new(ref_to(step)));
        let ty = SolverType::Tuple(vec![mapped].into());
        let ask = |bounds: Vec<ParamBound>| {
            let env = Env {
                param_bounds: vec![bounds],
                ..Env::default()
            };
            holds(&p, &env, &ty, ALPHA).is_some()
        };
        assert!(ask(vec![ParamBound::bare(BETA)]));
        assert!(!ask(vec![]));
    }

    /// A pack inside a mapped pack's argument splices: `(..&T)` at
    /// `T = (I32, ..&U)` is `(&I32, ..&&U)`.
    #[test]
    fn a_mapped_pack_maps_each_element_its_pack_becomes() {
        let mapped = |index, step| SolverType::MappedPack(index, Box::new(step));
        let step = |index| SolverType::Element(index, PackStep::Mapped(0));
        let ty = SolverType::Tuple(vec![mapped(0, ref_to(step(0)))].into());
        let run = vec![decl(I32), mapped(1, ref_to(step(1)))];
        let at = ty.map_params(&|_| Some(SolverType::Tuple(run.clone().into())));
        let each = vec![ref_to(decl(I32)), mapped(1, ref_to(ref_to(step(1))))];
        assert_eq!(at, Some(SolverType::Tuple(each.into())));
    }

    /// `impl<T: Beta> Alpha for (T, T)` asked over two walks of `..F`, where
    /// `F: Beta`: the elements of one walk are one type, and those of two are
    /// not.
    #[test]
    fn two_walks_of_one_pack_hold_two_elements() {
        let p = Builder::default()
            .bounded(
                ALPHA,
                SolverType::Tuple(vec![SolverType::Param(0), SolverType::Param(0)].into()),
                vec![BETA],
            )
            .build();
        let env = Env {
            param_bounds: vec![vec![ParamBound::bare(BETA)]],
            ..Env::default()
        };
        let walked = |walk| SolverType::Element(0, PackStep::Walk(walk));
        let ask = |a, b| {
            let pair = SolverType::Tuple(vec![walked(a), walked(b)].into());
            holds(&p, &env, &pair, ALPHA).is_some()
        };
        assert!(ask(0, 0));
        assert!(!ask(0, 1));
    }

    /// `impl<..T: Beta> Alpha for (..T)`: a bound on the pack holds of each
    /// element the pack took, so one element that is not `Beta` refuses the
    /// tuple, and the empty tuple has nothing to refuse it.
    #[test]
    fn a_bound_on_a_pack_holds_of_every_element() {
        let p = Builder::default()
            .bounded(
                ALPHA,
                SolverType::Tuple(vec![SolverType::Pack(0)].into()),
                vec![BETA],
            )
            .concrete(BETA, decl(I32))
            .build();
        let ask = |elems: Vec<SolverType>| {
            holds(&p, &Env::default(), &SolverType::Tuple(elems.into()), ALPHA)
        };
        assert_eq!(ask(vec![]), Some(Holds::default()));
        assert_eq!(ask(vec![decl(I32), decl(I32)]), Some(Holds::default()));
        assert_eq!(ask(vec![decl(I32), decl(POINT)]), None);
    }

    /// `trait Mul<Rhs = Self>`: a bound `T: Mul` asks for `Mul<T>`. An impl
    /// restating the default answers, written or elided; one of another
    /// instantiation does not (`error_bound_needs_default_instantiation`).
    #[test]
    fn an_impl_answers_a_bare_bound_only_at_the_trait_s_defaults() {
        const MUL: TraitDeclId = TraitDeclId(9);
        const CM: TypeDeclId = TypeDeclId(10);
        const INCH: TypeDeclId = TypeDeclId(11);
        let mul = |target: TypeDeclId, args: Vec<SolverType>| ImplDef {
            trait_args: args.into(),
            ..concrete(MUL, decl(target))
        };
        let mut p = Builder::default()
            .impl_(mul(CM, vec![decl(INCH)]))
            .impl_(mul(INCH, vec![decl(INCH)]))
            .impl_(mul(POINT, vec![]))
            .build();
        p.traits.insert(
            MUL,
            TraitDef {
                arg_defaults: vec![Some(ArgDefault::SelfType)],
                ..TraitDef::default()
            },
        );
        assert_eq!(holds(&p, &Env::default(), &decl(CM), MUL), None);
        assert_eq!(
            holds(&p, &Env::default(), &decl(INCH), MUL),
            Some(Holds::default())
        );
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), MUL),
            Some(Holds::default())
        );
    }

    /// `impl<T: Mul<Output = T>> Product for T`: the impl answering `T: Mul`
    /// must bind `Output` to `T` itself. One binding it to something else
    /// refuses the blanket; one binding nothing is not refuted.
    #[test]
    fn a_pin_on_a_bound_needs_the_answering_impl_to_bind_it_so() {
        const MUL: TraitDeclId = TraitDeclId(9);
        const PRODUCT: TraitDeclId = TraitDeclId(10);
        const OUTPUT: AssocId = AssocId(0);
        const CM: TypeDeclId = TypeDeclId(10);
        const AREA: TypeDeclId = TypeDeclId(11);
        const INCH: TypeDeclId = TypeDeclId(12);
        let mut p = Builder::default()
            .impl_(ImplDef {
                params: vec![ParamDef {
                    bounds: vec![
                        ParamBound::bare(MUL).asking(OUTPUT, Asked::Pin(SolverType::Param(0))),
                    ],
                    ..ParamDef::default()
                }],
                ..concrete(PRODUCT, SolverType::Param(0))
            })
            .concrete(MUL, decl(CM))
            .concrete(MUL, decl(INCH))
            .concrete(MUL, decl(POINT))
            .build();
        p.assoc_bindings
            .insert(ImplId(1), vec![(OUTPUT, decl(AREA))]);
        p.assoc_bindings
            .insert(ImplId(2), vec![(OUTPUT, decl(INCH))]);
        assert_eq!(holds(&p, &Env::default(), &decl(CM), PRODUCT), None);
        assert_eq!(
            holds(&p, &Env::default(), &decl(INCH), PRODUCT),
            Some(Holds::default())
        );
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), PRODUCT),
            Some(Holds::default())
        );
        // The answer reports what the impl binds, at the receiver.
        assert_eq!(
            holds(&p, &Env::default(), &decl(CM), MUL).and_then(|held| held.assoc_at(OUTPUT, &[])),
            Some(decl(AREA))
        );
    }

    /// `impl<T: Mul<Output = U>, U> Product for T`: `U` is read off the
    /// projection, not checked against it, so the blanket answers whatever
    /// `Output` is.
    #[test]
    fn a_pin_naming_an_unbound_parameter_reads_the_projection() {
        const MUL: TraitDeclId = TraitDeclId(9);
        const PRODUCT: TraitDeclId = TraitDeclId(10);
        const OUTPUT: AssocId = AssocId(0);
        const CM: TypeDeclId = TypeDeclId(10);
        const AREA: TypeDeclId = TypeDeclId(11);
        let mut p = Builder::default()
            .impl_(ImplDef {
                params: vec![
                    ParamDef {
                        bounds: vec![
                            ParamBound::bare(MUL).asking(OUTPUT, Asked::Pin(SolverType::Param(1))),
                        ],
                        ..ParamDef::default()
                    },
                    ParamDef::default(),
                ],
                ..concrete(PRODUCT, SolverType::Param(0))
            })
            .concrete(MUL, decl(CM))
            .build();
        p.assoc_bindings
            .insert(ImplId(1), vec![(OUTPUT, decl(AREA))]);
        assert_eq!(
            holds(&p, &Env::default(), &decl(CM), PRODUCT),
            Some(Holds::default())
        );
        // The binding reads `U` off the projection too.
        let binding = impl_binding(
            &p,
            &Env::default(),
            p.impl_def(ImplId(0)),
            &decl(CM),
            &ParamArgs::default(),
        )
        .expect("the blanket reaches `Cm`");
        assert_eq!(binding.params, vec![Some(decl(CM)), Some(decl(AREA))]);
    }

    /// `impl Mul for Cm { type Output = <Cm as Mul>::Output; }`: the member
    /// names itself, so reading it states nothing.
    #[test]
    fn a_member_naming_itself_states_nothing() {
        const MUL: TraitDeclId = TraitDeclId(9);
        const OUTPUT: AssocId = AssocId(0);
        const CM: TypeDeclId = TypeDeclId(10);
        let mut p = Builder::default().concrete(MUL, decl(CM)).build();
        let itself = SolverType::Projection {
            base: Box::new(decl(CM)),
            trait_: MUL,
            trait_args: None,
            assoc: OUTPUT,
            args: Vec::new().into(),
        };
        p.assoc_bindings.insert(ImplId(0), vec![(OUTPUT, itself)]);
        let read = member(
            &p,
            &Env::default(),
            &decl(CM),
            MUL,
            &WrittenArgs::default(),
            OUTPUT,
            &[],
        );
        assert_eq!(read, MemberRead::NoOneAnswer);
    }

    /// `impl<R> Out<R> for Tag { type Item = R; }` written before `impl
    /// Out<String> for Tag { type Item = i32; }`, asked at `String`: the order
    /// selects the impl writing `String`, and its binding is the answer.
    #[test]
    fn a_member_reads_the_impl_the_order_selects() {
        const OUT: TraitDeclId = TraitDeclId(9);
        const ITEM: AssocId = AssocId(0);
        const TAG: TypeDeclId = TypeDeclId(10);
        const STRING: TypeDeclId = TypeDeclId(11);
        const I32: TypeDeclId = TypeDeclId(12);
        let mut p = Builder::default()
            .impl_(generic(
                1,
                ImplDef {
                    trait_args: vec![SolverType::Param(0)].into(),
                    ..concrete(OUT, decl(TAG))
                },
            ))
            .impl_(ImplDef {
                trait_args: vec![decl(STRING)].into(),
                ..concrete(OUT, decl(TAG))
            })
            .build();
        p.assoc_bindings
            .insert(ImplId(0), vec![(ITEM, SolverType::Param(0))]);
        p.assoc_bindings.insert(ImplId(1), vec![(ITEM, decl(I32))]);
        let read = member(
            &p,
            &Env::default(),
            &decl(TAG),
            OUT,
            &vec![decl(STRING)].into(),
            ITEM,
            &[],
        );
        assert_eq!(read, MemberRead::Answered(decl(I32)));
    }

    /// `impl Mix<Point> for X` and `impl Mix<X> for X` asked `X: Mix` bare:
    /// the trait holds at two argument lists, so no one answer is the bound's,
    /// which is not the trait being absent.
    #[test]
    fn a_member_asked_bare_of_two_argument_lists_has_no_one_answer() {
        const MIX: TraitDeclId = TraitDeclId(9);
        const OUT: AssocId = AssocId(0);
        const X: TypeDeclId = TypeDeclId(10);
        let mut p = Builder::default()
            .impl_(ImplDef {
                trait_args: vec![decl(POINT)].into(),
                ..concrete(MIX, decl(X))
            })
            .impl_(ImplDef {
                trait_args: vec![decl(X)].into(),
                ..concrete(MIX, decl(X))
            })
            .build();
        p.assoc_bindings.insert(ImplId(0), vec![(OUT, decl(POINT))]);
        p.assoc_bindings.insert(ImplId(1), vec![(OUT, decl(X))]);
        let read = member(
            &p,
            &Env::default(),
            &decl(X),
            MIX,
            &WrittenArgs::default(),
            OUT,
            &[],
        );
        assert_eq!(read, MemberRead::NoOneAnswer);
    }

    /// `impl<T> Mix<T> for Point { type Out = T; }` asked `Point: Mix` with no
    /// arguments: the impl answers at every argument list, so none is the one
    /// a bare bound names, and its `T` is no parameter of the asker's.
    #[test]
    fn a_member_asked_bare_of_an_impl_open_in_its_arguments_states_nothing() {
        const MIX: TraitDeclId = TraitDeclId(9);
        const OUT: AssocId = AssocId(0);
        let mut p = Builder::default()
            .impl_(generic(
                1,
                ImplDef {
                    trait_args: vec![SolverType::Param(0)].into(),
                    ..concrete(MIX, decl(POINT))
                },
            ))
            .build();
        p.assoc_bindings
            .insert(ImplId(0), vec![(OUT, SolverType::Param(0))]);
        let asker = Env {
            param_bounds: vec![Vec::new()],
            param_fn_bounds: vec![None],
        };
        let read = member(
            &p,
            &asker,
            &decl(POINT),
            MIX,
            &WrittenArgs::default(),
            OUT,
            &[],
        );
        assert_eq!(read, MemberRead::NoOneAnswer);
    }

    /// `impl<F: fn()> Beta for List<F>` asked at `List<?v>`: whether `?v` fits
    /// the bound waits on `?v`, so the binding says the match is undecided.
    #[test]
    fn a_closure_bound_met_by_a_variable_leaves_the_binding_undecided() {
        const FN_HEAD: TypeDeclId = TypeDeclId(12);
        let p = Builder::default()
            .impl_(ImplDef {
                params: vec![ParamDef {
                    fn_bound: Some(decl(FN_HEAD)),
                    ..ParamDef::default()
                }],
                ..concrete(BETA, list_of(SolverType::Param(0)))
            })
            .build();
        let open = SolverType::Var(Var::Infer {
            id: 0,
            literal: false,
        });
        let binding = impl_binding(
            &p,
            &Env::default(),
            p.impl_def(ImplId(0)),
            &list_of(open),
            &ParamArgs::default(),
        )
        .expect("the target meets `List<?v>`");
        assert!(binding.undecided);
        let binding = impl_binding(
            &p,
            &Env::default(),
            p.impl_def(ImplId(0)),
            &list_of(decl(FN_HEAD)),
            &ParamArgs::default(),
        )
        .expect("a function type fits the bound");
        assert!(!binding.undecided);
    }

    /// `impl<T, U: Alpha> Beta for List<T>`: nothing supplies `U`, so its bound
    /// can never be checked and the impl answers for no receiver.
    #[test]
    fn a_bound_on_a_parameter_nothing_supplies_answers_for_no_one() {
        let unsupplied = |bounds: Vec<TraitDeclId>| ImplDef {
            params: vec![ParamDef::default(), ParamDef::bounded(bounds)],
            ..concrete(BETA, list_of(SolverType::Param(0)))
        };
        let p = Builder::default()
            .impl_(unsupplied(vec![ALPHA]))
            .concrete(ALPHA, decl(I32))
            .build();
        assert_eq!(holds(&p, &Env::default(), &list_of(decl(I32)), BETA), None);
        let p = Builder::default().impl_(unsupplied(vec![])).build();
        assert_eq!(
            holds(&p, &Env::default(), &list_of(decl(I32)), BETA),
            Some(Holds::default())
        );
    }

    /// `impl<S: ReflectStruct<Fields = [..F]>, ..F: Arbitrary> Arbitrary for S`:
    /// the pack is read off the projection and its bound waits for
    /// monomorphization, so the blanket answers for every struct.
    #[test]
    fn a_bound_on_a_parameter_the_target_never_mentions_is_deferred() {
        const ARBITRARY: TraitDeclId = TraitDeclId(9);
        const FIELDS: AssocId = AssocId(0);
        let p = Builder::default()
            .impl_(ImplDef {
                params: vec![
                    ParamDef {
                        bounds: vec![ParamBound::bare(ALPHA).asking(
                            FIELDS,
                            Asked::Pin(SolverType::Tuple(vec![SolverType::Pack(1)].into())),
                        )],
                        ..ParamDef::default()
                    },
                    ParamDef::bounded(vec![ARBITRARY]),
                ],
                ..concrete(ARBITRARY, SolverType::Param(0))
            })
            .fact(POINT, ALPHA, Fact::default())
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &decl(POINT), ARBITRARY),
            Some(Holds {
                requests: vec![DerivationRequest {
                    ty: decl(POINT),
                    trait_: ALPHA,
                    structural: false,
                }],
                ..Holds::default()
            })
        );
        assert_eq!(holds(&p, &Env::default(), &decl(I32), ARBITRARY), None);
    }

    /// `impl<T: Alpha> Beta for T` answers no reference of its own: `&Point`
    /// is `Beta` through `Point` only where `Beta` lets a reference inherit.
    #[test]
    fn a_value_blanket_does_not_answer_for_a_reference() {
        let mut p = Builder::default()
            .bounded(BETA, SolverType::Param(0), vec![ALPHA])
            .concrete(ALPHA, decl(POINT))
            .build();
        assert_eq!(
            holds(&p, &Env::default(), &ref_to(decl(POINT)), BETA),
            Some(Holds::default())
        );
        p.traits.insert(
            BETA,
            TraitDef {
                on_ref: RefRule::Never,
                ..TraitDef::default()
            },
        );
        assert_eq!(holds(&p, &Env::default(), &ref_to(decl(POINT)), BETA), None);
    }
}
