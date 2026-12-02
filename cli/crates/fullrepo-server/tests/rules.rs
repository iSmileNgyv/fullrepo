//! Repository rules (phase E): configuration, the evaluator at every write path, PR approvals
//! and checks, merge gates and the MCP tools.
mod common;

use common::*;
use serde_json::{json, Value};

const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

fn put_rule(repo: &Repo, kind: &str, enabled: bool, config: Value) -> Resp {
    repo.put(
        &format!("/rules/{kind}"),
        &json!({"enabled": enabled, "config": config}),
    )
    .send()
}

fn on(repo: &Repo, kind: &str, config: Value) -> Value {
    put_rule(repo, kind, true, config).expect(200).json()
}

fn off(repo: &Repo, kind: &str) {
    repo.put(&format!("/rules/{kind}"), &json!({"enabled": false}))
        .send()
        .expect(200);
}

fn ai_auth(repo: &Repo) -> Auth {
    let token = repo
        .http
        .req("POST", "/api/auth/tokens")
        .auth(&repo.owner.jwt())
        .json(&json!({"tokenName":"ai-agent","kind":"ai","agent":"Claude Opus 5.5"}))
        .send()
        .ok();
    Auth::Basic(
        repo.owner.email.clone(),
        token["rawToken"].as_str().unwrap().to_owned(),
    )
}

/// A user who may push (and therefore approve) but not manage.
fn reviewer(repo: &Repo) -> User {
    granted_user(
        repo,
        perms_with(
            false,
            &[("canRead", true), ("canPull", true), ("canPush", true)],
        ),
    )
}

fn seed(http: Http) -> (Repo, Cm) {
    let repo = http.new_repo();
    let base = push1(
        &repo,
        "main",
        None,
        "base",
        &[("README.md", b"hello\n"), ("src/app.txt", b"app\n")],
    );
    (repo, base)
}

/// Upload and push one commit with any credentials; returns the commit and the response.
fn try_push(
    repo: &Repo,
    auth: &Auth,
    branch: &str,
    base: Option<&str>,
    message: &str,
    files: &[(&str, &[u8])],
) -> (Cm, Resp) {
    let commit = make_commit(base, None, message, branch, files);
    upload_blobs(repo, &commit.blobs);
    let response = repo
        .http
        .req("POST", &repo.sync("/push"))
        .auth(auth)
        .json(&json!({"branch":branch,"expectedHead":base,"newHead":commit.id,"commits":[commit.json]}))
        .send();
    (commit, response)
}

fn web_commit(
    repo: &Repo,
    auth: &Auth,
    branch: &str,
    parent: &str,
    message: &str,
    changes: Vec<Value>,
) -> Resp {
    repo.post(
        "/commits",
        &json!({"branch":branch,"expectedParentCommit":parent,"message":message,"changes":changes}),
    )
    .auth(auth)
    .send()
}

fn upsert(path: &str, content: &str) -> Value {
    json!({"path": path, "action": "upsert", "content": b64(content.as_bytes())})
}

fn violations(response: Resp) -> Vec<Value> {
    expect_error(response, 403, "rule_violation")["violations"]
        .as_array()
        .unwrap()
        .clone()
}

fn kinds(violations: &[Value]) -> Vec<String> {
    violations
        .iter()
        .map(|violation| violation["rule"].as_str().unwrap().to_owned())
        .collect()
}

fn branch(repo: &Repo, name: &str, from: &str) {
    repo.post("/branches", &json!({"branchName": name, "from": from}))
        .send()
        .expect(201);
}

fn open_pr(repo: &Repo, source: &str, target: &str) -> i64 {
    repo.post(
        "/pull-requests",
        &json!({"title":"t","sourceBranch":source,"targetBranch":target}),
    )
    .send()
    .expect(201)
    .json()["id"]
        .as_i64()
        .unwrap()
}

fn merge_pr(repo: &Repo, id: i64, body: Value) -> Resp {
    repo.post(&format!("/pull-requests/{id}/merge"), &body)
        .send()
}

fn approve(repo: &Repo, who: &User, id: i64) -> Resp {
    repo.http
        .req("POST", &repo.api(&format!("/pull-requests/{id}/approval")))
        .auth(&who.jwt())
        .json(&json!({}))
        .send()
}

fn checks(repo: &Repo, id: i64) -> Value {
    repo.get(&format!("/pull-requests/{id}/checks")).send().ok()
}

fn head(repo: &Repo, branch: &str) -> String {
    repo.get(&format!("/branches/{branch}")).send().ok()["headCommitId"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn check<'a>(checks: &'a Value, rule: &str) -> &'a Value {
    checks["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|check| check["rule"] == rule)
        .unwrap_or_else(|| panic!("no check {rule} in {checks}"))
}

// ------------------------------------------------------------------ configuration

#[tokio::test]
async fn rules_are_listed_with_defaults_and_everything_is_off() {
    run(|http| {
        let (repo, _) = seed(http.clone());
        let rules = repo.get("/rules").send().ok();
        let rules = rules["rules"].as_array().unwrap();
        let names: Vec<_> = rules
            .iter()
            .map(|rule| rule["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "blocked_paths",
                "protected_paths",
                "branch_review",
                "secret_scan",
                "commit_task_reference",
                "ai_changes_human_approval",
                "findings_block_merge"
            ]
        );
        for rule in rules {
            assert_eq!(rule["enabled"], false);
            assert!(rule["description"].as_str().unwrap().len() > 20);
            assert!(rule["updatedAt"].is_null() && rule["updatedBy"].is_null());
        }
        assert_eq!(rules[0]["config"]["patterns"][0], ".env");
        assert_eq!(rules[1]["config"]["branches"], json!(["main"]));
        assert_eq!(
            rules[2]["config"],
            json!({"branches":["main"],"approvals":1})
        );
        assert_eq!(rules[3]["config"], json!({"extraPatterns":[]}));
        assert_eq!(rules[4]["config"]["pattern"], "[A-Z][A-Z0-9]+-[0-9]+");
        assert_eq!(rules[5]["config"], json!({}));
        assert_eq!(
            rules[6]["config"],
            json!({"severities":["high","critical"]})
        );
    })
    .await;
}

#[tokio::test]
async fn nothing_changes_while_no_rule_is_enabled() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        // even after a rule was enabled and disabled again
        on(&repo, "blocked_paths", json!({}));
        off(&repo, "blocked_paths");
        let key = format!("{AWS_KEY}\n-----BEGIN RSA PRIVATE KEY-----\n");
        let (first, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "no task",
            &[
                ("README.md", b"hello\n"),
                (".env", key.as_bytes()),
                ("db/migrations/1.sql", b"x\n"),
            ],
        );
        response.expect(200);
        branch(&repo, "feature", "main");
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&first.id),
            "side",
            &[("README.md", b"hello\n"), ("side/a.pem", b"k\n")],
        );
        response.expect(200);
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &first.id,
            "web",
            vec![upsert("a.txt", "1\n")],
        )
        .expect(201);
        let ai = ai_auth(&repo);
        let main = head(&repo, "main");
        web_commit(
            &repo,
            &ai,
            "main",
            &main,
            "ai",
            vec![upsert("b.txt", "1\n")],
        )
        .expect(201);
        let id = open_pr(&repo, "feature", "main");
        let body = checks(&repo, id);
        assert_eq!(body["mergeable"], true);
        assert_eq!(body["checks"], json!([]));
        assert_eq!(
            body["approvals"],
            json!({"required":0,"valid":0,"approvers":[]})
        );
        merge_pr(&repo, id, json!({"dryRun":true})).expect(200);
        merge_pr(&repo, id, json!({})).expect(200);
    })
    .await;
}

#[tokio::test]
async fn config_is_validated_per_kind() {
    run(|http| {
        let (repo, _) = seed(http.clone());
        let bad = |kind: &str, config: Value, field: &str| {
            let v = expect_error(put_rule(&repo, kind, true, config), 400, "invalid_request");
            assert!(
                v["message"].as_str().unwrap().contains(field),
                "{kind}: {v}"
            );
        };
        bad("blocked_paths", json!({"patterns":[""]}), "config.patterns");
        bad(
            "blocked_paths",
            json!({"patterns":["/abs"]}),
            "config.patterns",
        );
        bad(
            "blocked_paths",
            json!({"patterns":["a//b"]}),
            "config.patterns",
        );
        bad(
            "blocked_paths",
            json!({"patterns":["x".repeat(513)]}),
            "config.patterns",
        );
        bad(
            "blocked_paths",
            json!({"patterns":vec!["x"; 51]}),
            "config.patterns",
        );
        bad("blocked_paths", json!({"unknown":1}), "config");
        bad("blocked_paths", json!([]), "config");
        bad(
            "protected_paths",
            json!({"branches":[""]}),
            "config.branches",
        );
        bad("branch_review", json!({"approvals":0}), "config.approvals");
        bad("branch_review", json!({"approvals":6}), "config.approvals");
        bad("branch_review", json!({"approvals":"two"}), "config");
        bad(
            "secret_scan",
            json!({"extraPatterns":["("]}),
            "config.extraPatterns",
        );
        bad(
            "secret_scan",
            json!({"extraPatterns":vec!["a"; 21]}),
            "config.extraPatterns",
        );
        bad(
            "commit_task_reference",
            json!({"pattern":"["}),
            "config.pattern",
        );
        bad(
            "commit_task_reference",
            json!({"pattern":""}),
            "config.pattern",
        );
        bad("ai_changes_human_approval", json!({"x":true}), "config");
        bad(
            "findings_block_merge",
            json!({"severities":[]}),
            "config.severities",
        );
        bad(
            "findings_block_merge",
            json!({"severities":["urgent"]}),
            "config.severities",
        );
        expect_error(
            put_rule(&repo, "nope", true, json!({})),
            404,
            "rule_not_found",
        );
        expect_error(
            repo.put("/rules/blocked_paths", &json!({})).send(),
            400,
            "invalid_request",
        );
        // nothing was stored by the failures
        assert!(repo.get("/rules").send().ok()["rules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|rule| rule["enabled"] == false));

        let rule = on(&repo, "branch_review", json!({"approvals":2}));
        assert_eq!(rule["kind"], "branch_review");
        assert_eq!(rule["enabled"], true);
        assert_eq!(rule["config"], json!({"branches":["main"],"approvals":2}));
        assert_eq!(rule["updatedBy"], repo.owner.email);
        assert_shape(
            &rule,
            &obj(vec![
                ("kind", T::Str),
                ("enabled", T::Bool),
                ("config", T::Any),
                ("description", T::Str),
                ("updatedAt", T::Dt),
                ("updatedBy", T::Str),
            ]),
        );
        // a partial update keeps the other part
        let rule = repo
            .put("/rules/branch_review", &json!({"enabled":false}))
            .send()
            .ok();
        assert_eq!(rule["enabled"], false);
        assert_eq!(rule["config"]["approvals"], 2);
        let rule = on(
            &repo,
            "findings_block_merge",
            json!({"severities":["critical","high","high"]}),
        );
        assert_eq!(rule["config"]["severities"], json!(["high", "critical"]));

        let audit = repo.get("/audit").query("limit", "50").send().ok();
        assert!(audit["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["action"] == "rule.update" && event["target"] == "branch_review"));
    })
    .await;
}

#[tokio::test]
async fn managing_rules_needs_the_manage_permission() {
    run(|http| {
        let (repo, _) = seed(http.clone());
        let pusher = reviewer(&repo);
        let strangers = http.new_user();
        // read is enough to list
        repo.http
            .req("GET", &repo.api("/rules"))
            .auth(&pusher.jwt())
            .send()
            .expect(200);
        let denied = repo
            .http
            .req("PUT", &repo.api("/rules/blocked_paths"))
            .auth(&pusher.jwt())
            .json(&json!({"enabled":true}))
            .send();
        expect_error(denied, 403, "permission_denied");
        repo.http
            .req("GET", &repo.api("/rules"))
            .auth(&strangers.jwt())
            .send()
            .expect(403);
        let manager = granted_user(
            &repo,
            perms_with(false, &[("canRead", true), ("canManageRepo", true)]),
        );
        repo.http
            .req("PUT", &repo.api("/rules/blocked_paths"))
            .auth(&manager.jwt())
            .json(&json!({"enabled":true}))
            .send()
            .expect(200);
        // an AI token of a manager may too, and the change is audited
        let ai = ai_auth(&repo);
        repo.put("/rules/secret_scan", &json!({"enabled":true}))
            .auth(&ai)
            .send()
            .expect(200);
    })
    .await;
}

// ------------------------------------------------------------------ blocked_paths

#[tokio::test]
async fn blocked_paths_reject_every_kind_of_change_at_every_entry_point() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        // a side branch carries a blocked file from before the rule existed
        branch(&repo, "side", "main");
        let (side, _) = try_push(
            &repo,
            &repo.auth(),
            "side",
            Some(&base.id),
            "side",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("deploy/id_rsa", b"k\n"),
            ],
        );
        let (old, _) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "old key",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("certs/old.pem", b"k\n"),
            ],
        );
        on(&repo, "blocked_paths", json!({}));

        // push: add, modify, delete
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&old.id),
            "env",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("certs/old.pem", b"k\n"),
                ("a/.env.local", b"X=1\n"),
            ],
        );
        let found = violations(response);
        assert_eq!(kinds(&found), ["blocked_paths"]);
        assert_eq!(found[0]["paths"], json!(["a/.env.local"]));
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&old.id),
            "modify",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("certs/old.pem", b"changed\n"),
            ],
        );
        assert_eq!(violations(response)[0]["paths"], json!(["certs/old.pem"]));
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&old.id),
            "delete",
            &[("README.md", b"hello\n"), ("src/app.txt", b"app\n")],
        );
        assert_eq!(violations(response)[0]["paths"], json!(["certs/old.pem"]));
        // allowed
        let (ok, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&old.id),
            "fine",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"changed\n"),
                ("certs/old.pem", b"k\n"),
            ],
        );
        response.expect(200);

        // web commit
        let response = web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &ok.id,
            "w",
            vec![upsert("x/id_rsa", "k")],
        );
        assert_eq!(kinds(&violations(response)), ["blocked_paths"]);
        let response = web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &ok.id,
            "w",
            vec![json!({"path":"certs/old.pem","action":"delete"})],
        );
        assert_eq!(kinds(&violations(response)), ["blocked_paths"]);
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &ok.id,
            "w",
            vec![upsert("x/ok.txt", "k")],
        )
        .expect(201);

        // branch merge and PR merge bring the blocked file in
        for dry in [true, false] {
            let response = repo
                .post(
                    "/branches/merge",
                    &json!({"sourceBranch":"side","targetBranch":"main","dryRun":dry}),
                )
                .send();
            assert_eq!(violations(response)[0]["paths"], json!(["deploy/id_rsa"]));
        }
        let id = open_pr(&repo, "side", "main");
        assert_eq!(
            violations(merge_pr(&repo, id, json!({"dryRun":true})))[0]["paths"],
            json!(["deploy/id_rsa"])
        );
        assert_eq!(
            kinds(&violations(merge_pr(&repo, id, json!({})))),
            ["blocked_paths"]
        );
        let pr = repo.get(&format!("/pull-requests/{id}")).send().ok();
        assert_eq!(pr["status"], "OPEN");
        // the head did not move
        assert_ne!(head(&repo, "main"), side.id);
        let body = checks(&repo, id);
        assert_eq!(body["mergeable"], false);
        assert_eq!(check(&body, "blocked_paths")["passed"], false);
        assert_eq!(
            check(&body, "blocked_paths")["details"]["paths"],
            json!(["deploy/id_rsa"])
        );

        // disabling the rule lets the merge through
        off(&repo, "blocked_paths");
        merge_pr(&repo, id, json!({})).expect(200);
    })
    .await;
}

#[tokio::test]
async fn blocked_paths_use_configured_patterns() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(
            &repo,
            "blocked_paths",
            json!({"patterns":["secrets/**","*.key"]}),
        );
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "m",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                (".env", b"ok now\n"),
                ("x.pem", b"ok\n"),
            ],
        );
        response.expect(200);
        let main = head(&repo, "main");
        let found = violations(web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &main,
            "m",
            vec![
                upsert("secrets/deep/a.txt", "1"),
                upsert("k/deploy.key", "1"),
                upsert("fine.txt", "1"),
            ],
        ));
        assert_eq!(
            found[0]["paths"],
            json!(["k/deploy.key", "secrets/deep/a.txt"])
        );
    })
    .await;
}

// ------------------------------------------------------------------ protected_paths and branch_review

#[tokio::test]
async fn protected_paths_force_a_pull_request_with_a_human_approval() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "protected_paths", json!({}));
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "m",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("db/migrations/1.sql", b"x\n"),
            ],
        );
        let found = violations(response);
        assert_eq!(kinds(&found), ["protected_paths"]);
        assert_eq!(found[0]["paths"], json!(["db/migrations/1.sql"]));
        let response = web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &base.id,
            "m",
            vec![upsert("migrations/2.sql", "x")],
        );
        assert_eq!(kinds(&violations(response)), ["protected_paths"]);
        // other paths on main and any path on other branches are fine
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &base.id,
            "m",
            vec![upsert("docs.md", "x")],
        )
        .expect(201);
        branch(&repo, "feature", "main");
        let main = head(&repo, "main");
        let feature_base = head(&repo, "feature");
        let (feature, response) = try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&feature_base),
            "f",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("db/migrations/1.sql", b"x\n"),
            ],
        );
        response.expect(200);
        assert_ne!(main, feature.id);

        // direct branch merge touching the paths is rejected too
        let found = violations(
            repo.post(
                "/branches/merge",
                &json!({"sourceBranch":"feature","targetBranch":"main"}),
            )
            .send(),
        );
        assert_eq!(kinds(&found), ["protected_paths"]);

        // a pull request needs one valid human approval
        let id = open_pr(&repo, "feature", "main");
        let body = checks(&repo, id);
        assert_eq!(body["mergeable"], false);
        assert_eq!(check(&body, "protected_paths")["passed"], false);
        assert_eq!(body["approvals"]["required"], 1);
        assert_eq!(body["approvals"]["valid"], 0);
        let found = violations(merge_pr(&repo, id, json!({})));
        assert_eq!(kinds(&found), ["protected_paths"]);
        assert_eq!(found[0]["paths"], json!(["db/migrations/1.sql"]));
        let reviewer = reviewer(&repo);
        let approved = approve(&repo, &reviewer, id).expect(200).json();
        assert_eq!(approved["mergeable"], true);
        assert_eq!(approved["approvals"]["valid"], 1);
        assert_eq!(
            approved["approvals"]["approvers"][0]["email"],
            reviewer.email
        );
        assert_eq!(approved["approvals"]["approvers"][0]["current"], true);
        merge_pr(&repo, id, json!({"dryRun":true})).expect(200);
        merge_pr(&repo, id, json!({})).expect(200);
    })
    .await;
}

#[tokio::test]
async fn branch_review_requires_pull_requests_and_the_configured_approvals() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "branch_review", json!({"approvals":2}));
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "m",
            &[("README.md", b"changed\n"), ("src/app.txt", b"app\n")],
        );
        assert_eq!(kinds(&violations(response)), ["branch_review"]);
        let response = web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &base.id,
            "m",
            vec![upsert("a.txt", "1")],
        );
        assert_eq!(kinds(&violations(response)), ["branch_review"]);
        branch(&repo, "feature", "main");
        let (feature, response) = try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&base.id),
            "f",
            &[("README.md", b"feature\n"), ("src/app.txt", b"app\n")],
        );
        response.expect(200);
        let found = violations(
            repo.post(
                "/branches/merge",
                &json!({"sourceBranch":"feature","targetBranch":"main"}),
            )
            .send(),
        );
        assert_eq!(kinds(&found), ["branch_review"]);
        // other direction: merging main into the feature branch is not restricted
        repo.post(
            "/branches/merge",
            &json!({"sourceBranch":"main","targetBranch":"feature"}),
        )
        .send()
        .expect(200);

        let id = open_pr(&repo, "feature", "main");
        let (first, second) = (reviewer(&repo), reviewer(&repo));
        assert_eq!(
            violations(merge_pr(&repo, id, json!({})))[0]["rule"],
            "branch_review"
        );
        approve(&repo, &first, id).expect(200);
        let found = violations(merge_pr(&repo, id, json!({})));
        assert!(
            found[0]["message"].as_str().unwrap().contains("needs 2"),
            "{found:?}"
        );
        let body = checks(&repo, id);
        assert_eq!(body["approvals"]["required"], 2);
        assert_eq!(body["approvals"]["valid"], 1);
        // the same person approving again does not count twice
        approve(&repo, &first, id).expect(200);
        assert_eq!(checks(&repo, id)["approvals"]["valid"], 1);
        approve(&repo, &second, id).expect(200);
        assert_eq!(checks(&repo, id)["mergeable"], true);
        merge_pr(&repo, id, json!({})).expect(200);
        assert_ne!(head(&repo, "main"), base.id);
        assert_ne!(head(&repo, "main"), feature.id);
    })
    .await;
}

// ------------------------------------------------------------------ approvals

#[tokio::test]
async fn approvals_have_trust_rules_and_expire_with_new_pushes() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "branch_review", json!({}));
        branch(&repo, "feature", "main");
        let (feature, _) = try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&base.id),
            "f",
            &[("README.md", b"feature\n"), ("src/app.txt", b"app\n")],
        );
        let id = open_pr(&repo, "feature", "main");
        // the author cannot approve; neither can an AI actor
        expect_error(approve(&repo, &repo.owner, id), 403, "self_approval");
        let other = reviewer(&repo);
        let ai = ai_auth(&repo);
        let response = repo
            .http
            .req("POST", &repo.api(&format!("/pull-requests/{id}/approval")))
            .auth(&ai)
            .json(&json!({}))
            .send();
        expect_error(response, 403, "human_approval_required");
        // read-only users cannot approve
        let reader = granted_user(
            &repo,
            perms_with(false, &[("canRead", true), ("canPull", true)]),
        );
        expect_error(approve(&repo, &reader, id), 403, "permission_denied");
        assert_eq!(checks(&repo, id)["approvals"]["valid"], 0);

        approve(&repo, &other, id).expect(200);
        let body = checks(&repo, id);
        assert_eq!(body["approvals"]["valid"], 1);
        assert_eq!(body["approvals"]["approvers"][0]["commitId"], feature.id);
        assert_shape(
            &body,
            &obj(vec![
                ("mergeable", T::Bool),
                (
                    "checks",
                    arr(obj(vec![
                        ("rule", T::Str),
                        ("passed", T::Bool),
                        ("message", T::Str),
                        ("details", T::Any),
                    ])),
                ),
                (
                    "approvals",
                    obj(vec![
                        ("required", T::Int),
                        ("valid", T::Int),
                        (
                            "approvers",
                            arr(obj(vec![
                                ("email", T::Str),
                                ("commitId", T::Str),
                                ("current", T::Bool),
                            ])),
                        ),
                    ]),
                ),
            ]),
        );
        assert_eq!(body["mergeable"], true);

        // a new push to the source branch invalidates the approval
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&feature.id),
            "f2",
            &[("README.md", b"feature 2\n"), ("src/app.txt", b"app\n")],
        );
        response.expect(200);
        let body = checks(&repo, id);
        assert_eq!(body["mergeable"], false);
        assert_eq!(body["approvals"]["valid"], 0);
        assert_eq!(body["approvals"]["approvers"][0]["current"], false);
        assert_eq!(
            violations(merge_pr(&repo, id, json!({})))[0]["rule"],
            "branch_review"
        );
        // approving again covers the new head
        approve(&repo, &other, id).expect(200);
        assert_eq!(
            checks(&repo, id)["approvals"]["approvers"][0]["current"],
            true
        );
        assert_eq!(checks(&repo, id)["mergeable"], true);

        // withdraw
        repo.http
            .req(
                "DELETE",
                &repo.api(&format!("/pull-requests/{id}/approval")),
            )
            .auth(&other.jwt())
            .send()
            .expect(204);
        assert_eq!(checks(&repo, id)["approvals"]["approvers"], json!([]));
        // closed pull requests cannot be approved
        repo.post(&format!("/pull-requests/{id}/close"), &json!({}))
            .send()
            .expect(200);
        expect_error(approve(&repo, &other, id), 400, "invalid_request");
        expect_error(
            repo.get("/pull-requests/9999/checks").send(),
            404,
            "pull_request_not_found",
        );
    })
    .await;
}

#[tokio::test]
async fn approvals_of_users_who_lost_push_access_do_not_count() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "branch_review", json!({}));
        branch(&repo, "feature", "main");
        try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&base.id),
            "f",
            &[("README.md", b"feature\n"), ("src/app.txt", b"app\n")],
        )
        .1
        .expect(200);
        let id = open_pr(&repo, "feature", "main");
        let who = reviewer(&repo);
        approve(&repo, &who, id).expect(200);
        assert_eq!(checks(&repo, id)["approvals"]["valid"], 1);
        grant(&repo, &who, perms_with(false, &[("canRead", true)]));
        assert_eq!(checks(&repo, id)["approvals"]["valid"], 0);
    })
    .await;
}

// ------------------------------------------------------------------ secret_scan

#[tokio::test]
async fn secret_scan_rejects_added_secret_lines_without_echoing_them() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "secret_scan", json!({}));
        let content = format!("line one\nkey = {AWS_KEY}\nline three\n");
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "m",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("conf/aws.txt", content.as_bytes()),
            ],
        );
        let body = expect_error(response, 403, "rule_violation");
        let text = body.to_string();
        let found = body["violations"].as_array().unwrap().clone();
        assert_eq!(kinds(&found), ["secret_scan"]);
        assert_eq!(found[0]["paths"], json!(["conf/aws.txt"]));
        assert!(found[0]["message"]
            .as_str()
            .unwrap()
            .contains("conf/aws.txt:2"));
        assert!(!text.contains(AWS_KEY), "{text}");
        assert!(!text.contains("AKIA"), "{text}");

        // web commit, private key block, generic assignment
        for (path, body) in [
            (
                "a.pem.txt",
                "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n".to_owned(),
            ),
            (
                "settings.py",
                "PASSWORD = \"correct-horse-battery\"\n".to_owned(),
            ),
            ("tok.txt", format!("x\nghp_{}\n", "a".repeat(36))),
            ("slack.txt", "xoxb-1234567890-abcdef".to_owned()),
        ] {
            let response = web_commit(
                &repo,
                &repo.owner.jwt(),
                "main",
                &base.id,
                "m",
                vec![upsert(path, &body)],
            );
            let text = response.text();
            assert_eq!(response.status, 403, "{path}: {text}");
            assert!(text.contains("rule_violation") && text.contains(path));
            assert!(
                !text.contains("correct-horse")
                    && !text.contains("OPENSSH")
                    && !text.contains("xoxb"),
                "{text}"
            );
        }
        // clean content and values that only look similar pass
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &base.id,
            "m",
            vec![upsert(
                "ok.txt",
                "password: \"short\"\nlet token = read_token();\n",
            )],
        )
        .expect(201);

        // nothing leaked into the audit trail either
        let audit = repo
            .get("/audit")
            .query("limit", "200")
            .send()
            .ok()
            .to_string();
        assert!(audit.contains("rule_violation"));
        assert!(!audit.contains(AWS_KEY) && !audit.contains("correct-horse"));
    })
    .await;
}

#[tokio::test]
async fn secret_scan_only_looks_at_added_lines_of_text_files_and_honours_extra_patterns() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        let old = format!("key = {AWS_KEY}\n");
        let before = push1(
            &repo,
            "main",
            Some(&base.id),
            "old secret",
            &[("README.md", b"hello\n"), ("leak.txt", old.as_bytes())],
        );
        on(
            &repo,
            "secret_scan",
            json!({"extraPatterns":["internal-[0-9]{4}"]}),
        );
        // the existing line is not new: adding a clean line next to it is fine
        let grown = format!("{old}more\n");
        let (second, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&before.id),
            "grow",
            &[("README.md", b"hello\n"), ("leak.txt", grown.as_bytes())],
        );
        response.expect(200);
        // a second secret line is
        let worse = format!("{grown}other = {AWS_KEY}x\nkey2 = AKIAABCDEFGHIJKLMNOP\n");
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&second.id),
            "worse",
            &[("README.md", b"hello\n"), ("leak.txt", worse.as_bytes())],
        );
        let found = violations(response);
        assert!(
            found[0]["message"].as_str().unwrap().contains("leak.txt:4"),
            "{found:?}"
        );
        // extra pattern
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&second.id),
            "extra",
            &[
                ("README.md", b"hello\n"),
                ("leak.txt", grown.as_bytes()),
                ("n.txt", b"see internal-1234 here\n"),
            ],
        );
        assert_eq!(violations(response)[0]["paths"], json!(["n.txt"]));
        // binary content is skipped
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&second.id),
            "bin",
            &[
                ("README.md", b"hello\n"),
                ("leak.txt", grown.as_bytes()),
                ("b.bin", &[0xff, 0xfe, b'A', b'K', b'I', b'A']),
            ],
        );
        response.expect(200);
    })
    .await;
}

// ------------------------------------------------------------------ commit_task_reference

#[tokio::test]
async fn commit_messages_must_reference_a_task_on_the_configured_branches() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "commit_task_reference", json!({"branches":["main"]}));
        let (bad, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "fix things",
            &[("README.md", b"x\n"), ("src/app.txt", b"app\n")],
        );
        let found = violations(response);
        assert_eq!(kinds(&found), ["commit_task_reference"]);
        assert_eq!(found[0]["commits"], json!([bad.id]));
        let found = violations(web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &base.id,
            "no ref",
            vec![upsert("a", "1")],
        ));
        assert_eq!(found[0]["commits"].as_array().unwrap().len(), 1);
        // a chain where only one commit lacks the reference
        let good = make_commit(
            Some(&base.id),
            None,
            "PROJ-12 add",
            "main",
            &[("README.md", b"x\n"), ("src/app.txt", b"app\n")],
        );
        let bad2 = make_commit(
            Some(&good.id),
            None,
            "oops",
            "main",
            &[("README.md", b"y\n"), ("src/app.txt", b"app\n")],
        );
        for commit in [&good, &bad2] {
            upload_blobs(&repo, &commit.blobs);
        }
        let found = violations(push_resp(
            &repo,
            "main",
            Some(&base.id),
            &bad2.id,
            &[&good, &bad2],
        ));
        assert_eq!(found[0]["commits"], json!([bad2.id]));
        // allowed
        let (ok, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "PROJ-7 fix things",
            &[("README.md", b"x\n"), ("src/app.txt", b"app\n")],
        );
        response.expect(200);
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &ok.id,
            "ABC2-9: web",
            vec![upsert("a", "1")],
        )
        .expect(201);
        // other branches are not covered
        branch(&repo, "feature", "main");
        try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&head(&repo, "feature")),
            "whatever",
            &[("README.md", b"z\n")],
        )
        .1
        .expect(200);
        // custom pattern, all branches
        on(
            &repo,
            "commit_task_reference",
            json!({"pattern":"^#[0-9]+ "}),
        );
        let main = head(&repo, "main");
        violations(web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &main,
            "PROJ-1 x",
            vec![upsert("b", "1")],
        ));
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &main,
            "#12 x",
            vec![upsert("b", "1")],
        )
        .expect(201);
    })
    .await;
}

// ------------------------------------------------------------------ ai_changes_human_approval

#[tokio::test]
async fn ai_cannot_change_the_default_branch_directly() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "ai_changes_human_approval", json!({}));
        let ai = ai_auth(&repo);
        let (_, response) = try_push(
            &repo,
            &ai,
            "main",
            Some(&base.id),
            "m",
            &[("README.md", b"ai\n"), ("src/app.txt", b"app\n")],
        );
        assert_eq!(kinds(&violations(response)), ["ai_changes_human_approval"]);
        let response = web_commit(&repo, &ai, "main", &base.id, "m", vec![upsert("a", "1")]);
        assert_eq!(kinds(&violations(response)), ["ai_changes_human_approval"]);
        // the same person without the AI token may
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "main",
            &base.id,
            "m",
            vec![upsert("a", "1")],
        )
        .expect(201);
        // and the AI may work on other branches
        branch(&repo, "ai/work", "main");
        let tip = head(&repo, "ai/work");
        web_commit(&repo, &ai, "ai/work", &tip, "m", vec![upsert("b", "1")]).expect(201);
        // but not merge into the default branch
        let response = repo
            .post(
                "/branches/merge",
                &json!({"sourceBranch":"ai/work","targetBranch":"main"}),
            )
            .auth(&ai)
            .send();
        assert_eq!(kinds(&violations(response)), ["ai_changes_human_approval"]);
        // the block is audited against the AI actor
        let audit = repo
            .get("/audit")
            .query("actor", "ai")
            .query("outcome", "blocked")
            .send()
            .ok();
        let blocked = audit["events"].as_array().unwrap();
        assert!(!blocked.is_empty());
        assert!(blocked
            .iter()
            .all(|event| event["reason"] == "rule_violation"
                && event["details"]["rules"] == json!(["ai_changes_human_approval"])));
    })
    .await;
}

#[tokio::test]
async fn pull_requests_with_ai_changes_need_a_human_approval() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "ai_changes_human_approval", json!({}));
        let ai = ai_auth(&repo);
        branch(&repo, "ai/work", "main");
        branch(&repo, "human/work", "main");
        web_commit(
            &repo,
            &ai,
            "ai/work",
            &base.id,
            "m",
            vec![upsert("ai.txt", "1")],
        )
        .expect(201);
        web_commit(
            &repo,
            &repo.owner.jwt(),
            "human/work",
            &base.id,
            "m",
            vec![upsert("human.txt", "1")],
        )
        .expect(201);

        // a branch with human changes only merges without approval
        let human = open_pr(&repo, "human/work", "main");
        assert_eq!(checks(&repo, human)["mergeable"], true);
        merge_pr(&repo, human, json!({})).expect(200);

        let id = open_pr(&repo, "ai/work", "main");
        let body = checks(&repo, id);
        assert_eq!(body["mergeable"], false);
        assert_eq!(check(&body, "ai_changes_human_approval")["passed"], false);
        assert_eq!(body["approvals"]["required"], 1);
        assert_eq!(
            kinds(&violations(merge_pr(&repo, id, json!({})))),
            ["ai_changes_human_approval"]
        );
        // even when the AI itself merges after a human approved
        let human_reviewer = reviewer(&repo);
        approve(&repo, &human_reviewer, id).expect(200);
        let response = repo
            .post(&format!("/pull-requests/{id}/merge"), &json!({}))
            .auth(&ai)
            .send();
        response.expect(200);
    })
    .await;
}

// ------------------------------------------------------------------ findings_block_merge

fn report(repo: &Repo, reference: &str, path: &str, severity: &str, line: u32) -> i64 {
    repo.post(
        "/findings",
        &json!({"ref":reference,"path":path,"lineStart":line,"lineEnd":line,"category":"bug",
            "severity":severity,"title":format!("problem {severity} {line}")}),
    )
    .send()
    .expect(201)
    .json()["finding"]["id"]
        .as_i64()
        .unwrap()
}

fn set_status(repo: &Repo, id: i64, status: &str) {
    repo.post(
        &format!("/findings/{id}/status"),
        &json!({"status":status,"reason":"checked"}),
    )
    .send()
    .expect(200);
}

#[tokio::test]
async fn blocking_findings_stop_branch_and_pull_request_merges() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        branch(&repo, "feature", "main");
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&base.id),
            "f",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("f.txt", b"1\n2\n3\n4\n5\n"),
            ],
        );
        response.expect(200);
        let id = open_pr(&repo, "feature", "main");
        on(&repo, "findings_block_merge", json!({}));
        // non-blocking severities do not matter
        let low = report(&repo, "feature", "f.txt", "low", 1);
        let medium = report(&repo, "feature", "f.txt", "medium", 2);
        assert_eq!(checks(&repo, id)["mergeable"], true);
        // a finding on another branch does not matter either
        report(&repo, "main", "README.md", "critical", 1);
        assert_eq!(checks(&repo, id)["mergeable"], true);

        let high = report(&repo, "feature", "f.txt", "high", 3);
        let found = violations(merge_pr(&repo, id, json!({})));
        assert_eq!(kinds(&found), ["findings_block_merge"]);
        assert_eq!(found[0]["findings"], json!([high]));
        let body = checks(&repo, id);
        assert_eq!(
            check(&body, "findings_block_merge")["details"]["findings"],
            json!([high])
        );
        let direct = violations(
            repo.post(
                "/branches/merge",
                &json!({"sourceBranch":"feature","targetBranch":"main"}),
            )
            .send(),
        );
        assert_eq!(direct[0]["findings"], json!([high]));
        violations(merge_pr(&repo, id, json!({"dryRun":true})));

        // confirmed and needs_recheck still block; closed ones do not
        set_status(&repo, high, "confirmed");
        assert_eq!(checks(&repo, id)["mergeable"], false);
        set_status(&repo, high, "needs_recheck");
        assert_eq!(checks(&repo, id)["mergeable"], false);
        let critical = report(&repo, "feature", "f.txt", "critical", 4);
        assert_eq!(
            check(&checks(&repo, id), "findings_block_merge")["details"]["findings"],
            json!([high, critical])
        );
        set_status(&repo, high, "false_positive");
        set_status(&repo, critical, "dismissed");
        assert_eq!(checks(&repo, id)["mergeable"], true);
        // configurable severities
        on(
            &repo,
            "findings_block_merge",
            json!({"severities":["medium"]}),
        );
        assert_eq!(checks(&repo, id)["mergeable"], false);
        set_status(&repo, medium, "fixed");
        set_status(&repo, low, "dismissed");
        assert_eq!(checks(&repo, id)["mergeable"], true);
        merge_pr(&repo, id, json!({})).expect(200);
    })
    .await;
}

#[tokio::test]
async fn findings_attached_to_the_pull_request_block_it() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        branch(&repo, "feature", "main");
        try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&base.id),
            "f",
            &[
                ("README.md", b"hello\n"),
                ("src/app.txt", b"app\n"),
                ("f.txt", b"1\n2\n"),
            ],
        )
        .1
        .expect(200);
        let id = open_pr(&repo, "feature", "main");
        on(&repo, "findings_block_merge", json!({}));
        let reported = repo
            .post(
                "/findings",
                &json!({"ref":"main","path":"README.md","lineStart":1,"lineEnd":1,"category":"bug",
                    "severity":"high","title":"from the PR","pullId":id}),
            )
            .send()
            .expect(201)
            .json();
        let finding = reported["finding"]["id"].as_i64().unwrap();
        let found = violations(merge_pr(&repo, id, json!({})));
        assert_eq!(found[0]["findings"], json!([finding]));
    })
    .await;
}

// ------------------------------------------------------------------ several rules at once, audit

#[tokio::test]
async fn all_failing_rules_are_reported_together_and_audited() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        on(&repo, "blocked_paths", json!({}));
        on(&repo, "secret_scan", json!({}));
        on(&repo, "commit_task_reference", json!({}));
        on(&repo, "branch_review", json!({}));
        let content = format!("key = {AWS_KEY}\n");
        let (bad, response) = try_push(
            &repo,
            &repo.auth(),
            "main",
            Some(&base.id),
            "no ref",
            &[("README.md", b"hello\n"), (".env", content.as_bytes())],
        );
        let body = expect_error(response, 403, "rule_violation");
        let found = body["violations"].as_array().unwrap();
        assert_eq!(
            kinds(found),
            [
                "blocked_paths",
                "branch_review",
                "secret_scan",
                "commit_task_reference"
            ]
        );
        assert_eq!(found[3]["commits"], json!([bad.id]));
        assert!(body["message"]
            .as_str()
            .unwrap()
            .contains("more rule violation"));
        for violation in found {
            assert!(violation["message"].as_str().unwrap().len() > 10);
            assert!(!violation.to_string().contains(AWS_KEY));
        }
        let audit = repo.get("/audit").query("outcome", "blocked").send().ok();
        let event = &audit["events"][0];
        assert_eq!(event["action"], "push");
        assert_eq!(event["reason"], "rule_violation");
        assert_eq!(
            event["details"]["rules"],
            json!([
                "blocked_paths",
                "branch_review",
                "secret_scan",
                "commit_task_reference"
            ])
        );
        // nothing moved
        assert_eq!(head(&repo, "main"), base.id);
    })
    .await;
}

// ------------------------------------------------------------------ MCP

fn rpc(http: &Http, auth: &Auth, name: &str, arguments: Value) -> Value {
    let response = http
        .req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
        .send()
        .expect(200)
        .json();
    assert!(response.get("error").is_none(), "{response}");
    response["result"].clone()
}

#[tokio::test]
async fn mcp_tools_expose_enabled_rules_and_pull_checks() {
    run(|http| {
        let (repo, base) = seed(http.clone());
        let ai = ai_auth(&repo);
        let list = http
            .req("POST", "/mcp")
            .auth(&ai)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}))
            .send()
            .ok();
        let instructions = list["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("get_rules") && instructions.contains("cannot approve"));
        let list = http
            .req("POST", "/mcp")
            .auth(&ai)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .ok();
        let tools = list["result"]["tools"].as_array().unwrap();
        for name in ["get_rules", "get_pull_checks"] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert_eq!(tool["_meta"]["fullrepo/requiredPermission"], "canRead");
        }
        let none = rpc(&http, &ai, "get_rules", json!({"repo":repo.key}));
        assert_eq!(none["structuredContent"]["rules"], json!([]));

        on(&repo, "blocked_paths", json!({"patterns":["*.secret"]}));
        on(&repo, "branch_review", json!({}));
        off(&repo, "branch_review");
        let rules = rpc(&http, &ai, "get_rules", json!({"repo":repo.key}))["structuredContent"]["rules"].clone();
        let rules = rules.as_array().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0]["kind"], "blocked_paths");
        assert_eq!(rules[0]["config"]["patterns"], json!(["*.secret"]));
        assert!(rules[0]["description"].is_string());

        on(&repo, "branch_review", json!({}));
        branch(&repo, "feature", "main");
        let (_, response) = try_push(
            &repo,
            &repo.auth(),
            "feature",
            Some(&base.id),
            "f",
            &[("README.md", b"hello\n"), ("src/app.txt", b"app\n"), ("f.txt", b"1\n")],
        );
        response.expect(200);
        let id = open_pr(&repo, "feature", "main");
        let result = rpc(&http, &ai, "get_pull_checks", json!({"repo":repo.key,"id":id}));
        assert_eq!(result["isError"], false, "{result}");
        let body = &result["structuredContent"];
        assert_eq!(body["mergeable"], false);
        assert_eq!(check(body, "branch_review")["passed"], false);
        assert_eq!(check(body, "blocked_paths")["passed"], true);
        assert_eq!(body["approvals"]["required"], 1);
        // an AI actor trying to approve is refused by the REST rule
        let denied = http
            .req("POST", &repo.api(&format!("/pull-requests/{id}/approval")))
            .auth(&ai)
            .json(&json!({}))
            .send();
        expect_error(denied, 403, "human_approval_required");
        let missing = rpc(&http, &ai, "get_pull_checks", json!({"repo":repo.key,"id":999}));
        assert_eq!(missing["isError"], true);
    })
    .await;
}
