mod common;

use common::*;
use serde_json::{json, Value};

fn issue(repo: &Repo, caller: &Auth, body: Value) -> Resp {
    let mut request = json!({"name":"task","writablePaths":["src/"],"canMerge":true});
    for (key, value) in body.as_object().unwrap() {
        request[key] = value.clone();
    }
    repo.http
        .req("POST", &repo.api("/task-tokens"))
        .auth(caller)
        .json(&request)
        .send()
}

fn task(repo: &Repo, task_ref: &str) -> Value {
    issue(repo, &repo.owner.jwt(), json!({"taskRef":task_ref}))
        .expect(201)
        .json()
}

fn credential(token: &Value) -> Auth {
    Auth::Basic(
        token["email"].as_str().unwrap().into(),
        token["token"].as_str().unwrap().into(),
    )
}

fn as_token(repo: &Repo, auth: &Auth, method: &str, tail: &str, body: Option<&Value>) -> Resp {
    let request = repo.http.req(method, &repo.api(tail)).auth(auth);
    match body {
        Some(body) => request.json(body).send(),
        None => request.send(),
    }
}

fn finish(repo: &Repo, auth: &Auth, id: &Value, status: &str, summary: &str) -> Resp {
    as_token(
        repo,
        auth,
        "POST",
        &format!("/task-tokens/{id}/finish"),
        Some(&json!({"status":status,"summary":summary})),
    )
}

fn push_as(repo: &Repo, auth: &Auth, branch: &str, expected: &str, commit: &Cm) -> Resp {
    upload_blobs(repo, &commit.blobs);
    repo.sync_post(
        "/push",
        &json!({"branch":branch,"expectedHead":expected,"newHead":commit.id,"commits":[commit.json]}),
    )
    .auth(auth)
    .send()
}

fn seed(http: &Http) -> (Repo, Cm) {
    let repo = http.new_repo();
    let base = push1(&repo, "main", None, "base", &[("README.md", b"hi\n")]);
    (repo, base)
}

fn audit(repo: &Repo, query: &str) -> Vec<Value> {
    repo.get(&format!("/audit?{query}")).send().ok()["events"]
        .as_array()
        .unwrap()
        .clone()
}

fn mcp(auth: &Auth, http: &Http, method: &str, params: Value) -> Value {
    http.req("POST", "/mcp")
        .auth(auth)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .ok()["result"]
        .clone()
}

fn tool(auth: &Auth, http: &Http, name: &str, arguments: Value) -> Value {
    mcp(
        auth,
        http,
        "tools/call",
        json!({"name":name,"arguments":arguments}),
    )
}

#[tokio::test]
async fn task_ref_creates_or_reuses_the_task_branch() {
    run(|http| {
        let (repo, base) = seed(&http);
        let first = task(&repo, "MT-227");
        assert_eq!(first["taskRef"], "MT-227");
        assert_eq!(first["branch"], "ai/MT-227");
        assert_eq!(first["finishedAt"], Value::Null);
        let branch = repo.get("/branches/ai/MT-227").send().expect(200).json();
        assert_eq!(branch["headCommitId"], json!(base.id));
        let created = audit(&repo, "action=branch.create");
        assert_eq!(created.len(), 1);
        assert_eq!(created[0]["target"], "ai/MT-227");

        // The second token reuses the branch: no new audit event.
        let second = task(&repo, "MT-227");
        assert_eq!(second["branch"], "ai/MT-227");
        assert_eq!(audit(&repo, "action=branch.create").len(), 1);

        // `from` selects the start point of a new branch.
        let other = push1(
            &repo,
            "main",
            Some(&base.id),
            "two",
            &[("README.md", b"two\n")],
        );
        let from = issue(
            &repo,
            &repo.owner.jwt(),
            json!({"taskRef":"MT-228","from":base.id}),
        )
        .expect(201)
        .json();
        assert_eq!(from["branch"], "ai/MT-228");
        assert_eq!(
            repo.get("/branches/ai/MT-228").send().ok()["headCommitId"],
            json!(base.id)
        );
        assert_ne!(base.id, other.id);
        expect_error(
            issue(
                &repo,
                &repo.owner.jwt(),
                json!({"taskRef":"MT-229","from":"nope"}),
            ),
            404,
            "ref_not_found",
        );

        // Without a task reference nothing changes.
        let plain = issue(&repo, &repo.owner.jwt(), json!({}))
            .expect(201)
            .json();
        assert_eq!(plain["taskRef"], Value::Null);
        assert_eq!(plain["branch"], Value::Null);
        let listed = repo.get("/task-tokens").send().ok();
        assert!(listed["tokens"].as_array().unwrap().iter().all(|token| {
            ["taskRef", "branch", "finishedAt", "finishStatus"]
                .iter()
                .all(|key| token.get(key).is_some())
        }));
    })
    .await;
}

#[tokio::test]
async fn invalid_task_refs_and_missing_branch_permission_are_rejected() {
    run(|http| {
        let (repo, _) = seed(&http);
        for bad in ["", "-x", ".x", "a b", "a/b", "x..y", "é", &"a".repeat(101)] {
            let error = expect_error(
                issue(&repo, &repo.owner.jwt(), json!({"taskRef":bad})),
                400,
                "invalid_request",
            );
            assert!(error["message"].as_str().unwrap().contains("taskRef"));
        }
        let pusher = granted_user(
            &repo,
            perms_with(
                false,
                &[("canRead", true), ("canPull", true), ("canPush", true)],
            ),
        );
        let denied = issue(&repo, &pusher.jwt(), json!({"taskRef":"MT-1"}));
        expect_error(denied, 403, "forbidden");
        assert_eq!(repo.get("/branches/ai/MT-1").send().status, 404);
        // An existing branch is reused without the permission.
        task(&repo, "MT-1");
        issue(&repo, &pusher.jwt(), json!({"taskRef":"MT-1"})).expect(201);
    })
    .await;
}

#[tokio::test]
async fn task_branch_lock_covers_every_head_moving_path() {
    run(|http| {
        let (repo, base) = seed(&http);
        repo.post("/branches", &json!({"branchName":"temp","from":"main"}))
            .send()
            .expect(201);
        let token = task(&repo, "MT-7");
        let auth = credential(&token);
        let work = make_commit(
            Some(&base.id),
            None,
            "work",
            "ai/MT-7",
            &[("README.md", b"hi\n"), ("src/a.txt", b"a")],
        );
        push_as(&repo, &auth, "ai/MT-7", &base.id, &work).expect(200);
        // writablePaths still applies inside the branch.
        let outside = make_commit(
            Some(&work.id),
            None,
            "outside",
            "ai/MT-7",
            &[("README.md", b"changed"), ("src/a.txt", b"a")],
        );
        expect_error(
            push_as(&repo, &auth, "ai/MT-7", &work.id, &outside),
            403,
            "path_forbidden",
        );

        let other = make_commit(
            Some(&base.id),
            None,
            "main",
            "main",
            &[("README.md", b"hi\n"), ("src/b.txt", b"b")],
        );
        let locked = |response: Resp| {
            let error = expect_error(response, 403, "task_branch_only");
            assert!(error["message"].as_str().unwrap().contains("ai/MT-7"));
        };
        locked(push_as(&repo, &auth, "main", &base.id, &other));
        locked(as_token(
            &repo,
            &auth,
            "POST",
            "/commits",
            Some(
                &json!({"branch":"main","expectedParentCommit":base.id,"message":"m",
                "changes":[{"path":"src/w.txt","action":"upsert","content":b64(b"w")}]}),
            ),
        ));
        locked(as_token(
            &repo,
            &auth,
            "POST",
            "/branches/merge",
            Some(&json!({"sourceBranch":"ai/MT-7","targetBranch":"main"})),
        ));
        locked(as_token(
            &repo,
            &auth,
            "POST",
            "/tags/v1",
            Some(&json!({"commitId":base.id})),
        ));
        locked(as_token(
            &repo,
            &auth,
            "POST",
            "/branches",
            Some(&json!({"branchName":"elsewhere"})),
        ));
        locked(as_token(&repo, &auth, "DELETE", "/branches/temp", None));
        locked(as_token(&repo, &auth, "DELETE", "/branches/ai/MT-7", None));
        repo.post("/tags/old", &json!({"commitId":base.id}))
            .send()
            .expect(201);
        locked(as_token(&repo, &auth, "DELETE", "/tags/old", None));
        // Pull requests move no head: opening one and merging main into the task branch are fine.
        as_token(
            &repo,
            &auth,
            "POST",
            "/pull-requests",
            Some(&json!({"title":"t","sourceBranch":"ai/MT-7"})),
        )
        .expect(201);
        as_token(
            &repo,
            &auth,
            "POST",
            "/branches/merge",
            Some(&json!({"sourceBranch":"main","targetBranch":"ai/MT-7"})),
        )
        .expect(200);
        // The web commit on the task branch is allowed.
        let head = repo.get("/branches/ai/MT-7").send().ok()["headCommitId"].clone();
        as_token(
            &repo,
            &auth,
            "POST",
            "/commits",
            Some(
                &json!({"branch":"ai/MT-7","expectedParentCommit":head,"message":"m",
                "changes":[{"path":"src/w.txt","action":"upsert","content":b64(b"w")}]}),
            ),
        )
        .expect(201);

        // A derived token keeps the lock.
        let child = as_token(
            &repo,
            &auth,
            "POST",
            "/task-tokens",
            Some(&json!({"name":"child","writablePaths":["src/"]})),
        )
        .expect(201)
        .json();
        assert_eq!(child["taskRef"], "MT-7");
        assert_eq!(child["branch"], "ai/MT-7");
        let child_auth = credential(&child);
        locked(push_as(&repo, &child_auth, "main", &base.id, &other));
        locked(as_token(
            &repo,
            &child_auth,
            "POST",
            "/tags/v2",
            Some(&json!({"commitId":base.id})),
        ));
        expect_error(
            as_token(
                &repo,
                &auth,
                "POST",
                "/task-tokens",
                Some(&json!({"name":"x","writablePaths":["src/"],"taskRef":"MT-8"})),
            ),
            403,
            "task_branch_only",
        );

        // Tokens without a task reference are unchanged: they may push to main.
        let plain = credential(
            &issue(&repo, &repo.owner.jwt(), json!({}))
                .expect(201)
                .json(),
        );
        push_as(&repo, &plain, "main", &base.id, &other).expect(200);
        let blocked = audit(&repo, "outcome=blocked&action=push");
        assert!(blocked
            .iter()
            .any(|event| event["reason"] == "task_branch_only"));
    })
    .await;
}

#[tokio::test]
async fn finishing_writes_a_report_revokes_the_tree_and_audits() {
    run(|http| {
        let (repo, _) = seed(&http);
        let first = task(&repo, "MT-9");
        let auth = credential(&first);
        let child = as_token(
            &repo,
            &auth,
            "POST",
            "/task-tokens",
            Some(&json!({"name":"child","writablePaths":["src/"]})),
        )
        .expect(201)
        .json();

        for (status, summary) in [("weird", "s"), ("done", ""), ("done", "\0")] {
            expect_error(
                finish(&repo, &auth, &first["id"], status, summary),
                400,
                "invalid_request",
            );
        }
        let done = finish(&repo, &auth, &first["id"], "done", "## Summary\nAll good")
            .expect(200)
            .json();
        assert_eq!(done["token"]["finishStatus"], "done");
        assert_eq!(done["token"]["revoked"], true);
        assert!(done["token"]["finishedAt"].is_string());
        assert_eq!(done["report"]["version"], 1);
        assert!(done["token"].get("token").is_none());
        let page_id = done["report"]["pageId"].clone();
        let page = repo.get(&format!("/docs/{page_id}")).send().ok();
        assert_eq!(page["section"], "reports");
        assert_eq!(page.get("stats"), Some(&serde_json::Value::Null));
        assert_eq!(page["title"], "Task MT-9");
        assert_eq!(page["slug"], "task-mt-9");
        assert_eq!(page["content"], "## Summary\nAll good");

        // The token and its descendants stop working.
        for token in [&auth, &credential(&child)] {
            assert_eq!(as_token(&repo, token, "GET", "/info", None).status, 401);
        }
        // A second finish is a conflict, also for the owner.
        expect_error(
            finish(&repo, &repo.owner.jwt(), &first["id"], "done", "again"),
            409,
            "task_already_finished",
        );

        // Another token of the same task adds a new version of the same page, finished by the owner.
        let second = task(&repo, "MT-9");
        let again = finish(
            &repo,
            &repo.owner.jwt(),
            &second["id"],
            "failed",
            "It failed",
        )
        .expect(200)
        .json();
        assert_eq!(again["report"]["pageId"], page_id);
        assert_eq!(again["report"]["version"], 2);
        assert_eq!(again["token"]["finishStatus"], "failed");
        let versions = repo.get(&format!("/docs/{page_id}/versions")).send().ok();
        assert_eq!(versions["versions"].as_array().unwrap().len(), 2);

        let events = audit(&repo, "action=task.finish");
        assert_eq!(events.len(), 2);
        let details = events[1]["details"].as_object().unwrap();
        let mut keys: Vec<_> = details.keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["reportPageId", "status", "taskRef", "tokenId"]);
        assert!(!events[1].to_string().contains("All good"));

        // Without a task reference: 400. Unknown token: 404.
        let plain = issue(&repo, &repo.owner.jwt(), json!({}))
            .expect(201)
            .json();
        expect_error(
            finish(&repo, &repo.owner.jwt(), &plain["id"], "done", "x"),
            400,
            "invalid_request",
        );
        expect_error(
            finish(&repo, &repo.owner.jwt(), &json!(999_999_999), "done", "x"),
            404,
            "token_not_found",
        );
    })
    .await;
}

#[tokio::test]
async fn only_the_token_its_owner_or_a_manager_may_finish() {
    run(|http| {
        let (repo, _) = seed(&http);
        let stranger = granted_user(&repo, perms_with(false, &[("canRead", true)]));
        let manager = granted_user(
            &repo,
            perms_with(false, &[("canRead", true), ("canManageRepo", true)]),
        );
        let outsider = http.new_user();
        let token = task(&repo, "MT-10");
        let own_other = credential(&task(&repo, "MT-11"));
        for caller in [&stranger.jwt(), &outsider.jwt(), &own_other] {
            assert_eq!(finish(&repo, caller, &token["id"], "done", "x").status, 403);
        }
        finish(&repo, &manager.jwt(), &token["id"], "cancelled", "stop").expect(200);
        let own = task(&repo, "MT-12");
        finish(&repo, &credential(&own), &own["id"], "done", "ok").expect(200);
    })
    .await;
}

#[tokio::test]
async fn task_finished_webhook_respects_the_branch_filter() {
    let server = Server::start_config(|config| config.fullrepo.webhooks.allow_private = true).await;
    let http = Http::new(&server);
    tokio::task::spawn_blocking(move || {
        let (repo, _) = seed(&http);
        let hook = |filter: Option<&str>| {
            let mut body = json!({"url":"http://127.0.0.1:9/hook","events":["task.finished"]});
            if let Some(filter) = filter {
                body["branchFilter"] = json!(filter);
            }
            repo.post("/webhooks", &body).send().expect(201).json()
        };
        let all = hook(None);
        let matching = hook(Some("ai/*"));
        let other = hook(Some("release/*"));
        let token = task(&repo, "MT-13");
        let done = finish(&repo, &credential(&token), &token["id"], "done", "report")
            .expect(200)
            .json();
        let deliveries = |hook: &Value| {
            repo.get(&format!("/webhooks/{}/deliveries", hook["id"]))
                .send()
                .ok()["deliveries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|delivery| delivery["event"] == "task.finished")
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(deliveries(&other).len(), 0);
        assert_eq!(deliveries(&matching).len(), 1);
        let sent = deliveries(&all);
        assert_eq!(sent.len(), 1);
        let payload = &sent[0]["payload"];
        assert_eq!(payload["event"], "task.finished");
        assert!(is_uuid(payload["deliveryId"].as_str().unwrap()));
        assert_eq!(payload["repository"]["key"], json!(repo.key));
        assert_eq!(payload["taskRef"], "MT-13");
        assert_eq!(payload["branch"], "ai/MT-13");
        assert_eq!(payload["status"], "done");
        assert_eq!(payload["tokenId"], token["id"]);
        assert_eq!(payload["report"], done["report"]);
        assert_eq!(payload["sender"]["email"], token["email"]);
        assert_eq!(payload["finishedAt"], done["token"]["finishedAt"]);
        assert!(payload.get("summary").is_none());
    })
    .await
    .unwrap();
    server.close().await;
}

#[tokio::test]
async fn task_view_lists_tasks_and_shows_their_repository_side() {
    run(|http| {
        let (repo, base) = seed(&http);
        let token = task(&repo, "MT-20");
        let auth = credential(&token);
        let work = make_commit(
            Some(&base.id),
            None,
            "work",
            "ai/MT-20",
            &[("README.md", b"hi\n"), ("src/new.txt", b"n\n")],
        );
        push_as(&repo, &auth, "ai/MT-20", &base.id, &work).expect(200);
        // A blocked attempt, a finding, a pull request, then the report.
        expect_error(
            push_as(&repo, &auth, "main", &base.id, &work),
            403,
            "task_branch_only",
        );
        repo.post(
            "/findings",
            &json!({"ref":"ai/MT-20","path":"src/new.txt","lineStart":1,"lineEnd":1,"category":"bug",
                "severity":"low","title":"odd"}),
        )
        .send()
        .expect(201);
        repo.post(
            "/pull-requests",
            &json!({"title":"Task PR","sourceBranch":"ai/MT-20"}),
        )
        .send()
        .expect(201);
        let done = finish(&repo, &auth, &token["id"], "done", "finished")
            .expect(200)
            .json();
        task(&repo, "MT-21");

        let view = repo.get("/tasks/MT-20").send().expect(200).json();
        assert_eq!(view["taskRef"], "MT-20");
        assert_eq!(view["branch"], "ai/MT-20");
        assert_eq!(view["branchHead"], json!(work.id));
        assert_eq!(view["defaultBranch"], "main");
        assert_eq!(view["tokens"].as_array().unwrap().len(), 1);
        assert!(!view.to_string().contains(token["token"].as_str().unwrap()));
        assert_eq!(view["tokens"][0]["finishStatus"], "done");
        assert_eq!(view["changes"]["baseCommitId"], json!(base.id));
        assert_eq!(view["changes"]["headCommitId"], json!(work.id));
        assert_eq!(view["changes"]["truncated"], false);
        assert_eq!(
            view["changes"]["files"],
            json!([{"path":"src/new.txt","change":"ADDED"}])
        );
        assert_eq!(view["blocked"].as_array().unwrap().len(), 1);
        assert_eq!(view["blocked"][0]["reason"], "task_branch_only");
        assert_eq!(view["blocked"][0]["outcome"], "blocked");
        assert_eq!(view["findings"].as_array().unwrap().len(), 1);
        assert_eq!(view["findings"][0]["branch"], "ai/MT-20");
        assert_eq!(view["pulls"].as_array().unwrap().len(), 1);
        assert_eq!(view["pulls"][0]["title"], "Task PR");
        assert_eq!(view["pulls"][0]["targetBranch"], "main");
        assert_eq!(view["reports"][0]["pageId"], done["report"]["pageId"]);
        assert_eq!(view["reports"][0]["version"], 1);

        // Other readers see the view but not the tokens; a token owner sees their own.
        let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
        let seen = http
            .req("GET", &repo.api("/tasks/MT-20"))
            .auth(&reader.jwt())
            .send()
            .expect(200)
            .json();
        assert_eq!(seen["tokens"], json!([]));
        assert_eq!(seen["blocked"].as_array().unwrap().len(), 1);
        expect_error(
            repo.get("/tasks/MT-404").send(),
            404,
            "task_not_found",
        );
        assert_eq!(
            http.req("GET", &repo.api("/tasks"))
                .auth(&http.new_user().jwt())
                .send()
                .status,
            403
        );

        // List: newest activity first, paged.
        let list = repo.get("/tasks").send().expect(200).json();
        let tasks = list["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0]["taskRef"], "MT-21");
        assert_eq!(tasks[0]["activeTokens"], 1);
        assert_eq!(tasks[0]["finishStatus"], Value::Null);
        assert_eq!(tasks[1]["taskRef"], "MT-20");
        assert_eq!(tasks[1]["branch"], "ai/MT-20");
        assert_eq!(tasks[1]["tokens"], 1);
        assert_eq!(tasks[1]["activeTokens"], 0);
        assert_eq!(tasks[1]["finishStatus"], "done");
        assert!(is_api_dt(tasks[1]["lastActivityAt"].as_str().unwrap()));
        assert_eq!(list["nextBefore"], Value::Null);
        let page = repo.get("/tasks?limit=1").send().ok();
        assert_eq!(page["tasks"][0]["taskRef"], "MT-21");
        let cursor = page["nextBefore"].as_str().unwrap().to_owned();
        let next = repo
            .get("/tasks")
            .query("limit", "1")
            .query("before", &cursor)
            .send()
            .ok();
        assert_eq!(next["tasks"][0]["taskRef"], "MT-20");
        assert_eq!(next["nextBefore"], Value::Null);
        assert_eq!(repo.get("/tasks?limit=0").send().status, 400);
        assert_eq!(repo.get("/tasks?before=x").send().status, 400);
    })
    .await;
}

#[tokio::test]
async fn mcp_task_tools_use_the_calling_token() {
    run(|http| {
        let (repo, _) = seed(&http);
        let init = mcp(&repo.auth(), &http, "initialize", json!({}));
        let text = init["instructions"].as_str().unwrap();
        assert!(text.contains("get_task_scope") && text.contains("finish_task"));
        let listed = mcp(&repo.auth(), &http, "tools/list", json!({}));
        let names: Vec<_> = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names.len(), 31);
        for name in ["get_task_scope", "finish_task", "get_task"] {
            assert!(names.iter().any(|candidate| candidate == name));
        }

        // A personal token is not a task token.
        let denied = tool(&repo.auth(), &http, "get_task_scope", json!({}));
        assert_eq!(denied["isError"], true);
        assert!(denied["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Not a task token"));
        assert_eq!(
            tool(
                &repo.auth(),
                &http,
                "finish_task",
                json!({"status":"done","summary":"x"})
            )["isError"],
            true
        );

        let token = issue(
            &repo,
            &repo.owner.jwt(),
            json!({"taskRef":"MT-30","writablePaths":["src/","docs/"],"canMerge":false}),
        )
        .expect(201)
        .json();
        let auth = credential(&token);
        let scope = tool(&auth, &http, "get_task_scope", json!({}));
        assert_eq!(scope["isError"], false);
        assert_eq!(
            scope["structuredContent"],
            json!({"repo":repo.key,"taskRef":"MT-30","branch":"ai/MT-30",
                "writablePaths":["src/","docs/"],"canMerge":false,"expiresAt":token["expiresAt"]})
        );
        let view = tool(
            &auth,
            &http,
            "get_task",
            json!({"repo":repo.key,"taskRef":"MT-30"}),
        );
        assert_eq!(view["structuredContent"]["branch"], "ai/MT-30");
        assert_eq!(
            view["structuredContent"]["tokens"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            tool(
                &auth,
                &http,
                "get_task",
                json!({"repo":repo.key,"taskRef":"nope"})
            )["isError"],
            true
        );

        let finished = tool(
            &auth,
            &http,
            "finish_task",
            json!({"status":"done","summary":"all done"}),
        );
        assert_eq!(finished["isError"], false);
        assert_eq!(
            finished["structuredContent"]["token"]["finishStatus"],
            "done"
        );
        assert_eq!(finished["structuredContent"]["report"]["version"], 1);
        // The token is revoked now.
        http.req("POST", "/mcp")
            .auth(&auth)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .expect(401);
    })
    .await;
}
