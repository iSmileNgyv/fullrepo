//! Weighted LRU of loaded graphs, keyed by (repository id, commit id). Holds no permissions.

use super::store::Graph;
use crate::config;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc, Mutex,
    },
};

pub(crate) type Key = (i64, String);

#[derive(Default)]
struct Entries {
    lru: VecDeque<(Key, Arc<Graph>)>,
    hits: u64,
    misses: u64,
    evictions: u64,
    oversize_rejections: u64,
}

pub(crate) struct GraphCache {
    entries: Mutex<Entries>,
    limits: config::GraphCache,
    live_bytes: Arc<AtomicUsize>,
}

impl GraphCache {
    pub(crate) fn new(limits: &config::GraphCache) -> Self {
        Self {
            entries: Mutex::default(),
            limits: limits.clone(),
            live_bytes: Arc::default(),
        }
    }

    /// Shared by every graph this cache's owner creates, so evicted graphs still in use stay counted.
    pub(crate) fn live_bytes(&self) -> &Arc<AtomicUsize> {
        &self.live_bytes
    }

    pub(crate) fn get(&self, repo: i64, commit: &str) -> Option<Arc<Graph>> {
        let key = (repo, commit.to_owned());
        let mut entries = self.entries.lock().unwrap();
        let Some(index) = entries.lru.iter().position(|(cached, _)| *cached == key) else {
            entries.misses += 1;
            return None;
        };
        let entry = entries.lru.remove(index).unwrap();
        let graph = Arc::clone(&entry.1);
        entries.lru.push_front(entry);
        entries.hits += 1;
        Some(graph)
    }

    /// Oversize graphs are never cached. Replaces a previous graph for the same key.
    pub(crate) fn admit(&self, repo: i64, graph: &Arc<Graph>) {
        let key = (repo, graph.commit().to_owned());
        let mut entries = self.entries.lock().unwrap();
        entries.lru.retain(|(cached, _)| *cached != key);
        if graph.weight() > self.limits.max_bytes {
            entries.oversize_rejections += 1;
            tracing::info!(repository_id = repo, commit_id = %key.1, weight = graph.weight(),
                max_bytes = self.limits.max_bytes, "oversize graph");
            return;
        }
        if self.limits.max_entries == 0 {
            return;
        }
        let mut evicted = Vec::new();
        let mut live = self.live_bytes.load(Relaxed);
        // Graphs still referenced by a request would stay live if dropped here, so only
        // reclaim entries for which the cache owns the last Arc.
        for index in (0..entries.lru.len()).rev() {
            if live <= self.limits.max_bytes && entries.lru.len() < self.limits.max_entries {
                break;
            }
            if Arc::strong_count(&entries.lru[index].1) == 1 {
                let (_, old) = entries.lru.remove(index).unwrap();
                live = live.saturating_sub(old.weight());
                evicted.push(old);
            }
        }
        entries.evictions += evicted.len() as u64;
        if live <= self.limits.max_bytes && entries.lru.len() < self.limits.max_entries {
            entries.lru.push_front((key, Arc::clone(graph)));
        }
        drop(entries);
        drop(evicted);
    }

    pub(crate) fn metrics(&self) -> Value {
        let entries = self.entries.lock().unwrap();
        json!({
            "hits": entries.hits, "misses": entries.misses, "evictions": entries.evictions,
            "oversize_rejections": entries.oversize_rejections,
            "entries": entries.lru.len(),
            "cached_bytes": entries.lru.iter().map(|(_, graph)| graph.weight()).sum::<usize>(),
            "live_bytes": self.live_bytes.load(Relaxed),
            "max_entries": self.limits.max_entries, "max_bytes": self.limits.max_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::store::StoredGraph;

    fn graph(cache: &GraphCache, commit: &str, encoded_len: usize) -> Arc<Graph> {
        let stored = StoredGraph::empty(commit);
        Arc::new(Graph::new(
            stored,
            None,
            json!({}),
            encoded_len,
            cache.live_bytes(),
        ))
    }

    fn limits(max_entries: usize, max_bytes: usize) -> config::GraphCache {
        config::GraphCache {
            max_entries,
            max_bytes,
        }
    }

    #[test]
    fn evicts_the_least_recently_used_entry_and_counts_hits() {
        let cache = GraphCache::new(&limits(2, usize::MAX));
        for commit in ["a", "b"] {
            cache.admit(1, &graph(&cache, commit, 10));
        }
        assert!(cache.get(1, "a").is_some());
        cache.admit(1, &graph(&cache, "c", 10));
        assert!(cache.get(1, "b").is_none(), "b was the least recently used");
        assert!(cache.get(1, "a").is_some() && cache.get(1, "c").is_some());
        let metrics = cache.metrics();
        assert_eq!(
            (metrics["entries"].as_u64(), metrics["evictions"].as_u64()),
            (Some(2), Some(1))
        );
        assert_eq!(
            (metrics["hits"].as_u64(), metrics["misses"].as_u64()),
            (Some(3), Some(1))
        );
    }

    #[test]
    fn keys_include_the_repository() {
        let cache = GraphCache::new(&limits(4, usize::MAX));
        cache.admit(1, &graph(&cache, "same", 10));
        assert!(cache.get(2, "same").is_none());
        assert!(cache.get(1, "same").is_some());
    }

    #[test]
    fn oversize_graphs_are_not_cached_and_live_bytes_follow_drops() {
        let cache = GraphCache::new(&limits(4, 1000));
        let big = graph(&cache, "big", 100_000);
        cache.admit(1, &big);
        assert!(cache.get(1, "big").is_none());
        assert_eq!(cache.metrics()["oversize_rejections"], 1);
        let live = cache.live_bytes().load(Relaxed);
        assert!(live >= big.weight());
        drop(big);
        assert_eq!(cache.live_bytes().load(Relaxed), 0);
    }

    #[test]
    fn graphs_in_use_are_not_evicted() {
        let cache = GraphCache::new(&limits(1, usize::MAX));
        let first = graph(&cache, "a", 10);
        cache.admit(1, &first);
        let first_in_use = cache.get(1, "a").unwrap();
        cache.admit(1, &graph(&cache, "b", 10));
        // `a` is still referenced, so the cache keeps it and declines `b` instead of leaking bytes.
        assert!(cache.get(1, "a").is_some());
        drop((first, first_in_use));
    }
}
