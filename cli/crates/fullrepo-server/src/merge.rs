use crate::{
    browse::save_blob,
    commits::{self, Graph, Snapshot, Stored},
    error::{ApiError, Result},
    path_rules::{changed_paths, PathPolicy},
    repositories::Repository,
    storage::{self, storage_path},
    AppState,
};
use fullrepo_core::{line_merge, ObjectId};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet, HashMap};

type Files = BTreeMap<String, Option<String>>;

pub struct Plan {
    pub response: Value,
    files: Files,
    merged: BTreeMap<String, Vec<u8>>,
    conflicts: Vec<Value>,
    /// Applying the plan would leave the target tree unchanged.
    noop: bool,
}

pub const STRATEGIES: [&str; 5] = ["fast-forward", "no-ff", "squash", "merge", "rebase"];

pub fn validate_strategy(strategy: Option<&str>) -> Result<()> {
    if strategy.is_some_and(|strategy| !STRATEGIES.contains(&strategy)) {
        return Err(ApiError::validation(
            "strategy",
            "Merge strategy must be 'fast-forward', 'no-ff', 'squash', 'merge', or 'rebase'",
        ));
    }
    Ok(())
}

pub fn operation(message: impl Into<String>) -> ApiError {
    ApiError::new(409, "branch_operation_failed", message)
}

pub async fn analyze(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    graph: &Graph,
    target: &str,
    source: &str,
) -> Result<Plan> {
    let base = graph.merge_base(target, source);
    let (ahead, behind) = graph.distance(target, source);
    let fast_forward =
        target != source && behind == 0 && graph.ancestors([source]).contains(target);
    plan(
        state,
        conn,
        repo,
        base,
        target,
        source,
        (ahead, behind, fast_forward),
    )
    .await
}

/// Three-way plan of `source` onto `target` relative to an explicit `base`.
async fn plan(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    base: Option<&str>,
    target: &str,
    source: &str,
    (ahead, behind, fast_forward): (usize, usize, bool),
) -> Result<Plan> {
    let ids: Vec<_> = [Some(target), Some(source), base]
        .into_iter()
        .flatten()
        .map(str::to_owned)
        .collect();
    let mut snapshots = HashMap::new();
    for row in sqlx::query_as::<_, Stored>(&format!(
        "{} WHERE repository_id=$1 AND commit_id=ANY($2)",
        commits::SELECT
    ))
    .bind(repo.id)
    .bind(ids)
    .fetch_all(conn)
    .await?
    {
        let snap = row.snapshot()?;
        snapshots.insert(snap.id, snap.files);
    }
    let get = |id| {
        snapshots
            .get(id)
            .ok_or_else(|| operation("Cannot analyze merge: commits not found"))
    };
    let empty = BTreeMap::new();
    let base_files = base.map(get).transpose()?.unwrap_or(&empty);
    let target_files = get(target)?;
    let source_files = get(source)?;
    let paths: BTreeSet<_> = base_files
        .keys()
        .chain(target_files.keys())
        .chain(source_files.keys())
        .collect();
    let mut files = BTreeMap::new();
    let mut merged = BTreeMap::new();
    let mut conflicts = Vec::new();
    let mut pending = Vec::new();
    let mut hashes = BTreeSet::new();
    let mut changed_source = 0;
    let mut changed_target = 0;
    for path in paths {
        let b = base_files.get(path).and_then(Option::as_deref);
        let t = target_files.get(path).and_then(Option::as_deref);
        let s = source_files.get(path).and_then(Option::as_deref);
        changed_source += usize::from(b != s);
        changed_target += usize::from(b != t);
        match decide(b, t, s) {
            Decision::Take(blob) => add(&mut files, path, blob),
            Decision::Conflict(kind) => {
                conflicts.push(conflict(path, b, t, s, kind));
                add(&mut files, path, t);
            }
            Decision::Content(kind) => {
                pending.push((path, b, t, s, kind));
                hashes.extend([b, t, s].into_iter().flatten().map(str::to_owned));
            }
        }
    }
    if !pending.is_empty() {
        let blobs = storage::blobs(
            &state.pool,
            repo.id,
            &hashes.into_iter().collect::<Vec<_>>(),
        )
        .await?;
        let mut content = HashMap::new();
        for (hash, blob) in blobs {
            let path = storage_path(
                &state.config.fullrepo.storage.local.base_path,
                &blob.storage_path,
            )?;
            if let Ok(bytes) = tokio::fs::read(path).await {
                content.insert(hash, bytes);
            }
        }
        for (path, b, t, s, kind) in pending {
            let base_bytes = b.map_or(Some(&[][..]), |hash| content.get(hash).map(Vec::as_slice));
            let target_bytes = t.and_then(|hash| content.get(hash));
            let source_bytes = s.and_then(|hash| content.get(hash));
            let result = match (base_bytes, target_bytes, source_bytes) {
                (Some(base), Some(target), Some(source)) => {
                    let result = line_merge::merge(base, target, source);
                    if result.has_conflict {
                        None
                    } else {
                        result.content
                    }
                }
                _ => None,
            };
            if let Some(result) = result {
                merged.insert(path.clone(), result);
            } else {
                conflicts.push(conflict(path, b, t, s, kind));
                add(&mut files, path, t);
            }
        }
    }
    let prefix = if fast_forward {
        "Fast-forward merge is possible. "
    } else {
        ""
    };
    let outcome = if conflicts.is_empty() {
        "No conflicts detected. Merge can be performed automatically.".to_owned()
    } else {
        format!(
            "Found {} conflict(s) that need manual resolution.",
            conflicts.len()
        )
    };
    let summary = format!(
        "{prefix}Source is {ahead} commits ahead and {behind} commits behind target. {outcome}"
    );
    let noop = conflicts.is_empty()
        && merged.is_empty()
        && files
            == target_files
                .iter()
                .filter_map(|(path, hash)| Some((path.clone(), Some(hash.clone()?))))
                .collect::<Files>();
    Ok(Plan {
        response: json!({"canAutoMerge":conflicts.is_empty(),"canFastForward":fast_forward,"mergeBase":base,
        "commitsAhead":ahead,"commitsBehind":behind,"conflicts":conflicts,"filesChangedInSource":changed_source,
        "filesChangedInTarget":changed_target,"summary":summary}),
        files,
        merged,
        conflicts,
        noop,
    })
}

fn add(files: &mut Files, path: &str, hash: Option<&str>) {
    if let Some(hash) = hash {
        files.insert(path.to_owned(), Some(hash.to_owned()));
    }
}

#[derive(Clone, Copy)]
enum Conflict {
    ModifiedModified,
    DeletedModified,
    ModifiedDeleted,
    AddedAdded,
}

enum Decision<'a> {
    Take(Option<&'a str>),
    Content(Conflict),
    Conflict(Conflict),
}

fn decide<'a>(
    base: Option<&str>,
    target: Option<&'a str>,
    source: Option<&'a str>,
) -> Decision<'a> {
    if target == source || base == source {
        Decision::Take(target)
    } else if base == target {
        Decision::Take(source)
    } else if base.is_none() {
        Decision::Content(Conflict::AddedAdded)
    } else if target.is_none() {
        Decision::Conflict(Conflict::DeletedModified)
    } else if source.is_none() {
        Decision::Conflict(Conflict::ModifiedDeleted)
    } else {
        Decision::Content(Conflict::ModifiedModified)
    }
}

fn conflict(
    path: &str,
    base: Option<&str>,
    target: Option<&str>,
    source: Option<&str>,
    kind: Conflict,
) -> Value {
    let (tag, text) = match kind {
        Conflict::ModifiedModified => (
            "MODIFIED_MODIFIED",
            "Both branches modified this file differently",
        ),
        Conflict::DeletedModified => (
            "DELETED_MODIFIED",
            "Target branch deleted this file, but source branch modified it",
        ),
        Conflict::ModifiedDeleted => (
            "MODIFIED_DELETED",
            "Target branch modified this file, but source branch deleted it",
        ),
        Conflict::AddedAdded => (
            "ADDED_ADDED",
            "Both branches added this file with different content",
        ),
    };
    json!({"filePath":path,"baseBlob":base,"targetBlob":target,"sourceBlob":source,"conflictType":tag,"description":text})
}

pub async fn snapshot(conn: &mut PgConnection, repo: i64, id: &str) -> Result<Snapshot> {
    crate::browse::load_commit(&mut *conn, repo, id)
        .await?
        .ok_or_else(|| operation(format!("Commit not found: {id}")))
}

impl Plan {
    pub async fn apply(
        mut self,
        state: &AppState,
        conn: &mut PgConnection,
        repo: &Repository,
        commit: Snapshot,
        auto_resolve: bool,
        policy: &PathPolicy,
    ) -> Result<Snapshot> {
        if !self.conflicts.is_empty() && !auto_resolve {
            return Err(ApiError::new(409,"merge_conflict",format!(
                "Merge has {} conflict(s). Please resolve conflicts manually or use autoResolve=true",self.conflicts.len()))
                .with_extra(json!({"conflicts":self.conflicts})));
        }
        let blobs: Vec<_> = self
            .merged
            .into_iter()
            .map(|(path, bytes)| {
                let hash = ObjectId::hash_bytes(&bytes);
                self.files.insert(path, Some(hash.to_hex()));
                (hash, bytes)
            })
            .collect();
        if policy.restricted() {
            let parent = commit
                .parent
                .as_deref()
                .ok_or_else(|| ApiError::internal("merge has no parent"))?;
            let before = snapshot(conn, repo.id, parent).await?;
            policy.check(changed_paths(&before.files, &self.files))?;
        }
        for (hash, bytes) in blobs {
            save_blob(state, conn, repo, &hash, bytes).await?;
        }
        let commit = Snapshot {
            files: self.files,
            ..commit
        };
        let branch = commit.branch.as_deref().unwrap_or(&repo.default_branch);
        commits::save(conn, repo.id, branch, std::slice::from_ref(&commit)).await?;
        commits::set_head(conn, repo.id, branch, Some(&commit.id)).await?;
        Ok(commit)
    }
}

/// Replay the first-parent chain of `source` (commits not yet in `target`) onto `target`, one
/// three-way cherry-pick per commit. Every write happens on `conn` (the caller's transaction), so
/// a conflict anywhere leaves the repository untouched once the error propagates. Returns the
/// number of commits that were created.
#[allow(clippy::too_many_arguments)]
pub async fn rebase(
    state: &AppState,
    conn: &mut PgConnection,
    repo: &Repository,
    graph: &Graph,
    branch: &str,
    target: &str,
    source: &str,
    auto_resolve: bool,
    policy: &PathPolicy,
) -> Result<usize> {
    let stop = graph.ancestors([target]);
    let mut chain = graph.first_parent_chain(source, &stop);
    chain.reverse();
    let mut tip = target.to_owned();
    let mut created = 0;
    for id in chain {
        let original = snapshot(conn, repo.id, &id).await?;
        let plan = plan(
            state,
            conn,
            repo,
            original.parent.as_deref(),
            &tip,
            &id,
            (0, 0, false),
        )
        .await?;
        if plan.noop {
            continue;
        }
        if !plan.conflicts.is_empty() && !auto_resolve {
            return Err(ApiError::new(
                409,
                "merge_conflict",
                format!(
                    "Rebase has {} conflict(s) while replaying commit {id}. Please resolve conflicts manually or use autoResolve=true",
                    plan.conflicts.len()
                ),
            )
            .with_extra(json!({"conflicts":plan.conflicts,"conflictingCommit":id})));
        }
        let commit = Snapshot {
            id: uuid::Uuid::new_v4().simple().to_string(),
            parent: Some(tip.clone()),
            message: original.message,
            timestamp: Some(fullrepo_core::commit::now_timestamp()),
            author_uid: original.author_uid,
            branch: Some(branch.to_owned()),
            ..Snapshot::default()
        };
        tip = plan
            .apply(state, conn, repo, commit, auto_resolve, policy)
            .await?
            .id;
        created += 1;
    }
    Ok(created)
}
