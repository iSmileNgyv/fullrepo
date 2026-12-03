//! Commit graph builder: full and incremental. Facts and config files come from a `Source`, linking from a
//! `Linker`, so the algorithm is testable without a database or analyzers.

use super::{
    lang::{config_projection, namespace_dep},
    model::{BlobFacts, Definition, FileLinks, Lang, SymbolFact, View, GRAPH_VERSION},
    store::{BuildStats, FileEntry, StoredGraph},
};
use crate::{
    generated::{is_attributes, Generated},
    path_rules::changed_paths,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

/// Why a build stopped before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Aborted {
    Cancelled,
    Timeout,
}

impl std::fmt::Display for Aborted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "graph build cancelled",
            Self::Timeout => "graph build exceeded fullrepo.graph.max-build-ms",
        })
    }
}

impl std::error::Error for Aborted {}

/// Cancellation signal and deadline that the CPU-bound loops of a build check between files.
#[derive(Clone, Default)]
pub(crate) struct Control {
    cancel: CancellationToken,
    deadline: Option<Instant>,
    /// Test hook (`fullrepo.graph.debug-link-delay-ms`): blocking pause per linked file.
    link_delay: Duration,
}

impl Control {
    pub fn new(cancel: CancellationToken, deadline: Instant, link_delay: Duration) -> Self {
        Self {
            cancel,
            deadline: Some(deadline),
            link_delay,
        }
    }

    pub fn check(&self) -> Result<(), Aborted> {
        if self.cancel.is_cancelled() {
            return Err(Aborted::Cancelled);
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(Aborted::Timeout);
        }
        Ok(())
    }
}

/// Project config files the linkers may read (contract `View::config`).
const CONFIG_NAMES: [&str; 6] = [
    "composer.json",
    "tsconfig.json",
    "jsconfig.json",
    "package.json",
    "Cargo.toml",
    "pyproject.toml",
];

#[derive(Clone)]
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
    /// Config blobs by hash: their text, None when indexed as not text; absent while not indexed.
    async fn configs(&self, hashes: &[String]) -> anyhow::Result<HashMap<String, Option<String>>>;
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
    pub control: &'a Control,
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

/// Files linked between two yields (and two blocking-section hand-offs).
const LINK_CHUNK: usize = 8;

/// Runs CPU-bound work so that it does not take the async runtime's I/O driver and signal handling
/// with it (on a multi-thread runtime; a current-thread runtime just runs it).
fn cpu_bound<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

pub(crate) async fn build<S: Source, L: Linker>(
    source: &S,
    linker: &L,
    input: Input<'_>,
) -> anyhow::Result<(StoredGraph, BuildStats)> {
    let started = Instant::now();
    let present_files = present(input.files);

    // Config files for the linkers and `.gitattributes` files for the generated-file rules.
    let config_paths: Vec<String> = present_files
        .keys()
        .filter(|path| is_config(path))
        .cloned()
        .collect();
    let attribute_paths: Vec<&String> = present_files
        .keys()
        .filter(|path| is_attributes(path))
        .collect();
    // The base commit's version of each changed config file, to tell whether the edit matters.
    let base_files = input.base.as_ref().map(|base| present(base.files));
    let previous_configs = base_files.iter().flatten().filter(|(path, hash)| {
        is_config(path) && present_files.get(*path).is_some_and(|now| now != *hash)
    });
    let config_hashes: Vec<String> = config_paths
        .iter()
        .chain(attribute_paths.iter().copied())
        .map(|path| present_files[path.as_str()].to_owned())
        .chain(previous_configs.map(|(_, hash)| (*hash).to_owned()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let by_hash = source.configs(&config_hashes).await?;
    let text = |path: &str| by_hash.get(present_files[path]);
    let configs: HashMap<String, String> = config_paths
        .iter()
        .filter_map(|path| Some((path.clone(), text(path)?.clone()?)))
        .collect();
    // An attributes file that is not indexed yet keeps the graph partial until it is.
    let pending_attributes: Vec<String> = attribute_paths
        .iter()
        .filter(|path| text(path).is_none())
        .map(|path| (*path).clone())
        .collect();
    let rules = Generated::parse(
        attribute_paths
            .iter()
            .filter_map(|path| Some((path.as_str(), text(path)?.as_deref()?))),
    );
    let mut generated = Vec::new();
    let mut unsupported = 0;
    let mut supported: BTreeMap<&str, (&str, Lang)> = BTreeMap::new();
    for (path, hash) in &present_files {
        match Lang::from_path(path) {
            None => unsupported += 1,
            Some(_) if rules.matches(path) => generated.push(path.clone()),
            Some(lang) => {
                supported.insert(path.as_str(), (*hash, lang));
            }
        }
    }
    // Other generated files mean other files in the graph: build it from scratch.
    let base = input
        .base
        .as_ref()
        .filter(|base| base.graph.generated == generated);

    // Files whose entry can be reused from the base graph, and the changed set.
    let mut changed: BTreeSet<String> = BTreeSet::new();
    let mut reusable: BTreeSet<&str> = BTreeSet::new();
    let mut stable_skipped: BTreeSet<&str> = BTreeSet::new();
    if let Some(base) = base {
        let before = present(base.files);
        changed.extend(changed_paths(&before, &present_files).map(str::to_owned));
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
    input.control.check()?;

    // Files that must be linked again although their own blob did not change.
    let mut relink: Vec<&str> = Vec::new();
    if let Some(base) = base {
        let mut changed_names: HashSet<String> = HashSet::new();
        let mut invisible: BTreeSet<&str> = BTreeSet::new();
        // A config edit that leaves what the linkers read unchanged relinks nothing.
        let link_relevant = |path: &str| {
            let text = |files: Option<&BTreeMap<String, &str>>| {
                by_hash.get(*files?.get(path)?)?.as_deref()
            };
            let (Some(old), Some(new)) = (text(base_files.as_ref()), text(Some(&present_files)))
            else {
                return true;
            };
            config_projection(path, old).is_none_or(|old| Some(old) != config_projection(path, new))
        };
        let mut changed_or_fresh: BTreeSet<&str> = changed
            .iter()
            .map(String::as_str)
            .filter(|path| !is_config(path) || link_relevant(path))
            .chain(fresh.iter().copied())
            .collect();
        for path in &changed_or_fresh.clone() {
            let old = base.graph.files.get(*path);
            let new = supported.get(*path).and_then(|(hash, lang)| {
                match states.get(&((*hash).to_owned(), *lang)) {
                    Some(FactState::Ready(facts)) => Some(facts),
                    _ => None,
                }
            });
            // Other files see only a file's symbols, imports and namespace: when those are the
            // same, nobody needs to be linked again because of this file.
            if let (Some(old), Some(new)) = (old, new) {
                let seen = old.view_facts();
                if seen.symbols == new.symbols
                    && seen.imports == new.imports
                    && seen.namespace == new.namespace
                    && seen.dynamic == new.dynamic
                    && seen.truncated == new.truncated
                {
                    changed_or_fresh.remove(path);
                    invisible.insert(path);
                    continue;
                }
            }
            changed_definitions(
                old.map(|entry| (entry.symbols.as_slice(), entry.namespace.as_deref())),
                new.map(|facts| (facts.symbols.as_slice(), facts.namespace.as_deref())),
                &mut changed_names,
            );
        }
        // Config files added or removed (content changes are covered by `deps_paths`).
        let before = present(base.files);
        let scan_names: HashSet<&str> = changed
            .iter()
            .map(String::as_str)
            .filter(|path| {
                is_config(path) && before.contains_key(*path) != present_files.contains_key(*path)
            })
            .filter_map(|path| path.rsplit('/').next())
            .collect();
        for path in &reusable {
            let links = &base.graph.files[*path].links;
            if links
                .deps_paths
                .iter()
                .any(|dep| changed_or_fresh.contains(dep.as_str()))
                || links
                    .deps_names
                    .iter()
                    .any(|name| changed_names.contains(name))
                || links
                    .deps_scans
                    .iter()
                    .any(|name| scan_names.contains(name.as_str()))
            {
                relink.push(path);
            }
        }
        let more = source.facts(&wanted(&relink)).await?;
        input.control.check()?;
        states.extend(more);
    }

    // Entries of the new commit (links of the files to relink are filled in below).
    let mut entries: BTreeMap<String, FileEntry> = BTreeMap::new();
    let mut pending = Vec::new();
    let mut skipped = Vec::new();
    let mut to_link: Vec<&str> = Vec::new();
    for (path, (hash, lang)) in &supported {
        if reusable.contains(path) {
            let entry = &base.unwrap().graph.files[*path];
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
    pending.extend(pending_attributes);

    let view = BuildView::new(input.files, &entries, configs, config_paths);

    let relinked = to_link.len();
    for chunk in to_link.chunks(LINK_CHUNK) {
        // Reduced facts (no references) are enough for files that were not freshly extracted only
        // when the file is relinked from the base graph; those were loaded above as well.
        cpu_bound(|| {
            for &path in chunk {
                input.control.check()?;
                let (hash, lang) = supported[path];
                let Some(FactState::Ready(facts)) = states.get(&(hash.to_owned(), lang)) else {
                    continue;
                };
                if !input.control.link_delay.is_zero() {
                    std::thread::sleep(input.control.link_delay);
                }
                let links = linker.link(path, lang, facts, &view);
                entries.get_mut(path).unwrap().links = links;
            }
            Ok::<(), Aborted>(())
        })?;
        tokio::task::yield_now().await;
    }

    let stored = StoredGraph {
        version: GRAPH_VERSION,
        commit: input.commit.to_owned(),
        files: entries,
        pending,
        skipped,
        unsupported,
        generated,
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

/// Adds the names whose definitions differ between two versions of a file. Other files look a
/// definition up by name and see its kind, container and export flag, and the file's namespace;
/// a moved or renumbered definition reaches the files that link to it through `deps_paths`.
fn changed_definitions(
    old: Option<(&[SymbolFact], Option<&str>)>,
    new: Option<(&[SymbolFact], Option<&str>)>,
    changed: &mut HashSet<String>,
) {
    type Shapes<'a> = BTreeMap<&'a str, Vec<(&'a str, bool, Option<&'a str>)>>;
    fn shapes<'a>(symbols: &'a [SymbolFact]) -> Shapes<'a> {
        let mut shapes: Shapes<'a> = BTreeMap::new();
        for symbol in symbols {
            let container = symbol
                .container
                .and_then(|i| symbols.get(i as usize))
                .map(|c| c.name.as_str());
            shapes.entry(&symbol.name).or_default().push((
                &symbol.kind,
                symbol.exported,
                container,
            ));
        }
        shapes
    }
    let (old_ns, new_ns) = (old.and_then(|(_, ns)| ns), new.and_then(|(_, ns)| ns));
    let old = old.map_or_else(Shapes::new, |(symbols, _)| shapes(symbols));
    let new = new.map_or_else(Shapes::new, |(symbols, _)| shapes(symbols));
    for name in old.keys().chain(new.keys()) {
        if old_ns != new_ns || old.get(name) != new.get(name) {
            changed.insert((*name).to_owned());
        }
    }
    if old_ns != new_ns {
        changed.extend(old_ns.into_iter().chain(new_ns).map(namespace_dep));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::model::{
        Ambiguous, Confidence, Edge, ImportFact, ImportKind, ImportLink, ImportedName, RefFact,
        RefKind, SymbolFact,
    };

    /// Facts by "hash", which the tests derive from the file's name and version.
    #[derive(Default)]
    struct Memory {
        facts: HashMap<String, FactState>,
        configs: HashMap<String, String>,
    }

    impl Source for Memory {
        async fn facts(
            &self,
            wanted: &[(String, Lang)],
        ) -> anyhow::Result<HashMap<(String, Lang), FactState>> {
            Ok(wanted
                .iter()
                .map(|(hash, lang)| {
                    let state = self.facts.get(hash).cloned().unwrap_or(FactState::Pending);
                    ((hash.clone(), *lang), state)
                })
                .collect())
        }

        async fn configs(
            &self,
            hashes: &[String],
        ) -> anyhow::Result<HashMap<String, Option<String>>> {
            Ok(hashes
                .iter()
                .filter_map(|hash| Some((hash.clone(), Some(self.configs.get(hash)?.clone()))))
                .collect())
        }
    }

    /// A small linker with the same observable behavior as the real ones: imports resolve to files
    /// (an `@/` prefix is rewritten by `package.json`), named imports bind to definitions of the
    /// target, other references are candidates when the name is defined once elsewhere.
    struct Toy;

    impl Linker for Toy {
        fn link(&self, path: &str, lang: Lang, facts: &BlobFacts, view: &dyn View) -> FileLinks {
            let mut links = FileLinks::default();
            let mut deps_paths = BTreeSet::new();
            let mut deps_names = BTreeSet::new();
            let mut bound: HashMap<&str, (String, u32)> = HashMap::new();
            for import in &facts.imports {
                let mut target = import.spec.clone();
                if let Some(rest) = import.spec.strip_prefix("@/") {
                    deps_paths.insert("package.json".to_owned());
                    let prefix = view.config("package.json").unwrap_or("").trim().to_owned();
                    target = format!("{prefix}{rest}");
                }
                deps_paths.insert(target.clone());
                if !view.exists(&target) {
                    links.imports.push(ImportLink::Unresolved);
                    continue;
                }
                links.imports.push(ImportLink::Exact {
                    paths: vec![target.clone()],
                });
                links.edges.push(Edge {
                    from_symbol: None,
                    line: import.line,
                    kind: "import".into(),
                    to_path: target.clone(),
                    to_symbol: None,
                    confidence: Confidence::Exact,
                });
                if let Some((_, other)) = view.facts(&target) {
                    for name in &import.names {
                        if let Some(index) = other.symbols.iter().position(|s| s.name == name.name)
                        {
                            bound.insert(
                                name.alias.as_deref().unwrap_or(&name.name),
                                (target.clone(), index as u32),
                            );
                        }
                    }
                }
            }
            for reference in &facts.refs {
                if facts.symbols.iter().any(|s| s.name == reference.name) {
                    continue;
                }
                if let Some((target, symbol)) = bound.get(reference.name.as_str()) {
                    links.edges.push(Edge {
                        from_symbol: reference.in_symbol,
                        line: reference.line,
                        kind: "call".into(),
                        to_path: target.clone(),
                        to_symbol: Some(*symbol),
                        confidence: Confidence::Resolved,
                    });
                    continue;
                }
                deps_names.insert(reference.name.clone());
                let definitions: Vec<_> = view
                    .definitions(lang, &reference.name)
                    .into_iter()
                    .filter(|definition| definition.path != path)
                    .collect();
                match definitions.as_slice() {
                    [] => {}
                    [one] => links.edges.push(Edge {
                        from_symbol: reference.in_symbol,
                        line: reference.line,
                        kind: "call".into(),
                        to_path: one.path.to_owned(),
                        to_symbol: Some(one.symbol),
                        confidence: Confidence::Candidate,
                    }),
                    many => links.ambiguous.push(Ambiguous {
                        name: reference.name.clone(),
                        line: reference.line,
                        definitions: many.len() as u32,
                    }),
                }
            }
            links.deps_paths = deps_paths.into_iter().collect();
            links.deps_names = deps_names.into_iter().collect();
            links
        }
    }

    fn symbol(name: &str, line: u32) -> SymbolFact {
        SymbolFact {
            name: name.into(),
            kind: "function".into(),
            line,
            end_line: line + 2,
            exported: true,
            container: None,
            default_export: false,
        }
    }

    fn import(spec: &str, names: &[&str]) -> ImportFact {
        ImportFact {
            spec: spec.into(),
            kind: ImportKind::Module,
            names: names
                .iter()
                .map(|name| ImportedName {
                    name: (*name).into(),
                    alias: None,
                })
                .collect(),
            glob: false,
            line: 1,
        }
    }

    fn call(name: &str, in_symbol: Option<u32>) -> RefFact {
        RefFact {
            name: name.into(),
            qualifier: None,
            kind: RefKind::Call,
            line: 3,
            in_symbol,
        }
    }

    /// A tiny project that the scenarios below edit.
    #[derive(Clone, Default)]
    struct World {
        files: Files,
        facts: HashMap<String, BlobFacts>,
        configs: HashMap<String, String>,
    }

    impl World {
        fn put(&mut self, path: &str, version: u32, facts: BlobFacts) {
            let hash = format!("{path}@{version}");
            self.files.insert(path.into(), Some(hash.clone()));
            self.facts.insert(hash, facts);
        }

        fn config(&mut self, path: &str, content: &str, version: u32) {
            let hash = format!("{path}@{version}");
            self.files.insert(path.into(), Some(hash.clone()));
            self.configs.insert(hash, content.into());
        }

        fn remove(&mut self, path: &str) {
            self.files.remove(path);
        }

        fn source(&self, pending: &[&str]) -> Memory {
            Memory {
                facts: self
                    .facts
                    .iter()
                    .filter(|(hash, _)| {
                        !pending
                            .iter()
                            .any(|path| hash.starts_with(&format!("{path}@")))
                    })
                    .map(|(hash, facts)| (hash.clone(), FactState::Ready(Arc::new(facts.clone()))))
                    .collect(),
                configs: self.configs.clone(),
            }
        }
    }

    fn facts(symbols: &[(&str, u32)], imports: Vec<ImportFact>, refs: Vec<RefFact>) -> BlobFacts {
        BlobFacts {
            symbols: symbols
                .iter()
                .map(|(name, line)| symbol(name, *line))
                .collect(),
            imports,
            refs,
            ..BlobFacts::default()
        }
    }

    async fn full(world: &World, commit: &str, pending: &[&str]) -> (StoredGraph, BuildStats) {
        build(
            &world.source(pending),
            &Toy,
            Input {
                commit,
                files: &world.files,
                base: None,
                control: &Control::default(),
            },
        )
        .await
        .unwrap()
    }

    async fn incremental(
        world: &World,
        commit: &str,
        before: &(StoredGraph, Files),
        pending: &[&str],
    ) -> (StoredGraph, BuildStats) {
        build(
            &world.source(pending),
            &Toy,
            Input {
                commit,
                files: &world.files,
                base: Some(Base {
                    graph: &before.0,
                    files: &before.1,
                }),
                control: &Control::default(),
            },
        )
        .await
        .unwrap()
    }

    type Step<'a> = (&'a str, Box<dyn Fn(&mut World)>);

    async fn replay_step(
        source: &Memory,
        commit: &str,
        files: &Files,
        base: Option<&(StoredGraph, Files)>,
    ) -> (StoredGraph, BuildStats) {
        build(
            source,
            &Analyzers,
            Input {
                commit,
                files,
                base: base.map(|(graph, files)| Base { graph, files }),
                control: &Control::default(),
            },
        )
        .await
        .unwrap()
    }

    /// Replays the last `REPLAY_COMMITS` (default 20) first-parent commits of the git repository in
    /// `REPLAY_REPO` with the real analyzers: every commit is built from its parent's graph and from
    /// scratch, the two must be equal, and the files linked per commit are printed.
    /// `REPLAY_REPO=<repo> cargo test -p fullrepo-server --lib replay_git_history -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "reads a git repository named by REPLAY_REPO"]
    async fn replay_git_history() {
        let repo = std::env::var("REPLAY_REPO").expect("REPLAY_REPO");
        let count: usize = std::env::var("REPLAY_COMMITS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(20);
        let git = |args: &[&str]| -> Vec<u8> {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            out.stdout
        };
        let list = git(&[
            "rev-list",
            "--first-parent",
            "-n",
            &(count + 1).to_string(),
            "HEAD",
        ]);
        let list = String::from_utf8(list).unwrap();
        let mut source = Memory::default();
        let mut previous: Option<(StoredGraph, Files)> = None;
        let (mut changed_sum, mut linked_sum, mut full_sum) = (0, 0, 0);
        println!("commit   analyzed  changed  linked  full");
        for commit in list.lines().rev() {
            let mut files = Files::new();
            for entry in git(&["ls-tree", "-r", "-l", "-z", commit]).split(|b| *b == 0) {
                let entry = String::from_utf8_lossy(entry);
                let Some((meta, path)) = entry.split_once('\t') else {
                    continue;
                };
                let meta: Vec<_> = meta.split_whitespace().collect();
                if meta[1] != "blob" {
                    continue;
                }
                let hash = meta[2].to_owned();
                files.insert(path.to_owned(), Some(hash.clone()));
                let lang = Lang::from_path(path);
                let config = is_config(path) || is_attributes(path);
                if !(config || lang.is_some())
                    || source.facts.contains_key(&hash)
                    || source.configs.contains_key(&hash)
                {
                    continue;
                }
                let blob = git(&["cat-file", "blob", &hash]);
                let text = std::str::from_utf8(&blob)
                    .ok()
                    .filter(|_| blob.len() <= 1 << 20 && !blob.contains(&0));
                if let (true, Some(text)) = (config, text) {
                    source.configs.insert(hash.clone(), text.into());
                }
                if let Some(lang) = lang {
                    let state = text.map_or(FactState::Skipped, |text| {
                        FactState::Ready(Arc::new(super::super::lang::extract(lang, text)))
                    });
                    source.facts.insert(hash, state);
                }
            }
            let (full_graph, full_stats) = replay_step(&source, commit, &files, None).await;
            if let Some(before) = &previous {
                let (graph, stats) = replay_step(&source, commit, &files, Some(before)).await;
                assert_eq!(
                    serde_json::to_value(&graph.files).unwrap(),
                    serde_json::to_value(&full_graph.files).unwrap(),
                    "{commit}"
                );
                let analyzed = |files: &Files, path: &str| {
                    Lang::from_path(path).is_some() && files.get(path).is_some_and(Option::is_some)
                };
                let changed = files
                    .keys()
                    .chain(before.1.keys())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .filter(|path| {
                        (analyzed(&files, path) || analyzed(&before.1, path))
                            && files.get(*path) != before.1.get(*path)
                    })
                    .count();
                println!(
                    "{}  {:>8}  {changed:>7}  {:>6}  {:>4}",
                    &commit[..7],
                    full_stats.analyzed,
                    stats.relinked,
                    full_stats.relinked
                );
                changed_sum += changed;
                linked_sum += stats.relinked;
                full_sum += full_stats.relinked;
            }
            previous = Some((full_graph, files));
        }
        println!("total    changed {changed_sum}  linked {linked_sum}  full {full_sum}");
    }

    async fn analyzed(
        world: &World,
        base: Option<&(StoredGraph, Files)>,
    ) -> (StoredGraph, BuildStats) {
        build(
            &world.source(&[]),
            &Analyzers,
            Input {
                commit: "c",
                files: &world.files,
                base: base.map(|(graph, files)| Base { graph, files }),
                control: &Control::default(),
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn config_edits_outside_what_linkers_read_relink_nothing() {
        let mut world = World::default();
        for (path, text) in [
            (
                "src/A.php",
                "<?php namespace App; use App\\B; class A { function run() { return new B(); } }",
            ),
            ("src/B.php", "<?php namespace App; class B {}"),
        ] {
            let lang = Lang::from_path(path).unwrap();
            world.put(path, 1, super::super::lang::extract(lang, text));
        }
        let composer = |version: &str, dir: &str| {
            format!(
                r#"{{"require": {{"x/y": "{version}"}}, "autoload": {{"psr-4": {{"App\\": "{dir}"}}}}}}"#
            )
        };
        world.config("composer.json", &composer("1.0", "src/"), 1);
        let (graph, _) = analyzed(&world, None).await;
        assert!(graph.files["src/A.php"]
            .links
            .deps_paths
            .contains(&"composer.json".to_owned()));
        let mut before = (graph, world.files.clone());
        // A dependency version bump, then an autoload change.
        for (step, dir, relinked) in [(2, "src/", 0), (3, "lib/", 1)] {
            world.config("composer.json", &composer("2.0", dir), step);
            let (graph, stats) = analyzed(&world, Some(&before)).await;
            let (full_graph, _) = analyzed(&world, None).await;
            assert_eq!(stats.relinked, relinked, "{dir}");
            assert_eq!(
                serde_json::to_value(&graph.files).unwrap(),
                serde_json::to_value(&full_graph.files).unwrap()
            );
            before = (graph, world.files.clone());
        }
    }

    #[tokio::test]
    async fn generated_files_are_not_analyzed_and_their_rules_rebuild_the_graph() {
        let mut world = project();
        world.config(".gitattributes", "src/other.ts linguist-generated\n", 1);
        let (graph, _) = full(&world, "c1", &[]).await;
        assert_eq!(graph.generated, ["src/other.ts"]);
        assert!(!graph.files.contains_key("src/other.ts"));
        // `render` now has one definition left.
        assert!(graph.files["src/app.ts"].links.ambiguous.is_empty());
        // Changing the rules gives a different set of files: the result equals a full build.
        let before = (graph, world.files.clone());
        world.config(".gitattributes", "src/view.ts linguist-generated\n", 2);
        let (incremental, _) = incremental(&world, "c2", &before, &[]).await;
        let (full_graph, _) = full(&world, "c2", &[]).await;
        assert_eq!(incremental.generated, ["src/view.ts"]);
        assert_eq!(
            serde_json::to_value(&incremental.files).unwrap(),
            serde_json::to_value(&full_graph.files).unwrap()
        );
        // An attributes file that is not indexed yet keeps the graph partial.
        world.config(".gitattributes", "src/view.ts linguist-generated\n", 3);
        let mut source = world.source(&[]);
        source.configs.remove(".gitattributes@3");
        let (partial, _) = build(
            &source,
            &Toy,
            Input {
                commit: "c3",
                files: &world.files,
                base: None,
                control: &Control::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(partial.pending, [".gitattributes"]);
        assert!(partial.generated.is_empty());
    }

    #[tokio::test]
    async fn namespaces_and_reexports_relink_only_their_dependents() {
        fn source(world: &mut World, path: &str, version: u32, text: &str) {
            let lang = Lang::from_path(path).unwrap();
            world.put(path, version, super::super::lang::extract(lang, text));
        }
        let mut world = World::default();
        source(
            &mut world,
            "src/A.php",
            1,
            "<?php namespace App; class A { function run() { return new B(); } }",
        );
        source(
            &mut world,
            "src/B.php",
            1,
            "<?php namespace App; class B {}",
        );
        for n in 0..10 {
            source(
                &mut world,
                &format!("src/Other/O{n}.php"),
                1,
                &format!(
                    "<?php namespace App; class O{n} {{ function f() {{ return new A(); }} }}"
                ),
            );
        }
        source(
            &mut world,
            "App/Program.cs",
            1,
            "using Services;\nnamespace App;\nclass Program { void Run() { new Clock(); } }",
        );
        source(
            &mut world,
            "pkg/__init__.py",
            1,
            "from .app import Flask as Flask\n",
        );
        source(&mut world, "pkg/app.py", 1, "class Flask:\n    pass\n");
        source(
            &mut world,
            "tests/test_app.py",
            1,
            "from pkg import Flask\nFlask()\n",
        );
        let steps: Vec<Step> = vec![
            (
                "a body change",
                Box::new(|w| {
                    source(
                        w,
                        "src/B.php",
                        2,
                        "<?php namespace App; class B { function more() {} }",
                    )
                }),
            ),
            (
                "a new class in the namespace",
                Box::new(|w| source(w, "src/D.php", 1, "<?php namespace App; class D {}")),
            ),
            (
                "a class moves to another namespace",
                Box::new(|w| source(w, "src/B.php", 3, "<?php namespace App\\Models; class B {}")),
            ),
            (
                "a used namespace appears",
                Box::new(|w| {
                    source(
                        w,
                        "Services/Clock.cs",
                        1,
                        "namespace Services;\npublic class Clock {}",
                    )
                }),
            ),
            (
                "a re-exported class is renamed",
                Box::new(|w| source(w, "pkg/app.py", 2, "class Quart:\n    pass\n")),
            ),
            (
                "the namespace disappears again",
                Box::new(|w| w.remove("Services/Clock.cs")),
            ),
        ];
        let mut before = (analyzed(&world, None).await.0, world.files.clone());
        for (name, step) in steps {
            step(&mut world);
            let (incremental, stats) = analyzed(&world, Some(&before)).await;
            let (full, full_stats) = analyzed(&world, None).await;
            assert_eq!(
                serde_json::to_value(&incremental.files).unwrap(),
                serde_json::to_value(&full.files).unwrap(),
                "{name}"
            );
            // Ten files of the same namespace that never look at the changed names stay as they are.
            assert!(
                stats.relinked + 10 <= full_stats.relinked,
                "{name}: {} of {}",
                stats.relinked,
                full_stats.relinked
            );
            before = (incremental, world.files.clone());
        }
        let program = &before.0.files["App/Program.cs"].links;
        assert!(program.edges.is_empty(), "{program:?}");
    }

    fn project() -> World {
        let mut world = World::default();
        world.config("package.json", "src/", 1);
        world.put(
            "src/util.ts",
            1,
            facts(&[("helper", 1), ("format", 5)], vec![], vec![]),
        );
        world.put(
            "src/app.ts",
            1,
            facts(
                &[("main", 3)],
                vec![import("src/util.ts", &["helper"])],
                vec![call("helper", Some(0)), call("render", Some(0))],
            ),
        );
        world.put(
            "src/view.ts",
            1,
            facts(
                &[("render", 1)],
                vec![import("@/util.ts", &["format"])],
                vec![call("format", Some(0))],
            ),
        );
        world.put("src/other.ts", 1, facts(&[("render", 1)], vec![], vec![]));
        world.put("README.md", 1, BlobFacts::default());
        world
            .files
            .insert("README.md".into(), Some("README.md@1".into()));
        world
    }

    #[tokio::test]
    async fn a_full_build_links_imports_candidates_and_ambiguity() {
        let world = project();
        let (graph, stats) = full(&world, "c1", &[]).await;
        assert_eq!(graph.unsupported, 2);
        assert_eq!(stats.files, 4);
        assert_eq!(stats.analyzed, 4);
        let app = &graph.files["src/app.ts"].links;
        assert_eq!(app.edges.len(), 2, "{:?}", app.edges);
        assert_eq!(app.edges[0].confidence, Confidence::Exact);
        assert_eq!(app.edges[1].confidence, Confidence::Resolved);
        // `render` is defined in two other files: ambiguous, never an edge.
        assert_eq!(app.ambiguous[0].definitions, 2);
        // The config rewrites `@/util.ts`.
        assert_eq!(
            graph.files["src/view.ts"].links.imports,
            [ImportLink::Exact {
                paths: vec!["src/util.ts".into()]
            }]
        );
    }

    #[tokio::test]
    async fn an_incremental_build_equals_a_full_build_after_every_kind_of_change() {
        let mut world = project();
        let mut previous = (full(&world, "c0", &[]).await.0, world.files.clone());
        let mut relinked_less = false;
        let steps: Vec<Step> = vec![
            (
                "change a body only",
                Box::new(|w| {
                    w.put(
                        "src/util.ts",
                        2,
                        facts(
                            &[("helper", 1), ("format", 5)],
                            vec![],
                            vec![call("x", None)],
                        ),
                    );
                }),
            ),
            (
                "rename a symbol",
                Box::new(|w| {
                    w.put(
                        "src/util.ts",
                        3,
                        facts(&[("helper2", 1), ("format", 5)], vec![], vec![]),
                    );
                }),
            ),
            (
                "add a file defining a name used elsewhere",
                Box::new(|w| {
                    w.put("src/extra.ts", 1, facts(&[("helper", 1)], vec![], vec![]));
                }),
            ),
            ("delete a file", Box::new(|w| w.remove("src/other.ts"))),
            (
                "rename a file",
                Box::new(|w| {
                    w.remove("src/view.ts");
                    w.put(
                        "src/view2.ts",
                        1,
                        facts(
                            &[("render", 1)],
                            vec![import("@/util.ts", &["format"])],
                            vec![call("format", Some(0))],
                        ),
                    );
                }),
            ),
            (
                "change a config file",
                Box::new(|w| w.config("package.json", "lib/", 2)),
            ),
            (
                "add the config target",
                Box::new(|w| {
                    w.put("lib/util.ts", 1, facts(&[("format", 1)], vec![], vec![]));
                }),
            ),
            (
                "add an unrelated file",
                Box::new(|w| {
                    w.put("docs/notes.ts", 1, facts(&[("note", 1)], vec![], vec![]));
                }),
            ),
            (
                "change a non-code file",
                Box::new(|w| {
                    w.files
                        .insert("README.md".into(), Some("README.md@2".into()));
                }),
            ),
        ];
        for (index, (name, edit)) in steps.iter().enumerate() {
            edit(&mut world);
            let commit = format!("c{}", index + 1);
            let full_build = full(&world, &commit, &[]).await;
            let incremental_build = incremental(&world, &commit, &previous, &[]).await;
            assert_eq!(incremental_build.0, full_build.0, "{name}");
            relinked_less |= incremental_build.1.relinked < full_build.1.relinked;
            previous = (incremental_build.0, world.files.clone());
        }
        assert!(
            relinked_less,
            "no step relinked fewer files than a full build"
        );
    }

    /// Resolves `ws-<name>` imports through the workspace package whose `package.json` has that name,
    /// like the JS linker: it scans the set of config paths.
    struct Workspace;

    impl Linker for Workspace {
        fn link(&self, _: &str, _: Lang, facts: &BlobFacts, view: &dyn View) -> FileLinks {
            let mut links = FileLinks::default();
            let mut deps_paths = BTreeSet::new();
            for import in &facts.imports {
                links.deps_scans = vec!["package.json".into()];
                let mut target = None;
                for config in view
                    .config_paths()
                    .iter()
                    .filter(|path| path.ends_with("package.json"))
                {
                    deps_paths.insert(config.clone());
                    if view.config(config) == Some(import.spec.as_str()) {
                        target = Some(config.replace("package.json", "index.ts"));
                    }
                }
                match target {
                    Some(target) => {
                        links.imports.push(ImportLink::Exact {
                            paths: vec![target.clone()],
                        });
                        links.edges.push(Edge {
                            from_symbol: None,
                            line: import.line,
                            kind: "import".into(),
                            to_path: target,
                            to_symbol: None,
                            confidence: Confidence::Exact,
                        });
                    }
                    None => links.imports.push(ImportLink::External),
                }
            }
            links.deps_paths = deps_paths.into_iter().collect();
            links
        }
    }

    #[tokio::test]
    async fn adding_or_removing_a_config_file_changes_what_a_scanning_linker_sees() {
        let mut world = World::default();
        world.put(
            "web/app.ts",
            1,
            facts(&[("a", 1)], vec![import("ws-ui", &[])], vec![]),
        );
        world.put("web/other.ts", 1, facts(&[("b", 1)], vec![], vec![]));
        world.put("ui/index.ts", 1, facts(&[("u", 1)], vec![], vec![]));
        world.config("web/package.json", "web", 1);
        let steps: Vec<Step> = vec![
            (
                "add the package",
                Box::new(|w| w.config("ui/package.json", "ws-ui", 1)),
            ),
            (
                "add an unrelated package",
                Box::new(|w| w.config("x/package.json", "x", 1)),
            ),
            (
                "rename the package",
                Box::new(|w| w.config("ui/package.json", "ws-ui2", 2)),
            ),
            (
                "restore the package",
                Box::new(|w| w.config("ui/package.json", "ws-ui", 3)),
            ),
            (
                "remove the package",
                Box::new(|w| w.remove("ui/package.json")),
            ),
        ];
        let build_with = |world: &World, before: Option<&(StoredGraph, Files)>| {
            let source = world.source(&[]);
            let files = world.files.clone();
            let graph = before.map(|b| b.0.clone());
            let base_files = before.map(|b| b.1.clone());
            async move {
                build(
                    &source,
                    &Workspace,
                    Input {
                        commit: "c",
                        files: &files,
                        base: graph
                            .as_ref()
                            .zip(base_files.as_ref())
                            .map(|(graph, files)| Base { graph, files }),
                        control: &Control::default(),
                    },
                )
                .await
                .unwrap()
            }
        };
        let mut previous = (build_with(&world, None).await.0, world.files.clone());
        for (name, edit) in &steps {
            edit(&mut world);
            let full_build = build_with(&world, None).await;
            let incremental_build = build_with(&world, Some(&previous)).await;
            assert_eq!(incremental_build.0, full_build.0, "{name}");
            // The importing file relinks; the file without imports never needs to.
            assert_eq!(incremental_build.1.relinked, 1, "{name}");
            let links = &incremental_build.0.files["web/app.ts"].links;
            let resolves = world.files.contains_key("ui/package.json")
                && world
                    .configs
                    .contains_key(&world.files["ui/package.json"].clone().unwrap())
                && world.configs[&world.files["ui/package.json"].clone().unwrap()] == "ws-ui";
            assert_eq!(links.edges.len(), usize::from(resolves), "{name}");
            previous = (incremental_build.0, world.files.clone());
        }
    }

    #[tokio::test]
    async fn a_body_change_relinks_only_that_file() {
        let mut world = project();
        let before = (full(&world, "c0", &[]).await.0, world.files.clone());
        world.put(
            "src/util.ts",
            2,
            facts(
                &[("helper", 1), ("format", 5)],
                vec![],
                vec![call("unrelated", None)],
            ),
        );
        let (_, stats) = incremental(&world, "c1", &before, &[]).await;
        // util.ts itself, and nobody else: its names and paths did not change.
        assert_eq!(stats.relinked, 1);
    }

    #[tokio::test]
    async fn pending_blobs_make_a_partial_graph_that_completes_incrementally() {
        let world = project();
        let (partial, stats) = full(&world, "c1", &["src/util.ts"]).await;
        assert_eq!(partial.pending, ["src/util.ts"]);
        assert_eq!(stats.analyzed, 3);
        // Nobody can bind to `helper` yet.
        assert_eq!(
            partial.files["src/app.ts"].links.imports,
            [ImportLink::Exact {
                paths: vec!["src/util.ts".into()]
            }]
        );
        assert!(partial.files["src/app.ts"]
            .links
            .edges
            .iter()
            .all(|edge| edge.confidence != Confidence::Resolved));
        let complete = full(&world, "c1", &[]).await.0;
        let from_partial = incremental(&world, "c1", &(partial, world.files.clone()), &[])
            .await
            .0;
        assert_eq!(from_partial, complete);
        assert!(from_partial.pending.is_empty());
    }

    #[tokio::test]
    async fn blobs_that_cannot_be_analyzed_are_listed_not_forgotten() {
        let world = project();
        let mut source = world.source(&[]);
        source
            .facts
            .insert("src/other.ts@1".into(), FactState::Skipped);
        let (graph, _) = build(
            &source,
            &Toy,
            Input {
                commit: "c1",
                files: &world.files,
                base: None,
                control: &Control::default(),
            },
        )
        .await
        .unwrap();
        assert_eq!(graph.skipped, ["src/other.ts"]);
        assert!(!graph.files.contains_key("src/other.ts"));
        // With the other `render` gone from the graph, the remaining one is the only candidate.
        let edge = graph.files["src/app.ts"].links.edges.last().unwrap();
        assert_eq!(
            (edge.to_path.as_str(), edge.confidence),
            ("src/view.ts", Confidence::Candidate)
        );
    }

    async fn aborted_with(control: &Control) -> Option<Aborted> {
        let world = project();
        let error = build(
            &world.source(&[]),
            &Toy,
            Input {
                commit: "c1",
                files: &world.files,
                base: None,
                control,
            },
        )
        .await
        .err()?;
        error.downcast_ref::<Aborted>().copied()
    }

    #[tokio::test]
    async fn a_cancelled_build_stops_before_linking() {
        let cancel = CancellationToken::new();
        let control = Control::new(
            cancel.clone(),
            Instant::now() + Duration::from_secs(60),
            Duration::ZERO,
        );
        assert_eq!(aborted_with(&control).await, None);
        cancel.cancel();
        assert_eq!(aborted_with(&control).await, Some(Aborted::Cancelled));
    }

    #[tokio::test]
    async fn a_build_past_its_deadline_is_aborted() {
        let control = Control::new(CancellationToken::new(), Instant::now(), Duration::ZERO);
        assert_eq!(aborted_with(&control).await, Some(Aborted::Timeout));
    }

    #[test]
    fn control_reports_cancellation_before_the_deadline() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let control = Control::new(cancel, Instant::now(), Duration::ZERO);
        assert_eq!(control.check(), Err(Aborted::Cancelled));
        assert_eq!(Control::default().check(), Ok(()));
    }
}
