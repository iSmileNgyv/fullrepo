//! Commit graph builder: full and incremental. Facts and config files come from a `Source`, linking from a
//! `Linker`, so the algorithm is testable without a database or analyzers.

use super::{
    model::{BlobFacts, Definition, FileLinks, Lang, View, GRAPH_VERSION},
    store::{BuildStats, FileEntry, StoredGraph},
};
use crate::path_rules::changed_paths;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::Instant,
};

/// Project config files the linkers may read (contract `View::config`).
const CONFIG_NAMES: [&str; 6] = [
    "composer.json",
    "tsconfig.json",
    "jsconfig.json",
    "package.json",
    "Cargo.toml",
    "pyproject.toml",
];

pub(crate) enum FactState {
    Ready(Arc<BlobFacts>),
    /// The blob is not indexed yet.
    Pending,
    /// Binary, too large or unreadable: never analyzed.
    Skipped,
}

pub(crate) trait Source {
    /// State of every distinct (blob hash, language) in `wanted`.
    async fn facts(
        &self,
        wanted: &[(String, Lang)],
    ) -> anyhow::Result<HashMap<(String, Lang), FactState>>;
    /// Text of config blobs by hash; blobs that are not text are absent.
    async fn configs(&self, hashes: &[String]) -> anyhow::Result<HashMap<String, String>>;
}

pub(crate) trait Linker {
    fn link(&self, path: &str, lang: Lang, facts: &BlobFacts, view: &dyn View) -> FileLinks;
}

/// The analyzers of `lang.rs`.
pub(crate) struct Analyzers;

impl Linker for Analyzers {
    fn link(&self, path: &str, lang: Lang, facts: &BlobFacts, view: &dyn View) -> FileLinks {
        super::lang::link(path, lang, facts, view)
    }
}

pub(crate) type Files = BTreeMap<String, Option<String>>;

pub(crate) struct Base<'a> {
    pub graph: &'a StoredGraph,
    /// The base commit's snapshot.
    pub files: &'a Files,
}

pub(crate) struct Input<'a> {
    pub commit: &'a str,
    pub files: &'a Files,
    pub base: Option<Base<'a>>,
}

fn present(files: &Files) -> BTreeMap<String, &str> {
    files
        .iter()
        .filter_map(|(path, hash)| Some((path.clone(), hash.as_deref()?)))
        .collect()
}

fn is_config(path: &str) -> bool {
    CONFIG_NAMES.contains(&path.rsplit('/').next().unwrap_or(path))
}

struct BuildView<'a> {
    files: &'a Files,
    facts: HashMap<String, (Lang, BlobFacts)>,
    definitions: HashMap<(Lang, String), Vec<(String, u32)>>,
    namespaces: HashMap<(Lang, String), Vec<String>>,
    configs: HashMap<String, String>,
    config_paths: Vec<String>,
}

impl<'a> BuildView<'a> {
    fn new(
        files: &'a Files,
        entries: &BTreeMap<String, FileEntry>,
        configs: HashMap<String, String>,
        config_paths: Vec<String>,
    ) -> Self {
        let mut definitions: HashMap<(Lang, String), Vec<(String, u32)>> = HashMap::new();
        let mut namespaces: HashMap<(Lang, String), Vec<String>> = HashMap::new();
        let mut facts = HashMap::new();
        // BTreeMap order keeps every list sorted by path.
        for (path, entry) in entries {
            for (index, symbol) in entry.symbols.iter().enumerate() {
                definitions
                    .entry((entry.lang, symbol.name.clone()))
                    .or_default()
                    .push((path.clone(), index as u32));
            }
            if let Some(namespace) = &entry.namespace {
                namespaces
                    .entry((entry.lang, namespace.clone()))
                    .or_default()
                    .push(path.clone());
            }
            facts.insert(path.clone(), (entry.lang, entry.view_facts()));
        }
        Self {
            files,
            facts,
            definitions,
            namespaces,
            configs,
            config_paths,
        }
    }
}

impl View for BuildView<'_> {
    fn exists(&self, path: &str) -> bool {
        self.files.get(path).is_some_and(Option::is_some)
    }

    fn facts(&self, path: &str) -> Option<(Lang, &BlobFacts)> {
        self.facts.get(path).map(|(lang, facts)| (*lang, facts))
    }

    fn config(&self, path: &str) -> Option<&str> {
        self.configs.get(path).map(String::as_str)
    }

    fn config_paths(&self) -> &[String] {
        &self.config_paths
    }

    fn definitions(&self, lang: Lang, name: &str) -> Vec<Definition<'_>> {
        self.definitions
            .get(&(lang, name.to_owned()))
            .into_iter()
            .flatten()
            .map(|(path, symbol)| Definition {
                path,
                symbol: *symbol,
                namespace: self
                    .facts
                    .get(path)
                    .and_then(|(_, facts)| facts.namespace.as_deref()),
            })
            .collect()
    }

    fn namespace_files(&self, lang: Lang, namespace: &str) -> Vec<&str> {
        self.namespaces
            .get(&(lang, namespace.to_owned()))
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect()
    }
}

fn names(facts: &BlobFacts) -> impl Iterator<Item = &str> {
    facts.symbols.iter().map(|symbol| symbol.name.as_str())
}

pub(crate) async fn build<S: Source, L: Linker>(
    source: &S,
    linker: &L,
    input: Input<'_>,
) -> anyhow::Result<(StoredGraph, BuildStats)> {
    let started = Instant::now();
    let present_files = present(input.files);
    let supported: BTreeMap<&str, (&str, Lang)> = present_files
        .iter()
        .filter_map(|(path, hash)| Some((path.as_str(), (*hash, Lang::from_path(path)?))))
        .collect();
    let unsupported = (present_files.len() - supported.len()) as u32;

    // Files whose entry can be reused from the base graph, and the changed set.
    let mut changed: BTreeSet<String> = BTreeSet::new();
    let mut reusable: BTreeSet<&str> = BTreeSet::new();
    let mut stable_skipped: BTreeSet<&str> = BTreeSet::new();
    let mut old_names: HashSet<&str> = HashSet::new();
    let mut changed_namespaces: BTreeSet<Lang> = BTreeSet::new();
    if let Some(base) = &input.base {
        let before = present(base.files);
        changed.extend(changed_paths(&before, &present_files).map(str::to_owned));
        for path in &changed {
            if let Some(entry) = base.graph.files.get(path.as_str()) {
                old_names.extend(entry.symbols.iter().map(|symbol| symbol.name.as_str()));
                if entry.namespace.is_some() || entry.imports.iter().any(is_namespace_import) {
                    changed_namespaces.insert(entry.lang);
                }
            }
        }
        for path in supported.keys() {
            if changed.contains(*path) {
                continue;
            }
            if base.graph.files.contains_key(*path) {
                reusable.insert(path);
            } else if base.graph.skipped.iter().any(|skipped| skipped == path) {
                stable_skipped.insert(path);
            }
        }
    }
    // Everything that needs facts from the source: new, changed and previously pending files.
    let fresh: Vec<&str> = supported
        .keys()
        .copied()
        .filter(|path| !reusable.contains(path) && !stable_skipped.contains(path))
        .collect();
    let wanted = |paths: &[&str]| -> Vec<(String, Lang)> {
        let distinct: BTreeSet<(String, Lang)> = paths
            .iter()
            .map(|path| {
                let (hash, lang) = supported[path];
                (hash.to_owned(), lang)
            })
            .collect();
        distinct.into_iter().collect()
    };
    let mut states = source.facts(&wanted(&fresh)).await?;

    // Files that must be linked again although their own blob did not change.
    let mut relink: Vec<&str> = Vec::new();
    if let Some(base) = &input.base {
        let mut new_names: HashSet<&str> = HashSet::new();
        let changed_or_fresh: BTreeSet<&str> = changed
            .iter()
            .map(String::as_str)
            .chain(fresh.iter().copied())
            .collect();
        for path in &fresh {
            let (hash, lang) = supported[path];
            if let Some(FactState::Ready(facts)) = states.get(&(hash.to_owned(), lang)) {
                new_names.extend(names(facts));
                if facts.namespace.is_some() || facts.imports.iter().any(is_namespace_import) {
                    changed_namespaces.insert(lang);
                }
            }
        }
        let changed_names: HashSet<&str> = old_names.union(&new_names).copied().collect();
        for path in &reusable {
            let entry = &base.graph.files[*path];
            let links = &entry.links;
            let namespace_sensitive = changed_namespaces.contains(&entry.lang)
                && (entry.namespace.is_some() || entry.imports.iter().any(is_namespace_import));
            if namespace_sensitive
                || links
                    .deps_paths
                    .iter()
                    .any(|dep| changed_or_fresh.contains(dep.as_str()))
                || links
                    .deps_names
                    .iter()
                    .any(|name| changed_names.contains(name.as_str()))
            {
                relink.push(path);
            }
        }
        let more = source.facts(&wanted(&relink)).await?;
        states.extend(more);
    }

    // Entries of the new commit (links of the files to relink are filled in below).
    let mut entries: BTreeMap<String, FileEntry> = BTreeMap::new();
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    let mut to_link: Vec<&str> = Vec::new();
    for (path, (hash, lang)) in &supported {
        if reusable.contains(path) {
            let entry = &input.base.as_ref().unwrap().graph.files[*path];
            entries.insert((*path).to_owned(), entry.clone());
        } else if stable_skipped.contains(path) {
            skipped.push((*path).to_owned());
        } else {
            match states.get(&((*hash).to_owned(), *lang)) {
                Some(FactState::Ready(facts)) => {
                    entries.insert(
                        (*path).to_owned(),
                        FileEntry::new(hash, *lang, facts, FileLinks::default()),
                    );
                    to_link.push(path);
                }
                Some(FactState::Skipped) => skipped.push((*path).to_owned()),
                Some(FactState::Pending) | None => pending.push((*path).to_owned()),
            }
        }
    }
    to_link.extend(relink.iter().copied());

    let config_paths: Vec<String> = present_files
        .keys()
        .filter(|path| is_config(path))
        .cloned()
        .collect();
    let config_hashes: Vec<String> = config_paths
        .iter()
        .map(|path| present_files[path.as_str()].to_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let by_hash = source.configs(&config_hashes).await?;
    let configs = config_paths
        .iter()
        .filter_map(|path| {
            Some((
                path.clone(),
                by_hash.get(present_files[path.as_str()])?.clone(),
            ))
        })
        .collect();
    let view = BuildView::new(input.files, &entries, configs, config_paths);

    let relinked = to_link.len();
    for (count, path) in to_link.into_iter().enumerate() {
        let (hash, lang) = supported[path];
        // Reduced facts (no references) are enough for files that were not freshly extracted only
        // when the file is relinked from the base graph; those were loaded above as well.
        let Some(FactState::Ready(facts)) = states.get(&(hash.to_owned(), lang)) else {
            continue;
        };
        let links = linker.link(path, lang, facts, &view);
        entries.get_mut(path).unwrap().links = links;
        if count % 64 == 63 {
            tokio::task::yield_now().await;
        }
    }

    let stored = StoredGraph {
        version: GRAPH_VERSION,
        commit: input.commit.to_owned(),
        files: entries,
        pending,
        skipped,
        unsupported,
    };
    let stats = BuildStats {
        files: supported.len(),
        analyzed: stored.files.len(),
        pending: stored.pending.len(),
        edges: stored
            .files
            .values()
            .map(|entry| entry.links.edges.len())
            .sum(),
        bytes: 0,
        millis: started.elapsed().as_millis(),
        relinked,
    };
    Ok((stored, stats))
}

fn is_namespace_import(import: &super::model::ImportFact) -> bool {
    matches!(import.kind, super::model::ImportKind::Namespace)
}
