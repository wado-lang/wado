//! The value trait resolution answers questions about. An id is a plain index,
//! so a test writes the program it needs rather than compiling source.

use std::cell::Cell;
use std::cmp::Ordering;
use std::ops::Range;

use super::coherence::CoherenceError;
use super::holds::is_opaque;
use super::type_list::{Contents, TypeList};
use crate::hashmap::{IndexMap, IndexSet};
use crate::layered::{LayeredMap, LayeredSet, MAX_LAYERS};
use crate::tir::PackStep;

/// A type declaration — a struct, variant, enum, flags, newtype, resource, or
/// builtin.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TypeDeclId(pub u32);

/// A trait declaration. Two same-named traits from different modules are two
/// ids, which is what keeps them distinct everywhere the order runs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TraitDeclId(pub u32);

/// An `impl` block.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ImplId(pub u32);

/// A method name, interned across the program: two traits declaring `describe`
/// share one id, which is what makes their collision one question.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct MethodId(pub u32);

/// A type as selection reads it. A parameter is its position, so two targets
/// equal here are one `(Trait, Type)` pair.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum SolverType {
    /// A declared type at its type arguments: `Point`, `Box<i32>`.
    Decl(TypeDeclId, TypeList),
    /// One of the impl's own type parameters, by position.
    Param(u32),
    /// One of the impl's own variadic type packs, by position — the `[..T]` an
    /// impl target may be.
    Pack(u32),
    /// One element of the pack at a position: a rigid type of its own, carrying
    /// the pack's bounds.
    Element(u32, PackStep),
    /// The pack at a position mapped through a type, the `[..Option<T>]` a
    /// walk over it builds: one element for each of the pack's, which the type
    /// writes as the [`Self::Element`] that [`Self::mapping_step`] binds.
    MappedPack(u32, Box<SolverType>),
    Ref {
        is_mut: bool,
        inner: Box<SolverType>,
    },
    Tuple(TypeList),
    /// An associated type of a rigid parameter, `X::Item` under `X: Holder`:
    /// a type of its own, satisfying the bounds the trait declares on it
    /// ([`TraitDef::assoc_bounds`]). A projection on a concrete type is
    /// normalized to the impl's binding before it reaches the solver.
    Projection {
        base: Box<SolverType>,
        trait_: TraitDeclId,
        /// What the trait is reached at, written as the type table writes
        /// them: defaults filled, a pack's run spread out
        /// ([`Program::filled_args`]), which [`Program::args_at`] reads one
        /// per parameter. `X::It` under `X: Holder<i32>` and under
        /// `X: Holder<String>` are two types. `None` for the instance the
        /// bounds in force on `base` name.
        trait_args: Option<WrittenArgs>,
        assoc: AssocId,
        /// The associated type's own arguments (`i32` in `S::Buf<i32>`),
        /// empty for one that declares no parameters.
        args: TypeList,
    },
    /// A function type's row an impl header writes with an effect binder,
    /// beside the effects it names outright, sorted: it stands for any row
    /// holding those ([`Self::open_row_meets`]). The asking frame's own effect
    /// parameter is rigid instead, an effect no impl names.
    OpenRow(Vec<TypeDeclId>),
    /// A type inference has yet to settle. Two occurrences of one variable are
    /// one type.
    Var(Var),
}

/// An inference variable: the elaborator's, or one a question mints for an
/// impl parameter while it unifies the impl's target with the type asked.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Var {
    /// The elaborator's variable `id`. `literal` marks one standing for a
    /// numeric literal's type: a default left to settle last, which the one
    /// impl that could answer may choose earlier.
    Infer { id: u32, literal: bool },
    /// The parameter `param` of the impl matched at the question `depth`
    /// deep. Nothing minted there outlives that match, so no other variable
    /// alive shares the name.
    Local { depth: u32, param: u32 },
}

/// An associated type of a trait: `Mul::Output`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct AssocId(pub u32);

impl SolverType {
    /// Whether an [`OpenRow`](Self::OpenRow) naming `written` meets `row`: a
    /// row holding each of them, another binder's, or one not known yet.
    #[must_use]
    pub fn open_row_meets(written: &[TypeDeclId], row: &Self) -> bool {
        match row {
            Self::Tuple(heads) => written
                .iter()
                .all(|&effect| heads.contains(&Self::Decl(effect, TypeList::default()))),
            Self::OpenRow(_) | Self::Var(_) => true,
            Self::Decl(..)
            | Self::Param(_)
            | Self::Pack(_)
            | Self::Element(..)
            | Self::MappedPack(..)
            | Self::Ref { .. }
            | Self::Projection { .. } => {
                unreachable!("a row is a tuple of effects, a binder's, or a variable")
            }
        }
    }

    /// The position of the parameter or pack whose bounds hold of `self`: its
    /// own, and of an element, its pack's.
    #[must_use]
    pub fn bounded_at(&self) -> Option<u32> {
        match self {
            Self::Param(index) | Self::Pack(index) | Self::Element(index, _) => Some(*index),
            Self::Decl(..)
            | Self::MappedPack(..)
            | Self::Ref { .. }
            | Self::Tuple(_)
            | Self::Projection { .. }
            | Self::OpenRow(_)
            | Self::Var(_) => None,
        }
    }

    /// Whether the bounds in force alone say what `self` satisfies.
    #[must_use]
    pub fn answers_by_bounds(&self) -> bool {
        self.bounded_at().is_some() || matches!(self, Self::Projection { .. })
    }

    /// Every type a projection names past its base: the trait's arguments and
    /// its own. A walk reading one reads both.
    fn projection_operands<'a>(
        trait_args: &'a Option<WrittenArgs>,
        args: &'a [Self],
    ) -> impl Iterator<Item = &'a Self> {
        trait_args.iter().flat_map(|at| at.iter()).chain(args)
    }

    /// What `self` holds, read off the lists it is built over. Every walk below
    /// looking for one of these stops at a type holding none.
    #[must_use]
    pub fn contents(&self) -> Contents {
        match self {
            Self::Param(_) | Self::Pack(_) | Self::Element(..) => Contents {
                param: true,
                ..Contents::default()
            },
            Self::Var(_) => Contents {
                var: true,
                ..Contents::default()
            },
            Self::OpenRow(_) => Contents::default(),
            Self::Decl(_, inner) | Self::Tuple(inner) => inner.contents(),
            Self::MappedPack(_, elem) => elem.contents().union(Contents {
                param: true,
                ..Contents::default()
            }),
            Self::Ref { inner, .. } => inner.contents(),
            Self::Projection {
                base,
                trait_args,
                args,
                ..
            } => Self::projection_operands(trait_args, args)
                .map(Self::contents)
                .fold(base.contents(), Contents::union)
                .union(Contents {
                    projection: true,
                    ..Contents::default()
                }),
        }
    }

    /// Whether a [`Param`](Self::Param), [`Pack`](Self::Pack) or
    /// [`Element`](Self::Element) in `self` satisfies `pred`.
    #[must_use]
    pub fn mentions(&self, pred: &dyn Fn(&Self) -> bool) -> bool {
        if !self.contents().param {
            return false;
        }
        match self {
            Self::Param(_) | Self::Pack(_) | Self::Element(..) => pred(self),
            Self::OpenRow(_) | Self::Var(_) => false,
            Self::Decl(_, inner) | Self::Tuple(inner) => inner.iter().any(|t| t.mentions(pred)),
            Self::MappedPack(index, elem) => pred(&Self::Pack(*index)) || elem.mentions(pred),
            Self::Ref { inner, .. } => inner.mentions(pred),
            Self::Projection {
                base,
                trait_args,
                args,
                ..
            } => {
                base.mentions(pred)
                    || Self::projection_operands(trait_args, args).any(|t| t.mentions(pred))
            }
        }
    }

    /// Whether an inference variable in `self` satisfies `pred`.
    #[must_use]
    pub fn mentions_var(&self, pred: &dyn Fn(Var) -> bool) -> bool {
        if !self.contents().var {
            return false;
        }
        match self {
            Self::Var(var) => pred(*var),
            Self::Param(_) | Self::Pack(_) | Self::Element(..) | Self::OpenRow(_) => false,
            Self::Decl(_, inner) | Self::Tuple(inner) => inner.iter().any(|t| t.mentions_var(pred)),
            Self::Ref { inner, .. } | Self::MappedPack(_, inner) => inner.mentions_var(pred),
            Self::Projection {
                base,
                trait_args,
                args,
                ..
            } => {
                base.mentions_var(pred)
                    || Self::projection_operands(trait_args, args).any(|t| t.mentions_var(pred))
            }
        }
    }

    /// Whether `self` holds an inference variable.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.contents().var
    }

    /// `self` with each variable replaced by what `var` gives for it; `None`
    /// where `var` gives nothing for one.
    pub fn try_map_vars(&self, var: &mut dyn FnMut(Var) -> Option<Self>) -> Option<Self> {
        fn each(
            inner: &[SolverType],
            var: &mut dyn FnMut(Var) -> Option<SolverType>,
        ) -> Option<TypeList> {
            inner.iter().map(|t| t.try_map_vars(var)).collect()
        }
        if !self.is_open() {
            return Some(self.clone());
        }
        Some(match self {
            Self::Var(v) => var(*v)?,
            Self::Param(_) | Self::Pack(_) | Self::Element(..) | Self::OpenRow(_) => self.clone(),
            Self::Decl(head, inner) => Self::Decl(*head, each(inner, var)?),
            Self::Tuple(inner) => Self::Tuple(each(inner, var)?),
            Self::Ref { is_mut, inner } => Self::Ref {
                is_mut: *is_mut,
                inner: Box::new(inner.try_map_vars(var)?),
            },
            Self::MappedPack(index, elem) => {
                Self::remapped(*index, elem, 0, |elem| elem.try_map_vars(var))?
            }
            Self::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => Self::Projection {
                base: Box::new(base.try_map_vars(var)?),
                trait_: *trait_,
                trait_args: trait_args.as_ref().map_or(Some(None), |at| {
                    at.try_map(|t| t.try_map_vars(var)).map(Some)
                })?,
                assoc: *assoc,
                args: each(args, var)?,
            },
        })
    }

    /// Whether `self` is `other` once each variable of one is renamed to a
    /// variable of the other, one to one. `renaming` holds the pairs already
    /// fixed, so several types are compared under one renaming.
    pub fn alike(&self, other: &Self, renaming: &mut Vec<(Var, Var)>) -> bool {
        let each = |a: &[Self], b: &[Self], renaming: &mut Vec<(Var, Var)>| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.alike(b, renaming))
        };
        if !self.is_open() || !other.is_open() {
            return self == other;
        }
        match (self, other) {
            (Self::Var(a), Self::Var(b)) => {
                if let Some(pair) = renaming.iter().find(|(x, y)| x == a || y == b) {
                    *pair == (*a, *b)
                } else {
                    renaming.push((*a, *b));
                    true
                }
            }
            (Self::Decl(a, x), Self::Decl(b, y)) => a == b && each(x, y, renaming),
            (Self::Tuple(x), Self::Tuple(y)) => each(x, y, renaming),
            (
                Self::Ref {
                    is_mut: a,
                    inner: x,
                },
                Self::Ref {
                    is_mut: b,
                    inner: y,
                },
            ) => a == b && x.alike(y, renaming),
            (Self::MappedPack(a, x), Self::MappedPack(b, y)) => a == b && x.alike(y, renaming),
            (
                Self::Projection {
                    base: x,
                    trait_: a,
                    trait_args: at_a,
                    assoc: p,
                    args: xs,
                },
                Self::Projection {
                    base: y,
                    trait_: b,
                    trait_args: at_b,
                    assoc: q,
                    args: ys,
                },
            ) => {
                a == b
                    && p == q
                    && x.alike(y, renaming)
                    && each(xs, ys, renaming)
                    && match (at_a, at_b) {
                        (Some(at_a), Some(at_b)) => each(at_a, at_b, renaming),
                        (None, None) => true,
                        (Some(_), None) | (None, Some(_)) => false,
                    }
            }
            (Self::Param(_) | Self::Pack(_) | Self::Element(..) | Self::OpenRow(_), _) => {
                self == other
            }
            (
                Self::Var(_)
                | Self::Decl(..)
                | Self::Tuple(_)
                | Self::MappedPack(..)
                | Self::Ref { .. }
                | Self::Projection { .. },
                _,
            ) => false,
        }
    }

    /// Whether `self` and `other` are one type, a projection reached at the
    /// instance its base's bounds name ([`Self::Projection`]'s `trait_args`
    /// `None`) being the one reached at any arguments: those are what the
    /// bounds name, spelled out.
    #[must_use]
    pub fn agrees(&self, other: &Self) -> bool {
        let each = |a: &[Self], b: &[Self]| {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.agrees(b))
        };
        if !self.contents().projection || !other.contents().projection {
            return self == other;
        }
        match (self, other) {
            (Self::Decl(a, x), Self::Decl(b, y)) => a == b && each(x, y),
            (Self::Tuple(x), Self::Tuple(y)) => each(x, y),
            (
                Self::Ref {
                    is_mut: a,
                    inner: x,
                },
                Self::Ref {
                    is_mut: b,
                    inner: y,
                },
            ) => a == b && x.agrees(y),
            (Self::MappedPack(a, x), Self::MappedPack(b, y)) => a == b && x.agrees(y),
            (
                Self::Projection {
                    base: x,
                    trait_: a,
                    trait_args: at_a,
                    assoc: p,
                    args: xs,
                },
                Self::Projection {
                    base: y,
                    trait_: b,
                    trait_args: at_b,
                    assoc: q,
                    args: ys,
                },
            ) => {
                a == b
                    && p == q
                    && x.agrees(y)
                    && each(xs, ys)
                    && match (at_a, at_b) {
                        (Some(at_a), Some(at_b)) => each(at_a, at_b),
                        (None, _) | (_, None) => true,
                    }
            }
            (
                Self::Param(_)
                | Self::Pack(_)
                | Self::Element(..)
                | Self::OpenRow(_)
                | Self::Var(_),
                _,
            ) => self == other,
            (
                Self::Decl(..)
                | Self::Tuple(_)
                | Self::MappedPack(..)
                | Self::Ref { .. }
                | Self::Projection { .. },
                _,
            ) => false,
        }
    }

    /// Whether matching `self` against a type binds a parameter or pack
    /// satisfying `pred`. A projection binds none: its base settles only
    /// through another slot (`G` in `G::Of<E>`).
    #[must_use]
    pub fn binds(&self, pred: &dyn Fn(&Self) -> bool) -> bool {
        if !self.contents().param {
            return false;
        }
        match self {
            Self::Param(_) | Self::Pack(_) | Self::Element(..) => pred(self),
            Self::OpenRow(_) | Self::Var(_) | Self::Projection { .. } => false,
            Self::Decl(_, inner) | Self::Tuple(inner) => inner.iter().any(|t| t.binds(pred)),
            Self::Ref { inner, .. } | Self::MappedPack(_, inner) => inner.binds(pred),
        }
    }

    /// Whether `self` or a type within it instantiates a declaration
    /// satisfying `pred`.
    #[must_use]
    pub fn mentions_decl(&self, pred: &dyn Fn(TypeDeclId) -> bool) -> bool {
        self.mentions_decl_outside(pred, &mut IndexSet::default())
    }

    /// [`Self::mentions_decl`] but for the lists `read` holds, by address: a
    /// list shared between parts is read once.
    fn mentions_decl_outside(
        &self,
        pred: &dyn Fn(TypeDeclId) -> bool,
        read: &mut IndexSet<*const Self>,
    ) -> bool {
        let mut any = |inner: &TypeList| {
            read.insert(inner.as_ptr()) && inner.iter().any(|t| t.mentions_decl_outside(pred, read))
        };
        match self {
            Self::Param(_) | Self::Pack(_) | Self::Element(..) | Self::Var(_) => false,
            Self::OpenRow(effects) => effects.iter().any(|&effect| pred(effect)),
            Self::Decl(id, inner) => pred(*id) || any(inner),
            Self::Tuple(inner) => any(inner),
            Self::Ref { inner, .. } | Self::MappedPack(_, inner) => {
                inner.mentions_decl_outside(pred, read)
            }
            Self::Projection {
                base,
                trait_args,
                args,
                ..
            } => {
                base.mentions_decl_outside(pred, read)
                    || Self::projection_operands(trait_args, args)
                        .any(|t| t.mentions_decl_outside(pred, read))
            }
        }
    }

    /// Whether `self` mentions the parameter or pack at `index`.
    #[must_use]
    pub fn mentions_param(&self, index: u32) -> bool {
        self.mentions(&|p| p.bounded_at() == Some(index))
    }

    /// Whether `self` holds an associated type projected off a parameter or
    /// pack, which no bound on the parameters answers for: only an instance,
    /// where the projection reads the binding, does. A declaration among
    /// `projecting` holds one off whatever its arguments mention.
    #[must_use]
    pub fn projects_param(&self, projecting: &LayeredSet<TypeDeclId>) -> bool {
        if !self.contents().param {
            return false;
        }
        match self {
            Self::Projection { .. } => true,
            Self::Decl(head, inner) => {
                projecting.contains(head) || inner.iter().any(|t| t.projects_param(projecting))
            }
            Self::Tuple(inner) => inner.iter().any(|t| t.projects_param(projecting)),
            Self::Ref { inner, .. } | Self::MappedPack(_, inner) => {
                inner.projects_param(projecting)
            }
            Self::Param(_)
            | Self::Pack(_)
            | Self::Element(..)
            | Self::OpenRow(_)
            | Self::Var(_) => false,
        }
    }

    /// Whether `self` mentions the parameter or pack at `index` other than
    /// behind a reference.
    #[must_use]
    pub fn owns_param(&self, index: u32) -> bool {
        if !self.contents().param {
            return false;
        }
        match self {
            Self::Ref { .. } => false,
            Self::Decl(_, inner) | Self::Tuple(inner) => inner.iter().any(|t| t.owns_param(index)),
            Self::MappedPack(_, elem) => elem.owns_param(index),
            other => other.mentions_param(index),
        }
    }

    /// `self` with each parameter and pack replaced by `arg` at its position;
    /// `None` where `arg` has none for one, or gives a pack an element is of a
    /// run holding no one pack.
    #[must_use]
    pub fn map_params(&self, arg: &dyn Fn(u32) -> Option<Self>) -> Option<Self> {
        let each = |inner: &[Self]| -> Option<TypeList> {
            inner.iter().map(|t| t.map_params(arg)).collect()
        };
        if !self.contents().param {
            return Some(self.clone());
        }
        Some(match self {
            Self::Param(index) | Self::Pack(index) => arg(*index)?,
            // Whoever opened it fills it.
            Self::Element(_, PackStep::Open(_)) => self.clone(),
            Self::Element(index, step) => match &arg(*index)? {
                Self::Param(moved) => Self::Element(*moved, *step),
                Self::Tuple(run) => match &run[..] {
                    [pack] => pack.at_step(*step)?,
                    _ => return None,
                },
                pack => pack.at_step(*step)?,
            },
            Self::OpenRow(_) | Self::Var(_) => self.clone(),
            Self::Decl(head, inner) => Self::Decl(*head, each(inner)?),
            Self::Tuple(inner) => Self::Tuple(Self::mapped_run(inner, arg)?.into()),
            Self::Ref { is_mut, inner } => Self::Ref {
                is_mut: *is_mut,
                inner: Box::new(inner.map_params(arg)?),
            },
            Self::MappedPack(..) => {
                unreachable!("a mapped pack is held by a run, which `mapped_run` replaces")
            }
            Self::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => Self::Projection {
                base: Box::new(base.map_params(arg)?),
                trait_: *trait_,
                trait_args: trait_args
                    .as_ref()
                    .map_or(Some(None), |at| at.map_params(arg).map(Some))?,
                assoc: *assoc,
                args: each(args)?,
            },
        })
    }

    /// `run` with each parameter and pack replaced as [`Self::map_params`]
    /// replaces them. A pack spread in a run splices its elements in: `[..T]`
    /// at `T = [i32, bool]` is `[i32, bool]`, not `[[i32, bool]]`.
    fn mapped_run<'a>(
        run: impl IntoIterator<Item = &'a Self>,
        arg: &dyn Fn(u32) -> Option<Self>,
    ) -> Option<Vec<Self>> {
        let mut elems = Vec::new();
        for elem in run {
            match elem {
                Self::Pack(index) => match arg(*index)? {
                    Self::Tuple(spliced) => elems.extend_from_slice(&spliced),
                    spliced => elems.push(spliced),
                },
                Self::MappedPack(index, elem) => {
                    let source = arg(*index)?;
                    let steps = match &source {
                        Self::Tuple(steps) => &steps[..],
                        _ => std::slice::from_ref(&source),
                    };
                    // What `arg` brings in names no open element, so filling
                    // this one after leaves it alone.
                    let step = PackStep::Open(elem.opens());
                    let open = Self::Element(*index, step);
                    let elem = Self::opened(*index, elem, step).map_params(arg)?;
                    for source in steps {
                        elems.push(match source {
                            Self::Pack(moved) | Self::MappedPack(moved, _) => {
                                let element = source.at_step(step).expect("a pack has elements");
                                Self::mapped(*moved, step, &elem.replaced(&open, &element))
                            }
                            _ => elem.replaced(&open, source),
                        });
                    }
                }
                _ => elems.push(elem.map_params(arg)?),
            }
        }
        Some(elems)
    }

    /// What a pack holds at `step`, `None` for a type that is no pack.
    #[must_use]
    fn at_step(&self, step: PackStep) -> Option<Self> {
        match self {
            Self::Pack(index) => Some(Self::Element(*index, step)),
            Self::MappedPack(index, elem) => Some(Self::opened(*index, elem, step)),
            _ => None,
        }
    }

    /// `elem`, the type the pack at `index` is mapped through, with the element
    /// the mapping binds as the one at `step`.
    fn opened(index: u32, elem: &Self, step: PackStep) -> Self {
        let bound = Self::Element(index, Self::mapping_step(index, elem));
        elem.replaced(&bound, &Self::Element(index, step))
    }

    /// The pack at `index` mapped through what `rewrite` makes of `elem`, the
    /// type it is mapped through. What `rewrite` brings in opens fewer than
    /// `past` elements.
    pub fn remapped(
        index: u32,
        elem: &Self,
        past: u32,
        rewrite: impl FnOnce(&Self) -> Option<Self>,
    ) -> Option<Self> {
        let step = PackStep::Open(elem.opens().max(past));
        let elem = rewrite(&Self::opened(index, elem, step))?;
        Some(Self::mapped(index, step, &elem))
    }

    /// One past the highest [`PackStep::Open`] in `self`.
    fn opens(&self) -> u32 {
        let past = Cell::new(0);
        // Answering `false` throughout reads every element.
        let _ = self.mentions(&|p| {
            if let Self::Element(_, PackStep::Open(at)) = p {
                past.set(past.get().max(at + 1));
            }
            false
        });
        past.get()
    }

    /// The pack at `index` mapped through `elem`, which writes the element the
    /// mapping binds as the one at `step`.
    #[must_use]
    fn mapped(index: u32, step: PackStep, elem: &Self) -> Self {
        let bound = Self::Element(index, Self::mapping_step(index, elem));
        let elem = elem.replaced(&Self::Element(index, step), &bound);
        if elem == bound {
            Self::Pack(index)
        } else {
            Self::MappedPack(index, Box::new(elem))
        }
    }

    /// What binds the element of the pack at `index` in `elem`, the type it is
    /// mapped through: the type table's own count.
    fn mapping_step(index: u32, elem: &Self) -> PackStep {
        PackStep::Mapped(elem.mappings(index))
    }

    /// How deep mapped packs of the pack at `index` nest in `self`.
    fn mappings(&self, index: u32) -> u32 {
        let deepest = |inner: &[Self]| inner.iter().map(|t| t.mappings(index)).max().unwrap_or(0);
        if !self.contents().param {
            return 0;
        }
        match self {
            Self::Param(_)
            | Self::Pack(_)
            | Self::Element(..)
            | Self::OpenRow(_)
            | Self::Var(_) => 0,
            Self::Decl(_, inner) | Self::Tuple(inner) => deepest(inner),
            Self::Ref { inner, .. } => inner.mappings(index),
            Self::MappedPack(pack, elem) => elem.mappings(index) + u32::from(*pack == index),
            Self::Projection {
                base,
                trait_args,
                args,
                ..
            } => Self::projection_operands(trait_args, args)
                .map(|t| t.mappings(index))
                .fold(base.mappings(index), u32::max),
        }
    }

    /// What a bound on a pack asks of `self`, an element of the run the pack
    /// took: of a pack spread there, any one element of it.
    #[must_use]
    pub fn any_step(&self) -> Self {
        self.at_step(PackStep::Any).unwrap_or_else(|| self.clone())
    }

    /// `self` with each parameter and pack moved to the position `at` gives
    /// it, each keeping its kind; `None` where `at` gives one none.
    #[must_use]
    pub fn renumbered(&self, at: &dyn Fn(u32) -> Option<u32>) -> Option<Self> {
        let each = |inner: &[Self]| -> Option<TypeList> {
            inner.iter().map(|t| t.renumbered(at)).collect()
        };
        if !self.contents().param {
            return Some(self.clone());
        }
        Some(match self {
            Self::Param(index) => Self::Param(at(*index)?),
            Self::Pack(index) => Self::Pack(at(*index)?),
            Self::Element(index, step) => Self::Element(at(*index)?, *step),
            Self::OpenRow(_) | Self::Var(_) => self.clone(),
            Self::Decl(head, inner) => Self::Decl(*head, each(inner)?),
            Self::Tuple(inner) => Self::Tuple(each(inner)?),
            Self::Ref { is_mut, inner } => Self::Ref {
                is_mut: *is_mut,
                inner: Box::new(inner.renumbered(at)?),
            },
            Self::MappedPack(index, elem) => {
                Self::MappedPack(at(*index)?, Box::new(elem.renumbered(at)?))
            }
            Self::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => Self::Projection {
                base: Box::new(base.renumbered(at)?),
                trait_: *trait_,
                trait_args: trait_args.as_ref().map_or(Some(None), |written| {
                    written.try_map(|t| t.renumbered(at)).map(Some)
                })?,
                assoc: *assoc,
                args: each(args)?,
            },
        })
    }

    /// `self` with each occurrence of `from` replaced by `to`.
    #[must_use]
    pub fn replaced(&self, from: &Self, to: &Self) -> Self {
        if self == from {
            return to.clone();
        }
        let each =
            |inner: &[Self]| -> TypeList { inner.iter().map(|t| t.replaced(from, to)).collect() };
        match self {
            Self::Param(_)
            | Self::Pack(_)
            | Self::Element(..)
            | Self::OpenRow(_)
            | Self::Var(_) => self.clone(),
            Self::Decl(head, inner) => Self::Decl(*head, each(inner)),
            Self::Tuple(inner) => Self::Tuple(each(inner)),
            Self::Ref { is_mut, inner } => Self::Ref {
                is_mut: *is_mut,
                inner: Box::new(inner.replaced(from, to)),
            },
            // One element for another changes no mapping's depth.
            Self::MappedPack(index, elem)
                if matches!((from, to), (Self::Element(..), Self::Element(..))) =>
            {
                Self::MappedPack(*index, Box::new(elem.replaced(from, to)))
            }
            Self::MappedPack(index, elem) => {
                let past = from.opens().max(to.opens());
                Self::remapped(*index, elem, past, |elem| Some(elem.replaced(from, to)))
                    .expect("every occurrence is replaced")
            }
            Self::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => Self::Projection {
                base: Box::new(base.replaced(from, to)),
                trait_: *trait_,
                trait_args: trait_args
                    .as_ref()
                    .map(|at| at.map(|t| t.replaced(from, to))),
                assoc: *assoc,
                args: each(args),
            },
        }
    }

    /// `self` with each inference variable replaced by `var`'s answer for it.
    #[must_use]
    pub fn map_vars(&self, var: &dyn Fn(Var) -> Self) -> Self {
        let each = |inner: &[Self]| -> TypeList { inner.iter().map(|t| t.map_vars(var)).collect() };
        if !self.is_open() {
            return self.clone();
        }
        match self {
            Self::Var(v) => var(*v),
            Self::Param(_) | Self::Pack(_) | Self::Element(..) | Self::OpenRow(_) => self.clone(),
            Self::Decl(head, inner) => Self::Decl(*head, each(inner)),
            Self::Tuple(inner) => Self::Tuple(each(inner)),
            Self::Ref { is_mut, inner } => Self::Ref {
                is_mut: *is_mut,
                inner: Box::new(inner.map_vars(var)),
            },
            Self::MappedPack(index, elem) => {
                Self::remapped(*index, elem, 0, |elem| Some(elem.map_vars(var)))
                    .expect("every variable maps")
            }
            Self::Projection {
                base,
                trait_,
                trait_args,
                assoc,
                args,
            } => Self::Projection {
                base: Box::new(base.map_vars(var)),
                trait_: *trait_,
                trait_args: trait_args.as_ref().map(|at| at.map(|t| t.map_vars(var))),
                assoc: *assoc,
                args: each(args),
            },
        }
    }
}

/// A trait's arguments as a use writes them: one per scalar parameter, and the
/// pack's run spread among them, so `Tup<i32, String>` over `trait Tup<..T>`
/// writes two. [`Program::per_param`] reads them one per parameter.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct WrittenArgs(pub Vec<SolverType>);

impl std::ops::Deref for WrittenArgs {
    type Target = [SolverType];

    fn deref(&self) -> &[SolverType] {
        &self.0
    }
}

impl From<Vec<SolverType>> for WrittenArgs {
    fn from(args: Vec<SolverType>) -> Self {
        Self(args)
    }
}

impl<'a> IntoIterator for &'a WrittenArgs {
    type Item = &'a SolverType;
    type IntoIter = std::slice::Iter<'a, SolverType>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl FromIterator<SolverType> for WrittenArgs {
    fn from_iter<I: IntoIterator<Item = SolverType>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl WrittenArgs {
    /// `self` with each parameter and pack replaced as
    /// [`SolverType::map_params`] replaces them, a pack spread into the run it
    /// stands for.
    #[must_use]
    pub fn map_params(&self, arg: &dyn Fn(u32) -> Option<SolverType>) -> Option<Self> {
        SolverType::mapped_run(&self.0, arg).map(Self)
    }

    /// `self` with `each` applied to every argument; `None` where it gives
    /// none for one.
    pub fn try_map(&self, each: impl FnMut(&SolverType) -> Option<SolverType>) -> Option<Self> {
        self.0.iter().map(each).collect()
    }

    /// `self` with `each` applied to every argument.
    #[must_use]
    pub fn map(&self, each: impl FnMut(&SolverType) -> SolverType) -> Self {
        self.0.iter().map(each).collect()
    }
}

/// A trait's arguments one per parameter, the pack's run as one tuple, `None`
/// where nothing says one. Only [`Program`] makes one, from [`WrittenArgs`],
/// and [`Program::written`] turns it back.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ParamArgs(Vec<Option<SolverType>>);

impl std::ops::Deref for ParamArgs {
    type Target = [Option<SolverType>];

    fn deref(&self) -> &[Option<SolverType>] {
        &self.0
    }
}

impl ParamArgs {
    /// `self` with each argument `open` holds of left unsaid.
    #[must_use]
    pub fn leaving(self, open: impl Fn(&SolverType) -> bool) -> Self {
        Self(
            self.0
                .into_iter()
                .map(|arg| arg.filter(|arg| !open(arg)))
                .collect(),
        )
    }
}

/// A `Trait<Args>` written on an impl's type parameter or on a supertrait
/// clause.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ParamBound {
    pub trait_: TraitDeclId,
    /// What the bound writes for the trait's own parameters; empty asks for the
    /// declared defaults.
    pub args: WrittenArgs,
    /// What the bound says of the trait's associated types.
    pub members: Vec<MemberBound>,
}

/// The `Output = T` in `impl<T: Mul<Output = T>> Product for T`, or the
/// `Item: Ord + Eq` in `T: Holder<Item: Ord + Eq>`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct MemberBound {
    /// The trait declaring the associated type: the bound's own, or a
    /// supertrait of it.
    pub trait_: TraitDeclId,
    pub assoc: AssocId,
    pub asks: Asked,
}

/// What a bound asks an associated type to be.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Asked {
    Pin(SolverType),
    Bounds(Vec<ParamBound>),
}

impl ParamBound {
    #[must_use]
    pub fn bare(trait_: TraitDeclId) -> Self {
        Self::new(trait_, WrittenArgs::default())
    }

    /// `trait_` at `args`, asking nothing of its associated types.
    #[must_use]
    pub fn new(trait_: TraitDeclId, args: WrittenArgs) -> Self {
        Self {
            trait_,
            args,
            members: Vec::new(),
        }
    }

    /// `self` asking `asks` of `assoc`, which its own trait declares.
    #[must_use]
    pub fn asking(mut self, assoc: AssocId, asks: Asked) -> Self {
        self.members.push(MemberBound {
            trait_: self.trait_,
            assoc,
            asks,
        });
        self
    }

    /// `bounds` as the set they are: one value however they, and what each
    /// says of associated types, are ordered or repeated.
    #[must_use]
    pub fn as_set(bounds: &[Self]) -> Vec<Self> {
        let mut set: Vec<Self> = (bounds.iter())
            .map(|bound| {
                let mut members: Vec<MemberBound> = (bound.members.iter())
                    .map(|member| MemberBound {
                        asks: match &member.asks {
                            Asked::Pin(pinned) => Asked::Pin(pinned.clone()),
                            Asked::Bounds(bounds) => Asked::Bounds(Self::as_set(bounds)),
                        },
                        ..member.clone()
                    })
                    .collect();
                members.sort_unstable();
                members.dedup();
                Self {
                    trait_: bound.trait_,
                    args: bound.args.clone(),
                    members,
                }
            })
            .collect();
        set.sort_unstable();
        set.dedup();
        set
    }

    /// `self` with every argument list it writes mapped by `args` and every
    /// type it pins by `ty`, its members' bounds included. `None` where `args`
    /// gives none for one. A pin `ty` gives none for is left out: the bound
    /// holds whatever it says.
    pub fn try_map(
        &self,
        args: &dyn Fn(&WrittenArgs) -> Option<WrittenArgs>,
        ty: &dyn Fn(&SolverType) -> Option<SolverType>,
    ) -> Option<Self> {
        let mut members = Vec::with_capacity(self.members.len());
        for member in &self.members {
            let asks = match &member.asks {
                Asked::Pin(pinned) => match ty(pinned) {
                    Some(pinned) => Asked::Pin(pinned),
                    None => continue,
                },
                Asked::Bounds(bounds) => Asked::Bounds(
                    (bounds.iter())
                        .map(|bound| bound.try_map(args, ty))
                        .collect::<Option<_>>()?,
                ),
            };
            members.push(MemberBound {
                trait_: member.trait_,
                assoc: member.assoc,
                asks,
            });
        }
        Some(Self {
            trait_: self.trait_,
            args: args(&self.args)?,
            members,
        })
    }

    /// `self` with each parameter and pack replaced as
    /// [`WrittenArgs::map_params`] replaces them.
    #[must_use]
    pub fn map_params(&self, arg: &dyn Fn(u32) -> Option<SolverType>) -> Option<Self> {
        self.try_map(&|args| args.map_params(arg), &|ty| ty.map_params(arg))
    }

    /// Every pin `self` writes, on an associated type of its trait or of what
    /// a bound on one names.
    #[must_use]
    pub fn pins(&self) -> Vec<(AssocId, &SolverType)> {
        (self.members.iter())
            .flat_map(|member| match &member.asks {
                Asked::Pin(ty) => vec![(member.assoc, ty)],
                Asked::Bounds(bounds) => bounds.iter().flat_map(Self::pins).collect(),
            })
            .collect()
    }
}

/// What a trait reference says at one of its trait's parameters:
/// [`Program::said_args`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Said {
    Written(SolverType),
    /// Left to a default that is the impl's own target: its `Self`.
    SelfDefault,
    Default(SolverType),
    /// Left unwritten, and the trait declares no default.
    Unsaid,
}

/// One of an impl's type parameters.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct ParamDef {
    pub bounds: Vec<ParamBound>,
    /// Admits only a [`Program::copyable`] argument: the parameter is not
    /// declared `affine`. A kind, not a bound, so it ranks no impl above
    /// another.
    pub copyable: bool,
    /// The closure type the parameter is bounded by (`F: fn(I::Item) -> U`),
    /// in the impl's parameter space, which its argument's own function type
    /// fits under.
    pub fn_bound: Option<SolverType>,
    /// Stands for a part of the header already refused, which no source
    /// writes, so no rule about what a source writes judges it.
    pub refused: bool,
}

impl ParamDef {
    /// Whether the parameter stands for any type: one bounded by a closure
    /// type stands only for the function types fitting under it. A trait
    /// bound is a condition on the type, not a narrowing of what it may be.
    #[must_use]
    pub fn covers_every_type(&self) -> bool {
        self.fn_bound.is_none()
    }

    /// Whether the parameter admits every type with no condition: no trait
    /// bound and no closure bound.
    #[must_use]
    pub fn constrains_nothing(&self) -> bool {
        self.bounds.is_empty() && self.covers_every_type()
    }

    /// Every pin the parameter's bounds write.
    pub fn pins(&self) -> impl Iterator<Item = (AssocId, &SolverType)> {
        self.bounds.iter().flat_map(ParamBound::pins)
    }

    #[must_use]
    pub fn bounded(bounds: Vec<TraitDeclId>) -> Self {
        Self {
            bounds: bounds.into_iter().map(ParamBound::bare).collect(),
            ..Self::default()
        }
    }
}

/// What a blanket a derived impl stands for asks of its receiver: the bound on
/// a reflection kind, with the pins it writes, in the blanket's space of
/// `params` parameters.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Source {
    pub bounds: Vec<ParamBound>,
    pub params: usize,
}

/// An `impl` block, reduced to what the rules read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ImplDef {
    /// The trait it implements; `None` for an inherent impl.
    pub trait_: Option<TraitDeclId>,
    /// The trait's own type arguments — `[i32]` for `impl Conv<i32> for X`.
    pub trait_args: WrittenArgs,
    pub target: SolverType,
    /// The impl's type parameters, in declaration order. [`SolverType::Param`]
    /// and [`SolverType::Pack`] index into this.
    pub params: Vec<ParamDef>,
    pub origin: ImplOrigin,
}

impl ImplDef {
    /// Whether the impl reaches every instance of its target's head: the
    /// target names a declaration over distinct parameters, each standing for
    /// any type.
    #[must_use]
    pub fn covers_every_instance(&self) -> bool {
        let SolverType::Decl(_, args) = &self.target else {
            return false;
        };
        let mut seen = IndexSet::default();
        args.iter().all(|arg| {
            matches!(arg, SolverType::Param(index) | SolverType::Pack(index)
                if self.params[*index as usize].covers_every_type() && seen.insert(*index))
        })
    }
}

/// Where an impl came from, which decides whether an answer through it owes a
/// body, and which impl answers an instance two of them reach.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ImplOrigin {
    /// Written in source, or supplied by the compiler for a primitive. Provides
    /// its own body.
    Written,
    /// Generated by [`derive`](super::derive) for a declaration whose members
    /// satisfy the trait. Answering through it owes the derived body. Yields
    /// to any other impl reaching the instance.
    Derived,
    /// `impl Tr for T;`, a demand for the derived body (WEP 2026-06-25).
    /// Answering through it owes the body; providing none, it duplicates no pair.
    Marker,
    /// Stated by [`pair_comparisons`](super::pair_comparisons) beside a
    /// written impl of the other comparison trait, at its target and bounds:
    /// the `Eq` a written `cmp` gives. Owes the body as `Derived` does, and
    /// yields only to a written impl or a marker.
    Paired,
}

impl ImplOrigin {
    /// The origins of the impls that `self` yields to where both reach an
    /// instance.
    #[must_use]
    pub fn yields_to(self) -> &'static [Self] {
        match self {
            Self::Written | Self::Marker => &[],
            Self::Paired => &[Self::Written, Self::Marker],
            Self::Derived => &[Self::Written, Self::Marker, Self::Paired],
        }
    }
}

/// A module, as the asking side of a question.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct ModuleId(pub u32);

/// The default a trait's type parameter declares — the `Self` in
/// `trait Mul<Rhs = Self>`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ArgDefault {
    /// `= Self`: the implementing type.
    SelfType,
    /// A type in the trait's own space, where `Param(i)` is its parameter at
    /// `i`: `B = A` reads the argument before it.
    Type(SolverType),
    /// A default the lowering cannot spell. Nothing restates it, so an impl
    /// writing that argument answers no bare bound.
    Opaque,
}

impl ArgDefault {
    /// The default at an impl whose target is `target`, the trait's earlier
    /// parameters at `earlier`; `None` for one the lowering cannot spell or
    /// that reads a parameter `earlier` leaves unsaid.
    #[must_use]
    pub fn at(&self, target: &SolverType, earlier: &[Option<SolverType>]) -> Option<SolverType> {
        match self {
            Self::SelfType => Some(target.clone()),
            Self::Type(ty) => ty.map_params(&|i| earlier.get(i as usize)?.clone()),
            Self::Opaque => None,
        }
    }
}

/// How a reference answers a bound its pointee holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RefRule {
    /// `&T` holds the bound when `T` does, by auto-deref at the call.
    #[default]
    Inherits,
    /// `&T` holds it of itself: `Copyable`.
    Always,
    /// `&T` never inherits it: `Ord`, or a trait with a method that names
    /// `Self` where a deref cannot stand in for it.
    Never,
}

/// A trait declaration, reduced to what the rules read.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct TraitDef {
    /// The traits its clause names, which an implementor must also implement,
    /// so a bound naming this one answers for them too. Each carries what the
    /// clause writes for that trait's own parameters (`trait Gauge:
    /// Measure<String>`), in this trait's space: [`SolverType::Param`] is this
    /// trait's parameter at that position (`trait Gauge<X>: Measure<X>`).
    pub supertraits: Vec<ParamBound>,
    /// Holds of every type before any body exists — `Inspect`. The unbounded
    /// blanket that would say so is rejected, so the trait says it itself.
    pub holds_for_all: bool,
    /// Derived over a declaration's members, so a body derived or asked for
    /// by a marker calls it on each member. Set by [`super::derive`].
    pub structural: bool,
    pub on_ref: RefRule,
    /// Per type parameter, its declared default, if any. A bound spells no
    /// arguments (WEP 2026-07-31), so it asks for the trait at its defaults.
    pub arg_defaults: Vec<Option<ArgDefault>>,
    /// The position of its parameter pack, which a bound writes as the flat
    /// run of arguments past the parameters around it.
    pub pack: Option<usize>,
    /// The methods it declares, which is what a call site matches on. A
    /// supertrait's methods are not among them: an implementor writes a
    /// separate impl for each trait.
    pub methods: Vec<MethodId>,
    /// The names it declares `#[unavailable]`. A call reaches one only where no
    /// method answers, so it can say why rather than make the call ambiguous.
    pub reserved: Vec<MethodId>,
    /// The bounds it declares on each associated type (`type Item: Display`),
    /// which a [`SolverType::Projection`] of it satisfies at the arguments it
    /// is reached at ([`Program::assoc_bounds_at`]). Written in the trait's
    /// space past its parameters: [`SolverType::Param`] below
    /// `arg_defaults.len()` is the trait's parameter there, at
    /// `arg_defaults.len()` its `Self`, and past that the associated type's own
    /// parameter (`E` in `type Buf<E>: Conv<E>`).
    pub assoc_bounds: IndexMap<AssocId, Vec<ParamBound>>,
}

/// What a module may name. A trait's methods are candidates only where its
/// declaration is in scope, so a module absent from
/// [`Program::scopes`](Program) reaches no trait at all.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ModuleScope {
    /// Declared in the module, imported by name or by alias, re-exported to it
    /// through `pub use`, or one of the prelude's. Where an impl was written
    /// does not enter: impls stay globally visible.
    pub traits_in_scope: Vec<TraitDeclId>,
}

/// A type declaration, reduced to what `holds` reads of it at a query. Its
/// members arrive at `derive` as a [`Declaration`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TypeDef {
    /// For a newtype, the base it inherits impls from, spelled with the
    /// newtype's own parameters by position.
    pub newtype_base: Option<SolverType>,
}

/// What a declaration looks like to `derive`: the members a structural trait
/// is derived over. A newtype is not a declaration here, since it inherits.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Declaration {
    pub id: TypeDeclId,
    /// How many type parameters the declaration takes; a member may mention
    /// them as [`SolverType::Param`] by position.
    pub params: u32,
    /// Whether the last parameter is a pack, which a member mentions as
    /// [`SolverType::Pack`]: a shape's members are its arguments, one tuple
    /// of them.
    pub variadic: bool,
    /// Every field of a struct, or every payload of a variant.
    pub members: Vec<SolverType>,
}

impl Declaration {
    /// The members at the instance whose arguments are `args`: a pack member
    /// is each element of the tuple its argument is.
    #[must_use]
    pub fn members_at(&self, args: &[SolverType]) -> Vec<SolverType> {
        Self::instantiated(self.members.iter(), self.params, args)
    }

    /// The members [`SolverType::projects_param`] holds of, at the instance
    /// whose arguments are `args`.
    #[must_use]
    pub fn projected_members_at(
        &self,
        args: &[SolverType],
        projecting: &LayeredSet<TypeDeclId>,
    ) -> Vec<SolverType> {
        let projected = self.members.iter().filter(|m| m.projects_param(projecting));
        Self::instantiated(projected, self.params, args)
    }

    fn instantiated<'a>(
        members: impl Iterator<Item = &'a SolverType>,
        params: u32,
        args: &[SolverType],
    ) -> Vec<SolverType> {
        assert_eq!(
            args.len(),
            params as usize,
            "an instance argues every parameter"
        );
        SolverType::mapped_run(members, &|index| Some(args[index as usize].clone()))
            .expect("every parameter is argued")
    }
}

/// A body the answer depends on: "this type satisfies `Eq`" is also "emit `Eq`
/// for this type". An answer that arrives without its requests loses the body.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct DerivationRequest {
    pub ty: SolverType,
    pub trait_: TraitDeclId,
    /// Whether the body is the structural one, which calls `trait_` on each
    /// member and so owes each member's body in turn ([`super::owed`]).
    pub structural: bool,
}

/// A declaration's own reflection kind, stated of the declaration and answering
/// for every instance of it. Its answer owes the body, as a derived impl's does.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Fact {
    /// The associated types the kind binds, spelled with the declaration's own
    /// parameters: a struct's `FieldTypes` and `FieldInputs`, what a pin like
    /// `ReflectStruct<FieldInputs = [..F]>` reads. The parameter past the
    /// declaration's own is the type the kind is read at, which a member
    /// handle names (`StructField<Self, F>`): a newtype that inherits the kind
    /// takes that slot, and a payload naming the declaration stays as written.
    pub assoc: Vec<(AssocId, SolverType)>,
}

/// What the solver is asked about (`docs/wep-2026-09-01-trait-resolution.md`,
/// "The solver's input").
#[derive(PartialEq, Eq, Debug, Default)]
pub struct Program {
    /// Insertion order is the order every answer is reported in, so a caller
    /// that builds it deterministically gets deterministic diagnostics.
    impls: LayeredMap<ImplId, ImplDef>,
    /// The trait impls in `impls` order: by trait, by trait and origin, by
    /// trait and the declaration the target names (`None` for any other
    /// target), and by that declaration alone. A question names its trait and
    /// its type, and a scan of every impl per question is quadratic in a whole
    /// package.
    impls_by_trait: LayeredMap<TraitDeclId, Vec<ImplId>>,
    impls_by_origin: LayeredMap<(TraitDeclId, ImplOrigin), Vec<ImplId>>,
    impls_by_target: LayeredMap<(TraitDeclId, Option<TypeDeclId>), Vec<ImplId>>,
    trait_impls_by_head: LayeredMap<Option<TypeDeclId>, Vec<ImplId>>,
    pub traits: LayeredMap<TraitDeclId, TraitDef>,
    pub types: LayeredMap<TypeDeclId, TypeDef>,
    /// The non-recursive ways a bound holds, keyed by the declaration and the
    /// trait they answer for.
    pub facts: LayeredMap<(TypeDeclId, TraitDeclId), Fact>,
    /// Each impl's `type X = …;` bindings, spelled with the impl's own
    /// parameters. What an [`Asked`] is checked against. A family's binding
    /// (`type Buf<E> = List<E>;`) spells its own parameters past the impl's:
    /// `E` is [`SolverType::Param`] at the impl's parameter count.
    pub assoc_bindings: LayeredMap<ImplId, Vec<(AssocId, SolverType)>>,
    /// The methods each impl block's body declares. One its trait does not
    /// declare — a helper the bodies call on `self` — is a candidate through
    /// that impl alone.
    pub impl_methods: LayeredMap<ImplId, Vec<MethodId>>,
    /// What each module may name, which gates the candidates of a call made
    /// there.
    pub scopes: LayeredMap<ModuleId, ModuleScope>,
    /// The declaration a tuple instantiates. An impl spells a tuple `[..T]`, so
    /// both sides lower to [`SolverType::Tuple`] rather than to a `Decl`, and a
    /// fact stated of that declaration needs this to reach an instance.
    pub tuple: Option<TypeDeclId>,
    /// Each declaration's members, which a structural body owes the bodies of.
    pub declarations: LayeredMap<TypeDeclId, Declaration>,
    /// The declarations [`SolverType::projects_param`] holds of a member of.
    pub projecting: LayeredSet<TypeDeclId>,
    /// The types a numeric literal may be, past the newtypes over them.
    pub literal_types: IndexSet<TypeDeclId>,
    /// The sources of each structural trait's derived bodies, one per
    /// reflection kind. A derived impl stands for its source, so
    /// [`super::derive`] admits only a declaration one of them holds of
    /// ([`super::sourced`]); the member bounds are its own fixpoint.
    pub sources: IndexMap<TraitDeclId, Vec<Source>>,
    /// `Eq` and `Ord`, the pair the comparison table relates. Set by
    /// [`super::pair_comparisons`].
    pub comparisons: Option<(TraitDeclId, TraitDeclId)>,
    /// `Hash`, whose derived body feeds the members a derived `Eq` compares:
    /// a written `Eq` or `Ord` reaching a type withholds the derived one, as
    /// it may equate values whose members differ.
    pub hash: Option<TraitDeclId>,
    /// The associated types a [`Fact`] binds to a declaration's members. A
    /// pin on one descends into the type, which the cycle rule admits.
    pub member_channels: IndexSet<AssocId>,
    /// Every impl coherence rejects, and why: one written again after its first
    /// copy, and a value blanket with no bound. No candidate set holds one, so
    /// a copy never ties with its original, and the caller reports each. Set
    /// by [`super::mark_rejected`].
    pub rejected: IndexMap<ImplId, CoherenceError>,
    /// Impls that answer at their own level alone, never through a newtype's
    /// or a `flags` type's base: the stated `From` impls. Inheriting
    /// `From<Meters> for i64` would make every newtype of `i64` convert from
    /// `Meters`.
    pub not_inherited: LayeredSet<ImplId>,
    /// The derived traits' `Reflect*` blankets ([`Self::sources`]), which
    /// answer only a type no declaration heads: a parameter, or a projection.
    /// A declaration takes the derived impl stated for it instead.
    pub undeclared_only: IndexSet<ImplId>,
    /// The marker a type holds when no value of it is affine, which a
    /// [`ParamDef::copyable`] parameter asks of its argument.
    pub copyable: Option<TraitDeclId>,
    /// The head `!` lowers under. No value of it exists, so it holds every
    /// trait: no body it would owe can run.
    pub never: Option<TypeDeclId>,
    /// The head a shape writes an element under when its field holds that
    /// element by `&`, so the shape names each element once. A [`Fact`] reads
    /// the element through it.
    pub held_by_ref: Option<TypeDeclId>,
}

impl Program {
    /// `arg`, an argument of a shape, with each element of its tuple written
    /// under [`Self::held_by_ref`] read as that element.
    pub(super) fn elements_held(&self, arg: &SolverType) -> SolverType {
        let SolverType::Tuple(elems) = arg else {
            return arg.clone();
        };
        let held = |elem: &SolverType| match elem {
            SolverType::Decl(head, inner) if Some(*head) == self.held_by_ref => {
                let [element] = &inner[..] else {
                    unreachable!("a held element is one type");
                };
                element.clone()
            }
            other => other.clone(),
        };
        SolverType::Tuple(elems.iter().map(held).collect())
    }
}

/// The ids whose target could match `ty`, in the order they were added: what
/// `by_head` files under no declaration and under `ty`'s, or `all` for an open
/// row.
fn matching<'p, A: Iterator<Item = ImplId>>(
    ty: &SolverType,
    all: impl FnOnce() -> A,
    by_head: impl Fn(Option<TypeDeclId>) -> LayeredIds<'p>,
) -> Matching<'p, A> {
    if matches!(ty, SolverType::OpenRow(_)) || is_opaque(ty) {
        return Matching::All(all());
    }
    let named = target_head(ty).map_or([&[][..]; MAX_LAYERS], |head| by_head(Some(head)));
    Matching::Heads(by_head(None), named)
}

/// The ids each layer holds, from the bottom, in the order they were added.
type LayeredIds<'p> = [&'p [ImplId]; MAX_LAYERS];

/// What [`matching`] answers: every id, or two buckets merged in id order.
enum Matching<'p, A> {
    All(A),
    Heads(LayeredIds<'p>, LayeredIds<'p>),
}

impl<A: Iterator<Item = ImplId>> Iterator for Matching<'_, A> {
    type Item = ImplId;

    fn next(&mut self) -> Option<ImplId> {
        let (a, b) = match self {
            Self::All(all) => return all.next(),
            Self::Heads(a, b) => (a, b),
        };
        // A layer numbers its impls on from the ones beneath.
        a.iter_mut().zip(b).find_map(|(a, b)| {
            let side = match (a.first(), b.first()) {
                (Some(x), Some(y)) if y < x => b,
                (Some(_), _) => a,
                (None, _) => b,
            };
            let (&first, rest) = side.split_first()?;
            *side = rest;
            Some(first)
        })
    }
}

pub(super) fn target_head(ty: &SolverType) -> Option<TypeDeclId> {
    match ty {
        SolverType::Decl(head, _) => Some(*head),
        _ => None,
    }
}

/// The bounds in force where a question was asked: a generic body's `T: Tr`
/// holds by its signature, not by any impl. Indexed by [`SolverType::Param`]
/// and [`SolverType::Pack`], a pack's bound holding of each element.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Env {
    /// Each parameter's bounds, whole: a bound carries the arguments it writes,
    /// which decide whether it answers a question at those arguments, and what
    /// it says of its trait's associated types: `I: Iterator<Item = i32>` says
    /// `<I as Iterator>::Item` is `i32`.
    pub param_bounds: Vec<Vec<ParamBound>>,
    /// The closure type each parameter declared `<F: fn(...)>` is bounded
    /// by: all that is known of the function type it stands for. A parameter
    /// past the end has none.
    pub param_fn_bounds: Vec<Option<SolverType>>,
}

impl Program {
    /// An empty layer over `program`, holding what `program` says of the whole.
    #[must_use]
    pub fn over(program: &Self) -> Self {
        Self {
            impls: LayeredMap::over(&program.impls),
            impls_by_trait: LayeredMap::over(&program.impls_by_trait),
            impls_by_origin: LayeredMap::over(&program.impls_by_origin),
            impls_by_target: LayeredMap::over(&program.impls_by_target),
            trait_impls_by_head: LayeredMap::over(&program.trait_impls_by_head),
            traits: LayeredMap::over(&program.traits),
            types: LayeredMap::over(&program.types),
            facts: LayeredMap::over(&program.facts),
            assoc_bindings: LayeredMap::over(&program.assoc_bindings),
            impl_methods: LayeredMap::over(&program.impl_methods),
            scopes: LayeredMap::over(&program.scopes),
            tuple: program.tuple,
            declarations: LayeredMap::over(&program.declarations),
            projecting: LayeredMap::over(&program.projecting),
            literal_types: program.literal_types.clone(),
            sources: program.sources.clone(),
            comparisons: program.comparisons,
            hash: program.hash,
            member_channels: program.member_channels.clone(),
            rejected: program.rejected.clone(),
            not_inherited: LayeredMap::over(&program.not_inherited),
            undeclared_only: program.undeclared_only.clone(),
            copyable: program.copyable,
            never: program.never,
            held_by_ref: program.held_by_ref,
        }
    }

    /// Adds `declarations`, and grows [`Self::projecting`] to every
    /// declaration a member of reaches a projection off a parameter through
    /// the others. Each derived trait declares the same ones again.
    pub fn declare(&mut self, declarations: &[Declaration]) {
        let mut changed = false;
        for decl in declarations {
            if self.declarations.get(&decl.id) != Some(decl) {
                self.declarations.insert(decl.id, decl.clone());
                changed = true;
            }
        }
        if !changed {
            return;
        }
        loop {
            let reached: Vec<TypeDeclId> = self
                .declarations
                .own()
                .values()
                .filter(|decl| {
                    !self.projecting.contains(&decl.id)
                        && decl
                            .members
                            .iter()
                            .any(|m| m.projects_param(&self.projecting))
                })
                .map(|decl| decl.id)
                .collect();
            if reached.is_empty() {
                break;
            }
            for id in reached {
                self.projecting.add(id);
            }
        }
    }

    /// The id the next [`Self::push_impl`] gives: every id from it on is an
    /// impl added after this call.
    #[must_use]
    pub fn next_impl_id(&self) -> ImplId {
        ImplId(self.impls.last().map_or(0, |(last, _)| last.0 + 1))
    }

    /// Impl `id` as the program states it.
    #[must_use]
    pub fn impl_def(&self, id: ImplId) -> &ImplDef {
        &self.impls[&id]
    }

    /// Whether impl `id` reaches every instance of its target's head.
    #[must_use]
    pub fn impl_covers_every_instance(&self, id: ImplId) -> bool {
        self.impl_def(id).covers_every_instance()
    }

    /// `written`, an impl's arguments as it answers `subject`, with each
    /// default the impl left filled at `subject`: the argument list a call
    /// gets, whether the impl wrote its defaults or left them. Filling stops
    /// at a default the program cannot state (`ArgDefault::Opaque`), which
    /// every impl leaving it leaves alike; what an impl writes comes before.
    #[must_use]
    pub fn effective_args(
        &self,
        trait_: TraitDeclId,
        written: &WrittenArgs,
        subject: &SolverType,
    ) -> WrittenArgs {
        self.written(trait_, &self.args_at(trait_, written, subject))
    }

    /// Drops the trailing arguments `def` writes as its trait's defaults at its
    /// target: `impl Rated<B> for B` is `impl Rated for B`, so every question
    /// reads the two alike, a newtype inheriting either included.
    fn drop_written_defaults(&self, trait_: TraitDeclId, def: &mut ImplDef) {
        if self.traits.get(&trait_).is_none_or(|t| t.pack.is_some()) {
            return;
        }
        while let Some(last) = def.trait_args.last() {
            let at = def.trait_args.len() - 1;
            let before = WrittenArgs(def.trait_args[..at].to_vec());
            let filled = self.args_at(trait_, &before, &def.target);
            if filled.get(at).and_then(Option::as_ref) != Some(last) {
                break;
            }
            def.trait_args.0.pop();
        }
    }

    /// Add one impl at the id after the last.
    pub fn push_impl(&mut self, mut def: ImplDef) -> ImplId {
        let id = self.next_impl_id();
        if let Some(trait_) = def.trait_ {
            self.drop_written_defaults(trait_, &mut def);
        }
        let declared = |p: &SolverType| match p {
            SolverType::Param(index) | SolverType::Pack(index) => {
                (*index as usize) < def.params.len()
            }
            SolverType::Decl(..)
            | SolverType::Element(..)
            | SolverType::MappedPack(..)
            | SolverType::Tuple(_)
            | SolverType::Ref { .. }
            | SolverType::Projection { .. }
            | SolverType::OpenRow(_)
            | SolverType::Var(_) => true,
        };
        let undeclared = |ty: &SolverType| ty.mentions(&|p| !declared(p));
        assert!(
            !undeclared(&def.target)
                && !def.trait_args.iter().any(undeclared)
                && !def
                    .params
                    .iter()
                    .flat_map(ParamDef::pins)
                    .any(|(_, pinned)| undeclared(pinned)),
            "{id:?} mentions a parameter it does not declare: {def:?}"
        );
        if let Some(trait_) = def.trait_ {
            self.impls_by_trait.gather(trait_, id);
            self.impls_by_origin.gather((trait_, def.origin), id);
            let head = target_head(&def.target);
            self.impls_by_target.gather((trait_, head), id);
            self.trait_impls_by_head.gather(head, id);
        }
        assert!(self.impls.insert(id, def).is_none());
        id
    }

    /// Every impl, in the order they were added.
    #[must_use]
    pub fn impls(&self) -> &LayeredMap<ImplId, ImplDef> {
        &self.impls
    }

    /// Put `def` in place of the impl at `id`, which the top layer holds.
    pub fn replace_impl(&mut self, id: ImplId, def: ImplDef) {
        let old = &mut self.impls.own_mut()[&id];
        assert!(
            old.trait_ == def.trait_
                && old.origin == def.origin
                && target_head(&old.target) == target_head(&def.target),
            "a replacement keeps the trait, the origin and the target head the indices file it under"
        );
        *old = def;
    }

    /// Take out the impls at `ids`, which the top layer holds, each index
    /// scanned once whatever their count.
    pub fn remove_impls(&mut self, ids: &IndexSet<ImplId>) {
        let mut keys = IndexSet::<(TraitDeclId, ImplOrigin, _)>::default();
        for id in ids {
            let def = &self.impls[id];
            if let Some(trait_) = def.trait_ {
                keys.insert((trait_, def.origin, target_head(&def.target)));
            }
        }
        self.impls.own_mut().retain(|id, _| !ids.contains(id));
        let kept = |other: &ImplId| !ids.contains(other);
        for &(trait_, origin, head) in &keys {
            self.impls_by_trait.own_mut()[&trait_].retain(kept);
            self.impls_by_origin.own_mut()[&(trait_, origin)].retain(kept);
            self.impls_by_target.own_mut()[&(trait_, head)].retain(kept);
            self.trait_impls_by_head.own_mut()[&head].retain(kept);
        }
    }

    /// The impls of `trait_`, in the order they were added.
    pub fn impls_of(&self, trait_: TraitDeclId) -> impl Iterator<Item = (ImplId, &ImplDef)> {
        self.impls_by_trait
            .gathered(&trait_)
            .map(|&id| (id, &self.impls[&id]))
    }

    /// The impls of `trait_` whose target names `head`, or for `None` names no
    /// declaration, in the order they were added.
    pub fn impls_on(
        &self,
        trait_: TraitDeclId,
        head: Option<TypeDeclId>,
    ) -> impl Iterator<Item = (ImplId, &ImplDef)> {
        self.impls_by_target
            .gathered(&(trait_, head))
            .map(|&id| (id, &self.impls[&id]))
    }

    /// The impls of `trait_` whose target could match `ty`, in the order they
    /// were added: a target naming a declaration matches only that one, or an
    /// open row. An impl coherence rejected answers nothing.
    pub fn impls_for(
        &self,
        trait_: TraitDeclId,
        ty: &SolverType,
    ) -> impl Iterator<Item = (ImplId, &ImplDef)> {
        let ids = matching(
            ty,
            || self.impls_of(trait_).map(|(id, _)| id),
            |head| self.impls_by_target.lists(&(trait_, head)),
        );
        self.accepted(ids, ty)
    }

    /// [`Self::impls_for`], of the impls from `origins` alone. Those of one
    /// origin come in the order they were added.
    pub fn impls_from(
        &self,
        origins: &[ImplOrigin],
        trait_: TraitDeclId,
        ty: &SolverType,
    ) -> impl Iterator<Item = (ImplId, &ImplDef)> {
        let ids = matching(
            ty,
            || {
                let from = move |&origin| self.impls_by_origin.gathered(&(trait_, origin));
                origins.iter().flat_map(from).copied()
            },
            |head| self.impls_by_target.lists(&(trait_, head)),
        );
        self.accepted(ids, ty)
            .filter(|(_, def)| origins.contains(&def.origin))
    }

    /// The trait impls whose target could match `ty`, of any trait, in the
    /// order they were added. An impl coherence rejected answers nothing.
    pub fn trait_impls_for(&self, ty: &SolverType) -> impl Iterator<Item = (ImplId, &ImplDef)> {
        let ids = matching(
            ty,
            || {
                let trait_impls = self.impls.iter().filter(|(_, def)| def.trait_.is_some());
                trait_impls.map(|(&id, _)| id)
            },
            |head| self.trait_impls_by_head.lists(&head),
        );
        self.accepted(ids, ty)
    }

    /// `ids` but those coherence rejected, and those of
    /// [`Self::undeclared_only`] where `ty` is not a parameter or projection.
    fn accepted(
        &self,
        ids: impl Iterator<Item = ImplId>,
        ty: &SolverType,
    ) -> impl Iterator<Item = (ImplId, &ImplDef)> {
        let undeclared = matches!(ty, SolverType::Param(_) | SolverType::Projection { .. });
        ids.filter(move |id| {
            !self.rejected.contains_key(id) && (undeclared || !self.undeclared_only.contains(id))
        })
        .map(|id| (id, &self.impls[&id]))
    }

    /// `given`, one entry per `trait_` parameter, with each it leaves unsaid
    /// filled by the declared default on `subject`, left to right so a default
    /// reads the arguments before it. `None` where neither spells one.
    pub(super) fn filled(
        &self,
        trait_: TraitDeclId,
        ParamArgs(mut given): ParamArgs,
        subject: &SolverType,
    ) -> ParamArgs {
        let defaults = self
            .traits
            .get(&trait_)
            .map_or(&[][..], |def| def.arg_defaults.as_slice());
        given.resize(given.len().max(defaults.len()), None);
        for i in 0..given.len() {
            if given[i].is_none() {
                given[i] = defaults
                    .get(i)
                    .and_then(Option::as_ref)
                    .and_then(|default| default.at(subject, &given[..i]));
            }
        }
        ParamArgs(given)
    }

    /// What `args`, written for `def`'s trait, say at each of its parameters:
    /// the argument written there, or else the trait's default at `def`'s
    /// target. A default that is the target is `Self`, which an impl a newtype
    /// inherits spells for the newtype too.
    #[must_use]
    pub fn said_args(&self, def: &ImplDef, args: &WrittenArgs) -> Vec<Said> {
        let given = self.per_param(def.trait_, args);
        let filled = match def.trait_ {
            Some(trait_) => self.filled(trait_, given.clone(), &def.target),
            None => given.clone(),
        };
        given
            .0
            .into_iter()
            .chain(std::iter::repeat(None))
            .zip(filled.0)
            .map(|(given, filled)| match (given, filled) {
                (Some(given), _) => Said::Written(given),
                (None, Some(default)) if default == def.target => Said::SelfDefault,
                (None, Some(default)) => Said::Default(default),
                (None, None) => Said::Unsaid,
            })
            .collect()
    }

    /// [`Self::per_param`] for arguments a question asks, `None` where it
    /// asks nothing: a pack run holding one is asked as nothing too.
    #[must_use]
    pub fn asked_per_param(
        &self,
        trait_: Option<TraitDeclId>,
        asked: &[Option<SolverType>],
    ) -> ParamArgs {
        let Some(def) = trait_.and_then(|trait_| self.traits.get(&trait_)) else {
            return ParamArgs(asked.to_vec());
        };
        let tuple = |run: Vec<Option<SolverType>>| {
            run.into_iter()
                .collect::<Option<_>>()
                .map(SolverType::Tuple)
        };
        ParamArgs(
            args_per_param(asked, def.arg_defaults.len(), def.pack, tuple)
                .into_iter()
                .map(Option::flatten)
                .collect(),
        )
    }

    /// `args`, one per parameter of `trait_`, as a use writes them up to the
    /// first it leaves unsaid: its pack's tuple spliced into the run it takes.
    #[must_use]
    pub fn written(&self, trait_: TraitDeclId, args: &ParamArgs) -> WrittenArgs {
        let pack = self.traits.get(&trait_).and_then(|def| def.pack);
        let mut written = Vec::with_capacity(args.len());
        for (at, arg) in args.iter().map_while(Option::as_ref).enumerate() {
            match (pack == Some(at), arg) {
                (true, SolverType::Tuple(run)) => written.extend(run.iter().cloned()),
                (true, _) => unreachable!("a pack's argument is the tuple of its run"),
                (false, _) => written.push(arg.clone()),
            }
        }
        WrittenArgs(written)
    }

    /// What `args`, written for `trait_`, say for each of its parameters, as
    /// [`args_per_param`] reads them. With no trait declaring a pack, each
    /// argument is its own parameter's.
    pub(super) fn per_param(&self, trait_: Option<TraitDeclId>, args: &WrittenArgs) -> ParamArgs {
        ParamArgs(match trait_.and_then(|trait_| self.traits.get(&trait_)) {
            Some(def) => args_per_param(args, def.arg_defaults.len(), def.pack, |run| {
                SolverType::Tuple(run.into())
            }),
            None => args.iter().cloned().map(Some).collect(),
        })
    }

    /// Each argument list a bound on `subject` writing `bound` reaches
    /// `wanted` with — its own arguments where it names `wanted`, and each
    /// clause that reaches it. Two edges to one trait writing different
    /// arguments are two answers, so the walk carries on past the first rather
    /// than deciding on it. Two asking different things of its associated types
    /// at one list are one answer.
    pub fn args_reaching(
        &self,
        bound: &ParamBound,
        wanted: TraitDeclId,
        subject: &SolverType,
    ) -> Vec<WrittenArgs> {
        let lists: IndexSet<WrittenArgs> = (self.bounds_implied(bound, subject).into_iter())
            .filter(|reached| reached.trait_ == wanted)
            .map(|reached| reached.args)
            .collect();
        lists.into_iter().collect()
    }

    /// `bound` on `subject`, then every supertrait clause it reaches, at the
    /// arguments it reaches it with.
    pub(super) fn bounds_implied(
        &self,
        bound: &ParamBound,
        subject: &SolverType,
    ) -> Vec<ParamBound> {
        let mut stack = vec![bound.clone()];
        // An edge is its trait and what it writes, so a second instantiation of
        // one trait is walked rather than taken for a revisit.
        let mut seen: Vec<ParamBound> = Vec::new();
        while let Some(next) = stack.pop() {
            if seen.contains(&next) {
                continue;
            }
            if let Some(def) = self.traits.get(&next.trait_) {
                let args = self.per_param(Some(next.trait_), &next.args);
                stack.extend(
                    def.supertraits
                        .iter()
                        .filter_map(|clause| self.clause_at(clause, next.trait_, &args, subject)),
                );
            }
            seen.push(next);
        }
        seen
    }

    /// What a bound on `subject` writing `written` says for each of `trait_`'s
    /// parameters, defaults included: `T: Add` says `Add<T>`. `None` where
    /// neither spells one.
    pub(super) fn args_at(
        &self,
        trait_: TraitDeclId,
        written: &WrittenArgs,
        subject: &SolverType,
    ) -> ParamArgs {
        self.filled(trait_, self.per_param(Some(trait_), written), subject)
    }

    /// What `trait_` declares of `assoc` at a projection off `base` reaching
    /// it at `trait_args`, one per its parameter as [`Self::args_at`] says
    /// them, with `own` for the associated type's own parameters. A bound
    /// naming a parameter those leave unsaid is left out: it answers nothing
    /// rather than a guess.
    pub(super) fn assoc_bounds_at(
        &self,
        trait_: TraitDeclId,
        assoc: AssocId,
        trait_args: &ParamArgs,
        base: &SolverType,
        own: &[SolverType],
    ) -> Vec<ParamBound> {
        let Some(def) = self.traits.get(&trait_) else {
            return Vec::new();
        };
        let Some(bounds) = def.assoc_bounds.get(&assoc) else {
            return Vec::new();
        };
        let arity = def.arg_defaults.len();
        let arg = |i: u32| {
            let i = i as usize;
            match i.cmp(&arity) {
                Ordering::Less => trait_args.get(i)?.clone(),
                Ordering::Equal => Some(base.clone()),
                Ordering::Greater => own.get(i - arity - 1).cloned(),
            }
        };
        bounds
            .iter()
            .filter_map(|bound| bound.map_params(&arg))
            .collect()
    }

    /// `written`, arguments of a bound on `subject` naming `trait_`, with each
    /// default it leaves unwritten filled in: what a projection reaching the
    /// trait through that bound carries, written flat as the type table writes
    /// it, the pack's run spread out. `None` where a parameter has neither.
    #[must_use]
    pub fn filled_args(
        &self,
        trait_: TraitDeclId,
        written: &WrittenArgs,
        subject: &SolverType,
    ) -> Option<WrittenArgs> {
        let args = self.args_at(trait_, written, subject);
        args.iter()
            .all(Option::is_some)
            .then(|| self.written(trait_, &args))
    }

    /// Each projection off `base` that `bound` on it pins, with the type it is
    /// pinned to, its members' own bounds included.
    pub(super) fn pinned_off(
        &self,
        bound: &ParamBound,
        base: &SolverType,
    ) -> Vec<(SolverType, SolverType)> {
        let mut pinned = Vec::new();
        for member in &bound.members {
            for args in self.args_reaching(bound, member.trait_, base) {
                let projection = SolverType::Projection {
                    trait_args: self.filled_args(member.trait_, &args, base),
                    base: Box::new(base.clone()),
                    trait_: member.trait_,
                    assoc: member.assoc,
                    args: TypeList::default(),
                };
                match &member.asks {
                    Asked::Pin(ty) => pinned.push((projection, ty.clone())),
                    Asked::Bounds(bounds) => pinned.extend(
                        (bounds.iter()).flat_map(|bound| self.pinned_off(bound, &projection)),
                    ),
                }
            }
        }
        pinned
    }

    /// `clause`, written in `sub`'s space, at `args`, what a bound on `subject`
    /// writes for each of `sub`'s parameters, and [`CLAUSE_SELF`] is
    /// `subject`. `None` where the clause names a parameter that bound neither
    /// writes nor defaults: the edge then answers nothing rather than a guess.
    pub(super) fn clause_at(
        &self,
        clause: &ParamBound,
        sub: TraitDeclId,
        args: &ParamArgs,
        subject: &SolverType,
    ) -> Option<ParamBound> {
        let args = self.filled(sub, args.clone(), subject);
        clause.map_params(&|i| match i {
            CLAUSE_SELF => Some(subject.clone()),
            at => args.get(at as usize)?.clone(),
        })
    }
}

/// The parameter a supertrait clause writes `Self` as (`trait Stacked:
/// Base<Self>`): the bounded type, whatever the trait's own parameters are.
pub const CLAUSE_SELF: u32 = u32::MAX;

/// What the `written` arguments of a use say for each of a declaration's
/// `params` parameters. A pack at `pack` takes the run of every argument past
/// the parameters around it, made one by `tuple`, and an empty run where the
/// use stops short of it. `None` at a position nothing is written for, which
/// its default answers.
pub fn args_per_param<T: Clone>(
    written: &[T],
    params: usize,
    pack: Option<usize>,
    tuple: impl FnOnce(Vec<T>) -> T,
) -> Vec<Option<T>> {
    let Some(pack) = pack else {
        return written.iter().cloned().map(Some).collect();
    };
    let mut tuple = Some(tuple);
    param_runs(written.len(), params, Some(pack))
        .into_iter()
        .enumerate()
        .map(|(i, run)| {
            if i == pack {
                Some(tuple.take().expect("one pack")(written[run].to_vec()))
            } else {
                written.get(run.start).filter(|_| !run.is_empty()).cloned()
            }
        })
        .collect()
}

/// The positions among `written` arguments each of a declaration's `params`
/// parameters takes: one for a scalar, none where the use stops short of it,
/// and for the pack at `pack` the run the scalars around it leave over.
#[must_use]
pub fn param_runs(written: usize, params: usize, pack: Option<usize>) -> Vec<Range<usize>> {
    let absorbed = (written + 1).saturating_sub(params);
    let mut at = 0;
    (0..params)
        .map(|i| {
            let taken = if pack == Some(i) { absorbed } else { 1 };
            let run = at.min(written)..(at + taken).min(written);
            at += taken;
            run
        })
        .collect()
}
