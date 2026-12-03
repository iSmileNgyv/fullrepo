mod common;

use common::*;
use serde_json::{json, Value};

fn actor(nullable: bool) -> T {
    let field = || if nullable { T::OptStr } else { T::Str };
    obj(vec![("email", field()), ("actorKind", field()), ("agent", T::OptStr)])
}

fn page(full: bool) -> T {
    let mut fields = vec![
        ("id", T::Int),
        ("section", T::Str),
        ("contextKind", T::OptStr),
        ("parentId", T::OptInt),
        ("slug", T::Str),
        ("title", T::Str),
        ("stats", T::Any),
        ("position", T::Int),
        ("version", T::Int),
        ("outdated", T::Bool),
        ("outdatedReason", T::OptStr),
        ("outdatedAt", T::OptDt),
        ("archived", T::Bool),
        ("createdAt", T::Dt),
        ("updatedAt", T::Dt),
        ("updatedBy", actor(false)),
    ];
    if full {
        fields.extend([("content", T::Str), ("paths", arr(T::Str))]);
    }
    obj(fields)
}

#[test]
fn page_history_markers_and_archive_wire_shapes() {
    let repo = new_repo();
    let created = repo
        .post("/docs", &json!({"title":"How Things Work","content":"# Guide","message":"Initial","position":2}))
        .send()
        .expect(201)
        .json();
    assert_shape(&created, &page(true));
    assert_eq!(created["slug"], "how-things-work");
    assert_eq!(created["position"], 2);
    assert!(created["stats"].is_null());
    assert_eq!(created["version"], 1);
    assert_eq!(created["paths"], json!([]));
    let path = format!("/docs/{}", created["id"]);
    let read = repo.get(&path).send().ok();
    assert_eq!(read, created);
    let list = repo.get("/docs").query("section", "docs").send().ok();
    assert_shape(&list, &obj(vec![("pages", arr(page(false)))]));
    assert_eq!(list["pages"][0]["id"], created["id"]);

    let updated = repo.put(&path, &json!({"baseVersion":1,"title":"Edited","content":"# Updated"})).send().ok();
    assert_shape(&updated, &page(true));
    assert_eq!(updated["version"], 2);
    let stale = expect_error(repo.put(&path, &json!({"baseVersion":1,"content":""})).send(), 409, "doc_version_conflict");
    assert_shape(&stale, &obj(vec![("error", T::Str), ("message", T::Str), ("currentVersion", T::Int)]));
    assert_eq!(stale["currentVersion"], 2);
    let v1 = repo.get(&path).query("version", "1").send().ok();
    assert_shape(&v1, &page(true));
    assert_eq!(v1["title"], created["title"]);
    assert_eq!(v1["content"], created["content"]);
    let versions = repo.get(&format!("{path}/versions")).send().ok();
    assert_shape(
        &versions,
        &obj(vec![(
            "versions",
            arr(obj(vec![("version", T::Int), ("title", T::Str), ("message", T::OptStr), ("author", actor(false)), ("createdAt", T::Dt)])),
        )]),
    );
    assert_eq!(versions["versions"][0]["version"], 2);
    assert_eq!(versions["versions"][1]["message"], "Initial");

    let paths = repo.put(&format!("{path}/paths"), &json!({"paths":["src/","README.md"]})).send().ok();
    assert_shape(&paths, &page(true));
    assert_eq!(paths["paths"], json!(["README.md", "src/"]));
    let outdated = repo.post(&format!("{path}/outdated"), &json!({"outdated":true,"reason":"Changed source"})).send().ok();
    assert_shape(&outdated, &page(true));
    assert_eq!(outdated["outdatedReason"], "Changed source");
    assert!(outdated["outdatedAt"].is_string());
    let archived = repo.post(&format!("{path}/archive"), &json!({"reason":"Replaced"})).send().ok();
    assert_shape(&archived, &page(true));
    assert_eq!(archived["archived"], true);
    assert_eq!(repo.get("/docs").send().ok()["pages"], json!([]));
    assert_eq!(repo.get("/docs").query("includeArchived", "true").send().ok()["pages"][0]["id"], created["id"]);
    expect_error(repo.delete(&path).send(), 405, "method_not_allowed");

    let events = repo.get(&format!("{path}/events")).send().ok();
    assert_shape(
        &events,
        &obj(vec![(
            "events",
            arr(obj(vec![("id", T::Int), ("kind", T::Str), ("reason", T::Str), ("actor", actor(true)), ("createdAt", T::Dt)])),
        )]),
    );
    let kinds: Vec<_> = events["events"].as_array().unwrap().iter().map(|event| event["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["current", "paths", "outdated", "archived"]);
}

#[test]
fn context_returns_a_fixed_order_and_nullable_missing_pages() {
    let repo = new_repo();
    let created =
        repo.post("/docs", &json!({"section":"context","contextKind":"business_rules","content":"Rules"})).send().expect(201).json();
    assert_shape(&created, &page(true));
    assert_eq!(created["title"], "Business rules");
    let context = repo.get("/context").send().ok();
    assert_shape(
        &context,
        &obj(vec![(
            "sections",
            arr(obj(vec![
                ("kind", T::Str),
                ("title", T::Str),
                ("pageId", T::OptInt),
                ("content", T::OptStr),
                ("version", T::OptInt),
                ("outdated", T::Bool),
                ("updatedAt", T::OptDt),
            ])),
        )]),
    );
    let sections = context["sections"].as_array().unwrap();
    let kinds: Vec<_> = sections.iter().map(|section| section["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["overview", "architecture", "business_rules", "coding_standards", "access_rules", "known_issues"]);
    assert_eq!(
        sections[2],
        json!({"kind":"business_rules","title":"Business rules","pageId":created["id"],
        "content":"Rules","version":1,"outdated":false,"updatedAt":created["updatedAt"]})
    );
    for section in sections.iter().filter(|section| section["kind"] != "business_rules") {
        for field in ["pageId", "content", "version", "updatedAt"] {
            assert_eq!(section[field], Value::Null);
        }
        assert_eq!(section["outdated"], false);
    }
}
