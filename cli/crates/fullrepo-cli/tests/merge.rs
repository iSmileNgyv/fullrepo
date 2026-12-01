mod common;

use common::TestRepo;

fn diverge(t: &TestRepo) {
    t.write("f.txt", "1\n2\n3\n");
    t.write("common.txt", "c\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "feature"]);
}

#[test]
fn up_to_date_and_fast_forward() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("new.txt", "n\n");
    let tip = t.commit_all("feature");
    t.ok(&["checkout", "main"]);
    assert!(t.ok(&["merge", "main"]).contains("Already up to date"));
    let o = t.ok(&["merge", "feature"]);
    assert!(o.contains("Fast-forward"));
    assert_eq!(t.head_id(), tip);
    assert_eq!(t.read("new.txt"), "n\n");
    assert_eq!(t.status_short(), "");
    assert!(t.ok(&["merge", "feature"]).contains("Already up to date"));
    assert!(t.ok(&["reflog"]).contains("merge: feature: Fast-forward"));
}

#[test]
fn fast_forward_respects_safety_check() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("new.txt", "theirs\n");
    t.commit_all("feature");
    t.ok(&["checkout", "main"]);
    t.write("new.txt", "untracked local\n");
    t.fails(&["merge", "feature"], 1);
    assert_eq!(t.read("new.txt"), "untracked local\n");
}

#[test]
fn refuses_dirty_tree_and_unrelated_histories() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("f.txt", "1\n2\nT\n");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("f.txt", "dirty\n");
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stderr.contains("local changes"));
    t.ok(&["restore", "f.txt"]);
    // unrelated: an orphan history in a second repo-like branch
    let blob = fullrepo_core::ObjectStore::new(t.p(".fullrepo/objects"))
        .store_bytes(b"orphan")
        .unwrap();
    let mut files = fullrepo_core::FileMap::new();
    files.insert("o.txt".into(), blob);
    let c = fullrepo_core::Commit::new(
        None,
        None,
        "orphan".into(),
        "2026-01-01T00:00:00.000Z".into(),
        None,
        files,
    );
    std::fs::write(
        t.p(&format!(".fullrepo/commits/{}.json", c.id)),
        c.to_json_pretty(),
    )
    .unwrap();
    t.write(".fullrepo/refs/heads/orphan", &c.id);
    let o = t.fails(&["merge", "orphan"], 1);
    assert!(o.stderr.contains("Ortaq əcdad yoxdur"), "{}", o.stderr);
    assert!(!t.exists("o.txt"));
}

#[test]
fn add_add_conflict_and_abort_restores_exactly() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("both.txt", "theirs version\n");
    t.write("only-theirs/x.txt", "x\n");
    t.write("f.txt", "1\n2\nTHEIRS\n");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("both.txt", "ours version\n");
    t.write("f.txt", "1\n2\nOURS\n");
    let ours = t.commit_all("ours");
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stdout.contains("CONFLICT (add/add): both.txt"));
    assert!(o.stdout.contains("CONFLICT (content): f.txt"));
    assert_eq!(
        t.read("both.txt"),
        "<<<<<<< HEAD\nours version\n=======\ntheirs version\n>>>>>>> feature\n"
    );
    assert!(t.exists("only-theirs/x.txt"));
    let st = t.ok(&["status"]);
    assert!(st.contains("You have unmerged paths"), "{st}");
    t.fails(&["checkout", "feature"], 1); // merge in progress
    t.fails(&["merge", "feature"], 1); // already merging
    t.ok(&["merge", "--abort"]);
    assert!(!t.exists(".fullrepo/MERGE_STATE"));
    assert!(!t.exists("only-theirs"), "files added by the merge removed");
    assert_eq!(t.read("both.txt"), "ours version\n");
    assert_eq!(t.read("f.txt"), "1\n2\nOURS\n");
    assert_eq!(t.head_id(), ours);
    assert_eq!(t.status_short(), "");
}

#[test]
fn binary_conflict_writes_theirs_copy() {
    let t = TestRepo::new();
    t.write("img.bin", b"\x00base");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "feature"]);
    t.write("img.bin", b"\x00theirs");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("img.bin", b"\x00ours");
    t.commit_all("ours");
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stdout.contains("binary"));
    assert_eq!(std::fs::read(t.p("img.bin")).unwrap(), b"\x00ours");
    assert_eq!(std::fs::read(t.p("img.bin~theirs")).unwrap(), b"\x00theirs");
    t.ok(&["merge", "--abort"]);
    assert!(!t.exists("img.bin~theirs"));
}

#[test]
fn criss_cross_picks_a_base_and_merges() {
    // Two branches merging each other produce two best common ancestors.
    let t = TestRepo::new();
    t.write("a.txt", "a0\n");
    t.write("b.txt", "b0\n");
    t.commit_all("root");
    t.ok(&["branch", "x"]);
    t.write("a.txt", "a1\n");
    t.commit_all("main a1");
    t.ok(&["checkout", "x"]);
    t.write("b.txt", "b1\n");
    t.commit_all("x b1");
    t.ok(&["merge", "main"]);
    t.ok(&["checkout", "main"]);
    t.ok(&["merge", "x~1"]); // merge x's pre-merge commit into main
    t.write("c.txt", "c\n");
    t.commit_all("main more");
    t.ok(&["checkout", "x"]);
    t.write("d.txt", "d\n");
    t.commit_all("x more");
    let o = t.run(&["merge", "main"]);
    assert_eq!(o.code, 0, "{}{}", o.stdout, o.stderr);
    assert!(
        o.stderr.contains("merge bases"),
        "criss-cross warning: {}",
        o.stderr
    );
    for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        assert!(t.exists(f), "{f}");
    }
    assert_eq!(t.read("a.txt"), "a1\n");
    assert_eq!(t.read("b.txt"), "b1\n");
    t.ok(&["fsck"]);
}

#[test]
fn merge_on_detached_head_and_log_walks_both_parents() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("t.txt", "t\n");
    let theirs = t.commit_all("theirs side");
    t.ok(&["checkout", "main"]);
    t.write("o.txt", "o\n");
    t.commit_all("ours side");
    t.ok(&["merge", "feature"]);
    let log = t.ok(&["log", "--oneline"]);
    assert!(log.contains("theirs side") && log.contains("ours side") && log.contains("base"));
    assert_eq!(log.lines().count(), 4, "each commit once");
    let filtered = t.ok(&["log", "--oneline", "t.txt"]);
    assert!(filtered.contains(&theirs[..12]));
    assert!(filtered.lines().count() >= 1);
    assert!(t.ok(&["log", "--graph"]).contains("Merge:"));
}

/// Pull/merge must not refuse because of a local edit the incoming commits never touch
/// (reported: editing one file locally blocked `pull` of an unrelated server commit).
#[test]
fn local_edit_on_untouched_file_survives_fast_forward() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("new.txt", "n\n");
    let tip = t.commit_all("feature");
    t.ok(&["checkout", "main"]);
    t.write("common.txt", "my local work\n");
    t.ok(&["merge", "feature"]);
    assert_eq!(t.read("new.txt"), "n\n");
    assert_eq!(t.read("common.txt"), "my local work\n");
    let st = t.ok(&["status", "-s"]);
    assert!(st.contains(" M common.txt"), "{st}");
    let log = t.ok(&["log", "-n", "1"]);
    assert!(log.contains(&tip[..12]), "{log}");
}

#[test]
fn local_edit_on_untouched_file_survives_three_way_merge() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("f.txt", "1\n2\nT\n");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("ours.txt", "o\n");
    t.commit_all("ours");
    t.write("common.txt", "my local work\n");
    t.ok(&["merge", "feature"]);
    assert_eq!(t.read("f.txt"), "1\n2\nT\n");
    assert_eq!(t.read("common.txt"), "my local work\n");
    // the merge commit records the committed version, the edit stays uncommitted
    assert_eq!(t.ok(&["show", "HEAD:common.txt"]), "c\n");
    assert!(t.ok(&["status", "-s"]).contains(" M common.txt"));
}

#[test]
fn local_edit_on_a_file_the_merge_changes_is_refused_untouched() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("f.txt", "1\n2\nT\n");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("ours.txt", "o\n");
    t.commit_all("ours");
    let head = t.head_raw();
    t.write("f.txt", "my local work\n");
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stderr.contains("local changes"), "{}", o.stderr);
    assert!(o.stderr.contains("f.txt"), "{}", o.stderr);
    assert_eq!(t.read("f.txt"), "my local work\n");
    assert_eq!(t.head_raw(), head);
    assert!(!t.exists(".fullrepo/MERGE_STATE"));
}

/// A conflicted merge is undone by `merge --abort`, which resets every tracked file, so it
/// must not start while there are local edits anywhere.
#[test]
fn conflicting_merge_with_unrelated_local_edit_is_refused() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("f.txt", "1\n2\nTHEIRS\n");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("f.txt", "1\n2\nOURS\n");
    t.commit_all("ours");
    t.write("common.txt", "my local work\n");
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stderr.contains("common.txt"), "{}", o.stderr);
    assert_eq!(t.read("common.txt"), "my local work\n");
    assert_eq!(t.read("f.txt"), "1\n2\nOURS\n");
    assert!(!t.exists(".fullrepo/MERGE_STATE"));
}

/// Staged changes would end up in the merge commit, so a three-way merge refuses them.
#[test]
fn staged_change_blocks_three_way_merge() {
    let t = TestRepo::new();
    diverge(&t);
    t.write("f.txt", "1\n2\nT\n");
    t.commit_all("theirs");
    t.ok(&["checkout", "main"]);
    t.write("ours.txt", "o\n");
    t.commit_all("ours");
    t.write("common.txt", "staged\n");
    t.ok(&["add", "common.txt"]);
    let o = t.fails(&["merge", "feature"], 1);
    assert!(o.stderr.contains("common.txt"), "{}", o.stderr);
    assert!(!t.exists(".fullrepo/MERGE_STATE"));
}
