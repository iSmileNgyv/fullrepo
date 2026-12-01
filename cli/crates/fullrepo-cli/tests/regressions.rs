//! Regression tests for fixed bugs plus the racy-git / stat-cache behaviour.

mod common;

use common::TestRepo;
use std::time::{Duration, SystemTime};

fn set_mtime(path: &std::path::Path, t: SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(t)
        .unwrap();
}

/// Regression: merge base never found (commit files read without ".json") → every merge was
/// "unrelated". Also: the line-merge result was discarded.
#[test]
fn bug_merge_base_found_and_line_merge_result_kept() {
    let t = TestRepo::new();
    t.write("f.txt", "one\ntwo\nthree\nfour\nfive\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "feature"]);
    t.write("f.txt", "one\ntwo\nthree\nfour\nFIVE\n");
    let theirs = t.commit_all("feature edit");
    t.ok(&["checkout", "main"]);
    t.write("f.txt", "ONE\ntwo\nthree\nfour\nfive\n");
    let ours = t.commit_all("main edit");
    let out = t.ok(&["merge", "feature"]);
    assert!(out.contains("three-way"), "{out}");
    assert_eq!(t.read("f.txt"), "ONE\ntwo\nthree\nfour\nFIVE\n");
    let m = t.commit_json(&t.head_id());
    assert_eq!(m["parent"], ours.as_str());
    assert_eq!(m["mergeParent"], theirs.as_str());
    assert_eq!(t.status_short(), "");
    // merged blob is what the commit records
    let h = fullrepo_core::ObjectId::hash_bytes(b"ONE\ntwo\nthree\nfour\nFIVE\n").to_hex();
    assert_eq!(m["files"]["f.txt"], h.as_str());
    t.ok(&["fsck"]);
}

/// Regression: `merge --continue` read ".fullrepo/index" instead of index.json → empty commits.
#[test]
fn bug_merge_continue_commits_the_real_index() {
    let t = TestRepo::new();
    t.write("f.txt", "a\nshared\nz\n");
    t.write("other.txt", "keep\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "feature"]);
    t.write("f.txt", "a\ntheirs\nz\n");
    t.write("added-by-theirs.txt", "t\n");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("f.txt", "a\nours\nz\n");
    t.commit_all("ours");
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stdout.contains("CONFLICT (content): f.txt"));
    assert_eq!(
        t.read("f.txt"),
        "a\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature\nz\n",
        "line-level markers, not whole-file"
    );
    assert!(t.exists(".fullrepo/MERGE_STATE"));
    let st: serde_json::Value = serde_json::from_str(&t.read(".fullrepo/MERGE_STATE")).unwrap();
    assert_eq!(st["conflicts"], serde_json::json!(["f.txt"]));
    assert_eq!(st["message"], "Merge branch 'feature' into main");
    // clean part of the merge is already staged
    assert_eq!(t.read("added-by-theirs.txt"), "t\n");
    // commit/continue refused while unresolved
    t.fails(&["commit", "-m", "x"], 1);
    t.fails(&["merge", "--continue"], 1);
    t.write("f.txt", "a\nresolved\nz\n");
    let o = t.ok(&["add", "f.txt"]);
    assert!(o.contains("resolved: f.txt"));
    t.ok(&["merge", "--continue"]);
    assert!(!t.exists(".fullrepo/MERGE_STATE"));
    let m = t.commit_json(&t.head_id());
    let files = m["files"].as_object().unwrap();
    assert_eq!(files.len(), 3, "{m}");
    assert_eq!(
        files["f.txt"],
        fullrepo_core::ObjectId::hash_bytes(b"a\nresolved\nz\n")
            .to_hex()
            .as_str()
    );
    assert!(m["mergeParent"].is_string());
    assert_eq!(t.status_short(), "");
}

/// Regression: checkout switched HEAD before the dirty check.
#[test]
fn bug_checkout_checks_before_touching_anything() {
    let t = TestRepo::new();
    t.write("f.txt", "base\n");
    t.write("g.txt", "g\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "other"]);
    t.write("f.txt", "other\n");
    t.write("h.txt", "h\n");
    t.commit_all("other");
    t.ok(&["checkout", "main"]);
    assert!(!t.exists("h.txt"));
    t.write("f.txt", "local edit\n");
    let head_before = t.head_raw();
    let index_before = t.read(".fullrepo/index.json");
    let o = t.fails(&["checkout", "other"], 1);
    assert!(o
        .stderr
        .contains("your local changes to 'f.txt' would be overwritten"));
    assert_eq!(t.head_raw(), head_before);
    assert_eq!(t.read("f.txt"), "local edit\n");
    assert!(!t.exists("h.txt"), "nothing written");
    assert_eq!(t.read(".fullrepo/index.json"), index_before);
    // an untracked file in the way also blocks
    t.ok(&["restore", "f.txt"]);
    t.write("h.txt", "untracked\n");
    let o = t.fails(&["checkout", "other"], 1);
    assert!(o
        .stderr
        .contains("untracked working tree file 'h.txt' would be overwritten"));
    assert_eq!(t.read("h.txt"), "untracked\n");
    // --force overrides
    t.ok(&["checkout", "--force", "other"]);
    assert_eq!(t.read("h.txt"), "h\n");
    assert_eq!(t.read("f.txt"), "other\n");
}

#[test]
fn checkout_carries_unrelated_changes_and_touches_only_changed_files() {
    let t = TestRepo::new();
    t.write("same.txt", "same\n");
    t.write("changes.txt", "v1\n");
    t.write("gone.txt", "bye\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "b2"]);
    t.write("changes.txt", "v2\n");
    t.rm("gone.txt");
    t.write("nested/new.txt", "n\n");
    t.commit_all("b2");
    t.ok(&["checkout", "main"]);
    assert!(!t.exists("nested"), "empty directory pruned");
    // unrelated local edit + an old mtime on an unchanged file
    t.write("same.txt", "locally edited\n");
    let old = SystemTime::now() - Duration::from_secs(3600);
    t.write("untouched.txt", "u");
    set_mtime(&t.p("untouched.txt"), old);
    t.ok(&["checkout", "b2"]);
    assert_eq!(t.read("same.txt"), "locally edited\n", "carried over");
    assert_eq!(t.read("changes.txt"), "v2\n");
    assert!(!t.exists("gone.txt"));
    assert_eq!(t.read("nested/new.txt"), "n\n");
    assert_eq!(
        std::fs::metadata(t.p("untouched.txt"))
            .unwrap()
            .modified()
            .unwrap(),
        old,
        "files that do not change are not touched"
    );
    assert_eq!(t.status_short(), " M same.txt\n?? untouched.txt\n");
}

/// Regression: committing on a detached HEAD wrote a bogus ref.
#[test]
fn bug_detached_head_commit_moves_head_only() {
    let t = TestRepo::new();
    t.write("a", "1");
    let c1 = t.commit_all("c1");
    t.write("a", "2");
    let c2 = t.commit_all("c2");
    t.ok(&["checkout", &c1]);
    assert_eq!(t.head_raw(), c1);
    t.write("a", "detached work");
    let c3 = t.commit_all("detached");
    assert_eq!(t.head_raw(), c3, "HEAD itself moved");
    assert_eq!(t.read(".fullrepo/refs/heads/main"), c2, "branch untouched");
    let refs: Vec<_> = std::fs::read_dir(t.p(".fullrepo/refs/heads"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(refs, vec!["main".to_string()], "no bogus ref written");
    assert_eq!(t.commit_json(&c3)["parent"], c1.as_str());
    assert!(t.ok(&["status"]).contains("HEAD detached at"));
}

/// Regression: commit paths were joined onto the work tree without validation.
#[test]
fn bug_path_traversal_from_commit_is_rejected() {
    let t = TestRepo::new();
    t.write("a", "1");
    t.commit_all("c1");
    let blob = fullrepo_core::ObjectId::hash_bytes(b"evil");
    let objects = fullrepo_core::ObjectStore::new(t.p(".fullrepo/objects"));
    objects.store_bytes(b"evil").unwrap();
    for bad in [
        "../escape.txt",
        "sub/../../escape.txt",
        ".fullrepo/HEAD",
        "/abs/x",
        "a\\b",
    ] {
        let body = serde_json::json!({
            "id": "deadbeefdeadbeef",
            "parent": null, "mergeParent": null, "message": "evil",
            "timestamp": "2026-01-01T00:00:00.000Z",
            "files": { bad: blob.to_hex() }
        });
        t.write(
            ".fullrepo/commits/deadbeefdeadbeef.json",
            serde_json::to_vec(&body).unwrap(),
        );
        let o = t.run(&["checkout", "deadbeefdeadbeef"]);
        assert_ne!(o.code, 0, "{bad}");
        assert!(o.stderr.contains("invalid path"), "{bad}: {}", o.stderr);
        assert!(!t.dir.path().parent().unwrap().join("escape.txt").exists());
        assert_eq!(t.read(".fullrepo/HEAD"), "ref: refs/heads/main");
    }
    // traversal inside the index is treated as corruption
    t.write(
        ".fullrepo/index.json",
        format!(
            "{{\"version\":2,\"entries\":{{\"../x\":{{\"hash\":\"{}\",\"size\":1,\"mtimeNs\":0,\"ctimeNs\":0,\"ino\":0,\"dev\":0}}}}}}",
            blob.to_hex()
        ),
    );
    t.fails(&["status"], 128);
}

#[cfg(unix)]
#[test]
fn checkout_refuses_to_write_through_symlinked_directory() {
    let t = TestRepo::new();
    t.write("d/f.txt", "1");
    t.commit_all("c1");
    t.ok(&["checkout", "-b", "b"]);
    t.write("d/f.txt", "2");
    t.commit_all("c2");
    t.ok(&["checkout", "main"]);
    // replace d with a symlink to an outside directory
    let outside = tempfile::tempdir().unwrap();
    std::fs::remove_dir_all(t.p("d")).unwrap();
    std::os::unix::fs::symlink(outside.path(), t.p("d")).unwrap();
    let o = t.run(&["checkout", "--force", "b"]);
    assert_ne!(o.code, 0);
    assert!(
        !outside.path().join("f.txt").exists(),
        "nothing written outside"
    );
}

/// Regression: deletions were always treated as conflicts.
#[test]
fn bug_deletion_merges_cleanly() {
    let t = TestRepo::new();
    t.write("del.txt", "x\n");
    t.write("keep.txt", "k\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "feature"]);
    t.rm("del.txt");
    t.commit_all("delete on theirs");
    t.ok(&["checkout", "main"]);
    t.write("keep.txt", "k2\n");
    t.commit_all("edit on ours");
    t.ok(&["merge", "feature"]);
    assert!(!t.exists("del.txt"));
    assert_eq!(t.read("keep.txt"), "k2\n");
    let m = t.commit_json(&t.head_id());
    assert!(m["files"].get("del.txt").is_none());
    assert_eq!(t.status_short(), "");
}

#[test]
fn modify_delete_conflict_keeps_modified_side() {
    let t = TestRepo::new();
    t.write("f.txt", "x\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "feature"]);
    t.rm("f.txt");
    t.commit_all("delete");
    t.ok(&["checkout", "main"]);
    t.write("f.txt", "modified\n");
    t.commit_all("modify");
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stdout.contains("modify/delete"), "{}", o.stdout);
    assert_eq!(t.read("f.txt"), "modified\n");
    t.ok(&["merge", "--abort"]);
    // other direction: we delete, they modify → their content in the work tree
    t.ok(&["checkout", "feature"]);
    let o = t.fails(&["merge", "main"], 1);
    assert!(o.stdout.contains("deleted in HEAD"));
    assert_eq!(t.read("f.txt"), "modified\n");
    // accept the deletion
    t.ok(&["rm", "f.txt"]);
    assert!(!t.exists("f.txt"));
    assert!(!t.ok(&["status"]).contains("unmerged:"));
    t.ok(&["merge", "--continue"]);
    assert!(t.commit_json(&t.head_id())["files"].get("f.txt").is_none());
}

/// Regression: status rehashed everything. With a fresh stat cache the work tree is trusted:
/// we corrupt the cached hash but keep the stat data — status must not notice the
/// (unstaged) difference, proving it did not re-read the file.
#[test]
fn bug_status_uses_stat_cache() {
    let t = TestRepo::new();
    t.write("f.txt", "content\n");
    t.commit_all("c1");
    // make sure the index is strictly newer than the file (not racy)
    let old = SystemTime::now() - Duration::from_secs(60);
    set_mtime(&t.p("f.txt"), old);
    t.ok(&["add", "f.txt"]); // refresh stat data
    t.ok(&["status"]); // refresh, index rewritten after the file's mtime
    let mut idx: serde_json::Value = serde_json::from_str(&t.read(".fullrepo/index.json")).unwrap();
    let fake = fullrepo_core::ObjectId::hash_bytes(b"something else").to_hex();
    idx["entries"]["f.txt"]["hash"] = serde_json::Value::String(fake);
    t.write(".fullrepo/index.json", serde_json::to_vec(&idx).unwrap());
    set_mtime(
        &t.p(".fullrepo/index.json"),
        SystemTime::now() + Duration::from_secs(5),
    );
    assert_eq!(
        t.status_short(),
        "M  f.txt\n",
        "worktree trusted via stat cache"
    );
}

/// Racy git: an entry whose mtime is not older than the index file must be re-hashed.
/// We simulate a coarse-grained clock: the file is modified (same size) and ends up with
/// exactly the cached mtime, and the index file has that same mtime.
#[test]
fn racy_git_entry_is_rehashed() {
    let t = TestRepo::new();
    t.write("f.txt", "aaaa");
    t.commit_all("c1");
    let ts = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    t.write("f.txt", "bbbb"); // same size
    set_mtime(&t.p("f.txt"), ts);
    let mtime_ns = ts
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let old_hash = fullrepo_core::ObjectId::hash_bytes(b"aaaa").to_hex();
    // stat data that matches the modified file (ctime/ino/dev 0 = "don't compare")
    let idx = format!(
        "{{\"version\":2,\"entries\":{{\"f.txt\":{{\"hash\":\"{old_hash}\",\"size\":4,\"mtimeNs\":{mtime_ns},\"ctimeNs\":0,\"ino\":0,\"dev\":0}}}}}}"
    );
    t.write(".fullrepo/index.json", &idx);
    set_mtime(&t.p(".fullrepo/index.json"), ts); // same granularity tick → racy
    t.write(".fullrepo/index.lock", ""); // keep status from refreshing anything
    assert_eq!(
        t.status_short(),
        " M f.txt\n",
        "racy entry must be re-hashed"
    );
    // Control: if the index were strictly newer, stat data alone would be trusted.
    set_mtime(&t.p(".fullrepo/index.json"), ts + Duration::from_secs(10));
    assert_eq!(t.status_short(), "");
    std::fs::remove_file(t.p(".fullrepo/index.lock")).unwrap();
}

/// Real-world variant: modify right after add (same size) — must show as modified.
#[test]
fn modify_immediately_after_add_is_detected() {
    let t = TestRepo::new();
    for i in 0..20 {
        t.write("f.txt", format!("v{:02}", i));
        t.ok(&["add", "f.txt"]);
        t.write("f.txt", format!("w{:02}", i));
        assert_eq!(t.status_short(), "AM f.txt\n", "iteration {i}");
        t.rm("f.txt");
        t.ok(&["add", "f.txt"]);
    }
}

#[test]
fn writes_are_atomic_no_temp_files_left() {
    let t = TestRepo::new();
    for i in 0..5 {
        t.write(&format!("d{i}/f.txt"), format!("{i}"));
    }
    t.commit_all("c1");
    t.ok(&["checkout", "-b", "x"]);
    t.write("d0/f.txt", "changed");
    t.commit_all("c2");
    t.ok(&["checkout", "main"]);
    let mut stack = vec![t.path()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let n = e.file_name().into_string().unwrap();
            assert!(
                !n.starts_with(".tmp-") && !n.starts_with(".fullrepo-tmp-"),
                "{n}"
            );
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            }
        }
    }
    // index is valid v2 JSON
    let idx: serde_json::Value = serde_json::from_str(&t.read(".fullrepo/index.json")).unwrap();
    assert_eq!(idx["version"], 2);
}
