mod common;

use common::*;
use serde_json::json;

fn counts(keys: &[&'static str]) -> T {
    obj(keys.iter().map(|&key| (key, T::Int)).collect())
}

#[test]
fn stats_wire_shape_defaults_and_push_counts() {
    let repo = new_repo();
    let first = make_commit(None, None, "First", "main", &[("path", b"first")]);
    let second = make_commit(Some(&first.id), None, "Second", "main", &[("path", b"second")]);
    push_ok(&repo, "main", None, &[&first, &second]);
    let stats = repo.get("/stats").send().ok();
    assert_shape(
        &stats,
        &obj(vec![
            ("period", obj(vec![("from", T::Str), ("to", T::Str)])),
            ("generatedAt", T::Dt),
            (
                "commits",
                obj(vec![
                    ("total", T::Int),
                    ("human", T::Int),
                    ("ai", T::Int),
                    ("branches", arr(obj(vec![("branch", T::Str), ("commits", T::Int)]))),
                ]),
            ),
            ("pulls", counts(&["opened", "merged", "closed", "openNow"])),
            (
                "findings",
                obj(vec![
                    ("new", T::Int),
                    ("openNow", T::Int),
                    ("blockingNow", T::Int),
                    ("bySeverity", counts(&["info", "low", "medium", "high", "critical"])),
                    ("byCategory", counts(&["security", "bug", "performance", "quality", "documentation", "other"])),
                    ("closed", counts(&["fixed", "dismissed", "false_positive"])),
                ]),
            ),
            ("docs", counts(&["updated", "flaggedOutdated", "outdatedNow"])),
            ("tasks", obj(vec![("started", T::Int), ("finished", counts(&["done", "failed", "cancelled"]))])),
            ("blocked", obj(vec![("total", T::Int), ("byReason", arr(obj(vec![("reason", T::Str), ("count", T::Int)])))])),
        ]),
    );
    assert_eq!(stats["commits"], json!({"total":2,"human":2,"ai":0,"branches":[{"branch":"main","commits":2}]}));
    let prior = repo.get("/stats").query("to", "2020-01-02").send().ok();
    assert_eq!(prior["period"], json!({"from":"2019-12-27","to":"2020-01-02"}));
    assert_eq!(prior["commits"]["total"], 0);
    for (from, to, field) in [("2024-01-01", "bogus", "to"), ("2024-01-02", "2024-01-01", "from"), ("2024-01-01", "2025-01-01", "from")] {
        let req = repo.get("/stats").query("from", from).query("to", to);
        let error = expect_error(req.send(), 400, "invalid_request");
        assert_shape(&error, &obj(vec![("error", T::Str), ("message", T::Str), ("field", T::Str)]));
        assert_eq!(error["field"], field);
    }
}

#[test]
fn report_create_replace_and_read_historical_stats() {
    let repo = new_repo();
    let stats = repo.get("/stats").send().ok();
    let from = &stats["period"]["from"];
    let to = &stats["period"]["to"];
    let mut input = json!({"from":from,"to":to,"commentary":"Initial","stats":{"commits":{"total":999}}});
    let first = repo.post("/reports", &input).send().expect(201).json();
    assert_eq!(first["section"], "reports");
    assert_eq!(first["version"], 1);
    assert_eq!(first["content"], "Initial");
    assert_eq!(first["stats"]["commits"], stats["commits"]);

    repo.post("/docs", &json!({"title":"Guide","content":"Start here"})).send().expect(201);
    input["commentary"] = json!("Updated");
    let second = repo.post("/reports", &input).send().ok();
    assert_eq!(second["id"], first["id"]);
    assert_eq!(second["version"], 2);
    assert_eq!(second["stats"]["docs"]["updated"], 1);
    let path = format!("/docs/{}", first["id"]);
    let edited = repo.put(&path, &json!({"baseVersion":2,"content":"Edited","stats":null})).send().ok();
    assert_eq!(edited["stats"], second["stats"]);
    assert_eq!(repo.get(&path).query("version", "1").send().ok()["stats"], first["stats"]);

    for (body, field) in [
        (json!({"to":to,"commentary":"Missing from"}), "from"),
        (json!({"from":from,"commentary":"Missing to"}), "to"),
        (json!({"from":from,"to":to,"commentary":""}), "commentary"),
        (json!({"from":from,"to":to,"title":"a".repeat(201),"commentary":"Too long"}), "title"),
    ] {
        let error = expect_error(repo.post("/reports", &body).send(), 400, "invalid_request");
        assert!(error["message"].as_str().unwrap().contains(field));
    }
}
