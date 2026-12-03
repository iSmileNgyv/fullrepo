//! Snapshot search and background indexing of the local blob store.

mod symbols;

use self::symbols::symbols;
use crate::{
    auth::{now, User},
    backoff::Backoff,
    browse::{
        branch_tip, commit_id, commit_not_found, commit_ref_target, load_commit, path_name,
        valid_ref,
    },
    commits::Snapshot,
    config,
    error::{ApiError, Result},
    files::{missing_file, read_stored_blob},
    generated::{is_attributes, Generated},
    repositories::{authorized, Access, Repository},
    stats::invalid_field,
    AppState,
};
use axum::{
    extract::{Extension, Path, RawQuery, State},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use futures_util::TryStreamExt;
use regex::{Regex, RegexBuilder};
use serde_json::{json, Value};
use sqlx::{PgConnection, Postgres, QueryBuilder, Transaction};
use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, HashMap, VecDeque},
    future::Future,
    mem::size_of,
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc, LazyLock, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{OnceCell, Semaphore};
use tokio_util::sync::CancellationToken;

pub(crate) const TYPES: [&str; 9] = [
    "code", "path", "symbol", "docs", "commits", "findings", "pulls", "tasks", "releases",
];
pub(crate) const DOC_SECTIONS: [&str; 3] = ["docs", "context", "reports"];
const KINDS: [&str; 10] = [
    "function",
    "method",
    "class",
    "struct",
    "interface",
    "trait",
    "enum",
    "type",
    "const",
    "module",
];
const CODE_FILE_LIMIT: usize = 1000;
const SKIPPED_PATH_LIMIT: usize = 20;
const HASH_FILTER_LIMIT: usize = 1000;

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/search", get(search))
        .route("/api/repositories/{key}/outline", get(outline))
        .route(
            "/api/admin/search/snapshot-cache",
            get(snapshot_cache_metrics),
        )
}

async fn snapshot_cache_metrics(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
) -> Result<Json<Value>> {
    if !user.is_admin {
        return Err(ApiError::forbidden(
            "System administrator access is required",
        ));
    }
    Ok(Json(state.search_cache.metrics()))
}

pub async fn run(state: AppState, stop: CancellationToken) -> anyhow::Result<()> {
    let config = &state.config.fullrepo.search;
    if !config.enabled {
        return Ok(());
    }
    let interval = Duration::from_millis(config.interval_ms);
    let mut backoff = Backoff::new(interval, BACKOFF_MAX.max(interval));
    while !stop.is_cancelled() {
        let outcome = tokio::select! {
            _ = stop.cancelled() => break,
            outcome = index_pending(&state) => outcome,
        };
        let pause = match outcome {
            Ok(count) => {
                backoff.success();
                if count > 0 {
                    continue;
                }
                interval
            }
            Err(error) => {
                let step = backoff.failure();
                if step.log {
                    let sqlstate = error
                        .downcast_ref::<sqlx::Error>()
                        .and_then(sqlx::Error::as_database_error)
                        .and_then(|error| error.code());
                    tracing::warn!(
                        ?sqlstate,
                        failures = backoff.failures(),
                        retry_in_s = step.delay.as_secs(),
                        "search indexing batch failed"
                    );
                }
                step.delay
            }
        };
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = tokio::time::sleep(pause) => {}
        }
    }
    Ok(())
}

/// The indexer's pause after consecutive database errors never exceeds this.
const BACKOFF_MAX: Duration = Duration::from_secs(60);

#[derive(sqlx::FromRow)]
struct Blob {
    id: i64,
    storage_path: String,
    content_size: Option<i64>,
}

enum Classification {
    Text(String),
    Other(&'static str),
}

async fn classify(state: &AppState, blob: &Blob) -> Classification {
    let max = state.config.fullrepo.search.max_file_bytes;
    if blob.content_size.is_some_and(|size| size > max as i64) {
        return Classification::Other("too_large");
    }
    match read_stored_blob(state, &blob.storage_path, Some(max)).await {
        Ok(bytes) if bytes.len() > max => Classification::Other("too_large"),
        // PostgreSQL text also rejects a NUL beyond the initial binary probe.
        Ok(bytes) if bytes.contains(&0) => Classification::Other("binary"),
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Classification::Text(text),
            Err(_) => Classification::Other("binary"),
        },
        Err(_) => {
            tracing::warn!(blob_id = blob.id, "could not read blob for search indexing");
            Classification::Other("error")
        }
    }
}

struct IndexedBlob {
    id: i64,
    status: &'static str,
    content: Option<String>,
    lines: Option<i32>,
    symbols: Vec<(String, &'static str, i32)>,
}

/// Index one batch. Reading and scanning files happens before taking any database row locks.
pub async fn index_pending(state: &AppState) -> anyhow::Result<usize> {
    index_pending_batch(state, 200).await
}

pub async fn index_pending_batch(state: &AppState, limit: u32) -> anyhow::Result<usize> {
    let blobs: Vec<Blob> = sqlx::query_as(
        "SELECT b.id,b.storage_path,b.content_size FROM fullrepo_blobs b
         LEFT JOIN fullrepo_search_blobs s ON s.blob_id=b.id
         WHERE s.blob_id IS NULL ORDER BY b.id LIMIT $1",
    )
    .bind(i64::from(limit))
    .fetch_all(&state.pool)
    .await?;
    let mut batch = Vec::with_capacity(blobs.len());
    for blob in blobs {
        let id = blob.id;
        let row = match classify(state, &blob).await {
            Classification::Text(content) => {
                tokio::task::spawn_blocking(move || {
                    let symbols = symbols::candidates(&content)
                        .into_iter()
                        .map(|symbol| (symbol.name.to_owned(), symbol.kind, symbol.line))
                        .collect();
                    IndexedBlob {
                        id,
                        status: "text",
                        lines: Some(content.lines().count() as i32),
                        content: Some(content),
                        symbols,
                    }
                })
                .await?
            }
            Classification::Other(status) => IndexedBlob {
                id,
                status,
                content: None,
                lines: None,
                symbols: Vec::new(),
            },
        };
        batch.push(row);
    }
    if batch.is_empty() {
        return Ok(0);
    }
    let mut tx = state.pool.begin().await?;
    let indexed_at = now();
    for row in &batch {
        // A concurrent worker may already have indexed this blob, or GC may have deleted it.
        let result = sqlx::query(
            "INSERT INTO fullrepo_search_blobs (blob_id,repository_id,hash,status,content,lines,indexed_at)
             SELECT id,repository_id,hash,$2,$3,$4,$5 FROM fullrepo_blobs WHERE id=$1 FOR KEY SHARE
             ON CONFLICT (blob_id) DO NOTHING",
        )
        .bind(row.id)
        .bind(row.status)
        .bind(&row.content)
        .bind(row.lines)
        .bind(indexed_at)
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 0 && !row.symbols.is_empty() {
            QueryBuilder::<Postgres>::new(
                "INSERT INTO fullrepo_search_symbols (blob_id,name,kind,line) ",
            )
            .push_values(&row.symbols, |mut values, (name, kind, line)| {
                values
                    .push_bind(row.id)
                    .push_bind(name)
                    .push_bind(kind)
                    .push_bind(line);
            })
            .build()
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(batch.len())
}

/// Repository authorization is sufficient today. Extend this alongside file-read policy.
pub(crate) fn visible(_policy: &Repository, _path: &str) -> bool {
    true
}

pub(crate) fn query_params(raw: Option<&str>) -> Result<HashMap<String, String>> {
    let mut params = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if value.contains('\0') {
            return Err(invalid_field(&key, "Must not contain NUL"));
        }
        if params.insert(key.to_string(), value.into_owned()).is_some() {
            return Err(invalid_field(&key, "Supply only one value"));
        }
    }
    Ok(params)
}

pub(crate) fn number(
    params: &HashMap<String, String>,
    field: &str,
    range: std::ops::RangeInclusive<i64>,
    default: i64,
) -> Result<i64> {
    params.get(field).map_or(Ok(default), |raw| {
        raw.parse::<i64>()
            .ok()
            .filter(|value| range.contains(value))
            .ok_or_else(|| invalid_field(field, "Integer outside the allowed range"))
    })
}

pub(crate) fn boolean(params: &HashMap<String, String>, field: &str) -> Result<bool> {
    match params.get(field).map(String::as_str) {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        _ => Err(invalid_field(field, "Use true or false")),
    }
}

struct Options {
    query: String,
    kind: Option<String>,
    result_type: String,
    reference: Option<String>,
    branch: Option<String>,
    section: Option<String>,
    pattern: Option<Regex>,
    case_sensitive: bool,
    exact: bool,
    prefix: String,
    extensions: Vec<String>,
    limit: usize,
    offset: usize,
    context: usize,
}

impl Options {
    fn parse(raw: Option<&str>) -> Result<Self> {
        let mut params = query_params(raw)?;
        let query = params.remove("q").unwrap_or_default().trim().to_owned();
        if !(1..=200).contains(&query.chars().count()) {
            return Err(invalid_field("q", "Enter 1 to 200 characters"));
        }
        let result_type = params.remove("type").unwrap_or_else(|| "all".into());
        let all = result_type == "all";
        if !all && !TYPES.contains(&result_type.as_str()) {
            return Err(invalid_field("type", "Unknown search type"));
        }
        let case_sensitive = boolean(&params, "case")?;
        let exact = boolean(&params, "exact")?;
        let pattern = match params.get("mode").map(String::as_str) {
            None | Some("text") => None,
            Some("regex") if result_type == "code" => Some(
                RegexBuilder::new(&query)
                    .case_insensitive(!case_sensitive)
                    .multi_line(true)
                    .build()
                    .map_err(|_| invalid_regex())?,
            ),
            _ => return Err(invalid_field("mode", "Use text, or regex with type=code")),
        };
        if all && params.contains_key("offset") {
            return Err(invalid_field(
                "offset",
                "Choose a single search type for pagination",
            ));
        }
        let limit = number(&params, "limit", 1..=100, if all { 5 } else { 20 })? as usize;
        let offset = number(&params, "offset", 0..=i64::MAX, 0)? as usize;
        let context = number(&params, "context", 0..=5, 2)? as usize;
        let kind = params.remove("kind");
        if kind.as_deref().is_some_and(|k| !KINDS.contains(&k)) {
            return Err(invalid_field("kind", "Unknown symbol kind"));
        }
        let extensions = params.remove("ext").map_or_else(Vec::new, |raw| {
            raw.split(',')
                .map(|ext| ext.trim().to_lowercase())
                .collect()
        });
        if extensions
            .iter()
            .any(|ext| ext.is_empty() || ext.contains(['/', '\\', '.']))
        {
            return Err(invalid_field(
                "ext",
                "Use a comma-separated list of extensions",
            ));
        }
        let reference = params.remove("ref");
        if let Some(reference) = &reference {
            validate_ref(reference)?;
        }
        let branch = params.remove("branch");
        if let Some(branch) = &branch {
            valid_ref(branch).map_err(|_| invalid_field("branch", "Invalid branch name"))?;
        }
        let section = params.remove("section");
        if section
            .as_deref()
            .is_some_and(|s| !DOC_SECTIONS.contains(&s))
        {
            return Err(invalid_field("section", "Use docs, context, or reports"));
        }
        Ok(Self {
            query,
            kind,
            result_type,
            reference,
            branch,
            section,
            pattern,
            case_sensitive,
            exact,
            prefix: params.remove("path").unwrap_or_default(),
            extensions,
            limit,
            offset,
            context,
        })
    }

    fn includes(&self, result_type: &str) -> bool {
        self.result_type == "all" || self.result_type == result_type
    }

    fn snapshot_scope(&self) -> bool {
        ["code", "path", "symbol"]
            .iter()
            .any(|kind| self.includes(kind))
    }

    fn filter_path(&self, path: &str) -> bool {
        path.starts_with(&self.prefix)
            && (self.extensions.is_empty()
                || self
                    .extensions
                    .iter()
                    .any(|ext| ext.eq_ignore_ascii_case(extension(path))))
    }

    fn page<T>(&self, items: impl IntoIterator<Item = T>) -> impl Iterator<Item = T> {
        items.into_iter().skip(self.offset).take(self.limit)
    }

    fn envelope(&self, total: usize, items: Vec<Value>) -> Value {
        json!({
            "total":total,"offset":self.offset,"limit":self.limit,
            "hasMore":total > self.offset.saturating_add(items.len()),"items":items
        })
    }

    fn fold<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.case_sensitive {
            text.into()
        } else {
            text.to_lowercase().into()
        }
    }

    fn text_operator(&self) -> &'static str {
        match (self.exact, self.case_sensitive) {
            (true, true) => "~",
            (true, false) => "~*",
            (false, true) => "LIKE",
            (false, false) => "ILIKE",
        }
    }

    fn text_term(&self) -> String {
        if self.exact {
            format!(r"(?<!\w){}(?!\w)", regex::escape(&self.query))
        } else {
            like_literal(&self.query)
        }
    }

    fn literal_pattern(&self) -> Result<Regex> {
        let escaped = regex::escape(&self.query);
        let pattern = if self.exact {
            // Rust regex has no lookaround. Pick the boundary assertion based on
            // whether the first and last characters of the literal are word characters.
            static WORD: std::sync::LazyLock<Regex> =
                std::sync::LazyLock::new(|| Regex::new(r"^\w$").unwrap());
            let boundary = |ch: char| {
                if WORD.is_match(ch.encode_utf8(&mut [0; 4])) {
                    r"\b"
                } else {
                    r"\B"
                }
            };
            format!(
                "{}{escaped}{}",
                boundary(self.query.chars().next().unwrap()),
                boundary(self.query.chars().next_back().unwrap())
            )
        } else {
            escaped
        };
        RegexBuilder::new(&pattern)
            .case_insensitive(!self.case_sensitive)
            .build()
            .map_err(|_| invalid_regex())
    }
}

fn extension(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map_or("", |(_, ext)| ext)
}

pub(crate) fn validate_ref(reference: &str) -> Result<()> {
    commit_id(reference)
        .or_else(|_| valid_ref(reference))
        .map_err(|_| invalid_field("ref", "Invalid reference"))
}

fn invalid_regex() -> ApiError {
    ApiError::new(400, "invalid_regex", "Invalid regular expression")
}

fn query_error(error: sqlx::Error) -> ApiError {
    match error
        .as_database_error()
        .and_then(|error| error.code())
        .as_deref()
    {
        Some("57014") => search_timeout(),
        Some("2201B") => invalid_regex(),
        // PostgreSQL diagnostic messages can include bound data.
        code => ApiError::internal(format_args!(
            "search database error ({})",
            code.unwrap_or("client")
        )),
    }
}

async fn search_transaction(state: &AppState) -> Result<Transaction<'_, Postgres>> {
    // Coverage and matches must see the same state of the index during a backfill.
    let mut tx = state
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(query_error)?;
    sqlx::query("SELECT set_config('statement_timeout', $1, true)")
        .bind(state.config.fullrepo.search.timeout_ms.to_string())
        .execute(&mut *tx)
        .await
        .map_err(query_error)?;
    Ok(tx)
}

fn search_timeout() -> ApiError {
    ApiError::new(400, "search_timeout", "Search timed out; narrow the query")
}

type PathsByHash = HashMap<Arc<str>, Vec<Arc<str>>>;
type SnapshotKey = (i64, String);
type SnapshotSlot = Arc<OnceCell<Arc<CachedSnapshot>>>;

static LIVE_SNAPSHOT_BYTES: LazyLock<Arc<AtomicUsize>> = LazyLock::new(Arc::default);

#[derive(Default)]
struct SnapshotEntries {
    // Keep in-flight slots separate so eviction cannot start a duplicate build.
    flights: HashMap<SnapshotKey, SnapshotSlot>,
    lru: VecDeque<(SnapshotKey, Arc<CachedSnapshot>)>,
    hits: u64,
    misses: u64,
    evictions: u64,
    oversize_rejections: u64,
}

pub(crate) struct SnapshotCache {
    entries: Mutex<SnapshotEntries>,
    limits: config::SnapshotCache,
    live_bytes: Arc<AtomicUsize>,
    builds: Semaphore,
    builds_waiting: AtomicUsize,
    wait_timeout: Duration,
}

impl SnapshotCache {
    pub(crate) fn new(search: &config::Search) -> Self {
        Self {
            entries: Mutex::default(),
            limits: search.snapshot_cache.clone(),
            live_bytes: Arc::clone(&LIVE_SNAPSHOT_BYTES),
            builds: Semaphore::new(search.snapshot_cache.max_concurrent_builds),
            builds_waiting: AtomicUsize::default(),
            wait_timeout: Duration::from_millis(search.timeout_ms as u64),
        }
    }

    async fn get(
        &self,
        repo: i64,
        id: &str,
        load: impl Future<Output = Result<Snapshot>>,
    ) -> Result<Arc<CachedSnapshot>> {
        let deadline = tokio::time::Instant::now() + self.wait_timeout;
        let key = (repo, id.to_owned());
        let enabled = self.limits.max_entries != 0 && self.limits.max_bytes != 0;
        let flight = {
            let mut entries = self.entries.lock().unwrap();
            if let Some(index) = entries.lru.iter().position(|(cached, _)| *cached == key) {
                let entry = entries.lru.remove(index).unwrap();
                let snapshot = Arc::clone(&entry.1);
                entries.lru.push_front(entry);
                entries.hits += 1;
                return Ok(snapshot);
            }
            if let Some(slot) = entries.flights.get(&key).cloned() {
                entries.hits += 1;
                Some(SnapshotFlight {
                    cache: self,
                    key: &key,
                    slot: Some(slot),
                })
            } else {
                entries.misses += 1;
                enabled.then(|| SnapshotFlight {
                    cache: self,
                    key: &key,
                    slot: Some(Arc::clone(entries.flights.entry(key.clone()).or_default())),
                })
            }
        };
        let Some(flight) = flight else {
            return self.build(load, deadline).await;
        };
        flight
            .slot
            .as_ref()
            .unwrap()
            .get_or_try_init(|| async {
                let snapshot = self.build(load, deadline).await?;
                self.admit(&key, &snapshot);
                Ok(snapshot)
            })
            .await
            .cloned()
    }

    async fn build(
        &self,
        load: impl Future<Output = Result<Snapshot>>,
        deadline: tokio::time::Instant,
    ) -> Result<Arc<CachedSnapshot>> {
        let _permit = match self.builds.try_acquire() {
            Ok(permit) => permit,
            Err(_) => {
                self.builds_waiting.fetch_add(1, Relaxed);
                let _waiting = WaitingBuild(&self.builds_waiting);
                tokio::time::timeout_at(deadline, self.builds.acquire())
                    .await
                    .map_err(|_| search_timeout())?
                    .expect("snapshot build semaphore is never closed")
            }
        };
        Ok(Arc::new(CachedSnapshot::new(load.await?, &self.live_bytes)))
    }

    fn admit(&self, key: &SnapshotKey, snapshot: &Arc<CachedSnapshot>) {
        let mut entries = self.entries.lock().unwrap();
        entries.flights.remove(key);
        let weight = snapshot.weight();
        let oversize = weight > self.limits.max_bytes;
        if oversize {
            entries.oversize_rejections += 1;
            tracing::info!(repository_id = key.0, commit_id = %key.1, weight,
                max_bytes = self.limits.max_bytes, "oversize search snapshot");
        }
        let (fits, evicted) = self.trim(&mut entries, usize::from(!oversize), key.0, &key.1);
        if !oversize && fits {
            entries.lru.push_front((key.clone(), Arc::clone(snapshot)));
        }
        drop(entries);
        drop(evicted);
    }

    fn trim(
        &self,
        entries: &mut SnapshotEntries,
        additional_entries: usize,
        repo: i64,
        id: &str,
    ) -> (bool, Vec<Arc<CachedSnapshot>>) {
        let mut live = self.live_bytes.load(Relaxed);
        let mut evicted = Vec::new();
        // Dropping a pinned entry would leave its bytes live. Walk from the LRU
        // end and reclaim only snapshots for which the cache owns the last Arc.
        for index in (0..entries.lru.len()).rev() {
            if live <= self.limits.max_bytes
                && entries.lru.len() + additional_entries <= self.limits.max_entries
            {
                break;
            }
            if Arc::strong_count(&entries.lru[index].1) == 1 {
                let (_, snapshot) = entries.lru.remove(index).unwrap();
                live -= snapshot.weight();
                evicted.push(snapshot);
            }
        }
        if !evicted.is_empty() {
            entries.evictions += evicted.len() as u64;
            tracing::info!(
                repository_id = repo,
                commit_id = id,
                count = evicted.len(),
                "evicted search snapshots"
            );
        }
        let fits = live <= self.limits.max_bytes
            && entries.lru.len() + additional_entries <= self.limits.max_entries;
        (fits, evicted)
    }

    fn store_coverage(
        &self,
        repo: i64,
        snapshot: &CachedSnapshot,
        skipped: HashMap<String, String>,
    ) {
        let coverage = (Instant::now(), skipped);
        if coverage.1.capacity() == 0 {
            let _ = snapshot.complete_coverage.set(coverage);
            return;
        }
        let mut entries = self.entries.lock().unwrap();
        if snapshot.complete_coverage.get().is_some() {
            return;
        }
        let weight = coverage.1.capacity() * 2 * size_of::<(String, String)>()
            + coverage
                .1
                .iter()
                .map(|(hash, status)| hash.capacity() + status.capacity())
                .sum::<usize>();
        let mut pinned_bytes = 0;
        let mut cached = false;
        for (_, entry) in &entries.lru {
            if Arc::strong_count(entry) > 1 {
                pinned_bytes += entry.weight();
            }
            cached |= std::ptr::eq(entry.as_ref(), snapshot);
        }
        // Coverage is a memoization. Skip it if it would push pinned cache
        // entries alone over budget before they can be reclaimed.
        if cached && pinned_bytes + weight > self.limits.max_bytes {
            return;
        }
        if snapshot.complete_coverage.set(coverage).is_ok() {
            snapshot.weight.fetch_add(weight, Relaxed);
            snapshot.live_bytes.fetch_add(weight, Relaxed);
        }
        let (_, evicted) = self.trim(&mut entries, 0, repo, &snapshot.id);
        drop(entries);
        drop(evicted);
    }

    fn metrics(&self) -> Value {
        let entries = self.entries.lock().unwrap();
        json!({
            "hits": entries.hits, "misses": entries.misses, "evictions": entries.evictions,
            "oversize_rejections": entries.oversize_rejections,
            "builds_waiting": self.builds_waiting.load(Relaxed),
            "entries": entries.lru.len(),
            "cached_bytes": entries.lru.iter().map(|(_, snapshot)| snapshot.weight()).sum::<usize>(),
            "live_bytes": self.live_bytes.load(Relaxed),
            "max_entries": self.limits.max_entries, "max_bytes": self.limits.max_bytes,
            "max_concurrent_builds": self.limits.max_concurrent_builds,
        })
    }
}

struct SnapshotFlight<'a> {
    cache: &'a SnapshotCache,
    key: &'a SnapshotKey,
    slot: Option<SnapshotSlot>,
}

impl Drop for SnapshotFlight<'_> {
    fn drop(&mut self) {
        let slot = self.slot.take().unwrap();
        if slot.get().is_some() {
            // Publication follows removal from the flight map.
            return;
        }
        let mut entries = self.cache.entries.lock().unwrap();
        if entries
            .flights
            .get(self.key)
            .is_some_and(|current| Arc::ptr_eq(current, &slot))
        {
            if Arc::strong_count(&slot) == 2 {
                entries.flights.remove(self.key);
            }
            // Release this registration before another waiter tests the count.
            drop(slot);
        }
    }
}

struct WaitingBuild<'a>(&'a AtomicUsize);

impl Drop for WaitingBuild<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

// 240 bytes per file on 64-bit targets. Count a BTreeMap entry, a reverse
// HashMap entry with one Vec item, and two Arc refcount headers. Double the
// layout size to allow for map node/bucket slack, Vec capacity and alignment.
const SNAPSHOT_FILE_OVERHEAD: usize = 2
    * (size_of::<(Arc<str>, Arc<str>)>()
        + size_of::<(Arc<str>, Vec<Arc<str>>)>()
        + size_of::<Arc<str>>()
        + 4 * size_of::<usize>());

struct CachedSnapshot {
    id: String,
    files: BTreeMap<Arc<str>, Arc<str>>,
    paths_by_hash: PathsByHash,
    complete_coverage: OnceLock<(Instant, HashMap<String, String>)>,
    weight: AtomicUsize,
    live_bytes: Arc<AtomicUsize>,
}

impl CachedSnapshot {
    fn new(snapshot: Snapshot, live_bytes: &Arc<AtomicUsize>) -> Self {
        let mut weight = size_of::<Self>() + 2 * size_of::<usize>() + snapshot.id.capacity();
        let mut paths_by_hash = PathsByHash::new();
        let files = snapshot
            .files
            .into_iter()
            .filter_map(|(path, hash)| {
                let (path, hash): (Arc<str>, Arc<str>) = (path.into(), hash?.into());
                weight += path.len() + hash.len() + SNAPSHOT_FILE_OVERHEAD;
                paths_by_hash
                    .entry(Arc::clone(&hash))
                    .or_default()
                    .push(Arc::clone(&path));
                Some((path, hash))
            })
            .collect();
        live_bytes.fetch_add(weight, Relaxed);
        Self {
            id: snapshot.id,
            files,
            paths_by_hash,
            complete_coverage: OnceLock::new(),
            weight: AtomicUsize::new(weight),
            live_bytes: Arc::clone(live_bytes),
        }
    }
    fn weight(&self) -> usize {
        self.weight.load(Relaxed)
    }

    fn paths(&self, repo: &Repository, filters: Option<&Options>) -> Cow<'_, PathsByHash> {
        if filters.is_none_or(|options| options.prefix.is_empty() && options.extensions.is_empty())
            && self.files.keys().all(|path| visible(repo, path))
        {
            return Cow::Borrowed(&self.paths_by_hash);
        }
        let mut paths = PathsByHash::new();
        for (path, hash) in &self.files {
            if visible(repo, path) && filters.is_none_or(|options| options.filter_path(path)) {
                paths
                    .entry(Arc::clone(hash))
                    .or_default()
                    .push(Arc::clone(path));
            }
        }
        Cow::Owned(paths)
    }
}

impl Drop for CachedSnapshot {
    fn drop(&mut self) {
        self.live_bytes.fetch_sub(self.weight(), Relaxed);
    }
}

fn snapshot_error(error: ApiError) -> ApiError {
    if error.query_cancelled() {
        search_timeout()
    } else {
        error
    }
}

async fn snapshot(
    conn: &mut PgConnection,
    cache: &SnapshotCache,
    repo: &Repository,
    reference: &str,
) -> Result<Option<Arc<CachedSnapshot>>> {
    let resolved = async {
        let validation = commit_id(reference);
        if validation.is_ok() {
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
        if let Some(id) = commit_ref_target(conn, repo.id, reference).await? {
            return Ok(id);
        }
        validation?;
        Err(commit_not_found(reference))
    }
    .await;
    let slot = match resolved {
        Ok(id) => {
            cache
                .get(repo.id, &id, async {
                    load_commit(&mut *conn, repo.id, &id)
                        .await?
                        .ok_or_else(|| commit_not_found(&id))
                })
                .await
        }
        Err(error) => Err(error),
    };
    match slot.map_err(snapshot_error) {
        Ok(slot) => Ok(Some(slot)),
        Err(error) if error.code() == "commit_not_found" && reference == repo.default_branch => {
            // A newly created repository has a default branch before its first commit.
            if branch_tip(conn, repo.id, reference)
                .await
                .map_err(snapshot_error)?
                .flatten()
                .is_none()
            {
                Ok(None)
            } else {
                Err(error)
            }
        }
        Err(error) => Err(error),
    }
}

#[derive(Clone)]
pub(crate) struct SearchAudit(pub Value);

pub(crate) fn audit_details(raw: Option<&str>) -> Value {
    let mut result = json!({"type":"all","ref":null});
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "type" if TYPES.contains(&value.as_ref()) || value == "all" => {
                result["type"] = json!(value)
            }
            "ref" if validate_ref(&value).is_ok() => result["ref"] = json!(value),
            _ => {}
        }
    }
    result
}

#[derive(Default)]
struct IndexCoverage<'a> {
    pending: usize,
    binary: usize,
    too_large: usize,
    error: usize,
    generated: usize,
    skipped_paths: Vec<(&'a str, &'static str)>,
}

impl<'a> IndexCoverage<'a> {
    fn record(&mut self, status: &str, count: usize, paths: impl IntoIterator<Item = &'a str>) {
        self.pending -= count;
        self.record_skipped(status, count, paths);
    }

    fn record_skipped(
        &mut self,
        status: &str,
        count: usize,
        paths: impl IntoIterator<Item = &'a str>,
    ) {
        let (counter, reason) = match status {
            "binary" => (&mut self.binary, "binary"),
            "too_large" => (&mut self.too_large, "too_large"),
            "error" => (&mut self.error, "error"),
            "generated" => (&mut self.generated, "generated"),
            _ => return,
        };
        *counter += count;
        self.skipped_paths
            .extend(paths.into_iter().map(|path| (path, reason)));
    }

    fn json(mut self, max_file_bytes: usize) -> Value {
        self.skipped_paths.sort_unstable();
        let skipped_paths: Vec<_> = self
            .skipped_paths
            .into_iter()
            .take(SKIPPED_PATH_LIMIT)
            .map(|(path, reason)| json!({"path":path,"reason":reason}))
            .collect();
        json!({"pending":self.pending,
            "skipped":{"binary":self.binary,"tooLarge":self.too_large,"error":self.error,
                "generated":self.generated},
            "skippedPaths":skipped_paths,"maxFileBytes":max_file_bytes})
    }
}

fn small_hash_filter(paths: &PathsByHash) -> Option<Vec<&str>> {
    (paths.len() <= HASH_FILTER_LIMIT).then(|| paths.keys().map(AsRef::as_ref).collect())
}

async fn index_coverage<'a>(
    conn: &mut PgConnection,
    cache: &SnapshotCache,
    repo: i64,
    commit: Option<&CachedSnapshot>,
    paths: &'a PathsByHash,
    started: Instant,
) -> Result<IndexCoverage<'a>> {
    let Some(commit) = commit.filter(|_| !paths.is_empty()) else {
        return Ok(IndexCoverage::default());
    };
    let mut coverage = IndexCoverage::default();
    // An older repeatable-read transaction can still see pending blobs.
    if let Some((_, skipped)) = commit
        .complete_coverage
        .get()
        .filter(|(ready, _)| *ready < started)
    {
        for (hash, status) in skipped {
            if let Some(paths) = paths.get(hash.as_str()) {
                coverage.record_skipped(status, 1, paths.iter().map(AsRef::as_ref));
            }
        }
        return Ok(coverage);
    }

    coverage.pending = paths.len();
    let hashes = small_hash_filter(paths);
    let mut query = sqlx::query_as::<_, (String, String)>(if hashes.is_some() {
        "SELECT hash,status FROM fullrepo_search_blobs WHERE repository_id=$1 AND hash=ANY($2)"
    } else {
        "SELECT hash,status FROM fullrepo_search_blobs WHERE repository_id=$1"
    })
    .bind(repo);
    if let Some(hashes) = &hashes {
        query = query.bind(hashes);
    }
    // The large-scope query already reads the repository's statuses, so it can
    // establish complete coverage even when the request filters out some paths.
    let covers_commit = hashes.is_none() || paths.len() == commit.paths_by_hash.len();
    let mut remaining = commit.paths_by_hash.len();
    let mut skipped = HashMap::new();
    let mut rows = query.fetch(conn);
    while let Some((hash, status)) = rows.try_next().await.map_err(query_error)? {
        let matching_paths = paths.get(hash.as_str());
        if let Some(paths) = matching_paths {
            coverage.record(&status, 1, paths.iter().map(AsRef::as_ref));
        }
        if covers_commit
            && (matching_paths.is_some() || commit.paths_by_hash.contains_key(hash.as_str()))
        {
            remaining -= 1;
            if status != "text" {
                skipped.insert(hash, status);
            }
        }
    }
    if remaining == 0 {
        // All other hashes are indexed as text. GC retains blobs referenced by commits.
        cache.store_coverage(repo, commit, skipped);
    }
    Ok(coverage)
}

async fn search(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Response> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let options = Options::parse(raw.as_deref())?;
    let snapshot_scope = options.snapshot_scope();
    let reference = if snapshot_scope {
        options.reference.as_deref().unwrap_or(&repo.default_branch)
    } else {
        &repo.default_branch
    };
    let started = Instant::now();
    let mut tx = search_transaction(&state).await?;
    let snapshot = snapshot(&mut tx, &state.search_cache, &repo, reference).await?;
    let commit = snapshot.as_deref();
    let paths = commit.map_or_else(
        || Cow::Owned(PathsByHash::new()),
        |commit| commit.paths(&repo, snapshot_scope.then_some(&options)),
    );
    let rules = match commit {
        Some(commit) => generated_rules(&mut tx, repo.id, commit).await?,
        None => Generated::default(),
    };
    let (paths, generated) = without_generated(paths, &rules);
    let mut coverage = index_coverage(
        &mut tx,
        &state.search_cache,
        repo.id,
        commit,
        &paths,
        started,
    )
    .await?;
    coverage.record_skipped(
        "generated",
        generated.len(),
        generated.iter().map(AsRef::as_ref),
    );
    let commit_id = commit.map(|commit| commit.id.as_str());
    let mut response = json!({
        "query":options.query,"type":options.result_type,"ref":reference,
        "commit":commit_id,
        "index":coverage.json(state.config.fullrepo.search.max_file_bytes)
    });

    if options.includes("code") {
        response["code"] = code(&mut tx, repo.id, &paths, &options, commit_id).await?;
    }
    if options.includes("path") {
        let files = commit
            .into_iter()
            .flat_map(|commit| commit.files.keys())
            .filter(|path| options.filter_path(path) && visible(&repo, path))
            .map(AsRef::as_ref);
        response["path"] = path_matches(files, &options, commit_id);
    }
    if options.includes("symbol") {
        response["symbol"] = symbol_matches(&mut tx, repo.id, &paths, &options, commit_id).await?;
    }
    for kind in ["docs", "commits", "findings", "pulls", "tasks", "releases"] {
        if options.includes(kind) {
            response[kind] = repository_matches(&mut tx, &repo, kind, &options).await?;
        }
    }
    tx.commit().await.map_err(query_error)?;
    let details = json!({"type":options.result_type,"ref":reference});
    Ok((Extension(SearchAudit(details)), Json(response)).into_response())
}

/// The `.gitattributes` rules of a snapshot (an attributes file not indexed yet adds no rules).
async fn generated_rules(
    conn: &mut PgConnection,
    repo: i64,
    commit: &CachedSnapshot,
) -> Result<Generated> {
    let files: Vec<(&str, &str)> = commit
        .files
        .iter()
        .filter(|(path, _)| is_attributes(path))
        .map(|(path, hash)| (path.as_ref(), hash.as_ref()))
        .collect();
    if files.is_empty() {
        return Ok(Generated::default());
    }
    let hashes: Vec<&str> = files.iter().map(|(_, hash)| *hash).collect();
    let texts: HashMap<String, String> = sqlx::query_as(
        "SELECT hash,content FROM fullrepo_search_blobs
         WHERE repository_id=$1 AND hash=ANY($2) AND status='text'",
    )
    .bind(repo)
    .bind(&hashes)
    .fetch_all(&mut *conn)
    .await
    .map_err(query_error)?
    .into_iter()
    .collect();
    Ok(Generated::parse(files.iter().filter_map(|(path, hash)| {
        Some((*path, texts.get(*hash)?.as_str()))
    })))
}

/// Leaves generated files out of code and symbol search; returns them for the coverage report.
fn without_generated<'a>(
    paths: Cow<'a, PathsByHash>,
    rules: &Generated,
) -> (Cow<'a, PathsByHash>, Vec<Arc<str>>) {
    if rules.is_empty() {
        return (paths, Vec::new());
    }
    let mut generated = Vec::new();
    let mut kept = PathsByHash::new();
    for (hash, list) in paths.iter() {
        let (marked, other): (Vec<_>, Vec<_>) =
            list.iter().cloned().partition(|path| rules.matches(path));
        generated.extend(marked);
        if !other.is_empty() {
            kept.insert(Arc::clone(hash), other);
        }
    }
    (Cow::Owned(kept), generated)
}

fn path_matches<'a>(
    paths: impl Iterator<Item = &'a str>,
    options: &Options,
    commit: Option<&str>,
) -> Value {
    let query = options.fold(&options.query);
    let mut items: Vec<_> = paths
        .filter_map(|path| {
            let folded = options.fold(path);
            let exact = folded.rsplit('/').next() == Some(query.as_ref());
            (exact || (!options.exact && folded.contains(query.as_ref())))
                .then(|| (!exact, path.chars().count(), path))
        })
        .collect();
    items.sort_unstable();
    let total = items.len();
    let items: Vec<_> = options
        .page(items)
        .map(|(_, _, path)| json!({"path":path,"commit":commit}))
        .collect();
    options.envelope(total, items)
}

fn like_literal(query: &str) -> String {
    let mut escaped = String::from("%");
    for ch in query.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

fn snippet(line: &str) -> String {
    line.chars().take(300).collect()
}

fn postgres_pattern(query: &str) -> String {
    let mut pattern = String::from("(?n)");
    let mut chars = query.chars();
    let mut in_class = false;
    while let Some(ch) = chars.next() {
        pattern.push(ch);
        match ch {
            '[' => in_class = true,
            ']' => in_class = false,
            '\\' => {
                if let Some(escaped) = chars.next() {
                    pattern.push(match (escaped, in_class) {
                        ('b', false) => 'y',
                        ('B', false) => 'Y',
                        ('z', false) => 'Z',
                        _ => escaped,
                    });
                }
            }
            _ => {}
        }
    }
    pattern
}

fn code_matches(contents: &str, pattern: &Regex, context: usize) -> (usize, Vec<Value>) {
    let lines: Vec<_> = contents.lines().collect();
    let mut matches = Vec::new();
    let mut count = 0;
    let mut offset = 0;
    let mut found = pattern.find(contents);
    for (index, line) in contents.split_inclusive('\n').enumerate() {
        offset += line.len();
        if !found.is_some_and(|m| m.start() < offset || !line.ends_with('\n')) {
            continue;
        }
        found = pattern.find_at(contents, offset);
        count += 1;
        if matches.len() < 5 {
            let before = lines[index.saturating_sub(context)..index]
                .iter()
                .map(|line| snippet(line))
                .collect::<Vec<_>>();
            let after = lines[index + 1..(index + 1 + context).min(lines.len())]
                .iter()
                .map(|line| snippet(line))
                .collect::<Vec<_>>();
            matches.push(
                json!({"line":index+1,"text":snippet(lines[index]),"before":before,"after":after}),
            );
        }
    }
    (count, matches)
}

async fn code(
    conn: &mut PgConnection,
    repo: i64,
    paths: &PathsByHash,
    options: &Options,
    commit: Option<&str>,
) -> Result<Value> {
    let (operator, term, literal);
    let pattern = if let Some(pattern) = &options.pattern {
        operator = if options.case_sensitive { "~" } else { "~*" };
        // PostgreSQL's newline-sensitive mode gives anchors the same per-line scope.
        term = postgres_pattern(&options.query);
        pattern
    } else {
        (operator, term) = (options.text_operator(), options.text_term());
        literal = options.literal_pattern()?;
        &literal
    };
    let candidate_limit = CODE_FILE_LIMIT + 1;
    let hashes = small_hash_filter(paths);
    let scope = if hashes.is_some() {
        "AND hash=ANY($3) ORDER BY hash LIMIT $4"
    } else {
        "ORDER BY hash"
    };
    let sql = format!(
        "SELECT hash, content FROM fullrepo_search_blobs
         WHERE repository_id=$1 AND status='text' AND content {operator} $2 {scope}"
    );
    let mut query = sqlx::query_as::<_, (String, String)>(&sql)
        .bind(repo)
        .bind(term);
    if let Some(hashes) = &hashes {
        query = query.bind(hashes).bind(candidate_limit as i64);
    }
    let mut rows = query.fetch(conn);
    let mut files = Vec::new();
    let mut truncated = false;
    let mut candidates = 0;
    while let Some((hash, content)) = rows.try_next().await.map_err(query_error)? {
        let Some(paths) = paths.get(hash.as_str()) else {
            continue;
        };
        candidates += 1;
        let (count, matches) = code_matches(&content, pattern, options.context);
        if count != 0 {
            for path in paths {
                if files.len() == CODE_FILE_LIMIT {
                    truncated = true;
                    break;
                }
                files.push((Reverse(count), path.as_ref(), matches.clone()));
            }
        }
        // Count in-snapshot SQL matches before Rust verifies their contents.
        if truncated || candidates == candidate_limit {
            break;
        }
    }
    let total = files.len();
    files.sort_unstable_by_key(|(count, path, _)| (*count, *path));
    let items: Vec<_> = options.page(files).map(|(Reverse(count), path, matches)| {
        json!({"path":path,"commit":commit,"matchCount":count,"matches":matches})
    }).collect();
    let mut result = options.envelope(total, items);
    result["truncated"] = json!(truncated);
    Ok(result)
}

async fn symbol_matches(
    conn: &mut PgConnection,
    repo: i64,
    paths: &PathsByHash,
    options: &Options,
    commit: Option<&str>,
) -> Result<Value> {
    let hashes = small_hash_filter(paths);
    let scope = if hashes.is_some() {
        "AND b.hash=ANY($4)"
    } else {
        ""
    };
    let lower = options.query.to_lowercase();
    let (operator, term) = if options.exact {
        ("=", lower)
    } else {
        ("LIKE", like_literal(&lower))
    };
    let query = options.fold(&options.query);
    let sql = format!(
        "SELECT b.hash,b.content FROM fullrepo_search_blobs b
         WHERE b.repository_id=$1 AND b.status='text' {scope}
           AND EXISTS (SELECT 1 FROM fullrepo_search_symbols s
                      WHERE s.blob_id=b.blob_id AND lower(s.name) {operator} $2
                        AND ($3::text IS NULL OR s.kind=$3))"
    );
    let mut candidate_query = sqlx::query_as::<_, (String, String)>(&sql)
        .bind(repo)
        .bind(term)
        .bind(options.kind.as_deref());
    if let Some(hashes) = &hashes {
        candidate_query = candidate_query.bind(hashes);
    }
    let mut rows = candidate_query.fetch(conn);
    let mut items = Vec::new();
    while let Some((hash, content)) = rows.try_next().await.map_err(query_error)? {
        let Some(paths) = paths.get(hash.as_str()) else {
            continue;
        };
        let mut by_extension = HashMap::new();
        for path in paths.iter().map(AsRef::as_ref) {
            let matches = by_extension
                .entry(extension(path).to_ascii_lowercase())
                .or_insert_with_key(|ext| symbols(ext, &content));
            for symbol in matches.iter() {
                if options
                    .kind
                    .as_deref()
                    .is_some_and(|kind| kind != symbol.kind)
                {
                    continue;
                }
                let folded = options.fold(symbol.name);
                if folded == query || (!options.exact && folded.contains(query.as_ref())) {
                    let rank = if folded == query {
                        0
                    } else if folded.starts_with(query.as_ref()) {
                        1
                    } else {
                        2
                    };
                    items.push((
                        rank,
                        folded.into_owned(),
                        path,
                        symbol.line,
                        symbol.name.to_owned(),
                        symbol.kind,
                    ));
                }
            }
        }
    }
    items.sort_unstable();
    let total = items.len();
    let items: Vec<_> = options.page(items).map(|(_, _, path, line, name, kind)| {
        json!({"name":name,"kind":kind,"path":path,"line":line,"commit":commit})
    }).collect();
    Ok(options.envelope(total, items))
}

async fn repository_matches(
    conn: &mut PgConnection,
    repo: &Repository,
    kind: &str,
    options: &Options,
) -> Result<Value> {
    let term = options.text_term();
    let operator = options.text_operator();
    if kind == "findings" {
        let sql = format!(
            "SELECT jsonb_build_object('id',id,'title',title,'severity',severity,'status',status,
                                       'path',path,'lineStart',line_start,'commitId',commit_id)
             FROM fullrepo_findings WHERE repository_id=$1 AND starts_with(path,$3)
               AND ($4::text IS NULL OR branch=$4)
               AND (title {operator} $2 OR description {operator} $2 OR path {operator} $2)
             ORDER BY created_at DESC,id DESC"
        );
        let mut rows = sqlx::query_scalar::<_, Value>(&sql)
            .bind(repo.id)
            .bind(term)
            .bind(&options.prefix)
            .bind(&options.branch)
            .fetch(conn);
        let mut total = 0;
        let mut items = Vec::new();
        while let Some(item) = rows.try_next().await.map_err(query_error)? {
            if visible(repo, item["path"].as_str().unwrap_or_default()) {
                if total >= options.offset && items.len() < options.limit {
                    items.push(item);
                }
                total += 1;
            }
        }
        return Ok(options.envelope(total, items));
    }
    if kind == "tasks" {
        let summary = crate::tasks::SUMMARY_COLUMNS;
        let sql = format!(
            r#"WITH matched AS MATERIALIZED (
                 SELECT {summary}
                 FROM fullrepo_user_tokens
                 WHERE repository_id=$1 AND task_ref {operator} $2
                 GROUP BY task_ref
             ), page AS (
                 SELECT * FROM matched
                 ORDER BY last_activity_at DESC,task_ref DESC LIMIT $3 OFFSET $4
             )
             SELECT (SELECT count(*) FROM matched),
                    coalesce(jsonb_agg(jsonb_build_object(
                        'taskRef',task_ref,'branch',branch,'tokens',tokens,
                        'finished',finish_status IS NOT NULL,'finishStatus',finish_status,
                        'lastActivityAt',to_char(last_activity_at,'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'))
                        ORDER BY last_activity_at DESC,task_ref DESC),'[]'::jsonb)
             FROM page"#
        );
        let (total, sqlx::types::Json(items)): (i64, sqlx::types::Json<Vec<Value>>) =
            sqlx::query_as(&sql)
                .bind(repo.id)
                .bind(term)
                .bind(options.limit as i64)
                .bind(options.offset as i64)
                .fetch_one(conn)
                .await
                .map_err(query_error)?;
        return Ok(options.envelope(total as usize, items));
    }
    let (table, condition, fields, date, filter) = match kind {
        "docs" => (
            "fullrepo_doc_pages",
            format!(
                "NOT archived AND ($5::text IS NULL OR section=$5)
                 AND (title {operator} $2 OR content {operator} $2)"
            ),
            "'id',entry.id,'section',section,'slug',slug,'title',title,'content',content,'outdated',outdated",
            "updated_at",
            options.section.as_deref(),
        ),
        "commits" => (
            "fullrepo_commits",
            format!("message {operator} $2 AND ($5::text IS NULL OR branch=$5)"),
            r#"'id',commit_id,'branch',branch,'message',message,
                 'createdAt',to_char(created_at,'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')"#,
            "created_at",
            options.branch.as_deref(),
        ),
        "pulls" => (
            "fullrepo_pull_requests",
            format!(
                "($5::text IS NULL OR source_branch=$5 OR target_branch=$5)
                 AND (title {operator} $2 OR description {operator} $2 OR id=$6)"
            ),
            r#"'id',entry.id,'title',title,'status',status,'sourceBranch',source_branch,
                 'targetBranch',target_branch,'createdAt',to_char(created_at,'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')"#,
            "created_at",
            options.branch.as_deref(),
        ),
        "releases" => (
            "fullrepo_releases",
            format!("(version {operator} $2 OR message {operator} $2)"),
            r#"'version',version,'versionType',version_type,'message',message,'commitId',snapshot_commit_id,
                 'createdAt',to_char(created_at,'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')"#,
            "created_at",
            None,
        ),
        _ => unreachable!(),
    };
    // Page the narrow set of IDs before fetching any document bodies.
    let sql = format!(
        "WITH matched AS MATERIALIZED (
             SELECT id,{date} AS sort_at FROM {table} WHERE repository_id=$1 AND {condition}
         ), page AS (
             SELECT * FROM matched ORDER BY sort_at DESC NULLS LAST,id DESC LIMIT $3 OFFSET $4
         )
         SELECT (SELECT count(*) FROM matched),
                coalesce(jsonb_agg(jsonb_build_object({fields})
                    ORDER BY page.sort_at DESC NULLS LAST,page.id DESC),'[]'::jsonb)
         FROM page JOIN {table} AS entry ON entry.id=page.id"
    );
    let mut query = sqlx::query_as(&sql)
        .bind(repo.id)
        .bind(term)
        .bind(options.limit as i64)
        .bind(options.offset as i64);
    if kind != "releases" {
        query = query.bind(filter);
    }
    if kind == "pulls" {
        let id = options.query.strip_prefix('#').unwrap_or(&options.query);
        let id = id
            .parse::<i64>()
            .ok()
            .filter(|_| id.bytes().all(|b| b.is_ascii_digit()));
        query = query.bind(id);
    }
    let (total, sqlx::types::Json(mut items)): (i64, sqlx::types::Json<Vec<Value>>) =
        query.fetch_one(conn).await.map_err(query_error)?;
    if kind == "docs" {
        let pattern = options.literal_pattern()?;
        for item in &mut items {
            let content = item.as_object_mut().unwrap().remove("content").unwrap();
            let line = content
                .as_str()
                .unwrap_or_default()
                .lines()
                .find(|line| pattern.is_match(line))
                .or_else(|| {
                    item["title"]
                        .as_str()
                        .filter(|title| pattern.is_match(title))
                })
                .unwrap_or_default();
            item["snippet"] = json!(line);
        }
    } else if kind == "releases" {
        for item in &mut items {
            item["message"] = json!(item["message"]
                .as_str()
                .unwrap_or_default()
                .lines()
                .next()
                .unwrap_or_default());
        }
    }
    Ok(options.envelope(total as usize, items))
}

async fn outline(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let params = query_params(raw.as_deref())?;
    let reference = params
        .get("ref")
        .map_or(repo.default_branch.as_str(), String::as_str);
    validate_ref(reference)?;
    let path = params
        .get("path")
        .ok_or_else(|| invalid_field("path", "Path is required"))?;
    path_name(path).map_err(|_| invalid_field("path", "Invalid file path"))?;
    let mut tx = search_transaction(&state).await?;
    let commit = snapshot(&mut tx, &state.search_cache, &repo, reference)
        .await?
        .ok_or_else(|| missing_file(path, reference))?;
    let hash = commit
        .files
        .get(path.as_str())
        .map(AsRef::as_ref)
        .filter(|_| visible(&repo, path))
        .ok_or_else(|| missing_file(path, reference))?;
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT status,content FROM fullrepo_search_blobs WHERE repository_id=$1 AND hash=$2",
    )
    .bind(repo.id)
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await
    .map_err(query_error)?;
    tx.commit().await.map_err(query_error)?;
    let mut coverage = IndexCoverage {
        pending: 1,
        ..Default::default()
    };
    let (status, symbols) = if let Some((status, content)) = row.as_ref() {
        coverage.record(status, 1, [path.as_str()]);
        let symbols = content.as_deref().map_or_else(Vec::new, |content| {
            symbols(&extension(path).to_ascii_lowercase(), content)
        });
        (status.as_str(), symbols)
    } else {
        ("pending", Vec::new())
    };
    Ok(Json(json!({"path":path,"ref":reference,"commit":commit.id,
        "indexed":coverage.json(state.config.fullrepo.search.max_file_bytes),"status":status,"symbols":symbols})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};

    fn test_cache(
        max_entries: usize,
        max_bytes: usize,
        max_concurrent_builds: usize,
    ) -> SnapshotCache {
        let mut cache = SnapshotCache::new(&config::Search {
            snapshot_cache: config::SnapshotCache {
                max_entries,
                max_bytes,
                max_concurrent_builds,
            },
            ..Default::default()
        });
        // Isolate gauges from other unit tests running in this process.
        cache.live_bytes = Arc::default();
        cache
    }

    fn fixture(id: &str, path: String) -> Snapshot {
        Snapshot {
            id: id.into(),
            files: BTreeMap::from([(path, Some("f".repeat(64)))]),
            ..Default::default()
        }
    }

    async fn test_snapshot(
        cache: &SnapshotCache,
        repo: i64,
        id: &str,
        path: String,
    ) -> Arc<CachedSnapshot> {
        cache
            .get(repo, id, ready(Ok(fixture(id, path))))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn snapshot_cache_is_repository_scoped_and_evicts_least_recently_used_by_count() {
        let cache = test_cache(2, 8192, 4);
        let first = test_snapshot(&cache, 1, "same", "first".into()).await;
        let second = test_snapshot(&cache, 2, "same", "second".into()).await;
        assert!(!Arc::ptr_eq(&first, &second));
        let weight = first.weight();
        drop(second);
        let hit = cache
            .get(1, "same", async { panic!("cache miss") })
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &hit));
        drop((first, hit));
        let third = test_snapshot(&cache, 1, "next", "third".into()).await;
        assert_eq!(
            cache.metrics(),
            json!({
                "hits": 1, "misses": 3, "evictions": 1, "oversize_rejections": 0, "builds_waiting": 0,
                "entries": 2, "cached_bytes": weight + third.weight(), "live_bytes": weight + third.weight(),
                "max_entries": 2, "max_bytes": 8192, "max_concurrent_builds": 4,
            })
        );
        assert_eq!(cache.entries.lock().unwrap().lru[1].0, (1, "same".into()));
    }

    #[tokio::test]
    async fn snapshot_cache_counts_oversize_and_other_uncached_live_bytes() {
        let gauge = Arc::default();
        let weight = |path| CachedSnapshot::new(fixture("a", path), &gauge).weight();
        let cache = test_cache(4, weight("a".repeat(400)) + weight("d".into()), 4);
        drop(test_snapshot(&cache, 1, "a", "a".repeat(400)).await);
        let pinned = test_snapshot(&cache, 1, "b", "b".repeat(400)).await;
        assert_eq!(cache.metrics()["evictions"], 1);
        let oversized = test_snapshot(&cache, 1, "c", "c".repeat(1500)).await;
        let other = test_snapshot(&cache, 1, "d", "d".into()).await;
        let metrics = cache.metrics();
        assert_eq!(metrics["oversize_rejections"], 1);
        assert_eq!(metrics["entries"], 1);
        assert_eq!(metrics["cached_bytes"], pinned.weight());
        assert_eq!(
            metrics["live_bytes"],
            pinned.weight() + oversized.weight() + other.weight()
        );
        drop((pinned, oversized));
        // Without the unadmitted d, both b and e would fit.
        let next = test_snapshot(&cache, 1, "e", "e".into()).await;
        assert_eq!(cache.metrics()["evictions"], 2);
        assert_eq!(cache.metrics()["entries"], 1);
        drop(other);
        assert_eq!(cache.metrics()["live_bytes"], next.weight());
        assert_eq!(
            cache.metrics()["live_bytes"],
            cache.metrics()["cached_bytes"]
        );
    }

    #[tokio::test]
    async fn snapshot_cache_either_zero_limit_disables_reuse() {
        for (max_entries, max_bytes) in [(0, 8192), (2, 0)] {
            let cache = test_cache(max_entries, max_bytes, 2);
            let load = || async {
                tokio::task::yield_now().await;
                Ok(fixture("a", "file".into()))
            };
            let (first, second) =
                tokio::join!(cache.get(1, "a", load()), cache.get(1, "a", load()));
            let (first, second) = (first.unwrap(), second.unwrap());
            assert!(!Arc::ptr_eq(&first, &second));
            assert_eq!(cache.metrics()["misses"], 2);
            assert_eq!(cache.metrics()["entries"], 0);
            assert_eq!(
                cache.metrics()["live_bytes"],
                first.weight() + second.weight()
            );
        }
    }

    #[tokio::test]
    async fn snapshot_cache_adds_coverage_weight_once_and_trims() {
        let fixture_weight =
            CachedSnapshot::new(fixture("a", "a".repeat(300)), &Arc::default()).weight();
        let cache = test_cache(4, 2 * fixture_weight, 4);
        drop(test_snapshot(&cache, 1, "a", "a".repeat(300)).await);
        let snapshot = test_snapshot(&cache, 1, "b", "b".repeat(300)).await;
        assert_eq!(cache.metrics()["entries"], 2);
        let base = snapshot.weight();
        let skipped = HashMap::from([("f".repeat(64), "binary".into())]);
        cache.store_coverage(1, &snapshot, skipped.clone());
        cache.store_coverage(1, &snapshot, skipped);
        assert!(snapshot.weight() > base);
        assert_eq!(cache.metrics()["entries"], 1);
        assert_eq!(cache.metrics()["cached_bytes"], snapshot.weight());
        assert_eq!(cache.metrics()["live_bytes"], snapshot.weight());
        drop(snapshot);
        let gauge = Arc::clone(&cache.live_bytes);
        drop(cache);
        assert_eq!(gauge.load(Relaxed), 0);
    }

    #[tokio::test]
    async fn snapshot_cache_preserves_flights_and_build_bound_under_pressure() {
        use tokio::sync::Barrier;

        let cache = test_cache(1, 900, 2);
        let uncached = test_cache(0, 900, 2);
        let start = Barrier::new(24);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let loads: [AtomicUsize; 3] = Default::default();
        let requests = (0..24).map(|index| {
            let (cache, start, active, peak, loads) = (&cache, &start, &active, &peak, &loads);
            async move {
                let commit = index % loads.len();
                let id = commit.to_string();
                start.wait().await;
                cache
                    .get(1, &id, async {
                        loads[commit].fetch_add(1, Relaxed);
                        peak.fetch_max(active.fetch_add(1, Relaxed) + 1, Relaxed);
                        // Let every request reach its flight before any build finishes.
                        tokio::task::yield_now().await;
                        active.fetch_sub(1, Relaxed);
                        Ok(fixture(&id, "needle".repeat(100)))
                    })
                    .await
                    .unwrap()
            }
        });
        let results = tokio::time::timeout(
            Duration::from_secs(5),
            futures_util::future::join_all(requests),
        )
        .await
        .unwrap();
        assert_eq!(peak.load(Relaxed), 2);
        for (commit, load) in loads.iter().enumerate() {
            let id = commit.to_string();
            let baseline = test_snapshot(&uncached, 1, &id, "needle".repeat(100)).await;
            for item in results.iter().skip(commit).step_by(loads.len()) {
                assert!(Arc::ptr_eq(item, &results[commit]));
                assert_eq!(item.id, baseline.id);
                let search = |snapshot: &CachedSnapshot| {
                    path_matches(
                        snapshot.files.keys().map(AsRef::as_ref),
                        &Options::parse(Some("q=needle&type=path")).unwrap(),
                        Some(&snapshot.id),
                    )
                };
                assert_eq!(search(item), search(&baseline));
            }
            assert_eq!(load.load(Relaxed), 1);
        }
        drop(results);
        assert_eq!(cache.metrics()["oversize_rejections"], 3);
        assert_eq!(cache.metrics()["builds_waiting"], 0);
        assert_eq!(
            cache.metrics()["live_bytes"],
            cache.metrics()["cached_bytes"]
        );
        assert_eq!(uncached.metrics()["entries"], 0);
    }

    #[tokio::test]
    async fn snapshot_cache_cleans_up_cancelled_build_waiters() {
        let cache = test_cache(2, 8192, 1);
        let permit = cache.builds.acquire().await.unwrap();
        let mut builder = Box::pin(cache.get(1, "queued", pending()));
        let mut waiter = Box::pin(cache.get(1, "queued", pending()));
        assert!(futures_util::poll!(&mut builder).is_pending());
        assert!(futures_util::poll!(&mut waiter).is_pending());
        assert_eq!(cache.metrics()["builds_waiting"], 1);
        drop(builder);
        assert_eq!(cache.metrics()["builds_waiting"], 0);
        assert!(futures_util::poll!(&mut waiter).is_pending());
        assert_eq!(cache.metrics()["builds_waiting"], 1);
        drop(waiter);
        assert!(cache.entries.lock().unwrap().flights.is_empty());
        assert_eq!(cache.metrics()["builds_waiting"], 0);
        drop(permit);
        test_snapshot(&cache, 1, "queued", "file".into()).await;
        assert_eq!(cache.metrics()["entries"], 1);
    }

    #[test]
    fn coverage_caps_and_orders_skipped_paths_without_capping_blob_counts() {
        let paths: Vec<_> = (0..25).rev().map(|i| format!("file_{i:02}")).collect();
        let mut coverage = IndexCoverage {
            pending: 26,
            ..Default::default()
        };
        coverage.record("binary", 25, paths.iter().map(String::as_str));
        let result = coverage.json(512);
        assert_eq!(result["pending"], 1);
        assert_eq!(result["skipped"]["binary"], 25);
        let skipped = result["skippedPaths"].as_array().unwrap();
        assert_eq!(skipped.len(), 20);
        assert_eq!(skipped[0], json!({"path":"file_00","reason":"binary"}));
        assert_eq!(skipped[19], json!({"path":"file_19","reason":"binary"}));
    }

    #[test]
    fn matches_once_per_line_and_caps_snippets() {
        let content = format!(
            "needle twice needle\n{}needle\n{}",
            "é".repeat(305),
            "needle\n".repeat(4)
        );
        let (count, matches) = code_matches(&content, &Regex::new("needle").unwrap(), 1);
        assert_eq!(count, 6);
        assert_eq!(matches.len(), 5);
        assert_eq!(matches[0]["line"], 1);
        assert_eq!(matches[1]["text"].as_str().unwrap().chars().count(), 300);
        assert_eq!(matches[1]["before"], json!(["needle twice needle"]));
    }

    #[test]
    fn translates_regex_boundaries_and_escapes_literal_like_patterns() {
        assert_eq!(postgres_pattern(r"\ba\\b\B\z"), r"(?n)\ya\\b\Y\Z");
        assert_eq!(like_literal(r"foo_%\bar"), r"%foo\_\%\\bar%");
    }

    #[test]
    fn exact_literals_escape_punctuation_and_check_both_word_edges() {
        let options = Options::parse(Some("q=%28C%2B%2B%29&exact=true")).unwrap();
        let pattern = options.literal_pattern().unwrap();
        assert!(pattern.is_match("Use (c++) here."));
        assert!(!pattern.is_match("Use(C++)here."));
        assert!(!pattern.is_match("Use (Cxxxx) here."));
        assert_eq!(options.text_term(), r"(?<!\w)\(C\+\+\)(?!\w)");
    }
}
