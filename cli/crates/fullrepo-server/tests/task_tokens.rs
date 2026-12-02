mod common;

use chrono::{Duration, Utc};
use common::*;
use serde_json::{json, Value};

fn issue(http: &Http, repo: &Repo, caller: &Auth, paths: Value, can_merge: bool) -> Value {
    http.req("POST", &repo.api("/task-tokens"))
        .auth(caller)
        .json(&json!({"name":"task","writablePaths":paths,"canMerge":can_merge}))
        .send()
        .expect(201)
        .json()
}

fn credential(token: &Value) -> Auth {
    Auth::Basic(
        token["email"].as_str().unwrap().into(),
        token["token"].as_str().unwrap().into(),
    )
}

fn token_path(repo: &Repo, token: &Value) -> String {
    repo.api(&format!("/task-tokens/{}", token["id"]))
}

fn push_as(repo: &Repo, auth: &Auth, branch: &str, expected: &str, commit: &Cm) -> Resp {
    upload_blobs(repo, &commit.blobs);
    repo.sync_post(
        "/push",
        &json!({
            "branch":branch,"expectedHead":expected,"newHead":commit.id,"commits":[commit.json],
        }),
    )
    .auth(auth)
    .send()
}

#[tokio::test]
async fn sso_task_can_push_only_allowed_paths_and_merge_only_when_granted() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("outside", b"base")]);
        repo.post("/branches", &json!({"branchName":"work","from":"main"}))
            .send()
            .expect(201);
        let token = issue(&http, &repo, &repo.owner.jwt(), json!(["src/"]), false);
        let auth = credential(&token);
        let work = make_commit(
            Some(&base.id),
            None,
            "work",
            "work",
            &[("outside", b"base"), ("src/task", b"allowed")],
        );
        push_as(&repo, &auth, "work", &base.id, &work).expect(200);
        let outside = make_commit(
            Some(&work.id),
            None,
            "blocked",
            "work",
            &[("outside", b"changed"), ("src/task", b"allowed")],
        );
        assert_eq!(
            expect_error(
                push_as(&repo, &auth, "work", &work.id, &outside),
                403,
                "path_forbidden"
            )["paths"],
            json!(["outside"]),
        );
        assert_eq!(
            repo.get("/content/outside")
                .auth(&auth)
                .send()
                .expect(200)
                .body,
            b"base"
        );

        let another = http.new_repo_for(&repo.owner, json!({}));
        expect_error(
            another.get("/info").auth(&auth).send(),
            403,
            "permission_denied",
        );
        expect_error(
            http.req("POST", "/api/repositories")
                .auth(&auth)
                .json(&json!({"name":"another"}))
                .send(),
            403,
            "permission_denied",
        );
        expect_error(
            http.req("POST", "/api/auth/tokens")
                .auth(&auth)
                .json(&json!({"tokenName":"another"}))
                .send(),
            403,
            "sso_required",
        );

        let merge = json!({"sourceBranch":"work","strategy":"fast-forward"});
        expect_error(
            repo.post("/branches/merge", &merge).auth(&auth).send(),
            403,
            "permission_denied",
        );
        let merge_commit = make_commit(
            Some(&base.id),
            Some(&work.id),
            "merge",
            "main",
            &[("outside", b"base"), ("src/task", b"allowed")],
        );
        expect_error(
            push_as(&repo, &auth, "main", &base.id, &merge_commit),
            403,
            "permission_denied",
        );
        let merger = issue(&http, &repo, &repo.owner.jwt(), json!(["src/"]), true);
        assert_eq!(merger["canMerge"], true);
        repo.post("/branches/merge", &merge)
            .auth(&credential(&merger))
            .send()
            .expect(200);

        let all = issue(&http, &repo, &repo.owner.jwt(), json!(["/"]), false);
        let final_commit = make_commit(
            Some(&work.id),
            None,
            "root grant",
            "main",
            &[("outside", b"changed"), ("src/task", b"allowed")],
        );
        push_as(&repo, &credential(&all), "main", &work.id, &final_commit).expect(200);
    })
    .await;
}

#[tokio::test]
async fn pat_delegation_checks_nested_path_rules_and_intersects_flags() {
    run(|http| {
        let repo = http.new_repo();
        let member = http.new_user();
        grant(&repo, &member, perms(true));
        let pat = http.new_pat(&member, "parent");
        http.req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key))
            .auth(&member.jwt())
            .json(&perms_with(false, &[("canRead",true),("canPush",true)]))
            .send().expect(200);
        for (path, access) in [("/", "read"), ("src/", "write"), ("src/private/", "read")] {
            repo.post("/path-rules", &json!({"path":path,"access":access,"tokenId":pat.id}))
                .send().expect(201);
        }
        for requested in ["outside", "src/", "src/private/file", "/"] {
            expect_error(repo.post("/task-tokens", &json!({"name":"too-wide","writablePaths":[requested]}))
                         .auth(&basic(&member, &pat)).send(), 403, "forbidden");
        }
        let child = issue(&http, &repo, &basic(&member, &pat), json!(["src/public/"]), true);
        assert_eq!(child["canMerge"], false);
        let child_auth = credential(&child);
        let flags = repo.get("/permissions/effective").auth(&child_auth).send().ok();
        assert_eq!(flags["permissions"], perms_with(false,&[("canRead",true),("canPush",true)]));
        let grandchild = issue(&http, &repo, &child_auth, json!(["src/public/file"]), false);
        let tokens = repo.get("/task-tokens").auth(&member.jwt()).send().ok();
        assert_eq!(tokens["tokens"][0]["parentTokenId"], child["id"]);
        assert_eq!(tokens["tokens"][1]["parentTokenId"], pat.id);
        assert_eq!(grandchild["expiresAt"], child["expiresAt"]);

        repo.post("/path-rules", &json!({"path":"src/public/file","access":"read","tokenId":pat.id}))
            .send().expect(201);
        let narrowed = make_commit(None, None, "root", "main", &[("src/public/file", b"blocked")]);
        upload_blobs(&repo, &narrowed.blobs);
        assert_eq!(expect_error(repo.sync_post("/push",&json!({
            "branch":"main","expectedHead":null,"newHead":narrowed.id,"commits":[narrowed.json]
        })).auth(&credential(&grandchild)).send(),403,"path_forbidden")["paths"],json!(["src/public/file"]));

        http.req("DELETE", &format!("/api/auth/tokens/{}", pat.id))
            .auth(&member.jwt()).send().expect(204);
        for token in [&child, &grandchild] {
            expect_error(repo.get("/info").auth(&credential(token)).send(), 401, "unauthorized");
        }
        let listed = repo.get("/task-tokens").send().ok();
        assert!(listed["tokens"].as_array().unwrap().iter().all(|t| t["revoked"] == true));
    }).await;
}

#[tokio::test]
async fn listing_revocation_and_picker_respect_ownership_and_repository() {
    run(|http| {
        let repo = http.new_repo();
        let member = http.new_user();
        let stranger = http.new_user();
        let stranger_pat = http.new_pat(&stranger, "outsider");
        grant(
            &repo,
            &member,
            perms_with(false, &[("canRead", true), ("canPush", true)]),
        );
        let member_pat = http.new_pat(&member, "member");
        let member_token = issue(&http, &repo, &member.jwt(), json!(["src/"]), false);
        let owner_token = issue(&http, &repo, &repo.owner.jwt(), json!(["src/"]), false);
        let child = issue(
            &http,
            &repo,
            &credential(&member_token),
            json!(["src/task"]),
            false,
        );
        let list = |auth: &Auth| repo.get("/task-tokens").auth(auth).send().ok()["tokens"].clone();
        let own = list(&member.jwt());
        assert_eq!(own.as_array().unwrap().len(), 2);
        assert_eq!(own[0]["ownerEmail"], member.email);
        assert_eq!(list(&repo.owner.jwt()).as_array().unwrap().len(), 3);
        assert_eq!(list(&stranger.jwt()), json!([]));
        expect_error(
            http.req("DELETE", &token_path(&repo, &owner_token))
                .auth(&member.jwt())
                .send(),
            403,
            "forbidden",
        );
        expect_error(
            repo.get("/tokens").auth(&member.jwt()).send(),
            403,
            "forbidden",
        );

        let other = http.new_repo_for(&repo.owner, json!({}));
        let other_task = issue(&http, &other, &other.owner.jwt(), json!(["src/"]), false);
        expect_error(
            http.req("DELETE", &token_path(&repo, &other_task))
                .auth(&repo.owner.jwt())
                .send(),
            404,
            "token_not_found",
        );
        http.req("DELETE", &token_path(&repo, &member_token))
            .auth(&repo.owner.jwt())
            .send()
            .expect(204);
        for token in [&member_token, &child] {
            expect_error(
                repo.get("/info").auth(&credential(token)).send(),
                401,
                "unauthorized",
            );
        }

        let picker = repo.get("/tokens").send().ok();
        let entries = picker["tokens"].as_array().unwrap();
        for expected in [
            json!(member_pat.id),
            json!(repo.pat.id),
            owner_token["id"].clone(),
        ] {
            assert!(entries.iter().any(|t| t["id"] == expected));
        }
        for excluded in [
            json!(stranger_pat.id),
            member_token["id"].clone(),
            child["id"].clone(),
            other_task["id"].clone(),
        ] {
            assert!(!entries.iter().any(|t| t["id"] == excluded));
        }
        http.req("DELETE", &token_path(&repo, &owner_token))
            .auth(&repo.owner.jwt())
            .send()
            .expect(204);
    })
    .await;
}

#[tokio::test]
async fn invalid_ttl_paths_and_missing_permissions_return_contract_errors() {
    run(|http| {
        let repo = http.new_repo();
        for body in [
            json!({"name":"task","ttlMinutes":0,"writablePaths":["src/"]}),
            json!({"name":"task","ttlMinutes":10081,"writablePaths":["src/"]}),
            json!({"name":"task","writablePaths":[]}),
            json!({"name":"task","writablePaths":vec!["file";51]}),
            json!({"name":"task","writablePaths":["../secret"]}),
            json!({"name":"task","writablePaths":["src//file"]}),
            json!({"name":"task","writablePaths":[".git/config"]}),
            json!({"name":"task","writablePaths":["x".repeat(1025)]}),
        ] {
            expect_error(
                repo.post("/task-tokens", &body).send(),
                400,
                "invalid_request",
            );
        }
        let reader = http.new_user();
        grant(&repo, &reader, perms_with(false, &[("canRead", true)]));
        expect_error(
            repo.post(
                "/task-tokens",
                &json!({"name":"task","writablePaths":["src/"]}),
            )
            .auth(&reader.jwt())
            .send(),
            403,
            "forbidden",
        );
    })
    .await;
}

#[tokio::test]
async fn parent_expiry_invalidates_descendants_and_gc_purges_ended_tasks_after_seven_days() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let (repo, child, revoked, recent) = tokio::task::spawn_blocking(move || {
        let repo = http.new_repo();
        let child = issue(&http, &repo, &repo.auth(), json!(["src/"]), false);
        let revoked = issue(&http, &repo, &repo.owner.jwt(), json!(["src/"]), false);
        let recent = issue(&http, &repo, &repo.owner.jwt(), json!(["src/"]), false);
        http.req("DELETE", &token_path(&repo, &revoked))
            .auth(&repo.owner.jwt())
            .send()
            .expect(204);
        (repo, child, revoked, recent)
    })
    .await
    .unwrap();
    let old = Utc::now().naive_utc() - Duration::days(8);
    let young = old + Duration::days(2);
    for (column, id, time) in [
        ("expires_at", repo.pat.id, old),
        ("revoked_at", revoked["id"].as_i64().unwrap(), old),
        ("expires_at", recent["id"].as_i64().unwrap(), young),
    ] {
        sqlx::query(&format!(
            "UPDATE fullrepo_user_tokens SET {column}=$2 WHERE id=$1"
        ))
        .bind(id)
        .bind(time)
        .execute(&server.state.pool)
        .await
        .unwrap();
    }
    let child_id = child["id"].as_i64().unwrap();
    let (repo, child, recent) = tokio::task::spawn_blocking(move || {
        for token in [&child, &recent] {
            expect_error(
                repo.get("/info").auth(&credential(token)).send(),
                401,
                "unauthorized",
            );
        }
        assert_eq!(repo.get("/tokens").send().ok()["tokens"], json!([]));
        (repo, child, recent)
    })
    .await
    .unwrap();
    fullrepo_server::gc::sweep(&server.state, old)
        .await
        .unwrap();
    for table in ["fullrepo_token_permissions", "fullrepo_path_rules"] {
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE token_id=$1"))
                .bind(child_id)
                .fetch_one(&server.state.pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
    }
    tokio::task::spawn_blocking(move || {
        let rows = repo.get("/task-tokens").send().ok();
        assert_eq!(rows["tokens"].as_array().unwrap().len(), 1);
        assert_eq!(rows["tokens"][0]["id"], recent["id"]);
        expect_error(
            repo.http
                .req("DELETE", &token_path(&repo, &child))
                .auth(&repo.owner.jwt())
                .send(),
            404,
            "token_not_found",
        );
    })
    .await
    .unwrap();
    server.close().await;
}
