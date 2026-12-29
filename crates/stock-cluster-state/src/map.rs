//! An ordered map that compares like Java's `HashMap`.
//!
//! Java writes a hash map in its iteration order, which depends on the
//! map's history, and reads it back into a hash map whose equality ignores
//! order. [`Map`] keeps the wire order, so a value writes back to the same
//! bytes, and compares without it, so a state built from a diff equals the
//! state read in full. [`Set`] does the same for sets.

use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// Entries in wire order, indexed by key; equality ignores order.
#[derive(Debug, Clone)]
pub struct Map<K, V> {
    entries: Vec<(K, V)>,
    index: HashMap<K, usize>,
}

impl<K, V> Default for Map<K, V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }
}

impl<K: Hash + Eq + Clone, V> Map<K, V> {
    /// An empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// The value for `key`.
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let at = *self.index.get(key)?;
        self.entries.get(at).map(|(_, v)| v)
    }

    /// Sets `key` to `value`, in place when present, else at the end. A
    /// value converts on the way in, so a plain value goes into a map of
    /// shared (`Arc`) values.
    pub fn insert(&mut self, key: K, value: impl Into<V>) {
        let value = value.into();
        if let Some(slot) = self
            .index
            .get(&key)
            .and_then(|at| self.entries.get_mut(*at))
        {
            slot.1 = value;
            return;
        }
        // ALLOC: one entry and its index slot; maps grow with the state they describe.
        self.index.insert(key.clone(), self.entries.len());
        self.entries.push((key, value));
    }

    /// Removes `key`, returning its value. Linear in the entries after it.
    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let at = self.index.remove(key)?;
        let (_, value) = self.entries.remove(at);
        for (k, _) in self.entries.iter().skip(at) {
            if let Some(slot) = self.index.get_mut::<K>(k) {
                *slot = slot.saturating_sub(1);
            }
        }
        Some(value)
    }

    /// Whether `key` is present.
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.index.contains_key(key)
    }

    /// The entries, in wire order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &(K, V)> {
        self.entries.iter()
    }

    /// The keys, in wire order.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.iter().map(|(k, _)| k)
    }

    /// How many entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl<K: Hash + Eq + Clone, V> FromIterator<(K, V)> for Map<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut map = Self::new();
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

impl<K: Hash + Eq + Clone, V: PartialEq> PartialEq for Map<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .entries
                .iter()
                .all(|(k, v)| other.get(k).is_some_and(|w| v == w))
    }
}

/// Items in wire order; equality ignores order and repeats.
#[derive(Debug, Clone)]
pub struct Set<T> {
    items: Vec<T>,
}

impl<T> Default for Set<T> {
    fn default() -> Self {
        Self { items: Vec::new() }
    }
}

impl<T: Hash + Eq> Eq for Set<T> {}

impl<K: Hash + Eq + Clone, V: Eq> Eq for Map<K, V> {}

impl<T: Hash + Eq + Clone> Set<T> {
    /// Items as given; a repeat is dropped, as a Java set drops it.
    pub fn from_vec(items: Vec<T>) -> Self {
        // ALLOC: no larger than the vector given.
        let mut seen = HashSet::with_capacity(items.len());
        // ALLOC: as above.
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            if seen.insert(item.clone()) {
                out.push(item);
            }
        }
        Self { items: out }
    }

    /// The items, in wire order.
    pub fn as_slice(&self) -> &[T] {
        &self.items
    }

    /// Whether `item` is present.
    pub fn contains(&self, item: &T) -> bool {
        self.items.contains(item)
    }

    /// How many items.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

impl<T: Hash + Eq> PartialEq for Set<T> {
    fn eq(&self, other: &Self) -> bool {
        if self.items.len() != other.items.len() {
            return false;
        }
        // ALLOC: one reference per item of the other set, for this comparison.
        let theirs: HashSet<&T> = other.items.iter().collect();
        self.items.iter().all(|i| theirs.contains(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_keep_wire_order_and_compare_without_it() {
        let mut a: Map<&str, i32> = [("x", 1), ("y", 2)].into_iter().collect();
        let b: Map<&str, i32> = [("y", 2), ("x", 1)].into_iter().collect();
        assert_eq!(a, b);
        assert_eq!(a.keys().copied().collect::<Vec<_>>(), ["x", "y"]);
        a.insert("x", 3);
        assert_ne!(a, b);
        assert_eq!(a.get(&"x"), Some(&3));
        assert!(a.contains_key(&"y"));
        assert_eq!(a.remove(&"y"), Some(2));
        assert_eq!(a.remove(&"y"), None);
        assert_eq!(a.len(), 1);
        assert!(!a.is_empty());
        assert_eq!(a.iter().len(), 1);
        assert!(Map::<u8, u8>::new().is_empty());
        let shorter: Map<&str, i32> = [("x", 3)].into_iter().collect();
        assert_ne!(b, shorter);
    }

    #[test]
    fn sets_drop_repeats_and_compare_without_order() {
        let a = Set::from_vec(vec!["a", "b", "a"]);
        assert_eq!(a.as_slice(), ["a", "b"]);
        assert_eq!(a, Set::from_vec(vec!["b", "a"]));
        assert_ne!(a, Set::from_vec(vec!["b"]));
        assert!(a.contains(&"a"));
        assert!(!a.contains(&"c"));
        assert!(!a.is_empty());
        assert!(Set::<u8>::default().is_empty());
    }
}
