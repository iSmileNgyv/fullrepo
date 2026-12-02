//! Agent identity and repository audit events.
mod common;

use common::*;
use serde_json::{json, Value};

fn identity(auth: &Auth) -> Value {
    req("GET", "/api/auth/self").auth(auth).send().ok()
}

fn task_auth(repo: &Repo, token: &Value) -> Auth {
    Auth::Basic(repo.owner.email.clone(), token["token"].as_str().unwrap().to_owned())
}

#[test]
fn pat_and_task_tokens_report_kind_and_agent_and_enforce_ai_lineage() {
    let repo = new_repo();
    let create_pat = |body| req("POST", "/api/auth/tokens").auth(&repo.owner.jwt()).json(&body).send();
    let pat = create_pat(json!({"tokenName":"audit-agent","kind":"ai","agent":"  Example AI  "})).ok();
    assert_eq!(pat["kind"], "ai");
    assert_eq!(pat["agent"], "Example AI");
    let pat_auth = Auth::Basic(repo.owner.email.clone(), pat["rawToken"].as_str().unwrap().to_owned());

    for (auth, kind, agent) in
        [(repo.owner.jwt(), "human", Value::Null), (repo.auth(), "human", Value::Null), (pat_auth.clone(), "ai", json!("Example AI"))]
    {
        let actor = identity(&auth);
        assert_eq!(actor["actorKind"], kind);
        assert_eq!(actor["agent"], agent);
    }
    let pats = req("GET", "/api/auth/tokens").auth(&repo.owner.jwt()).send().ok();
    assert!(pats
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["id"] == pat["id"] && entry["kind"] == "ai" && entry["agent"] == "Example AI"));
    for body in [
        json!({"tokenName":"bad","kind":"bot"}),
        json!({"tokenName":"bad","agent":"human cannot have an agent"}),
        json!({"tokenName":"bad","kind":"ai","agent":"  "}),
        json!({"tokenName":"bad","kind":"ai","agent":"a\nb"}),
        json!({"tokenName":"bad","kind":"ai","agent":"x".repeat(101)}),
    ] {
        expect_error(create_pat(body), 400, "invalid_request");
    }

    let task = |auth: &Auth, fields: Value| {
        let mut body = json!({"name":"audit-task","writablePaths":["src/"]});
        body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        repo.post("/task-tokens", &body).auth(auth).send()
    };
    let default = task(&repo.owner.jwt(), json!({})).expect(201).json();
    assert_eq!(default["kind"], "ai");
    assert!(default["agent"].is_null());
    let human = task(&repo.owner.jwt(), json!({"kind":"human"})).expect(201).json();
    assert_eq!(human["kind"], "human");
    assert!(human["agent"].is_null());
    let parent = task(&pat_auth, json!({})).expect(201).json();
    let parent_auth = task_auth(&repo, &parent);
    let child = task(&parent_auth, json!({"kind":"ai"})).expect(201).json();
    for (token, agent) in [(&parent, "Example AI"), (&child, "Example AI")] {
        assert_eq!(token["kind"], "ai");
        assert_eq!(token["agent"], agent);
        let actor = identity(&task_auth(&repo, token));
        assert_eq!(actor["actorKind"], "ai");
        assert_eq!(actor["agent"], agent);
    }
    let override_agent = task(&parent_auth, json!({"agent":"Child agent"})).expect(201).json();
    assert_eq!(override_agent["agent"], "Child agent");
    for auth in [&pat_auth, &parent_auth] {
        let error = expect_error(task(auth, json!({"kind":"human"})), 400, "invalid_request");
        assert!(error["message"].as_str().unwrap().starts_with("kind:"));
    }
    let listing = repo.get("/task-tokens").send().ok();
    for token in [default, human, parent, child, override_agent] {
        let row = listing["tokens"].as_array().unwrap().iter().find(|row| row["id"] == token["id"]).unwrap();
        assert_eq!(row["kind"], token["kind"]);
        assert_eq!(row["agent"], token["agent"]);
    }
    req("DELETE", &format!("/api/auth/tokens/{}", pat["id"])).auth(&repo.owner.jwt()).send().expect(204);
}

#[test]
fn successful_mutations_audit_metadata_after_commit() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "private push message", &[("base", b"private file contents")]);
    repo.post("/branches", &json!({"branchName":"feature"})).send().expect(201);
    let authored = repo
        .post(
            "/commits",
            &json!({
                "branch":"feature","expectedParentCommit":base.id,"message":"private authoring message",
                "changes":[{"path":"new","action":"upsert","content":b64(b"private file contents")}]
            }),
        )
        .send()
        .expect(201)
        .json();

    let merge = json!({"sourceBranch":"feature","targetBranch":"main","strategy":"fast-forward"});
    let mut dry = merge.clone();
    dry["dryRun"] = json!(true);
    repo.post("/branches/merge", &dry).send().expect(200);
    repo.post("/branches/merge", &merge).send().expect(200);

    let next = push1(&repo, "feature", authored["id"].as_str(), "feature update", &[("new", b"new"), ("base", b"base")]);
    let pr = repo.post("/pull-requests", &json!({"title":"test","sourceBranch":"feature"})).send().expect(201).json();
    repo.post(&format!("/pull-requests/{}/merge", pr["id"]), &json!({"strategy":"fast-forward"})).send().expect(200);
    repo.post("/tags/v1", &json!({"commitId":next.id})).send().expect(201);
    repo.delete("/tags/v1").send().expect(204);
    repo.delete("/branches/feature").send().expect(200);
    let task = repo.post("/task-tokens", &json!({"name":"task","agent":"Example AI","writablePaths":["src/"]})).send().expect(201).json();
    repo.delete(&format!("/task-tokens/{}", task["id"])).send().expect(204);

    let log = repo.get("/audit").send().ok();
    let events = log["events"].as_array().unwrap();
    let actions: Vec<_> = events.iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(
        actions,
        [
            "token.revoke",
            "token.create",
            "branch.delete",
            "tag.delete",
            "tag.create",
            "merge",
            "push",
            "merge",
            "commit.create",
            "branch.create",
            "push"
        ]
    );
    assert!(events
        .iter()
        .all(|e| e["outcome"] == "allowed" && e["reason"].is_null() && e["actorKind"] == "human" && e["userEmail"] == repo.owner.email));
    assert_eq!(events[0]["details"], json!({"tokenId":task["id"]}));
    assert_eq!(
        events[1]["details"],
        json!({"tokenId":task["id"],"kind":"ai","agent":"Example AI","writablePaths":["src/"],"canMerge":false,"expiresAt":task["expiresAt"]})
    );
    assert_eq!(events[5]["details"], json!({"source":"feature","target":"main","commit":next.id,"pullId":pr["id"]}));
    assert_eq!(events[7]["details"], json!({"source":"feature","target":"main","commit":authored["id"]}));
    assert_eq!(events[8]["details"], json!({"branch":"feature","commit":authored["id"],"paths":1}));
    assert_eq!(events[10]["details"], json!({"branch":"main","from":null,"to":base.id,"commits":1,"paths":1}));
    assert_eq!(events[10]["tokenId"], repo.pat.id);
    assert_eq!(events[10]["tokenName"], "cli");
    assert_eq!(events[10]["tokenPrefix"], &repo.pat.raw[..10]);
    assert!(log["nextBefore"].is_null());
    let serialized = log.to_string();
    for secret in [
        repo.pat.raw.as_str(),
        task["token"].as_str().unwrap(),
        "private push message",
        "private authoring message",
        "private file contents",
    ] {
        assert!(!serialized.contains(secret), "audit event contains sensitive data");
    }
}

#[test]
fn audit_queries_filter_paginate_and_summarize_reads_and_denials() {
    let repo = new_repo();
    let task = repo.post("/task-tokens", &json!({"name":"reader","agent":"Example AI","writablePaths":["src/"]})).send().expect(201).json();
    let ai = task_auth(&repo, &task);
    let raw = task["token"].as_str().unwrap();
    repo.get("/info").send().expect(200);
    repo.get("/info").auth(&ai).query("secret", raw).send().expect(200);
    req("HEAD", &repo.api("/info")).auth(&ai).send().expect(200);
    expect_error(repo.get(&format!("/branches/{raw}")).auth(&ai).send(), 404, "branch_not_found");
    expect_error(req("PATCH", &repo.api("/info")).auth(&ai).send(), 405, "method_not_allowed");

    let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
    for path in ["/audit", "/audit/summary"] {
        expect_error(repo.get(path).auth(&reader.jwt()).send(), 403, "permission_denied");
        expect_error(repo.get(path).auth(&ai).send(), 403, "permission_denied");
    }

    let paths: Vec<_> = (0..21).map(|i| format!("locked/{i:02}")).collect();
    let files: Vec<_> = paths.iter().map(|path| (path.as_str(), b"blocked".as_slice())).collect();
    let commit = make_commit(None, None, "blocked push", "main", &files);
    upload_blobs(&repo, &commit.blobs);
    let response =
        repo.sync_post("/push", &json!({"branch":"main","expectedHead":null,"newHead":commit.id,"commits":[commit.json]})).auth(&ai).send();
    assert_eq!(expect_error(response, 403, "path_forbidden")["paths"], json!(paths));

    let blocked = repo
        .get("/audit")
        .query("actor", "ai")
        .query("outcome", "blocked")
        .query("action", "push")
        .query("tokenId", &task["id"].to_string())
        .send()
        .ok();
    let denied = &blocked["events"][0];
    assert_shape(
        denied,
        &obj(vec![
            ("id", T::Int),
            ("occurredAt", T::Dt),
            ("actorKind", T::Str),
            ("agent", T::OptStr),
            ("userEmail", T::OptStr),
            ("tokenId", T::OptInt),
            ("tokenName", T::OptStr),
            ("tokenPrefix", T::OptStr),
            ("action", T::Str),
            ("target", T::OptStr),
            ("outcome", T::Str),
            ("reason", T::OptStr),
            ("details", obj(vec![("paths", arr(T::Str))])),
        ]),
    );
    assert_eq!(blocked["events"].as_array().unwrap().len(), 1);
    assert_eq!(denied["reason"], "path_forbidden");
    assert_eq!(denied["details"]["paths"], json!(paths[..20]));
    let allowed_reads = repo.get("/audit").query("outcome", "allowed").query("action", "repo.read").send().ok();
    let reads = allowed_reads["events"].as_array().unwrap();
    assert_eq!(reads.len(), 2);
    assert!(reads.iter().all(|event| event["actorKind"] == "ai"
        && event["target"] == "/info"
        && event["details"] == json!({"route":"/api/repositories/{key}/info"})));
    let failed = repo.get("/audit").query("outcome", "failed").send().ok();
    let failures = failed["events"].as_array().unwrap();
    assert_eq!(failures.len(), 2);
    assert_eq!(failures[0]["reason"], "method_not_allowed");
    assert_eq!(failures[0]["action"], "repo.write");
    assert_eq!(failures[1]["reason"], "branch_not_found");
    assert_eq!(failures[1]["target"], "/branches/[redacted]");

    let all = repo.get("/audit").send().ok();
    assert!(!all.to_string().contains(raw), "audit log contains a raw token");
    let events = all["events"].as_array().unwrap();
    assert_eq!(events.len(), 10);
    assert!(events.windows(2).all(|pair| pair[0]["id"].as_i64() > pair[1]["id"].as_i64()));
    let page1 = repo.get("/audit").query("limit", "3").send().ok();
    assert_eq!(page1["events"], json!(events[..3]));
    assert_eq!(page1["nextBefore"], events[2]["id"]);
    let page2 = repo.get("/audit").query("before", &page1["nextBefore"].to_string()).send().ok();
    assert_eq!(page2["events"], json!(events[3..]));
    assert!(page2["nextBefore"].is_null());

    let summary = repo.get("/audit/summary").query("days", "7").send().ok();
    assert_shape(
        &summary,
        &obj(vec![
            ("since", T::Dt),
            ("total", T::Int),
            ("ai", T::Int),
            ("blocked", T::Int),
            (
                "agents",
                arr(obj(vec![("agent", T::OptStr), ("tokens", T::Int), ("events", T::Int), ("blocked", T::Int), ("lastSeenAt", T::Dt)])),
            ),
        ]),
    );
    assert_eq!(summary["total"], 10);
    assert_eq!(summary["ai"], 7);
    assert_eq!(summary["blocked"], 5);
    assert_eq!(summary["agents"], json!([{"agent":"Example AI","tokens":1,"events":7,"blocked":3,"lastSeenAt":events[0]["occurredAt"]}]));
    expect_error(repo.get("/audit").query("limit", "201").send(), 400, "invalid_request");
    expect_error(repo.get("/audit/summary").query("days", "0").send(), 400, "invalid_request");
}
