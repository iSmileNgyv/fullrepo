use crate::{
    auth::User,
    commits::Snapshot,
    error::{ApiError, Params, Result},
    files, merge,
    repositories::{authorized, check_key, Access, Repository},
    storage::{self, storage_path},
    v1::{load_commit, load_commit_or_tag, valid_ref},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    routing::get,
    Json, Router,
};
use fullrepo_core::line_merge::{line_changes, LineChange};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    fmt::Write,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/compare", get(compare_query))
        .route("/api/repositories/{key}/compare/", get(compare_query))
        .route("/api/repositories/{key}/compare/{*spec}", get(compare_path))
        .route(
            "/api/repositories/{key}/commits/{id}/diff",
            get(commit_diff),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Options {
    base: Option<String>,
    head: Option<String>,
    #[serde(default)]
    patch: bool,
    #[serde(default)]
    ignore_whitespace: bool,
}

async fn compare_query(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let base = query
        .base
        .as_deref()
        .ok_or_else(|| ApiError::missing_query("base"))?;
    let head = query
        .head
        .as_deref()
        .ok_or_else(|| ApiError::missing_query("head"))?;
    compare(&state, &repo, base, head, &query).await
}

async fn compare_path(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, spec)): Path<(String, String)>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut candidates = Vec::new();
    for (index, _) in spec.char_indices() {
        let (base, right) = spec.split_at(index);
        if let Some(head) = right.strip_prefix("...") {
            if valid_ref(base).is_ok() && valid_ref(head).is_ok() {
                candidates.push((base, head));
            }
        }
    }
    let (base, head) = match candidates.as_slice() {
        [] => {
            return Err(ApiError::bad(format!(
                "Invalid compare spec '{spec}': expected <base>...<head>"
            )))
        }
        [candidate] => *candidate,
        _ => {
            let mut existing = Vec::new();
            for (base, head) in candidates {
                if files::ref_exists(&state.pool, repo.id, base).await?
                    && files::ref_exists(&state.pool, repo.id, head).await?
                {
                    existing.push((base, head));
                }
            }
            if let [candidate] = existing.as_slice() {
                *candidate
            } else {
                return Err(ApiError::bad(format!(
                    "Ambiguous compare spec '{spec}': use /compare?base=…&head=… instead"
                )));
            }
        }
    };
    compare(&state, &repo, base, head, &query).await
}

async fn compare(
    state: &AppState,
    repo: &Repository,
    base: &str,
    head: &str,
    query: &Options,
) -> Result<Json<Value>> {
    let base = files::resolve(&state.pool, repo.id, base).await?;
    let head = files::resolve(&state.pool, repo.id, head).await?;
    let b = load_commit(&state.pool, repo.id, &base)
        .await?
        .ok_or_else(|| merge::operation(format!("Base commit not found: {base}")))?;
    let h = load_commit(&state.pool, repo.id, &head)
        .await?
        .ok_or_else(|| merge::operation(format!("Head commit not found: {head}")))?;
    render(state, repo, Some(b), h, query).await
}

async fn commit_diff(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Params(query): Params<Options>,
) -> Result<Json<Value>> {
    check_key(&key)?;
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let head = load_commit_or_tag(&state.pool, repo.id, &id).await?;
    if let Some(parent) = &head.parent {
        return compare(&state, &repo, parent, &head.id, &query).await;
    }
    render(&state, &repo, None, head, &query).await
}

async fn render(
    state: &AppState,
    repo: &Repository,
    base: Option<Snapshot>,
    head: Snapshot,
    query: &Options,
) -> Result<Json<Value>> {
    let empty = Default::default();
    let base_files = base.as_ref().map_or(&empty, |snap| &snap.files);
    let paths: BTreeSet<_> = base_files.keys().chain(head.files.keys()).collect();
    let changed: Vec<_> = paths
        .into_iter()
        .filter_map(|path| {
            let old = base_files.get(path).and_then(Option::as_deref);
            let new = head.files.get(path).and_then(Option::as_deref);
            (old != new).then_some((path, old, new))
        })
        .collect();
    let hashes: HashSet<_> = changed
        .iter()
        .filter(|(_, old, new)| query.patch || old.is_none() || new.is_none())
        .flat_map(|(_, old, new)| [*old, *new])
        .flatten()
        .map(str::to_owned)
        .collect();
    let hashes: Vec<_> = hashes.into_iter().collect();
    let blobs = storage::blobs(&state.pool, repo.id, &hashes).await?;
    let mut entries = Vec::with_capacity(changed.len());
    let mut files_added = 0;
    let mut files_modified = 0;
    let mut files_deleted = 0;
    let mut lines_added = 0;
    let mut lines_deleted = 0;

    for (path, old, new) in changed {
        let kind = match (old, new) {
            (None, _) => {
                files_added += 1;
                "ADDED"
            }
            (_, None) => {
                files_deleted += 1;
                "DELETED"
            }
            _ => {
                files_modified += 1;
                "MODIFIED"
            }
        };
        let old_blob = old.and_then(|hash| blobs.get(hash));
        let new_blob = new.and_then(|hash| blobs.get(hash));
        let mut binary = false;
        let mut counts = None;
        let mut patch = None;
        if query.patch {
            binary = ![old_blob, new_blob]
                .into_iter()
                .flatten()
                .all(|blob| text(path, blob.content_type.as_deref()))
                || old_blob.is_none() && new_blob.is_none();
            if !binary {
                let (old_data, new_data) =
                    tokio::join!(load(state, old_blob), load(state, new_blob));
                if let (Ok(old_data), Ok(new_data)) = (old_data, new_data) {
                    let ignore = query.ignore_whitespace;
                    let result = tokio::task::spawn_blocking(move || {
                        render_patch(&old_data, &new_data, ignore)
                    })
                    .await
                    .map_err(ApiError::internal)?;
                    counts = Some((result.1, result.2));
                    patch = Some(result.0);
                } else {
                    binary = true;
                }
            }
        } else if kind != "MODIFIED" {
            let blob = old_blob.or(new_blob);
            match blob.filter(|blob| text(path, blob.content_type.as_deref())) {
                Some(blob) => match load(state, Some(blob)).await {
                    Ok(data) => {
                        let lines = data.split_inclusive(|&byte| byte == b'\n').count();
                        counts = Some(if kind == "ADDED" {
                            (lines, 0)
                        } else {
                            (0, lines)
                        });
                    }
                    Err(_) => binary = true,
                },
                None => binary = true,
            }
        }
        let (added, deleted) = counts.unwrap_or_default();
        lines_added += added;
        lines_deleted += deleted;
        entries.push(json!({"changeType":kind,"oldPath":old.map(|_|path),"newPath":new.map(|_|path),
            "oldBlobHash":old,"newBlobHash":new,"linesAdded":counts.map(|_|added),"linesDeleted":counts.map(|_|deleted),
            "totalChanges":counts.map(|_|added+deleted),"patch":patch,"binary":binary}));
    }
    let stats = json!({"filesChanged":entries.len(),"filesAdded":files_added,"filesModified":files_modified,"filesDeleted":files_deleted,
        "totalLinesAdded":lines_added,"totalLinesDeleted":lines_deleted,"totalChanges":lines_added+lines_deleted});
    Ok(Json(
        json!({"baseCommitId":base.as_ref().map(|base| &base.id),"headCommitId":head.id,
        "baseCommitMessage":base.as_ref().map_or(Some("(empty)"),|base| base.message.as_deref()),
        "headCommitMessage":head.message,"files":entries,"stats":stats,"identical":base.is_some()&&entries.is_empty()}),
    ))
}

fn text(path: &str, mime: Option<&str>) -> bool {
    if let Some(mime) = mime {
        if mime.starts_with("text/")
            || ["json", "xml", "javascript", "java", "python"]
                .iter()
                .any(|fragment| mime.contains(fragment))
        {
            return true;
        }
    }
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "txt"
                | "md"
                | "java"
                | "php"
                | "kt"
                | "js"
                | "ts"
                | "tsx"
                | "jsx"
                | "css"
                | "scss"
                | "html"
                | "xml"
                | "json"
                | "yaml"
                | "yml"
                | "properties"
                | "gradle"
                | "sql"
                | "sh"
                | "bat"
                | "gitignore"
        )
    })
}

async fn load(state: &AppState, blob: Option<&storage::Blob>) -> Result<Vec<u8>> {
    let Some(blob) = blob else {
        return Ok(Vec::new());
    };
    let path = storage_path(
        &state.config.fullrepo.storage.local.base_path,
        &blob.storage_path,
    )?;
    Ok(tokio::fs::read(path).await?)
}

fn render_patch(old: &[u8], new: &[u8], ignore: bool) -> (String, usize, usize) {
    let old = String::from_utf8_lossy(old)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let new = String::from_utf8_lossy(new)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut old_lines = old.lines();
    let mut new_lines = new.lines();
    let normalize = |lines: std::str::Lines<'_>| {
        lines
            .map(|line| {
                let line = line.trim_end_matches([' ', '\t']);
                if ignore {
                    line.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
    };
    let old_keys = normalize(old_lines.clone());
    let new_keys = normalize(new_lines.clone());
    let old_keys: Vec<_> = old_keys.iter().map(String::as_str).collect();
    let new_keys: Vec<_> = new_keys.iter().map(String::as_str).collect();
    let mut patch = String::new();
    let mut added = 0;
    let mut deleted = 0;
    for op in line_changes(&old_keys, &new_keys) {
        let (prefix, line) = match op {
            LineChange::Equal => {
                old_lines.next();
                (' ', new_lines.next())
            }
            LineChange::Insert => {
                added += 1;
                ('+', new_lines.next())
            }
            LineChange::Delete => {
                deleted += 1;
                ('-', old_lines.next())
            }
        };
        if let Some(line) = line {
            let _ = writeln!(patch, "{prefix}{line}");
        }
    }
    (patch, added, deleted)
}
