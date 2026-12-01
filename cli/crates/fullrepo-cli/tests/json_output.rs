//! Machine-readable output used by editor integrations (`--json`, `show`, `stash`).

mod common;

use common::TestRepo;
use serde_json::{json, Value};

fn j(t: &TestRepo, args: &[&str]) -> Value {
    let out = t.ok(args);
    assert_eq!(out.lines().count(), 1, "one JSON document expected: {out}");
    serde_json::from_str(&out).unwrap()
}

#[test]
fn status_json_shape_and_kinds() {
    let t = TestRepo::new();
    // unborn branch
    let v = j(&t, &["status", "--json"]);
    assert_eq!(v["branch"], "main");
    assert_eq!(v["root"], t.path().to_str().unwrap());
    assert!(v["head"].is_null() && v["upstream"].is_null() && v["merge"].is_null());

    t.write("a.txt", "a\n");
    t.write("dir/b.txt", "b\n");
    t.write("skip.log", "x");
    t.write(".fullrepoignore", "*.log\n");
    t.ok(&["add", "a.txt", "dir/b.txt"]);
    t.ok(&["commit", "-m", "one"]);
    t.write("a.txt", "a2\n");
    t.write("dir/b.txt", "b2\n");
    t.write("new.txt", "n");
    t.ok(&["add", "dir/b.txt", "new.txt"]);
    t.write("dir/b.txt", "b3\n");
    t.rm("a.txt");
    let v = j(&t, &["status", "--json"]);
    assert_eq!(v["head"], t.head_id());
    assert_eq!(
        v["staged"],
        json!([
            {"path": "dir/b.txt", "kind": "modified"},
            {"path": "new.txt", "kind": "added"}
        ])
    );
    assert_eq!(
        v["unstaged"],
        json!([
            {"path": "a.txt", "kind": "deleted"},
            {"path": "dir/b.txt", "kind": "modified"}
        ])
    );
    // ignore rules are applied by the CLI; .fullrepoignore itself is untracked
    assert_eq!(v["untracked"], json!([".fullrepoignore"]));

    // paths are repo-root relative even from a subdirectory
    let o = t.run_in(&t.p("dir"), &["status", "--json"]);
    assert_eq!(o.code, 0);
    let w: Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(w, v);

    // detached HEAD: branch is null
    let id = t.head_id();
    t.ok(&["checkout", "-f", &id]);
    let v = j(&t, &["status", "--json"]);
    assert!(v["branch"].is_null());
    assert_eq!(v["head"], id);
}

#[test]
fn status_json_upstream_ahead_behind() {
    let t = TestRepo::new();
    t.write("a", "1");
    let c1 = t.commit_all("one");
    t.write("a", "2");
    let c2 = t.commit_all("two");
    t.write("a", "3");
    t.commit_all("three");
    // pretend origin/main is at c1 (behind nothing, local ahead by 2)
    t.write(".fullrepo/refs/remotes/origin/main", &c1);
    let v = j(&t, &["status", "--json"]);
    assert_eq!(
        v["upstream"],
        json!({"name": "origin/main", "commit": c1, "ahead": 2, "behind": 0})
    );
    t.write(".fullrepo/refs/remotes/origin/main", &c2);
    let v = j(&t, &["status", "--json"]);
    assert_eq!(v["upstream"]["ahead"], 1);
}

#[test]
fn status_json_merge_in_progress() {
    let t = TestRepo::new();
    t.write("f.txt", "base\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "other"]);
    t.write("f.txt", "other\n");
    t.write("o.txt", "o\n");
    t.commit_all("other change");
    t.ok(&["checkout", "main"]);
    t.write("f.txt", "main\n");
    t.commit_all("main change");
    t.fails(&["merge", "other"], 1);
    let v = j(&t, &["status", "--json"]);
    assert_eq!(v["merge"]["theirs"], "other");
    assert_eq!(v["merge"]["conflicts"], json!(["f.txt"]));
    assert!(v["merge"]["message"].is_string());
    // conflicted path is reported only under merge.conflicts
    assert!(!v["unstaged"].to_string().contains("f.txt"));
    assert!(!v["staged"].to_string().contains("f.txt"));
}

#[test]
fn log_json_variants() {
    let t = TestRepo::new();
    let empty = j(&t, &["log", "--json"]);
    assert_eq!(empty, json!([]));
    t.write("a.txt", "a\n");
    t.write("b.txt", "b\n");
    let c1 = t.commit_all("first\n\nbody");
    t.write("a.txt", "a2\n");
    let c2 = t.commit_all("second");
    t.ok(&["checkout", "-b", "side"]);
    t.write("c.txt", "c");
    let c3 = t.commit_all("side");
    t.ok(&["checkout", "main"]);

    let v = j(&t, &["log", "--json"]);
    let ids: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![c2.as_str(), c1.as_str()]);
    assert_eq!(v[0]["parents"], json!([c1]));
    assert_eq!(v[1]["parents"], json!([]));
    assert_eq!(v[1]["message"], "first\n\nbody");
    assert!(v[0].get("files").is_none());
    assert!(v[0]["timestamp"].as_str().unwrap().ends_with('Z'));

    let v = j(&t, &["log", "--json", "-n", "1"]);
    assert_eq!(v.as_array().unwrap().len(), 1);

    let v = j(&t, &["log", "--json", "--all"]);
    assert_eq!(v.as_array().unwrap().len(), 3);
    assert!(v.to_string().contains(&c3));

    // file history with change kinds
    let v = j(&t, &["log", "--json", "--stat", "a.txt"]);
    let a = v.as_array().unwrap();
    assert_eq!(a.len(), 2);
    assert_eq!(
        a[0]["files"],
        json!([{"path":"a.txt","kind":"modified","binary":false,"insertions":1,"deletions":1}])
    );
    assert_eq!(a[1]["files"][0]["kind"], "added");
    t.fails(&["log", "--json", "--oneline"], 2);
}

#[test]
fn branch_json_lists_local_and_remote() {
    let t = TestRepo::new();
    t.write("a", "1");
    let c1 = t.commit_all("one");
    t.ok(&["branch", "feature/x"]);
    t.write(".fullrepo/refs/remotes/origin/main", &c1);
    let v = j(&t, &["branch", "--json"]);
    assert_eq!(v["current"], "main");
    assert_eq!(v["head"], c1);
    assert_eq!(
        v["branches"],
        json!([
            {"name":"feature/x","commit":c1,"current":false,"remote":false},
            {"name":"main","commit":c1,"current":true,"remote":false},
            {"name":"origin/main","commit":c1,"current":false,"remote":true},
        ])
    );
    let v = j(&t, &["branch", "--json", "-r"]);
    assert_eq!(v["branches"].as_array().unwrap().len(), 1);
    t.ok(&["checkout", &c1]);
    let v = j(&t, &["branch", "--json"]);
    assert!(v["current"].is_null());
    assert_eq!(v["head"], c1);
    t.fails(&["branch", "--json", "-d", "x"], 2);
}

#[test]
fn show_content_and_commit() {
    let t = TestRepo::new();
    t.write("a.txt", "v1\n");
    t.write("bin.dat", [0u8, 159, 146, 150, 255]);
    let c1 = t.commit_all("one");
    t.write("a.txt", "v2\n");
    t.ok(&["add", "a.txt"]);
    t.write("a.txt", "v3-worktree\n");
    assert_eq!(t.ok(&["show", "HEAD:a.txt"]), "v1\n");
    assert_eq!(t.ok(&["show", &format!("{}:a.txt", &c1[..12])]), "v1\n");
    assert_eq!(t.ok(&["show", ":a.txt"]), "v2\n");
    // raw bytes
    let o = assert_cmd::Command::cargo_bin("fullrepo")
        .unwrap()
        .current_dir(t.path())
        .args(["show", "HEAD:bin.dat"])
        .output()
        .unwrap();
    assert_eq!(o.stdout, vec![0u8, 159, 146, 150, 255]);
    // errors
    let o = t.fails(&["show", "HEAD:missing.txt"], 1);
    assert!(o.stderr.contains("does not exist"), "{}", o.stderr);
    t.fails(&["show", ":missing.txt"], 1);
    t.fails(&["show", "nosuchrev"], 1);
    t.fails(&["show", "../x:y"], 1);
    t.fails(&["show", "--json", "HEAD:a.txt"], 1);
    // commit info
    let v = j(&t, &["show", "--json", "HEAD"]);
    assert_eq!(v["id"], c1);
    assert_eq!(v["files"].as_array().unwrap().len(), 2);
    assert_eq!(
        v["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == "bin.dat")
            .unwrap()["binary"],
        true
    );
    let txt = t.ok(&["show", "HEAD"]);
    assert!(txt.contains(&format!("commit {c1}")) && txt.contains("a.txt"));
}

#[test]
fn stash_roundtrip_and_conflict() {
    let t = TestRepo::new();
    t.write("a.txt", "a\n");
    t.write("b.txt", "b\n");
    t.commit_all("one");
    t.fails(&["stash"], 1); // nothing to save
    t.fails(&["stash", "pop"], 1);
    assert_eq!(t.ok(&["stash", "list"]), "");

    t.write("a.txt", "a-unstaged\n");
    t.write("b.txt", "b-staged\n");
    t.ok(&["add", "b.txt"]);
    t.write("new.txt", "staged new\n");
    t.ok(&["add", "new.txt"]);
    t.write("untracked.txt", "u");
    t.ok(&["stash", "-m", "my work"]);
    assert_eq!(t.read("a.txt"), "a\n");
    assert_eq!(t.read("b.txt"), "b\n");
    assert!(!t.exists("new.txt"));
    assert!(t.exists("untracked.txt")); // untracked files stay
    assert_eq!(t.status_short(), "?? untracked.txt\n");
    assert_eq!(t.ok(&["stash", "list"]), "stash@{0}: On main: my work\n");

    t.ok(&["stash", "pop"]);
    assert_eq!(t.read("a.txt"), "a-unstaged\n");
    assert_eq!(t.read("b.txt"), "b-staged\n");
    assert_eq!(t.read("new.txt"), "staged new\n");
    assert_eq!(
        t.status_short(),
        " M a.txt\nM  b.txt\nA  new.txt\n?? untracked.txt\n"
    );
    assert_eq!(t.ok(&["stash", "list"]), "");

    // conflict: HEAD changed the same file after stashing -> refused, stash kept
    t.ok(&["stash", "push", "-m", "second"]);
    t.write("a.txt", "committed elsewhere\n");
    t.commit_all("moved on");
    let o = t.fails(&["stash", "pop"], 1);
    assert!(o.stderr.contains("a.txt"), "{}", o.stderr);
    assert_eq!(t.read("a.txt"), "committed elsewhere\n");
    assert_eq!(t.ok(&["stash", "list"]), "stash@{0}: On main: second\n");
    // local edits to an affected path also refuse
    t.ok(&["reset", "--hard", "HEAD~1"]);
    t.write("a.txt", "dirty\n");
    t.fails(&["stash", "pop"], 1);
    t.ok(&["checkout", "--", "a.txt"]);
    t.ok(&["stash", "pop"]);
    assert_eq!(t.read("a.txt"), "a-unstaged\n");
}
