mod common;

use common::*;
use serde_json::{json, Value};

fn credential(token: &Value) -> Auth {
    Auth::Basic(token["email"].as_str().unwrap().into(), token["token"].as_str().unwrap().into())
}

fn summary_shape() -> T {
    obj(vec![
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
    ])
}

fn rpc(auth: &Auth, name: &str, arguments: Value) -> Value {
    let response = req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
        .send()
        .expect(200)
        .json();
    response["result"].clone()
}

#[test]
fn task_branch_finish_and_view_match_the_wire_contract() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("README.md", b"hi\n")]);
    expect_error(repo.post("/task-tokens", &json!({"name":"t","writablePaths":["src/"],"taskRef":"bad ref"})).send(), 400, "invalid_request");
    let token = repo
        .post("/task-tokens", &json!({"name":"task","writablePaths":["src/"],"canMerge":true,"taskRef":"MT-227"}))
        .send()
        .expect(201)
        .json();
    assert_eq!(token["taskRef"], "MT-227");
    assert_eq!(token["branch"], "ai/MT-227");
    assert_eq!(token["finishedAt"], Value::Null);
    assert_eq!(token["finishStatus"], Value::Null);
    assert_eq!(repo.get("/branches/ai/MT-227").send().ok()["headCommitId"], json!(base.id));
    let auth = credential(&token);

    // The branch lock.
    let work = make_commit(Some(&base.id), None, "work", "ai/MT-227", &[("README.md", b"hi\n"), ("src/a.txt", b"a")]);
    upload_blobs(&repo, &work.blobs);
    let push = |branch: &str, expected: &str| {
        repo.sync_post("/push", &json!({"branch":branch,"expectedHead":expected,"newHead":work.id,"commits":[work.json]}))
            .auth(&auth)
            .send()
    };
    expect_error(push("main", &base.id), 403, "task_branch_only");
    push("ai/MT-227", &base.id).expect(200);
    expect_error(repo.post("/tags/v1", &json!({"commitId":base.id})).auth(&auth).send(), 403, "task_branch_only");
    expect_error(repo.post("/branches", &json!({"branchName":"other"})).auth(&auth).send(), 403, "task_branch_only");
    expect_error(
        repo.post("/branches/merge", &json!({"sourceBranch":"ai/MT-227","targetBranch":"main"})).auth(&auth).send(),
        403,
        "task_branch_only",
    );
    repo.post("/pull-requests", &json!({"title":"Task PR","sourceBranch":"ai/MT-227"})).auth(&auth).send().expect(201);

    // Task view.
    let list = repo.get("/tasks").send().ok();
    assert_shape(
        &list,
        &obj(vec![
            (
                "tasks",
                arr(obj(vec![
                    ("taskRef", T::Str),
                    ("branch", T::OptStr),
                    ("tokens", T::Int),
                    ("activeTokens", T::Int),
                    ("lastActivityAt", T::Dt),
                    ("finishStatus", T::OptStr),
                ])),
            ),
            ("nextBefore", T::OptStr),
        ]),
    );
    assert_eq!(list["tasks"][0]["taskRef"], "MT-227");
    let view = repo.get("/tasks/MT-227").send().ok();
    assert_shape(
        &view,
        &obj(vec![
            ("taskRef", T::Str),
            ("branch", T::Str),
            ("branchHead", T::OptStr),
            ("defaultBranch", T::Str),
            ("tokens", arr(summary_shape())),
            (
                "changes",
                obj(vec![
                    ("baseCommitId", T::OptStr),
                    ("headCommitId", T::OptStr),
                    ("files", arr(obj(vec![("path", T::Str), ("change", T::Str)]))),
                    ("truncated", T::Bool),
                ]),
            ),
            ("blocked", arr(T::Any)),
            ("findings", arr(T::Any)),
            ("pulls", arr(obj(vec![("id", T::Int), ("title", T::Str), ("status", T::Str), ("targetBranch", T::Str)]))),
            ("reports", arr(obj(vec![("pageId", T::Int), ("title", T::Str), ("version", T::Int), ("updatedAt", T::Dt)]))),
        ]),
    );
    assert_eq!(view["changes"]["files"], json!([{"path":"src/a.txt","change":"ADDED"}]));
    assert_eq!(view["blocked"][0]["reason"], "task_branch_only");
    assert_eq!(view["pulls"].as_array().unwrap().len(), 1);
    expect_error(repo.get("/tasks/none").send(), 404, "task_not_found");

    // MCP.
    let scope = rpc(&auth, "get_task_scope", json!({}));
    assert_eq!(scope["isError"], false);
    assert_eq!(scope["structuredContent"]["taskRef"], "MT-227");
    assert_eq!(scope["structuredContent"]["branch"], "ai/MT-227");
    assert_eq!(scope["structuredContent"]["writablePaths"], json!(["src/"]));
    assert_eq!(rpc(&repo.auth(), "get_task_scope", json!({}))["isError"], true);
    assert_eq!(rpc(&auth, "get_task", json!({"repo":repo.key,"taskRef":"MT-227"}))["structuredContent"]["branch"], "ai/MT-227");

    // Finish.
    let stranger = granted_user(&repo, perms_with(false, &[("canRead", true)]));
    let finish = |who: &Auth, id: &Value, status: &str| {
        req("POST", &repo.api(&format!("/task-tokens/{id}/finish")))
            .auth(who)
            .json(&json!({"status":status,"summary":"## Done"}))
            .send()
    };
    expect_error(finish(&stranger.jwt(), &token["id"], "done"), 403, "forbidden");
    expect_error(finish(&auth, &token["id"], "bogus"), 400, "invalid_request");
    let done = finish(&auth, &token["id"], "done").expect(200).json();
    assert_shape(
        &done,
        &obj(vec![("token", summary_shape()), ("report", obj(vec![("pageId", T::Int), ("version", T::Int)]))]),
    );
    assert_eq!(done["token"]["finishStatus"], "done");
    assert_eq!(done["token"]["revoked"], true);
    assert_eq!(done["report"]["version"], 1);
    expect_error(finish(&repo.owner.jwt(), &token["id"], "done"), 409, "task_already_finished");
    expect_error(repo.get("/info").auth(&auth).send(), 401, "unauthorized");
    let page = repo.get(&format!("/docs/{}", done["report"]["pageId"])).send().ok();
    assert_eq!((page["section"].as_str(), page["title"].as_str()), (Some("reports"), Some("Task MT-227")));
    assert_eq!(page.get("stats"), Some(&serde_json::Value::Null));
    let again = repo
        .post("/task-tokens", &json!({"name":"second","writablePaths":["src/"],"taskRef":"MT-227"}))
        .send()
        .expect(201)
        .json();
    let second = finish(&repo.owner.jwt(), &again["id"], "failed").expect(200).json();
    assert_eq!(second["report"]["pageId"], done["report"]["pageId"]);
    assert_eq!(second["report"]["version"], 2);
    let plain = repo.post("/task-tokens", &json!({"name":"p","writablePaths":["src/"]})).send().expect(201).json();
    expect_error(finish(&repo.owner.jwt(), &plain["id"], "done"), 400, "invalid_request");
    let events = repo.get("/audit?action=task.finish").send().ok();
    assert_eq!(events["events"].as_array().unwrap().len(), 2);
}
