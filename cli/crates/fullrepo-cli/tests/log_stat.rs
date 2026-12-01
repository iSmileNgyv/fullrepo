//! `log --short`, `log --stat` and the other log flags.

mod common;

use common::TestRepo;

/// root: f.txt (2 lines), bin.dat (binary), keep.txt
/// second: f.txt modified (+2 -1), bin.dat modified, n.txt added
/// third: f.txt deleted
fn history() -> (TestRepo, [String; 3]) {
    let t = TestRepo::new();
    t.write("f.txt", "a\nb\n");
    t.write("bin.dat", b"x\0y");
    t.write("keep.txt", "keep\n");
    let root = t.commit_all("root commit");
    t.write("f.txt", "a\nB\nc\n");
    t.write("bin.dat", b"x\0zz");
    t.write("dir/n.txt", "new\n");
    let second = t.commit_all("second commit");
    t.ok(&["rm", "f.txt"]);
    t.ok(&["commit", "-m", "third commit"]);
    let third = t.head_id();
    (t, [root, second, third])
}

fn short12(id: &str) -> &str {
    &id[..12]
}

#[test]
fn short_format_one_line_per_commit() {
    let (t, [root, second, third]) = history();
    let out = t.ok(&["log", "--short"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert!(
        lines[0].starts_with(&format!("{} (HEAD) ", short12(&third))),
        "{out}"
    );
    assert!(lines[0].ends_with(" third commit"));
    assert!(lines[1].starts_with(&format!("{} ", short12(&second))));
    assert!(!lines[1].contains("(HEAD)"));
    assert!(lines[2].starts_with(&format!("{} ", short12(&root))));
    // Date part: "YYYY-MM-DD HH:MM:SS"
    let date = &lines[2][13..32];
    assert_eq!(date.len(), 19);
    assert_eq!(&date[4..5], "-");
    assert_eq!(&date[10..11], " ");
    assert_eq!(&date[13..14], ":");
    let limited = t.ok(&["log", "--short", "-n", "1"]);
    assert_eq!(limited.lines().count(), 1);
}

#[test]
fn stat_added_modified_deleted_binary_and_root() {
    let (t, _) = history();
    let out = t.ok(&["log", "--stat"]);
    // third: deletion
    assert!(out.contains(" D f.txt | 3 ---\n"), "{out}");
    assert!(out.contains(" 1 file changed, 3 deletions(-)\n"), "{out}");
    // second: binary + modify + add, aligned names
    assert!(out.contains(" M bin.dat   | Bin 3 -> 4 bytes\n"), "{out}");
    assert!(out.contains(" A dir/n.txt | 1 +\n"), "{out}");
    assert!(out.contains(" M f.txt     | 3 ++-\n"), "{out}");
    assert!(
        out.contains(" 3 files changed, 3 insertions(+), 1 deletion(-)\n"),
        "{out}"
    );
    // root: everything added vs empty
    assert!(out.contains(" A bin.dat  | Bin 0 -> 3 bytes\n"), "{out}");
    assert!(out.contains(" A f.txt    | 2 ++\n"), "{out}");
    assert!(out.contains(" A keep.txt | 1 +\n"), "{out}");
    assert!(out.contains(" 3 files changed, 3 insertions(+)\n"), "{out}");
    // Full format is kept around the stat.
    assert!(out.contains("commit "));
    assert!(out.contains("    second commit\n"));
}

#[test]
fn stat_combines_with_n_oneline_short_graph_and_path() {
    let (t, [_, second, third]) = history();
    let out = t.ok(&["log", "--stat", "-n", "1", "--oneline"]);
    assert_eq!(
        out,
        format!(
            "{} third commit\n D f.txt | 3 ---\n 1 file changed, 3 deletions(-)\n\n",
            short12(&third)
        )
    );
    // Path filter: only commits touching dir/, and only those files in the stat.
    let out = t.ok(&["log", "--stat", "--short", "dir"]);
    assert_eq!(
        out.lines().filter(|l| l.contains(" commit")).count(),
        1,
        "{out}"
    );
    assert!(out.starts_with(short12(&second)), "{out}");
    assert!(out.contains(" A dir/n.txt | 1 +\n"));
    assert!(!out.contains("f.txt"), "{out}");
    assert!(out.contains(" 1 file changed, 1 insertion(+)\n"));
    // Graph prefixes every stat line.
    let out = t.ok(&["log", "--stat", "--graph", "--oneline", "-n", "1"]);
    assert!(out.starts_with("* "), "{out}");
    for l in out.lines().skip(1) {
        assert!(l.starts_with('|'), "{out}");
    }
}

#[test]
fn stat_of_merge_commit_is_vs_first_parent() {
    let t = TestRepo::new();
    t.write("base.txt", "1\n2\n3\n");
    t.commit_all("base");
    t.ok(&["checkout", "-b", "side"]);
    t.write("side.txt", "s1\ns2\n");
    t.commit_all("side work");
    t.ok(&["checkout", "main"]);
    t.write("main.txt", "m\n");
    t.commit_all("main work");
    t.ok(&["merge", "side"]);
    let merge = t.head_id();
    assert!(t.commit_json(&merge)["mergeParent"].is_string());
    let out = t.ok(&["log", "--stat", "-n", "1"]);
    assert!(out.contains("Merge: "), "{out}");
    // vs first parent (main work): only side.txt arrives.
    assert!(out.contains(" A side.txt | 2 ++\n"), "{out}");
    assert!(!out.contains("main.txt"), "{out}");
    assert!(out.contains(" 1 file changed, 2 insertions(+)\n"), "{out}");
}

#[test]
fn bar_is_scaled_for_large_changes() {
    let t = TestRepo::new();
    let big: String = (0..100).map(|i| format!("{i}\n")).collect();
    t.write("big.txt", &big);
    t.commit_all("big");
    let out = t.ok(&["log", "--stat", "--oneline"]);
    let line = out.lines().find(|l| l.contains("big.txt")).unwrap();
    assert!(line.contains("| 100 "), "{line}");
    let pluses = line.chars().filter(|&c| c == '+').count();
    assert!((1..=40).contains(&pluses), "{line}");
}

#[test]
fn long_flag_aliases() {
    let t = TestRepo::new();
    t.write("a", "a\n");
    t.commit_all("one");
    t.write("a", "b\n");
    t.commit_all("two");
    // log --max-count, reflog --max-count / --branch
    assert_eq!(
        t.ok(&["log", "--oneline", "--max-count", "1"])
            .lines()
            .count(),
        1
    );
    assert_eq!(t.ok(&["reflog", "--max-count", "1"]).lines().count(), 1);
    assert_eq!(
        t.ok(&["reflog", "--branch", "main", "--max-count", "2"])
            .lines()
            .count(),
        2
    );
    // branch --force-delete (unmerged branch)
    t.ok(&["checkout", "-b", "tmp"]);
    t.write("a", "c\n");
    t.commit_all("unmerged");
    t.ok(&["checkout", "main"]);
    t.fails(&["branch", "-d", "tmp"], 1);
    let out = t.ok(&["branch", "--force-delete", "tmp"]);
    assert!(out.contains("Deleted branch tmp"), "{out}");
}
