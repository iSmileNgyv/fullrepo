//! Read-side algorithms over a loaded graph: map, file, symbol and impact. Pure functions; callers
//! pass a `visible` predicate and every path in a result has passed it.

use super::{
    model::{Confidence, Lang},
    store::{confidence_name, FileEntry, Graph},
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(crate) type Visible<'a> = &'a dyn Fn(&str) -> bool;

const EXPORTED_LIMIT: usize = 10;
const ENTRY_POINT_LIMIT: usize = 10;
const VIA_LIMIT: usize = 5;

/// Cuts `items` to `limit` and records the cut under `name` in `truncated`.
pub(crate) fn cut(
    items: Vec<Value>,
    limit: usize,
    name: &str,
    truncated: &mut Map<String, Value>,
) -> Vec<Value> {
    if items.len() > limit {
        truncated.insert(name.to_owned(), json!({"total":items.len(),"shown":limit}));
        items.into_iter().take(limit).collect()
    } else {
        items
    }
}

pub(crate) fn symbol_json(path: &str, entry: &FileEntry, index: u32) -> Value {
    let symbol = &entry.symbols[index as usize];
    json!({"path":path,"name":Graph::symbol_name(entry, index),"kind":symbol.kind,
        "line":symbol.line,"endLine":symbol.end_line,"exported":symbol.exported})
}

fn under(base: &str, path: &str) -> bool {
    base.is_empty()
        || path == base
        || path
            .strip_prefix(base)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Directory of `path` cut to `depth` components below `base`.
fn dir_key(base: &str, path: &str, depth: usize) -> String {
    let rel = if base.is_empty() {
        path
    } else {
        path[base.len()..].trim_start_matches('/')
    };
    let mut parts: Vec<&str> = rel.split('/').collect();
    parts.pop();
    parts.truncate(depth);
    match (base.is_empty(), parts.is_empty()) {
        (_, true) => base.to_owned(),
        (true, false) => parts.join("/"),
        (false, false) => format!("{base}/{}", parts.join("/")),
    }
}

#[derive(Default)]
struct Dir {
    files: usize,
    unanalyzed: usize,
    languages: BTreeMap<&'static str, usize>,
    symbols: usize,
    exported: Vec<(usize, String)>,
    roots: Vec<(usize, String)>,
}

pub(crate) fn map(
    graph: &Graph,
    base: &str,
    depth: usize,
    limit: usize,
    visible: Visible,
) -> Value {
    let stored = &graph.stored;
    let mut references: HashMap<(&str, u32), usize> = HashMap::new();
    for entry in stored.files.values() {
        for edge in &entry.links.edges {
            if let (Some(symbol), true) = (edge.to_symbol, edge.confidence != Confidence::Candidate)
            {
                *references
                    .entry((edge.to_path.as_str(), symbol))
                    .or_default() += 1;
            }
        }
    }
    let mut dirs: BTreeMap<String, Dir> = BTreeMap::new();
    let mut deps: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (path, entry) in &stored.files {
        if !under(base, path) || !visible(path) {
            continue;
        }
        let own = dir_key(base, path, usize::MAX);
        let levels = {
            let mut keys = vec![base.to_owned()];
            let depth_here = own.len().saturating_sub(base.len());
            if depth_here > 0 {
                for level in 1..=depth {
                    let key = dir_key(base, path, level);
                    if keys.last() != Some(&key) {
                        keys.push(key);
                    }
                }
            }
            keys
        };
        let outgoing = entry
            .links
            .edges
            .iter()
            .filter(|edge| edge.to_path != *path)
            .count();
        let has_incoming = users(graph, path, None)
            .iter()
            .any(|(from, edge)| *from != path.as_str() && edge.confidence != Confidence::Candidate);
        for key in levels {
            let dir = dirs.entry(key).or_default();
            dir.files += 1;
            *dir.languages.entry(entry.lang.as_str()).or_default() += 1;
            dir.symbols += entry.symbols.len();
            for (index, symbol) in entry.symbols.iter().enumerate() {
                if symbol.exported && symbol.container.is_none() {
                    let refs = references
                        .get(&(path.as_str(), index as u32))
                        .copied()
                        .unwrap_or(0);
                    dir.exported.push((refs, symbol.name.clone()));
                }
            }
            if !has_incoming && outgoing > 0 {
                dir.roots.push((outgoing, path.clone()));
            }
        }
        let from = dir_key(base, path, depth);
        for edge in &entry.links.edges {
            if edge.confidence == Confidence::Candidate
                || !under(base, &edge.to_path)
                || !visible(&edge.to_path)
            {
                continue;
            }
            let to = dir_key(base, &edge.to_path, depth);
            if from != to {
                *deps.entry((from.clone(), to)).or_default() += 1;
            }
        }
    }
    for path in stored.pending.iter().chain(&stored.skipped) {
        if under(base, path) && visible(path) {
            for level in 0..=depth {
                if let Some(dir) = dirs.get_mut(&dir_key(base, path, level)) {
                    dir.unanalyzed += 1;
                }
            }
        }
    }
    let mut truncated = Map::new();
    let dir_list = dirs
        .into_iter()
        .map(|(path, mut dir)| {
            dir.exported.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            dir.exported.dedup_by(|a, b| a.1 == b.1);
            dir.roots.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            json!({"path":path,"files":dir.files,"unanalyzed":dir.unanalyzed,"languages":dir.languages,
                "symbols":dir.symbols,
                "exported":dir.exported.into_iter().take(EXPORTED_LIMIT).map(|(_, name)| name).collect::<Vec<_>>(),
                "entryPoints":dir.roots.into_iter().take(ENTRY_POINT_LIMIT).map(|(_, path)| path).collect::<Vec<_>>()})
        })
        .collect();
    let dep_list = deps
        .into_iter()
        .map(|((from, to), edges)| json!({"from":from,"to":to,"edges":edges}))
        .collect();
    json!({"dirs":cut(dir_list, limit, "dirs", &mut truncated),
        "dirDeps":cut(dep_list, limit, "dirDeps", &mut truncated),
        "truncated":truncated})
}

fn import_json(entry: &FileEntry) -> Vec<Value> {
    use super::model::ImportLink;
    entry
        .imports
        .iter()
        .zip(&entry.links.imports)
        .map(|(import, link)| {
            let mut value = json!({"spec":import.spec,"line":import.line});
            match link {
                ImportLink::Exact { paths } => {
                    value["status"] = json!("exact");
                    value["paths"] = json!(paths);
                }
                ImportLink::Namespace { namespace } => {
                    value["status"] = json!("namespace");
                    value["namespace"] = json!(namespace);
                }
                ImportLink::External => value["status"] = json!("external"),
                ImportLink::Unresolved => value["status"] = json!("unresolved"),
            }
            value
        })
        .collect()
}

fn target_symbol(graph: &Graph, path: &str, symbol: Option<u32>) -> Option<String> {
    Some(Graph::symbol_name(graph.entry(path)?, symbol?)).filter(|name| !name.is_empty())
}

fn keep(confidence: Confidence, candidates: bool) -> bool {
    candidates || confidence != Confidence::Candidate
}

/// Edges pointing at `path` (and, with `symbol`, only at that symbol): (from path, edge).
pub(crate) fn users<'a>(
    graph: &'a Graph,
    path: &str,
    symbol: Option<u32>,
) -> Vec<(&'a str, &'a super::model::Edge)> {
    graph
        .incoming(path)
        .iter()
        .filter_map(|incoming| {
            let edge = &graph.entry(&incoming.from)?.links.edges[incoming.edge as usize];
            (symbol.is_none() || edge.to_symbol == symbol).then_some((incoming.from.as_str(), edge))
        })
        .collect()
}

pub(crate) fn file(
    graph: &Graph,
    path: &str,
    candidates: bool,
    limit: usize,
    visible: Visible,
) -> Value {
    let mut truncated = Map::new();
    let used_by: Vec<Value> = users(graph, path, None)
        .into_iter()
        .filter(|(from, edge)| visible(from) && keep(edge.confidence, candidates))
        .map(|(from, edge)| {
            let mut value = json!({"path":from,"line":edge.line,"kind":edge.kind,
                "confidence":confidence_name(edge.confidence)});
            if let Some(name) = target_symbol(graph, from, edge.from_symbol) {
                value["symbol"] = json!(name);
            }
            if let Some(name) = target_symbol(graph, path, edge.to_symbol) {
                value["toSymbol"] = json!(name);
            }
            value
        })
        .collect();
    let used_by = cut(used_by, limit, "usedBy", &mut truncated);
    let Some(entry) = graph.entry(path) else {
        let status = graph.not_analyzed(path).unwrap_or("unsupported");
        return json!({"path":path,"lang":Lang::from_path(path).map(Lang::as_str),"analyzed":false,
            "reason":status,"symbols":[],"imports":[],"uses":[],"usedBy":used_by,"ambiguous":[],
            "dynamic":[],"truncated":truncated});
    };
    let symbols = (0..entry.symbols.len() as u32)
        .map(|index| symbol_json(path, entry, index))
        .collect();
    let uses: Vec<Value> = entry
        .links
        .edges
        .iter()
        .filter(|edge| visible(&edge.to_path) && keep(edge.confidence, candidates))
        .map(|edge| {
            let mut value = json!({"path":edge.to_path,"line":edge.line,"kind":edge.kind,
                "confidence":confidence_name(edge.confidence)});
            if let Some(name) = target_symbol(graph, &edge.to_path, edge.to_symbol) {
                value["symbol"] = json!(name);
            }
            if let Some(name) = target_symbol(graph, path, edge.from_symbol) {
                value["fromSymbol"] = json!(name);
            }
            value
        })
        .collect();
    let ambiguous = entry
        .links
        .ambiguous
        .iter()
        .map(|item| json!({"name":item.name,"line":item.line,"definitions":item.definitions}))
        .collect();
    let dynamic = entry
        .dynamic
        .iter()
        .map(|item| json!({"line":item.line,"reason":item.reason}))
        .collect();
    json!({"path":path,"lang":entry.lang.as_str(),"analyzed":true,"factsTruncated":entry.truncated,
        "symbols":cut(symbols, limit, "symbols", &mut truncated),
        "imports":cut(import_json(entry), limit, "imports", &mut truncated),
        "uses":cut(uses, limit, "uses", &mut truncated),
        "usedBy":used_by,"ambiguous":cut(ambiguous, limit, "ambiguous", &mut truncated),
        "dynamic":cut(dynamic, limit, "dynamic", &mut truncated),"truncated":truncated})
}

pub(crate) enum Lookup {
    One(u32),
    Missing,
    Several(Vec<Value>),
}

/// `name` (any container) or the qualified `Class.method`.
pub(crate) fn find_symbol(path: &str, entry: &FileEntry, name: &str) -> Lookup {
    let matches: Vec<u32> = (0..entry.symbols.len() as u32)
        .filter(|&index| {
            if name.contains('.') {
                Graph::symbol_name(entry, index) == name
            } else {
                entry.symbols[index as usize].name == name
            }
        })
        .collect();
    match matches.as_slice() {
        [] => Lookup::Missing,
        [index] => Lookup::One(*index),
        _ => Lookup::Several(
            matches
                .iter()
                .map(|&index| symbol_json(path, entry, index))
                .collect(),
        ),
    }
}

pub(crate) fn symbol(
    graph: &Graph,
    path: &str,
    entry: &FileEntry,
    index: u32,
    candidates: bool,
    limit: usize,
    visible: Visible,
) -> Value {
    let mut truncated = Map::new();
    let name = &entry.symbols[index as usize].name;
    let references: Vec<Value> = users(graph, path, Some(index))
        .into_iter()
        .filter(|(from, edge)| visible(from) && keep(edge.confidence, candidates))
        .map(|(from, edge)| {
            let mut value = json!({"path":from,"line":edge.line,"kind":edge.kind,
                "confidence":confidence_name(edge.confidence)});
            if let Some(name) = target_symbol(graph, from, edge.from_symbol) {
                value["symbol"] = json!(name);
            }
            value
        })
        .collect();
    let ambiguous = graph
        .stored
        .files
        .iter()
        .filter(|(from, _)| visible(from))
        .flat_map(|(_, other)| &other.links.ambiguous)
        .filter(|item| item.name == *name)
        .count();
    json!({"definition":symbol_json(path, entry, index),
        "references":cut(references, limit, "references", &mut truncated),
        "ambiguous":{"count":ambiguous},"truncated":truncated})
}

// ---- impact ----

pub(crate) type Node = (String, Option<u32>);

pub(crate) fn label(graph: &Graph, node: &Node) -> String {
    match (graph.entry(&node.0), node.1) {
        (Some(entry), Some(symbol)) => format!("{}#{}", node.0, Graph::symbol_name(entry, symbol)),
        _ => node.0.clone(),
    }
}

/// A node already one hop from the change (used for deleted files and removed symbols, which exist
/// only in the base graph).
pub(crate) struct Hop {
    pub node: Node,
    pub confidence: Confidence,
    pub via: String,
}

pub(crate) struct Hit {
    pub node: Node,
    pub distance: usize,
    pub confidence: Confidence,
    pub via: Vec<String>,
}

struct Item {
    node: Node,
    confidence: Confidence,
    chain: Vec<String>,
}

/// Reverse breadth-first search from `files` (every edge into the file) and `symbols` (edges into
/// that symbol). A hit's confidence is the weakest edge on its shortest path; candidate edges are
/// followed only when `follow_candidates`.
pub(crate) fn reverse_bfs(
    graph: &Graph,
    files: &BTreeSet<String>,
    symbols: &BTreeSet<(String, u32)>,
    hops: &[Hop],
    max_depth: usize,
    follow_candidates: bool,
    visible: Visible,
) -> Vec<Hit> {
    let mut seen: HashSet<Node> = HashSet::new();
    let mut frontier: Vec<Item> = Vec::new();
    for path in files {
        seen.insert((path.clone(), None));
        frontier.push(Item {
            node: (path.clone(), None),
            confidence: Confidence::Exact,
            chain: vec![path.clone()],
        });
    }
    for (path, index) in symbols {
        let node = (path.clone(), Some(*index));
        seen.insert(node.clone());
        frontier.push(Item {
            chain: vec![label(graph, &node)],
            node,
            confidence: Confidence::Exact,
        });
    }
    let mut hits = Vec::new();
    let mut layer: BTreeMap<Node, Item> = BTreeMap::new();
    let consider = |layer: &mut BTreeMap<Node, Item>,
                    seen: &HashSet<Node>,
                    node: Node,
                    confidence: Confidence,
                    chain: Vec<String>| {
        if seen.contains(&node) || files.contains(&node.0) || !visible(&node.0) {
            return;
        }
        if confidence == Confidence::Candidate && !follow_candidates {
            return;
        }
        match layer.get(&node) {
            Some(existing) if existing.confidence <= confidence => {}
            _ => {
                layer.insert(
                    node.clone(),
                    Item {
                        node,
                        confidence,
                        chain,
                    },
                );
            }
        }
    };
    for hop in hops {
        consider(
            &mut layer,
            &seen,
            hop.node.clone(),
            hop.confidence,
            vec![hop.via.clone(), label(graph, &hop.node)],
        );
    }
    for distance in 1..=max_depth {
        frontier.sort_by(|a, b| a.node.cmp(&b.node));
        for item in &frontier {
            for (from, edge) in users(graph, &item.node.0, item.node.1) {
                let mut chain = item.chain.clone();
                let node = (from.to_owned(), edge.from_symbol);
                chain.push(label(graph, &node));
                consider(
                    &mut layer,
                    &seen,
                    node,
                    item.confidence.max(edge.confidence),
                    chain,
                );
            }
        }
        if layer.is_empty() {
            break;
        }
        frontier = Vec::new();
        for (node, item) in std::mem::take(&mut layer) {
            seen.insert(node.clone());
            let mut via = item.chain.clone();
            via.pop();
            let skip = via.len().saturating_sub(VIA_LIMIT);
            hits.push(Hit {
                node,
                distance,
                confidence: item.confidence,
                via: via.split_off(skip),
            });
            frontier.push(item);
        }
    }
    hits.sort_by(|a, b| {
        (a.distance, a.confidence, &a.node).cmp(&(b.distance, b.confidence, &b.node))
    });
    hits
}

pub(crate) fn hit_json(graph: &Graph, hit: &Hit) -> Value {
    let mut value = json!({"path":hit.node.0,"distance":hit.distance,
        "confidence":confidence_name(hit.confidence),"via":hit.via});
    if let Some(name) = target_symbol(graph, &hit.node.0, hit.node.1) {
        value["symbol"] = json!(name);
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{
        model::{Ambiguous, Edge, FileLinks, ImportFact, ImportKind, ImportLink, SymbolFact},
        store::StoredGraph,
    };
    use std::sync::{atomic::AtomicUsize, Arc};

    fn edge(from: Option<u32>, to: &str, to_symbol: Option<u32>, confidence: Confidence) -> Edge {
        Edge {
            from_symbol: from,
            line: 3,
            kind: if to_symbol.is_some() {
                "call"
            } else {
                "import"
            }
            .into(),
            to_path: to.into(),
            to_symbol,
            confidence,
        }
    }

    fn entry(symbols: &[&str], edges: Vec<Edge>) -> FileEntry {
        let imports: Vec<ImportFact> = edges
            .iter()
            .filter(|edge| edge.kind == "import")
            .map(|edge| ImportFact {
                spec: edge.to_path.clone(),
                kind: ImportKind::Module,
                names: vec![],
                glob: false,
                line: 1,
            })
            .collect();
        let links = FileLinks {
            imports: imports
                .iter()
                .map(|import| ImportLink::Exact {
                    paths: vec![import.spec.clone()],
                })
                .collect(),
            edges,
            ..FileLinks::default()
        };
        FileEntry {
            hash: "h".into(),
            lang: Lang::Js,
            symbols: symbols
                .iter()
                .enumerate()
                .map(|(index, name)| SymbolFact {
                    name: (*name).into(),
                    kind: "function".into(),
                    line: 10 * index as u32 + 1,
                    end_line: 10 * index as u32 + 5,
                    exported: true,
                    container: None,
                    default_export: false,
                })
                .collect(),
            namespace: None,
            imports,
            links,
            dynamic: vec![],
            truncated: false,
        }
    }

    fn graph(files: Vec<(&str, FileEntry)>) -> Graph {
        let stored = StoredGraph {
            version: 1,
            commit: "c".into(),
            files: files
                .into_iter()
                .map(|(path, entry)| (path.to_owned(), entry))
                .collect(),
            ..StoredGraph::default()
        };
        Graph::new(stored, None, json!({}), 100, &Arc::new(AtomicUsize::new(0)))
    }

    /// util.f <- app.main (and app imports util) <- page.show; page also guesses lib.g; web/x guesses page.show.
    fn sample() -> Graph {
        use Confidence::*;
        graph(vec![
            ("src/util.ts", entry(&["f", "unused"], vec![])),
            (
                "src/app.ts",
                entry(
                    &["main"],
                    vec![
                        edge(None, "src/util.ts", None, Exact),
                        edge(Some(0), "src/util.ts", Some(0), Resolved),
                    ],
                ),
            ),
            (
                "src/page.ts",
                entry(
                    &["show"],
                    vec![
                        edge(None, "src/app.ts", None, Exact),
                        edge(Some(0), "src/app.ts", Some(0), Resolved),
                    ],
                ),
            ),
            (
                "web/x.ts",
                entry(
                    &["guess"],
                    vec![edge(Some(0), "src/page.ts", Some(0), Candidate)],
                ),
            ),
            ("lib/solo.ts", entry(&["alone"], vec![])),
        ])
    }

    fn all(_: &str) -> bool {
        true
    }

    fn impact(
        graph: &Graph,
        files: &[&str],
        symbols: &[(&str, u32)],
        depth: usize,
        candidates: bool,
    ) -> Vec<(String, Option<u32>, usize, Confidence)> {
        reverse_bfs(
            graph,
            &files.iter().map(|path| (*path).to_owned()).collect(),
            &symbols
                .iter()
                .map(|(path, index)| ((*path).to_owned(), *index))
                .collect(),
            &[],
            depth,
            candidates,
            &all,
        )
        .into_iter()
        .map(|hit| (hit.node.0, hit.node.1, hit.distance, hit.confidence))
        .collect()
    }

    #[test]
    fn file_impact_follows_exact_and_resolved_links_by_distance() {
        let graph = sample();
        let hits = impact(&graph, &["src/util.ts"], &[], 3, false);
        assert_eq!(
            hits,
            [
                ("src/app.ts".to_owned(), None, 1, Confidence::Exact),
                ("src/app.ts".to_owned(), Some(0), 1, Confidence::Resolved),
                ("src/page.ts".to_owned(), None, 2, Confidence::Exact),
                ("src/page.ts".to_owned(), Some(0), 2, Confidence::Resolved),
            ]
        );
        // The guess web/x.ts -> page.show is not followed without include=candidates.
        assert!(hits.iter().all(|hit| hit.0 != "web/x.ts"));
    }

    #[test]
    fn depth_limits_the_search() {
        let graph = sample();
        let hits = impact(&graph, &["src/util.ts"], &[], 1, false);
        assert!(hits.iter().all(|hit| hit.2 == 1));
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn a_symbol_start_follows_only_references_to_that_symbol() {
        let graph = sample();
        let by_symbol = impact(&graph, &[], &[("src/util.ts", 0)], 1, false);
        assert_eq!(
            by_symbol,
            [("src/app.ts".to_owned(), Some(0), 1, Confidence::Resolved)]
        );
        // `unused` has no references at all: an empty result, not an error.
        assert!(impact(&graph, &[], &[("src/util.ts", 1)], 3, false).is_empty());
    }

    #[test]
    fn candidate_links_weaken_the_whole_chain_and_stay_apart() {
        let graph = sample();
        let hits = impact(&graph, &["src/util.ts"], &[], 4, true);
        let guess = hits.iter().find(|hit| hit.0 == "web/x.ts").unwrap();
        assert_eq!((guess.2, guess.3), (3, Confidence::Candidate));
        // Nothing proven changes because candidates were requested.
        let proven: Vec<_> = hits
            .iter()
            .filter(|hit| hit.3 != Confidence::Candidate)
            .collect();
        assert_eq!(
            proven.len(),
            impact(&graph, &["src/util.ts"], &[], 4, false).len()
        );
    }

    #[test]
    fn via_is_the_shortest_chain_ending_before_the_hit() {
        let graph = sample();
        let hits = reverse_bfs(
            &graph,
            &BTreeSet::new(),
            &BTreeSet::from([("src/util.ts".to_owned(), 0)]),
            &[],
            3,
            false,
            &all,
        );
        assert_eq!(hits[0].via, ["src/util.ts#f"]);
        assert_eq!(hits[1].node, ("src/page.ts".to_owned(), Some(0)));
        assert_eq!(hits[1].via, ["src/util.ts#f", "src/app.ts#main"]);
        assert_eq!(hit_json(&graph, &hits[1])["symbol"], "show");
    }

    #[test]
    fn hidden_paths_are_neither_listed_nor_traversed() {
        let graph = sample();
        let hidden = |path: &str| path != "src/app.ts";
        let hits = reverse_bfs(
            &graph,
            &BTreeSet::from(["src/util.ts".to_owned()]),
            &BTreeSet::new(),
            &[],
            4,
            true,
            &hidden,
        );
        assert!(hits.is_empty());
    }

    #[test]
    fn deleted_files_start_from_hops_supplied_by_the_caller() {
        let graph = sample();
        let hop = Hop {
            node: ("src/app.ts".to_owned(), Some(0)),
            confidence: Confidence::Resolved,
            via: "src/gone.ts".to_owned(),
        };
        let hits = reverse_bfs(
            &graph,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &[hop],
            3,
            false,
            &all,
        );
        assert_eq!(hits[0].distance, 1);
        assert_eq!(hits[0].via, ["src/gone.ts"]);
        assert_eq!(hits[1].node, ("src/page.ts".to_owned(), Some(0)));
    }

    #[test]
    fn map_aggregates_directories_and_dependencies_without_candidates() {
        let graph = sample();
        let map = map(&graph, "", 1, 100, &all);
        let dirs = map["dirs"].as_array().unwrap();
        let src = dirs.iter().find(|dir| dir["path"] == "src").unwrap();
        assert_eq!(src["files"], 3);
        assert_eq!(src["languages"], json!({"js":3}));
        // util.f is referenced by app; `unused` is not: referenced names come first.
        assert_eq!(src["exported"][0], "f");
        // Roots: files nobody depends on yet that depend on something.
        assert_eq!(src["entryPoints"], json!(["src/page.ts"]));

        // The only cross-directory edge is a candidate (web -> src): not a dependency.
        assert!(map["dirDeps"].as_array().unwrap().is_empty());
        let nested = super::map(&graph, "src", 2, 100, &all);
        assert!(nested["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|dir| dir["path"].as_str().unwrap().starts_with("src")));
    }

    #[test]
    fn map_reports_cross_directory_edges_and_cuts_long_lists() {
        use Confidence::*;
        let graph = graph(vec![
            (
                "a/x.ts",
                entry(
                    &["x"],
                    vec![
                        edge(None, "b/y.ts", None, Exact),
                        edge(Some(0), "b/y.ts", Some(0), Resolved),
                    ],
                ),
            ),
            ("b/y.ts", entry(&["y"], vec![])),
            ("c/z.ts", entry(&["z"], vec![])),
        ]);
        let result = map(&graph, "", 1, 2, &all);
        assert_eq!(result["dirDeps"], json!([{"from":"a","to":"b","edges":2}]));
        assert_eq!(result["dirs"].as_array().unwrap().len(), 2);
        assert_eq!(result["truncated"]["dirs"], json!({"total":4,"shown":2}));
    }

    #[test]
    fn file_lists_uses_used_by_and_filters_candidates() {
        let graph = sample();
        let page = file(&graph, "src/page.ts", false, 100, &all);
        assert_eq!(page["usedBy"], json!([]), "the only user is a candidate");
        assert_eq!(page["uses"].as_array().unwrap().len(), 2);
        let with = file(&graph, "src/page.ts", true, 100, &all);
        assert_eq!(with["usedBy"][0]["path"], "web/x.ts");
        assert_eq!(with["usedBy"][0]["confidence"], "candidate");
        assert_eq!(with["usedBy"][0]["toSymbol"], "show");
        let app = file(&graph, "src/app.ts", false, 100, &all);
        assert_eq!(app["imports"][0]["status"], "exact");
        assert_eq!(app["uses"][1]["symbol"], "f");
        assert_eq!(app["uses"][1]["fromSymbol"], "main");
        assert_eq!(app["usedBy"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn an_unanalyzed_file_is_not_reported_as_having_no_dependencies() {
        let mut graph = sample();
        graph.stored.pending.push("src/late.ts".into());
        let late = file(&graph, "src/late.ts", false, 100, &all);
        assert_eq!(
            (late["analyzed"].clone(), late["reason"].clone()),
            (json!(false), json!("pending"))
        );
        let readme = file(&graph, "README.md", false, 100, &all);
        assert_eq!(readme["reason"], "unsupported");
        assert_eq!(graph.coverage()["graph"], "partial");
        assert_eq!(graph.coverage()["pending"], 1);
    }

    #[test]
    fn symbols_resolve_by_name_or_qualified_name_and_ambiguity_is_listed() {
        let mut graph = sample();
        let mut class_entry = entry(&["Box", "open", "open"], vec![]);
        class_entry.symbols[1].container = Some(0);
        class_entry.symbols[2].container = Some(0);
        class_entry.symbols[2].name = "close".into();
        class_entry.symbols[0].kind = "class".into();
        let mut twin = entry(&["Box", "A", "B"], vec![]);
        twin.symbols[1].name = "open".into();
        twin.symbols[2].name = "open".into();
        twin.symbols[1].container = Some(0);
        twin.symbols[2].container = Some(0);
        graph.stored.files.insert("src/box.ts".into(), class_entry);
        graph.stored.files.insert("src/twin.ts".into(), twin);
        let entry = graph.entry("src/box.ts").unwrap();
        assert!(matches!(
            find_symbol("src/box.ts", entry, "Box.open"),
            Lookup::One(1)
        ));
        assert!(matches!(
            find_symbol("src/box.ts", entry, "close"),
            Lookup::One(2)
        ));
        assert!(matches!(
            find_symbol("src/box.ts", entry, "nope"),
            Lookup::Missing
        ));
        let twin = graph.entry("src/twin.ts").unwrap();
        let Lookup::Several(matches) = find_symbol("src/twin.ts", twin, "open") else {
            panic!("expected an ambiguity");
        };
        assert_eq!(matches.len(), 2);
    }

    #[test]
    fn symbol_references_and_ambiguous_count() {
        let mut graph = sample();
        graph
            .stored
            .files
            .get_mut("web/x.ts")
            .unwrap()
            .links
            .ambiguous
            .push(Ambiguous {
                name: "f".into(),
                line: 2,
                definitions: 2,
            });
        let entry = graph.entry("src/util.ts").unwrap();
        let result = symbol(&graph, "src/util.ts", entry, 0, false, 100, &all);
        assert_eq!(result["definition"]["name"], "f");
        assert_eq!(result["references"].as_array().unwrap().len(), 1);
        assert_eq!(result["references"][0]["symbol"], "main");
        assert_eq!(result["ambiguous"], json!({"count":1}));
    }
}
