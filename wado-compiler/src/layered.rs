//! The two containers a layered index is built from
//! (`docs/wep-2026-12-30-layered-indexes.md`): a [`LayeredMap`], and a
//! [`LayeredTable`] for a dense id.
//!
//! A snapshot's index is a layer, and a compile over it adds one of its own.
//! Only the top layer takes a write, and only until another layer is put over
//! it: the layers beneath are shared, so none can change.

use std::borrow::Borrow;
use std::hash::Hash;
use std::ops::Index;
use std::sync::Arc;

use crate::hashmap::IndexMap;

/// Why a write finds its layer unshared.
const STILL_BUILDING: &str = "a layer is written before another is put over it";

/// A map whose entries are spread over the layers.
#[derive(Debug, Clone)]
pub struct LayeredMap<K, V> {
    /// From the bottom.
    beneath: Vec<Arc<IndexMap<K, V>>>,
    own: Arc<IndexMap<K, V>>,
}

impl<K, V> Default for LayeredMap<K, V> {
    fn default() -> Self {
        Self {
            beneath: Vec::new(),
            own: Arc::default(),
        }
    }
}

impl<K: Hash + Eq, V> LayeredMap<K, V> {
    /// An empty layer over `map`.
    pub fn over(map: &Self) -> Self {
        let mut beneath = map.beneath.clone();
        beneath.push(Arc::clone(&map.own));
        Self {
            beneath,
            own: Arc::default(),
        }
    }

    /// Every layer's map, from the bottom.
    fn layers(&self) -> impl DoubleEndedIterator<Item = &IndexMap<K, V>> {
        self.beneath
            .iter()
            .map(Arc::as_ref)
            .chain(std::iter::once(self.own.as_ref()))
    }

    pub fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.layers().rev().find_map(|layer| layer.get(key))
    }

    pub fn contains_key<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.get(key).is_some()
    }

    fn lies_beneath<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.beneath.iter().any(|layer| layer.contains_key(key))
    }

    /// Enter `key` in the top layer.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        assert!(!self.lies_beneath(&key), "a layer changes none beneath it");
        Arc::get_mut(&mut self.own)
            .expect(STILL_BUILDING)
            .insert(key, value)
    }

    /// The top layer's value at `key`, entered as `V::default()` if absent.
    pub fn own_or_default(&mut self, key: K) -> &mut V
    where
        V: Default,
    {
        assert!(!self.lies_beneath(&key), "a layer changes none beneath it");
        Arc::get_mut(&mut self.own)
            .expect(STILL_BUILDING)
            .entry(key)
            .or_default()
    }

    /// The entries of the top layer, in the order they were entered.
    pub fn own(&self) -> &IndexMap<K, V> {
        &self.own
    }

    /// Every entry, from the bottom layer. Modules are laid out by layer
    /// whichever snapshots serve them, so a map entered in module order is
    /// walked in it.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.layers().flatten()
    }

    /// The values of [`Self::iter`].
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }
}

impl<K: Hash + Eq, V> Index<&K> for LayeredMap<K, V> {
    type Output = V;

    fn index(&self, key: &K) -> &V {
        self.get(key).expect("some layer holds the key")
    }
}

/// A map whose key gathers a list: each layer adds to what those beneath hold.
impl<K: Hash + Eq, T> LayeredMap<K, Vec<T>> {
    /// Add `item` to the top layer's list at `key`.
    pub fn gather(&mut self, key: K, item: T) {
        Arc::get_mut(&mut self.own)
            .expect(STILL_BUILDING)
            .entry(key)
            .or_default()
            .push(item);
    }

    /// What every layer holds at `key`, from the bottom.
    pub fn gathered<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> impl Iterator<Item = &T>
    where
        K: Borrow<Q>,
    {
        self.layers().filter_map(|layer| layer.get(key)).flatten()
    }
}

/// A table indexed by a dense id, which the top layer numbers on from the ones
/// beneath.
#[derive(Debug, Clone)]
pub struct LayeredTable<T> {
    /// From the bottom, each with the id its first row takes.
    beneath: Vec<(usize, Arc<Vec<T>>)>,
    first: usize,
    own: Arc<Vec<T>>,
}

impl<T> Default for LayeredTable<T> {
    fn default() -> Self {
        Self {
            beneath: Vec::new(),
            first: 0,
            own: Arc::default(),
        }
    }
}

impl<T> LayeredTable<T> {
    /// An empty layer over `table`.
    pub fn over(table: &Self) -> Self {
        let mut beneath = table.beneath.clone();
        beneath.push((table.first, Arc::clone(&table.own)));
        Self {
            beneath,
            first: table.len(),
            own: Arc::default(),
        }
    }

    pub fn len(&self) -> usize {
        self.first + self.own.len()
    }

    /// The id the top layer's first row takes.
    pub fn first_own(&self) -> usize {
        self.first
    }

    pub fn get(&self, id: usize) -> &T {
        if id >= self.first {
            return &self.own[id - self.first];
        }
        let (first, rows) = (self.beneath.iter().rev())
            .find(|(first, _)| id >= *first)
            .expect("the bottom layer numbers from zero");
        &rows[id - first]
    }

    /// The row of `id`, which the top layer holds.
    pub fn own_mut(&mut self, id: usize) -> &mut T {
        let at = (id.checked_sub(self.first)).expect("a layer changes none beneath it");
        &mut Arc::get_mut(&mut self.own).expect(STILL_BUILDING)[at]
    }

    /// Add a row to the top layer, and answer its id.
    pub fn push(&mut self, row: T) -> usize {
        let id = self.len();
        Arc::get_mut(&mut self.own).expect(STILL_BUILDING).push(row);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layer_answers_for_itself_and_those_beneath() {
        let mut bottom: LayeredMap<&str, i32> = LayeredMap::default();
        bottom.insert("a", 1);
        let mut top = LayeredMap::over(&bottom);
        top.insert("b", 2);
        assert_eq!((top.get("a"), top.get("b")), (Some(&1), Some(&2)));
        assert_eq!((bottom.get("a"), bottom.get("b")), (Some(&1), None));
        assert_eq!(top.own().len(), 1);
        assert_eq!(top.iter().map(|(k, _)| *k).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    #[should_panic(expected = "a layer changes none beneath it")]
    fn a_key_beneath_is_not_entered_again() {
        let mut bottom: LayeredMap<&str, i32> = LayeredMap::default();
        bottom.insert("a", 1);
        LayeredMap::over(&bottom).insert("a", 2);
    }

    #[test]
    fn a_list_gathers_over_the_layers_from_the_bottom() {
        let mut bottom: LayeredMap<&str, Vec<i32>> = LayeredMap::default();
        bottom.gather("a", 1);
        let mut top = LayeredMap::over(&bottom);
        top.gather("a", 2);
        assert_eq!(top.gathered("a").copied().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(bottom.gathered("a").copied().collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn a_table_numbers_on_over_three_layers() {
        let mut bottom: LayeredTable<char> = LayeredTable::default();
        bottom.push('a');
        bottom.push('b');
        let mut middle = LayeredTable::over(&bottom);
        assert_eq!(middle.push('c'), 2);
        let mut top = LayeredTable::over(&middle);
        assert_eq!(top.push('d'), 3);
        assert_eq!((0..4).map(|id| *top.get(id)).collect::<String>(), "abcd");
        *top.own_mut(3) = 'e';
        assert_eq!((*top.get(3), top.first_own(), top.len()), ('e', 3, 4));
    }

    #[test]
    #[should_panic(expected = "a layer changes none beneath it")]
    fn a_row_beneath_is_not_written() {
        let mut bottom: LayeredTable<char> = LayeredTable::default();
        bottom.push('a');
        LayeredTable::over(&bottom).own_mut(0);
    }
}
