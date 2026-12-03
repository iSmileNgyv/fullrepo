//! Loading, building and storing commit graphs; the background worker.

use super::{
    build::{build, Aborted, Analyzers, Base, Control, Input},
    cache::{GraphCache, Key},
    facts::DbSource,
    model::GRAPH_VERSION,
    store::{decode, encode, Graph},
};
use crate::{
    auth::now,
    backoff::{delay, Backoff},
    browse::load_commit,
    error::ApiError,
    AppState,
};
use anyhow::{anyhow, Context};
use sqlx::Row;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How far up the first-parent chain the builder looks for a stored graph.
const ANCESTOR_LIMIT: i32 = 50;
const WORKER_BATCH: i64 = 20;

/// Pause before a (repository, commit) whose build timed out may be built again: 1 min, doubling, 1 h.
const RETRY_BASE: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(3600);
/// The worker's pause after consecutive database errors never exceeds this.
const WORKER_BACKOFF_MAX: Duration = Duration::from_secs(60);

#[derive(Clone)]
enum BuildError {
    Timeout,
    Cancelled,
    Failed(String),
}

type BuildResult = Option<Result<Arc<Graph>, BuildError>>;

/// In-memory record of builds that timed out: no new attempt before `until`.
#[derive(Default)]
struct Retries {
    entries: HashMap<Key, (u32, Instant)>,
}

impl Retries {
    fn blocked(&self, key: &Key, now: Instant) -> bool {
        self.entries.get(key).is_some_and(|(_, until)| now < *until)
    }

    fn timed_out(&mut self, key: Key, now: Instant) -> Duration {
        // Forget old entries so the map cannot grow without bound.
        self.entries
            .retain(|_, (_, until)| *until + RETRY_MAX > now);
        let failures = self.entries.get(&key).map_or(0, |(count, _)| *count) + 1;
        let pause = delay(RETRY_BASE, RETRY_MAX, failures);
        self.entries.insert(key, (failures, now + pause));
        pause
    }

    fn forget(&mut self, key: &Key) {
        self.entries.remove(key);
    }
}

pub(crate) struct Runtime {
    pub cache: GraphCache,
    // One build per (repository, commit); later requests wait on the same one.
    builds: Mutex<HashMap<Key, watch::Receiver<BuildResult>>>,
    retries: Mutex<Retries>,
    /// Cancelled at shutdown; every build holds a child token.
    cancel: CancellationToken,
}

impl Runtime {
    pub(crate) fn new(config: &crate::config::Graph) -> Self {
        Self {
            cache: GraphCache::new(&config.cache),
            builds: Mutex::default(),
            retries: Mutex::default(),
            cancel: CancellationToken::new(),
        }
    }

    /// Why a build of this commit is not attempted now (it timed out recently).
    pub(crate) fn failure(&self, repo: i64, commit: &str) -> Option<&'static str> {
        self.retries
            .lock()
            .unwrap()
            .blocked(&(repo, commit.to_owned()), Instant::now())
            .then_some("timeout")
    }

    pub(crate) fn is_building(&self, repo: i64, commit: &str) -> bool {
        self.builds
            .lock()
            .unwrap()
            .contains_key(&(repo, commit.to_owned()))
    }
}

struct Inflight<'a> {
    runtime: &'a Runtime,
    key: Key,
}

impl Drop for Inflight<'_> {
    fn drop(&mut self) {
        self.runtime.builds.lock().unwrap().remove(&self.key);
    }
}

pub(crate) enum Ensured {
    Ready(Arc<Graph>),
    /// The build is still running; it continues in the background.
    Building,
    /// The build was aborted (`reason`: `timeout`) and is not retried yet.
    Failed(&'static str),
}

/// Cancels every running graph build (shutdown).
pub fn cancel_builds(state: &AppState) {
    state.graph.cancel.cancel();
}

/// Waits until the cancelled builds have left (they notice between files); the caller bounds it.
pub async fn drain_builds(state: &AppState) {
    while !state.graph.builds.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A stored graph of the current version, from the cache or the database.
pub(crate) async fn load(
    state: &AppState,
    repo: i64,
    commit: &str,
) -> anyhow::Result<Option<Arc<Graph>>> {
    let runtime = &state.graph;
    if let Some(graph) = runtime.cache.get(repo, commit) {
        return Ok(Some(graph));
    }
    let row = sqlx::query(
        "SELECT built_from,data,stats FROM fullrepo_graph_snapshots
         WHERE repository_id=$1 AND commit_id=$2 AND version=$3",
    )
    .bind(repo)
    .bind(commit)
    .bind(GRAPH_VERSION)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let built_from: Option<String> = row.try_get("built_from")?;
    let data: Vec<u8> = row.try_get("data")?;
    let stats: serde_json::Value = row.try_get("stats")?;
    let live = Arc::clone(runtime.cache.live_bytes());
    let graph = tokio::task::spawn_blocking(move || {
        let (stored, len) = decode(&data)?;
        anyhow::Ok(Graph::new(stored, built_from, stats, len, &live))
    })
    .await??;
    let graph = Arc::new(graph);
    runtime.cache.admit(repo, &graph);
    Ok(Some(graph))
}

async fn touch(state: &AppState, repo: i64, graph: &Graph) {
    if graph.should_touch() {
        let _ = sqlx::query(
            "UPDATE fullrepo_graph_snapshots SET last_used_at=$3 WHERE repository_id=$1 AND commit_id=$2",
        )
        .bind(repo)
        .bind(graph.commit())
        .bind(now())
        .execute(&state.pool)
        .await;
    }
}

/// Whether blobs that were pending when `graph` was built have been indexed since.
async fn pending_ready(state: &AppState, repo: i64, graph: &Graph) -> anyhow::Result<bool> {
    let Some(commit) = load_commit(&state.pool, repo, graph.commit())
        .await
        .map_err(|error| anyhow!(error.message().to_owned()))?
    else {
        return Ok(false);
    };
    let hashes: Vec<&str> = graph
        .stored
        .pending
        .iter()
        .filter_map(|path| commit.files.get(path)?.as_deref())
        .collect();
    let ready: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM fullrepo_search_blobs WHERE repository_id=$1 AND hash=ANY($2)",
    )
    .bind(repo)
    .bind(&hashes)
    .fetch_one(&state.pool)
    .await?;
    Ok(ready > 0)
}

/// The graph of `commit`, building it when missing. With `wait`, a build that has not finished by
/// then keeps running and `Building` is returned.
pub(crate) async fn ensure(
    state: &AppState,
    repo: i64,
    commit: &str,
    wait: Option<Duration>,
) -> Result<Ensured, ApiError> {
    Ok(ensure_built(state, repo, commit, wait).await?.0)
}

/// `ensure`, also telling whether a build ran.
async fn ensure_built(
    state: &AppState,
    repo: i64,
    commit: &str,
    wait: Option<Duration>,
) -> Result<(Ensured, bool), ApiError> {
    if let Some(graph) = load(state, repo, commit)
        .await
        .map_err(ApiError::internal)?
    {
        if !graph.is_partial()
            || !pending_ready(state, repo, &graph)
                .await
                .map_err(ApiError::internal)?
        {
            touch(state, repo, &graph).await;
            return Ok((Ensured::Ready(graph), false));
        }
    }
    if let Some(reason) = state.graph.failure(repo, commit) {
        return Ok((Ensured::Failed(reason), false));
    }
    let mut receiver = start(state, repo, commit);
    let finished = async {
        receiver
            .wait_for(Option::is_some)
            .await
            .map(|result| result.clone().unwrap())
    };
    let result = match wait {
        Some(wait) => match tokio::time::timeout(wait, finished).await {
            Ok(result) => result,
            Err(_) => return Ok((Ensured::Building, false)),
        },
        None => finished.await,
    };
    match result {
        Ok(Ok(graph)) => Ok((Ensured::Ready(graph), true)),
        Ok(Err(BuildError::Timeout)) => Ok((Ensured::Failed("timeout"), false)),
        Ok(Err(BuildError::Cancelled)) => Err(ApiError::internal("graph build cancelled")),
        Ok(Err(BuildError::Failed(message))) => Err(ApiError::internal(message)),
        Err(error) => Err(ApiError::internal(error)),
    }
}

fn start(state: &AppState, repo: i64, commit: &str) -> watch::Receiver<BuildResult> {
    let key = (repo, commit.to_owned());
    let mut builds = state.graph.builds.lock().unwrap();
    if let Some(receiver) = builds.get(&key) {
        return receiver.clone();
    }
    let (sender, receiver) = watch::channel(None);
    builds.insert(key.clone(), receiver.clone());
    drop(builds);
    let state = state.clone();
    tokio::spawn(async move {
        let _inflight = Inflight {
            runtime: &state.graph,
            key,
        };
        let commit = _inflight.key.1.clone();
        let config = &state.config.fullrepo.graph;
        let cancel = state.graph.cancel.child_token();
        let deadline = Instant::now() + Duration::from_millis(config.max_build_ms);
        let control = Control::new(
            cancel.clone(),
            deadline,
            Duration::from_millis(config.debug_link_delay_ms),
        );
        let outcome = tokio::select! {
            result = build_and_store(&state, repo, &commit, &control) => result,
            _ = tokio::time::sleep_until(deadline.into()) => Err(Aborted::Timeout.into()),
            _ = cancel.cancelled() => Err(Aborted::Cancelled.into()),
        };
        let key = _inflight.key.clone();
        let result = outcome.map_err(|error| match error.downcast_ref::<Aborted>() {
            Some(Aborted::Timeout) => {
                let pause = state
                    .graph
                    .retries
                    .lock()
                    .unwrap()
                    .timed_out(key.clone(), Instant::now());
                tracing::warn!(
                    repository_id = repo, commit_id = %commit,
                    max_build_ms = config.max_build_ms, retry_in_s = pause.as_secs(),
                    "graph build aborted: exceeded max-build-ms"
                );
                BuildError::Timeout
            }
            Some(Aborted::Cancelled) => {
                tracing::info!(repository_id = repo, commit_id = %commit, "graph build cancelled");
                BuildError::Cancelled
            }
            None => {
                tracing::warn!(repository_id = repo, commit_id = %commit, %error, "graph build failed");
                BuildError::Failed(format!("graph build failed: {error:#}"))
            }
        });
        if result.is_ok() {
            state.graph.retries.lock().unwrap().forget(&key);
        }
        // Leave the map before announcing, so a waiter that retries finds the stored graph.
        drop(_inflight);
        let _ = sender.send(Some(result));
    });
    receiver
}

/// Nearest stored graph on the first-parent chain of `commit` (the commit itself if it is stored).
async fn nearest_stored(
    state: &AppState,
    repo: i64,
    commit: &str,
) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "WITH RECURSIVE chain(commit_id,parent,depth) AS (
             SELECT commit_id,parent_commit_id,0 FROM fullrepo_commits
             WHERE repository_id=$1 AND commit_id=$2
           UNION ALL
             SELECT c.commit_id,c.parent_commit_id,chain.depth+1 FROM fullrepo_commits c
             JOIN chain ON c.repository_id=$1 AND c.commit_id=chain.parent WHERE chain.depth<$4)
         SELECT s.commit_id FROM chain
         JOIN fullrepo_graph_snapshots s
           ON s.repository_id=$1 AND s.commit_id=chain.commit_id AND s.version=$3
         ORDER BY chain.depth LIMIT 1",
    )
    .bind(repo)
    .bind(commit)
    .bind(GRAPH_VERSION)
    .bind(ANCESTOR_LIMIT)
    .fetch_optional(&state.pool)
    .await?)
}

async fn build_and_store(
    state: &AppState,
    repo: i64,
    commit: &str,
    control: &Control,
) -> anyhow::Result<Arc<Graph>> {
    let snapshot = load_commit(&state.pool, repo, commit)
        .await
        .map_err(|error| anyhow!(error.message().to_owned()))?
        .context("commit not found")?;
    let base = match nearest_stored(state, repo, commit).await? {
        Some(id) => match load(state, repo, &id).await? {
            Some(graph) => {
                let files = load_commit(&state.pool, repo, &id)
                    .await
                    .map_err(|error| anyhow!(error.message().to_owned()))?
                    .map(|commit| commit.files);
                files.map(|files| (graph, files))
            }
            None => None,
        },
        None => None,
    };
    let source = DbSource {
        state,
        repo,
        control,
    };
    let (stored, mut stats) = build(
        &source,
        &Analyzers,
        Input {
            commit,
            files: &snapshot.files,
            base: base.as_ref().map(|(graph, files)| Base {
                graph: &graph.stored,
                files,
            }),
            control,
        },
    )
    .await?;
    let built_from = base
        .as_ref()
        .map(|(graph, _)| graph.commit().to_owned())
        .filter(|id| id != commit);
    let (data, len) = {
        let stored = stored.clone();
        tokio::task::spawn_blocking(move || encode(&stored)).await??
    };
    stats.bytes = data.len();
    let stats = stats.json();
    sqlx::query(
        "INSERT INTO fullrepo_graph_snapshots
         (repository_id,commit_id,version,built_from,data,stats,built_at,last_used_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$7)
         ON CONFLICT (repository_id,commit_id) DO UPDATE SET version=EXCLUDED.version,
           built_from=EXCLUDED.built_from,data=EXCLUDED.data,stats=EXCLUDED.stats,
           built_at=EXCLUDED.built_at,last_used_at=EXCLUDED.last_used_at",
    )
    .bind(repo)
    .bind(commit)
    .bind(GRAPH_VERSION)
    .bind(&built_from)
    .bind(&data)
    .bind(&stats)
    .bind(now())
    .execute(&state.pool)
    .await?;
    retain(state, repo).await?;
    let graph = Arc::new(Graph::new(
        stored,
        built_from,
        stats,
        len,
        state.graph.cache.live_bytes(),
    ));
    state.graph.cache.admit(repo, &graph);
    Ok(graph)
}

/// Keeps the default-branch tip graph and the most recently used ones, up to `max-stored-per-repo`.
async fn retain(state: &AppState, repo: i64) -> anyhow::Result<()> {
    sqlx::query(
        "DELETE FROM fullrepo_graph_snapshots WHERE repository_id=$1 AND (version<>$3 OR commit_id NOT IN (
           SELECT commit_id FROM fullrepo_graph_snapshots WHERE repository_id=$1 AND version=$3
           ORDER BY coalesce(commit_id=(SELECT h.head_commit_id FROM fullrepo_branch_heads h
                      JOIN fullrepo_repositories r ON r.id=h.repository_id AND r.default_branch=h.branch
                      WHERE h.repository_id=$1),false) DESC, last_used_at DESC, commit_id
           LIMIT $2))",
    )
    .bind(repo)
    .bind(state.config.fullrepo.graph.max_stored_per_repo as i64)
    .bind(GRAPH_VERSION)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Builds (or completes) the graph of every default-branch tip that lacks a complete one. Returns the
/// number of graphs built.
pub async fn build_default_tips(state: &AppState) -> anyhow::Result<usize> {
    let tips: Vec<(i64, String)> = sqlx::query_as(
        "SELECT r.id,h.head_commit_id FROM fullrepo_repositories r
         JOIN fullrepo_branch_heads h ON h.repository_id=r.id AND h.branch=r.default_branch
         WHERE h.head_commit_id IS NOT NULL AND NOT EXISTS (
           SELECT 1 FROM fullrepo_graph_snapshots g
           WHERE g.repository_id=r.id AND g.commit_id=h.head_commit_id AND g.version=$1
             AND coalesce((g.stats->>'pending')::int,0)=0)
         ORDER BY h.updated_at DESC LIMIT $2",
    )
    .bind(GRAPH_VERSION)
    .bind(WORKER_BATCH)
    .fetch_all(&state.pool)
    .await?;
    let mut built = 0;
    let mut failed = 0;
    let mut last_error = None;
    for (repo, commit) in &tips {
        match ensure_built(state, *repo, commit, None).await {
            // A partial graph whose pending blobs are still not indexed is not rebuilt.
            Ok((_, true)) => built += 1,
            Ok(_) => {}
            Err(error) => {
                failed += 1;
                last_error = Some(error.message().to_owned());
            }
        }
    }
    // Every attempt failed (e.g. the database went away): let the caller back off.
    if let (0, true, Some(message)) = (built, failed == tips.len(), last_error) {
        return Err(anyhow!(message));
    }
    Ok(built)
}

/// Background worker: never blocks a push; graphs of other refs are built on first request.
pub async fn run(state: AppState, stop: CancellationToken) -> anyhow::Result<()> {
    let config = &state.config.fullrepo.graph;
    if !config.enabled {
        return Ok(());
    }
    let interval = Duration::from_millis(config.interval_ms);
    let mut backoff = Backoff::new(interval, WORKER_BACKOFF_MAX.max(interval));
    while !stop.is_cancelled() {
        let outcome = tokio::select! {
            _ = stop.cancelled() => break,
            outcome = build_default_tips(&state) => outcome,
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
                    tracing::warn!(%error, failures = backoff.failures(), retry_in_s = step.delay.as_secs(), "graph worker batch failed");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timed_out_commit_waits_out_an_exponential_pause() {
        let mut retries = Retries::default();
        let key: Key = (1, "abc".into());
        let start = Instant::now();
        assert!(!retries.blocked(&key, start));
        assert_eq!(
            retries.timed_out(key.clone(), start),
            Duration::from_secs(60)
        );
        assert!(retries.blocked(&key, start + Duration::from_secs(59)));
        assert!(!retries.blocked(&key, start + Duration::from_secs(61)));
        // Other commits are not affected.
        assert!(!retries.blocked(&(1, "other".into()), start));
        let later = start + Duration::from_secs(61);
        assert_eq!(
            retries.timed_out(key.clone(), later),
            Duration::from_secs(120)
        );
        let mut pause = Duration::ZERO;
        for _ in 0..10 {
            pause = retries.timed_out(key.clone(), later);
        }
        assert_eq!(pause, RETRY_MAX);
        retries.forget(&key);
        assert!(!retries.blocked(&key, later));
    }
}
