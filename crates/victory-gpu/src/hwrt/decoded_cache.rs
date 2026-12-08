//! Bounded ownership of dedicated decoded-index uploads. The charge is a
//! conservative placement-aligned byte estimate, not total driver residency.
use std::collections::{HashMap, VecDeque};

type Key = (u64, u32, bool);

pub(super) struct DecodedCache<T> {
    entries: HashMap<Key, (T, u64)>,
    fifo: VecDeque<Key>,
    charge: u64,
    limit: u64,
    epoch: u64,
    evictions: u64,
    bypasses: u64,
}

impl<T> DecodedCache<T> {
    pub(super) fn new(limit: u64) -> Self {
        Self { entries: HashMap::new(), fifo: VecDeque::new(), charge: 0, limit, epoch: 0, evictions: 0, bypasses: 0 }
    }

    pub(super) fn get(&self, key: &Key) -> Option<&T> {
        self.entries.get(key).map(|(value, _)| value)
    }

    pub(super) fn epoch(&self) -> u64 { self.epoch }

    // Eviction drops cache ownership only; callers retain their own references.
    pub(super) fn insert(&mut self, epoch: u64, key: Key, value: T, charge: u64) {
        if epoch != self.epoch || charge > self.limit || self.entries.contains_key(&key) {
            self.bypasses = self.bypasses.saturating_add(1);
            return;
        }
        while charge > self.limit.saturating_sub(self.charge) {
            let Some(old) = self.fifo.pop_front() else { return };
            if let Some((_, bytes)) = self.entries.remove(&old) {
                self.charge -= bytes;
                self.evictions = self.evictions.saturating_add(1);
            }
        }
        self.entries.insert(key, (value, charge));
        self.charge += charge;
        self.fifo.push_back(key);
    }

    // Discard pending admissions that began before any guest free.
    pub(super) fn forget(&mut self, lo: u64, hi: u64) {
        self.epoch = self.epoch.wrapping_add(1);
        let mut removed = 0u64;
        self.entries.retain(|&(va, _, _), (_, bytes)| {
            if lo <= va && va < hi { removed += *bytes; false } else { true }
        });
        self.charge -= removed;
        self.fifo.retain(|&(va, _, _)| !(lo <= va && va < hi));
    }

    pub(super) fn stats(&self) -> (usize, u64, u64, u64) {
        (self.entries.len(), self.charge, self.evictions, self.bypasses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn bounded_ownership_retains_external_readers() {
        let mut c = DecodedCache::new(128);
        let a = Arc::new(11);
        let k = |va| (va, 3, false);
        c.insert(c.epoch(), k(1), a.clone(), 64);
        c.insert(c.epoch(), k(2), Arc::new(22), 64);
        c.insert(c.epoch(), k(3), Arc::new(33), 64);
        assert!(c.get(&k(1)).is_none());
        assert_eq!(*a, 11);
        assert_eq!(Arc::strong_count(&a), 1);
        assert_eq!(c.stats(), (2, 128, 1, 0));
        c.forget(2, 3);
        assert_eq!(c.stats(), (1, 64, 1, 0));
    }

    #[test]
    fn oversized_duplicate_and_stale_admissions_do_not_pollute_cache() {
        let mut c = DecodedCache::new(64);
        let old = c.epoch();
        c.forget(1, 2);
        c.insert(old, (1, 3, false), 1, 64);
        c.insert(c.epoch(), (2, 3, false), 2, 65);
        c.insert(c.epoch(), (3, 3, false), 3, 64);
        c.insert(c.epoch(), (3, 3, false), 4, 64);
        assert_eq!(c.get(&(3, 3, false)), Some(&3));
        assert_eq!(c.stats(), (1, 64, 0, 3));
    }

    #[test]
    fn streaming_churn_never_exceeds_budget_or_retains_stale_fifo_keys() {
        let mut c = DecodedCache::new(512);
        for i in 0..100_000u64 {
            c.insert(c.epoch(), (i, 3, false), i, 64);
            if i % 3 == 0 { c.forget(i, i + 1); }
            assert!(c.charge <= 512);
            assert_eq!(c.entries.len(), c.fifo.len());
        }
    }
}
