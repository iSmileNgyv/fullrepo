//! Loading, building and storing commit graphs; the background worker.

use super::{
    build::{build, Analyzers, Base, Input},
    cache::{GraphCache, Key},
    facts::DbSource,
    model::GRAPH_VERSION,
    store::{decode, encode, Graph},
};
use crate::{auth::now, browse::load_commit, error::ApiError, AppState};
use anyhow::{anyhow, Context};
use sqlx::Row;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How far up the first-parent chain the builder looks for a stored graph.
const ANCESTOR_LIMIT: i32 = 50;
const WORKER_BATCH: i64 = 20;

type BuildResult = Option<Result<Arc<Graph>, String>>;

pub(crate) struct Runtime {
    pub cache: GraphCache,
    // One build per (repository, commit); later requests wait on the same one.
    builds: Mutex<HashMap<Key, watch::Receiver<BuildResult>>>,
}

impl Runtime {
    pub(crate) fn new(config: &crate::config::Graph) -> Self {
        Self {
            cache: GraphCache::new(&config.cache),
            builds: Mutex::default(),
        }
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
        Ok(Err(message)) => Err(ApiError::internal(message)),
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
        let result = build_and_store(&state, repo, &commit)
            .await
            .map_err(|error| {
                tracing::warn!(repository_id = repo, commit_id = %commit, %error, "graph build failed");
                format!("graph build failed: {error:#}")
            });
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

async fn build_and_store(state: &AppState, repo: i64, commit: &str) -> anyhow::Result<Arc<Graph>> {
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
    let source = DbSource { state, repo };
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
    for (repo, commit) in tips {
        match ensure_built(state, repo, &commit, None).await {
            // A partial graph whose pending blobs are still not indexed is not rebuilt.
            Ok((_, true)) => built += 1,
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(repository_id = repo, commit_id = %commit, error = error.message(), "graph worker");
            }
        }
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
    while !stop.is_cancelled() {
        match build_default_tips(&state).await {
            Ok(count) if count > 0 => continue,
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "graph worker batch failed"),
        }
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = tokio::time::sleep(interval) => {}
        }
    }
    Ok(())
}
