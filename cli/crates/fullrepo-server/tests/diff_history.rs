mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn missing_required_query_parameter_is_400() {
    run(|http| {
        let repo = http.new_repo();
        push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
        for path in [
            "/branches/merge/analyze",
            "/compare",
            "/compare?base=main",
            "/compare?head=main",
            "/history",
            "/blame",
            "/history/a.txt?limit=nope",
        ] {
            let body = expect_v1_error(repo.get(path).send(), 400, "INVALID_ARGUMENT");
            assert_eq!(body["path"], repo.api(path.split('?').next().unwrap()));
        }
    })
    .await;
}

#[tokio::test]
async fn file_history_lists_exactly_the_commits_that_touched_the_file() {
    run(|http| {
        let repo = http.new_repo();
        let c1 = push1(
            &repo,
            "main",
            None,
            "c1",
            &[("a.txt", b"1\n"), ("b.txt", b"b\n")],
        );
        let c2 = push1(
            &repo,
            "main",
            Some(&c1.id),
            "c2",
            &[("a.txt", b"2\n"), ("b.txt", b"b\n")],
        );
        let c3 = push1(
            &repo,
            "main",
            Some(&c2.id),
            "c3",
            &[("a.txt", b"2\n"), ("b.txt", b"b\n"), ("c.txt", b"c\n")],
        );
        let changes = |path: &str| {
            repo.get(path).send().ok()["commits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        item["commitId"].as_str().unwrap().to_owned(),
                        item["changeType"].as_str().unwrap().to_owned(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            changes("/history/b.txt"),
            vec![(c1.id.clone(), "ADDED".into())]
        );
        assert_eq!(
            changes("/history/a.txt"),
            vec![
                (c2.id.clone(), "MODIFIED".into()),
                (c1.id.clone(), "ADDED".into())
            ]
        );
        assert_eq!(
            changes("/history/c.txt"),
            vec![(c3.id.clone(), "ADDED".into())]
        );
        let deleted = push1(&repo, "main", Some(&c3.id), "delete", &[("b.txt", b"b\n")]);
        push1(
            &repo,
            "main",
            Some(&deleted.id),
            "unchanged",
            &[("b.txt", b"b\n")],
        );
        let v = repo.get("/history/a.txt").send().ok();
        assert_eq!(v["exists"], false);
        assert_eq!(v["currentBlobHash"], serde_json::Value::Null);
        assert_eq!(v["totalCommits"], 3);
        assert_eq!(v["commits"][0]["commitId"], deleted.id);
        assert_eq!(v["commits"][0]["changeType"], "DELETED");
        let v = repo.get("/history/a.txt").query("limit", "0").send().ok();
        assert_eq!(v["commits"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn added_file_line_count_is_the_number_of_lines() {
    run(|http| {
        let repo = http.new_repo();
        let files: &[(&str, &[u8])] = &[
            ("two.txt", b"a\nb\n"),
            ("empty.txt", b""),
            ("blank.txt", b"\n"),
            ("two-no-newline.txt", b"a\nb"),
            ("crlf.txt", b"a\r\nb\r\n"),
        ];
        let c1 = push1(&repo, "main", None, "c1", files);
        let c2 = push1(&repo, "main", Some(&c1.id), "delete", &[]);
        for patch in ["false", "true"] {
            for (commit, direction) in [(&c1, "Added"), (&c2, "Deleted")] {
                let diff = repo
                    .get(&format!("/commits/{}/diff", commit.id))
                    .query("patch", patch)
                    .send()
                    .ok();
                assert_eq!(diff["stats"][format!("totalLines{direction}")], 7);
                for (path, expected) in [
                    ("two.txt", 2),
                    ("empty.txt", 0),
                    ("blank.txt", 1),
                    ("two-no-newline.txt", 2),
                    ("crlf.txt", 2),
                ] {
                    let file = diff["files"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|file| file["oldPath"] == path || file["newPath"] == path)
                        .unwrap();
                    assert_eq!(file[format!("lines{direction}")], expected, "{path}");
                    let blame = repo
                        .get(&format!("/blame/{path}"))
                        .query("commit", &c1.id)
                        .send()
                        .ok();
                    assert_eq!(blame["totalLines"], expected);
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn compare_forms_are_equivalent() {
    run(|http| {
        let f = fixture(http);
        let by_commits = f
            .repo
            .get(&format!("/compare/{}...{}", f.c1.id, f.c3.id))
            .send()
            .ok();
        let by_query = f
            .repo
            .get("/compare")
            .query("base", &f.c1.id)
            .query("head", &f.c3.id)
            .send()
            .ok();
        assert_eq!(by_commits, by_query);
        // branches on either side, nested branch names included
        let by_branch = f.repo.get("/compare/main...feature/x").send().ok();
        assert_eq!(by_branch["baseCommitId"], json!(f.c3.id));
        assert_eq!(by_branch["headCommitId"], json!(f.c2.id));
        let nested_base = f.repo.get("/compare/feature/x...main").send().ok();
        assert_eq!(nested_base["baseCommitId"], json!(f.c2.id));
        assert_eq!(nested_base["headCommitId"], json!(f.c3.id));
        let both = f.repo.get("/compare/feature/x...feature/x").send().ok();
        assert_eq!(both["identical"], json!(true));
        assert_eq!(both["files"], json!([]));
        assert_eq!(both["stats"]["filesChanged"], json!(0));
        // commit id on one side, branch on the other
        let mixed = f
            .repo
            .get(&format!("/compare/{}...main", f.c1.id))
            .send()
            .ok();
        assert_eq!(mixed["headCommitId"], json!(f.c3.id));
        let q = f
            .repo
            .get("/compare")
            .query("base", "feature/x")
            .query("head", "main")
            .send()
            .ok();
        assert_eq!(q, nested_base);
    })
    .await;
}

fn fixture(http: Http) -> Fixture {
    let repo = http.new_repo();
    let c1 = push1(
        &repo,
        "main",
        None,
        "c1",
        &[
            ("a.txt", b"one\ntwo\nthree\n"),
            ("gone.txt", b"bye\n"),
            ("bin.dat", &[0u8, 1, 2]),
        ],
    );
    let c2 = push1(
        &repo,
        "main",
        Some(&c1.id),
        "c2",
        &[
            ("a.txt", b"one\nTWO\nthree\n"),
            ("bin.dat", &[0u8, 1, 2]),
            ("new.txt", b"fresh\n"),
            ("src/deep/x.rs", b"fn x() {}\n"),
        ],
    );
    repo.post(
        "/branches",
        &json!({"branchName": "feature/x", "fromCommitId": c2.id}),
    )
    .send()
    .expect(201);
    let c3 = push1(
        &repo,
        "main",
        Some(&c2.id),
        "c3",
        &[
            ("a.txt", b"one\nTWO\nthree\nfour\n"),
            ("bin.dat", &[0u8, 9, 9]),
            ("new.txt", b"fresh\n"),
            ("src/deep/x.rs", b"fn x() {}\n"),
        ],
    );
    Fixture { repo, c1, c2, c3 }
}

struct Fixture {
    repo: Repo,
    c1: Cm,
    c2: Cm,
    c3: Cm,
}

const APP: &str = "src/main/App.java";

fn nested_refs(http: &Http) -> (Repo, Cm, Cm, Cm) {
    let repo = http.new_repo();
    let root = push1(
        &repo,
        "main",
        None,
        "base",
        &[("README.md", b"readme\n"), (APP, b"class App {\n}\n")],
    );
    let feature = push1(
        &repo,
        "feature/x",
        None,
        "feature",
        &[
            ("README.md", b"readme\n"),
            (APP, b"class App {\n  void run() {}\n}\n"),
        ],
    );
    let other = push1(
        &repo,
        "a/b/c",
        None,
        "other",
        &[
            ("README.md", b"readme\n"),
            (APP, b"class App {\n}\n"),
            ("docs/a.md", b"a\n"),
        ],
    );
    for (name, commit) in [("feature", &feature), ("a.", &root), ("b", &feature)] {
        repo.post(
            "/branches",
            &json!({"branchName":name,"fromCommitId":commit.id}),
        )
        .send()
        .expect(201);
    }
    (repo, root, feature, other)
}

#[tokio::test]
async fn compare_accepts_nested_refs_on_either_side() {
    run(|http| {
        let (repo, root, feature, other) = nested_refs(&http);
        let forward = repo.get("/compare/main...feature/x").send().ok();
        assert_eq!(forward["baseCommitId"], root.id);
        assert_eq!(forward["headCommitId"], feature.id);
        assert_eq!(forward["files"].as_array().unwrap().len(), 1);
        assert_eq!(forward["files"][0]["newPath"], APP);
        assert_eq!(
            repo.get("/compare/feature/x...main").send().ok()["baseCommitId"],
            feature.id
        );
        let by_id = repo
            .get(&format!("/compare/a/b/c...{}", feature.id))
            .send()
            .ok();
        assert_eq!(by_id["baseCommitId"], other.id);
        assert_eq!(by_id["headCommitId"], feature.id);
        assert_eq!(
            repo.get("/compare/main...feature").send().ok()["headCommitId"],
            feature.id
        );
        assert_eq!(
            repo.get("/compare?base=feature/x&head=a/b/c").send().ok()["headCommitId"],
            other.id
        );
    })
    .await;
}

#[tokio::test]
async fn compare_rejects_malformed_and_reports_unknown() {
    run(|http| {
        let (repo, ..) = nested_refs(&http);
        for path in [
            "/compare/",
            "/compare/main..feature/x",
            "/compare/main...feature/x/",
            "/compare/-x...main",
            "/compare?base=main&head=x.lock",
        ] {
            repo.get(path).send().expect(400);
        }
        for path in ["/compare/main...nope/zz", "/compare?base=main&head=missing"] {
            repo.get(path).send().expect(404);
        }
    })
    .await;
}

#[test]
fn valid_refs_cannot_contain_the_separator() {
    for name in ["x...y", "x..y", "a...b"] {
        assert!(fullrepo_core::paths::validate_branch_name(name).is_err());
        assert!(!fullrepo_core::commit::valid_commit_id_syntax(name));
    }
}

#[tokio::test]
async fn ambiguous_compare_spec_is_resolved_by_existence_or_rejected() {
    run(|http| {
        let (repo, root, feature, other) = nested_refs(&http);
        let unique = repo.get("/compare/a....b").send().ok();
        assert_eq!(unique["baseCommitId"], root.id);
        assert_eq!(unique["headCommitId"], feature.id);
        for name in ["a", ".b"] {
            repo.post(
                "/branches",
                &json!({"branchName":name,"fromCommitId":other.id}),
            )
            .send()
            .expect(201);
        }
        repo.get("/compare/a....b").send().expect(400);
        assert_eq!(repo.get("/compare?base=a.&head=b").send().ok(), unique);
    })
    .await;
}

#[tokio::test]
async fn history_blame_and_content_for_nested_and_root_files() {
    run(|http| {
        let (repo, root, feature, _) = nested_refs(&http);
        let h = repo
            .get(&format!("/history/{APP}?branch=feature/x"))
            .send()
            .ok();
        assert_eq!(h["filePath"], APP);
        assert_eq!(h["exists"], true);
        assert!(h["totalCommits"].as_u64().unwrap() >= 1);
        for path in ["/history/README.md", "/files/README.md/history"] {
            assert_eq!(repo.get(path).send().ok()["filePath"], "README.md");
        }
        assert_eq!(
            repo.get("/history")
                .query("path", APP)
                .query("branch", "a/b/c")
                .send()
                .ok()["filePath"],
            APP
        );
        let blame = repo
            .get(&format!("/blame/{APP}?commit=feature/x"))
            .send()
            .ok();
        assert_eq!(blame["commitId"], feature.id);
        assert_eq!(blame["binary"], false);
        assert_eq!(blame["totalLines"], 3);
        for path in ["/blame/README.md", "/files/README.md/blame"] {
            assert_eq!(repo.get(path).send().ok()["commitId"], root.id);
        }
        assert_eq!(
            repo.get("/blame")
                .query("path", APP)
                .query("commit", &feature.id)
                .send()
                .ok()["commitId"],
            feature.id
        );
        let raw = repo
            .get(&format!("/content/{APP}?ref=feature/x"))
            .send()
            .expect(200);
        assert_eq!(raw.header("X-Fullrepo-Commit"), Some(feature.id.as_str()));
        assert_eq!(raw.body, b"class App {\n  void run() {}\n}\n");
        assert_eq!(
            repo.get(&format!("/content/{APP}?ref={}", root.id))
                .send()
                .expect(200)
                .body,
            b"class App {\n}\n"
        );
        assert_eq!(
            repo.get("/content/README.md").send().expect(200).body,
            b"readme\n"
        );
    })
    .await;
}

#[tokio::test]
async fn invalid_paths_and_refs_are_400_unknown_are_404() {
    run(|http| {
        let (repo, ..) = nested_refs(&http);
        for prefix in ["/history/", "/blame/", "/content/"] {
            for invalid in ["", ".fullrepo/HEAD", "a/.GIT/config"] {
                repo.get(&format!("{prefix}{invalid}")).send().expect(400);
            }
        }
        for path in [
            "/history?path=/abs/file",
            "/blame?path=.fullrepo/config",
            "/history/src/main/App.java?branch=-x",
            "/blame/src/main/App.java?commit=a..b",
            "/content/src/main/App.java?ref=x/",
        ] {
            repo.get(path).send().expect(400);
        }
        for path in [
            "/history/src/nope.txt",
            "/history/src/main/App.java?branch=nope/zz",
            "/blame/src/nope.txt",
            "/blame/src/main/App.java?commit=nope/zz",
            "/content/src/nope.txt?ref=feature/x",
            "/content/src/main/App.java?ref=nope/zz",
        ] {
            repo.get(path).send().expect(404);
        }
    })
    .await;
}

#[tokio::test]
async fn tree_commit_and_blob_routes_validate_arguments() {
    run(|http| {
        let (repo, _, feature, _) = nested_refs(&http);
        let tree = repo.get("/tree?ref=feature/x&path=src/main").send().ok();
        assert_eq!(tree["entries"][0]["name"], "App.java");
        assert_eq!(tree["commitId"], feature.id);
        for path in [
            "/tree?ref=-x",
            "/tree?path=.fullrepo",
            "/commits/a.b",
            "/commits?branch=x.lock",
            "/blobs/not-a-hash",
        ] {
            repo.get(path).send().expect(400);
        }
        for path in ["/tree?ref=nope/zz", "/commits/nonexistent"] {
            repo.get(path).send().expect(404);
        }
        assert_eq!(
            repo.get(&format!("/commits/{}", feature.id)).send().ok()["id"],
            feature.id
        );
        assert_eq!(
            repo.get("/commits?branch=feature/x").send().ok()["commits"][0]["id"],
            feature.id
        );
    })
    .await;
}

#[tokio::test]
async fn literal_routes_win_over_catchalls() {
    run(|http| {
        let (repo, ..) = nested_refs(&http);
        for (path, key) in [
            (
                "/branches/merge/analyze?sourceBranch=feature/x",
                "canAutoMerge",
            ),
            ("/history?path=README.md", "totalCommits"),
            ("/blame?path=README.md", "lines"),
            ("/compare?base=main&head=feature/x", "files"),
        ] {
            assert!(repo.get(path).send().ok().get(key).is_some());
        }
        assert_eq!(
            repo.get("/branches/feature/x").send().ok()["branchName"],
            "feature/x"
        );
    })
    .await;
}
