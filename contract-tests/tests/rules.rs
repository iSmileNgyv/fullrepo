//! Repository rules (phase E): wire shapes of the rules API, the 403 `rule_violation` body, PR
//! checks and approvals, and the MCP tools.
mod common;

use common::*;
use serde_json::{json, Value};

fn mcp_jwt(user: &User) -> Auth {
    Auth::Bearer(mint_with(&user.uid, &user.email, |claims| {
        let audience = std::env::var("FULLREPO_MCP_AUDIENCE").unwrap_or_else(|_| format!("{}/mcp", base_url()));
        let scope = std::env::var("FULLREPO_MCP_REQUIRED_SCOPE").unwrap_or_else(|_| "mcp:tools".into());
        claims["aud"] = json!([audience]);
        claims["scope"] = json!(format!("openid {scope} email"));
    }))
}

fn call(auth: &Auth, name: &str, arguments: Value) -> Value {
    let body = req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
        .send()
        .expect(200)
        .json();
    assert!(body.get("error").is_none(), "{body}");
    body["result"].clone()
}

fn rule_shape() -> T {
    obj(vec![
        ("kind", T::Str),
        ("enabled", T::Bool),
        ("config", T::Any),
        ("description", T::Str),
        ("updatedAt", T::OptDt),
        ("updatedBy", T::OptStr),
    ])
}

fn checks_shape() -> T {
    obj(vec![
        ("mergeable", T::Bool),
        ("checks", arr(obj(vec![("rule", T::Str), ("passed", T::Bool), ("message", T::Str), ("details", T::Any)]))),
        (
            "approvals",
            obj(vec![
                ("required", T::Int),
                ("valid", T::Int),
                ("approvers", arr(obj(vec![("email", T::Str), ("commitId", T::Str), ("current", T::Bool)]))),
            ]),
        ),
    ])
}

fn violation_shape() -> T {
    obj(vec![("rule", T::Str), ("message", T::Str), ("paths", arr(T::Str))])
}

fn pusher(repo: &Repo) -> User {
    let user = new_user();
    grant(repo, &user, perms_with(false, &[("canRead", true), ("canPull", true), ("canPush", true)]));
    user
}

#[test]
fn rules_list_and_update_shapes() {
    let repo = new_repo();
    let list = repo.get("/rules").send().ok();
    assert_shape(&list, &obj(vec![("rules", arr(rule_shape()))]));
    let kinds: Vec<_> = list["rules"].as_array().unwrap().iter().map(|rule| rule["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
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
    assert!(list["rules"].as_array().unwrap().iter().all(|rule| rule["enabled"] == false && rule["updatedAt"].is_null()));

    let updated = repo.put("/rules/branch_review", &json!({"enabled":true,"config":{"approvals":2}})).send().ok();
    assert_shape(&updated, &rule_shape());
    assert_eq!(updated["config"], json!({"branches":["main"],"approvals":2}));
    assert_eq!(updated["updatedBy"], repo.owner.email);

    let invalid =
        expect_error(repo.put("/rules/branch_review", &json!({"enabled":true,"config":{"approvals":9}})).send(), 400, "invalid_request");
    assert!(invalid["message"].as_str().unwrap().contains("config.approvals"));
    expect_error(repo.put("/rules/nope", &json!({"enabled":true})).send(), 404, "rule_not_found");

    let reader = new_user();
    grant(&repo, &reader, perms_with(false, &[("canRead", true), ("canPush", true)]));
    req("GET", &repo.api("/rules")).auth(&reader.jwt()).send().expect(200);
    expect_error(
        req("PUT", &repo.api("/rules/blocked_paths")).auth(&reader.jwt()).json(&json!({"enabled":true})).send(),
        403,
        "permission_denied",
    );
    let events = repo.get("/audit").send().ok();
    assert!(events["events"].as_array().unwrap().iter().any(|event| event["action"] == "rule.update"));
}

#[test]
fn rule_violations_pull_checks_and_approvals() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("README.md", b"hi\n")]);
    repo.put("/rules/blocked_paths", &json!({"enabled":true})).send().expect(200);
    repo.put("/rules/branch_review", &json!({"enabled":true})).send().expect(200);

    // a direct push breaks both rules
    let bad = make_commit(Some(&base.id), None, "m", "main", &[("README.md", b"hi\n"), ("keys/id_rsa", b"k\n")]);
    upload_blobs(&repo, &bad.blobs);
    let body = expect_error(push_resp(&repo, "main", Some(&base.id), &bad.id, &[&bad]), 403, "rule_violation");
    let violations = body["violations"].as_array().unwrap();
    assert_eq!(violations.len(), 2);
    assert_shape(&violations[0], &violation_shape());
    assert_eq!(violations[0]["rule"], "blocked_paths");
    assert_eq!(violations[0]["paths"], json!(["keys/id_rsa"]));
    assert_eq!(violations[1]["rule"], "branch_review");
    let audit = repo.get("/audit").query("outcome", "blocked").send().ok();
    assert_eq!(audit["events"][0]["reason"], "rule_violation");
    assert_eq!(audit["events"][0]["details"], json!({"rules":["blocked_paths","branch_review"]}));

    // a pull request goes through checks and approval
    repo.post("/branches", &json!({"branchName":"feature","from":"main"})).send().expect(201);
    let feature = push1(&repo, "feature", Some(&base.id), "f", &[("README.md", b"feature\n")]);
    let pr = repo.post("/pull-requests", &json!({"title":"t","sourceBranch":"feature"})).send().expect(201).json();
    let id = pr["id"].as_i64().unwrap();
    let checks = repo.get(&format!("/pull-requests/{id}/checks")).send().ok();
    assert_shape(&checks, &checks_shape());
    assert_eq!(checks["mergeable"], false);
    assert_eq!(checks["approvals"], json!({"required":1,"valid":0,"approvers":[]}));
    let body = expect_error(repo.post(&format!("/pull-requests/{id}/merge"), &json!({})).send(), 403, "rule_violation");
    assert_eq!(body["violations"][0]["rule"], "branch_review");
    expect_error(repo.post(&format!("/pull-requests/{id}/merge"), &json!({"dryRun":true})).send(), 403, "rule_violation");

    let approve = |user: &User| req("POST", &repo.api(&format!("/pull-requests/{id}/approval"))).auth(&user.jwt()).json(&json!({})).send();
    expect_error(approve(&repo.owner), 403, "self_approval");
    let ai = req("POST", "/api/auth/tokens")
        .auth(&repo.owner.jwt())
        .json(&json!({"tokenName":"ai-agent","kind":"ai","agent":"bot"}))
        .send()
        .ok();
    let ai = Auth::Basic(repo.owner.email.clone(), ai["rawToken"].as_str().unwrap().to_owned());
    expect_error(
        req("POST", &repo.api(&format!("/pull-requests/{id}/approval"))).auth(&ai).json(&json!({})).send(),
        403,
        "human_approval_required",
    );
    let reviewer = pusher(&repo);
    let approved = approve(&reviewer).expect(200).json();
    assert_shape(&approved, &checks_shape());
    assert_eq!(approved["mergeable"], true);
    assert_eq!(approved["approvals"]["approvers"][0]["commitId"], feature.id);
    assert_eq!(approved["approvals"]["approvers"][0]["current"], true);

    // a new push invalidates it
    push1(&repo, "feature", Some(&feature.id), "f2", &[("README.md", b"feature 2\n")]);
    let checks = repo.get(&format!("/pull-requests/{id}/checks")).send().ok();
    assert_eq!(checks["mergeable"], false);
    assert_eq!(checks["approvals"]["valid"], 0);
    assert_eq!(checks["approvals"]["approvers"][0]["current"], false);
    approve(&reviewer).expect(200);
    req("DELETE", &repo.api(&format!("/pull-requests/{id}/approval"))).auth(&reviewer.jwt()).send().expect(204);
    approve(&reviewer).expect(200);
    repo.post(&format!("/pull-requests/{id}/merge"), &json!({})).send().expect(200);
    expect_error(approve(&reviewer), 400, "invalid_request");
}

#[test]
fn mcp_tools_list_enabled_rules_and_pull_checks() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("README.md", b"hi\n")]);
    let auth = mcp_jwt(&repo.owner);
    let rules = call(&auth, "get_rules", json!({"repo":repo.key}));
    assert_eq!(rules["structuredContent"]["rules"], json!([]));
    repo.put("/rules/secret_scan", &json!({"enabled":true})).send().expect(200);
    let rules = call(&auth, "get_rules", json!({"repo":repo.key}));
    let rules = rules["structuredContent"]["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert_shape(&rules[0], &rule_shape());
    assert_eq!(rules[0]["kind"], "secret_scan");

    repo.post("/branches", &json!({"branchName":"feature","from":"main"})).send().expect(201);
    push1(&repo, "feature", Some(&base.id), "f", &[("README.md", b"feature\n")]);
    let id = repo.post("/pull-requests", &json!({"title":"t","sourceBranch":"feature"})).send().expect(201).json()["id"].clone();
    let checks = call(&auth, "get_pull_checks", json!({"repo":repo.key,"id":id}));
    assert_eq!(checks["isError"], false);
    assert_eq!(checks["structuredContent"]["mergeable"], true);
    assert_eq!(checks["structuredContent"]["checks"], json!([]));
}
