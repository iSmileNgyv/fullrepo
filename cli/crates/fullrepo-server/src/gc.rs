use crate::{
    auth::now,
    config::duration,
    error::{ApiError, Result},
    repositories::lock,
    storage::storage_path,
    AppState,
};
use chrono::{Duration, NaiveDateTime};
use futures_util::TryStreamExt;
use std::collections::{BTreeMap, HashMap};
use tokio_util::sync::CancellationToken;

pub async fn run(state: AppState, stop: CancellationToken) -> anyhow::Result<()> {
    let config = &state.config.fullrepo.gc;
    if !config.enabled {
        return Ok(());
    }
    let grace = chrono::Duration::from_std(duration(&config.grace_period)?)?;
    let mut tick = tokio::time::interval(duration(&config.interval)?);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            _ = tick.tick() => {}
        }
        if let Some(cutoff) = now().checked_sub_signed(grace) {
            if let Err(error) = sweep(&state, cutoff).await {
                tracing::warn!(?error, "garbage collection failed");
            }
        }
    }
}

pub async fn sweep(state: &AppState, cutoff: NaiveDateTime) -> anyhow::Result<()> {
    let mcp_windows = sqlx::query("DELETE FROM fullrepo_mcp_call_windows WHERE window_start < statement_timestamp() - interval '1 hour'")
        .execute(&state.pool)
        .await;
    let tokens = crate::task_tokens::purge(&state.pool, now() - Duration::days(7)).await;
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM fullrepo_repositories ORDER BY id")
        .fetch_all(&state.pool)
        .await?;
    for repo in ids {
        if let Err(error) = mark_orphans(state, repo, cutoff).await {
            tracing::warn!(repo, ?error, "failed to queue orphan blobs");
        }
        if let Err(error) = purge_files(state, repo).await {
            tracing::warn!(repo, ?error, "failed to purge orphan blobs");
        }
    }
    tokens?;
    mcp_windows?;
    Ok(())
}

pub async fn mark_orphans(state: &AppState, repo: i64, cutoff: NaiveDateTime) -> Result<usize> {
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo).await?;
    let mut candidates: HashMap<String, i64> = sqlx::query_as::<_, (String, i64)>(
        "SELECT hash,id FROM fullrepo_blobs WHERE repository_id=$1 AND storage_type='LOCAL'
            AND created_at<$2 AND (last_uploaded_at IS NULL OR last_uploaded_at<$2)",
    )
    .bind(repo)
    .bind(cutoff)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    if candidates.is_empty() {
        return Ok(0);
    }
    {
        let mut rows = sqlx::query_scalar::<_, String>(
            "SELECT files::text FROM fullrepo_commits WHERE repository_id=$1",
        )
        .bind(repo)
        .fetch(&mut *tx);
        while !candidates.is_empty() {
            let Some(snapshot) = rows.try_next().await? else {
                break;
            };
            let snapshot: BTreeMap<String, Option<String>> =
                serde_json::from_str(&snapshot).map_err(ApiError::internal)?;
            for hash in snapshot.values().flatten() {
                candidates.remove(hash);
            }
        }
    }
    let ids: Vec<_> = candidates.into_values().collect();
    for chunk in ids.chunks(1000) {
        sqlx::query("WITH orphans AS (DELETE FROM fullrepo_blobs WHERE id=ANY($1) RETURNING id,repository_id,hash,storage_path)
            INSERT INTO fullrepo_blob_deletions (id,repository_id,hash,storage_path) SELECT * FROM orphans")
            .bind(chunk).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(ids.len())
}

pub async fn purge_files(state: &AppState, repo: i64) -> Result<()> {
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo).await?;
    let pending: Vec<(i64,String,bool)> = sqlx::query_as(
        "SELECT d.id,d.storage_path,EXISTS (SELECT FROM fullrepo_blobs b WHERE b.repository_id=d.repository_id AND b.hash=d.hash)
            FROM fullrepo_blob_deletions d WHERE d.repository_id=$1").bind(repo).fetch_all(&mut *tx).await?;
    let base = &state.config.fullrepo.storage.local.base_path;
    for (id, relative, recreated) in pending {
        if !recreated {
            let path = storage_path(base, &relative)?;
            if let Err(error) = tokio::fs::remove_file(path).await {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(repo,id,%error,"failed to delete orphan blob");
                    continue;
                }
            }
        }
        sqlx::query("DELETE FROM fullrepo_blob_deletions WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}
