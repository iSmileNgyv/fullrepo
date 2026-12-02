mod common;

use common::*;
use serde_json::{json, Value};

fn create(repo: &Repo, title: &str) -> String {
    let page = repo
        .post(
            "/docs",
            &json!({"title":title,"content":"# Private Markdown v1"}),
        )
        .send()
        .expect(201)
        .json();
    format!("/docs/{}", page["id"])
}

fn ai_token(http: &Http, repo: &Repo) -> Auth {
    let token = http
        .req("POST", "/api/auth/tokens")
        .auth(&repo.owner.jwt())
        .json(&json!({"tokenName":"docs AI","kind":"ai","agent":"Docs reviewer"}))
        .send()
        .ok();
    Auth::Bearer(token["rawToken"].as_str().unwrap().to_owned())
}

fn markers(repo: &Repo, path: &str) -> Vec<Value> {
    repo.get(&format!("{path}/events")).send().ok()["events"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn versions_conflicts_and_audit_exclude_markdown() {
    run(|http| {
        let repo = http.new_repo();
        let ai = ai_token(&http, &repo);
        let path = create(&repo, "Guide to Payments");
        let first = repo.get(&path).send().ok();
        assert_eq!(first["slug"], "guide-to-payments");
        assert_eq!(first["version"], 1);
        assert_eq!(first["updatedBy"]["email"], repo.owner.email);
        assert_eq!(first["updatedBy"]["actorKind"], "human");

        repo.put(&format!("{path}/paths"), &json!({"paths":["src/","src/"]}))
            .send()
            .expect(200);
        let reason = format!("private-reason-{}", "a".repeat(250));
        let flagged = repo.post(&format!("{path}/outdated"), &json!({"outdated":true,"reason":reason}))
            .auth(&ai).send().ok();
        assert_eq!(flagged["outdatedReason"], reason);
        assert!(flagged["outdatedAt"].is_string());
        let events = markers(&repo, &path);
        assert_eq!(events[0]["kind"], "paths");
        assert_eq!(events[1]["actor"], json!({"email":repo.owner.email,"actorKind":"ai","agent":"Docs reviewer"}));
        assert_eq!(events[1]["reason"], reason);

        let update = json!({"title":"Payments","content":"# Private Markdown v2","baseVersion":1,"message":"Check totals"});
        let second = repo.put(&path, &update).auth(&ai).send().ok();
        assert_eq!(second["title"], "Payments");
        assert_eq!(second["slug"], first["slug"]);
        assert_eq!(second["version"], 2);
        assert_eq!(second["updatedBy"]["actorKind"], "ai");
        assert_eq!(second["paths"], json!(["src/"]));
        assert_eq!(second["outdated"], false);
        assert_eq!(second["outdatedReason"], Value::Null);
        assert_eq!(second["outdatedAt"], Value::Null);
        let error = expect_error(repo.put(&path, &update).send(), 409, "doc_version_conflict");
        assert_eq!(error["currentVersion"], 2);

        let old = repo.get(&path).query("version", "1").send().ok();
        assert_eq!(old["title"], first["title"]);
        assert_eq!(old["content"], first["content"]);
        assert_eq!(old["version"], 1);
        let history = repo.get(&format!("{path}/versions")).send().ok();
        let versions = history["versions"].as_array().unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0]["version"], 2);
        assert_eq!(versions[0]["message"], "Check totals");
        assert_eq!(versions[0]["author"], second["updatedBy"]);
        assert_eq!(versions[1]["version"], 1);
        assert!(versions.iter().all(|version| version.get("content").is_none()));
        let events = markers(&repo, &path);
        assert_eq!(events.len(), 3);
        assert_eq!(events[2]["kind"], "current");
        assert_eq!(events[2]["reason"], "updated to v2");

        repo.post(&format!("{path}/archive"), &json!({"reason":"Retired"})).send().expect(200);
        let audit = repo.get("/audit").send().ok();
        let rows = audit["events"].as_array().unwrap();
        let id = &first["id"];
        for (action, details) in [
            ("doc.create", json!({"pageId":id,"version":1})),
            ("doc.update", json!({"pageId":id,"version":2})),
            ("doc.paths", json!({"pageId":id})),
            ("doc.outdated", json!({"pageId":id,"outdated":true})),
            ("doc.archive", json!({"pageId":id})),
        ] {
            let row = rows.iter().find(|row| row["action"] == action).unwrap();
            assert_eq!(row["details"], details);
        }
        let audit = audit.to_string();
        assert!(!audit.contains("Private Markdown"));
        assert!(!audit.contains("private-reason"));
        assert!(!audit.contains("Check totals"));
    }).await;
}

#[tokio::test]
async fn tree_validation_context_order_and_archive() {
    run(|http| {
        let repo = http.new_repo();
        let root_path = create(&repo, "First");
        let root = repo.get(&root_path).send().ok();
        let child = repo.post("/docs", &json!({"title":"First","parentId":root["id"],"content":""}))
            .send().expect(201).json();
        let child_path = format!("/docs/{}", child["id"]);
        let move_to_root = json!({"parentId":null,"content":"","baseVersion":1});
        expect_error(repo.put(&child_path, &move_to_root).send(), 409, "doc_slug_conflict");
        expect_error(repo.post("/docs", &json!({"title":"First","content":""})).send(), 409, "doc_slug_conflict");
        expect_error(repo.post("/docs", &json!({"title":"Other","slug":"A_B","content":""})).send(), 400, "invalid_request");
        let cycle = repo.put(&root_path, &json!({"parentId":child["id"],"content":"","baseVersion":1}));
        let error = expect_error(cycle.send(), 400, "invalid_request");
        assert!(error["message"].as_str().unwrap().contains("parentId"));
        let report = repo.post("/docs", &json!({"section":"reports","title":"Weekly","content":""})).send().expect(201).json();
        let invalid_parent = json!({"title":"Bad parent","parentId":report["id"],"content":""});
        expect_error(repo.post("/docs", &invalid_parent).send(), 400, "invalid_request");

        let known = json!({"section":"context","contextKind":"known_issues","content":"Known limitations"});
        let business = json!({"section":"context","contextKind":"business_rules","content":"Rules"});
        repo.post("/docs", &known).send().expect(201);
        let context_page = repo.post("/docs", &business).send().expect(201).json();
        assert_eq!(context_page["title"], "Business rules");
        expect_error(repo.post("/docs", &business).send(), 409, "context_exists");
        let context = repo.get("/context").send().ok();
        let sections = context["sections"].as_array().unwrap();
        let kinds: Vec<_> = sections.iter().map(|item| item["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["overview","architecture","business_rules","coding_standards","access_rules","known_issues"]);
        assert_eq!(sections[0], json!({"kind":"overview","title":"Overview","pageId":null,"content":null,"version":null,"outdated":false,"updatedAt":null}));
        assert_eq!(sections[2]["pageId"], context_page["id"]);
        assert_eq!(sections[2]["content"], "Rules");

        let context_path = format!("/docs/{}", context_page["id"]);
        let archived = repo.post(&format!("{context_path}/archive"), &json!({"reason":"Superseded"})).send().ok();
        assert_eq!(archived["archived"], true);
        assert_eq!(repo.get("/context").send().ok()["sections"][2]["pageId"], Value::Null);
        assert_eq!(repo.get(&context_path).send().ok()["archived"], true);
        let list = |include| repo.get("/docs").query("section", "context")
            .query("includeArchived", include).send().ok();
        assert_eq!(list("false")["pages"].as_array().unwrap().len(), 1);
        assert_eq!(list("true")["pages"].as_array().unwrap().len(), 2);
        repo.post("/docs", &business).send().expect(201);
        repo.post(&format!("{root_path}/archive"), &json!({"reason":"Replace"})).send().expect(200);
        assert_eq!(repo.put(&child_path, &move_to_root).send().ok()["parentId"], Value::Null);
        for tail in ["/docs", "/context", &context_path, &format!("{context_path}/versions")] {
            expect_error(http.req("DELETE", &repo.api(tail)).auth(&repo.owner.jwt()).send(), 405, "method_not_allowed");
        }
    }).await;
}

#[tokio::test]
async fn read_push_and_task_token_scope() {
    run(|http| {
        let repo = http.new_repo();
        let other = http.new_repo();
        let path = create(&repo, "Permissions");
        let reader = http.new_user();
        grant(&repo, &reader, perms_with(false, &[("canRead", true)]));
        repo.get(&path).auth(&reader.jwt()).send().expect(200);
        repo.get("/context").auth(&reader.jwt()).send().expect(200);
        expect_error(
            repo.get(&path).auth(&http.new_user().jwt()).send(),
            403,
            "permission_denied",
        );
        let input = json!({"title":"Can write","content":"Markdown"});
        expect_error(
            repo.post("/docs", &input).auth(&reader.jwt()).send(),
            403,
            "permission_denied",
        );
        expect_error(
            repo.put(&path, &json!({"baseVersion":1,"content":""}))
                .auth(&reader.jwt())
                .send(),
            403,
            "permission_denied",
        );
        expect_error(other.get(&path).send(), 404, "doc_not_found");

        let task = repo
            .post(
                "/task-tokens",
                &json!({"name":"docs task","writablePaths":["src/"]}),
            )
            .send()
            .expect(201)
            .json();
        let auth = Auth::Bearer(task["token"].as_str().unwrap().to_owned());
        repo.get(&path).auth(&auth).send().expect(200);
        repo.post("/docs", &input).auth(&auth).send().expect(201);
        expect_error(
            other.get("/context").auth(&auth).send(),
            403,
            "permission_denied",
        );
        expect_error(
            other.post("/docs", &input).auth(&auth).send(),
            403,
            "permission_denied",
        );
    })
    .await;
}

#[tokio::test]
async fn default_branch_changes_flag_only_matching_pages_once() {
    run(|http| {
        let repo = http.new_repo();
        let bound = create(&repo, "Folder binding");
        let exact = create(&repo, "Exact binding");
        let unaffected = create(&repo, "Unchanged binding");
        for (page, patterns) in [
            (&bound, json!(["src/pay/", "src/pay/a"])),
            (&exact, json!(["src/pay/a"])),
            (&unaffected, json!(["elsewhere"])),
        ] {
            repo.put(&format!("{page}/paths"), &json!({"paths":patterns}))
                .send()
                .expect(200);
        }
        expect_error(
            repo.put(&format!("{bound}/paths"), &json!({"paths":["../bad"]}))
                .send(),
            400,
            "invalid_request",
        );
        let initial = push1(&repo, "main", None, "initial", &[("readme", b"one")]);
        let files: &[(&str, &[u8])] = &[
            ("readme", b"one"),
            ("src/pay/a", b"a"),
            ("src/pay/b", b"b"),
            ("src/pay/c", b"c"),
            ("src/pay/d", b"d"),
        ];
        repo.post(
            "/branches",
            &json!({"branchName":"feature/docs","from":"main"}),
        )
        .send()
        .expect(201);
        push1(&repo, "feature/docs", Some(&initial.id), "topic", files);
        assert_eq!(repo.get(&bound).send().ok()["outdated"], false);
        let touched = push1(&repo, "main", Some(&initial.id), "default", files);
        let flagged = repo.get(&bound).send().ok();
        assert_eq!(flagged["outdated"], true);
        assert_eq!(
            flagged["outdatedReason"],
            format!(
                "src/pay/a, src/pay/b, src/pay/c and 1 more changed in {}",
                &touched.id[..8]
            )
        );
        assert_eq!(
            repo.get(&exact).send().ok()["outdatedReason"],
            format!("src/pay/a changed in {}", &touched.id[..8])
        );
        assert_eq!(repo.get(&unaffected).send().ok()["outdated"], false);
        let events = markers(&repo, &bound);
        assert_eq!(events[1]["kind"], "outdated");
        assert_eq!(
            events[1]["actor"],
            json!({"email":null,"actorKind":null,"agent":null})
        );
        push1(
            &repo,
            "main",
            Some(&touched.id),
            "remove paths",
            &[("readme", b"two")],
        );
        assert_eq!(markers(&repo, &bound), events);
        let current = repo
            .post(
                &format!("{bound}/outdated"),
                &json!({"outdated":false,"reason":"Reviewed"}),
            )
            .send()
            .ok();
        assert_eq!(current["outdated"], false);
        assert_eq!(current["outdatedAt"], Value::Null);
        assert_eq!(current["outdatedReason"], Value::Null);
        assert_eq!(markers(&repo, &bound)[2]["kind"], "current");
    })
    .await;
}

#[tokio::test]
async fn mcp_docs_reads_writes_and_reports_conflicts() {
    run(|http| {
        let repo = http.new_repo();
        let ai = ai_token(&http, &repo);
        let call = |name: &str, mut args: Value| {
            args["repo"] = json!(repo.key);
            http.req("POST", "/mcp").auth(&ai)
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}))
                .send().ok()
        };
        let result = |name, args| {
            let rpc = call(name, args);
            assert_eq!(rpc["result"]["isError"], false, "{rpc}");
            rpc["result"]["structuredContent"].clone()
        };

        let page = result("write_doc", json!({"section":"context","contextKind":"overview","title":"Overview","content":"First"}));
        let id = &page["id"];
        assert_eq!(page["updatedBy"]["actorKind"], "ai");
        assert_eq!(result("get_project_context", json!({}))["sections"][0]["content"], "First");
        assert_eq!(result("list_docs", json!({"section":"context"}))["pages"][0]["id"], *id);
        assert_eq!(result("read_doc", json!({"id":id}))["version"], 1);
        assert_eq!(call("write_doc", json!({"id":id,"title":"Overview","content":"Missing base"}))["error"]["code"], -32602);
        let write = json!({"id":id,"title":"Overview","content":"Second","baseVersion":1,"message":"Updated"});
        assert_eq!(result("write_doc", write.clone())["version"], 2);
        assert_eq!(result("read_doc", json!({"id":id,"version":1}))["content"], "First");
        let conflict = call("write_doc", write);
        assert_eq!(conflict["result"]["isError"], true);
        assert_eq!(conflict["result"]["structuredContent"]["error"], "doc_version_conflict");
        assert_eq!(conflict["result"]["structuredContent"]["currentVersion"], 2);
        let flag = result("mark_doc_outdated", json!({"id":id,"reason":"Needs a refresh"}));
        assert_eq!(flag["outdated"], true);
        assert_eq!(flag["outdatedReason"], "Needs a refresh");
    }).await;
}
