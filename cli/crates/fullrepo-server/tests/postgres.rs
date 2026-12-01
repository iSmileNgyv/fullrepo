mod common;

use common::{
    v1_client::{request, Client},
    Server,
};
use fullrepo_core::ObjectId;
use serde_json::{json, Value};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_repo_permissions_and_refresh_rotation() {
    use base64::Engine;
    let server = Server::start().await;
    let base = format!("http://{}", server.address);
    let checks = tokio::task::spawn_blocking(move || {
        let req = |method, path, auth, body| request(base.clone(), method, path, auth, body);
        let (status, error) = req("GET", "/api/auth/self", None, None);
        assert_eq!(status, 401);
        assert_eq!(error["errorCode"], "UNAUTHORIZED");
        let payload =
            json!({"email":"jane@example.org","password":"password123","displayName":"Jane"});
        let (status, register) = req("POST", "/api/auth/register", None, Some(payload.clone()));
        assert_eq!(status, 200, "{register}");
        let jwt = format!("Bearer {}", register["accessToken"].as_str().unwrap());
        let (status, login) = req("POST", "/api/auth/login", None, Some(payload));
        assert_eq!(status, 200, "{login}");
        assert_eq!(login["userUid"], register["userUid"]);
        let refresh = json!({"refreshToken":login["refreshToken"]});
        assert_eq!(
            req("POST", "/api/auth/refresh", None, Some(refresh.clone())).0,
            200
        );
        assert_eq!(req("POST", "/api/auth/refresh", None, Some(refresh)).0, 401);
        let (status, repo) = req(
            "POST",
            "/api/repositories",
            Some(&jwt),
            Some(json!({"name":"demo_repo","versioningMode":"project"})),
        );
        assert_eq!(status, 201, "{repo}");
        assert_eq!(repo["key"], "demo-repo");
        let (status, token) = req(
            "POST",
            "/api/repositories/demo-repo/tokens/cli",
            Some(&jwt),
            Some(json!({"tokenName":"test token"})),
        );
        assert_eq!(status, 200, "{token}");
        assert_eq!(token["permissions"]["canPush"], true);
        let token_id = token["token"]["id"].as_i64().unwrap();
        let raw = token["token"]["rawToken"].as_str().unwrap();
        let basic = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("jane@example.org:{raw}"))
        );
        let (status, user) = req("GET", "/api/auth/self", Some(&basic), None);
        assert_eq!(status, 200, "{user}");
        assert_eq!(user["tokenId"], token_id);
        let revoke = format!("/api/auth/tokens/{token_id}");
        assert_eq!(req("DELETE", &revoke, Some(&jwt), None).0, 204);
        assert_eq!(req("GET", "/api/auth/self", Some(&basic), None).0, 401);
    })
    .await;
    server.close().await;
    checks.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_push_stores_oid_and_v1_reads_merge_parent() {
    let server = Server::start().await;
    let base = format!("http://{}", server.address);
    let checks = tokio::task::spawn_blocking(move || {
        let req = |method, path, auth, body| request(base.clone(), method, path, auth, body);
        let (status, register) = req(
            "POST",
            "/api/auth/register",
            None,
            Some(json!({"email":"push@example.org","password":"password123"})),
        );
        assert_eq!(status, 200, "{register}");
        let jwt = format!("Bearer {}", register["accessToken"].as_str().unwrap());
        assert_eq!(
            req(
                "POST",
                "/api/repositories",
                Some(&jwt),
                Some(json!({"name":"v2-test","versioningMode":"project"}))
            )
            .0,
            201
        );
        let path = "/api/v2/repositories/v2-test/push";
        let (status, first) = req(
            "POST",
            path,
            Some(&jwt),
            Some(json!({"branch":"main","newHead":"root","commits":[{"id":"root","files":{}}]})),
        );
        assert_eq!(status, 200, "{first}");
        assert_eq!(
            first,
            json!({"branch":"main","oldHead":null,"newHead":"root"})
        );
        let (status, second) = req(
            "POST",
            path,
            Some(&jwt),
            Some(
                json!({"branch":"main","expectedHead":"root","newHead":"merged",
            "commits":[{"id":"side","parent":"root","branch":"feature/nested","files":{}},
            {"id":"merged","parent":"root","mergeParent":"side","files":{}}]}),
            ),
        );
        assert_eq!(status, 200, "{second}");
        let (status, stale) = req(
            "POST",
            path,
            Some(&jwt),
            Some(json!({"branch":"main","expectedHead":"root","newHead":"root"})),
        );
        assert_eq!(status, 409);
        assert_eq!(stale["currentHead"], "merged");
        let (status, commit) = req(
            "GET",
            "/api/repositories/v2-test/commits/merged",
            Some(&jwt),
            None,
        );
        assert_eq!(status, 200, "{commit}");
        assert_eq!(commit["mergeParent"], "side");
        let (status, history) = req(
            "POST",
            "/api/v2/repositories/v2-test/commits/fetch",
            Some(&jwt),
            Some(json!({"wants":["merged"],"haves":["root"],"limit":1})),
        );
        assert_eq!(status, 200, "{history}");
        assert_eq!(history["commits"][0]["id"], "side");
        assert_eq!(history["truncated"], true);
    })
    .await;
    if checks.is_ok() {
        let data: (String, String) = sqlx::query_as(
            "SELECT pg_typeof(files_json)::text,convert_from(lo_get(files_json),'UTF8')
            FROM fullrepo_commits WHERE commit_id='merged'",
        )
        .fetch_one(&server.state.pool)
        .await
        .unwrap();
        assert_eq!(data, ("oid".into(), "{}".into()));
    }
    server.close().await;
    checks.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_pack_uploads_count_shared_and_duplicate_objects_once() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "duplicate-pack").await;
    let shared = b"shared".to_vec();
    let first = [shared.clone(), b"first".to_vec(), shared.clone()];
    let second = [shared.clone(), b"second".to_vec()];
    let ((sa, a), (sb, b)) = tokio::join!(repo.upload(&first), repo.upload(&second));
    assert_eq!((sa, sb), (200, 200));
    let count = |object: &Value, key: &str| object[key].as_u64().unwrap();
    assert_eq!(count(&a, "stored") + count(&b, "stored"), 3);
    assert_eq!(count(&a, "alreadyPresent") + count(&b, "alreadyPresent"), 2);
    assert_eq!(count(&a, "stored") + count(&a, "alreadyPresent"), 3);
    assert_eq!(count(&b, "stored") + count(&b, "alreadyPresent"), 2);
    assert_eq!(
        std::fs::read(repo.path_on_disk(&server, &shared)).unwrap(),
        shared
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_pack_publication_has_no_metadata_and_can_retry() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "storage-failure").await;
    let first = b"first".to_vec();
    let second = b"second".to_vec();
    let second_path = repo.path_on_disk(&server, &second);
    let directory = second_path.parent().unwrap();
    std::fs::create_dir_all(directory.parent().unwrap()).unwrap();
    std::fs::write(directory, b"block second rename").unwrap();
    let payload = vec![first.clone(), second];
    let (status, _) = repo.upload(&payload).await;
    assert_eq!(status, 500);
    assert_eq!(
        std::fs::read(repo.path_on_disk(&server, &first)).unwrap(),
        first
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM fullrepo_blobs WHERE repository_id=$1")
            .bind(repo.id)
            .fetch_one(&server.state.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    std::fs::remove_file(directory).unwrap();
    assert_eq!(repo.upload(&payload).await.1["stored"], 2);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_insert_batch_failure_rolls_back_all_metadata() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "sql-failure").await;
    let payload: Vec<_> = (0..1001)
        .map(|index| format!("blob {index}").into_bytes())
        .collect();
    let last = ObjectId::hash_bytes(&payload[1000]).to_hex();
    sqlx::query(&format!(
        "ALTER TABLE fullrepo_blobs ADD CONSTRAINT fail_last CHECK (hash <> '{last}')"
    ))
    .execute(&server.state.pool)
    .await
    .unwrap();
    assert_eq!(repo.upload(&payload).await.0, 500);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM fullrepo_blobs WHERE repository_id=$1")
            .bind(repo.id)
            .fetch_one(&server.state.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    sqlx::query("ALTER TABLE fullrepo_blobs DROP CONSTRAINT fail_last")
        .execute(&server.state.pool)
        .await
        .unwrap();
    let (status, body) = repo.upload(&payload).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["stored"], 1001);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_pack_never_publishes_any_blob_or_leaves_staging() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "corrupt-pack").await;
    let decoded = common::known_pack();
    let pack = |bytes: &[u8]| zstd::stream::encode_all(bytes, 1).unwrap();
    let mut corrupt = decoded.clone();
    corrupt[48] ^= 1;
    let mut trailing = decoded.clone();
    trailing.push(0);
    let mut oversized = decoded.clone();
    oversized[40..48].copy_from_slice(&(2_u64.pow(31) + 1).to_be_bytes());
    for (data, reason) in [
        (pack(&corrupt), "hash_mismatch"),
        (pack(&trailing), "trailing_bytes"),
        (pack(&oversized), "object_too_large"),
        (pack(&decoded[..decoded.len() - 1]), "truncated"),
        (b"not zstd".to_vec(), "bad_compression"),
    ] {
        let (status, response) = repo.raw_pack(data).await;
        assert_eq!(status, 422, "{response}");
        assert_eq!(response["reason"], reason);
    }
    assert_eq!(
        std::fs::read_dir(
            server
                .state
                .config
                .fullrepo
                .storage
                .local
                .base_path
                .join(".staging")
        )
        .unwrap()
        .count(),
        0
    );
    let (status, body) = repo.raw_pack(pack(&decoded)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["stored"], 2);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_push_is_fast_forward_and_unknown_release_is_not_found() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "v1-push").await;
    let push = |id: &str, base: Option<&str>| json!({"branch":"main","baseCommitId":base,"newCommit":{"id":id,"parent":base,"files":{}}});
    assert_eq!(
        repo.send(false, "POST", "/push", Some(push("root", None)))
            .await
            .1,
        json!({"branch":"main","newHeadCommitId":"root","fastForward":true})
    );
    for bad in [push("second", None), push("second", Some("old"))] {
        let (status, body) = repo.send(false, "POST", "/push", Some(bad)).await;
        assert_eq!(status, 409);
        assert_eq!(body["errorCode"], "NON_FAST_FORWARD");
        assert_eq!(
            repo.send(false, "GET", "/refs", None).await.1["branches"]["main"],
            "root"
        );
    }
    assert_eq!(
        repo.send(false, "POST", "/push", Some(push("second", Some("root"))))
            .await
            .0,
        200
    );
    assert_eq!(
        repo.send(false, "GET", "/commits/second", None).await.1["parent"],
        "root"
    );
    let (status, body) = repo.send(false, "GET", "/releases/9.9.9", None).await;
    assert_eq!(status, 404);
    assert_eq!(body["errorCode"], "RELEASE_NOT_FOUND");
    sqlx::query("UPDATE fullrepo_repositories SET versioning_mode='OBJECT' WHERE id=$1")
        .bind(repo.id)
        .execute(&server.state.pool)
        .await
        .unwrap();
    assert_eq!(
        repo.send(false, "POST", "/push", Some(push("next", Some("second"))))
            .await
            .0,
        400
    );
    let (status, body) = repo.push("main", Some("second"), "next", Vec::new()).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "unsupported_versioning_mode");
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn branch_and_pull_request_merge_share_the_same_plan() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "branch-merge").await;
    let base = b"1\n2\n3\n4\n5\n6\n".to_vec();
    let ours = b"main\n2\n3\n4\n5\n6\n".to_vec();
    let theirs = b"1\n2\n3\n4\n5\nfeature\n".to_vec();
    let unrelated = b"present".to_vec();
    assert_eq!(
        repo.upload(&[
            base.clone(),
            ours.clone(),
            theirs.clone(),
            unrelated.clone()
        ])
        .await
        .0,
        200
    );
    let shared = |data: &[u8]| ObjectId::hash_bytes(data).to_hex();
    assert_eq!(repo.push("main",None,"base",vec![json!({"id":"base","files":{"shared.txt":shared(&base),"deleted.txt":shared(&unrelated)}})]).await.0,200);
    for branch in ["feature/one", "pr-target"] {
        assert_eq!(
            repo.send(
                false,
                "POST",
                "/branches",
                Some(json!({"branchName":branch,"fromBranch":"main"}))
            )
            .await
            .0,
            201
        );
    }
    let mut target = json!({"shared.txt":shared(&ours),"deleted.txt":shared(&unrelated)});
    let mut source = json!({"shared.txt":shared(&theirs)});
    for index in 0..5 {
        target[format!("target-{index}.txt")] = json!(shared(&unrelated));
        source[format!("source-{index}.txt")] = json!(shared(&unrelated));
    }
    assert_eq!(
        repo.push(
            "main",
            Some("base"),
            "target",
            vec![json!({"id":"target","parent":"base","files":target})]
        )
        .await
        .0,
        200
    );
    assert_eq!(
        repo.push("pr-target", Some("base"), "target", vec![])
            .await
            .0,
        200
    );
    assert_eq!(
        repo.push(
            "feature/one",
            Some("base"),
            "source",
            vec![json!({"id":"source","parent":"base","files":source})]
        )
        .await
        .0,
        200
    );
    let (status, plan) = repo
        .send(
            false,
            "GET",
            "/branches/merge/analyze?sourceBranch=feature/one",
            None,
        )
        .await;
    assert_eq!(status, 200, "{plan}");
    assert_eq!(plan["canAutoMerge"], true);
    assert_eq!(plan["mergeBase"], "base");
    assert_eq!(plan["commitsAhead"], 1);
    assert_eq!(plan["commitsBehind"], 1);
    let (status, result) = repo
        .send(
            false,
            "POST",
            "/branches/merge",
            Some(json!({"sourceBranch":"feature/one","targetBranch":"main"})),
        )
        .await;
    assert_eq!(status, 200, "{result}");
    let branch_merge = result["branch"]["headCommitId"].as_str().unwrap();
    let (status,pr) = repo.send(false,"POST","/pull-requests",Some(json!({"title":"Test merge","sourceBranch":"feature/one","targetBranch":"pr-target"}))).await;
    assert_eq!(status, 201, "{pr}");
    let (status, pr_merge) = repo
        .send(
            false,
            "POST",
            &format!("/pull-requests/{}/merge", pr["id"]),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 200, "{pr_merge}");
    assert_eq!(pr_merge["status"], "MERGED");
    let pull_merge = pr_merge["mergeCommitId"].as_str().unwrap();
    for id in [branch_merge, pull_merge] {
        let commit = repo
            .send(false, "GET", &format!("/commits/{id}"), None)
            .await
            .1;
        assert_eq!(commit["parent"], "target");
        assert_eq!(commit["mergeParent"], "source");
        assert_eq!(commit["files"].as_object().unwrap().len(), 11);
        assert!(commit["files"]["deleted.txt"].is_null());
        assert_eq!(
            commit["files"]["shared.txt"],
            shared(b"main\n2\n3\n4\n5\nfeature\n")
        );
    }
    let (status, result) = repo
        .send(
            false,
            "POST",
            "/branches/merge",
            Some(json!({"sourceBranch":"feature/one","targetBranch":"main"})),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(result["message"], "Already up-to-date");
    assert_eq!(result["branch"]["headCommitId"], branch_merge);
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merge_conflicts_are_atomic_and_auto_resolve_keeps_target() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "branch-conflict").await;
    let base = b"base".to_vec();
    let target = b"target".to_vec();
    assert_eq!(repo.upload(&[base.clone(), target.clone()]).await.0, 200);
    let snapshot = |id: &str, parent: Option<&str>, data: &[u8]| json!({"id":id,"parent":parent,"files":{"file.txt":ObjectId::hash_bytes(data).to_hex()}});
    assert_eq!(
        repo.push("main", None, "base", vec![snapshot("base", None, &base)])
            .await
            .0,
        200
    );
    assert_eq!(
        repo.push(
            "main",
            Some("base"),
            "target",
            vec![snapshot("target", Some("base"), &target)]
        )
        .await
        .0,
        200
    );
    assert_eq!(
        repo.push(
            "feature/conflict",
            None,
            "source",
            vec![json!({"id":"source","parent":"base","files":{}})]
        )
        .await
        .0,
        200
    );
    let merge = json!({"sourceBranch":"feature/conflict","targetBranch":"main"});
    let (status, conflict) = repo
        .send(false, "POST", "/branches/merge", Some(merge.clone()))
        .await;
    assert_eq!(status, 409);
    assert_eq!(conflict["errorCode"], "MERGE_CONFLICT");
    assert_eq!(conflict["conflicts"][0]["filePath"], "file.txt");
    assert_eq!(conflict["conflicts"][0]["conflictType"], "MODIFIED_DELETED");
    assert_eq!(
        repo.send(false, "GET", "/refs", None).await.1["branches"]["main"],
        "target"
    );
    let (_, pr) = repo
        .send(
            false,
            "POST",
            "/pull-requests",
            Some(json!({"title":"Conflict","sourceBranch":"feature/conflict"})),
        )
        .await;
    let (status, pr_conflict) = repo
        .send(
            false,
            "POST",
            &format!("/pull-requests/{}/merge", pr["id"]),
            Some(json!({})),
        )
        .await;
    assert_eq!(status, 409);
    assert_eq!(pr_conflict["conflicts"], conflict["conflicts"]);
    let mut auto = merge;
    auto["autoResolve"] = json!(true);
    let (status, merge) = repo
        .send(false, "POST", "/branches/merge", Some(auto))
        .await;
    assert_eq!(status, 200, "{merge}");
    let merged = merge["branch"]["headCommitId"].as_str().unwrap();
    let commit = repo
        .send(false, "GET", &format!("/commits/{merged}"), None)
        .await
        .1;
    assert_eq!(
        commit["files"]["file.txt"],
        ObjectId::hash_bytes(&target).to_hex()
    );
    server.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_twenty_thousand_file_snapshots_and_missing_negotiation() {
    let (server, queries) = Server::start_measured().await;
    let repo = Client::setup(&server, "full-snapshot").await;
    let hash = |index| ObjectId::hash_bytes(format!("blob {index}").as_bytes()).to_hex();
    let existing: Vec<_> = (0..20_100).map(hash).collect();
    sqlx::query(
        "INSERT INTO fullrepo_blobs (repository_id,hash,storage_type,storage_path,created_at)
        SELECT $1,value,'LOCAL',value,$2 FROM unnest($3::varchar[]) value",
    )
    .bind(repo.id)
    .bind(chrono::Local::now().naive_local())
    .bind(&existing)
    .execute(&server.state.pool)
    .await
    .unwrap();
    let files: serde_json::Map<_, _> = existing
        .iter()
        .take(20_000)
        .enumerate()
        .map(|(index, hash)| (format!("directory/subdirectory/file-{index}"), json!(hash)))
        .collect();
    let start = std::time::Instant::now();
    let before = queries.count();
    assert_eq!(
        repo.push(
            "main",
            None,
            "root",
            vec![json!({"id":"root","files":files})]
        )
        .await
        .0,
        200
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    let count = queries.count() - before;
    assert!((1..=20).contains(&count), "executed {count} SQL statements");
    let mut updated = files;
    for index in 0..100 {
        updated.insert(
            format!("directory/subdirectory/file-{index}"),
            json!(existing[20_000 + index]),
        );
    }
    let start = std::time::Instant::now();
    let before = queries.count();
    let (status, result) = repo
        .push(
            "main",
            Some("root"),
            "tip",
            vec![json!({"id":"tip","parent":"root","files":updated})],
        )
        .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["newHead"], "tip");
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
    let count = queries.count() - before;
    assert!((1..=18).contains(&count), "executed {count} SQL statements");
    for offset in [0, 10_000] {
        let mut batch = existing[offset..offset + 9_999].to_vec();
        let absent = hash(20_100 + offset);
        batch.push(absent.clone());
        let start = std::time::Instant::now();
        let before = queries.count();
        let (status, result) = repo
            .send(
                true,
                "POST",
                "/objects/missing",
                Some(json!({"hashes":batch})),
            )
            .await;
        assert_eq!(status, 200, "{result}");
        assert_eq!(result["missing"], json!([absent]));
        assert!(start.elapsed() < std::time::Duration::from_millis(1500));
        let count = queries.count() - before;
        assert!((1..=12).contains(&count), "executed {count} SQL statements");
    }
    server.close().await;
}
