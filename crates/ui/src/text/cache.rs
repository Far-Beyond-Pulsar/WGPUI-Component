//! A cache with a limit, for what a markdown view would otherwise work out
//! again each time its text grows: it makes all its nodes anew for each piece
//! of a streamed answer.

use std::{borrow::Borrow, collections::HashMap, hash::Hash};

/// Keeps the `limit` entries used last.
pub(super) struct Cache<K, V> {
    entries: HashMap<K, (V, u64)>,
    limit: usize,
    used: u64,
}

impl<K: Clone + Eq + Hash, V: Clone> Cache<K, V> {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            entries: HashMap::new(),
            limit,
            used: 0,
        }
    }

    pub(super) fn get<Q: Eq + Hash + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.used += 1;
        let (value, used) = self.entries.get_mut(key)?;
        *used = self.used;
        Some(value.clone())
    }

    pub(super) fn insert(&mut self, key: K, value: V) {
        if self.entries.len() >= self.limit && !self.entries.contains_key(&key) {
            let oldest = self.entries.iter().min_by_key(|(_, (_, used))| *used);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                self.entries.remove(&oldest);
            }
        }
        self.used += 1;
        self.entries.insert(key, (value, self.used));
    }
}

#[cfg(test)]
mod tests {
    use super::Cache;

    #[test]
    fn the_entry_used_longest_ago_makes_room() {
        let mut cache = Cache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.get("a"), Some(1));
        cache.insert("c", 3);
        assert_eq!(cache.get("b"), None);
        assert_eq!(cache.get("a"), Some(1));
        assert_eq!(cache.get("c"), Some(3));
    }
}
