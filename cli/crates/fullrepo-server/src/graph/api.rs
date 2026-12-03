//! REST endpoints of the repository map and dependency graph.

use super::{
    query::{self, Hop, Lookup},
    runtime::{ensure, load, Ensured},
    store::{FileEntry, Graph},
};
use crate::{
    auth::User,
    browse::{branch_tip, commit_id, commit_not_found, commit_ref_target, load_commit, path_name},
    error::{ApiError, Result},
    files::missing_file,
    path_rules::changed_paths,
    repositories::{authorized, Access, Repository},
    search::{number, query_params, validate_ref, visible},
    stats::invalid_field,
    AppState,
};
use axum::{
    extract::{Extension, Path, RawQuery, State},
    routing::get,
    Json, Router,
};
use fullrepo_core::line_merge::{line_changes, LineChange};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::Duration,
};

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;
const MAX_IMPACT_PATHS: usize = 50;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/graph/status", get(status))
        .route("/api/repositories/{key}/graph/map", get(map))
        .route("/api/repositories/{key}/graph/file", get(file))
        .route("/api/repositories/{key}/graph/symbol", get(symbol))
        .route("/api/repositories/{key}/graph/impact", get(impact))
        .route("/api/admin/graph/cache", get(cache_metrics))
}

async fn cache_metrics(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> Result<Json<Value>> {
    if !user.is_admin {
        return Err(ApiError::forbidden(
            "System administrator access is required",
        ));
    }
    Ok(Json(state.graph.cache.metrics()))
}

struct Request {
    repo: Repository,
    params: HashMap<String, String>,
    reference: String,
    commit: String,
}

impl Request {
    fn limit(&self) -> Result<usize> {
        Ok(number(&self.params, "limit", 1..=MAX_LIMIT, DEFAULT_LIMIT)? as usize)
    }

    fn candidates(&self) -> Result<bool> {
        match self.params.get("include").map(String::as_str) {
            None => Ok(false),
            Some("candidates") => Ok(true),
            Some(_) => Err(invalid_field("include", "Use candidates")),
        }
    }

    fn path(&self, field: &str) -> Result<&str> {
        let path = self
            .params
            .get(field)
            .ok_or_else(|| invalid_field(field, "Path is required"))?;
        path_name(path).map_err(|_| invalid_field(field, "Invalid file path"))?;
        Ok(path)
    }

    fn envelope(&self, graph: &Graph, mut body: Value) -> Json<Value> {
        let object = body.as_object_mut().unwrap();
        object.insert("commit".into(), json!(self.commit));
        object.insert("ref".into(), json!(self.reference));
        object.insert(
            "status".into(),
            json!(if graph.is_partial() {
                "partial"
            } else {
                "ready"
            }),
        );
        object.insert("coverage".into(), graph.coverage());
        Json(body)
    }

    /// The graph is not available: building, or its build was aborted and is not retried yet.
    fn unavailable(&self, state: &AppState) -> Json<Value> {
        match state.graph.failure(self.repo.id, &self.commit) {
            Some(reason) => self.failed(reason),
            None => Json(json!({"status":"building","commit":self.commit,"ref":self.reference})),
        }
    }

    fn failed(&self, reason: &str) -> Json<Value> {
        Json(json!({"status":"failed","reason":reason,"commit":self.commit,"ref":self.reference}))
    }
}

/// Resolves a branch, tag or commit id of this repository.
async fn resolve(state: &AppState, repo: &Repository, reference: &str) -> Result<String> {
    validate_ref(reference)?;
    let mut conn = state.pool.acquire().await?;
    if commit_id(reference).is_ok() {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT commit_id FROM fullrepo_commits WHERE repository_id=$1 AND commit_id=$2",
        )
        .bind(repo.id)
        .bind(reference)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(id) = id {
            return Ok(id);
        }
    }
    if let Some(id) = commit_ref_target(&mut conn, repo.id, reference).await? {
        return Ok(id);
    }
    // A fresh repository has a default branch without a commit.
    let _ = branch_tip(&mut *conn, repo.id, reference).await?;
    Err(commit_not_found(reference))
}

async fn prepare(
    state: &AppState,
    user: &User,
    key: &str,
    raw: Option<&str>,
    default_reference: bool,
) -> Result<Request> {
    let repo = authorized(&state.pool, user, key, Access::Read).await?;
    let params = query_params(raw)?;
    let reference = params
        .get("ref")
        .cloned()
        .unwrap_or_else(|| repo.default_branch.clone());
    // `base`/`head` impact requests name their own commits.
    let commit = if default_reference || params.contains_key("ref") {
        resolve(state, &repo, &reference).await?
    } else {
        String::new()
    };
    Ok(Request {
        repo,
        params,
        reference,
        commit,
    })
}

async fn graph_of(state: &AppState, repo: &Repository, commit: &str) -> Result<Option<Arc<Graph>>> {
    let wait = Duration::from_millis(state.config.fullrepo.graph.request_build_timeout_ms);
    match ensure(state, repo.id, commit, Some(wait)).await? {
        Ensured::Ready(graph) => Ok(Some(graph)),
        Ensured::Building | Ensured::Failed(_) => Ok(None),
    }
}

/// Files linked to each of `paths` by exact or resolved edges: (imports, used by). None while the
/// graph of `commit` is not available. Paths without analysis map to empty lists.
pub(crate) async fn neighbors(
    state: &AppState,
    repo: &Repository,
    commit: &str,
    paths: &[String],
) -> Result<Option<BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)>>> {
    let Some(graph) = graph_of(state, repo, commit).await? else {
        return Ok(None);
    };
    let proven = |confidence| confidence != super::model::Confidence::Candidate;
    Ok(Some(
        paths
            .iter()
            .map(|path| {
                let imports = graph.entry(path).map_or_else(BTreeSet::new, |entry| {
                    entry
                        .links
                        .edges
                        .iter()
                        .filter(|edge| proven(edge.confidence) && edge.to_path != *path)
                        .filter(|edge| visible(repo, &edge.to_path))
                        .map(|edge| edge.to_path.clone())
                        .collect()
                });
                let used_by = query::users(&graph, path, None)
                    .into_iter()
                    .filter(|(from, edge)| {
                        proven(edge.confidence) && *from != path && visible(repo, from)
                    })
                    .map(|(from, _)| from.to_owned())
                    .collect();
                (path.clone(), (imports, used_by))
            })
            .collect(),
    ))
}

/// Hash of `path` in a commit, None if absent there.
async fn path_hash(
    state: &AppState,
    repo: i64,
    commit: &str,
    path: &str,
) -> Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT files->>$3 FROM fullrepo_commits WHERE repository_id=$1 AND commit_id=$2",
    )
    .bind(repo)
    .bind(commit)
    .bind(path)
    .fetch_optional(&state.pool)
    .await?
    .flatten())
}

async fn status(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let request = prepare(&state, &user, &key, raw.as_deref(), true).await?;
    let commit = &request.commit;
    if let Some(graph) = load(&state, request.repo.id, commit)
        .await
        .map_err(ApiError::internal)?
    {
        let ready = !graph.is_partial();
        return Ok(Json(json!({"commit":commit,"ref":request.reference,
            "status":if ready { "ready" } else { "partial" },"coverage":graph.coverage(),
            "builtFrom":graph.built_from,"stats":graph.stats})));
    }
    let building = state.graph.is_building(request.repo.id, commit);
    let status = if building || index_complete(&state, &request).await? {
        // Starts the build when nobody has; a fast one is visible on the next call.
        let wait = Some(Duration::ZERO);
        match ensure(&state, request.repo.id, commit, wait).await? {
            Ensured::Ready(graph) => {
                return Ok(request.envelope(
                    &graph,
                    json!({"builtFrom":graph.built_from,"stats":graph.stats}),
                ));
            }
            Ensured::Failed(reason) => {
                return Ok(Json(
                    json!({"commit":commit,"ref":request.reference,"status":"failed","reason":reason,
                    "coverage":Value::Null,"builtFrom":Value::Null,"stats":Value::Null}),
                ));
            }
            Ensured::Building => {}
        }
        "building"
    } else {
        "pending_index"
    };
    Ok(Json(
        json!({"commit":commit,"ref":request.reference,"status":status,
        "coverage":Value::Null,"builtFrom":Value::Null,"stats":Value::Null}),
    ))
}

/// Whether every supported file of the commit is indexed (so a build would not be partial).
async fn index_complete(state: &AppState, request: &Request) -> Result<bool> {
    let commit = load_commit(&state.pool, request.repo.id, &request.commit)
        .await?
        .ok_or_else(|| commit_not_found(&request.commit))?;
    let hashes: Vec<&str> = commit
        .files
        .iter()
        .filter(|(path, _)| super::model::Lang::from_path(path).is_some())
        .filter_map(|(_, hash)| hash.as_deref())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let indexed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_search_blobs WHERE repository_id=$1 AND hash=ANY($2)",
    )
    .bind(request.repo.id)
    .bind(&hashes)
    .fetch_one(&state.pool)
    .await?;
    Ok(indexed as usize >= hashes.len())
}

async fn map(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let request = prepare(&state, &user, &key, raw.as_deref(), true).await?;
    let depth = number(&request.params, "depth", 1..=4, 2)? as usize;
    let limit = request.limit()?;
    let base = request
        .params
        .get("path")
        .map_or("", |path| path.trim_matches('/'));
    if !base.is_empty() {
        path_name(base).map_err(|_| invalid_field("path", "Invalid directory path"))?;
        if !visible(&request.repo, base) {
            return Err(missing_file(base, &request.reference));
        }
    }
    let Some(graph) = graph_of(&state, &request.repo, &request.commit).await? else {
        return Ok(request.unavailable(&state));
    };
    let visible = |path: &str| visible(&request.repo, path);
    let body = query::map(&graph, base, depth, limit, &visible);
    Ok(request.envelope(&graph, body))
}

async fn file(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let request = prepare(&state, &user, &key, raw.as_deref(), true).await?;
    let path = request.path("path")?;
    let (limit, candidates) = (request.limit()?, request.candidates()?);
    if !visible(&request.repo, path)
        || path_hash(&state, request.repo.id, &request.commit, path)
            .await?
            .is_none()
    {
        return Err(missing_file(path, &request.reference));
    }
    let Some(graph) = graph_of(&state, &request.repo, &request.commit).await? else {
        return Ok(request.unavailable(&state));
    };
    let visible = |path: &str| visible(&request.repo, path);
    let body = query::file(&graph, path, candidates, limit, &visible);
    Ok(request.envelope(&graph, body))
}

fn ambiguous_symbol(path: &str, name: &str, matches: Vec<Value>) -> ApiError {
    ApiError::new(
        400,
        "ambiguous_symbol",
        format!("Several symbols named {name} in {path}; use Class.method"),
    )
    .with_extra(json!({"matches":matches}))
}

fn symbol_missing(path: &str, name: &str) -> ApiError {
    ApiError::new(
        404,
        "symbol_not_found",
        format!("Symbol not found: {name} in {path}"),
    )
}

async fn symbol(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let request = prepare(&state, &user, &key, raw.as_deref(), true).await?;
    let path = request.path("path")?;
    let name = request
        .params
        .get("name")
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid_field("name", "Symbol name is required"))?;
    let (limit, candidates) = (request.limit()?, request.candidates()?);
    if !visible(&request.repo, path)
        || path_hash(&state, request.repo.id, &request.commit, path)
            .await?
            .is_none()
    {
        return Err(missing_file(path, &request.reference));
    }
    let Some(graph) = graph_of(&state, &request.repo, &request.commit).await? else {
        return Ok(request.unavailable(&state));
    };
    let entry = graph
        .entry(path)
        .ok_or_else(|| symbol_missing(path, name))?;
    let index = match query::find_symbol(path, entry, name) {
        Lookup::One(index) => index,
        Lookup::Missing => return Err(symbol_missing(path, name)),
        Lookup::Several(matches) => return Err(ambiguous_symbol(path, name, matches)),
    };
    let visible = |path: &str| visible(&request.repo, path);
    let body = query::symbol(&graph, path, entry, index, candidates, limit, &visible);
    Ok(request.envelope(&graph, body))
}

/// Same symbol in another version of the file: name, kind and container name agree.
fn counterpart(from: &FileEntry, index: u32, to: &FileEntry) -> Option<u32> {
    let symbol = &from.symbols[index as usize];
    let container = |entry: &FileEntry, symbol: &super::model::SymbolFact| {
        symbol
            .container
            .and_then(|index| entry.symbols.get(index as usize))
            .map(|container| container.name.clone())
    };
    let wanted = container(from, symbol);
    (0..to.symbols.len() as u32).find(|&candidate| {
        let other = &to.symbols[candidate as usize];
        other.name == symbol.name && other.kind == symbol.kind && container(to, other) == wanted
    })
}

/// One hop from things that exist only in the base graph (deleted files, removed symbols) to the
/// files that used them there and still exist in the head graph.
fn base_hops(base: &Graph, head: &Graph, path: &str, symbol: Option<u32>, hops: &mut Vec<Hop>) {
    let via = match (base.entry(path), symbol) {
        (Some(_), Some(_)) => query::label(base, &(path.to_owned(), symbol)),
        _ => path.to_owned(),
    };
    for (from, edge) in query::users(base, path, symbol) {
        let (Some(before), Some(after)) = (base.entry(from), head.entry(from)) else {
            continue;
        };
        let from_symbol = edge
            .from_symbol
            .and_then(|index| counterpart(before, index, after));
        hops.push(Hop {
            node: (from.to_owned(), from_symbol),
            confidence: edge.confidence,
            via: via.clone(),
        });
    }
}

async fn texts(state: &AppState, repo: i64, hashes: &[&str]) -> Result<HashMap<String, String>> {
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT hash,content FROM fullrepo_search_blobs
         WHERE repository_id=$1 AND hash=ANY($2) AND status='text'",
    )
    .bind(repo)
    .bind(hashes)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(hash, content)| Some((hash, content?)))
        .collect())
}

/// 1-based lines of the new text that changed; a deletion marks the line that follows it.
fn changed_lines(old: &str, new: &str) -> BTreeSet<u32> {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let mut lines = BTreeSet::new();
    let mut line = 1u32;
    for change in line_changes(&old, &new) {
        match change {
            LineChange::Equal => line += 1,
            LineChange::Insert => {
                lines.insert(line);
                line += 1;
            }
            LineChange::Delete => {
                lines.insert(line);
            }
        }
    }
    lines
}

/// Innermost symbol whose range contains `line`.
fn symbol_at(entry: &FileEntry, line: u32) -> Option<u32> {
    (0..entry.symbols.len() as u32)
        .filter(|&index| {
            let symbol = &entry.symbols[index as usize];
            symbol.line <= line && line <= symbol.end_line.max(symbol.line)
        })
        .min_by_key(|&index| {
            let symbol = &entry.symbols[index as usize];
            symbol.end_line.max(symbol.line) - symbol.line
        })
}

/// A changed file as reported: status (comparisons only), touched symbols, removed symbol names.
struct Change {
    path: String,
    status: Option<&'static str>,
    touched: Vec<u32>,
    removed: Vec<String>,
}

#[derive(Default)]
struct Starts {
    files: BTreeSet<String>,
    symbols: BTreeSet<(String, u32)>,
    hops: Vec<Hop>,
    changed: Vec<Change>,
    not_analyzed: BTreeSet<String>,
}

pub(crate) async fn impact(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let mut request = prepare(&state, &user, &key, raw.as_deref(), false).await?;
    let limit = request.limit()?;
    let candidates = request.candidates()?;
    let max_depth = state.config.fullrepo.graph.max_impact_depth;
    let depth = number(&request.params, "depth", 1..=max_depth, 2.min(max_depth))? as usize;
    let modes = ["paths", "symbol", "base"]
        .iter()
        .filter(|mode| request.params.contains_key(**mode))
        .count();
    if modes != 1 || request.params.contains_key("base") != request.params.contains_key("head") {
        return Err(invalid_field(
            "paths",
            "Supply exactly one of paths, symbol, or base with head",
        ));
    }
    let comparing = request.params.contains_key("base");
    if comparing {
        let head = request.params["head"].clone();
        request.reference = head.clone();
        request.commit = resolve(&state, &request.repo, &head).await?;
    } else if request.commit.is_empty() {
        let reference = request.reference.clone();
        request.commit = resolve(&state, &request.repo, &reference).await?;
    }
    let base_commit = if comparing {
        Some(resolve(&state, &request.repo, &request.params["base"].clone()).await?)
    } else {
        None
    };
    let Some(graph) = graph_of(&state, &request.repo, &request.commit).await? else {
        return Ok(request.unavailable(&state));
    };
    let base_graph = match &base_commit {
        Some(commit) => match graph_of(&state, &request.repo, commit).await? {
            Some(base) => Some(base),
            None => return Ok(request.unavailable(&state)),
        },
        None => None,
    };
    let repo = &request.repo;
    let mut starts = Starts::default();
    if let Some(list) = request.params.get("paths") {
        let paths: Vec<&str> = list.split(',').filter(|path| !path.is_empty()).collect();
        if paths.is_empty() || paths.len() > MAX_IMPACT_PATHS {
            return Err(invalid_field(
                "paths",
                "Supply 1 to 50 comma-separated paths",
            ));
        }
        for path in paths {
            path_name(path).map_err(|_| invalid_field("paths", "Invalid file path"))?;
            if !visible(repo, path)
                || path_hash(&state, repo.id, &request.commit, path)
                    .await?
                    .is_none()
            {
                return Err(missing_file(path, &request.reference));
            }
            if graph.entry(path).is_some() {
                starts.files.insert(path.to_owned());
            } else {
                starts.not_analyzed.insert(path.to_owned());
            }
            starts.changed.push(Change {
                path: path.to_owned(),
                status: None,
                touched: Vec::new(),
                removed: Vec::new(),
            });
        }
    } else if let Some(spec) = request.params.get("symbol") {
        let (path, name) = spec
            .split_once('#')
            .filter(|(path, name)| !path.is_empty() && !name.is_empty())
            .ok_or_else(|| invalid_field("symbol", "Use path#name"))?;
        path_name(path).map_err(|_| invalid_field("symbol", "Invalid file path"))?;
        if !visible(repo, path)
            || path_hash(&state, repo.id, &request.commit, path)
                .await?
                .is_none()
        {
            return Err(missing_file(path, &request.reference));
        }
        let entry = graph
            .entry(path)
            .ok_or_else(|| symbol_missing(path, name))?;
        match query::find_symbol(path, entry, name) {
            Lookup::One(index) => {
                starts.symbols.insert((path.to_owned(), index));
                starts.changed.push(Change {
                    path: path.to_owned(),
                    status: None,
                    touched: vec![index],
                    removed: Vec::new(),
                });
            }
            Lookup::Missing => return Err(symbol_missing(path, name)),
            Lookup::Several(matches) => return Err(ambiguous_symbol(path, name, matches)),
        }
    } else {
        let base = base_graph.as_ref().unwrap();
        compare(
            &state,
            repo,
            base,
            &graph,
            base_commit.as_deref().unwrap(),
            &request.commit,
            &mut starts,
        )
        .await?;
    }

    let visible_path = |path: &str| visible(repo, path);
    let impacted = query::reverse_bfs(
        &graph,
        &starts.files,
        &starts.symbols,
        &starts.hops,
        depth,
        false,
        &visible_path,
    );
    let mut body = json!({});
    let mut truncated = serde_json::Map::new();
    let in_impacted: BTreeSet<&query::Node> = impacted.iter().map(|hit| &hit.node).collect();
    if candidates {
        let all = query::reverse_bfs(
            &graph,
            &starts.files,
            &starts.symbols,
            &starts.hops,
            depth,
            true,
            &visible_path,
        );
        let guesses: Vec<Value> = all
            .iter()
            .filter(|hit| {
                hit.confidence == super::model::Confidence::Candidate
                    && !in_impacted.contains(&hit.node)
            })
            .map(|hit| query::hit_json(&graph, hit))
            .collect();
        body["candidates"] = json!(query::cut(guesses, limit, "candidates", &mut truncated));
    }
    let mut dynamic_paths: BTreeSet<&str> = starts
        .changed
        .iter()
        .map(|change| change.path.as_str())
        .collect();
    dynamic_paths.extend(impacted.iter().map(|hit| hit.node.0.as_str()));
    let dynamic: Vec<Value> = dynamic_paths
        .into_iter()
        .filter_map(|path| Some((path, graph.entry(path)?)))
        .flat_map(|(path, entry)| {
            entry
                .dynamic
                .iter()
                .map(move |item| json!({"path":path,"line":item.line,"reason":item.reason}))
        })
        .collect();
    let changed: Vec<Value> = starts
        .changed
        .iter()
        .map(|change| {
            let path = &change.path;
            let touched: Vec<Value> = graph.entry(path).map_or_else(Vec::new, |entry| {
                change
                    .touched
                    .iter()
                    .map(|&index| query::symbol_json(path, entry, index))
                    .collect()
            });
            json!({"path":path,"status":change.status,"symbols":touched,"removedSymbols":change.removed})
        })
        .collect();
    let impacted_json: Vec<Value> = impacted
        .iter()
        .map(|hit| query::hit_json(&graph, hit))
        .collect();
    body["changed"] = json!(query::cut(changed, limit, "changed", &mut truncated));
    body["impacted"] = json!(query::cut(impacted_json, limit, "impacted", &mut truncated));
    body["dynamic"] = json!(query::cut(dynamic, limit, "dynamic", &mut truncated));
    body["notAnalyzed"] = json!(starts.not_analyzed);
    body["depth"] = json!(depth);
    body["truncated"] = json!(truncated);
    Ok(request.envelope(&graph, body))
}

/// Fills `starts` from the difference between two commits.
async fn compare(
    state: &AppState,
    repo: &Repository,
    base: &Graph,
    head: &Graph,
    base_commit: &str,
    head_commit: &str,
    starts: &mut Starts,
) -> Result<()> {
    let load = |id: &str| {
        let id = id.to_owned();
        async move {
            load_commit(&state.pool, repo.id, &id)
                .await?
                .ok_or_else(|| commit_not_found(&id))
        }
    };
    let (before, after) = (load(base_commit).await?, load(head_commit).await?);
    let present = |files: &BTreeMap<String, Option<String>>| -> BTreeMap<String, String> {
        files
            .iter()
            .filter_map(|(path, hash)| Some((path.clone(), hash.clone()?)))
            .collect()
    };
    let (before, after) = (present(&before.files), present(&after.files));
    let paths: Vec<&str> = changed_paths(&before, &after)
        .filter(|path| visible(repo, path))
        .collect();
    let wanted: Vec<&str> = paths
        .iter()
        .flat_map(|path| [before.get(*path), after.get(*path)])
        .flatten()
        .map(String::as_str)
        .collect();
    let texts = texts(state, repo.id, &wanted).await?;
    for path in paths {
        let status = match (before.get(path), after.get(path)) {
            (None, _) => "added",
            (_, None) => "deleted",
            _ => "modified",
        };
        let mut touched = Vec::new();
        let mut removed = Vec::new();
        match status {
            "added" => {
                if head.entry(path).is_some() {
                    starts.files.insert(path.to_owned());
                } else {
                    starts.not_analyzed.insert(path.to_owned());
                }
            }
            "deleted" => {
                if base.entry(path).is_some() {
                    base_hops(base, head, path, None, &mut starts.hops);
                } else {
                    starts.not_analyzed.insert(path.to_owned());
                }
            }
            _ => {
                let Some(entry) = head.entry(path) else {
                    starts.not_analyzed.insert(path.to_owned());
                    starts.changed.push(Change {
                        path: path.to_owned(),
                        status: Some(status),
                        touched,
                        removed,
                    });
                    continue;
                };
                if let Some(old) = base.entry(path) {
                    for index in 0..old.symbols.len() as u32 {
                        if counterpart(old, index, entry).is_none() {
                            removed.push(Graph::symbol_name(old, index));
                            base_hops(base, head, path, Some(index), &mut starts.hops);
                        }
                    }
                }
                match (texts.get(&before[path]), texts.get(&after[path])) {
                    (Some(old), Some(new)) => {
                        let mut outside = false;
                        for line in changed_lines(old, new) {
                            match symbol_at(entry, line) {
                                Some(index) => {
                                    if !touched.contains(&index) {
                                        touched.push(index);
                                    }
                                }
                                None => outside = true,
                            }
                        }
                        for &index in &touched {
                            starts.symbols.insert((path.to_owned(), index));
                        }
                        // Changes outside every symbol (imports, top-level code) affect the whole file.
                        if outside {
                            starts.files.insert(path.to_owned());
                        }
                    }
                    // Without both texts the changed lines are unknown: the whole file counts.
                    _ => {
                        starts.files.insert(path.to_owned());
                    }
                }
            }
        }
        if Lang::from_path(path).is_none() {
            starts.not_analyzed.insert(path.to_owned());
        }
        starts.changed.push(Change {
            path: path.to_owned(),
            status: Some(status),
            touched,
            removed,
        });
    }
    Ok(())
}

use super::model::Lang;
