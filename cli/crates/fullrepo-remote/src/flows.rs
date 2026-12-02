//! Client flows (§6.3): fetch, push, clone download, release snapshot fetch.
//!
//! The flows are generic over [`LocalObjects`], the small interface they need from the
//! local repository (implemented for `fullrepo_core::Repository` in [`crate::core_repo`];
//! tests also use an in-memory fake).
//!
//! Ordering guarantees (crash/interrupt safety):
//! 1. blobs are stored first (each one verified before it becomes visible),
//! 2. then commits, in topological order (ancestors first), only once every blob they
//!    reference has been stored,
//! 3. then refs.
//!
//! So at every instant a stored commit has all of its blobs and ancestors, and no ref ever
//! points at an incomplete commit, whatever point a fetch is interrupted at.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::client::{BodyReader, RemoteClient};
use crate::commit::{commit_id, validate_commit, RemoteCommit};
use crate::error::{LocalError, RemoteError};
use crate::id::{CommitId, ObjectId};
use crate::pack::{PackReader, PackWriter};
use crate::protocol::{PushRequest, RefsResponse, ReleaseInfo};
use crate::remote_config::RemoteConfig;

/// Blob ids per `objects/download` request.
pub const DOWNLOAD_CHUNK: usize = 2_000;
/// Concurrent download requests.
pub const DOWNLOAD_PARALLELISM: usize = 4;
/// Max uncompressed bytes per upload pack (a single larger object travels alone).
pub const UPLOAD_CHUNK_BYTES: u64 = 64 * 1024 * 1024;
/// Bound manifest and staging overhead for packs with many small files.
pub const UPLOAD_CHUNK_OBJECTS: usize = 10_000;
/// Spooled upload packs stay in memory up to this size, then go to a temp file.
const SPOOL_IN_MEMORY: usize = 8 * 1024 * 1024;

/// What the flows need from the local repository. All methods take `&self` (downloads
/// store blobs from several threads), so implementations use interior mutability / the
/// filesystem.
pub trait LocalObjects: Sync {
    fn has_blob(&self, id: &ObjectId) -> Result<bool, LocalError>;

    /// Store a blob read from `data` (`len` bytes). Implementations MUST read `data` until
    /// it returns `Ok(0)` (pack entries only report EOF after verifying the content hash,
    /// and fail with an error otherwise), SHOULD hash while writing themselves, and must
    /// make the blob visible only atomically after success (temp file + rename) — on any
    /// error nothing may be stored.
    fn store_blob_verified(
        &self,
        id: &ObjectId,
        len: u64,
        data: &mut dyn Read,
    ) -> Result<(), LocalError>;

    /// Open a blob for upload: `(len, reader)`. The content is re-hashed while packing.
    fn read_blob(&self, id: &ObjectId) -> Result<(u64, Box<dyn Read + '_>), LocalError>;

    /// Size of a blob (default: via `read_blob`).
    fn blob_len(&self, id: &ObjectId) -> Result<u64, LocalError> {
        Ok(self.read_blob(id)?.0)
    }

    fn has_commit(&self, id: &CommitId) -> Result<bool, LocalError>;

    fn read_commit(&self, id: &CommitId) -> Result<Option<RemoteCommit>, LocalError>;

    /// Store a commit (verbatim; never recompute its id). Called only after all of its
    /// blobs and parents are present locally.
    fn store_commit(&self, commit: &RemoteCommit) -> Result<(), LocalError>;

    /// Tips of all local branches and remote-tracking refs (sent as `haves`).
    fn ref_tips(&self) -> Result<Vec<CommitId>, LocalError>;

    /// Current `refs/remotes/origin/<branch>`, if any.
    fn remote_tracking_ref(&self, branch: &str) -> Result<Option<CommitId>, LocalError>;

    /// Atomically write `refs/remotes/origin/<branch>` (temp + rename). `branch` has been
    /// validated with [`validate_branch_name`].
    fn update_remote_tracking_ref(&self, branch: &str, tip: &CommitId) -> Result<(), LocalError>;

    /// Ids of all ancestors of `tip` (inclusive, both parents) not reachable from any of
    /// `exclude` (unknown exclude ids are ignored). Any order. The default walks
    /// `read_commit`; implementations may override with something faster.
    fn ancestors_not_reachable_from(
        &self,
        tip: &CommitId,
        exclude: &[CommitId],
    ) -> Result<Vec<CommitId>, LocalError> {
        let mut excluded: HashSet<CommitId> = HashSet::new();
        let mut queue: VecDeque<CommitId> = exclude.iter().cloned().collect();
        while let Some(id) = queue.pop_front() {
            if !excluded.insert(id.clone()) {
                continue;
            }
            if let Some(c) = self.read_commit(&id)? {
                queue.extend(
                    parent_ids(&c)?
                        .into_iter()
                        .filter(|p| !excluded.contains(p)),
                );
            }
        }
        let mut out = Vec::new();
        let mut seen: HashSet<CommitId> = HashSet::new();
        let mut queue = VecDeque::from([tip.clone()]);
        while let Some(id) = queue.pop_front() {
            if excluded.contains(&id) || !seen.insert(id.clone()) {
                continue;
            }
            let c = self
                .read_commit(&id)?
                .ok_or_else(|| format!("commit {id} is missing from the local repository"))?;
            queue.extend(parent_ids(&c)?);
            out.push(id);
        }
        Ok(out)
    }

    /// Whether `ancestor` is `descendant` or one of its ancestors (both parents).
    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, LocalError> {
        let mut seen: HashSet<CommitId> = HashSet::new();
        let mut queue = VecDeque::from([descendant.clone()]);
        while let Some(id) = queue.pop_front() {
            if &id == ancestor {
                return Ok(true);
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(c) = self.read_commit(&id)? {
                queue.extend(parent_ids(&c)?);
            }
        }
        Ok(false)
    }
}

/// Parent ids of a commit as [`CommitId`]s.
pub fn parent_ids(c: &RemoteCommit) -> Result<Vec<CommitId>, LocalError> {
    c.parents()
        .map(|p| CommitId::new(p).map_err(|e| -> LocalError { Box::new(e) }))
        .collect()
}

/// Progress events (for CLI output). Must be cheap; may be called from worker threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    CommitsReceived(usize),
    BlobsToDownload(usize),
    BlobDownloaded { done: u64, total: u64 },
    BlobsToUpload(usize),
    BlobsUploaded { done: u64, total: u64 },
    CommitsToPush(usize),
}

pub type ProgressFn<'a> = Option<&'a (dyn Fn(Progress) + Sync)>;

fn report(p: ProgressFn<'_>, ev: Progress) {
    if let Some(f) = p {
        f(ev);
    }
}

/// Branch name rules (§3), shared with `fullrepo-core`. Applied to names received from the
/// server before they become ref files.
pub fn validate_branch_name(name: &str) -> Result<(), RemoteError> {
    fullrepo_core::paths::validate_branch_name(name).map_err(|e| RemoteError::Usage(e.to_string()))
}

/// Topologically sort `commits` (ancestors first; only edges inside the set count). Ties
/// are broken by timestamp then id, so the order is deterministic.
pub fn topo_sort(commits: &[RemoteCommit]) -> Result<Vec<RemoteCommit>, RemoteError> {
    let index: HashMap<&str, usize> = commits
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.as_str(), i))
        .collect();
    let mut indeg = vec![0usize; commits.len()];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); commits.len()];
    for (i, c) in commits.iter().enumerate() {
        let parents: BTreeSet<&str> = c.parents().collect();
        for p in parents {
            if let Some(&pi) = index.get(p) {
                indeg[i] += 1;
                children[pi].push(i);
            }
        }
    }
    let key = |i: usize| Reverse((commits[i].timestamp.clone(), commits[i].id.clone(), i));
    let mut ready: BinaryHeap<_> = (0..commits.len())
        .filter(|&i| indeg[i] == 0)
        .map(key)
        .collect();
    let mut out = Vec::with_capacity(commits.len());
    while let Some(Reverse((_, _, i))) = ready.pop() {
        out.push(commits[i].clone());
        for &ch in &children[i] {
            indeg[ch] -= 1;
            if indeg[ch] == 0 {
                ready.push(key(ch));
            }
        }
    }
    if out.len() != commits.len() {
        return Err(RemoteError::Protocol(
            "commit graph contains a cycle".into(),
        ));
    }
    Ok(out)
}

fn local<T>(r: Result<T, LocalError>) -> Result<T, RemoteError> {
    r.map_err(RemoteError::Local)
}

// ---------------------------------------------------------------------------------------
// Downloading history
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadStats {
    pub commits_stored: usize,
    pub blobs_downloaded: usize,
}

/// Download everything reachable from `wants` that is not local yet: commits via
/// `commits/fetch` (with all local tips as `haves`), their missing blobs via
/// `objects/download`, then store commits ancestors-first. Does not touch refs.
///
/// A `truncated` answer (DESIGN "Decisions (server)" §4) is handled by storing the batch
/// (it is closed under ancestry) and asking again with the batch tips added to `haves`.
pub fn download_history<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    wants: &[CommitId],
    progress: ProgressFn<'_>,
) -> Result<DownloadStats, RemoteError> {
    let mut stats = DownloadStats::default();
    let mut haves: Vec<CommitId> = Vec::new();
    for t in local(local_repo.ref_tips())? {
        if !haves.contains(&t) && local(local_repo.has_commit(&t))? {
            haves.push(t);
        }
    }
    loop {
        let mut want: Vec<CommitId> = Vec::new();
        for w in wants {
            if !local(local_repo.has_commit(w))? && !want.contains(w) {
                want.push(w.clone());
            }
        }
        if want.is_empty() {
            return Ok(stats);
        }
        let page = client.commits_fetch(&want, &haves, None)?;
        report(progress, Progress::CommitsReceived(page.commits.len()));
        let (batch_stats, tips) = store_commit_batch(client, local_repo, page.commits, progress)?;
        stats.commits_stored += batch_stats.commits_stored;
        stats.blobs_downloaded += batch_stats.blobs_downloaded;
        if !page.truncated {
            for w in &want {
                if !local(local_repo.has_commit(w))? {
                    return Err(RemoteError::Protocol(format!(
                        "commits/fetch did not return wanted commit {w}"
                    )));
                }
            }
            return Ok(stats);
        }
        if batch_stats.commits_stored == 0 {
            return Err(RemoteError::Protocol(
                "commits/fetch answered truncated without new commits".into(),
            ));
        }
        for t in tips {
            if !haves.contains(&t) {
                haves.push(t);
            }
        }
    }
}

/// Validate one `commits/fetch` answer, download its missing blobs, store its commits
/// ancestors-first. Returns the stats and the tips of the stored batch.
fn store_commit_batch<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    received: Vec<RemoteCommit>,
    progress: ProgressFn<'_>,
) -> Result<(DownloadStats, Vec<CommitId>), RemoteError> {
    // Validate and dedupe.
    let mut by_id: BTreeMap<String, RemoteCommit> = BTreeMap::new();
    for c in received {
        validate_commit(&c)?;
        match by_id.get(&c.id) {
            Some(prev) if prev != &c => {
                return Err(RemoteError::Protocol(format!(
                    "server sent two different commits with id {}",
                    c.id
                )))
            }
            Some(_) => {}
            None => {
                by_id.insert(c.id.clone(), c);
            }
        }
    }
    // Drop commits we already have; the rest must form a closed history.
    let mut new_commits = Vec::new();
    for c in by_id.values() {
        if !local(local_repo.has_commit(&commit_id(c)?))? {
            new_commits.push(c.clone());
        }
    }
    let mut is_parent: HashSet<&str> = HashSet::new();
    for c in &new_commits {
        for p in c.parents() {
            is_parent.insert(p);
            if !by_id.contains_key(p)
                && !local(local_repo.has_commit(
                    &CommitId::new(p).map_err(|e| RemoteError::Protocol(e.to_string()))?,
                ))?
            {
                return Err(RemoteError::Protocol(format!(
                    "incomplete history from server: parent {p} of commit {} is missing",
                    c.id
                )));
            }
        }
    }
    let mut tips = Vec::new();
    for c in &new_commits {
        if !is_parent.contains(c.id.as_str()) {
            tips.push(commit_id(c)?);
        }
    }
    let ordered = topo_sort(&new_commits)?;

    let mut needed: BTreeSet<ObjectId> = BTreeSet::new();
    for c in &ordered {
        for b in c.files.values() {
            if !needed.contains(b) && !local(local_repo.has_blob(b))? {
                needed.insert(*b);
            }
        }
    }
    let needed: Vec<ObjectId> = needed.into_iter().collect();
    report(progress, Progress::BlobsToDownload(needed.len()));
    download_blobs(client, local_repo, &needed, progress)?;

    for c in &ordered {
        local(local_repo.store_commit(c))?;
    }
    Ok((
        DownloadStats {
            commits_stored: ordered.len(),
            blobs_downloaded: needed.len(),
        },
        tips,
    ))
}

/// Download `ids` (deduplicated by the caller) in chunks of ≤ 2 000, ≤ 4 in parallel,
/// verifying every object and storing it through `store_blob_verified`.
pub fn download_blobs<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    ids: &[ObjectId],
    progress: ProgressFn<'_>,
) -> Result<(), RemoteError> {
    if ids.is_empty() {
        return Ok(());
    }
    let chunks: Vec<&[ObjectId]> = ids.chunks(DOWNLOAD_CHUNK).collect();
    let next = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);
    let done = AtomicU64::new(0);
    let total = ids.len() as u64;
    let first_error: Mutex<Option<RemoteError>> = Mutex::new(None);
    let workers = DOWNLOAD_PARALLELISM.min(chunks.len());

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                if abort.load(Ordering::SeqCst) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(chunk) = chunks.get(i) else { return };
                let res = client.objects_download(chunk, |pack| {
                    consume_pack(pack, chunk, local_repo, &|| {
                        let d = done.fetch_add(1, Ordering::SeqCst) + 1;
                        report(progress, Progress::BlobDownloaded { done: d, total });
                    })
                });
                if let Err(e) = res {
                    abort.store(true, Ordering::SeqCst);
                    if let Ok(mut slot) = first_error.lock() {
                        slot.get_or_insert(e);
                    }
                    return;
                }
            });
        }
    });
    match first_error.into_inner() {
        Ok(Some(e)) => Err(e),
        Ok(None) => Ok(()),
        Err(_) => Err(RemoteError::Protocol("download worker panicked".into())),
    }
}

fn consume_pack<L: LocalObjects>(
    pack: &mut PackReader<BodyReader>,
    chunk: &[ObjectId],
    local_repo: &L,
    on_stored: &dyn Fn(),
) -> Result<(), RemoteError> {
    if pack.count() as usize != chunk.len() {
        return Err(RemoteError::Protocol(format!(
            "objects/download returned {} objects, {} requested",
            pack.count(),
            chunk.len()
        )));
    }
    let expected: HashSet<&ObjectId> = chunk.iter().collect();
    let mut seen: HashSet<ObjectId> = HashSet::with_capacity(chunk.len());
    loop {
        let step: Result<bool, RemoteError> = (|| {
            let Some(mut entry) = pack.next_entry()? else {
                return Ok(false);
            };
            let id = entry.id();
            if !expected.contains(&id) {
                return Err(RemoteError::Protocol(format!(
                    "objects/download returned unrequested object {id}"
                )));
            }
            if !seen.insert(id) {
                return Err(RemoteError::Protocol(format!(
                    "objects/download returned object {id} twice"
                )));
            }
            let len = entry.len();
            local_repo
                .store_blob_verified(&id, len, &mut entry)
                .map_err(RemoteError::Local)?;
            entry.verify_to_end()?;
            Ok(true)
        })();
        // A pack failure (corruption, truncation, I/O) is the real cause even if it
        // surfaced through the local store's read.
        if let Some(pf) = pack.take_failure() {
            return Err(RemoteError::Pack(pf));
        }
        match step {
            Ok(true) => on_stored(),
            Ok(false) => return Ok(()),
            Err(e) => return Err(e),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefUpdate {
    pub branch: String,
    pub old: Option<CommitId>,
    pub new: CommitId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FetchReport {
    pub default_branch: Option<String>,
    pub updated: Vec<RefUpdate>,
    /// Remote branches ignored because their names are not valid local ref names.
    pub skipped_branches: Vec<String>,
    pub stats: DownloadStats,
}

/// `fetch` (§6.3): `GET refs`, download what is missing, update `refs/remotes/origin/*`.
pub fn fetch<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    progress: ProgressFn<'_>,
) -> Result<FetchReport, RemoteError> {
    let refs = client.refs()?;
    fetch_with_refs(client, local_repo, &refs, progress)
}

/// Like [`fetch`] with an already retrieved `refs` response.
pub fn fetch_with_refs<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    refs: &RefsResponse,
    progress: ProgressFn<'_>,
) -> Result<FetchReport, RemoteError> {
    let mut report_ = FetchReport {
        default_branch: refs.default_branch.clone(),
        ..Default::default()
    };
    let mut branches: Vec<(&String, &CommitId)> = Vec::new();
    for (b, tip) in refs.tips() {
        if validate_branch_name(b).is_ok() {
            branches.push((b, tip));
        } else {
            report_.skipped_branches.push(b.clone());
        }
    }
    let wants: Vec<CommitId> = branches.iter().map(|(_, t)| (*t).clone()).collect();
    report_.stats = download_history(client, local_repo, &wants, progress)?;

    for (b, tip) in branches {
        // Defensive: never point a ref at something we do not have.
        if !local(local_repo.has_commit(tip))? {
            return Err(RemoteError::Protocol(format!(
                "commit {tip} for branch {b} was not received"
            )));
        }
        let old = local(local_repo.remote_tracking_ref(b))?;
        if old.as_ref() != Some(tip) {
            local(local_repo.update_remote_tracking_ref(b, tip))?;
            report_.updated.push(RefUpdate {
                branch: b.clone(),
                old,
                new: tip.clone(),
            });
        }
    }
    Ok(report_)
}

// ---------------------------------------------------------------------------------------
// Push
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushReport {
    pub branch: String,
    pub old_head: Option<CommitId>,
    pub new_head: CommitId,
    pub up_to_date: bool,
    pub commits_sent: usize,
    pub blobs_uploaded: usize,
}

/// `push` (§6.3) of `local_head` to remote `branch`.
pub fn push<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    branch: &str,
    local_head: &CommitId,
    progress: ProgressFn<'_>,
) -> Result<PushReport, RemoteError> {
    validate_branch_name(branch)?;
    if !local(local_repo.has_commit(local_head))? {
        return Err(RemoteError::Usage(format!(
            "commit {local_head} does not exist locally"
        )));
    }
    let refs = client.refs()?;
    let expected = refs.tip(branch).cloned();

    if let Some(e) = &expected {
        if e == local_head {
            local(local_repo.update_remote_tracking_ref(branch, e))?;
            return Ok(PushReport {
                branch: branch.to_string(),
                old_head: Some(e.clone()),
                new_head: e.clone(),
                up_to_date: true,
                commits_sent: 0,
                blobs_uploaded: 0,
            });
        }
        if !local(local_repo.has_commit(e))? || !local(local_repo.is_ancestor(e, local_head))? {
            return Err(RemoteError::NonFastForward {
                current_head: Some(e.clone()),
                local: true,
            });
        }
    }

    // Commits to send: ancestors of HEAD not reachable from the remote tip, confirmed with
    // the server, ancestors first.
    let exclude: Vec<CommitId> = expected.iter().cloned().collect();
    let candidates = local(local_repo.ancestors_not_reachable_from(local_head, &exclude))?;
    let missing = client.commits_missing(&candidates)?;
    let mut commits = Vec::with_capacity(missing.len());
    for id in &missing {
        let c = local(local_repo.read_commit(id))?.ok_or_else(|| {
            RemoteError::local(format!("commit {id} is missing from the local repository"))
        })?;
        validate_commit(&c)?;
        commits.push(c);
    }
    let commits = topo_sort(&commits)?;
    report(progress, Progress::CommitsToPush(commits.len()));

    // Blobs referenced by those commits that the server lacks.
    let blob_set: BTreeSet<ObjectId> = commits
        .iter()
        .flat_map(|c| c.files.values().copied())
        .collect();
    let blob_ids: Vec<ObjectId> = blob_set.into_iter().collect();
    let to_upload = client.objects_missing(&blob_ids)?;
    report(progress, Progress::BlobsToUpload(to_upload.len()));
    upload_blobs(client, local_repo, &to_upload, progress)?;

    let req = PushRequest {
        branch: branch.to_string(),
        expected_head: expected.clone(),
        new_head: local_head.clone(),
        commits,
    };
    let resp = client.push(&req)?;
    if &resp.new_head != local_head {
        return Err(RemoteError::Protocol(format!(
            "push answered newHead {} but {local_head} was pushed",
            resp.new_head
        )));
    }
    local(local_repo.update_remote_tracking_ref(branch, local_head))?;
    Ok(PushReport {
        branch: branch.to_string(),
        old_head: expected,
        new_head: local_head.clone(),
        up_to_date: false,
        commits_sent: req.commits.len(),
        blobs_uploaded: to_upload.len(),
    })
}

/// Upload `ids` in parallel packs of ≤ 64 MiB uncompressed (larger objects travel alone).
pub fn upload_blobs<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    ids: &[ObjectId],
    progress: ProgressFn<'_>,
) -> Result<(), RemoteError> {
    let mut sized = Vec::with_capacity(ids.len());
    for id in ids {
        sized.push((*id, local(local_repo.blob_len(id))?));
    }
    let mut groups: Vec<&[(ObjectId, u64)]> = Vec::new();
    let mut start = 0;
    let mut acc = 0u64;
    for (i, (_, len)) in sized.iter().enumerate() {
        if i > start
            && (acc.saturating_add(*len) > UPLOAD_CHUNK_BYTES || i - start == UPLOAD_CHUNK_OBJECTS)
        {
            groups.push(&sized[start..i]);
            start = i;
            acc = 0;
        }
        acc = acc.saturating_add(*len);
    }
    if start < sized.len() {
        groups.push(&sized[start..]);
    }

    let total = ids.len() as u64;
    let next = AtomicUsize::new(0);
    let failed = AtomicUsize::new(groups.len());
    let done = Mutex::new(0u64);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..client.upload_jobs().min(groups.len()))
            .map(|_| {
                scope.spawn(|| loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= failed.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    let group = groups[index];
                    if let Err(error) = upload_pack(client, local_repo, group) {
                        failed.fetch_min(index, Ordering::AcqRel);
                        return Err((index, error));
                    }
                    let mut done = done.lock().expect("upload progress lock poisoned");
                    *done += group.len() as u64;
                    report(progress, Progress::BlobsUploaded { done: *done, total });
                })
            })
            .collect();
        // Every earlier pack has already been assigned. Wait for in-flight requests and
        // return the earliest failed pack in input order regardless of completion order.
        workers
            .into_iter()
            .filter_map(|worker| worker.join().expect("upload worker panicked").err())
            .min_by_key(|(index, _)| *index)
            .map_or(Ok(()), |(_, error)| Err(error))
    })
}

fn upload_pack<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    group: &[(ObjectId, u64)],
) -> Result<(), RemoteError> {
    let spool = tempfile::SpooledTempFile::new(SPOOL_IN_MEMORY);
    let mut writer = PackWriter::new(spool, group.len() as u32)?;
    for (id, len) in group {
        let (actual_len, mut reader) = local(local_repo.read_blob(id))?;
        if actual_len != *len {
            return Err(RemoteError::local(format!(
                "blob {id} changed size while pushing"
            )));
        }
        writer.add(id, actual_len, &mut reader)?;
    }
    let mut spool = writer.finish()?;
    let size = spool
        .seek(SeekFrom::End(0))
        .map_err(|e| RemoteError::local(format!("pack spool: {e}")))?;
    let response = client.objects_upload(&mut spool, size)?;
    if response.stored.checked_add(response.already_present) != Some(group.len() as u64) {
        return Err(RemoteError::Protocol(format!(
            "objects/upload acknowledged {} + {} objects, {} sent",
            response.stored,
            response.already_present,
            group.len()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Clone
// ---------------------------------------------------------------------------------------

/// Owns a clone destination while the clone is in progress. Dropping it without
/// [`keep`](Self::keep) undoes the clone: removes the directory if the clone created it
/// (including created parents), or empties it again if it existed (it was empty).
#[derive(Debug)]
pub struct CloneDirGuard {
    dir: PathBuf,
    /// Topmost directory created by us, if any.
    created_root: Option<PathBuf>,
    armed: bool,
}

impl CloneDirGuard {
    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// The clone succeeded: keep everything.
    pub fn keep(mut self) {
        self.armed = false;
    }
}

impl Drop for CloneDirGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(root) = &self.created_root {
            let _ = std::fs::remove_dir_all(root);
        } else if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let p = e.path();
                match e.file_type() {
                    Ok(t) if t.is_dir() => {
                        let _ = std::fs::remove_dir_all(&p);
                    }
                    _ => {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
    }
}

/// Refuse a non-empty (or non-directory) destination; create it if absent.
pub fn prepare_clone_dir(dir: &Path) -> Result<CloneDirGuard, RemoteError> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) => {
            if !m.is_dir() {
                return Err(RemoteError::Usage(format!(
                    "destination path '{}' already exists and is not a directory",
                    dir.display()
                )));
            }
            let mut rd = std::fs::read_dir(dir)
                .map_err(|e| RemoteError::local(format!("{}: {e}", dir.display())))?;
            if rd.next().is_some() {
                return Err(RemoteError::Usage(format!(
                    "destination path '{}' already exists and is not an empty directory",
                    dir.display()
                )));
            }
            Ok(CloneDirGuard {
                dir: dir.to_path_buf(),
                created_root: None,
                armed: true,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut top = dir.to_path_buf();
            while let Some(parent) = top.parent() {
                if parent.as_os_str().is_empty() || parent.exists() {
                    break;
                }
                top = parent.to_path_buf();
            }
            std::fs::create_dir_all(dir)
                .map_err(|e| RemoteError::local(format!("cannot create {}: {e}", dir.display())))?;
            Ok(CloneDirGuard {
                dir: dir.to_path_buf(),
                created_root: Some(top),
                armed: true,
            })
        }
        Err(e) => Err(RemoteError::local(format!("{}: {e}", dir.display()))),
    }
}

/// Result of [`clone_repository`]; check out `head` on `default_branch`, then call
/// `guard.keep()`. Dropping the outcome without that removes the clone.
#[derive(Debug)]
pub struct CloneOutcome<L> {
    pub local: L,
    pub default_branch: String,
    /// Tip of the default branch (`None`: empty repository).
    pub head: Option<CommitId>,
    pub fetch: FetchReport,
    pub guard: CloneDirGuard,
}

/// Clone download (§6.3): check/create `dir`, `init(dir, default_branch)` the local
/// repository, write `.fullrepo/remote.json`, fetch everything. Checkout is left to the caller.
pub fn clone_repository<L, I>(
    dir: &Path,
    config: &RemoteConfig,
    client: &RemoteClient,
    init: I,
    progress: ProgressFn<'_>,
) -> Result<CloneOutcome<L>, RemoteError>
where
    L: LocalObjects,
    I: FnOnce(&Path, &str) -> Result<L, LocalError>,
{
    let guard = prepare_clone_dir(dir)?;
    let refs = client.refs()?;
    let default_branch = refs
        .default_branch
        .clone()
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| "main".to_string());
    validate_branch_name(&default_branch)?;
    let local_repo = local(init(dir, &default_branch))?;
    config
        .save(&dir.join(".fullrepo"))
        .map_err(|e| RemoteError::local(e.to_string()))?;
    let fetch = fetch_with_refs(client, &local_repo, &refs, progress)?;
    let head = refs.tip(&default_branch).cloned();
    Ok(CloneOutcome {
        local: local_repo,
        default_branch,
        head,
        fetch,
        guard,
    })
}

// ---------------------------------------------------------------------------------------
// Releases
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ReleaseSnapshot {
    pub release: ReleaseInfo,
    pub commit: CommitId,
    pub stats: DownloadStats,
}

/// Resolve a release (`releases/latest|{version}`) and make its snapshot commit (with
/// its history and blobs) available locally via the sync endpoints. Refs are not touched; the caller checks
/// out `commit` detached.
pub fn fetch_release_snapshot<L: LocalObjects>(
    client: &RemoteClient,
    local_repo: &L,
    version: &str,
    progress: ProgressFn<'_>,
) -> Result<ReleaseSnapshot, RemoteError> {
    let release = client.release(version)?;
    let commit = release.snapshot_commit_id.clone().ok_or_else(|| {
        RemoteError::Protocol(format!("release {version} has no snapshot commit"))
    })?;
    let stats = download_history(client, local_repo, std::slice::from_ref(&commit), progress)?;
    Ok(ReleaseSnapshot {
        release,
        commit,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names() {
        for ok in ["main", "feature/x", "v1.2", "a_b-c"] {
            assert!(validate_branch_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "-x", "/x", "x/", "a..b", "a//b", "x.lock", "a b", "a\\b", "HEAD",
        ] {
            assert!(validate_branch_name(bad).is_err(), "{bad}");
        }
    }

    fn c(id: &str, parent: Option<&str>, merge: Option<&str>, ts: &str) -> RemoteCommit {
        RemoteCommit {
            id: id.to_string(),
            parent: parent.map(str::to_string),
            merge_parent: merge.map(str::to_string),
            message: String::new(),
            timestamp: ts.into(),
            author_uid: None,
            branch: None,
            files: BTreeMap::new(),
        }
    }

    #[test]
    fn topo_sort_ancestors_first_even_with_skewed_clocks() {
        // d merges b and c; c has an *older* timestamp than its parent a.
        let commits = vec![
            c("d", Some("b"), Some("c"), "4"),
            c("c", Some("a"), None, "0"),
            c("b", Some("a"), None, "2"),
            c("a", Some("outside"), None, "1"),
        ];
        let order: Vec<String> = topo_sort(&commits)
            .unwrap()
            .into_iter()
            .map(|c| c.id.to_string())
            .collect();
        assert_eq!(order, ["a", "c", "b", "d"]);
        let cyc = vec![c("x", Some("y"), None, "1"), c("y", Some("x"), None, "1")];
        assert!(topo_sort(&cyc).is_err());
    }
}
