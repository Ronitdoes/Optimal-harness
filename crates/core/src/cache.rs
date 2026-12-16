//! Small process-local LRU for compiled, immutable inputs. Never cache a grant,
//! credential, file handle, file result or authorization decision.
use std::{
    collections::VecDeque,
    sync::{Arc, LazyLock, Mutex},
};
static BUDGET: LazyLock<usize> = LazyLock::new(|| {
    std::env::var("OPTIMAL_CACHE_MIB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(64)
        .min(1024)
        * 1024
        * 1024
});

pub struct Cache<K, V> {
    share: usize,
    entries: Mutex<VecDeque<(K, Arc<V>, usize)>>,
}
impl<K: PartialEq, V> Cache<K, V> {
    /// Shares are percentages of the common budget. The entry count also
    /// bounds lookup time when many small, unique inputs arrive.
    pub const fn new(share: usize) -> Self {
        Self {
            share,
            entries: Mutex::new(VecDeque::new()),
        }
    }
    pub fn get(&self, key: &K) -> Option<Arc<V>> {
        let mut entries = self.entries.lock().ok()?;
        let index = entries.iter().position(|(k, _, _)| k == key)?;
        let entry = entries.remove(index)?;
        let value = entry.1.clone();
        entries.push_front(entry);
        crate::perf::CACHE_HITS.add(1);
        Some(value)
    }
    pub fn insert(&self, key: K, value: V, weight: usize) -> Arc<V> {
        let value = Arc::new(value);
        let capacity = *BUDGET / 100 * self.share;
        if weight > capacity || capacity == 0 {
            return value;
        }
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|(k, _, _)| k != &key);
            let mut used = entries.iter().map(|entry| entry.2).sum::<usize>();
            while used + weight > capacity || entries.len() >= 128 {
                let Some((_, _, old)) = entries.pop_back() else {
                    break;
                };
                used -= old;
            }
            entries.push_front((key, value.clone(), weight));
        }
        value
    }
}

#[test]
fn capacity_and_lru_eviction() {
    let c = Cache::new(100);
    let weight = *BUDGET / 100 * 50;
    if weight == 0 {
        return;
    }
    c.insert(1, 1, weight);
    c.insert(2, 2, weight);
    c.get(&1);
    c.insert(3, 3, weight);
    assert!(c.get(&1).is_some());
    assert!(c.get(&2).is_none());
    assert!(c.get(&3).is_some());
}
