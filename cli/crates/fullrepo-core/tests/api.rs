//! Tests of the public API used by the network crate.

use fullrepo_core::checkout::{checkout_branch, checkout_detached};
use fullrepo_core::merge::{merge, MergeOutcome};
use fullrepo_core::ops;
use fullrepo_core::{Commit, Error, FileMap, Graph, ObjectId, Repository};

fn setup() -> (tempfile::TempDir, Repository) {
    let t = tempfile::tempdir().unwrap();
    let r = Repository::init(t.path()).unwrap();
    (t, r)
}

fn write(r: &Repository, p: &str, c: &str) {
    let fp = r.root().join(p);
    std::fs::create_dir_all(fp.parent().unwrap()).unwrap();
    std::fs::write(fp, c).unwrap();
}

fn commit_all(r: &Repository, msg: &str) -> String {
    let l = r.lock().unwrap();
    ops::add(r, &l, &[String::new()], false).unwrap();
    ops::commit(r, &l, Some(msg), false).unwrap().commit.id
}

#[test]
fn blobs_from_bytes_and_readers_are_verified() {
    let (_t, r) = setup();
    let data = b"payload".to_vec();
    let id = ObjectId::hash_bytes(&data);
    assert!(!r.objects().has(&id));
    let wrong = ObjectId::hash_bytes(b"other");
    assert!(matches!(
        r.objects().store_bytes_verified(&wrong, &data),
        Err(Error::Corrupt(_))
    ));
    assert!(r
        .objects()
        .store_reader(&data[..], Some(&wrong), 1 << 20)
        .is_err());
    assert!(!r.objects().has(&id), "nothing stored from a bad object");
    r.objects()
        .store_reader(&data[..], Some(&id), 1 << 20)
        .unwrap();
    assert!(r.objects().has(&id));
    assert_eq!(r.objects().read_verified(&id).unwrap(), data);
}

#[test]
fn commits_written_verbatim_and_ancestry() {
    let (_t, r) = setup();
    write(&r, "a", "1");
    let c1 = commit_all(&r, "c1");
    write(&r, "a", "2");
    let c2 = commit_all(&r, "c2");
    // a "fetched" commit with a server id is stored as-is
    let mut files = FileMap::new();
    files.insert("a".into(), r.objects().store_bytes(b"3").unwrap());
    let mut remote = Commit::new(
        Some(c2.clone()),
        None,
        "from server".into(),
        "2026-11-22T10:00:00.000Z".into(),
        Some("main".into()),
        files,
    );
    remote.author_uid = Some("u-1".into());
    r.write_commit(&remote).unwrap();
    let back = r.read_commit(&remote.id).unwrap();
    assert_eq!(back, remote);
    // invalid paths are refused before writing
    let mut bad = remote.clone();
    bad.files.insert("../x".into(), ObjectId::hash_bytes(b"x"));
    bad.id = "badbadbad".into();
    assert!(r.write_commit(&bad).is_err());
    assert!(!r.has_commit("badbadbad"));

    let mut g = Graph::new(&r);
    assert!(g.is_ancestor(&c1, &remote.id).unwrap());
    assert!(!g.is_ancestor(&remote.id, &c1).unwrap());
    let todo = g
        .reachable_not(&[remote.id.clone()], std::slice::from_ref(&c1))
        .unwrap();
    assert_eq!(
        todo,
        vec![c2.clone(), remote.id.clone()],
        "topological, ancestors first"
    );
    let all = g
        .reachable_not(&[remote.id.clone()], &["unknown".into()])
        .unwrap();
    assert_eq!(all, vec![c1.clone(), c2.clone(), remote.id.clone()]);

    // remote-tracking refs
    let l = r.lock().unwrap();
    r.update_remote_tracking(&l, "main", &remote.id).unwrap();
    assert!(r.update_remote_tracking(&l, "main", "nope").is_err());
    let tips = r.all_ref_tips().unwrap();
    assert!(tips.contains(&remote.id) && tips.contains(&c2));
    assert_eq!(
        fullrepo_core::revision::resolve(&r, "origin/main").unwrap(),
        remote.id
    );

    // pull = merge origin/main (fast-forward)
    match merge(&r, &l, &remote.id, "origin/main").unwrap() {
        MergeOutcome::FastForward { to, .. } => assert_eq!(to, remote.id),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read_to_string(r.root().join("a")).unwrap(), "3");
    // checkout helpers
    checkout_detached(&r, &l, &c1, false).unwrap();
    assert_eq!(std::fs::read_to_string(r.root().join("a")).unwrap(), "1");
    checkout_branch(&r, &l, "main", false).unwrap();
    assert_eq!(r.head_commit_id().unwrap().unwrap(), remote.id);
}

#[test]
fn merge_bases_over_both_parents() {
    let (_t, r) = setup();
    write(&r, "f", "0");
    let base = commit_all(&r, "base");
    let l = r.lock().unwrap();
    ops::create_branch(&r, &l, "side", None).unwrap();
    drop(l);
    write(&r, "g", "main");
    let m1 = commit_all(&r, "m1");
    let l = r.lock().unwrap();
    checkout_branch(&r, &l, "side", false).unwrap();
    drop(l);
    write(&r, "h", "side");
    let s1 = commit_all(&r, "s1");
    let mut g = Graph::new(&r);
    assert_eq!(g.merge_bases(&m1, &s1).unwrap(), vec![base.clone()]);
    let l = r.lock().unwrap();
    let out = merge(&r, &l, &m1, "main").unwrap();
    let MergeOutcome::Merged { commit, .. } = out else {
        panic!("{out:?}")
    };
    drop(l);
    let mut g = Graph::new(&r);
    // after merging, the merge base of (merge commit, m1) is m1 (reachable via mergeParent)
    assert_eq!(g.merge_bases(&commit, &m1).unwrap(), vec![m1.clone()]);
    assert!(g.is_ancestor(&m1, &commit).unwrap());
}
