//! Stored commit graph and its in-memory form with derived indexes.

use super::model::{BlobFacts, Confidence, DynamicFact, FileLinks, ImportFact, Lang, SymbolFact};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    mem::size_of,
    sync::{
        atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed},
        Arc,
    },
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct StoredGraph {
    pub version: i32,
    pub commit: String,
    /// Analyzed files only.
    pub files: BTreeMap<String, FileEntry>,
    /// Supported files whose blob is not indexed yet (the graph is partial).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    /// Supported files that cannot be analyzed: binary, too large or unreadable blob.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// Files of languages without an analyzer.
    pub unsupported: u32,
    /// Supported files that `.gitattributes` marks `linguist-generated` (not analyzed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated: Vec<String>,
}

impl StoredGraph {}

#[cfg(test)]
impl StoredGraph {
    pub fn empty(commit: &str) -> Self {
        Self {
            version: super::model::GRAPH_VERSION,
            commit: commit.to_owned(),
            ..Self::default()
        }
    }
}

/// Everything the graph keeps about one analyzed file. `symbols`, `imports`, `namespace`, `dynamic`
/// and `truncated` are the blob's facts without `refs`: other files are linked against these.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct FileEntry {
    pub hash: String,
    pub lang: Lang,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<SymbolFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<ImportFact>,
    pub links: FileLinks,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic: Vec<DynamicFact>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

impl FileEntry {
    pub fn new(hash: &str, lang: Lang, facts: &BlobFacts, links: FileLinks) -> Self {
        Self {
            hash: hash.to_owned(),
            lang,
            symbols: facts.symbols.clone(),
            namespace: facts.namespace.clone(),
            imports: facts.imports.clone(),
            links,
            dynamic: facts.dynamic.clone(),
            truncated: facts.truncated,
        }
    }

    /// The facts as other files see them (no references).
    pub fn view_facts(&self) -> BlobFacts {
        BlobFacts {
            symbols: self.symbols.clone(),
            imports: self.imports.clone(),
            refs: Vec::new(),
            dynamic: self.dynamic.clone(),
            namespace: self.namespace.clone(),
            truncated: self.truncated,
        }
    }
}

pub fn confidence_name(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::Exact => "exact",
        Confidence::Resolved => "resolved",
        Confidence::Candidate => "candidate",
    }
}

#[derive(Clone, Debug, Default)]
pub struct BuildStats {
    pub files: usize,
    pub analyzed: usize,
    pub pending: usize,
    pub edges: usize,
    pub bytes: usize,
    pub millis: u128,
    pub relinked: usize,
}

impl BuildStats {
    pub fn json(&self) -> Value {
        json!({"files":self.files,"analyzed":self.analyzed,"pending":self.pending,"edges":self.edges,
            "bytes":self.bytes,"millis":self.millis,"relinked":self.relinked})
    }
}

pub struct Incoming {
    pub from: String,
    /// Index into the source file's `links.edges`.
    pub edge: u32,
}

/// A loaded graph. Never holds permissions: callers filter paths per request.
pub struct Graph {
    pub stored: StoredGraph,
    pub built_from: Option<String>,
    pub stats: Value,
    /// to_path -> edges that point at it, in (from path, edge index) order.
    incoming: HashMap<String, Vec<Incoming>>,
    weight: usize,
    live: Arc<AtomicUsize>,
    touched: AtomicI64,
}

impl Graph {
    /// `encoded_len` is the size of the uncompressed JSON form, used to estimate the memory weight.
    pub fn new(
        stored: StoredGraph,
        built_from: Option<String>,
        stats: Value,
        encoded_len: usize,
        live: &Arc<AtomicUsize>,
    ) -> Self {
        let mut incoming: HashMap<String, Vec<Incoming>> = HashMap::new();
        let mut edges = 0;
        for (path, entry) in &stored.files {
            for (index, edge) in entry.links.edges.iter().enumerate() {
                incoming
                    .entry(edge.to_path.clone())
                    .or_default()
                    .push(Incoming {
                        from: path.clone(),
                        edge: index as u32,
                    });
                edges += 1;
            }
        }
        // The parsed form is several times the JSON size; the reverse index adds a path per edge.
        let weight = size_of::<Self>() + encoded_len * 3 + edges * (size_of::<Incoming>() + 64);
        live.fetch_add(weight, Relaxed);
        Self {
            stored,
            built_from,
            stats,
            incoming,
            weight,
            live: Arc::clone(live),
            touched: AtomicI64::new(chrono::Utc::now().timestamp()),
        }
    }

    pub fn weight(&self) -> usize {
        self.weight
    }

    pub fn incoming(&self, path: &str) -> &[Incoming] {
        self.incoming.get(path).map_or(&[], Vec::as_slice)
    }

    /// True at most once a minute: the caller then records `last_used_at`.
    pub fn should_touch(&self) -> bool {
        let now = chrono::Utc::now().timestamp();
        let last = self.touched.load(Relaxed);
        now - last >= 60
            && self
                .touched
                .compare_exchange(last, now, Relaxed, Relaxed)
                .is_ok()
    }

    pub fn commit(&self) -> &str {
        &self.stored.commit
    }

    pub fn is_partial(&self) -> bool {
        !self.stored.pending.is_empty()
    }

    pub fn entry(&self, path: &str) -> Option<&FileEntry> {
        self.stored.files.get(path)
    }

    /// `Class.method` for methods, the plain name otherwise.
    pub fn symbol_name(entry: &FileEntry, index: u32) -> String {
        let Some(symbol) = entry.symbols.get(index as usize) else {
            return String::new();
        };
        match symbol
            .container
            .and_then(|container| entry.symbols.get(container as usize))
        {
            Some(container) => format!("{}.{}", container.name, symbol.name),
            None => symbol.name.clone(),
        }
    }

    pub fn languages(&self) -> BTreeSet<&'static str> {
        self.stored
            .files
            .values()
            .map(|entry| entry.lang.as_str())
            .collect()
    }

    /// Whether the file is known to the graph but has no analysis (pending, skipped).
    pub fn not_analyzed(&self, path: &str) -> Option<&'static str> {
        if self.stored.pending.iter().any(|pending| pending == path) {
            Some("pending")
        } else if self.stored.skipped.iter().any(|skipped| skipped == path) {
            Some("skipped")
        } else if self
            .stored
            .generated
            .iter()
            .any(|generated| generated == path)
        {
            Some("generated")
        } else {
            None
        }
    }

    pub fn coverage(&self) -> Value {
        let stored = &self.stored;
        let analyzed = stored.files.len();
        let truncated = stored
            .files
            .values()
            .filter(|entry| entry.truncated)
            .count();
        json!({"files":analyzed + stored.pending.len() + stored.skipped.len(),
            "analyzed":analyzed,"pending":stored.pending.len(),"skipped":stored.skipped.len(),
            "unsupported":stored.unsupported,"generated":stored.generated.len(),"truncated":truncated,
            "languages":self.languages().into_iter().collect::<Vec<_>>(),
            "graph":if self.is_partial() { "partial" } else { "ready" }})
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        self.live.fetch_sub(self.weight, Relaxed);
    }
}

/// zstd(serde_json). Returns the encoded bytes and the uncompressed length.
pub fn encode(stored: &StoredGraph) -> anyhow::Result<(Vec<u8>, usize)> {
    let json = serde_json::to_vec(stored)?;
    Ok((zstd::encode_all(json.as_slice(), 3)?, json.len()))
}

pub fn decode(data: &[u8]) -> anyhow::Result<(StoredGraph, usize)> {
    let json = zstd::decode_all(data)?;
    Ok((serde_json::from_slice(&json)?, json.len()))
}
