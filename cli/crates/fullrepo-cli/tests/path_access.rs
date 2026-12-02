mod common;

use common::TestRepo;
use serde_json::{json, Value};

const POLICY: &str = r#"{"default":"write","rules":[
    {"path":"infra/","access":"read"},
    {"path":"infra/allowed","access":"write"},
    {"path":"config","access":"read"}
]}"#;

#[test]
fn commit_refuses_staged_moves_and_preserves_the_index() {
    let repo = TestRepo::new();
    repo.write("infra/old", "old");
    let head = repo.commit_all("base");
    repo.write(".fullrepo/access.json", POLICY);
    repo.rm("infra/old");
    repo.write("config", "old");
    repo.ok(&["add", "-A"]);
    let index = repo.read(".fullrepo/index.json");
    let error = repo.fails(&["commit", "-m", "move"], 1).stderr;
    assert!(error.contains("read-only paths"));
    assert!(error.contains("infra/old"));
    assert!(error.contains("config"));
    assert_eq!(repo.head_id(), head);
    assert_eq!(repo.read(".fullrepo/index.json"), index);

    repo.ok(&["restore", "--staged", "infra/old", "config"]);
    repo.write("infra/allowed", "allowed");
    repo.ok(&["add", "infra/allowed"]);
    repo.ok(&["commit", "-m", "exception"]);
}

#[test]
fn access_json_reports_cached_policy_and_single_path() {
    let repo = TestRepo::new();
    let access = |args: &[&str]| serde_json::from_str::<Value>(&repo.ok(args)).unwrap();
    assert_eq!(
        access(&["access", "--json"][..]),
        json!({"default":"write","rules":[]})
    );
    repo.write(".fullrepo/access.json", POLICY);
    assert_eq!(
        access(&["access", "--json"][..]),
        serde_json::from_str::<Value>(POLICY).unwrap()
    );
    for (path, mode) in [
        ("infra/file", "read"),
        ("infra/allowed", "write"),
        ("infra-sibling", "write"),
        ("config", "read"),
    ] {
        assert_eq!(
            access(&["access", path, "--json"][..]),
            json!({"path":path,"access":mode})
        );
    }
    repo.fails(&["access", "../config", "--json"], 1);
}
