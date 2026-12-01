//! [`LocalObjects`] for a real `fullrepo_core::Repository`.
//!
//! Construction requires the repository lock (`.fullrepo/index.lock`) as proof that the
//! mutating network flows (fetch, pull, push updating tracking refs, clone, release fetch)
//! run exclusively.

use std::io::{BufReader, Read};

use fullrepo_core::{Graph, RepoLock, Repository};

use crate::commit::RemoteCommit;
use crate::error::LocalError;
use crate::flows::LocalObjects;
use crate::id::{CommitId, ObjectId};
use crate::pack::MAX_OBJECT_LEN;

/// A locked repository, usable by the flows in [`crate::flows`].
#[derive(Debug, Clone, Copy)]
pub struct CoreRepo<'a> {
    repo: &'a Repository,
    lock: &'a RepoLock,
}

impl<'a> CoreRepo<'a> {
    pub fn new(repo: &'a Repository, lock: &'a RepoLock) -> Self {
        CoreRepo { repo, lock }
    }

    pub fn repo(&self) -> &'a Repository {
        self.repo
    }

    pub fn lock(&self) -> &'a RepoLock {
        self.lock
    }
}

fn ids(v: Vec<String>) -> Result<Vec<CommitId>, LocalError> {
    v.into_iter()
        .map(|s| CommitId::new(s).map_err(|e| -> LocalError { Box::new(e) }))
        .collect()
}

impl LocalObjects for CoreRepo<'_> {
    fn has_blob(&self, id: &ObjectId) -> Result<bool, LocalError> {
        Ok(self.repo.objects().has(id))
    }

    fn store_blob_verified(
        &self,
        id: &ObjectId,
        len: u64,
        data: &mut dyn Read,
    ) -> Result<(), LocalError> {
        // Streams to a temp file while hashing, reads until EOF, renames only on a match.
        let got = self
            .repo
            .objects()
            .store_reader(data, Some(id), len.min(MAX_OBJECT_LEN))?;
        debug_assert_eq!(&got, id);
        Ok(())
    }

    fn read_blob(&self, id: &ObjectId) -> Result<(u64, Box<dyn Read + '_>), LocalError> {
        let f = self.repo.objects().open(id)?;
        let len = f.metadata()?.len();
        Ok((len, Box::new(BufReader::with_capacity(256 * 1024, f))))
    }

    fn blob_len(&self, id: &ObjectId) -> Result<u64, LocalError> {
        Ok(self.repo.objects().open(id)?.metadata()?.len())
    }

    fn has_commit(&self, id: &CommitId) -> Result<bool, LocalError> {
        Ok(self.repo.has_commit(id.as_str()))
    }

    fn read_commit(&self, id: &CommitId) -> Result<Option<RemoteCommit>, LocalError> {
        if !self.repo.has_commit(id.as_str()) {
            return Ok(None);
        }
        Ok(Some(self.repo.read_commit(id.as_str())?))
    }

    fn store_commit(&self, commit: &RemoteCommit) -> Result<(), LocalError> {
        // Validates id syntax and paths, writes atomically, never recomputes the id.
        self.repo.write_commit(commit)?;
        Ok(())
    }

    fn ref_tips(&self) -> Result<Vec<CommitId>, LocalError> {
        ids(self.repo.all_ref_tips()?)
    }

    fn remote_tracking_ref(&self, branch: &str) -> Result<Option<CommitId>, LocalError> {
        match self.repo.refs().remote_tip(branch)? {
            Some(s) => Ok(Some(CommitId::new(s)?)),
            None => Ok(None),
        }
    }

    fn update_remote_tracking_ref(&self, branch: &str, tip: &CommitId) -> Result<(), LocalError> {
        self.repo
            .update_remote_tracking(self.lock, branch, tip.as_str())?;
        Ok(())
    }

    fn ancestors_not_reachable_from(
        &self,
        tip: &CommitId,
        exclude: &[CommitId],
    ) -> Result<Vec<CommitId>, LocalError> {
        let mut g = Graph::new(self.repo);
        let haves: Vec<String> = exclude.iter().map(|c| c.to_string()).collect();
        ids(g.reachable_not(&[tip.to_string()], &haves)?)
    }

    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, LocalError> {
        let mut g = Graph::new(self.repo);
        Ok(g.is_ancestor(ancestor.as_str(), descendant.as_str())?)
    }
}

/// Owning variant of [`CoreRepo`] (repository + its lock), e.g. for the `init` callback of
/// [`crate::flows::clone_repository`]. The lock is released when this is dropped.
#[derive(Debug)]
pub struct LockedRepo {
    pub repo: Repository,
    pub lock: RepoLock,
}

impl LockedRepo {
    /// Take the lock of `repo`.
    pub fn new(repo: Repository) -> fullrepo_core::Result<Self> {
        let lock = repo.lock()?;
        Ok(LockedRepo { repo, lock })
    }

    pub fn core(&self) -> CoreRepo<'_> {
        CoreRepo::new(&self.repo, &self.lock)
    }
}

impl LocalObjects for LockedRepo {
    fn has_blob(&self, id: &ObjectId) -> Result<bool, LocalError> {
        self.core().has_blob(id)
    }
    fn store_blob_verified(
        &self,
        id: &ObjectId,
        len: u64,
        data: &mut dyn Read,
    ) -> Result<(), LocalError> {
        self.core().store_blob_verified(id, len, data)
    }
    fn read_blob(&self, id: &ObjectId) -> Result<(u64, Box<dyn Read + '_>), LocalError> {
        let f = self.repo.objects().open(id)?;
        let len = f.metadata()?.len();
        Ok((len, Box::new(BufReader::with_capacity(256 * 1024, f))))
    }
    fn blob_len(&self, id: &ObjectId) -> Result<u64, LocalError> {
        self.core().blob_len(id)
    }
    fn has_commit(&self, id: &CommitId) -> Result<bool, LocalError> {
        self.core().has_commit(id)
    }
    fn read_commit(&self, id: &CommitId) -> Result<Option<RemoteCommit>, LocalError> {
        self.core().read_commit(id)
    }
    fn store_commit(&self, commit: &RemoteCommit) -> Result<(), LocalError> {
        self.core().store_commit(commit)
    }
    fn ref_tips(&self) -> Result<Vec<CommitId>, LocalError> {
        self.core().ref_tips()
    }
    fn remote_tracking_ref(&self, branch: &str) -> Result<Option<CommitId>, LocalError> {
        self.core().remote_tracking_ref(branch)
    }
    fn update_remote_tracking_ref(&self, branch: &str, tip: &CommitId) -> Result<(), LocalError> {
        self.core().update_remote_tracking_ref(branch, tip)
    }
    fn ancestors_not_reachable_from(
        &self,
        tip: &CommitId,
        exclude: &[CommitId],
    ) -> Result<Vec<CommitId>, LocalError> {
        self.core().ancestors_not_reachable_from(tip, exclude)
    }
    fn is_ancestor(&self, ancestor: &CommitId, descendant: &CommitId) -> Result<bool, LocalError> {
        self.core().is_ancestor(ancestor, descendant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fullrepo_core::{Commit, FileMap};

    #[test]
    fn stores_verified_blobs_and_commits_atomically() {
        let t = tempfile::tempdir().unwrap();
        let repo = Repository::init(t.path()).unwrap();
        let lock = repo.lock().unwrap();
        let l = CoreRepo::new(&repo, &lock);

        let id = ObjectId::hash_bytes(b"hello\n");
        l.store_blob_verified(&id, 6, &mut &b"hello\n"[..]).unwrap();
        assert!(l.has_blob(&id).unwrap());
        let (len, mut r) = l.read_blob(&id).unwrap();
        let mut v = Vec::new();
        r.read_to_end(&mut v).unwrap();
        assert_eq!((len, v.as_slice()), (6, &b"hello\n"[..]));

        // Mismatch: nothing stored, no temp files left visible as objects.
        let other = ObjectId::hash_bytes(b"other");
        assert!(l
            .store_blob_verified(&other, 5, &mut &b"wrong"[..])
            .is_err());
        assert!(!l.has_blob(&other).unwrap());
        assert_eq!(repo.objects().list().unwrap(), vec![id]);

        let mut files = FileMap::new();
        files.insert("a.txt".into(), id);
        let a = Commit::new(
            None,
            None,
            "a".into(),
            "2026-01-01T00:00:00.000Z".into(),
            None,
            files.clone(),
        );
        let b = Commit::new(
            Some(a.id.clone()),
            None,
            "b".into(),
            "2026-01-01T00:00:01.000Z".into(),
            None,
            files,
        );
        l.store_commit(&a).unwrap();
        l.store_commit(&b).unwrap();
        let ia = CommitId::new(a.id.clone()).unwrap();
        let ib = CommitId::new(b.id.clone()).unwrap();
        assert!(l.is_ancestor(&ia, &ib).unwrap());
        assert!(!l.is_ancestor(&ib, &ia).unwrap());
        assert_eq!(
            l.ancestors_not_reachable_from(&ib, std::slice::from_ref(&ia))
                .unwrap(),
            vec![ib.clone()]
        );
        assert_eq!(
            l.ancestors_not_reachable_from(&ib, &[]).unwrap(),
            vec![ia.clone(), ib.clone()]
        );

        assert_eq!(l.remote_tracking_ref("main").unwrap(), None);
        l.update_remote_tracking_ref("main", &ib).unwrap();
        assert_eq!(l.remote_tracking_ref("main").unwrap(), Some(ib.clone()));
        assert_eq!(l.ref_tips().unwrap(), vec![ib.clone()]);
        // Refuses to point a tracking ref at a missing commit.
        let ghost = CommitId::new("f".repeat(64)).unwrap();
        assert!(l.update_remote_tracking_ref("x", &ghost).is_err());
        // Commit with a bad path is refused by the store.
        let mut evil = FileMap::new();
        evil.insert("../x".into(), id);
        let e = Commit::new(None, None, "e".into(), "t".into(), None, evil);
        assert!(l.store_commit(&e).is_err());
    }
}
