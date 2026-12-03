//! Local operation journal. The JSON entry is the publication marker for its index copy.

use crate::checkout::{check_directory, write_blob_to_worktree};
use crate::commit::{now_timestamp, valid_commit_id_syntax};
use crate::error::{Error, IoContext, Result};
use crate::fsutil::{atomic_write, prune_empty_dirs, read_optional};
use crate::graph::Graph;
use crate::index::Index;
use crate::lock::RepoLock;
use crate::oid::ObjectId;
use crate::paths::{to_fs_path, validate_branch_name, validate_repo_path};
use crate::{Head, Repository};
use serde::{Deserialize, Serialize};
use std::collections::{btree_map, BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const KEEP: usize = 50;

#[derive(Debug, Serialize, Deserialize)]
pub struct RefChange {
    pub name: String,
    // An empty string represents an existing unborn branch.
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: u64,
    pub kind: String,
    pub time: String,
    pub args: String,
    pub head_before: String,
    pub head_after: String,
    pub refs: Vec<RefChange>,
    pub index_before: String,
    before_tip: Option<String>,
    after_tip: Option<String>,
    index_was_missing: bool,
    index_after_hash: ObjectId,
    worktree: BTreeMap<String, FileChange>,
    merge: Option<MetadataChange>,
    stash: Option<MetadataChange>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FileChange {
    before: Content,
    after: Content,
}

impl Entry {
    pub fn tip_before(&self) -> Option<&str> {
        self.before_tip.as_deref()
    }
    pub fn tip_after(&self) -> Option<&str> {
        self.after_tip.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Content {
    Absent,
    File(ObjectId),
    #[cfg(unix)]
    Symlink(Vec<u8>),
    Special,
}

#[derive(Debug, Serialize, Deserialize)]
struct MetadataChange {
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

fn branch_ref(head: &str) -> Option<&str> {
    head.strip_prefix("ref: refs/heads/")
}

fn head_text(head: Head) -> String {
    match head {
        Head::Branch(name) => format!("ref: refs/heads/{name}"),
        Head::Detached(id) => id,
    }
}

fn directory(repo: &Repository) -> PathBuf {
    repo.vcs_dir().join("oplog")
}

fn ids(dir: &Path) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ids),
        Err(e) => return Err(Error::io(dir, e)),
    };
    for item in entries {
        let item = item.at(dir)?;
        if let Some(id) = item.file_name().to_str().and_then(|name| {
            let stem = name.strip_suffix(".json")?;
            let id = stem.parse::<u64>().ok()?;
            (id.to_string() == stem).then_some(id)
        }) {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

fn read_entry(dir: &Path, id: u64) -> Result<Entry> {
    let path = dir.join(format!("{id}.json"));
    let entry: Entry = serde_json::from_slice(&fs::read(&path).at(&path)?)
        .map_err(|e| Error::corrupt(format!("invalid operation journal entry {id}: {e}")))?;
    if entry.id != id || entry.index_before != format!("{id}.index") {
        return Err(Error::corrupt(format!(
            "invalid operation journal entry {id}"
        )));
    }
    Ok(entry)
}

/// Most recent operations first. Take the repository lock when a stable list is required.
pub fn list(repo: &Repository, limit: usize) -> Result<Vec<Entry>> {
    let dir = directory(repo);
    ids(&dir)?
        .into_iter()
        .rev()
        .take(limit)
        .map(|id| read_entry(&dir, id))
        .collect()
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|e| Error::corrupt(format!("cannot encode journal: {e}")))
}

fn index_hash(index: &Index) -> Result<ObjectId> {
    // Stat cache changes, including a refresh by status, are immaterial.
    Ok(ObjectId::hash_bytes(&encode(&index.file_map())?))
}

fn metadata_change(path: &Path, before: Option<Vec<u8>>) -> Result<Option<MetadataChange>> {
    let after = read_optional(path)?;
    Ok((before != after).then_some(MetadataChange { before, after }))
}

/// Capture pre-operation state while holding the repository write lock. Dropping this
/// without publishing is safe: temporary work-tree blobs are content-addressed.
pub struct Journal<'a> {
    repo: &'a Repository,
    _lock: &'a RepoLock,
    dir: PathBuf,
    ids: Vec<u64>,
    id: u64,
    kind: &'static str,
    args: String,
    head: String,
    tip: Option<String>,
    branches: BTreeMap<String, Option<String>>,
    index: Option<Vec<u8>>,
    index_files: crate::commit::FileMap,
    merge: Option<Vec<u8>>,
    stash: Option<Option<Vec<u8>>>,
    worktree: BTreeMap<String, Content>,
    observed_files: crate::FileMap,
}

impl<'a> Journal<'a> {
    pub fn begin(
        repo: &'a Repository,
        lock: &'a RepoLock,
        kind: &'static str,
        args: impl AsRef<str>,
    ) -> Result<Self> {
        let dir = directory(repo);
        let ids = ids(&dir)?;
        let id = ids
            .last()
            .copied()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| Error::corrupt("operation journal id overflow"))?;
        Ok(Self {
            repo,
            _lock: lock,
            dir,
            ids,
            id,
            kind,
            args: args
                .as_ref()
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(160)
                .collect(),
            head: head_text(repo.head()?),
            tip: repo.head_commit_id()?,
            branches: repo.refs().list_branches()?,
            index: read_optional(&repo.index_path())?,
            index_files: repo.load_index()?.file_map(),
            merge: read_optional(&repo.merge_state_path())?,
            stash: None,
            worktree: BTreeMap::new(),
            observed_files: crate::FileMap::new(),
        })
    }

    pub(crate) fn capture_stash(&mut self) -> Result<()> {
        self.stash = Some(read_optional(&self.repo.vcs_dir().join("stash.json"))?);
        Ok(())
    }

    /// Capture the paths a command may overwrite. Snapshot before the first write.
    pub(crate) fn capture<'p>(&mut self, paths: impl IntoIterator<Item = &'p str>) -> Result<()> {
        for path in paths {
            if !self.worktree.contains_key(path) {
                let state = content(self.repo, path, true)?;
                if state == Content::Special {
                    return Err(Error::refused(format!(
                        "cannot preserve special file '{path}' for undo"
                    )));
                }
                self.worktree.insert(path.to_owned(), state);
            }
        }
        Ok(())
    }

    /// Reuse the hash obtained while staging instead of reading the file again.
    pub(crate) fn observe_file(&mut self, path: &str, hash: ObjectId) {
        self.observed_files.insert(path.to_owned(), hash);
    }

    pub(crate) fn restore_index(&self) -> Result<()> {
        replace_optional(&self.repo.index_path(), self.index.as_deref())
    }

    pub fn finish(self) -> Result<()> {
        let repo = self.repo;
        let head_after = head_text(repo.head()?);
        let after_tip = repo.head_commit_id()?;
        let branches = repo.refs().list_branches()?;
        let ref_names: BTreeSet<_> = self.branches.keys().chain(branches.keys()).collect();
        let refs = ref_names
            .into_iter()
            .filter_map(|name| {
                let old = self.branches.get(name);
                let new = branches.get(name);
                (old != new).then(|| RefChange {
                    name: format!("refs/heads/{name}"),
                    old: old.map(|id| id.clone().unwrap_or_default()),
                    new: new.map(|id| id.clone().unwrap_or_default()),
                })
            })
            .collect();

        let index_after = repo.load_index()?;
        let mut worktree = BTreeMap::new();
        for (path, before) in self.worktree {
            let after = content(repo, &path, false)?;
            if before != after {
                worktree.insert(path, FileChange { before, after });
            }
        }

        let mut affected: BTreeSet<_> =
            crate::status::diff_maps(&self.index_files, &index_after.file_map())
                .into_iter()
                .map(|(p, _)| p)
                .collect();
        if self.tip != after_tip {
            let before = self
                .tip
                .as_deref()
                .map(|id| repo.read_commit(id))
                .transpose()?
                .map(|c| c.files)
                .unwrap_or_default();
            affected.extend(
                crate::status::diff_maps(&before, &repo.head_files()?)
                    .into_iter()
                    .map(|(p, _)| p),
            );
        }
        for path in affected {
            if let btree_map::Entry::Vacant(file) = worktree.entry(path) {
                let state = match self.observed_files.get(file.key()) {
                    Some(hash) => Content::File(*hash),
                    None => content(repo, file.key(), false)?,
                };
                file.insert(FileChange {
                    before: state.clone(),
                    after: state,
                });
            }
        }

        let entry = Entry {
            id: self.id,
            kind: self.kind.to_owned(),
            time: now_timestamp(),
            args: self.args,
            head_before: self.head,
            head_after,
            refs,
            index_before: format!("{}.index", self.id),
            before_tip: self.tip,
            after_tip,
            index_was_missing: self.index.is_none(),
            index_after_hash: index_hash(&index_after)?,
            worktree,
            merge: metadata_change(&repo.merge_state_path(), self.merge)?,
            stash: self
                .stash
                .map(|before| metadata_change(&repo.vcs_dir().join("stash.json"), before))
                .transpose()?
                .flatten(),
        };
        atomic_write(
            &self.dir.join(&entry.index_before),
            self.index.as_deref().unwrap_or_default(),
        )?;
        atomic_write(
            &self.dir.join(format!("{}.json", self.id)),
            &encode(&entry)?,
        )?;
        let prune = (self.ids.len() + 1).saturating_sub(KEEP);
        for id in self.ids.into_iter().take(prune) {
            let entry_path = self.dir.join(format!("{id}.json"));
            fs::remove_file(&entry_path).at(&entry_path)?;
            replace_optional(&self.dir.join(format!("{id}.index")), None)?;
        }
        Ok(())
    }
}

fn replace_optional(path: &Path, bytes: Option<&[u8]>) -> Result<()> {
    if let Some(bytes) = bytes {
        return atomic_write(path, bytes);
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(path, e)),
    }
}

fn content(repo: &Repository, path: &str, store: bool) -> Result<Content> {
    validate_repo_path(path)?;
    // A regular file ancestor means the descendant is absent. A symlink ancestor
    // must never be followed, even for a read.
    for (end, _) in path.match_indices('/') {
        let ancestor = to_fs_path(repo.root(), &path[..end]);
        match fs::symlink_metadata(&ancestor) {
            Ok(m) if m.file_type().is_symlink() => return Ok(Content::Special),
            Ok(m) if !m.is_dir() => return Ok(Content::Absent),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Content::Absent),
            Err(e) => return Err(Error::io(ancestor, e)),
        }
    }
    let file = to_fs_path(repo.root(), path);
    match fs::symlink_metadata(&file) {
        Ok(m) if m.is_dir() => Ok(Content::Absent),
        Ok(m) if m.is_file() => {
            let hash = if store {
                repo.objects().store_file(&file)?.0
            } else {
                crate::objects::hash_file(&file)?
            };
            Ok(Content::File(hash))
        }
        #[cfg(unix)]
        Ok(m) if m.file_type().is_symlink() => {
            use std::os::unix::ffi::OsStrExt;
            let target = fs::read_link(&file).at(&file)?;
            Ok(Content::Symlink(target.as_os_str().as_bytes().to_vec()))
        }
        Ok(_) => Ok(Content::Special),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Content::Absent),
        Err(e) => Err(Error::io(file, e)),
    }
}

fn checked_branch(name: &str) -> Result<&str> {
    let branch = name
        .strip_prefix("refs/heads/")
        .ok_or_else(|| Error::corrupt("operation journal contains a non-local ref"))?;
    validate_branch_name(branch)?;
    Ok(branch)
}

fn check_tip(tip: &str) -> Result<()> {
    if tip.is_empty() || valid_commit_id_syntax(tip) {
        Ok(())
    } else {
        Err(Error::corrupt(
            "operation journal contains an invalid commit id",
        ))
    }
}

fn refuse_pushed(repo: &Repository, entry: &Entry) -> Result<()> {
    let mut graph = Graph::new(repo);
    for change in &entry.refs {
        let name = checked_branch(&change.name)?;
        // Creating/deleting a branch does not undo a commit. Updating an existing
        // tip can drop several commits, including ancestors of the updated tip.
        let (Some(old), Some(new)) = (&change.old, &change.new) else {
            continue;
        };
        if new.is_empty() || old == new {
            continue;
        }
        let Some(remote) = repo.refs().remote_tip(name)? else {
            continue;
        };
        let previous: Vec<_> = (!old.is_empty())
            .then_some(old.clone())
            .into_iter()
            .collect();
        let previous = graph.ancestors(&previous)?;
        let pushed = graph.ancestors(&[remote])?;
        // Walk the branch's first-parent line. A merge's second parent can
        // already be on origin even when the merge commit itself is local.
        let mut current = Some(new.clone());
        while let Some(id) = current {
            if previous.contains(&id) {
                break;
            }
            if pushed.contains(&id) {
                return Err(Error::refused(
                    "already pushed; make a new commit that reverts it",
                ));
            }
            current = graph.parents(&id)?.into_iter().next();
        }
    }
    Ok(())
}

fn check_metadata(path: &Path, change: Option<&MetadataChange>) -> Result<()> {
    if let Some(change) = change {
        if read_optional(path)? != change.after {
            return Err(Error::refused(
                "merge or stash state changed since the recorded operation",
            ));
        }
    }
    Ok(())
}

fn check_write_path(repo: &Repository, path: &str, removals: &BTreeSet<PathBuf>) -> Result<()> {
    for (end, _) in path.match_indices('/') {
        let ancestor = to_fs_path(repo.root(), &path[..end]);
        match fs::symlink_metadata(&ancestor) {
            Ok(m) if m.is_dir() => {}
            Ok(m) if m.is_file() && removals.contains(&ancestor) => return Ok(()),
            Ok(_) => {
                return Err(Error::refused(format!(
                    "an ancestor of '{path}' is in the way"
                )))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Error::io(ancestor, e)),
        }
    }
    let file = to_fs_path(repo.root(), path);
    match fs::symlink_metadata(&file) {
        Ok(m) if m.is_dir() => check_directory(&file, removals),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(file, e)),
    }
}

fn apply_worktree(repo: &Repository, changes: &BTreeMap<&str, (&Content, Content)>) -> Result<()> {
    let removals = changes
        .iter()
        .filter(|(_, (target, _))| **target == Content::Absent)
        .map(|(p, _)| to_fs_path(repo.root(), p))
        .collect();
    for (path, (target, current)) in changes {
        if *current == Content::Special || **target == Content::Special {
            return Err(Error::refused(format!(
                "special file or symlinked ancestor in the way of '{path}'"
            )));
        }
        if let Content::File(hash) = target {
            if !repo.objects().has(hash) {
                return Err(Error::corrupt(format!("missing object {hash}")));
            }
        }
        if **target != Content::Absent {
            check_write_path(repo, path, &removals)?;
        }
    }
    for file in &removals {
        fs::remove_file(file).at(file)?;
        if let Some(parent) = file.parent() {
            prune_empty_dirs(parent, repo.root());
        }
    }
    for (path, (target, _)) in changes {
        if **target == Content::Absent {
            continue;
        }
        let file = to_fs_path(repo.root(), path);
        if fs::symlink_metadata(&file).is_ok_and(|m| m.is_dir()) {
            // The preflight and removals should have emptied this directory. Use
            // remove_dir so a file added in the meantime is never removed.
            fs::remove_dir(&file).at(&file)?;
        }
        match target {
            Content::File(hash) => {
                write_blob_to_worktree(repo, path, hash)?;
            }
            #[cfg(unix)]
            Content::Symlink(target) => {
                use std::os::unix::ffi::OsStrExt;
                crate::paths::check_no_symlink_ancestors(repo.root(), path)?;
                if let Some(parent) = file.parent() {
                    fs::create_dir_all(parent).at(parent)?;
                }
                replace_optional(&file, None)?;
                std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), &file).at(&file)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Reverse the most recent operation. The inverse is the newest operation after
/// success, so running undo again reverses that inverse.
pub fn undo(repo: &Repository, lock: &RepoLock, force: bool) -> Result<Option<Entry>> {
    let Some(entry) = list(repo, 1)?.pop() else {
        return Ok(None);
    };
    if head_text(repo.head()?) != entry.head_after || repo.head_commit_id()? != entry.after_tip {
        return Err(Error::refused("HEAD changed since the recorded operation"));
    }
    let mut branches = repo.refs().list_branches()?;
    for r in &entry.refs {
        let name = checked_branch(&r.name)?;
        let current = branches.get(name).map(|id| id.clone().unwrap_or_default());
        if current != r.new {
            return Err(Error::refused(format!(
                "ref '{}' changed since the recorded operation",
                r.name
            )));
        }
        match &r.old {
            Some(tip) => {
                check_tip(tip)?;
                branches.insert(name.to_owned(), (!tip.is_empty()).then(|| tip.clone()));
            }
            None => {
                branches.remove(name);
            }
        }
    }
    for name in branches.keys() {
        if name
            .match_indices('/')
            .any(|(end, _)| branches.contains_key(&name[..end]))
        {
            return Err(Error::refused(format!(
                "a branch in the way of restoring '{name}'"
            )));
        }
    }
    if let Some(branch) = branch_ref(&entry.head_before) {
        validate_branch_name(branch)?;
        if branches.get(branch) != Some(&entry.before_tip) {
            return Err(Error::refused(
                "the previous branch changed since the recorded operation",
            ));
        }
    } else if !valid_commit_id_syntax(&entry.head_before) {
        return Err(Error::corrupt("operation journal contains an invalid HEAD"));
    }
    refuse_pushed(repo, &entry)?;
    let merge_path = repo.merge_state_path();
    let stash_path = repo.vcs_dir().join("stash.json");
    check_metadata(&merge_path, entry.merge.as_ref())?;
    check_metadata(&stash_path, entry.stash.as_ref())?;
    if index_hash(&repo.load_index()?)? != entry.index_after_hash && !force {
        return Err(Error::refused(
            "the index changed since the recorded operation; use --force to restore it",
        ));
    }
    let index_path = directory(repo).join(&entry.index_before);
    let index_before = fs::read(&index_path).at(&index_path)?;
    if !entry.index_was_missing {
        Index::load(&index_path)?;
    }

    let mut problems = Vec::new();
    let mut changes = BTreeMap::new();
    for (path, states) in &entry.worktree {
        let current = content(repo, path, false)?;
        if current != states.after {
            problems.push(path.as_str());
        }
        if states.before != states.after && states.before != current {
            changes.insert(path.as_str(), (&states.before, current));
        }
    }
    if !force && !problems.is_empty() {
        return Err(Error::refused(format!(
            "local changes in {}; use --force to undo",
            problems.join(", ")
        )));
    }

    let description = format!("{} ({})", entry.kind, entry.args);
    let mut journal = Journal::begin(repo, lock, "undo", &description)?;
    if entry.stash.is_some() {
        journal.capture_stash()?;
    }
    journal.capture(changes.keys().copied())?;
    apply_worktree(repo, &changes)?;
    for r in &entry.refs {
        if r.old.is_none() {
            let branch = checked_branch(&r.name)?;
            repo.refs().delete_branch(branch)?;
            repo.reflog().delete_branch(branch)?;
        }
    }
    for r in &entry.refs {
        if let Some(tip) = &r.old {
            repo.refs()
                .set_branch(checked_branch(&r.name)?, (!tip.is_empty()).then_some(tip))?;
        }
    }
    if let Some(branch) = branch_ref(&entry.head_before) {
        repo.refs().set_head_branch(branch)?;
    } else {
        repo.refs().set_head_detached(&entry.head_before)?;
    }
    replace_optional(
        &repo.index_path(),
        (!entry.index_was_missing).then_some(&index_before[..]),
    )?;
    for (path, change) in [(&merge_path, &entry.merge), (&stash_path, &entry.stash)] {
        if let Some(change) = change {
            replace_optional(path, change.before.as_deref())?;
        }
    }

    // Keep both sides of the transition discoverable even if a branch was removed
    // or HEAD became unborn. Do not recreate a log under a deleted branch name.
    for r in &entry.refs {
        let old = r.old.as_deref().filter(|id| !id.is_empty());
        let new = r.new.as_deref().filter(|id| !id.is_empty());
        if let Some(restored) = old {
            repo.reflog().record_branch_only(
                checked_branch(&r.name)?,
                new,
                restored,
                "undo",
                &description,
            )?;
        } else if let Some(removed) = new {
            repo.reflog()
                .record(None, Some(removed), removed, "undo", &description)?;
        }
    }
    let tip = repo.head_commit_id()?;
    if let Some(log_tip) = tip.as_deref().or(entry.after_tip.as_deref()) {
        if tip != entry.after_tip || entry.head_before != entry.head_after {
            repo.reflog().record(
                None,
                entry.after_tip.as_deref(),
                log_tip,
                "undo",
                &description,
            )?;
        }
    }
    journal.finish()?;
    Ok(Some(entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops;

    #[test]
    fn journal_publication_requires_success_and_restores_missing_index() {
        let temp = tempfile::tempdir().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let lock = repo.lock().unwrap();
        drop(Journal::begin(&repo, &lock, "checkout", "interrupted").unwrap());
        assert!(list(&repo, 10).unwrap().is_empty());
        assert!(ops::add(&repo, &lock, &["missing".into()], false).is_err());
        assert!(list(&repo, 10).unwrap().is_empty());

        fs::write(repo.root().join("file"), b"data").unwrap();
        ops::add(&repo, &lock, &["file".into()], false).unwrap();
        let entry = undo(&repo, &lock, false).unwrap().unwrap();
        assert_eq!(entry.id, 1);
        assert!(entry.index_was_missing);
        assert!(!repo.index_path().exists());
        assert_eq!(fs::read(repo.root().join("file")).unwrap(), b"data");
        assert_eq!(list(&repo, 10).unwrap()[0].kind, "undo");
    }

    #[test]
    fn journal_distinguishes_unborn_branch_from_a_missing_branch() {
        let temp = tempfile::tempdir().unwrap();
        let repo = Repository::init(temp.path()).unwrap();
        let lock = repo.lock().unwrap();
        crate::checkout::checkout_new_branch(&repo, &lock, "new", None, false).unwrap();
        let journal = list(&repo, 1).unwrap();
        assert_eq!(journal[0].refs[0].old, None);
        assert_eq!(journal[0].refs[0].new.as_deref(), Some(""));
        undo(&repo, &lock, false).unwrap();
        assert_eq!(repo.refs().branch_tip("new").unwrap(), None);
        undo(&repo, &lock, false).unwrap();
        assert_eq!(repo.refs().branch_tip("new").unwrap(), Some(None));
    }
}
