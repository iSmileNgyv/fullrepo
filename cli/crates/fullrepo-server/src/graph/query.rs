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
        let has_incoming = graph
            .incoming(path)
            .iter()
            .any(|incoming| incoming.from != *path);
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
            "status":status,"symbols":[],"imports":[],"uses":[],"usedBy":used_by,"ambiguous":[],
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
