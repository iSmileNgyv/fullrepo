//! N — Incremental AI context (docs/AI-NATIVE-N-CONTRACT.md). Stateless and computed by the server:
//! blob and symbol hashes, what changed since a commit, and a budgeted package for given paths.
//! Nothing an AI writes is stored here; agent memory lives outside FullRepo. The client keeps the
//! hashes and the `asOf` commit it received and sends them back to skip what it already knows.

use crate::{
    auth::User,
    browse::{load_commit_ref, path_name},
    commits::Snapshot,
    docs,
    error::{ApiError, Input, Result},
    files::read_stored_blob,
    graph::{self, model::Lang},
    path_rules::changed_paths,
    repositories::{authorized, Access, Repository},
    search::{number, query_params, visible},
    stats::invalid_field,
    storage, tasks, AppState,
};
use axum::{
    extract::{Extension, Path, RawQuery, State},
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDateTime;
use fullrepo_core::line_merge::{is_binary, line_changes, LineChange};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_PATHS: usize = 50;
const MAX_ITEMS: usize = 500;
/// Blobs read and analyzed for symbol hashes in one request.
const MAX_ANALYZED: usize = 100;
const MAX_MOVED: usize = 10;
const MAX_NEIGHBORS: usize = 100;
const MAX_ROWS: i64 = 50;
const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;
const DEFAULT_BUDGET: i64 = 20_000;
const ACTIVE_FINDINGS: &str = "('open','confirmed','needs_recheck')";
const MAX_READS: usize = 20;
const DEFAULT_READ_BYTES: i64 = 100_000;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/context/files", get(files))
        .route("/api/repositories/{key}/context/changes", get(changes))
        .route("/api/repositories/{key}/context/freshness", post(freshness))
        .route("/api/repositories/{key}/context/read", post(read))
}

// ---------------------------------------------------------------- symbols and hashes

struct Symbol {
    /// `Class.method` for methods, the plain name otherwise.
    name: String,
    plain: String,
    kind: String,
    line: u32,
    end_line: u32,
    hash: String,
}

impl Symbol {
    fn json(&self) -> Value {
        json!({"name":self.name,"kind":self.kind,"line":self.line,"endLine":self.end_line,"hash":self.hash})
    }

    /// Same matching as the graph: `Class.method` names the method, a plain name any symbol. A Rust
    /// method, named `impl Type.method`, also answers to `Type.method`.
    fn named(&self, name: &str) -> bool {
        if name.contains('.') {
            self.name == name || self.name.strip_prefix("impl ") == Some(name)
        } else {
            self.plain == name
        }
    }
}

/// Hash of a symbol's lines without their common indentation, trailing spaces and blank lines:
/// moving the symbol or shifting it as a whole keeps the hash; any other edit, including a change of
/// indentation inside it (a block in Python), changes it.
fn range_hash(lines: &[&str], start: u32, end: u32) -> String {
    let mut hasher = Sha256::new();
    let from = (start as usize).saturating_sub(1);
    let to = (end.max(start) as usize).min(lines.len());
    let lines: Vec<&str> = lines
        .get(from..to)
        .unwrap_or_default()
        .iter()
        .map(|line| line.trim_end())
        .filter(|line| !line.is_empty())
        .collect();
    let indent = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let common = lines.iter().map(|line| indent(line)).min().unwrap_or(0);
    for line in lines {
        hasher.update(&line.as_bytes()[common..]);
        hasher.update(b"\n");
    }
    hasher.finalize()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

struct Analysis {
    /// text | binary | too_large
    status: &'static str,
    lines: Option<usize>,
    /// None when the language has no analyzer or the blob is not text.
    symbols: Option<Vec<Symbol>>,
    text: Option<String>,
}

fn analyze_text(path: &str, text: String) -> Analysis {
    let lines: Vec<&str> = text.lines().collect();
    let symbols = Lang::from_path(path).map(|lang| {
        let facts = graph::lang::extract(lang, &text);
        facts
            .symbols
            .iter()
            .map(|symbol| Symbol {
                name: match symbol
                    .container
                    .and_then(|index| facts.symbols.get(index as usize))
                {
                    Some(container) => format!("{}.{}", container.name, symbol.name),
                    None => symbol.name.clone(),
                },
                plain: symbol.name.clone(),
                kind: symbol.kind.clone(),
                line: symbol.line,
                end_line: symbol.end_line.max(symbol.line),
                hash: range_hash(&lines, symbol.line, symbol.end_line),
            })
            .collect()
    });
    Analysis {
        status: "text",
        lines: Some(lines.len()),
        symbols,
        text: None,
    }
    .with_text(text)
}

impl Analysis {
    fn with_text(mut self, text: String) -> Self {
        self.text = Some(text);
        self
    }

    fn not_text(status: &'static str) -> Self {
        Analysis {
            status,
            lines: None,
            symbols: None,
            text: None,
        }
    }
}

/// Reads and analyzes (path, blob hash) pairs of this repository. Blobs above the search size
/// limit and binary blobs are not analyzed.
async fn analyze(
    state: &AppState,
    repo: i64,
    wanted: Vec<(String, String)>,
) -> Result<HashMap<(String, String), Analysis>> {
    let hashes: Vec<String> = wanted
        .iter()
        .map(|(_, hash)| hash.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let stored = storage::blobs(&state.pool, repo, &hashes).await?;
    let max = state.config.fullrepo.search.max_file_bytes;
    let mut texts: HashMap<String, std::result::Result<String, &'static str>> = HashMap::new();
    for hash in hashes {
        let Some(blob) = stored.get(&hash) else {
            continue;
        };
        let bytes = read_stored_blob(state, &blob.storage_path, Some(max)).await?;
        let text = if bytes.len() > max {
            Err("too_large")
        } else if is_binary(&bytes) {
            Err("binary")
        } else {
            String::from_utf8(bytes).map_err(|_| "binary")
        };
        texts.insert(hash, text);
    }
    tokio::task::spawn_blocking(move || {
        wanted
            .into_iter()
            .filter_map(|(path, hash)| {
                let analysis = match texts.get(&hash)? {
                    Ok(text) => analyze_text(&path, text.clone()),
                    Err(status) => Analysis::not_text(status),
                };
                Some(((path, hash), analysis))
            })
            .collect()
    })
    .await
    .map_err(ApiError::internal)
}

// ---------------------------------------------------------------- shared helpers

fn present(commit: &Snapshot, repo: &Repository) -> BTreeMap<String, String> {
    commit
        .files
        .iter()
        .filter(|(path, _)| visible(repo, path))
        .filter_map(|(path, hash)| Some((path.clone(), hash.clone()?)))
        .collect()
}

fn path_list(field: &str, list: &str) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for path in list.split(',').filter(|path| !path.is_empty()) {
        path_name(path).map_err(|_| invalid_field(field, "Invalid file path"))?;
        if !paths.iter().any(|known| known == path) {
            paths.push(path.to_owned());
        }
    }
    if paths.len() > MAX_PATHS {
        return Err(invalid_field(field, "Supply at most 50 paths"));
    }
    Ok(paths)
}

#[derive(serde::Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Finding {
    id: i64,
    branch: String,
    path: String,
    line_start: Option<i32>,
    line_end: Option<i32>,
    severity: String,
    status: String,
    title: String,
}

/// Findings on these paths that are still active or changed status after `since`.
async fn findings(
    state: &AppState,
    repo: i64,
    paths: &[&str],
    since: Option<NaiveDateTime>,
) -> Result<Vec<Value>> {
    let rows: Vec<Finding> = sqlx::query_as(&format!(
        "SELECT id,branch,path,line_start,line_end,severity,status,title FROM fullrepo_findings
         WHERE repository_id=$1 AND path=ANY($2)
         AND (status IN {ACTIVE_FINDINGS} OR created_at>$3 OR status_changed_at>$3)
         ORDER BY id DESC LIMIT $4"
    ))
    .bind(repo)
    .bind(paths)
    .bind(since)
    .bind(MAX_ROWS)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.into_iter().map(|row| json!(row)).collect())
}

async fn bound_docs(state: &AppState, repo: i64, paths: &[&str]) -> Result<Value> {
    let paths: BTreeSet<String> = paths.iter().map(|path| (*path).to_owned()).collect();
    let mut conn = state.pool.acquire().await?;
    Ok(json!(docs::bound(&mut conn, repo, Some(&paths)).await?))
}

// ---------------------------------------------------------------- POST /context/freshness

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownFile {
    path: String,
    hash: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownSymbol {
    path: String,
    name: String,
    hash: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Known {
    #[serde(rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    files: Vec<KnownFile>,
    #[serde(default)]
    symbols: Vec<KnownSymbol>,
}

fn check_known(known: &Known) -> Result<()> {
    let count = known.files.len() + known.symbols.len();
    if count == 0 || count > MAX_ITEMS {
        return Err(invalid_field(
            "files",
            "Supply 1 to 500 files and symbols in total",
        ));
    }
    let items = known
        .files
        .iter()
        .map(|file| ("files", &file.path, &file.hash, None))
        .chain(
            known
                .symbols
                .iter()
                .map(|symbol| ("symbols", &symbol.path, &symbol.hash, Some(&symbol.name))),
        );
    for (field, path, hash, name) in items {
        path_name(path).map_err(|_| invalid_field(field, "Invalid file path"))?;
        if hash.is_empty() || hash.len() > 128 {
            return Err(invalid_field(field, "Invalid hash"));
        }
        if name.is_some_and(|name| name.is_empty() || name.len() > 300) {
            return Err(invalid_field(field, "Invalid symbol name"));
        }
    }
    Ok(())
}

async fn freshness(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(known): Input<Known>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    check_known(&known)?;
    let reference = known
        .reference
        .clone()
        .unwrap_or_else(|| repo.default_branch.clone());
    let commit = load_commit_ref(&state.pool, repo.id, &reference).await?;
    let files = present(&commit, &repo);
    let mut by_hash: Option<HashMap<&str, Vec<&str>>> = None;
    let (mut fresh, mut stale) = (0, 0);
    let mut file_results = Vec::new();
    for file in &known.files {
        let current = files.get(&file.path);
        let mut item = json!({"path":file.path});
        if current == Some(&file.hash) {
            fresh += 1;
            item["status"] = json!("fresh");
        } else {
            stale += 1;
            item["status"] = json!(if current.is_some() {
                "changed"
            } else {
                "deleted"
            });
            item["hash"] = json!(current);
            let by_hash = by_hash.get_or_insert_with(|| {
                let mut map: HashMap<&str, Vec<&str>> = HashMap::new();
                for (path, hash) in &files {
                    map.entry(hash.as_str()).or_default().push(path.as_str());
                }
                map
            });
            // Same content elsewhere: a rename or copy. The client's knowledge holds for these paths.
            let moved: Vec<&str> = by_hash
                .get(file.hash.as_str())
                .into_iter()
                .flatten()
                .copied()
                .filter(|path| *path != file.path)
                .take(MAX_MOVED)
                .collect();
            if !moved.is_empty() {
                if current.is_none() {
                    item["status"] = json!("moved");
                }
                item["sameContentAt"] = json!(moved);
            }
        }
        file_results.push(item);
    }

    let wanted: Vec<(String, String)> = known
        .symbols
        .iter()
        .filter_map(|symbol| Some((symbol.path.clone(), files.get(&symbol.path)?.clone())))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_ANALYZED)
        .collect();
    let analyzed = analyze(&state, repo.id, wanted).await?;
    let mut symbol_results = Vec::new();
    for symbol in &known.symbols {
        let mut item = json!({"path":symbol.path,"name":symbol.name});
        let status = match files.get(&symbol.path) {
            None => "deleted",
            Some(hash) => match analyzed.get(&(symbol.path.clone(), hash.clone())) {
                None => "not_checked",
                Some(Analysis { symbols: None, .. }) => "not_analyzed",
                Some(Analysis {
                    symbols: Some(list),
                    ..
                }) => {
                    let matches: Vec<&Symbol> = list
                        .iter()
                        .filter(|item| item.named(&symbol.name))
                        .collect();
                    let same = matches.iter().find(|item| item.hash == symbol.hash);
                    match (same, matches.first()) {
                        (_, None) => "missing",
                        (Some(found), _) => {
                            item["line"] = json!(found.line);
                            item["endLine"] = json!(found.end_line);
                            "fresh"
                        }
                        (None, Some(current)) => {
                            item["line"] = json!(current.line);
                            item["endLine"] = json!(current.end_line);
                            item["hash"] = json!(current.hash);
                            if matches.len() > 1 {
                                item["matches"] = json!(matches.len());
                            }
                            "changed"
                        }
                    }
                }
            },
        };
        if status == "fresh" {
            fresh += 1;
        } else {
            stale += 1;
        }
        item["status"] = json!(status);
        symbol_results.push(item);
    }
    Ok(Json(
        json!({"ref":reference,"commit":commit.id,"fresh":fresh,"stale":stale,
        "files":file_results,"symbols":symbol_results}),
    ))
}

// ---------------------------------------------------------------- POST /context/read

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReadItem {
    path: String,
    start_line: Option<u32>,
    end_line: Option<u32>,
    symbol: Option<String>,
    known_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Reads {
    #[serde(rename = "ref")]
    reference: Option<String>,
    files: Vec<ReadItem>,
    max_bytes: Option<i64>,
}

fn check_reads(reads: &Reads, max: usize) -> Result<usize> {
    if reads.files.is_empty() || reads.files.len() > MAX_READS {
        return Err(invalid_field("files", "Supply 1 to 20 files"));
    }
    for item in &reads.files {
        path_name(&item.path).map_err(|_| invalid_field("files", "Invalid file path"))?;
        if item.symbol.is_some() && (item.start_line.is_some() || item.end_line.is_some()) {
            return Err(invalid_field(
                "files",
                "Use either symbol or startLine/endLine",
            ));
        }
        if item.start_line == Some(0)
            || item.end_line == Some(0)
            || item
                .start_line
                .zip(item.end_line)
                .is_some_and(|(a, b)| b < a)
        {
            return Err(invalid_field("files", "Invalid line range"));
        }
    }
    let bytes = reads.max_bytes.unwrap_or(DEFAULT_READ_BYTES);
    if !(1_000..=max as i64).contains(&bytes) {
        return Err(invalid_field(
            "maxBytes",
            &format!("Use 1000 to {max} bytes"),
        ));
    }
    Ok(bytes as usize)
}

/// Lines `start..=end` (1-based, clamped) of `text` and the clamped range.
fn slice_lines(text: &str, start: u32, end: Option<u32>) -> (String, u32, u32) {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let total = lines.len() as u32;
    let end = end.unwrap_or(total).min(total);
    let start = start.max(1);
    if start > end {
        return (String::new(), start, end);
    }
    (lines[start as usize - 1..end as usize].concat(), start, end)
}

/// Several files, line ranges or symbols (by name) of one ref in one answer, within `maxBytes` of
/// content. A failing item carries its error; it does not fail the others.
async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(reads): Input<Reads>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    // Room for the per-item header lines of the MCP text.
    let max = state.config.fullrepo.mcp.max_response_bytes;
    let mut budget = check_reads(&reads, max.saturating_sub(4096).max(1000))?;
    let reference = reads
        .reference
        .clone()
        .unwrap_or_else(|| repo.default_branch.clone());
    let commit = load_commit_ref(&state.pool, repo.id, &reference).await?;
    let files = present(&commit, &repo);
    let wanted = reads
        .files
        .iter()
        .filter(|item| item.known_hash.as_ref() != files.get(&item.path))
        .filter_map(|item| Some((item.path.clone(), files.get(&item.path)?.clone())))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let analyzed = analyze(&state, repo.id, wanted).await?;
    let mut results = Vec::new();
    let mut omitted = Vec::new();
    for item in &reads.files {
        let mut result = json!({"path":item.path});
        let Some(hash) = files.get(&item.path) else {
            result["error"] = json!("file_not_found");
            results.push(result);
            continue;
        };
        result["hash"] = json!(hash);
        if item.known_hash.as_ref() == Some(hash) {
            result["unchanged"] = json!(true);
            results.push(result);
            continue;
        }
        let Some(analysis) = analyzed.get(&(item.path.clone(), hash.clone())) else {
            result["error"] = json!("storage_error");
            results.push(result);
            continue;
        };
        let Some(text) = &analysis.text else {
            result["error"] = json!(analysis.status);
            results.push(result);
            continue;
        };
        let (start, end) = match &item.symbol {
            None => (item.start_line.unwrap_or(1), item.end_line),
            Some(name) => {
                result["symbol"] = json!(name);
                let matches: Vec<&Symbol> = analysis
                    .symbols
                    .iter()
                    .flatten()
                    .filter(|symbol| symbol.named(name))
                    .collect();
                match matches.as_slice() {
                    [symbol] => (symbol.line, Some(symbol.end_line)),
                    [] => {
                        result["error"] = json!(if analysis.symbols.is_some() {
                            "symbol_not_found"
                        } else {
                            "not_analyzed"
                        });
                        results.push(result);
                        continue;
                    }
                    several => {
                        result["error"] = json!("ambiguous_symbol");
                        result["matches"] = json!(several
                            .iter()
                            .map(|symbol| json!({"name":symbol.name,"line":symbol.line,"endLine":symbol.end_line}))
                            .collect::<Vec<_>>());
                        results.push(result);
                        continue;
                    }
                }
            }
        };
        if budget == 0 {
            omitted.push(item.path.clone());
            continue;
        }
        let (mut content, start, mut end) = slice_lines(text, start, end);
        result["totalLines"] = json!(analysis.lines);
        if content.len() > budget {
            // Cut at the last whole line that fits; the caller continues from endLine + 1. Later
            // items are omitted so that the answer stays in request order.
            let cut = content[..content.floor_char_boundary(budget)]
                .rfind('\n')
                .map_or(0, |at| at + 1);
            budget = 0;
            if cut == 0 {
                omitted.push(item.path.clone());
                continue;
            }
            end = start + content[..cut].matches('\n').count() as u32 - 1;
            content.truncate(cut);
            result["truncated"] = json!(true);
        } else {
            budget -= content.len();
        }
        result["startLine"] = json!(start);
        result["endLine"] = json!(end);
        result["content"] = json!(content);
        results.push(result);
    }
    Ok(Json(
        json!({"ref":reference,"commit":commit.id,"files":results,
        "truncated":!omitted.is_empty() || results.iter().any(|item| item["truncated"] == true),
        "omitted":omitted}),
    ))
}

// ---------------------------------------------------------------- GET /context/changes

fn under(prefixes: &[String], path: &str) -> bool {
    prefixes.is_empty()
        || prefixes.iter().any(|prefix| {
            let prefix = prefix.trim_end_matches('/');
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

/// Symbols of the new version that are new or whose lines changed, and names that disappeared.
fn symbol_delta(old: &[Symbol], new: &[Symbol]) -> Value {
    let mut old_hashes: HashMap<&str, Vec<&str>> = HashMap::new();
    for symbol in old {
        old_hashes
            .entry(&symbol.name)
            .or_default()
            .push(&symbol.hash);
    }
    let mut changed = Vec::new();
    let mut added = Vec::new();
    for symbol in new {
        match old_hashes.get(symbol.name.as_str()) {
            None => added.push(symbol.json()),
            Some(hashes) if !hashes.contains(&symbol.hash.as_str()) => changed.push(symbol.json()),
            Some(_) => {}
        }
    }
    let names: BTreeSet<&str> = new.iter().map(|symbol| symbol.name.as_str()).collect();
    let removed: BTreeSet<&str> = old
        .iter()
        .map(|symbol| symbol.name.as_str())
        .filter(|name| !names.contains(name))
        .collect();
    json!({"changed":changed,"added":added,"removed":removed})
}

/// Added and removed line counts and the lines of the new text that changed; a deletion marks the
/// line that follows it (the last line for a deletion at the end).
fn line_delta(old: &str, new: &str) -> (usize, usize, BTreeSet<u32>) {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let last = new.len().max(1) as u32;
    let (mut added, mut removed, mut line, mut lines) = (0, 0, 1u32, BTreeSet::new());
    for change in line_changes(&old, &new) {
        match change {
            LineChange::Equal => line += 1,
            LineChange::Insert => {
                added += 1;
                lines.insert(line);
                line += 1;
            }
            LineChange::Delete => {
                removed += 1;
                lines.insert(line.min(last));
            }
        }
    }
    (added, removed, lines)
}

/// Changed lines that no symbol contains (imports, top-level code), as ranges of the new text.
fn outside_symbols(lines: &BTreeSet<u32>, symbols: &[Symbol]) -> Vec<Value> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &line in lines {
        if symbols
            .iter()
            .any(|symbol| symbol.line <= line && line <= symbol.end_line)
        {
            continue;
        }
        match ranges.last_mut() {
            Some((_, end)) if *end + 1 == line => *end = line,
            _ => ranges.push((line, line)),
        }
    }
    ranges
        .into_iter()
        .map(|(line, end)| json!({"line":line,"endLine":end}))
        .collect()
}

async fn changes(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let params = query_params(raw.as_deref())?;
    let since = params
        .get("since")
        .filter(|since| !since.is_empty())
        .ok_or_else(|| invalid_field("since", "Commit or ref is required"))?;
    let reference = params
        .get("ref")
        .cloned()
        .unwrap_or_else(|| repo.default_branch.clone());
    let limit = number(&params, "limit", 1..=MAX_LIMIT, DEFAULT_LIMIT)? as usize;
    let prefixes = params
        .get("paths")
        .map_or(Ok(Vec::new()), |list| path_list("paths", list))?;
    let head = load_commit_ref(&state.pool, repo.id, &reference).await?;
    let base = load_commit_ref(&state.pool, repo.id, since).await?;
    let mut body = json!({"ref":reference,"since":base.id,"asOf":head.id,
        "unchanged":base.id == head.id,"files":[],"findings":[],"docs":[],"rules":[]});
    if base.id == head.id {
        return Ok(Json(body));
    }
    let (before, after) = (present(&base, &repo), present(&head, &repo));
    let mut paths: Vec<&str> = changed_paths(&before, &after)
        .filter(|path| under(&prefixes, path))
        .collect();
    paths.sort_unstable();

    // A deleted path whose content was added elsewhere is a rename.
    let mut added_by_hash: HashMap<&str, Vec<&str>> = HashMap::new();
    for path in &paths {
        if !before.contains_key(*path) {
            added_by_hash.entry(&after[*path]).or_default().push(path);
        }
    }
    let mut renamed_from: HashMap<&str, &str> = HashMap::new();
    for path in &paths {
        if !after.contains_key(*path) {
            if let Some(targets) = added_by_hash.get_mut(before[*path].as_str()) {
                if let Some(target) = targets.pop() {
                    renamed_from.insert(target, path);
                }
            }
        }
    }
    let renamed_sources: BTreeSet<&str> = renamed_from.values().copied().collect();
    paths.retain(|path| !renamed_sources.contains(path));

    let total = paths.len();
    let shown = &paths[..total.min(limit)];
    let wanted: Vec<(String, String)> = shown
        .iter()
        .filter(|path| before.contains_key(**path) && after.contains_key(**path))
        .take(MAX_ANALYZED)
        .flat_map(|path| {
            [&before[*path], &after[*path]].map(|hash| ((*path).to_owned(), hash.clone()))
        })
        .collect();
    let analyzed = analyze(&state, repo.id, wanted).await?;
    let mut files = Vec::new();
    for &path in shown {
        let (old, new) = (before.get(path), after.get(path));
        let status = match (old, new, renamed_from.get(path)) {
            (_, _, Some(_)) => "renamed",
            (None, _, _) => "added",
            (_, None, _) => "deleted",
            _ => "modified",
        };
        let mut item = json!({"path":path,"status":status,"hash":new});
        if let Some(from) = renamed_from.get(path) {
            item["from"] = json!(from);
        }
        if let (Some(old), Some(new)) = (old, new) {
            item["previousHash"] = json!(old);
            let key = |hash: &String| (path.to_owned(), hash.clone());
            if let (Some(before), Some(after)) = (analyzed.get(&key(old)), analyzed.get(&key(new)))
            {
                let mut changed = None;
                if let (Some(old_text), Some(new_text)) = (&before.text, &after.text) {
                    let (added, removed, lines) = line_delta(old_text, new_text);
                    item["linesAdded"] = json!(added);
                    item["linesRemoved"] = json!(removed);
                    changed = Some(lines);
                }
                if let (Some(old), Some(new)) = (&before.symbols, &after.symbols) {
                    item["symbols"] = symbol_delta(old, new);
                    if let Some(lines) = &changed {
                        item["outsideSymbols"] = json!(outside_symbols(lines, new));
                    }
                }
            }
        }
        files.push(item);
    }
    let mut truncated = Map::new();
    if total > shown.len() {
        truncated.insert("files".into(), json!({"total":total,"shown":shown.len()}));
    }

    let changed: Vec<&str> = paths.clone();
    let since_at: Option<NaiveDateTime> = sqlx::query_scalar(
        "SELECT created_at FROM fullrepo_commits WHERE repository_id=$1 AND commit_id=$2",
    )
    .bind(repo.id)
    .bind(&base.id)
    .fetch_optional(&state.pool)
    .await?;
    let rules: Vec<(String, bool)> = sqlx::query_as(
        "SELECT kind,enabled FROM fullrepo_repo_rules WHERE repository_id=$1 AND updated_at>$2 ORDER BY kind",
    )
    .bind(repo.id)
    .bind(since_at)
    .fetch_all(&state.pool)
    .await?;

    // Impact of the whole delta: exact and resolved links one step away, from the dependency graph.
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("base", &base.id)
        .append_pair("head", &head.id)
        .append_pair("depth", "1")
        .append_pair("limit", &limit.to_string())
        .finish();
    let Json(impact) = graph::impact(
        State(state.clone()),
        Extension(user.clone()),
        Path(key.clone()),
        RawQuery(Some(query)),
    )
    .await?;
    let mut impact_json = json!({"status":impact["status"]});
    for field in ["impacted", "dynamic", "notAnalyzed", "truncated"] {
        if let Some(value) = impact.get(field) {
            impact_json[field] = value.clone();
        }
    }

    body["files"] = json!(files);
    body["impact"] = impact_json;
    body["findings"] = json!(findings(&state, repo.id, &changed, since_at).await?);
    body["docs"] = bound_docs(&state, repo.id, &changed).await?;
    body["rules"] = json!(rules
        .into_iter()
        .map(|(kind, enabled)| json!({"kind":kind,"enabled":enabled}))
        .collect::<Vec<_>>());
    body["truncated"] = json!(truncated);
    Ok(Json(body))
}

// ---------------------------------------------------------------- GET /context/files

/// Adds `item` to `list` when it fits the remaining budget.
fn fit(used: &mut usize, budget: usize, list: &mut Vec<Value>, item: Value) -> bool {
    let size = item.to_string().len() + 1;
    if *used + size > budget {
        return false;
    }
    *used += size;
    list.push(item);
    true
}

async fn files(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let params = query_params(raw.as_deref())?;
    let budget = number(&params, "budget", 1_000..=200_000, DEFAULT_BUDGET)? as usize;
    let mut paths = params
        .get("paths")
        .map_or(Ok(Vec::new()), |list| path_list("paths", list))?;
    let mut reference = params.get("ref").cloned();
    let task_ref = params.get("taskRef");
    if let Some(task_ref) = task_ref {
        let (branch, _) = tasks::task_branch(&state.pool, repo.id, task_ref).await?;
        let mut conn = state.pool.acquire().await?;
        let changes =
            tasks::branch_changes(&mut conn, repo.id, &branch, &repo.default_branch).await?;
        if reference.is_none() && changes.head.is_some() {
            reference = Some(branch);
        }
        for (path, change) in changes.files {
            if paths.len() == MAX_PATHS {
                break;
            }
            if change != "DELETED" && !paths.contains(&path) {
                paths.push(path);
            }
        }
    } else if paths.is_empty() {
        return Err(invalid_field("paths", "Supply paths or taskRef"));
    }
    let reference = reference.unwrap_or_else(|| repo.default_branch.clone());
    let commit = load_commit_ref(&state.pool, repo.id, &reference).await?;
    let present = present(&commit, &repo);
    let missing: Vec<&str> = paths
        .iter()
        .filter(|path| !present.contains_key(*path))
        .map(String::as_str)
        .collect();
    let paths: Vec<String> = paths
        .iter()
        .filter(|path| present.contains_key(*path))
        .cloned()
        .collect();
    let wanted = paths
        .iter()
        .map(|path| (path.clone(), present[path].clone()))
        .collect();
    let analyzed = analyze(&state, repo.id, wanted).await?;
    let links = graph::neighbors(&state, &repo, &commit.id, &paths).await?;

    let rules: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM fullrepo_repo_rules WHERE repository_id=$1 AND enabled ORDER BY kind",
    )
    .bind(repo.id)
    .fetch_all(&state.pool)
    .await?;
    let context: Vec<(i64, String, String, bool)> = sqlx::query_as(
        "SELECT id,context_kind,title,outdated FROM fullrepo_doc_pages
         WHERE repository_id=$1 AND section='context' AND NOT archived ORDER BY position,id",
    )
    .bind(repo.id)
    .fetch_all(&state.pool)
    .await?;
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    let findings = findings(&state, repo.id, &refs, None).await?;
    let docs = bound_docs(&state, repo.id, &refs).await?;

    let mut body = json!({"ref":reference,"commit":commit.id,"budget":budget,
        "graph":if links.is_some() { "ready" } else { "building" },"missing":missing,
        "rules":rules,"projectContext":context.into_iter().map(|(id, kind, title, outdated)| {
            json!({"id":id,"kind":kind,"title":title,"outdated":outdated})
        }).collect::<Vec<_>>()});
    let mut used = body.to_string().len() + 200;
    let mut omitted = Map::new();

    let mut file_items = Vec::new();
    let mut dropped = Vec::new();
    for path in &paths {
        let hash = &present[path];
        let mut item =
            json!({"path":path,"hash":hash,"lang":Lang::from_path(path).map(Lang::as_str)});
        if let Some(analysis) = analyzed.get(&(path.clone(), hash.clone())) {
            item["status"] = json!(analysis.status);
            item["lines"] = json!(analysis.lines);
            if let Some(symbols) = &analysis.symbols {
                item["symbols"] = json!(symbols.iter().map(Symbol::json).collect::<Vec<_>>());
            }
        }
        if let Some((imports, used_by)) = links.as_ref().and_then(|links| links.get(path)) {
            item["imports"] = json!(imports);
            item["usedBy"] = json!(used_by);
        }
        if fit(&mut used, budget, &mut file_items, item.clone()) {
            continue;
        }
        // Too big: keep the hash and links, drop the symbol list.
        if let Some(symbols) = item.as_object_mut().unwrap().remove("symbols") {
            item["symbolCount"] = json!(symbols.as_array().map_or(0, Vec::len));
            if fit(&mut used, budget, &mut file_items, item) {
                continue;
            }
        }
        // The omitted path is listed, so it counts against the budget too.
        used += path.len() + 3;
        dropped.push(path.clone());
    }

    let mut lists = Vec::new();
    for (name, items) in [
        ("findings", findings),
        ("docs", docs.as_array().cloned().unwrap_or_default()),
    ] {
        let mut kept = Vec::new();
        let total = items.len();
        for item in items {
            if !fit(&mut used, budget, &mut kept, item) {
                break;
            }
        }
        if kept.len() < total {
            omitted.insert(name.into(), json!(total - kept.len()));
        }
        lists.push((name, kept));
    }
    for (name, kept) in lists {
        body[name] = json!(kept);
    }

    // Files one step away (exact and resolved links), only with their hashes.
    let mut related: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
    for (imports, used_by) in links.iter().flat_map(|links| links.values()) {
        for path in imports {
            related.entry(path).or_default().0 = true;
        }
        for path in used_by {
            related.entry(path).or_default().1 = true;
        }
    }
    let related: Vec<_> = related
        .into_iter()
        .filter(|(path, _)| !paths.iter().any(|known| known == path))
        .filter_map(|(path, relation)| Some((path, present.get(path)?, relation)))
        .collect();
    let mut neighbors = Vec::new();
    for (path, hash, relation) in related.iter().take(MAX_NEIGHBORS) {
        let relation = match relation {
            (true, true) => "both",
            (true, false) => "imported",
            _ => "user",
        };
        if !fit(
            &mut used,
            budget,
            &mut neighbors,
            json!({"path":path,"hash":hash,"relation":relation}),
        ) {
            break;
        }
    }
    if neighbors.len() < related.len() {
        omitted.insert("neighbors".into(), json!(related.len() - neighbors.len()));
    }
    body["neighbors"] = json!(neighbors);
    // The running size is an estimate: drop files from the end until the answer fits.
    loop {
        if !dropped.is_empty() {
            omitted.insert("files".into(), json!(dropped));
        }
        body["files"] = json!(file_items);
        body["truncated"] = json!(!omitted.is_empty());
        body["omitted"] = json!(omitted);
        if body.to_string().len() <= budget {
            break;
        }
        let Some(last) = file_items.pop() else {
            break;
        };
        dropped.insert(0, last["path"].as_str().unwrap_or_default().to_owned());
    }
    Ok(Json(body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbols(path: &str, text: &str) -> Vec<Symbol> {
        analyze_text(path, text.to_owned()).symbols.unwrap()
    }

    #[test]
    fn range_hash_ignores_position_and_indentation_but_not_edits() {
        let first = symbols(
            "a.ts",
            "export function a() {\n  return 1;\n}\n\nexport function b() {\n  return 2;\n}\n",
        );
        // b shifted as a whole (all lines), a moved down.
        let moved = symbols("a.ts", "// header\n\n    export function b() {\n      return 2;\n    }\nexport function a() {\n  return 1;\n}\n");
        let edited = symbols(
            "a.ts",
            "export function a() {\n  return 3;\n}\nexport function b() {\n  return 2;\n}\n",
        );
        let hash = |list: &[Symbol], name: &str| {
            list.iter().find(|s| s.name == name).unwrap().hash.clone()
        };
        assert_eq!(hash(&first, "a"), hash(&moved, "a"));
        assert_eq!(hash(&first, "b"), hash(&moved, "b"));
        assert_ne!(hash(&first, "a"), hash(&edited, "a"));
        assert_eq!(hash(&first, "b"), hash(&edited, "b"));
        assert_eq!(hash(&first, "a").len(), 16);
    }

    #[test]
    fn range_hash_sees_python_indentation_changes_inside_a_symbol() {
        let hash = |text: &str, name: &str| {
            symbols("a.py", text)
                .into_iter()
                .find(|s| s.name == name)
                .unwrap()
                .hash
        };
        let base = "def f(x):\n    if x:\n        a()\n        b()\n    return x\n";
        // b() leaves the if block: same tokens, different meaning.
        let dedented = "def f(x):\n    if x:\n        a()\n    b()\n    return x\n";
        // return moves into the if block.
        let nested = "def f(x):\n    if x:\n        a()\n        b()\n        return x\n";
        assert_ne!(hash(base, "f"), hash(dedented, "f"));
        assert_ne!(hash(base, "f"), hash(nested, "f"));
        // The same function moved into a class body as a method, and blank lines added: unchanged.
        let method = "class C:\n    def f(x):\n        if x:\n\n            a()\n            b()\n        return x\n";
        assert_eq!(hash(base, "f"), hash(method, "C.f"));
        // Tabs count as indentation too.
        assert_ne!(
            hash("def g():\n\tif y:\n\t\tc()\n\td()\n", "g"),
            hash("def g():\n\tif y:\n\t\tc()\n\t\td()\n", "g")
        );
    }

    #[test]
    fn changed_lines_outside_symbols_are_reported_as_ranges() {
        let old = "import a\nimport b\n\ndef f():\n    return 1\n";
        let new = "import a\nimport c\nX = 2\n\ndef f():\n    return 2\n";
        let (added, removed, lines) = line_delta(old, new);
        assert_eq!((added, removed), (3, 2));
        let outside = outside_symbols(&lines, &symbols("a.py", new));
        assert_eq!(outside, vec![json!({"line":2,"endLine":3})]);
        // A deletion at the end of the file marks the last line.
        let (_, _, lines) = line_delta("x = 1\ny = 2\n", "x = 1\n");
        assert_eq!(lines, BTreeSet::from([1]));
    }

    #[test]
    fn symbol_delta_reports_changed_added_and_removed_symbols_by_qualified_name() {
        let old = symbols(
            "a.py",
            "class A:\n    def run(self):\n        return 1\n\n    def stop(self):\n        pass\n\ndef gone():\n    pass\n",
        );
        let new = symbols(
            "a.py",
            "class A:\n    def run(self):\n        return 2\n\n    def stop(self):\n        pass\n\ndef fresh():\n    pass\n",
        );
        let delta = symbol_delta(&old, &new);
        let names = |field: &str| -> Vec<String> {
            delta[field]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["name"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(names("changed"), ["A", "A.run"]);
        assert_eq!(names("added"), ["fresh"]);
        assert_eq!(delta["removed"], json!(["gone"]));
    }

    #[test]
    fn paths_filter_matches_files_and_folders_only_on_segment_boundaries() {
        let prefixes = vec!["src/api".to_owned(), "README.md".to_owned()];
        assert!(under(&prefixes, "src/api/a.rs"));
        assert!(under(&prefixes, "README.md"));
        assert!(!under(&prefixes, "src/apix.rs"));
        assert!(under(&[], "anything"));
    }
}
