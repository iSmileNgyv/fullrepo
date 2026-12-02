mod common;

use common::*;
use serde_json::json;

#[test]
fn task_tokens_match_wire_contract_and_enforce_delegated_writes() {
    let repo = new_repo();
    let response =
        repo.post("/task-tokens", &json!({"name":"aihub-task","writablePaths":["src/"],"canMerge":false})).send().expect(201).json();
    assert_shape(
        &response,
        &obj(vec![
            ("id", T::Int),
            ("name", T::Str),
            ("token", T::Str),
            ("email", T::Str),
            ("expiresAt", T::Dt),
            ("repoKey", T::Str),
            ("writablePaths", arr(T::Str)),
            ("canMerge", T::Bool),
            ("kind", T::Str),
            ("agent", T::OptStr),
            ("taskRef", T::OptStr),
            ("branch", T::OptStr),
            ("finishedAt", T::OptDt),
            ("finishStatus", T::OptStr),
        ]),
    );
    assert_eq!(response["repoKey"], repo.key);
    assert_eq!(response["email"], repo.owner.email);
    assert_eq!(response["writablePaths"], json!(["src/"]));
    let raw = response["token"].as_str().unwrap();
    assert!(raw.starts_with("fr_"));
    assert_eq!(raw.len(), 46);
    let auth = Auth::Basic(repo.owner.email.clone(), raw.to_owned());
    let attempt = |paths| repo.post("/task-tokens", &json!({"name":"child","writablePaths":paths,"canMerge":true})).auth(&auth).send();
    expect_error(attempt(json!(["src-sibling/"])), 403, "forbidden");
    let child = attempt(json!(["src/file"])).expect(201).json();
    assert_eq!(child["canMerge"], false);
    assert_eq!(child["expiresAt"], response["expiresAt"]);
    let child_auth = Auth::Basic(child["email"].as_str().unwrap().to_owned(), child["token"].as_str().unwrap().to_owned());

    let push = |name: &str, contents: &[u8]| {
        let commit = make_commit(None, None, "task", "main", &[(name, contents)]);
        upload_blobs(&repo, &commit.blobs);
        repo.sync_post("/push", &json!({"branch":"main","expectedHead":null,"newHead":commit.id,"commits":[commit.json]}))
            .auth(&child_auth)
            .send()
    };
    assert_eq!(expect_error(push("src/other", b"blocked"), 403, "path_forbidden")["paths"], json!(["src/other"]));
    push("src/file", b"allowed").expect(200);

    let summary = repo.get("/task-tokens").send().ok();
    assert_shape(
        &summary,
        &obj(vec![(
            "tokens",
            arr(obj(vec![
                ("id", T::Int),
                ("name", T::Str),
                ("ownerEmail", T::Str),
                ("prefix", T::Str),
                ("writablePaths", arr(T::Str)),
                ("canMerge", T::Bool),
                ("kind", T::Str),
                ("agent", T::OptStr),
                ("createdAt", T::Dt),
                ("expiresAt", T::Dt),
                ("lastUsedAt", T::OptDt),
                ("revoked", T::Bool),
                ("parentTokenId", T::OptInt),
                ("taskRef", T::OptStr),
                ("branch", T::OptStr),
                ("finishedAt", T::OptDt),
                ("finishStatus", T::OptStr),
            ])),
        )]),
    );
    assert_eq!(summary["tokens"][0]["parentTokenId"], response["id"]);
    assert!(summary["tokens"][0]["lastUsedAt"].is_string());
    assert_eq!(summary["tokens"][1]["prefix"], &raw[..10]);

    let picker = repo.get("/tokens").send().ok();
    assert_shape(
        &picker,
        &obj(vec![(
            "tokens",
            arr(obj(vec![
                ("id", T::Int),
                ("name", T::Str),
                ("ownerEmail", T::Str),
                ("prefix", T::Str),
                ("expiresAt", T::OptDt),
                ("revoked", T::Bool),
            ])),
        )]),
    );
    assert_eq!(picker["tokens"][0]["id"], child["id"]);
    assert_eq!(picker["tokens"][1]["id"], response["id"]);
    assert_eq!(picker["tokens"][2]["id"], repo.pat.id);
    repo.delete(&format!("/task-tokens/{}", response["id"])).send().expect(204);
    expect_error(repo.get("/info").auth(&child_auth).send(), 401, "unauthorized");
    assert_eq!(repo.get("/tokens").send().ok()["tokens"].as_array().unwrap().len(), 1);
}

#[test]
fn task_token_management_errors_match_the_contract() {
    let repo = new_repo();
    for (ttl, paths) in [(0, json!(["src/"])), (120, json!(["../secret"]))] {
        expect_error(
            repo.post("/task-tokens", &json!({"name":"invalid","ttlMinutes":ttl,"writablePaths":paths})).send(),
            400,
            "invalid_request",
        );
    }
    let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
    expect_error(repo.post("/task-tokens", &json!({"name":"denied","writablePaths":["/"]})).auth(&reader.jwt()).send(), 403, "forbidden");
    expect_error(repo.get("/tokens").auth(&reader.jwt()).send(), 403, "forbidden");
    assert_eq!(repo.get("/task-tokens").auth(&reader.jwt()).send().ok(), json!({"tokens":[]}));
    expect_error(repo.delete("/task-tokens/0").send(), 404, "token_not_found");
}
