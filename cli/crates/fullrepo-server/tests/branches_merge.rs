mod common;

use common::*;
use serde_json::{json, Value};

fn analyze(repo: &Repo, source: &str, target: Option<&str>) -> Resp {
    let mut r = repo
        .get("/branches/merge/analyze")
        .query("sourceBranch", source);
    if let Some(t) = target {
        r = r.query("targetBranch", t);
    }
    r.send()
}

fn mk_branch(repo: &Repo, name: &str, from: Option<&str>) -> Value {
    let mut body = json!({"branchName": name});
    if let Some(f) = from {
        body["fromBranch"] = json!(f);
    }
    repo.post("/branches", &body).send().expect(201).json()
}

fn content(repo: &Repo, path: &str, r: &str) -> String {
    String::from_utf8(
        repo.get(&format!("/content/{path}"))
            .query("ref", r)
            .send()
            .expect(200)
            .body,
    )
    .unwrap()
}

#[tokio::test]
async fn merge_with_conflicts_is_409_with_the_conflict_list_and_changes_nothing() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("a.txt", b"base\n")]);
        mk_branch(&repo, "side", Some("main"));
        push1(
            &repo,
            "side",
            Some(&base.id),
            "side",
            &[("a.txt", b"side\n")],
        );
        let m = push1(
            &repo,
            "main",
            Some(&base.id),
            "main",
            &[("a.txt", b"main\n")],
        );

        let r = repo
            .post("/branches/merge", &json!({"sourceBranch": "side"}))
            .send();
        assert_eq!(r.status, 409, "{}", r.text());
        let v = r.json();
        assert_shape(
            &v,
            &obj(vec![
                ("success", T::Bool),
                ("errorCode", T::Str),
                ("message", T::Str),
                ("path", T::Str),
                ("timestamp", T::Instant),
                ("conflicts", analysis_shape_conflicts()),
            ]),
        );
        assert_eq!(v["errorCode"], json!("MERGE_CONFLICT"));
        assert_eq!(v["success"], json!(false));
        assert_eq!(v["conflicts"][0]["filePath"], json!("a.txt"));
        assert_eq!(
            v["conflicts"][0]["conflictType"],
            json!("MODIFIED_MODIFIED")
        );
        assert!(v["message"].as_str().unwrap().contains("1 conflict"), "{v}");
        assert_eq!(
            repo.v2get("/refs").send().ok()["branches"]["main"],
            json!(m.id),
            "target untouched"
        );
    })
    .await;
}

fn analysis_shape_conflicts() -> T {
    match analysis_shape() {
        T::Obj(fields) => {
            fields
                .into_iter()
                .find(|(k, _)| *k == "conflicts")
                .unwrap()
                .1
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn merge_with_auto_resolve_completes_despite_conflicts() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(
            &repo,
            "main",
            None,
            "base",
            &[("a.txt", b"base\n"), ("ok.txt", b"ok\n")],
        );
        mk_branch(&repo, "side", Some("main"));
        push1(
            &repo,
            "side",
            Some(&base.id),
            "side",
            &[
                ("a.txt", b"side\n"),
                ("ok.txt", b"ok\n"),
                ("new.txt", b"new\n"),
            ],
        );
        let m = push1(
            &repo,
            "main",
            Some(&base.id),
            "main",
            &[("a.txt", b"main\n"), ("ok.txt", b"ok\n")],
        );
        let v = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch": "side", "autoResolve": true}),
            )
            .send()
            .ok();
        assert_eq!(v["message"], json!("Merge completed successfully"));
        let head = v["branch"]["headCommitId"].as_str().unwrap();
        assert_ne!(head, m.id);
        let c = repo.get(&format!("/commits/{head}")).send().ok();
        assert_eq!(c["parent"], json!(m.id));
        assert!(c["mergeParent"].is_string());
        assert_eq!(content(&repo, "new.txt", "main"), "new\n");
        assert_eq!(c["files"].as_object().unwrap().len(), 3);
    })
    .await;
}

#[tokio::test]
async fn merge_already_up_to_date() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("a.txt", b"1")]);
        mk_branch(&repo, "behind", Some("main"));
        push1(&repo, "main", Some(&base.id), "ahead", &[("a.txt", b"2")]);
        for body in [
            json!({"sourceBranch": "main", "targetBranch": "main"}),
            json!({"sourceBranch": "behind"}),
        ] {
            let v = repo.post("/branches/merge", &body).send().ok();
            assert_shape(&v, &branch_op_shape());
            assert_eq!(v["message"], json!("Already up-to-date"));
            assert_eq!(v["details"], json!("Source is already contained in target"));
        }
    })
    .await;
}

fn branch_lifecycle(http: Http, name: &str) {
    let repo = http.new_repo();
    let root = push1(&repo, "main", None, "root", &[("a.txt", b"a\n")]);
    mk_branch(&repo, name, None);
    let path = format!("/branches/{name}");
    assert_eq!(repo.get(&path).send().ok()["branchName"], name);
    let named = format!("{name}\n");
    let commit = push1(
        &repo,
        name,
        Some(&root.id),
        "feature",
        &[("a.txt", b"a\n"), ("b.txt", named.as_bytes())],
    );
    analyze(&repo, name, None).expect(200);
    repo.post(
        "/branches/merge",
        &json!({"sourceBranch":name,"targetBranch":"main","strategy":"fast-forward"}),
    )
    .send()
    .expect(200);
    assert_eq!(repo.get("/refs").send().ok()["branches"]["main"], commit.id);
    let deleted = repo.delete(&path).send().ok();
    assert_eq!(deleted["branch"]["branchName"], name);
    assert!(deleted["branch"]["commitsAhead"].is_null());
    assert!(repo.get("/refs").send().ok()["branches"]
        .get(name)
        .is_none());
    expect_v1_error(repo.get(&path).send(), 404, "BRANCH_NOT_FOUND");
}

macro_rules! branch_names {
    ($($test:ident: $name:literal),+ $(,)?) => {$(
        #[tokio::test]
        async fn $test() {
            run(|http| branch_lifecycle(http, $name)).await;
        }
    )+};
}

branch_names! {
    feature_branch_lifecycle: "feature/x",
    deep_branch_lifecycle: "a/b/c",
    simple_branch_lifecycle: "simple",
    release_branch_lifecycle: "release-1.2",
    hotfix_branch_lifecycle: "v1.0/hot_fix",
}

#[tokio::test]
async fn branch_literal_routes_win_over_the_wildcard() {
    run(|http| {
        let repo = http.new_repo();
        push1(&repo, "main", None, "root", &[("a.txt", b"a\n")]);
        mk_branch(&repo, "feature/y", None);
        assert_eq!(repo.get("/branches").send().ok()["totalCount"], 2);
        assert_eq!(analyze(&repo, "feature/y", None).ok()["canAutoMerge"], true);
    })
    .await;
}

#[tokio::test]
async fn invalid_names_are_rejected_everywhere() {
    run(|http| {
        let repo = http.new_repo();
        for name in [
            "../x", "x/", "-x", "a//b", "x.lock", "/x", "a b", "a..b", "",
        ] {
            assert!(fullrepo_core::paths::validate_branch_name(name).is_err());
            for (path, input) in [
                ("/branches", json!({"branchName":name})),
                (
                    "/branches/switch",
                    json!({"branchName":name,"createIfNotExists":true}),
                ),
                (
                    "/branches/merge",
                    json!({"sourceBranch":name,"targetBranch":"main"}),
                ),
                (
                    "/pull-requests",
                    json!({"title":"t","sourceBranch":name,"targetBranch":"main"}),
                ),
                (
                    "/push",
                    json!({"branch":name,"newCommit":{"id":"first","files":{}}}),
                ),
            ] {
                repo.post(path, &input).send().expect(400);
            }
        }
        repo.get("/branches/x/").send().expect(400);
        repo.delete("/branches/-x").send().expect(400);
    })
    .await;
}

fn merge_rule_case(repo: &Repo, cases: &[(Option<&str>, Option<&str>, Option<&str>)]) {
    let files = |side: usize| {
        cases
            .iter()
            .enumerate()
            .filter_map(|(i, (base, target, source))| {
                let blob = [base, target, source][side].as_ref()?;
                Some((format!("case-{i}.txt"), blob.as_bytes()))
            })
            .collect::<Vec<_>>()
    };
    let [base, target, source] = [files(0), files(1), files(2)];
    let push = |branch, parent, message, files: &[(String, &[u8])]| {
        let files = files
            .iter()
            .map(|(path, data)| (path.as_str(), *data))
            .collect::<Vec<_>>();
        push1(repo, branch, parent, message, &files)
    };
    let root = push("main", None, "base", &base);
    push("main", Some(&root.id), "target", &target);
    repo.post(
        "/branches",
        &json!({"branchName":"topic","fromCommitId":root.id}),
    )
    .send()
    .expect(201);
    push("topic", Some(&root.id), "source", &source);
}

#[tokio::test]
async fn merge_rules_take_the_expected_blob_for_clean_cases() {
    run(|http| {
        let repo = http.new_repo();
        let x = Some("x");
        let y = Some("y");
        let cases = [
            (x, x, x, x),
            (x, y, y, y),
            (None, y, y, y),
            (x, None, None, None),
            (x, x, y, y),
            (x, y, x, y),
            (x, x, None, None),
            (x, None, x, None),
            (None, None, y, y),
            (None, y, None, y),
        ];
        let inputs: Vec<_> = cases.iter().map(|&(b, t, s, _)| (b, t, s)).collect();
        merge_rule_case(&repo, &inputs);
        assert_eq!(analyze(&repo, "topic", None).ok()["canAutoMerge"], true);
        let result = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch":"topic","targetBranch":"main"}),
            )
            .send()
            .ok();
        let id = result["branch"]["headCommitId"].as_str().unwrap();
        let files = repo.get(&format!("/commits/{id}")).send().ok()["files"].clone();
        for (i, (_, _, _, expected)) in cases.into_iter().enumerate() {
            assert_eq!(
                files[format!("case-{i}.txt")],
                json!(expected.map(|content| sha256_hex(content.as_bytes())))
            );
        }
    })
    .await;
}

#[tokio::test]
async fn merge_rules_report_modify_delete_both_ways() {
    run(|http| {
        let repo = http.new_repo();
        merge_rule_case(
            &repo,
            &[(Some("x"), Some("y"), None), (Some("x"), None, Some("y"))],
        );
        let result = analyze(&repo, "topic", None).ok();
        assert_eq!(result["canAutoMerge"], false);
        assert_eq!(result["conflicts"][0]["conflictType"], "MODIFIED_DELETED");
        assert_eq!(result["conflicts"][1]["conflictType"], "DELETED_MODIFIED");
        let failed = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch":"topic","targetBranch":"main"}),
            )
            .send()
            .expect(409)
            .json();
        assert_eq!(failed["conflicts"], result["conflicts"]);
    })
    .await;
}

#[tokio::test]
async fn merge_rules_try_content_merge_when_both_sides_change() {
    run(|http| {
        let repo = http.new_repo();
        merge_rule_case(
            &repo,
            &[
                (Some("x"), Some("y"), Some("z")),
                (None, Some("y"), Some("z")),
            ],
        );
        let result = analyze(&repo, "topic", None).ok();
        assert_eq!(result["canAutoMerge"], false);
        assert_eq!(result["conflicts"][0]["conflictType"], "MODIFIED_MODIFIED");
        assert_eq!(result["conflicts"][1]["conflictType"], "ADDED_ADDED");
    })
    .await;
}

fn analysis_shape() -> T {
    obj(vec![
        ("canAutoMerge", T::Bool),
        ("canFastForward", T::Bool),
        ("mergeBase", T::OptStr),
        ("commitsAhead", T::Int),
        ("commitsBehind", T::Int),
        (
            "conflicts",
            arr(obj(vec![
                ("filePath", T::Str),
                ("baseBlob", T::OptStr),
                ("targetBlob", T::OptStr),
                ("sourceBlob", T::OptStr),
                ("conflictType", T::Str),
                ("description", T::Str),
            ])),
        ),
        ("filesChangedInSource", T::Int),
        ("filesChangedInTarget", T::Int),
        ("summary", T::Str),
    ])
}

async fn seed_performance_repo(
    server: &Server,
    key: &str,
    history: i32,
    main_after: i32,
    feature_after: i32,
) -> v1_client::Client {
    let repo = v1_client::Client::setup(server, key).await;
    let shared = "src/Shared.txt";
    let texts = [
        b"l1\nl2\nl3\nl4\nl5\nl6\n".to_vec(),
        b"l1 main\nl2\nl3\nl4\nl5\nl6\n".to_vec(),
        b"l1\nl2\nl3\nl4\nl5\nl6 feature\n".to_vec(),
    ];
    assert_eq!(repo.upload(&texts).await.0, 200);
    let mut base: std::collections::BTreeMap<_, _> = (0..2000)
        .map(|i| {
            (
                format!("src/pkg{:02}/File{i:04}.java", i % 40),
                sha256_hex(format!("f{i}").as_bytes()),
            )
        })
        .collect();
    base.insert(shared.into(), sha256_hex(&texts[0]));
    let mut main = base.clone();
    for i in 0..5 {
        main.insert(
            format!("src/pkg{i:02}/File{i:04}.java"),
            sha256_hex(format!("change{i}").as_bytes()),
        );
    }
    main.insert(shared.into(), sha256_hex(&texts[1]));
    let mut feature = base.clone();
    for i in 0..11 {
        feature.insert(
            format!("feature/new{i}.txt"),
            sha256_hex(format!("new{i}").as_bytes()),
        );
    }
    feature.insert(shared.into(), sha256_hex(&texts[2]));
    sqlx::query("WITH payload AS MATERIALIZED (
        SELECT lo_from_bytea(0,$5) AS base, lo_from_bytea(0,$6) AS main,
               lo_from_bytea(0,$7) AS feature, lo_from_bytea(0,'{}'::bytea) AS empty
    )
    INSERT INTO fullrepo_commits(repository_id,commit_id,parent_commit_id,branch,created_at,files_json)
    SELECT $1,'m' || i, CASE WHEN i>1 THEN 'm' || (i-1) END,'main',now(),
           CASE WHEN i=$2 THEN base WHEN i=$2+$3 THEN main ELSE empty END
    FROM generate_series(1,$2+$3) AS i CROSS JOIN payload
    UNION ALL
    SELECT $1,'f' || i, CASE WHEN i=1 THEN 'm' || $2 ELSE 'f' || (i-1) END,'feature/perf',now(),
           CASE WHEN i=$4 THEN feature ELSE empty END
    FROM generate_series(1,$4) AS i CROSS JOIN payload")
        .bind(repo.id).bind(history).bind(main_after).bind(feature_after)
        .bind(serde_json::to_vec(&base).unwrap()).bind(serde_json::to_vec(&main).unwrap())
        .bind(serde_json::to_vec(&feature).unwrap()).execute(&server.state.pool).await.unwrap();
    let main = format!("m{}", history + main_after);
    let feature = format!("f{feature_after}");
    for (name, head) in [
        ("main", main.as_str()),
        ("feature/perf", feature.as_str()),
        ("throwaway", feature.as_str()),
        ("extra-0", feature.as_str()),
        ("extra-1", feature.as_str()),
        ("extra-2", feature.as_str()),
        ("extra-3", feature.as_str()),
        ("extra-4", feature.as_str()),
    ] {
        sqlx::query("INSERT INTO fullrepo_branch_heads (repository_id,branch,head_commit_id,updated_at)
            VALUES ($1,$2,$3,now()) ON CONFLICT (repository_id,branch) DO UPDATE SET head_commit_id=excluded.head_commit_id")
            .bind(repo.id).bind(name).bind(head).execute(&server.state.pool).await.unwrap();
    }
    repo
}

async fn measure(
    repo: &v1_client::Client,
    queries: &server::Queries,
    method: &'static str,
    route: &str,
    input: Option<Value>,
) -> (Value, usize) {
    let start = std::time::Instant::now();
    let before = queries.count();
    let (status, body) = repo.send(false, method, route, input).await;
    let count = queries.count() - before;
    assert_eq!(status, 200, "{route}: {body}");
    assert!(
        start.elapsed() < std::time::Duration::from_millis(1500),
        "{route}: {:?}",
        start.elapsed()
    );
    assert!(count > 0, "{route} should execute SQL");
    (body, count)
}

#[tokio::test]
async fn branch_endpoints_stay_fast_on_long_histories() {
    let (server, queries) = Server::start_measured().await;
    let small = seed_performance_repo(&server, "small-history", 5, 3, 3).await;
    let analyze = "/branches/merge/analyze?sourceBranch=feature/perf&targetBranch=main";
    let (_, small_analyze) = measure(&small, &queries, "GET", analyze, None).await;
    let (_, small_list) = measure(&small, &queries, "GET", "/branches", None).await;

    let large = seed_performance_repo(&server, "large-history", 3000, 100, 50).await;
    let (plan, analyze_count) = measure(&large, &queries, "GET", analyze, None).await;
    assert_eq!(plan["canAutoMerge"], true);
    assert_eq!(plan["commitsAhead"], 50);
    assert_eq!(plan["commitsBehind"], 100);
    assert_eq!(analyze_count, small_analyze);
    let (_, list_count) = measure(&large, &queries, "GET", "/branches", None).await;
    assert_eq!(list_count, small_list);
    let (_, delete_count) = measure(&large, &queries, "DELETE", "/branches/throwaway", None).await;
    assert!(
        delete_count <= 10,
        "delete used {delete_count} SQL statements"
    );
    let (merged, merge_count) = measure(
        &large,
        &queries,
        "POST",
        "/branches/merge",
        Some(json!({"sourceBranch":"feature/perf","targetBranch":"main"})),
    )
    .await;
    assert!(merge_count <= 25, "merge used {merge_count} SQL statements");
    let id = merged["branch"]["headCommitId"].as_str().unwrap();
    let (status, commit) = large
        .send(false, "GET", &format!("/commits/{id}"), None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(commit["files"].as_object().unwrap().len(), 2012);
    assert_eq!(
        commit["files"]["src/Shared.txt"],
        sha256_hex(b"l1 main\nl2\nl3\nl4\nl5\nl6 feature\n")
    );
    server.close().await;
}
