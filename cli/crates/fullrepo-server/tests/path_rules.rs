mod common;

use common::*;
use fullrepo_core::{ops, Repository};
use fullrepo_remote::{
    flows, BasicAuth, ClientConfig, CommitId, CoreRepo, RemoteClient, RemoteError,
};
use serde_json::{json, Value};

fn rule(repo: &Repo, body: Value) -> Value {
    repo.post("/path-rules", &body).send().expect(201).json()
}

fn forbidden(response: Resp, paths: &[&str]) {
    let body = expect_error(response, 403, "path_forbidden");
    assert_eq!(body["paths"], json!(paths));
    let message = body["message"].as_str().unwrap();
    for path in paths.iter().take(5) {
        assert!(message.contains(path), "{message}");
    }
}

#[tokio::test]
async fn manage_rules_and_report_effective_token_policy() {
    run(|http| {
        let repo = http.new_repo();
        let member = http.new_user();
        grant(&repo, &member, perms_with(false, &[("canRead", true)]));
        for path in ["", "//", "a/../b/", ".fullrepo/access.json", "/infra/"] {
            expect_error(
                repo.post("/path-rules", &json!({"path":path,"access":"read"})).send(),
                400,
                "invalid_request",
            );
        }
        for method in ["GET", "POST", "DELETE"] {
            let tail = if method == "DELETE" { "/path-rules/1" } else { "/path-rules" };
            expect_error(
                http.req(method, &repo.api(tail)).auth(&member.jwt())
                    .json(&json!({"path":"/","access":"write"})).send(),
                403,
                "permission_denied",
            );
        }
        let global = rule(&repo, json!({"path":"/","access":"read"}));
        assert_eq!(global["userUid"], Value::Null);
        assert_eq!(global["userEmail"], Value::Null);
        assert_eq!(global["tokenId"], Value::Null);
        assert_eq!(global["tokenName"], Value::Null);
        assert!(chrono::DateTime::parse_from_rfc3339(global["createdAt"].as_str().unwrap()).is_ok());
        let user_rule = rule(&repo, json!({"path":"src/","access":"write","email":member.email.to_uppercase()}));
        assert_eq!(user_rule["userUid"], member.uid);
        assert_eq!(user_rule["userEmail"], member.email);
        let effective = |auth: &Auth| {
            http.req("GET", &repo.api("/path-rules/effective")).auth(auth).send().ok()
        };
        assert_eq!(effective(&member.jwt()), json!({"default":"read","rules":[]}));
        let flags = perms_with(false, &[("canRead", true), ("canPush", true)]);
        grant(&repo, &member, flags.clone());
        let pat = http.new_pat(&member, "task");
        http.req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key))
            .auth(&member.jwt()).json(&flags).send().expect(200);
        assert_eq!(effective(&member.jwt()), json!({"default":"write","rules":[
            {"path":"/","access":"read"},{"path":"src/","access":"write"}
        ]}));
        let token_rule = rule(&repo, json!({"path":"src/private/","access":"read","tokenId":pat.id}));
        assert_eq!(token_rule["tokenName"], "task");
        assert_eq!(token_rule["userUid"], Value::Null);
        let ineffective = rule(&repo, json!({"path":"outside","access":"write","tokenId":pat.id,"userUid":member.uid}));
        assert_eq!(ineffective["userUid"], member.uid);
        rule(&repo, json!({"path":"src/private/exception","access":"write","tokenId":pat.id}));
        let token = basic(&member, &pat);
        assert_eq!(effective(&token), json!({"default":"write","rules":[
            {"path":"/","access":"read"},{"path":"outside","access":"read"},{"path":"src/","access":"write"},
            {"path":"src/private/","access":"read"},{"path":"src/private/exception","access":"write"}
        ]}));

        grant(&repo, &member, perms_with(false, &[("canRead", true)]));
        assert_eq!(effective(&token), json!({"default":"read","rules":[]}));

        let other = http.new_repo();
        let id = token_rule["id"].as_i64().unwrap();
        other.delete(&format!("/path-rules/{id}")).send().expect(204);
        assert_eq!(repo.get("/path-rules").send().ok()["rules"].as_array().unwrap().len(), 5);
        repo.delete(&format!("/path-rules/{id}")).send().expect(204);
        assert!(!repo.get("/path-rules").send().ok()["rules"].as_array().unwrap().contains(&token_rule));
    }).await;
}

#[tokio::test]
async fn push_checks_each_new_commit_and_the_target_ref() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("infra/config", b"base")]);
        let source = push1(&repo, "old-work", None, "prior change", &[("infra/config", b"prior")]);
        let prior = push1(&repo, "feature", None, "base copy", &[("infra/config", b"base")]);
        let moved_head = make_commit(Some(&source.id), Some(&base.id), "join", "old-work", &[("infra/config", b"prior")]);
        push_ok(&repo, "old-work", Some(&source.id), &[&moved_head]);

        rule(&repo, json!({"path":"infra/","access":"read"}));
        let root = make_commit(None, None, "root", "new-work", &[("infra/config", b"base")]);
        forbidden(repo.sync_post("/push", &json!({
            "branch":"new-work","expectedHead":null,"newHead":root.id,"commits":[root.json]
        })).send(), &["infra/config"]);

        // The final tree restores the protected file, but the first commit would delete it.
        let mid = make_commit(Some(&prior.id), None, "delete", "feature", &[("moved", b"base")]);
        let tip = make_commit(Some(&mid.id), None, "restore", "feature", &[("infra/config", b"base")]);
        forbidden(repo.sync_post("/push", &json!({
            "branch":"feature","expectedHead":prior.id,"newHead":tip.id,"commits":[mid.json, tip.json]
        })).send(), &["infra/config"]);

        // The existing head descends from main only through its merge parent.
        forbidden(repo.sync_post("/push", &json!({
            "branch":"main","expectedHead":base.id,"newHead":moved_head.id,"commits":[]
        })).send(), &["infra/config"]);
        assert_eq!(repo.sync_get("/refs").send().ok()["branches"]["main"], base.id);
        assert_eq!(repo.sync_get("/refs").send().ok()["branches"]["feature"], prior.id);
        assert!(repo.sync_get("/refs").send().ok()["branches"]["new-work"].is_null());
        assert_eq!(repo.sync_post("/commits/missing", &json!({"ids":[mid.id,tip.id]}))
            .send().ok()["missing"], json!([mid.id,tip.id]));
    }).await;
}

#[tokio::test]
async fn web_commit_checks_both_ends_of_move_and_allows_reads() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("infra/old", b"base")]);
        rule(&repo, json!({"path":"infra/","access":"read"}));
        rule(&repo, json!({"path":"config","access":"read"}));
        let body = json!({"branch":"main","expectedParentCommit":base.id,"message":"move","changes":[
            {"path":"infra/old","action":"delete"},
            {"path":"config","action":"upsert","content":b64(b"base")}
        ]});
        forbidden(repo.post("/commits", &body).send(), &["config","infra/old"]);
        assert_eq!(repo.get("/content/infra/old").send().expect(200).body, b"base");
        let unchanged = json!({"branch":"main","expectedParentCommit":base.id,"message":"update","changes":[
            {"path":"infra/old","action":"upsert","content":b64(b"base")},
            {"path":"infra-sibling","action":"upsert","content":b64(b"new")}
        ]});
        repo.post("/commits", &unchanged).send().expect(201);
    }).await;
}

#[tokio::test]
async fn branch_and_pr_merges_check_merger_across_strategies() {
    run(|http| {
        let repo = http.new_repo();
        let base = push1(&repo, "main", None, "base", &[("locked", b"base")]);
        repo.post("/branches", &json!({"branchName":"work","from":"main"}))
            .send()
            .expect(201);
        push1(
            &repo,
            "work",
            Some(&base.id),
            "changed",
            &[("locked", b"new")],
        );
        let pr = repo
            .post(
                "/pull-requests",
                &json!({"title":"change","sourceBranch":"work"}),
            )
            .send()
            .expect(201)
            .json();
        let pr = format!("/pull-requests/{}", pr["id"]);
        let member = http.new_user();
        grant(
            &repo,
            &member,
            perms_with(false, &[("canRead", true), ("canMerge", true)]),
        );
        let branch_merge = |strategy: &str| {
            http.req("POST", &repo.api("/branches/merge"))
                .auth(&member.jwt())
                .json(&json!({"sourceBranch":"work","strategy":strategy}))
                .send()
        };
        forbidden(branch_merge("no-ff"), &["locked"]);
        grant(
            &repo,
            &member,
            perms_with(
                false,
                &[("canRead", true), ("canMerge", true), ("canPush", true)],
            ),
        );
        rule(
            &repo,
            json!({"path":"locked","access":"read","userUid":member.uid}),
        );
        for strategy in ["fast-forward", "no-ff", "squash", "rebase"] {
            forbidden(branch_merge(strategy), &["locked"]);
        }
        let diverged = push1(
            &repo,
            "main",
            Some(&base.id),
            "diverge",
            &[("locked", b"base"), ("allowed", b"new")],
        );
        forbidden(branch_merge("rebase"), &["locked"]);
        for dry in [true, false] {
            forbidden(
                http.req("POST", &repo.api(&format!("{pr}/merge")))
                    .auth(&member.jwt())
                    .json(&json!({"dryRun":dry}))
                    .send(),
                &["locked"],
            );
        }
        assert_eq!(repo.get(&pr).send().ok()["status"], "OPEN");
        assert_eq!(
            repo.sync_get("/refs").send().ok()["branches"]["main"],
            diverged.id
        );
        assert_eq!(
            repo.post(&format!("{pr}/merge"), &json!({})).send().ok()["status"],
            "MERGED"
        );
    })
    .await;
}

#[tokio::test]
async fn editing_cached_token_policy_still_leaves_push_denied() {
    run(|http| {
        let repo = http.new_repo();
        rule(
            &repo,
            json!({"path":"infra/","access":"read","tokenId":repo.pat.id}),
        );
        let client = RemoteClient::new(
            http.base(),
            &repo.key,
            Some(BasicAuth::new(&repo.owner.email, &repo.pat.raw).unwrap()),
            ClientConfig::default(),
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let local = Repository::init(dir.path()).unwrap();
        let lock = local.lock().unwrap();
        let access = client.effective_access().unwrap().unwrap();
        access.save(&local).unwrap();
        std::fs::create_dir(dir.path().join("infra")).unwrap();
        std::fs::write(dir.path().join("infra/config"), b"new").unwrap();
        ops::add(&local, &lock, &["infra".into()], false).unwrap();
        assert!(ops::commit(&local, &lock, Some("config"), false)
            .unwrap_err()
            .to_string()
            .contains("infra/config"));
        std::fs::write(
            local.vcs_dir().join("access.json"),
            br#"{"default":"write","rules":[]}"#,
        )
        .unwrap();
        let commit = ops::commit(&local, &lock, Some("config"), false)
            .unwrap()
            .commit;
        let result = flows::push(
            &client,
            &CoreRepo::new(&local, &lock),
            "main",
            &CommitId::new(commit.id).unwrap(),
            None,
        );
        let RemoteError::Forbidden { message, .. } = result.unwrap_err() else {
            panic!("expected server path rejection");
        };
        assert!(message.contains("infra/config"), "{message}");
        assert!(repo.sync_get("/refs").send().ok()["branches"]["main"].is_null());
    })
    .await;
}
