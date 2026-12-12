mod common;

use common::TestRepo;

#[test]
fn exit_codes() {
    let t = TestRepo::bare();
    let o = t.fails(&["status"], 128);
    assert!(o
        .stderr
        .contains("fatal: not a fullrepo repository (or any parent): .fullrepo"));
    t.fails(&["no-such-command"], 2);
    t.ok(&["init"]);
    t.fails(&["init"], 1);
    // network commands: missing arguments are usage errors, missing remote config fails
    for c in ["clone", "revert", "remote-config"] {
        t.fails(&[c], 2);
    }
    for c in [
        "fetch",
        "pull",
        "push",
        "remote-handshake",
        "login",
        "logout",
    ] {
        let o = t.fails(&[c], 1);
        assert!(
            o.stderr.contains("no remote configured"),
            "{c}: {}",
            o.stderr
        );
    }
    let o = t.fails(&["remote-config", "--url", "ftp://x", "--repo", "r"], 1);
    assert!(o.stderr.contains("invalid server URL"), "{}", o.stderr);
    t.ok(&[
        "remote-config",
        "--url",
        "http://localhost:1/",
        "--repo",
        "demo",
    ]);
    let rc: serde_json::Value = serde_json::from_str(&t.read(".fullrepo/remote.json")).unwrap();
    assert_eq!(rc["baseUrl"], "http://localhost:1");
    assert_eq!(rc["repoKey"], "demo");
}

#[test]
fn init_layout() {
    let t = TestRepo::new();
    assert_eq!(t.read(".fullrepo/HEAD"), "ref: refs/heads/main");
    assert_eq!(t.read(".fullrepo/refs/heads/main"), "");
    assert!(t.read(".fullrepo/config").contains("default_branch=main"));
    assert!(t.p(".fullrepo/objects").is_dir());
    assert!(t.p(".fullrepo/commits").is_dir());
    let t2 = TestRepo::bare();
    t2.ok(&["init", "sub/dir"]);
    assert!(t2.p("sub/dir/.fullrepo/HEAD").is_file());
}

#[test]
fn add_commit_status_cycle() {
    let t = TestRepo::new();
    t.write("a.txt", "hello\n");
    t.write("dir/b.txt", "b\n");
    assert_eq!(t.status_short(), "?? a.txt\n?? dir/b.txt\n");
    t.ok(&["add", "."]);
    assert_eq!(t.status_short(), "A  a.txt\nA  dir/b.txt\n");
    let out = t.ok(&["commit", "-m", "first"]);
    assert!(out.contains("(root-commit)"));
    assert_eq!(t.status_short(), "");
    assert!(t
        .ok(&["status"])
        .contains("nothing to commit, working tree clean"));
    // nothing to commit
    let o = t.fails(&["commit", "-m", "again"], 1);
    assert!(o.stderr.contains("nothing to commit"));
    t.ok(&["commit", "-m", "empty", "--allow-empty"]);
    // modify, delete, add
    t.write("a.txt", "hello world\n");
    t.rm("dir/b.txt");
    t.write("c.txt", "c");
    assert_eq!(t.status_short(), " M a.txt\n D dir/b.txt\n?? c.txt\n");
    t.ok(&["add", "dir"]); // stages the deletion under the directory
    assert_eq!(t.status_short(), " M a.txt\nD  dir/b.txt\n?? c.txt\n");
    t.ok(&["add", "-A"]);
    assert_eq!(t.status_short(), "M  a.txt\nA  c.txt\nD  dir/b.txt\n");
    let id = t.commit_all("second");
    let c = t.commit_json(&id);
    assert_eq!(c["id"], id.as_str());
    assert_eq!(c["files"].as_object().unwrap().len(), 2);
    assert_eq!(c["branch"], "main");
}

#[test]
fn canonical_commit_ids() {
    let t = TestRepo::new();
    t.write("a.txt", "x");
    let id = t.commit_all("m");
    let c = t.commit_json(&id);
    // Recompute: {"parent":…,"mergeParent":…,"message":…,"timestamp":…,"files":{…}}
    let mut s = String::from("{\"parent\":null,\"mergeParent\":null,\"message\":");
    s.push_str(&serde_json::to_string(&c["message"]).unwrap());
    s.push_str(",\"timestamp\":");
    s.push_str(&serde_json::to_string(&c["timestamp"]).unwrap());
    s.push_str(",\"files\":");
    s.push_str(&serde_json::to_string(&c["files"]).unwrap());
    s.push('}');
    assert_eq!(fullrepo_core::oid::sha256_hex(s.as_bytes()), id);
    let ts = c["timestamp"].as_str().unwrap();
    assert_eq!(ts.len(), 24);
    assert!(ts.ends_with('Z'));
}

#[test]
fn paths_relative_to_cwd() {
    let t = TestRepo::new();
    t.write("sub/x.txt", "x");
    t.write("y.txt", "y");
    let sub = t.p("sub");
    let o = t.run_in(&sub, &["add", "x.txt"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let o = t.run_in(&sub, &["add", "../y.txt"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let o = t.run_in(&sub, &["status", "-s"]);
    assert_eq!(o.stdout, "A  x.txt\nA  ../y.txt\n");
    let o = t.run_in(&sub, &["add", "../../outside"]);
    assert_eq!(o.code, 1);
    let o = t.run_in(&sub, &["add", "../.fullrepo/HEAD"]);
    assert_eq!(o.code, 1);
}

#[test]
fn ignore_rules() {
    let t = TestRepo::new();
    t.write(".fullrepoignore", "*.log\n!keep.log\nbuild/\n/root-only\n");
    t.write("a.log", "x");
    t.write("keep.log", "x");
    t.write("build/out/z.o", "x");
    t.write("root-only", "x");
    t.write("sub/root-only", "x");
    t.write("sub/.fullrepoignore", "local\n");
    t.write("sub/local", "x");
    assert_eq!(
        t.status_short(),
        "?? .fullrepoignore\n?? keep.log\n?? sub/.fullrepoignore\n?? sub/root-only\n"
    );
    t.ok(&["add", "-A"]);
    let o = t.fails(&["add", "a.log"], 1);
    assert!(o.stderr.contains("ignored"));
    t.ok(&["add", "-f", "a.log"]);
    t.ok(&["commit", "-m", "m"]);
    // tracked files stay tracked although ignored
    t.write("a.log", "changed");
    assert_eq!(t.status_short(), " M a.log\n");
    t.ok(&["add", "-A"]);
    assert_eq!(t.status_short(), "M  a.log\n");
}

#[test]
fn lock_fails_fast() {
    let t = TestRepo::new();
    t.write("a", "a");
    t.write(".fullrepo/index.lock", "");
    let o = t.fails(&["add", "a"], 1);
    assert!(o
        .stderr
        .contains("another fullrepo process is running (.fullrepo/index.lock exists)"));
    // status still works (read-only, skips refresh)
    t.ok(&["status"]);
    std::fs::remove_file(t.p(".fullrepo/index.lock")).unwrap();
    t.ok(&["add", "a"]);
    assert!(
        !t.exists(".fullrepo/index.lock"),
        "lock removed after command"
    );
    // lock removed also on error paths
    t.fails(&["add", "missing-file"], 1);
    assert!(!t.exists(".fullrepo/index.lock"));
}

#[test]
fn rm_and_restore() {
    let t = TestRepo::new();
    t.write("a", "a\n");
    t.write("d/b", "b\n");
    t.commit_all("one");
    t.write("a", "changed\n");
    let o = t.fails(&["rm", "a"], 1);
    assert!(o.stderr.contains("local modifications"));
    t.ok(&["restore", "a"]);
    assert_eq!(t.read("a"), "a\n");
    t.fails(&["rm", "d"], 1); // needs -r
    t.ok(&["rm", "-r", "d"]);
    assert!(!t.exists("d/b"));
    assert!(!t.exists("d"), "empty dir pruned");
    t.ok(&["rm", "--cached", "a"]);
    assert!(t.exists("a"));
    assert_eq!(t.status_short(), "D  a\nD  d/b\n?? a\n");
    t.ok(&["restore", "--staged", "a", "d"]);
    assert_eq!(t.status_short(), " D d/b\n");
    t.ok(&["restore", "d"]);
    assert_eq!(t.read("d/b"), "b\n");
    assert_eq!(t.status_short(), "");
}

#[test]
fn diff_output() {
    let t = TestRepo::new();
    t.write("f.txt", "1\n2\n3\n4\n5\n6\n7\n8\n");
    t.write("bin", b"\x00\x01");
    t.commit_all("one");
    t.write("f.txt", "1\n2\n3\n4\nFIVE\n6\n7\n8\n");
    t.write("bin", b"\x00\x02");
    let d = t.ok(&["diff"]);
    assert!(d.contains("--- a/f.txt\n+++ b/f.txt\n@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+FIVE\n 6\n"));
    assert!(d.contains("Binary files differ"));
    assert_eq!(t.ok(&["diff", "--staged"]), "");
    t.ok(&["add", "f.txt"]);
    let d = t.ok(&["diff", "--staged"]);
    assert!(d.contains("+FIVE"));
    assert!(!t.ok(&["diff", "f.txt"]).contains("FIVE"));
}

#[test]
fn log_walks_and_filters() {
    let t = TestRepo::new();
    t.write("a", "1");
    let c1 = t.commit_all("c1");
    t.write("b", "1");
    let c2 = t.commit_all("c2");
    t.write("a", "2");
    let c3 = t.commit_all("c3");
    let o = t.ok(&["log", "--oneline"]);
    let lines: Vec<&str> = o.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with(&c3[..12]) && lines[2].starts_with(&c1[..12]));
    let o = t.ok(&["log", "--oneline", "a"]);
    assert_eq!(o.lines().count(), 2);
    assert!(!o.contains(&c2[..12]));
    assert_eq!(t.ok(&["log", "-n", "1", "--oneline"]).lines().count(), 1);
    assert!(t
        .ok(&["log", "-r", "HEAD~1", "--oneline"])
        .starts_with(&c2[..12]));
}

#[test]
fn revisions() {
    let t = TestRepo::new();
    t.write("a", "1");
    let c1 = t.commit_all("c1");
    t.write("a", "2");
    let c2 = t.commit_all("c2");
    t.write("a", "3");
    t.commit_all("c3");
    t.ok(&["branch", "x", "HEAD~2"]);
    assert_eq!(t.read(".fullrepo/refs/heads/x"), c1);
    t.ok(&["branch", "y", "HEAD^"]);
    assert_eq!(t.read(".fullrepo/refs/heads/y"), c2);
    t.ok(&["branch", "z", &c2[..8]]);
    assert_eq!(t.read(".fullrepo/refs/heads/z"), c2);
    t.fails(&["branch", "w", "abc"], 1); // too short / unknown
    t.fails(&["branch", "w", "HEAD~9"], 1);
    t.fails(&["branch", "w", "nope"], 1);
    t.fails(&["branch", "bad..name"], 1);
}

#[test]
fn branch_management() {
    let t = TestRepo::new();
    t.write("a", "1");
    t.commit_all("c1");
    t.ok(&["branch", "feature/x"]);
    assert!(t.p(".fullrepo/refs/heads/feature/x").is_file());
    t.ok(&["checkout", "feature/x"]);
    t.write("b", "1");
    t.commit_all("on feature");
    t.ok(&["checkout", "main"]);
    let o = t.fails(&["branch", "-d", "feature/x"], 1);
    assert!(o.stderr.contains("not fully merged"));
    t.ok(&["branch", "-D", "feature/x"]);
    assert!(
        !t.p(".fullrepo/refs/heads/feature").exists(),
        "empty ref dir pruned"
    );
    t.ok(&["branch", "tmp"]);
    t.ok(&["branch", "-d", "tmp"]); // merged → fine
    t.fails(&["branch", "-d", "main"], 1); // current
    t.ok(&["branch", "-m", "main", "trunk"]);
    assert_eq!(t.head_raw(), "ref: refs/heads/trunk");
    let list = t.ok(&["branch"]);
    assert!(list.contains("* trunk"));
    t.write(".fullrepo/refs/remotes/origin/main", t.head_id());
    assert!(t.ok(&["branch", "-r"]).contains("origin/main"));
    assert!(t.ok(&["branch", "-a"]).contains("remotes/origin/main"));
    assert!(t
        .ok(&["log", "-r", "origin/main", "--oneline"])
        .contains("c1"));
}

#[test]
fn reset_modes() {
    let t = TestRepo::new();
    t.write("a", "1");
    let c1 = t.commit_all("c1");
    t.write("a", "2");
    t.write("b", "new");
    t.commit_all("c2");
    t.write("untracked", "keep me");
    t.ok(&["reset", "--soft", "HEAD~1"]);
    assert_eq!(t.head_id(), c1);
    assert_eq!(t.status_short(), "M  a\nA  b\n?? untracked\n");
    t.ok(&["reset", &c1]);
    assert_eq!(t.status_short(), " M a\n?? b\n?? untracked\n");
    t.ok(&["add", "-A"]);
    t.ok(&["reset", "--hard", "HEAD"]);
    assert_eq!(t.read("a"), "1");
    assert!(!t.exists("b"), "tracked (staged) file removed by --hard");
    assert!(
        !t.exists("untracked"),
        "staged untracked file was tracked → removed"
    );
    t.write("u2", "keep");
    t.ok(&["reset", "--hard"]);
    assert_eq!(t.read("u2"), "keep", "--hard never deletes untracked files");
    let r = t.ok(&["reflog"]);
    assert!(r.contains("reset: moving to"));
}

#[test]
fn fsck_detects_corruption() {
    let t = TestRepo::new();
    t.write("a", "content");
    t.commit_all("c1");
    let out = t.ok(&["fsck"]);
    assert!(out.contains("checked 1 commit(s), 1 blob(s)"));
    let id = fullrepo_core::ObjectId::hash_bytes(b"content").to_hex();
    let p = format!(".fullrepo/objects/{}/{}", &id[..2], &id[2..]);
    t.write(&p, "tampered");
    let o = t.fails(&["fsck"], 1);
    assert!(o.stdout.contains("corrupted"));
    t.rm(&p);
    let o = t.fails(&["fsck"], 1);
    assert!(o.stdout.contains("missing blob"));
}

#[test]
fn fsck_reports_dangling_from_reflog() {
    let t = TestRepo::new();
    t.write("a", "1");
    t.commit_all("c1");
    t.write("a", "2");
    let c2 = t.commit_all("c2");
    t.ok(&["reset", "--hard", "HEAD~1"]);
    let out = t.ok(&["fsck"]);
    assert!(out.contains(&format!("dangling commit {c2}")), "{out}");
}

#[test]
fn reflog_output() {
    let t = TestRepo::new();
    t.write("a", "1");
    t.commit_all("c1");
    t.ok(&["checkout", "-b", "f"]);
    let r = t.ok(&["reflog"]);
    assert!(r
        .lines()
        .next()
        .unwrap()
        .contains("HEAD@{0}: checkout: moving from main to f"));
    let r = t.ok(&["reflog", "-b", "main"]);
    assert!(r.contains("commit: (initial) c1"));
    assert_eq!(t.ok(&["reflog", "-n", "1"]).lines().count(), 1);
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_tracked() {
    let t = TestRepo::new();
    t.write("real", "x");
    std::os::unix::fs::symlink("real", t.p("link")).unwrap();
    assert_eq!(t.status_short(), "?? real\n");
    assert!(t.ok(&["status", "-v"]).contains("not a regular file: link"));
    t.fails(&["add", "link"], 1);
    t.ok(&["add", "-A"]);
    assert_eq!(t.status_short(), "A  real\n");
}

#[test]
fn settings_directory_is_not_a_repository() {
    // `~/.fullrepo` holds credentials and update settings only; below it, fr reports "not a
    // repository" instead of "corrupted repository: .fullrepo/HEAD is missing".
    let t = TestRepo::bare();
    t.write(".fullrepo/credentials.json", "{}");
    t.write("project/file.txt", "x");
    let o = t.run_in(&t.p("project"), &["status"]);
    assert_eq!(o.code, 128, "{}", o.stderr);
    assert!(o.stderr.contains("not a fullrepo repository"), "{}", o.stderr);
    // A real repository below it is still found.
    t.run_in(&t.p("project"), &["init"]);
    let o = t.run_in(&t.p("project"), &["status"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
}
