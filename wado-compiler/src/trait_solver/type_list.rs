//! The run of types a [`SolverType`] is built over.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use rustc_hash::FxHasher;

use super::program::SolverType;
use crate::hashmap::IndexSet;

/// A run of types that every copy shares. A type naming one part twice, as a
/// template's does each of its holes, is a graph whose tree is exponential in
/// how deep such types nest. So what a walk of the tree would answer is
/// answered once, where the list is built.
#[derive(Clone, Default)]
pub struct TypeList(Option<Arc<Shared>>);

/// A list holding at least one type.
struct Shared {
    hash: u64,
    contents: Contents,
    types: Box<[SolverType]>,
}

/// What a type holds, itself included.
#[derive(Clone, Copy, Default)]
pub struct Contents {
    /// A parameter or a pack.
    pub param: bool,
    /// An inference variable.
    pub var: bool,
    pub projection: bool,
}

impl Contents {
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            param: self.param || other.param,
            var: self.var || other.var,
            projection: self.projection || other.projection,
        }
    }
}

impl TypeList {
    /// What the types of the list hold between them.
    #[must_use]
    pub fn contents(&self) -> Contents {
        (self.0.as_ref()).map_or_else(Contents::default, |shared| shared.contents)
    }

    /// Whether the two are one allocation, and so equal.
    fn is_same(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            (Some(_), None) | (None, Some(_)) => false,
        }
    }

    fn hashed(&self) -> u64 {
        self.0.as_ref().map_or(0, |shared| shared.hash)
    }
}

impl From<Vec<SolverType>> for TypeList {
    fn from(types: Vec<SolverType>) -> Self {
        if types.is_empty() {
            return Self::default();
        }
        let mut hasher = FxHasher::default();
        types.hash(&mut hasher);
        Self(Some(Arc::new(Shared {
            hash: hasher.finish(),
            contents: (types.iter().map(SolverType::contents))
                .fold(Contents::default(), Contents::union),
            types: types.into_boxed_slice(),
        })))
    }
}

impl FromIterator<SolverType> for TypeList {
    fn from_iter<I: IntoIterator<Item = SolverType>>(iter: I) -> Self {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

impl Deref for TypeList {
    type Target = [SolverType];

    fn deref(&self) -> &[SolverType] {
        self.0.as_ref().map_or(&[], |shared| &shared.types)
    }
}

impl<'a> IntoIterator for &'a TypeList {
    type Item = &'a SolverType;
    type IntoIter = std::slice::Iter<'a, SolverType>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The pairs of lists, by address, already compared or being compared. A
/// difference ends the comparison, so a pair met again holds none.
type Met = IndexSet<(*const SolverType, *const SolverType)>;

impl PartialEq for TypeList {
    fn eq(&self, other: &Self) -> bool {
        lists_equal(self, other, &mut Met::default())
    }
}

fn lists_equal(a: &TypeList, b: &TypeList, met: &mut Met) -> bool {
    a.is_same(b)
        || (a.hashed() == b.hashed()
            && (!met.insert((a.as_ptr(), b.as_ptr())) || runs_equal(a, b, met)))
}

fn runs_equal(a: &[SolverType], b: &[SolverType], met: &mut Met) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| types_equal(a, b, met))
}

/// `a == b`, each pair of lists in them compared once.
fn types_equal(a: &SolverType, b: &SolverType, met: &mut Met) -> bool {
    match (a, b) {
        (SolverType::Decl(x, a), SolverType::Decl(y, b)) => x == y && lists_equal(a, b, met),
        (SolverType::Tuple(a), SolverType::Tuple(b)) => lists_equal(a, b, met),
        (
            SolverType::Ref {
                is_mut: x,
                inner: a,
            },
            SolverType::Ref {
                is_mut: y,
                inner: b,
            },
        ) => x == y && types_equal(a, b, met),
        (SolverType::MappedPack(x, a), SolverType::MappedPack(y, b)) => {
            x == y && types_equal(a, b, met)
        }
        (
            SolverType::Projection {
                base: a,
                trait_: a_trait,
                trait_args: a_at,
                assoc: a_assoc,
                args: a_args,
            },
            SolverType::Projection {
                base: b,
                trait_: b_trait,
                trait_args: b_at,
                assoc: b_assoc,
                args: b_args,
            },
        ) => {
            a_trait == b_trait
                && a_assoc == b_assoc
                && types_equal(a, b, met)
                && lists_equal(a_args, b_args, met)
                && match (a_at, b_at) {
                    (Some(a_at), Some(b_at)) => runs_equal(a_at, b_at, met),
                    (None, None) => true,
                    (Some(_), None) | (None, Some(_)) => false,
                }
        }
        (
            SolverType::Param(_)
            | SolverType::Pack(_)
            | SolverType::Element(..)
            | SolverType::OpenRow(_)
            | SolverType::Var(_),
            _,
        ) => a == b,
        (
            SolverType::Decl(..)
            | SolverType::Tuple(_)
            | SolverType::MappedPack(..)
            | SolverType::Ref { .. }
            | SolverType::Projection { .. },
            _,
        ) => false,
    }
}

impl Eq for TypeList {}

impl PartialOrd for TypeList {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TypeList {
    fn cmp(&self, other: &Self) -> Ordering {
        if self == other {
            Ordering::Equal
        } else {
            (**self).cmp(&**other)
        }
    }
}

impl Hash for TypeList {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hashed());
    }
}

impl fmt::Debug for TypeList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use rustc_hash::FxBuildHasher;
    use std::hash::BuildHasher;

    use super::super::program::TypeDeclId;
    use super::super::testing::{decl, ref_to};
    use super::*;

    const LEAF: TypeDeclId = TypeDeclId(0);
    const OTHER: TypeDeclId = TypeDeclId(1);
    const NEST: TypeDeclId = TypeDeclId(2);

    /// `leaf` in types each naming the one before twice, deep enough that a
    /// walk of the tree would not end.
    fn nest(leaf: SolverType) -> SolverType {
        (0..64).fold(leaf, |inner, _| {
            let held = ref_to(inner.clone());
            SolverType::Decl(NEST, vec![inner, held].into())
        })
    }

    #[test]
    fn a_part_named_twice_is_read_once() {
        let (a, b) = (nest(decl(LEAF)), nest(decl(LEAF)));
        // `cmp` reads `==` first, and a failure prints no type.
        assert_eq!(a.cmp(&b), Ordering::Equal);
        assert_eq!(a.cmp(&nest(decl(OTHER))), Ordering::Less);
        assert_eq!(FxBuildHasher.hash_one(&a), FxBuildHasher.hash_one(&b));

        assert!(!a.contents().param && !a.is_open());
        assert!(a.mentions_decl(&|head| head == LEAF));
        assert!(!a.mentions_decl(&|head| head == OTHER));
        assert!(nest(SolverType::Param(3)).mentions_param(3));
    }
}
