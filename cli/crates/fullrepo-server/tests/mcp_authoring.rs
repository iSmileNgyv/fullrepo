//! MCP tools that change code (docs/AI-CODING-S1-REPORT.md): adapters over REST, so the same
//! permissions, task branch, path rules, repository rules and expected parent apply.
mod common;

use common::*;
use serde_json::{json, Value};

const BASE: &[(&str, &[u8])] = &[
    (
        "src/a.rs",
        "fn one() {}\r\nfn ə() {}\nfn two() {}\n".as_bytes(),
    ),
    ("src/old.rs", b"old\n"),
    ("infra/a.yml", b"x: 1\n"),
    ("twice.txt", b"same\nsame\n"),
    ("overlap.txt", b"ababab"),
    ("data.bin", b"a\0b"),
];

#[derive(Clone)]
struct Ai {
    http: Http,
    token: String,
    repo: String,
}

impl Ai {
    /// An AI token of `user`, with explicit rights when the user does not own the repository.
    fn new(repo: &Repo, user: &User, rights: Option<&Value>) -> Self {
        let http = repo.http.clone();
        let token = http
            .req("POST", "/api/auth/tokens")
            .auth(&user.jwt())
            .json(&json!({"tokenName":"agent","kind":"ai","agent":"ChatGPT"}))
            .send()
            .ok();
        if let Some(rights) = rights {
            http.req(
                "PUT",
                &format!("/api/auth/tokens/{}/permissions/{}", token["id"], repo.key),
            )
            .auth(&user.jwt())
            .json(rights)
            .send()
            .expect(200);
        }
        Self {
            http,
            token: token["rawToken"].as_str().unwrap().into(),
            repo: repo.key.clone(),
        }
    }

    fn owner(repo: &Repo) -> Self {
        Self::new(repo, &repo.owner, None)
    }

    fn raw(&self, name: &str, mut arguments: Value) -> Resp {
        arguments["repo"] = json!(self.repo);
        self.http
            .req("POST", "/mcp")
            .bearer(&self.token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
            .send()
    }

    fn call(&self, name: &str, arguments: Value) -> Value {
        let answer = self.raw(name, arguments).ok();
        assert_eq!(answer["result"]["isError"], false, "{name}: {answer}");
        answer["result"]["structuredContent"].clone()
    }

    /// The error code and its text.
    fn refused(&self, name: &str, arguments: Value) -> (String, Value) {
        let answer = self.raw(name, arguments).ok();
        assert_eq!(answer["result"]["isError"], true, "{name}: {answer}");
        let code = answer["result"]["structuredContent"]["error"]
            .as_str()
            .unwrap();
        (code.to_owned(), answer["result"].clone())
    }

    fn commit(&self, branch: &str, parent: &str, changes: Value) -> Value {
        json!({"branch":branch,"expectedParentCommit":parent,"message":"MT-1 change","changes":changes})
    }
}

fn seed(http: &Http) -> (Repo, String) {
    let repo = http.new_repo();
    let base = push1(&repo, "main", None, "base", BASE);
    (repo, base.id)
}

fn head(repo: &Repo, branch: &str) -> Value {
    repo.get(&format!("/branches/{branch}")).send().ok()["headCommitId"].clone()
}

fn content(repo: &Repo, path: &str, reference: &str) -> Resp {
    repo.get(&format!("/content/{path}"))
        .query("ref", reference)
        .send()
}

fn rule(repo: &Repo, kind: &str) {
    repo.put(
        &format!("/rules/{kind}"),
        &json!({"enabled":true,"config":{}}),
    )
    .send()
    .expect(200);
}

fn upsert(path: &str, content: &str) -> Value {
    json!({"path":path,"action":"upsert","content":content})
}

fn edit(path: &str, old: &str, new: &str) -> Value {
    json!({"path":path,"action":"edit","oldText":old,"newText":new})
}

fn rights(push: bool, branch: bool) -> Value {
    json!({"canRead":true,"canPull":true,"canPush":push,"canCreateBranch":branch,"canDeleteBranch":false,
        "canMerge":false,"canCreateTag":false,"canDeleteTag":false,"canManageRepo":false,"canBypassTaskPolicy":false})
}

#[tokio::test]
async fn an_agent_branches_commits_and_opens_a_pull_request() {
    let server = Server::start().await;
    let http = Http::new(&server);
    tokio::task::spawn_blocking(move || {
        let (repo, base) = seed(&http);
        let ai = Ai::owner(&repo);
        let made = ai.call(
            "create_branch",
            json!({"branchName":"ai/work","from":"main"}),
        );
        assert_eq!(made["branch"]["headCommitId"], json!(base));
        let (code, _) = ai.refused("create_branch", json!({"branchName":"ai/work"}));
        assert_eq!(code, "branch_already_exists");

        let changes = json!([
            edit("src/a.rs", "fn one() {}", "fn one() { two() }"),
            edit("src/a.rs", "fn ə() {}\n", ""),
            upsert("src/new/b.rs", "// ünïcode \"quoted\"\n"),
            upsert("empty.txt", ""),
            {"path":"src/old.rs","action":"delete"},
        ]);
        let done = ai.call("commit_files", ai.commit("ai/work", &base, changes));
        assert_eq!(done["parent"], json!(base));
        assert_eq!(done["changes"].as_array().unwrap().len(), 4);
        assert!(done.get("message").is_none());
        let id = done["id"].as_str().unwrap();
        assert_eq!(head(&repo, "ai/work"), json!(id));
        assert_eq!(head(&repo, "main"), json!(base), "only the branch moved");
        // Byte for byte, with the mixed line ends of the original.
        for (path, expected) in [
            ("src/a.rs", "fn one() { two() }\r\nfn two() {}\n"),
            ("src/new/b.rs", "// ünïcode \"quoted\"\n"),
            ("empty.txt", ""),
            ("infra/a.yml", "x: 1\n"),
        ] {
            assert_eq!(
                content(&repo, path, "ai/work").expect(200).body,
                expected.as_bytes()
            );
        }
        content(&repo, "src/old.rs", "ai/work").expect(404);

        let pull =
            json!({"sourceBranch":"ai/work","title":"Work","description":"**What** changed"});
        let opened = ai.call("create_pull", pull.clone());
        assert_eq!(opened["status"], "OPEN");
        assert_eq!(opened["targetBranch"], "main");
        assert_eq!(opened["sourceHeadCommitId"], json!(id));
        assert!(ai.call("get_pull_checks", json!({"id":opened["id"]}))["mergeable"].is_boolean());
        ai.refused("create_pull", pull); // Already open: no second one.
        assert_eq!(ai.call("list_pulls", json!({}))["totalCount"], 1);
    })
    .await
    .unwrap();

    type AuditRow = (String, String, Option<String>, Option<String>, Value);
    let rows: Vec<AuditRow> = sqlx::query_as(
        "SELECT action,outcome,agent,reason,details FROM fullrepo_audit_events
         WHERE action='commit.create' OR (action='mcp.call' AND target IN ('create_branch','commit_files','create_pull')) ORDER BY id",
    )
    .fetch_all(&server.state.pool)
    .await
    .unwrap();
    server.close().await;
    assert!(rows.iter().all(|row| row.2.as_deref() == Some("ChatGPT")));
    let commit = rows
        .iter()
        .find(|row| row.4["tool"] == "commit_files")
        .unwrap();
    assert_eq!(commit.4["branch"], "ai/work");
    assert_eq!(commit.4["changes"], 5);
    assert_eq!(commit.4["paths"][2], "src/new/b.rs");
    let all = format!("{rows:?}");
    assert!(all.contains("branch_already_exists"));
    for secret in ["quoted", "two()", "changed"] {
        assert!(!all.contains(secret), "content in the audit: {all}");
    }
}

#[tokio::test]
async fn a_moved_branch_refuses_the_commit_and_only_one_of_two_wins() {
    run(|http| {
        let (repo, base) = seed(&http);
        let ai = Ai::owner(&repo);
        let first = ai.call(
            "commit_files",
            ai.commit("main", &base, json!([upsert("n.txt", "1")])),
        );
        // An edit based on the old tip, of a file nobody else touched.
        let stale = ai.commit("main", &base, json!([edit("src/old.rs", "old", "new")]));
        let (code, answer) = ai.refused("commit_files", stale);
        assert_eq!(code, "branch_head_mismatch");
        assert_eq!(answer["structuredContent"]["currentHead"], first["id"]);
        assert_eq!(head(&repo, "main"), first["id"]);
        let none = json!({"branch":"main","message":"m","changes":[upsert("z","1")]});
        assert_eq!(ai.refused("commit_files", none).0, "branch_head_mismatch");

        let tip = first["id"].as_str().unwrap().to_owned();
        let racers: Vec<_> = (0..6)
            .map(|index| {
                let (ai, tip) = (ai.clone(), tip.clone());
                std::thread::spawn(move || {
                    let changes = json!([upsert("race.txt", &index.to_string())]);
                    ai.raw("commit_files", ai.commit("main", &tip, changes))
                        .ok()["result"]["isError"]
                        == false
                })
            })
            .collect();
        let won = racers
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|ok| *ok)
            .count();
        assert_eq!(won, 1);

        // A branch without commits has no parent to name.
        let empty = http.new_repo();
        let ai = Ai::owner(&empty);
        ai.call("create_branch", json!({"branchName":"main"}));
        let done = ai.call(
            "commit_files",
            json!({"branch":"main","message":"first","changes":[upsert("a","1")]}),
        );
        assert_eq!(done["parent"], Value::Null);
    })
    .await;
}

#[tokio::test]
async fn invalid_changes_commit_nothing() {
    run(|http| {
        let (repo, base) = seed(&http);
        let ai = Ai::owner(&repo);
        let good = upsert("good.txt", "1");
        for (change, expected) in [
            (edit("src/a.rs", "missing", "x"), "edit_not_found"),
            (edit("twice.txt", "same", "x"), "edit_ambiguous"),
            (edit("overlap.txt", "abab", "x"), "edit_ambiguous"),
            (edit("nope.txt", "a", "b"), "file_not_found"),
            (edit("data.bin", "a", "b"), "binary_file"),
            (json!({"path":"a","action":"upsert"}), "invalid_change"),
            (
                json!({"path":"a","action":"edit","oldText":"x"}),
                "invalid_change",
            ),
            (
                json!({"path":"a","action":"delete","content":"x"}),
                "invalid_change",
            ),
            (upsert("good.txt", "again"), "invalid_change"),
            (edit("good.txt", "1", "2"), "invalid_change"),
            (upsert("../escape", "x"), "invalid_request"),
            (upsert("/etc/passwd", "x"), "invalid_request"),
            (upsert("a/../../b", "x"), "invalid_request"),
            (
                json!({"path":"nope.txt","action":"delete"}),
                "invalid_request",
            ),
        ] {
            let request = ai.commit("main", &base, json!([good, change]));
            let (code, answer) = ai.refused("commit_files", request);
            assert_eq!(code, expected, "{change}: {answer}");
        }
        // Refused by the schema, before anything runs.
        let many: Vec<_> = (0..101).map(|i| upsert(&format!("f{i}"), "")).collect();
        for changes in [
            json!([]),
            json!(many),
            json!([{"path":"a","action":"chmod"}]),
            json!([{"path":"","action":"delete"}]),
            json!([{"path":"a","action":"upsert","content":"x","mode":"755"}]),
            json!([{"path":"a","action":"upsert","content":5}]),
        ] {
            let answer = ai
                .raw("commit_files", ai.commit("main", &base, changes))
                .ok();
            assert_eq!(answer["error"]["code"], -32602, "{answer}");
        }
        let large = upsert("large", &"x".repeat(1024 * 1024));
        ai.raw("commit_files", ai.commit("main", &base, json!([large])))
            .expect(413);
        assert_eq!(head(&repo, "main"), json!(base));
        let (code, _) = ai.refused("commit_files", ai.commit("gone", &base, json!([good])));
        assert_eq!(code, "branch_not_found");
        assert_eq!(
            ai.refused("create_branch", json!({"branchName":"a b..c"}))
                .0,
            "invalid_request"
        );
    })
    .await;
}

#[tokio::test]
async fn others_and_weaker_tokens_cannot_write() {
    run(|http| {
        let (repo, base) = seed(&http);
        let change = || json!([upsert("n.txt", "1")]);
        let denied = |ai: &Ai, branch: bool| {
            let commit = ai.commit("main", &base, change());
            assert_eq!(ai.refused("commit_files", commit).0, "permission_denied");
            if !branch {
                let (code, _) = ai.refused("create_branch", json!({"branchName":"x"}));
                assert_eq!(code, "permission_denied");
            }
        };
        // A stranger, also for pull requests and for reading through an edit.
        let stranger = Ai::new(&repo, &http.new_user(), None);
        denied(&stranger, false);
        let pull = json!({"sourceBranch":"main","targetBranch":"other","title":"t"});
        assert_eq!(stranger.refused("create_pull", pull).0, "permission_denied");
        let probe = stranger.commit("main", &base, json!([edit("src/a.rs", "fn one", "x")]));
        assert_eq!(
            stranger.refused("commit_files", probe).0,
            "permission_denied"
        );
        // A reader, and a member whose token was given less than the member has.
        let reader = granted_user(&repo, rights(false, false));
        denied(&Ai::new(&repo, &reader, Some(&rights(false, false))), false);
        let writer = granted_user(&repo, rights(true, true));
        denied(&Ai::new(&repo, &writer, Some(&rights(false, false))), false);
        let brancher = Ai::new(&repo, &writer, Some(&rights(false, true)));
        denied(&brancher, true);
        brancher.call("create_branch", json!({"branchName":"ok"}));
        // The same member with its full rights may write.
        let full = Ai::new(&repo, &writer, Some(&rights(true, true)));
        full.call("commit_files", full.commit("ok", &base, change()));
        // Revoked.
        let tokens = http
            .req("GET", "/api/auth/tokens")
            .auth(&writer.jwt())
            .send()
            .ok();
        for token in tokens.as_array().unwrap() {
            http.req("DELETE", &format!("/api/auth/tokens/{}", token["id"]))
                .auth(&writer.jwt())
                .send()
                .expect(204);
        }
        full.raw("create_branch", json!({"branchName":"late"}))
            .expect(401);
        assert_eq!(head(&repo, "main"), json!(base));
    })
    .await;
}

#[tokio::test]
async fn a_task_token_stays_on_its_branch_and_paths() {
    run(|http| {
        let (repo, base) = seed(&http);
        let token = repo
            .post(
                "/task-tokens",
                &json!({"name":"task","writablePaths":["src/"],"taskRef":"MT-1"}),
            )
            .send()
            .expect(201)
            .json();
        let task = Ai {
            http: http.clone(),
            token: token["token"].as_str().unwrap().into(),
            repo: repo.key.clone(),
        };
        let own = |changes| task.commit("ai/MT-1", &base, changes);
        for (tool, arguments, expected) in [
            (
                "commit_files",
                task.commit("main", &base, json!([upsert("src/n", "1")])),
                "task_branch_only",
            ),
            (
                "create_branch",
                json!({"branchName":"ai/other"}),
                "task_branch_only",
            ),
            (
                "commit_files",
                own(json!([upsert("src/n", "1"), upsert("infra/b", "1")])),
                "path_forbidden",
            ),
            (
                "commit_files",
                own(json!([edit("infra/a.yml", "x: 1", "x: 2")])),
                "path_forbidden",
            ),
            (
                "commit_files",
                own(json!([{"path":"infra/a.yml","action":"delete"}])),
                "path_forbidden",
            ),
        ] {
            assert_eq!(task.refused(tool, arguments).0, expected, "{tool}");
        }
        // Another repository of the same owner.
        let other = http.new_repo_for(&repo.owner, json!({}));
        let outside = Ai {
            repo: other.key.clone(),
            ..task.clone()
        };
        assert_eq!(
            outside
                .refused("create_branch", json!({"branchName":"x"}))
                .0,
            "permission_denied"
        );

        task.call(
            "commit_files",
            own(json!([edit("src/old.rs", "old", "new")])),
        );
        Ai::owner(&repo).call("create_branch", json!({"branchName":"human"}));
        let foreign = json!({"sourceBranch":"human","title":"t"});
        assert_eq!(task.refused("create_pull", foreign).0, "task_branch_only");
        task.call(
            "create_pull",
            json!({"sourceBranch":"ai/MT-1","title":"MT-1"}),
        );
        assert_eq!(head(&repo, "main"), json!(base));
    })
    .await;
}

#[tokio::test]
async fn repository_rules_and_human_approval_hold() {
    run(|http| {
        let (repo, base) = seed(&http);
        let ai = Ai::owner(&repo); // Even the owner's AI.
        ai.call("create_branch", json!({"branchName":"ai/work"}));
        for kind in [
            "blocked_paths",
            "secret_scan",
            "branch_review",
            "ai_changes_human_approval",
        ] {
            rule(&repo, kind);
        }
        let key = "AKIAIOSFODNN7EXAMPLE";
        for (branch, changes, reason) in [
            ("ai/work", json!([upsert(".env", "A=1")]), "blocked_paths"),
            (
                "ai/work",
                json!([upsert("k.txt", &format!("key = {key}\n"))]),
                "secret_scan",
            ),
            (
                "ai/work",
                json!([edit("src/old.rs", "old", &format!("old {key}"))]),
                "secret_scan",
            ),
            ("main", json!([upsert("n.txt", "1")]), "branch_review"),
        ] {
            let (code, answer) = ai.refused("commit_files", ai.commit(branch, &base, changes));
            assert_eq!(code, "rule_violation", "{reason}");
            assert!(
                !answer.to_string().contains(key),
                "the secret is not echoed"
            );
        }
        ai.call(
            "commit_files",
            ai.commit("ai/work", &base, json!([upsert("n.txt", "1")])),
        );
        let pull = ai.call("create_pull", json!({"sourceBranch":"ai/work","title":"t"}));
        assert_eq!(
            ai.call("get_pull_checks", json!({"id":pull["id"]}))["mergeable"],
            false
        );

        // No tool approves, merges or changes rules, and REST refuses the AI as well.
        let list = http
            .req("POST", "/mcp")
            .bearer(&ai.token)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .ok();
        let tools = list["result"]["tools"].as_array().unwrap();
        for word in ["merge", "approve", "delete_", "set_rule", "update_rule"] {
            assert!(
                !tools
                    .iter()
                    .any(|tool| tool["name"].as_str().unwrap().contains(word)),
                "{word}"
            );
        }
        let path = |action: &str| repo.api(&format!("/pull-requests/{}/{action}", pull["id"]));
        for action in ["approval", "merge"] {
            let response = http
                .req("POST", &path(action))
                .bearer(&ai.token)
                .json(&json!({}))
                .send();
            assert_eq!(response.status, 403, "{action}: {}", response.text());
        }
        assert_eq!(head(&repo, "main"), json!(base));
        for name in ["create_branch", "commit_files", "create_pull"] {
            let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
            assert_eq!(
                tool["annotations"],
                json!({"readOnlyHint":false,"openWorldHint":false,"destructiveHint":false})
            );
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            assert!(tool["outputSchema"].is_object());
        }
    })
    .await;
}
