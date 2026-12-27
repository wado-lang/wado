//! A map from dense ids to nodes that allocates each id as it pushes the node.

use std::marker::PhantomData;
use std::ops::{Index, IndexMut};

use cranelift_entity::{EntityRef, Keys};

/// `cranelift_entity::PrimaryMap`, growing by an eighth where that one doubles.
/// A program holds tens of thousands of these at once, each copied to exactly
/// its length and then pushed onto a few times, so doubling would leave about
/// half of what they hold unused.
#[derive(Debug, Clone)]
pub struct NodeMap<K, V> {
    nodes: Vec<V>,
    keys: PhantomData<K>,
}

/// The least a full map grows by.
const MIN_GROWTH: usize = 4;

impl<K: EntityRef, V> NodeMap<K, V> {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(capacity),
            keys: PhantomData,
        }
    }

    pub fn push(&mut self, node: V) -> K {
        let len = self.nodes.len();
        if len == self.nodes.capacity() {
            self.nodes.reserve_exact(MIN_GROWTH.max(len / 8));
        }
        self.nodes.push(node);
        K::new(len)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[must_use]
    pub fn get(&self, id: K) -> Option<&V> {
        self.nodes.get(id.index())
    }

    #[must_use]
    pub fn keys(&self) -> Keys<K> {
        Keys::with_len(self.nodes.len())
    }

    pub fn values(&self) -> std::slice::Iter<'_, V> {
        self.nodes.iter()
    }

    pub fn iter(&self) -> Iter<'_, K, V> {
        self.into_iter()
    }

    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
    }
}

impl<K: EntityRef, V> Default for NodeMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: EntityRef, V> Index<K> for NodeMap<K, V> {
    type Output = V;

    fn index(&self, id: K) -> &V {
        &self.nodes[id.index()]
    }
}

impl<K: EntityRef, V> IndexMut<K> for NodeMap<K, V> {
    fn index_mut(&mut self, id: K) -> &mut V {
        &mut self.nodes[id.index()]
    }
}

pub type Iter<'a, K, V> = std::iter::Zip<Keys<K>, std::slice::Iter<'a, V>>;

impl<'a, K: EntityRef, V> IntoIterator for &'a NodeMap<K, V> {
    type Item = (K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.keys().zip(self.nodes.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::nir_arena::ExprId;

    #[test]
    fn a_map_copied_to_its_length_grows_by_an_eighth() {
        let mut map = NodeMap::<ExprId, u32>::with_capacity(800);
        for i in 0..800 {
            assert_eq!(map.push(i).index(), i as usize);
        }
        map.push(800);
        let held = map.nodes.capacity();
        assert!((900..1600).contains(&held), "holds {held}");
    }
}
