//! The questions open on a query's stack, and which answers stand away from it.
//!
//! Only this module reads the stack, and reading it is what records that an
//! answer leans on it, so no answer given by what is open is shared.

use super::holds::{Holds, Verdict};
use super::program::{SolverType, TraitDeclId, Var, WrittenArgs};
use std::mem;

/// What a question's answer depends on, beside the bounds in force and the
/// questions open around it.
#[derive(PartialEq, Eq, Hash)]
pub(super) struct Question {
    pub(super) ty: SolverType,
    pub(super) trait_: TraitDeclId,
    /// The same trait asked at two instantiations is two questions, and only
    /// one of them may hold.
    pub(super) args: WrittenArgs,
    /// The newtype asked about, where `ty` is a base it inherits from.
    pub(super) subject: Option<SolverType>,
    /// The type the query answers about at the type itself.
    pub(super) at_itself: Option<SolverType>,
}

impl Question {
    /// Whether it names a parameter a match on the stack is still to bind,
    /// whose name another match takes once that one is over.
    fn names_a_local(&self) -> bool {
        let local = |ty: &SolverType| ty.mentions_var(&|var| matches!(var, Var::Local { .. }));
        local(&self.ty)
            || self.args.iter().any(local)
            || self.subject.as_ref().is_some_and(local)
            || self.at_itself.as_ref().is_some_and(local)
    }
}

struct Open {
    question: Question,
    through_member: bool,
    /// [`OpenQuestions::leaning_from`] of the questions around this one.
    leaning_around: usize,
}

pub(super) struct OpenQuestions {
    asking: Vec<Open>,
    /// The projections whose stated equality is being read, each with how many
    /// questions were open when it was first read.
    following: Vec<(SolverType, usize)>,
    /// The first position in `asking` whose question, or one asked under it,
    /// was answered by what is open around it: by reaching a question below
    /// that position again, or a projection followed around it. Such an answer
    /// stands only there.
    leaning_from: usize,
}

impl OpenQuestions {
    pub(super) fn new() -> Self {
        Self {
            asking: Vec::new(),
            following: Vec::new(),
            leaning_from: usize::MAX,
        }
    }

    /// How many questions are open.
    pub(super) fn asked(&self) -> usize {
        self.asking.len()
    }

    /// How many steps are open: questions, and projections being read.
    pub(super) fn steps(&self) -> usize {
        self.asking.len() + self.following.len()
    }

    /// The answer to a question that is open already, or `None` for one that
    /// is not.
    pub(super) fn reopened(
        &mut self,
        ty: &SolverType,
        trait_: TraitDeclId,
        args: &WrittenArgs,
        through_member: bool,
    ) -> Option<Verdict> {
        if let Some(at) = self.asking.iter().position(|Open { question, .. }| {
            question.ty == *ty && question.trait_ == trait_ && question.args == *args
        }) {
            self.leaning_from = self.leaning_from.min(at + 1);
            // Reached through a member, it is the type's own recursion, which
            // holds as a derived `Eq` holds of it; through bounds alone it
            // grounds nothing.
            let recursive =
                through_member || self.asking[at + 1..].iter().any(|open| open.through_member);
            return Some(if recursive {
                Verdict::Holds(Holds::default())
            } else {
                Verdict::Fails
            });
        }
        // The same question at fresh variables: each step down mints new ones
        // and asks it again, so descending decides nothing.
        let at = self.asking.iter().position(|Open { question, .. }| {
            let mut renaming = Vec::new();
            question.trait_ == trait_
                && question.ty.alike(ty, &mut renaming)
                && question.args.len() == args.len()
                && question
                    .args
                    .iter()
                    .zip(args.iter())
                    .all(|(a, b)| a.alike(b, &mut renaming))
        })?;
        self.leaning_from = self.leaning_from.min(at + 1);
        Some(Verdict::Unknown)
    }

    pub(super) fn open(&mut self, question: Question, through_member: bool) {
        self.asking.push(Open {
            question,
            through_member,
            leaning_around: mem::replace(&mut self.leaning_from, usize::MAX),
        });
    }

    /// Close the question opened last. Returns it where its answer stands
    /// wherever it is asked, and `None` where the answer leans on what is open
    /// around it or on a name bound there.
    pub(super) fn close(&mut self) -> Option<Question> {
        let Open {
            question,
            leaning_around,
            ..
        } = self.asking.pop().expect("a question is open");
        let leans = self.leaning_from <= self.asking.len();
        self.leaning_from = if leans {
            self.leaning_from.min(leaning_around)
        } else {
            leaning_around
        };
        (!leans && !question.names_a_local()).then_some(question)
    }

    /// Whether the equality stated for `projection` is being read already.
    /// One that leads back to it states nothing for it:
    /// `I: Src<Item = I::Item>`, or two bounds naming each other's.
    pub(super) fn follows(&mut self, projection: &SolverType) -> bool {
        let Some(&(_, open)) = self.following.iter().find(|(read, _)| read == projection) else {
            return false;
        };
        self.leaning_from = self.leaning_from.min(open);
        true
    }

    pub(super) fn follow(&mut self, projection: SolverType) {
        self.following.push((projection, self.asking.len()));
    }

    /// End the reading [`Self::follow`] began last.
    pub(super) fn followed(&mut self) {
        self.following.pop().expect("a projection is being read");
    }
}
