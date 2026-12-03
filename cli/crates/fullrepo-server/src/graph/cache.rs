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
