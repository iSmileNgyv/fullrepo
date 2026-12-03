mod common;

use common::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn automation(repo: &Repo, body: &Value) -> Value {
    repo.post("/automations", body).send().expect(201).json()
}

fn manual(repo: &Repo, automation: &Value) -> Value {
    repo.post(&format!("/automations/{}/run", automation["id"]), &json!({})).send().expect(201).json()
}

fn ai_token(repo: &Repo, name: &str) -> Auth {
    let token =
        req("POST", "/api/auth/tokens").auth(&repo.owner.jwt()).json(&json!({"tokenName":name,"kind":"ai","agent":name})).send().ok();
    Auth::Bearer(token["rawToken"].as_str().unwrap().to_owned())
}

fn run_path(run: &Value) -> String {
    format!("/automation-runs/{}", run["id"])
}

#[test]
fn definitions_validate_templates_permissions_and_quota() {
    let repo = new_repo();
    let templates = repo.get("/automations/templates").send().ok();
    assert_eq!(templates["templates"].as_array().unwrap().len(), 7);
    for (fields, expected) in [
        (json!({"schedule":"0 1 1"}), "schedule"),
        (json!({"schedule":"*/5 * * * *"}), "schedule"),
        (json!({"schedule":"0 0 31 2 *"}), "schedule"),
        (json!({"timezone":"Mars/Base"}), "timezone"),
        (json!({"instructions":" "}), "instructions"),
        (json!({"name":"x".repeat(201)}), "name"),
        (json!({"triggerType":"event","events":["pull.merged"]}), "events"),
    ] {
        let mut body = json!({"kind":"repo_analysis"});
        body.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        assert_eq!(expect_error(repo.post("/automations", &body).send(), 400, "invalid_request")["field"], expected);
    }
    let auto = automation(
        &repo,
        &json!({"kind":"repo_analysis","schedule":"*/15 8-9 * * 1,3",
        "timezone":"Asia/Baku","branchFilter":"release/*"}),
    );
    let path = format!("/automations/{}", auto["id"]);
    assert!(is_api_dt(auto["nextRunAt"].as_str().unwrap()));
    assert_eq!(repo.get(&path).send().ok(), auto);
    let edited =
        req("PATCH", &repo.api(&path)).auth(&repo.auth()).json(&json!({"name":"New name","branchFilter":null,"enabled":false})).send().ok();
    assert_eq!(edited["name"], "New name");
    assert_eq!(edited["enabled"], false);
    assert!(edited["branchFilter"].is_null());
    assert!(edited["nextRunAt"].is_null());
    repo.delete(&path).send().expect(405);

    let ai = ai_token(&repo, "Definition reader");
    let run = manual(&repo, &auto);
    for (method, path, body) in [
        ("POST", "/automations".to_owned(), json!({"kind":"custom"})),
        ("PATCH", path.clone(), json!({"enabled":true})),
        ("POST", format!("{path}/run"), json!({})),
        ("POST", format!("{}/cancel", run_path(&run)), json!({})),
    ] {
        expect_error(req(method, &repo.api(&path)).auth(&ai).json(&body).send(), 403, "permission_denied");
    }
    // The manual run above set lastRunAt; everything else is unchanged.
    let mut read = repo.get(&path).auth(&ai).send().ok();
    assert!(read["lastRunAt"].is_string());
    read["lastRunAt"] = edited["lastRunAt"].clone();
    assert_eq!(read, edited);
    for _ in 1..20 {
        automation(&repo, &json!({"kind":"custom"}));
    }
    expect_error(repo.post("/automations", &json!({"kind":"custom"})).send(), 400, "invalid_request");
    assert_eq!(repo.get("/automations").send().ok()["automations"].as_array().unwrap().len(), 20);
}

#[test]
fn claims_are_atomic_and_completion_links_only_outputs_from_the_claiming_token() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "Base", &[("README.md", b"base")]);
    let auto = automation(&repo, &json!({"kind":"repo_analysis","instructions":"Review this repository"}));
    let first = ai_token(&repo, "Agent one");
    let second = ai_token(&repo, "Agent two");
    let old_doc = repo.post("/docs", &json!({"title":"Old","content":"Previous output"})).auth(&first).send().expect(201).json();
    let other_repo = new_repo_for(&repo.owner, json!({}));
    let foreign = other_repo.post("/docs", &json!({"title":"Foreign","content":"Other repository"})).auth(&first).send().expect(201).json();
    let pending = manual(&repo, &auto);
    let path = run_path(&pending);

    let outsider = new_user();
    assert_eq!(req("GET", "/api/automation-runs").auth(&outsider.jwt()).send().ok()["runs"], json!([]));
    let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
    let visible = req("GET", "/api/automation-runs?status=pending").auth(&reader.jwt()).send().ok();
    assert_eq!(visible["runs"][0]["id"], pending["id"]);
    let manual_path = format!("/automations/{}/run", auto["id"]);
    expect_error(repo.post(&manual_path, &json!({})).auth(&reader.jwt()).send(), 403, "permission_denied");

    let (a, b) = std::thread::scope(|scope| {
        let request = |auth| repo.post(&format!("{path}/claim"), &json!({})).auth(auth).send();
        let (first, second) = (&first, &second);
        let a = scope.spawn(move || request(first));
        let b = scope.spawn(move || request(second));
        (a.join().unwrap(), b.join().unwrap())
    });
    let (claimed, refused, winner, loser) = if a.status == 200 { (a, b, &first, &second) } else { (b, a, &second, &first) };
    expect_error(refused, 409, "run_not_pending");
    let claimed = claimed.ok();
    assert_eq!(claimed["instructions"], "Review this repository");
    assert_eq!(claimed["context"]["head"], base.id);
    assert_eq!(claimed["context"]["since"], Value::Null);
    assert_eq!(claimed["context"]["changedPaths"], json!(["README.md"]));
    assert_eq!(claimed["context"]["changedPathCount"], 1);
    assert!(claimed["leaseExpiresAt"].is_string());

    expect_error(repo.post(&manual_path, &json!({})).send(), 409, "run_already_claimed");
    expect_error(repo.post(&format!("{path}/heartbeat"), &json!({})).auth(loser).send(), 403, "permission_denied");
    let complete = |auth, outputs| {
        repo.post(
            &format!("{path}/complete"),
            &json!({
                "status":"completed","summary":"Reviewed the README","outputs":outputs
            }),
        )
        .auth(auth)
        .send()
    };
    expect_error(complete(loser, json!({})), 403, "permission_denied");
    let wrong_token =
        repo.post("/docs", &json!({"title":"Wrong token","content":"Created by another agent"})).auth(loser).send().expect(201).json();
    let bad_ids = json!([old_doc["id"], foreign["id"], wrong_token["id"]]);
    let error = expect_error(complete(winner, json!({"docs":bad_ids})), 400, "invalid_request");
    assert_eq!(error["invalidOutputs"]["docs"], bad_ids);

    let doc = repo.post("/docs", &json!({"title":"New","content":"Automated review"})).auth(winner).send().expect(201).json();
    let finding = repo
        .post(
            "/findings",
            &json!({"ref":"main","path":"README.md",
                "category":"documentation","severity":"info","title":"Clarify the README"
            }),
        )
        .auth(winner)
        .send()
        .expect(201)
        .json();
    let report = repo
        .post("/reports", &json!({"from":"2026-01-05","to":"2026-01-11","commentary":"Reviewed"}))
        .auth(winner)
        .send()
        .expect(201)
        .json();
    let outputs = json!({"docs":[doc["id"]],"findings":[finding["finding"]["id"]],"reports":[report["id"]]});
    assert_eq!(complete(winner, outputs.clone()).ok()["outputs"], outputs);
    let next = push1(&repo, "main", Some(&base.id), "Second", &[("README.md", b"base"), ("guide.md", b"new")]);
    let run = manual(&repo, &auto);
    assert_eq!(run["context"]["head"], next.id);
    assert_eq!(run["context"]["since"], base.id);
    assert_eq!(run["context"]["changedPaths"], json!(["guide.md"]));

    let path = run_path(&run);
    repo.post(&format!("{path}/claim"), &json!({})).auth(winner).send().expect(200);
    assert_eq!(repo.post(&format!("{path}/cancel"), &json!({})).send().ok()["status"], "cancelled");
    expect_error(
        repo.post(&format!("{path}/complete"), &json!({"status":"completed","summary":"Done"})).auth(winner).send(),
        409,
        "run_not_running",
    );
    assert!(!repo.get("/audit").query("action", "automation.complete").send().ok().to_string().contains("Reviewed the README"));
}

fn runs(repo: &Repo, auto: &Value) -> Vec<Value> {
    repo.get("/automation-runs").query("automationId", &auto["id"].to_string()).send().ok()["runs"].as_array().unwrap().clone()
}

fn wait_for_runs(repo: &Repo, count: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let found = repo.get("/automation-runs").send().ok();
        if found["runs"].as_array().unwrap().len() == count {
            break;
        }
        assert!(Instant::now() < deadline, "expected {count} event runs: {found}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn pull_open_update_and_push_events_use_filters_and_deduplicate() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "Base", &[("src/app.rs", b"base")]);
    repo.post("/branches", &json!({"branchName":"feature/review","from":"main"})).send().expect(201);
    let first = push1(&repo, "feature/review", Some(&base.id), "Feature", &[("src/app.rs", b"initial")]);
    let review = automation(&repo, &json!({"kind":"pr_review","branchFilter":"feature/*","pathFilter":"src/**"}));
    let pushed = automation(
        &repo,
        &json!({"kind":"custom","triggerType":"event","events":["push"],
        "branchFilter":"feature/*","pathFilter":"src/**"}),
    );
    automation(&repo, &json!({"kind":"pr_review","branchFilter":"release/*"}));
    automation(&repo, &json!({"kind":"custom","triggerType":"event","events":["push"],"pathFilter":"*.md"}));
    let pull = repo.post("/pull-requests", &json!({"title":"Review","sourceBranch":"feature/review"})).send().expect(201).json();
    wait_for_runs(&repo, 1);
    let opened = &runs(&repo, &review)[0];
    assert_eq!(
        opened["context"]["pull"],
        json!({
            "id":pull["id"],"title":"Review","sourceBranch":"feature/review","targetBranch":"main",
            "headCommit":first.id,"baseCommit":base.id
        })
    );
    assert_eq!(opened["trigger"], "event");
    let next = push1(&repo, "feature/review", Some(&first.id), "Update", &[("src/app.rs", b"updated")]);
    wait_for_runs(&repo, 3);
    assert_eq!(runs(&repo, &review)[0]["context"]["pull"]["headCommit"], next.id);
    let original = &runs(&repo, &pushed)[0];
    assert_eq!(original["dedupKey"], format!("push:feature/review:{}", next.id));

    // Reusing the same head is a no-op. Advancing another matching push provides a
    // queue barrier for the positive checks and ensures neither exclusion adds runs.
    push_resp(&repo, "feature/review", Some(&next.id), &next.id, &[]).ok();
    let ignored = push1(&repo, "feature/review", Some(&next.id), "Outside filter", &[("src/app.rs", b"updated"), ("asset.bin", b"asset")]);
    push1(&repo, "feature/review", Some(&ignored.id), "Another match", &[("src/app.rs", b"new"), ("asset.bin", b"asset")]);
    wait_for_runs(&repo, 5);
    assert_eq!(runs(&repo, &review).len(), 3);
    assert_eq!(runs(&repo, &pushed).len(), 2);
}

#[test]
fn documentation_context_tracks_bound_pages_changed_since_completion() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "Base", &[("src/app.rs", b"old"), ("notes.txt", b"old")]);
    let make_doc = |title, binding| {
        let doc = repo.post("/docs", &json!({"title":title,"content":"Guide"})).send().expect(201).json();
        if let Some(binding) = binding {
            repo.put(&format!("/docs/{}/paths", doc["id"]), &json!({"paths":[binding]})).send().expect(200);
        }
        doc
    };
    let guide = make_doc("Source guide", Some("src/"));
    make_doc("Notes", Some("notes.txt"));
    make_doc("Unbound", None);
    let auto = automation(&repo, &json!({"kind":"docs_freshness"}));
    let first = manual(&repo, &auto);
    assert_eq!(first["context"]["docs"].as_array().unwrap().len(), 2);
    let path = run_path(&first);
    repo.post(&format!("{path}/claim"), &json!({})).send().expect(200);
    repo.post(&format!("{path}/complete"), &json!({"status":"completed","summary":"Initial check"})).send().expect(200);
    push1(&repo, "main", Some(&base.id), "Update", &[("src/app.rs", b"new"), ("notes.txt", b"old")]);
    let next = manual(&repo, &auto);
    assert_eq!(next["context"]["since"], base.id);
    assert_eq!(next["context"]["docs"], json!([{"id":guide["id"],"title":"Source guide","paths":["src/"],"outdated":true}]));
}

#[test]
fn mcp_lists_claims_and_completes_a_run() {
    let repo = new_repo();
    let auto = automation(&repo, &json!({"kind":"custom"}));
    let run = manual(&repo, &auto);
    let ai = ai_token(&repo, "MCP automation");
    let call = |name, arguments| {
        let response = req("POST", "/mcp")
            .auth(&ai)
            .json(&json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}
            }))
            .send()
            .ok();
        assert_eq!(response["result"]["isError"], false, "{response}");
        response["result"]["structuredContent"].clone()
    };
    let global = call("list_automation_runs", json!({}));
    assert!(global["runs"].as_array().unwrap().iter().any(|item| item["id"] == run["id"]));
    assert_eq!(call("list_automation_runs", json!({"repo":repo.key,"limit":1}))["runs"][0]["id"], run["id"]);
    let claim = call("claim_automation_run", json!({"repo":repo.key,"runId":run["id"]}));
    assert_eq!(claim["status"], "running");
    assert_eq!(claim["instructions"], auto["instructions"]);
    let complete = call(
        "complete_automation_run",
        json!({"repo":repo.key,"runId":run["id"],
        "status":"completed","summary":"No outputs needed","outputs":{"docs":[]}}),
    );
    assert_eq!(complete["status"], "completed");
}

#[test]
fn distinct_oauth_credentials_for_one_account_cannot_share_a_claim_or_outputs() {
    let repo = new_repo();
    let auto = automation(&repo, &json!({"kind":"custom"}));
    let path = run_path(&manual(&repo, &auto));
    let credential = |jti| {
        Auth::Bearer(mint_with(&repo.owner.uid, &repo.owner.email, |claims| {
            claims["jti"] = json!(jti);
        }))
    };
    let claimer = credential("claimer");
    let other = credential("different");
    repo.post(&format!("{path}/claim"), &json!({})).auth(&claimer).send().expect(200);
    expect_error(repo.post(&format!("{path}/heartbeat"), &json!({})).auth(&other).send(), 403, "permission_denied");
    let doc = repo.post("/docs", &json!({"title":"Other credential","content":"Example"})).auth(&other).send().expect(201).json();
    let result = repo
        .post(&format!("{path}/complete"), &json!({"status":"completed","summary":"Done","outputs":{"docs":[doc["id"]]}}))
        .auth(&claimer)
        .send();
    let result = expect_error(result, 400, "invalid_request");
    assert_eq!(result["invalidOutputs"]["docs"], json!([doc["id"]]));
    repo.post(&format!("{path}/complete"), &json!({"status":"completed","summary":"Done"})).auth(&claimer).send().expect(200);
}

#[test]
fn replaying_a_push_to_the_same_branch_and_head_deduplicates_the_event() {
    let repo = new_repo();
    let config = json!({"kind":"custom","triggerType":"event","events":["push"],"branchFilter":"topic"});
    let original = automation(&repo, &config);
    let head = push1(&repo, "topic", None, "Topic", &[("topic.txt", b"body")]);
    wait_for_runs(&repo, 1);

    // The new subscription proves the replay reached the event handler even
    // though the original subscription already has this branch/head pair.
    let witness = automation(&repo, &config);
    repo.delete("/branches/topic").send().expect(200);
    push_resp(&repo, "topic", None, &head.id, &[]).ok();
    wait_for_runs(&repo, 2);
    assert_eq!(runs(&repo, &original).len(), 1);
    assert_eq!(runs(&repo, &witness).len(), 1);
}
