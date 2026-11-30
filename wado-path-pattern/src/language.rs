//! Path patterns as regular languages, to decide whether every path one set of
//! patterns admits lies in another set.
//!
//! A path is read as its names, each followed by `/`. The alphabet is the
//! characters the patterns spell, one symbol standing for every other
//! character, and `/`: a pattern cannot tell two characters it never names
//! apart, so that one symbol loses nothing.

use std::collections::{BTreeSet, VecDeque};
use std::iter;

use crate::{PathPattern, PatternComponent, SegmentPiece};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Symbol {
    Char(char),
    /// Any character but `/` that no pattern spells.
    Other,
    Slash,
}

#[derive(Debug, Clone, Copy)]
enum Label {
    Exact(char),
    /// Any character within a name.
    InName,
    /// Any character within a name but this one.
    InNameBut(char),
    Slash,
}

impl Label {
    fn takes(self, symbol: Symbol) -> bool {
        match self {
            Label::Exact(c) => symbol == Symbol::Char(c),
            Label::InName => symbol != Symbol::Slash,
            Label::InNameBut(c) => symbol != Symbol::Slash && symbol != Symbol::Char(c),
            Label::Slash => symbol == Symbol::Slash,
        }
    }
}

/// A nondeterministic automaton with empty moves, its start state `0`.
struct Nfa {
    moves: Vec<Vec<(Label, usize)>>,
    empties: Vec<Vec<usize>>,
    accept: usize,
}

impl Nfa {
    fn new(pattern: &PathPattern) -> Self {
        let mut nfa = Self {
            moves: vec![Vec::new()],
            empties: vec![Vec::new()],
            accept: 0,
        };
        let mut at = 0;
        for component in &pattern.components {
            at = match component {
                PatternComponent::Segment(pieces) => {
                    for piece in pieces {
                        at = match piece {
                            SegmentPiece::Char(c) => nfa.step(at, Label::Exact(*c)),
                            SegmentPiece::Star => {
                                let run = nfa.empty_step(at);
                                nfa.moves[run].push((Label::InName, run));
                                run
                            }
                        };
                    }
                    nfa.step(at, Label::Slash)
                }
                PatternComponent::AnyDepth => {
                    let between = nfa.empty_step(at);
                    let name = nfa.step(between, Label::InName);
                    nfa.moves[name].push((Label::InName, name));
                    nfa.moves[name].push((Label::Slash, between));
                    between
                }
            };
        }
        nfa.accept = at;
        nfa
    }

    /// Every path a module can have: one name or more, none of them empty,
    /// `.` or `..`, which a path names no file by.
    fn any_path() -> Self {
        let mut nfa = Self {
            moves: vec![Vec::new()],
            empties: vec![Vec::new()],
            accept: 0,
        };
        let name = nfa.fresh();
        let dot = nfa.fresh();
        let dots = nfa.fresh();
        let end = nfa.fresh();
        for start in [0, end] {
            nfa.moves[start].push((Label::InNameBut('.'), name));
            nfa.moves[start].push((Label::Exact('.'), dot));
        }
        nfa.moves[dot].push((Label::InNameBut('.'), name));
        nfa.moves[dot].push((Label::Exact('.'), dots));
        nfa.moves[dots].push((Label::InName, name));
        nfa.moves[name].push((Label::InName, name));
        nfa.moves[name].push((Label::Slash, end));
        nfa.accept = end;
        nfa
    }

    fn fresh(&mut self) -> usize {
        self.moves.push(Vec::new());
        self.empties.push(Vec::new());
        self.moves.len() - 1
    }

    fn step(&mut self, from: usize, label: Label) -> usize {
        let to = self.fresh();
        self.moves[from].push((label, to));
        to
    }

    fn empty_step(&mut self, from: usize) -> usize {
        let to = self.fresh();
        self.empties[from].push(to);
        to
    }

    fn closure(&self, states: impl IntoIterator<Item = usize>) -> BTreeSet<usize> {
        let mut reached = BTreeSet::new();
        let mut pending: Vec<usize> = states.into_iter().collect();
        while let Some(state) = pending.pop() {
            if reached.insert(state) {
                pending.extend(&self.empties[state]);
            }
        }
        reached
    }

    fn advance(&self, states: &BTreeSet<usize>, symbol: Symbol) -> BTreeSet<usize> {
        self.closure(states.iter().flat_map(|&state| {
            self.moves[state]
                .iter()
                .filter(move |(label, _)| label.takes(symbol))
                .map(|&(_, to)| to)
        }))
    }

    fn accepts(&self, states: &BTreeSet<usize>) -> bool {
        states.contains(&self.accept)
    }
}

fn spelled(pattern: &PathPattern) -> impl Iterator<Item = char> + '_ {
    pattern
        .components
        .iter()
        .flat_map(|component| match component {
            PatternComponent::Segment(pieces) => pieces
                .iter()
                .filter_map(|piece| match piece {
                    SegmentPiece::Char(c) => Some(*c),
                    SegmentPiece::Star => None,
                })
                .collect(),
            PatternComponent::AnyDepth => Vec::new(),
        })
}

/// A path that every set of `within` holds and `outside` does not, where a set
/// holds what any one of its patterns matches. `None` means the sets `within`
/// meet lie inside `outside`, however many paths exist: a pattern stands for
/// every path it would match.
///
/// The search can visit a number of states exponential in the components
/// following a `**`, which is why a caller bounds them where its patterns are
/// written.
#[must_use]
pub fn path_outside(within: &[&[PathPattern]], outside: &[PathPattern]) -> Option<String> {
    let mut alphabet: Vec<Symbol> = within
        .iter()
        .flat_map(|group| group.iter())
        .chain(outside)
        .flat_map(spelled)
        .collect::<BTreeSet<char>>()
        .into_iter()
        .map(Symbol::Char)
        .collect();
    let spelled_chars: BTreeSet<char> = alphabet
        .iter()
        .filter_map(|symbol| match symbol {
            Symbol::Char(c) => Some(*c),
            Symbol::Other | Symbol::Slash => None,
        })
        .collect();
    alphabet.extend([Symbol::Other, Symbol::Slash]);

    let group_nfas: Vec<Vec<Nfa>> = iter::once(vec![Nfa::any_path()])
        .chain(
            within
                .iter()
                .map(|group| group.iter().map(Nfa::new).collect()),
        )
        .collect();
    let outside_nfas: Vec<Nfa> = outside.iter().map(Nfa::new).collect();

    // One state set per automaton: the groups' in order, then the outside's.
    type Product = Vec<BTreeSet<usize>>;
    let all: Vec<&Nfa> = group_nfas.iter().flatten().chain(&outside_nfas).collect();
    let start: Product = all.iter().map(|nfa| nfa.closure([0])).collect();

    let found = |product: &Product| {
        let (groups, outside) = split(&group_nfas, product);
        groups
            .iter()
            .all(|(group, sets)| group.iter().zip(*sets).any(|(nfa, set)| nfa.accepts(set)))
            && !outside_nfas
                .iter()
                .zip(outside)
                .any(|(nfa, set)| nfa.accepts(set))
    };
    let alive = |product: &Product| {
        split(&group_nfas, product)
            .0
            .iter()
            .all(|(_, sets)| sets.iter().any(|set| !set.is_empty()))
    };

    // Breadth first, so the path found is a shortest one. Each product reached
    // keeps the one it was reached from, and the symbol that took it there.
    let mut seen: BTreeSet<Product> = BTreeSet::from([start.clone()]);
    let mut order: Vec<(Product, Option<(usize, Symbol)>)> = vec![(start, None)];
    let mut queue = VecDeque::from([0]);
    while let Some(index) = queue.pop_front() {
        if found(&order[index].0) {
            return Some(spell(&order, index, &spelled_chars));
        }
        for &symbol in &alphabet {
            let next: Product = all
                .iter()
                .zip(&order[index].0)
                .map(|(nfa, set)| nfa.advance(set, symbol))
                .collect();
            if alive(&next) && seen.insert(next.clone()) {
                order.push((next, Some((index, symbol))));
                queue.push_back(order.len() - 1);
            }
        }
    }
    None
}

/// Each group's automata beside their state sets in `product`, and the state
/// sets left over, which are the outside's.
fn split<'a, 'p>(
    groups: &'a [Vec<Nfa>],
    product: &'p [BTreeSet<usize>],
) -> (
    Vec<(&'a [Nfa], &'p [BTreeSet<usize>])>,
    &'p [BTreeSet<usize>],
) {
    let mut rest = product;
    let split = groups
        .iter()
        .map(|group| {
            let (sets, after) = rest.split_at(group.len());
            rest = after;
            (group.as_slice(), sets)
        })
        .collect();
    (split, rest)
}

/// The path that reached `order[index]`, each name's trailing `/` dropped
/// from the last.
fn spell(
    order: &[(Vec<BTreeSet<usize>>, Option<(usize, Symbol)>)],
    mut index: usize,
    spelled_chars: &BTreeSet<char>,
) -> String {
    let other = ('a'..=char::MAX)
        .find(|c| *c != '/' && !spelled_chars.contains(c))
        .expect("a pattern spells finitely many characters");
    let mut symbols = Vec::new();
    while let Some((parent, symbol)) = order[index].1 {
        symbols.push(symbol);
        index = parent;
    }
    let mut path: String = symbols
        .iter()
        .rev()
        .map(|symbol| match symbol {
            Symbol::Char(c) => *c,
            Symbol::Other => other,
            Symbol::Slash => '/',
        })
        .collect();
    assert_eq!(path.pop(), Some('/'), "every name ends in `/`");
    path
}
