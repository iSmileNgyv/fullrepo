mod common;

use common::TestRepo;
use serde_json::{json, Value};

fn changes(repo: &TestRepo) -> Value {
    serde_json::from_str(&repo.ok(&["changes", "--json"])).unwrap()
}

fn journal(repo: &TestRepo) -> Vec<Value> {
    serde_json::from_str(&repo.ok(&["undo", "--list", "--json"])).unwrap()
}

#[test]
fn save_all_paths_noop_and_empty_message() {
    let repo = TestRepo::new();
    repo.write(".fullrepoignore", "*.tmp\n");
    repo.write("keep.txt", "first\n");
    repo.write("ignore.tmp", "ignored\n");
    let output = repo.ok(&["save", "initial"]);
    assert!(output.contains("on main: initial (2 files)"));
    assert_eq!(journal(&repo).len(), 1);
    assert_eq!(journal(&repo)[0]["kind"], "save");
    assert!(!repo.commit_json(&repo.head_id())["files"]
        .as_object()
        .unwrap()
        .contains_key("ignore.tmp"));

    let head = repo.head_id();
    assert_eq!(repo.ok(&["save", "-m", "empty"]), "Nothing to save\n");
    assert_eq!(repo.head_id(), head);
    assert_eq!(journal(&repo).len(), 1);
    assert!(repo.fails(&["save", "  "], 2).stderr.contains("empty"));
    repo.fails(&["save", "-m", ""], 2);

    repo.write("keep.txt", "second\n");
    repo.write("another.txt", "untracked\n");
    assert!(repo
        .ok(&["save", "-m", "only keep", "keep.txt"])
        .contains("(1 files)"));
    assert_eq!(changes(&repo)["untracked"], json!(["another.txt"]));
    assert!(repo
        .ok(&["save", "another", "another.txt"])
        .contains("(1 files)"));
    repo.rm("keep.txt");
    assert!(repo.ok(&["save", "deletion"]).contains("(1 files)"));
    assert_eq!(repo.status_short(), "");
}

#[test]
fn changes_json_groups_paths_and_redacts_task() {
    let repo = TestRepo::new();
    assert_eq!(
        changes(&repo),
        json!({
            "branch": "main", "head": null, "upstream": null, "staged": [], "modified": [],
            "deleted": [], "untracked": [], "conflicted": [], "stashes": 0, "task": null,
        })
    );
    assert!(repo.ok(&["changes"]).contains("Nothing changed on main"));
    repo.write("sub/modify", "base");
    repo.write("sub/delete", "base");
    let base = repo.commit_all("base");
    repo.write(".fullrepo/refs/remotes/origin/main", base);
    repo.write("local", "ahead");
    repo.ok(&["save", "ahead"]);
    repo.write("sub/modify", "modified");
    repo.rm("sub/delete");
    repo.write("sub/stage", "staged");
    repo.ok(&["add", "sub/stage"]);
    repo.write("sub/untracked", "untracked");
    repo.write(
        ".fullrepo/task.json",
        r#"{"taskRef":"ABC-1","branch":"ai/ABC-1","token":"secret-token"}"#,
    );
    let result: Value =
        serde_json::from_str(&repo.run_in(&repo.p("sub"), &["changes", "--json"]).stdout).unwrap();
    assert_eq!(result["modified"], json!(["sub/modify"]));
    assert_eq!(result["deleted"], json!(["sub/delete"]));
    assert_eq!(result["staged"], json!(["sub/stage"]));
    assert_eq!(result["untracked"], json!(["sub/untracked"]));
    assert_eq!(result["upstream"], json!({"ahead": 1, "behind": 0}));
    assert_eq!(
        result["task"],
        json!({"taskRef": "ABC-1", "branch": "ai/ABC-1"})
    );
    assert!(!repo.ok(&["changes"]).contains("secret-token"));
}

#[test]
fn save_refuses_conflicts_and_changes_reports_them() {
    let repo = TestRepo::new();
    repo.write("conflict", "base\n");
    repo.ok(&["save", "base"]);
    repo.ok(&["checkout", "-b", "feature"]);
    repo.write("conflict", "theirs\n");
    repo.ok(&["save", "theirs"]);
    repo.ok(&["checkout", "main"]);
    repo.write("conflict", "ours\n");
    repo.ok(&["save", "ours"]);
    repo.fails(&["merge", "feature"], 1);
    assert_eq!(changes(&repo)["conflicted"], json!(["conflict"]));
    let journal_before = journal(&repo);
    let err = repo.fails(&["save", "attempt"], 1);
    assert!(err
        .stderr
        .contains("cannot commit: unresolved merge conflicts"));
    assert!(err.stderr.contains("hint:"));
    assert_eq!(journal(&repo), journal_before);
    repo.ok(&["undo"]);
    assert_eq!(repo.read("conflict"), "ours\n");
    assert_eq!(changes(&repo)["conflicted"], json!([]));
    repo.ok(&["undo"]);
    assert_eq!(changes(&repo)["conflicted"], json!(["conflict"]));
}

#[test]
fn undo_commit_restores_exact_index_and_undo_can_be_undone() {
    let repo = TestRepo::new();
    repo.write("a", "staged");
    repo.ok(&["add", "a"]);
    let index = repo.read(".fullrepo/index.json");
    let tip = repo.ok(&["commit", "-m", "first"]);
    assert!(!tip.is_empty());
    let head = repo.head_id();
    let undone: Value = serde_json::from_str(&repo.ok(&["undo", "--json"])).unwrap();
    assert_eq!(undone["undone"]["kind"], "commit");
    assert_eq!(repo.head_id(), "");
    assert_eq!(repo.read(".fullrepo/index.json"), index);
    assert_eq!(repo.read("a"), "staged");
    assert_eq!(changes(&repo)["staged"], json!(["a"]));
    assert!(repo.ok(&["reflog"]).contains(&head[..12]));
    assert!(repo.ok(&["undo"]).contains("Undid undo"));
    assert_eq!(repo.head_id(), head);
    assert_eq!(repo.status_short(), "");
}

#[test]
fn undo_save_unstages_without_losing_worktree_edits() {
    let repo = TestRepo::new();
    repo.write("file", "base");
    repo.ok(&["save", "base"]);
    let base = repo.head_id();
    repo.write("file", "edited");
    repo.write("new", "new");
    repo.ok(&["save", "changes"]);
    repo.write("unrelated", "untouched");
    repo.ok(&["undo"]);
    assert_eq!(repo.head_id(), base);
    assert_eq!(repo.read("file"), "edited");
    assert_eq!(changes(&repo)["staged"], json!([]));
    assert_eq!(changes(&repo)["modified"], json!(["file"]));
    assert_eq!(changes(&repo)["untracked"], json!(["new", "unrelated"]));
}

#[test]
fn undo_merge_and_checkout_preserve_unrelated_files() {
    let repo = TestRepo::new();
    repo.write("base", "base");
    let base = repo.commit_all("base");
    repo.ok(&["checkout", "-b", "feature"]);
    repo.write("theirs", "theirs");
    let theirs = repo.commit_all("theirs");
    repo.ok(&["checkout", "main"]);
    repo.write("ours", "ours");
    let ours = repo.commit_all("ours");
    repo.ok(&["merge", "feature"]);
    repo.write("base", "unrelated edit");
    assert!(repo.ok(&["undo"]).contains("Undid merge"));
    assert_eq!(repo.head_id(), ours);
    assert!(!repo.exists("theirs"));
    assert_eq!(repo.read("base"), "unrelated edit");
    repo.ok(&["checkout", "feature"]);
    assert_eq!(repo.head_id(), theirs);
    repo.ok(&["undo"]);
    assert_eq!(repo.head_raw(), "ref: refs/heads/main");
    assert_eq!(repo.head_id(), ours);
    assert!(!repo.exists("theirs"));
    assert_eq!(repo.read("ours"), "ours");
    assert_eq!(repo.read("base"), "unrelated edit");
    assert_ne!(base, ours);
}

#[test]
fn undo_hard_reset_restores_staged_and_unstaged_states() {
    let repo = TestRepo::new();
    repo.write("file", "one");
    let first = repo.commit_all("first");
    repo.write("file", "two");
    let second = repo.commit_all("second");
    repo.write("file", "staged");
    repo.ok(&["add", "file"]);
    let index = repo.read(".fullrepo/index.json");
    repo.write("file", "unstaged");
    repo.ok(&["reset", "--hard", &first]);
    assert_eq!(repo.read("file"), "one");
    repo.write("file", "new local change");
    let refusal = repo.fails(&["undo"], 1);
    assert!(refusal.stderr.contains("file"));
    assert_eq!(repo.head_id(), first);
    assert_eq!(repo.read("file"), "new local change");
    repo.ok(&["undo", "--force"]);
    assert_eq!(repo.head_id(), second);
    assert_eq!(repo.read("file"), "unstaged");
    assert_eq!(repo.read(".fullrepo/index.json"), index);
    repo.ok(&["undo"]);
    assert_eq!(repo.read("file"), "new local change");
}

#[test]
fn undo_branch_delete_and_stash_push_pop() {
    let repo = TestRepo::new();
    repo.write("file", "base");
    let tip = repo.commit_all("base");
    repo.ok(&["branch", "feature"]);
    repo.ok(&["branch", "-d", "feature"]);
    assert!(!repo.exists(".fullrepo/refs/heads/feature"));
    repo.ok(&["undo"]);
    assert_eq!(repo.read(".fullrepo/refs/heads/feature"), tip);

    repo.write("file", "staged");
    repo.ok(&["add", "file"]);
    repo.write("file", "unstaged");
    repo.ok(&["stash", "push"]);
    assert_eq!(changes(&repo)["stashes"], 1);
    assert_eq!(repo.read("file"), "base");
    repo.ok(&["undo"]);
    assert_eq!(repo.read("file"), "unstaged");
    assert_eq!(changes(&repo)["staged"], json!(["file"]));
    assert_eq!(changes(&repo)["stashes"], 0);
    repo.ok(&["undo"]);
    repo.ok(&["stash", "pop"]);
    assert_eq!(repo.read("file"), "unstaged");
    repo.ok(&["undo"]);
    assert_eq!(repo.read("file"), "base");
    assert_eq!(changes(&repo)["stashes"], 1);
}

#[test]
fn pushed_commit_refuses_even_if_origin_has_a_descendant() {
    let repo = TestRepo::new();
    repo.write("file", "base");
    let base = repo.commit_all("base");
    repo.write("file", "saved");
    repo.ok(&["save", "target"]);
    let target = repo.head_id();
    let local = fullrepo_core::Repository::open(&repo.path()).unwrap();
    let mut descendant = local.read_commit(&target).unwrap();
    descendant.id = "pushed-descendant".into();
    descendant.parent = Some(target.clone());
    local.write_commit(&descendant).unwrap();
    repo.write(".fullrepo/refs/remotes/origin/main", descendant.id);
    let failure = repo.fails(&["undo", "--force", "--json"], 1);
    assert!(failure.stdout.is_empty());
    assert!(failure
        .stderr
        .contains("hint: already pushed; make a new commit that reverts it"));
    assert_eq!(repo.head_id(), target);
    assert_ne!(base, target);
}

#[test]
fn journal_retains_fifty_pairs_and_lists_ten() {
    let repo = TestRepo::new();
    for index in 1..=54 {
        repo.write("file", index.to_string());
        repo.ok(&["add", "file"]);
    }
    let entries = journal(&repo);
    assert_eq!(entries.len(), 10);
    assert_eq!(entries[0]["id"], 54);
    assert_eq!(entries[9]["id"], 45);
    for suffix in ["json", "index"] {
        let journal = repo.p(".fullrepo/oplog");
        for id in 1..=54 {
            assert_eq!(journal.join(format!("{id}.{suffix}")).exists(), id > 4);
        }
    }
}

#[test]
fn changes_fetch_uses_remote_configuration_and_keeps_stdout_clean_on_error() {
    let repo = TestRepo::new();
    let failure = repo.fails(&["changes", "--fetch", "--json"], 1);
    assert!(failure.stdout.is_empty());
    assert!(failure.stderr.contains("no remote"));
    assert!(failure.stderr.contains("hint:"));
    assert!(journal(&repo).is_empty());
}

#[test]
fn undo_does_not_treat_an_already_remote_merge_parent_as_a_pushed_merge() {
    let repo = TestRepo::new();
    repo.write("base", "base");
    repo.ok(&["save", "base"]);
    repo.ok(&["checkout", "-b", "feature"]);
    repo.write("theirs", "theirs");
    repo.ok(&["save", "theirs"]);
    repo.write(".fullrepo/refs/remotes/origin/main", repo.head_id());
    repo.ok(&["checkout", "main"]);
    repo.write("ours", "ours");
    repo.ok(&["save", "ours"]);
    let ours = repo.head_id();
    repo.ok(&["merge", "feature"]);
    repo.ok(&["undo"]);
    assert_eq!(repo.head_id(), ours);
    assert!(!repo.exists("theirs"));
}

#[test]
fn undo_file_directory_transition_refuses_to_remove_untracked_files() {
    let repo = TestRepo::new();
    repo.write("node", "file");
    repo.ok(&["save", "file"]);
    repo.ok(&["checkout", "-b", "directory"]);
    repo.ok(&["rm", "node"]);
    repo.write("node/tracked", "child");
    repo.ok(&["save", "directory"]);
    repo.ok(&["checkout", "main"]);
    repo.ok(&["checkout", "directory"]);
    repo.write("node/untracked", "preserve");
    repo.fails(&["undo", "--force"], 1);
    assert_eq!(repo.read("node/untracked"), "preserve");
    assert_eq!(repo.read("node/tracked"), "child");
    assert_eq!(repo.head_raw(), "ref: refs/heads/directory");
    repo.rm("node/untracked");
    repo.ok(&["undo"]);
    assert_eq!(repo.read("node"), "file");
    repo.ok(&["undo"]);
    assert_eq!(repo.read("node/tracked"), "child");
}
