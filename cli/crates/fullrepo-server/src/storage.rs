use crate::{
    auth::{now, User},
    error::{ApiError, Input, Result},
    repositories::{authorized, lock, Access},
    sync::Hashes,
    AppState,
};
use axum::{
    body::{Body, Bytes},
    extract::{Extension, Path, State},
    http::header::CONTENT_TYPE,
    response::{IntoResponse, Response},
    Json,
};
use fullrepo_core::ObjectId;
use fullrepo_remote::pack::{PackError, PackReader, PackWriter, CONTENT_TYPE as PACK_TYPE};
use futures_util::TryStreamExt;
use serde_json::{json, Value};
use sqlx::{Postgres, QueryBuilder};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Write},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::io::{StreamReader, SyncIoBridge};

#[derive(Default)]
pub struct Uploads(Mutex<HashMap<i64, u32>>);

struct Slot {
    owner: Arc<Uploads>,
    user: i64,
}

impl Uploads {
    fn begin(self: &Arc<Self>, user: i64, limit: u32) -> Result<Slot> {
        let mut users = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let count = users.entry(user).or_default();
        if *count >= limit {
            return Err(ApiError::new(
                429,
                "too_many_concurrent_uploads",
                if limit == 8 {
                    "At most eight uploads per user may run concurrently".into()
                } else {
                    format!("At most {limit} uploads per user may run concurrently")
                },
            ));
        }
        *count += 1;
        Ok(Slot {
            owner: self.clone(),
            user,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut users = self
            .owner
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(count) = users.get_mut(&self.user) {
            *count -= 1;
            if *count == 0 {
                users.remove(&self.user);
            }
        }
    }
}

#[derive(Clone)]
struct Staged {
    hash: String,
    path: PathBuf,
    len: i64,
}

pub fn storage_path(base: &FsPath, relative: &str) -> Result<PathBuf> {
    let path = FsPath::new(relative);
    if path
        .components()
        .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(ApiError::internal("Invalid blob storage path"));
    }
    Ok(base.join(path))
}

pub fn relative(key: &str, hash: &ObjectId) -> String {
    let hash = hash.to_hex();
    format!("{key}/{}/{}", &hash[..2], &hash[2..])
}

fn corrupt(error: PackError) -> ApiError {
    let reason = match &error {
        PackError::BadMagic => "bad_magic",
        PackError::Truncated | PackError::CountMismatch { .. } => "truncated",
        PackError::TrailingData => "trailing_bytes",
        PackError::HashMismatch { .. } => "hash_mismatch",
        PackError::ObjectTooLarge { .. } => "object_too_large",
        PackError::Io(io) if io.to_string().to_ascii_lowercase().contains("incomplete") => {
            "truncated"
        }
        _ => "bad_compression",
    };
    ApiError::new(422, "corrupt_pack", error.to_string()).with_extra(json!({"reason":reason}))
}

fn stage(base: &FsPath, source: impl io::Read) -> Result<(TempDir, Vec<Staged>, u32)> {
    let dir = base.join(".staging");
    fs::create_dir_all(&dir)?;
    let staging = tempfile::Builder::new().prefix("upload-").tempdir_in(dir)?;
    let mut pack = PackReader::new(source).map_err(corrupt)?;
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    loop {
        let Some(mut entry) = pack.next_entry().map_err(corrupt)? else {
            break;
        };
        let hash = entry.id().to_hex();
        if seen.insert(hash.clone()) {
            let path = staging.path().join(&hash);
            let mut output = File::create(&path)?;
            let len = entry.len() as i64;
            let copy = io::copy(&mut entry, &mut output);
            if let Some(error) = pack.take_failure() {
                return Err(corrupt(error));
            }
            copy?;
            entries.push(Staged { hash, path, len });
        } else {
            entry.verify_to_end().map_err(corrupt)?;
        }
    }
    Ok((staging, entries, pack.count()))
}

pub async fn upload(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    body: Body,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let slot = state.uploads.begin(
        user.user_id,
        state.config.fullrepo.rate_limits.concurrent_uploads,
    )?;
    let base = state.config.fullrepo.storage.local.base_path.clone();
    let stream = body.into_data_stream().map_err(io::Error::other);
    let reader = SyncIoBridge::new(StreamReader::new(stream));
    let (staging, entries, count, slot) = tokio::task::spawn_blocking(move || {
        let result = stage(&base, reader);
        result.map(|(staging, entries, count)| (staging, entries, count, slot))
    })
    .await
    .map_err(ApiError::internal)??;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let hashes: Vec<_> = entries.iter().map(|entry| entry.hash.clone()).collect();
    let existing = crate::sync::present(&mut tx, repo.id, &hashes, false).await?;
    let base = state.config.fullrepo.storage.local.base_path.clone();
    let stored = tokio::task::spawn_blocking(move || {
        let mut published = Vec::new();
        let mut files = Vec::new();
        let mut prepared = HashSet::new();
        for entry in entries
            .into_iter()
            .filter(|entry| !existing.contains(&entry.hash))
        {
            let hash = entry.hash.parse::<ObjectId>().map_err(ApiError::internal)?;
            let relative = relative(&key, &hash);
            let target = storage_path(&base, &relative)?;
            let folder = target
                .parent()
                .ok_or_else(|| ApiError::internal("blob directory missing"))?;
            if prepared.insert(folder.to_owned()) {
                fs::create_dir_all(folder)?;
            }
            fs::rename(&entry.path, &target)?;
            files.push(target);
            published.push((entry, relative));
        }
        persist_pack(&base, &files)?;
        drop(staging);
        Ok::<_, ApiError>(published)
    })
    .await
    .map_err(ApiError::internal)??;
    let instant = now();
    for chunk in stored.chunks(1000) {
        let mut query = QueryBuilder::<Postgres>::new(
            "INSERT INTO fullrepo_blobs
            (repository_id,hash,storage_type,storage_path,content_type,content_size,created_at) ",
        );
        query.push_values(chunk, |mut row, (entry, relative)| {
            row.push_bind(repo.id)
                .push_bind(&entry.hash)
                .push_bind("LOCAL")
                .push_bind(relative)
                .push_bind("application/octet-stream")
                .push_bind(entry.len)
                .push_bind(instant);
        });
        query.build().execute(&mut *tx).await?;
    }
    if !hashes.is_empty() {
        sqlx::query("UPDATE fullrepo_blobs SET last_uploaded_at=$3 WHERE repository_id=$1 AND hash=ANY($2) AND created_at<>$3")
            .bind(repo.id).bind(&hashes).bind(instant).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    drop(slot);
    Ok(Json(
        json!({"stored":stored.len(),"alreadyPresent":count as usize-stored.len()}),
    ))
}

pub fn persist_pack(base: &FsPath, files: &[PathBuf]) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let directory = files[0].parent().unwrap_or(base);
    if volume_sync(directory)? {
        return Ok(());
    }
    let mut folders = HashSet::from([base]);
    for file in files {
        sync_inode(file)?;
        if let Some(folder) = file.parent() {
            folders.insert(folder);
            if let Some(folder) = folder.parent() {
                folders.insert(folder);
            }
        }
    }
    let mut folders: Vec<_> = folders.into_iter().collect();
    folders.sort_unstable_by_key(|folder| std::cmp::Reverse(folder.components().count()));
    for folder in folders {
        sync_inode(folder)?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let file = File::open(&files[0])?;
        // The file descriptor stays open throughout the hardware flush.
        let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) };
        if result == -1 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Unsupported {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn sync_inode(path: &FsPath) -> io::Result<()> {
    let file = File::open(path)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        // std's sync_all performs a hardware-cache flush on macOS. Issue plain fsync
        // for each inode and use F_FULLFSYNC once, after all files and directories.
        if unsafe { libc::fsync(file.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    file.sync_all()
}

fn volume_sync(base: &FsPath) -> io::Result<bool> {
    #[cfg(target_os = "linux")]
    let status = {
        use std::os::fd::AsRawFd;
        let fd = File::open(base)?;
        // syncfs only reads the open descriptor.
        if unsafe { libc::syncfs(fd.as_raw_fd()) } == 0 {
            0
        } else {
            io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO)
        }
    };
    #[cfg(target_os = "macos")]
    let status = {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        extern "C" {
            fn sync_volume_np(path: *const libc::c_char, flags: libc::c_int) -> libc::c_int;
        }
        let path = CString::new(base.as_os_str().as_bytes())?;
        // The system call receives a valid NUL-terminated path for the duration of the call.
        unsafe { sync_volume_np(path.as_ptr(), 3) }
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let status = {
        let _ = base;
        libc::ENOSYS
    };
    match status {
        0 => Ok(true),
        libc::EPERM | libc::EACCES | libc::ENOSYS | libc::ENOTSUP => Ok(false),
        #[cfg(target_os = "macos")]
        libc::EOPNOTSUPP => Ok(false),
        _ => Err(io::Error::from_raw_os_error(status)),
    }
}

#[derive(sqlx::FromRow)]
pub struct Blob {
    pub hash: String,
    pub storage_path: String,
    pub content_type: Option<String>,
}

pub async fn blobs(
    pool: &sqlx::PgPool,
    repo: i64,
    hashes: &[String],
) -> Result<HashMap<String, Blob>> {
    let found: Vec<Blob> = sqlx::query_as("SELECT hash,storage_path,content_type FROM fullrepo_blobs WHERE repository_id=$1 AND hash=ANY($2)")
        .bind(repo).bind(hashes).fetch_all(pool).await?;
    Ok(found
        .into_iter()
        .map(|row| (row.hash.clone(), row))
        .collect())
}

async fn download_files(
    state: &AppState,
    repo: i64,
    hashes: Vec<String>,
) -> Result<Vec<(ObjectId, PathBuf, u64)>> {
    let found = blobs(&state.pool, repo, &hashes).await?;
    let mut missing = Vec::new();
    let mut lost = Vec::new();
    let mut files = Vec::new();
    for hash in hashes {
        if let Some(blob) = found.get(&hash) {
            let path = storage_path(
                &state.config.fullrepo.storage.local.base_path,
                &blob.storage_path,
            )?;
            match tokio::fs::metadata(&path).await {
                Ok(stat) if stat.is_file() => files.push((
                    hash.parse::<ObjectId>().map_err(ApiError::internal)?,
                    path,
                    stat.len(),
                )),
                _ => lost.push(hash),
            }
        } else {
            missing.push(hash);
        }
    }
    if !missing.is_empty() {
        return Err(ApiError::new(
            404,
            "object_not_found",
            format!("{} object(s) not found", missing.len()),
        )
        .with_extra(json!({"missing":missing})));
    }
    if !lost.is_empty() {
        return Err(ApiError::new(
            500,
            "storage_error",
            "Blob content missing from server storage",
        )
        .with_extra(json!({"missing":lost})));
    }
    Ok(files)
}

pub async fn download(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Hashes>,
) -> Result<Response> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let files = download_files(&state, repo.id, input.validate()?).await?;
    let (sender, receiver) = mpsc::channel(4);
    tokio::task::spawn_blocking(move || {
        if let Err(error) = encode_files(sender.clone(), files) {
            let _ = sender.blocking_send(Err(io::Error::other(error.to_string())));
        }
    });
    let stream = futures_util::stream::unfold(receiver, |mut rx| async {
        rx.recv().await.map(|item| (item, rx))
    });
    Ok(([(CONTENT_TYPE, PACK_TYPE)], Body::from_stream(stream)).into_response())
}

struct BodyWriter(mpsc::Sender<io::Result<Bytes>>);

impl Write for BodyWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(data)))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "pack download closed"))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_files(
    sender: mpsc::Sender<io::Result<Bytes>>,
    files: Vec<(ObjectId, PathBuf, u64)>,
) -> std::result::Result<(), PackError> {
    let mut pack = PackWriter::new(BodyWriter(sender), files.len() as u32)?;
    for (id, path, len) in files {
        pack.add(&id, len, &mut File::open(path)?)?;
    }
    pack.finish()?;
    Ok(())
}
