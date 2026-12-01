//! Branches: list/get/create/switch/delete, names containing '/', merge analysis and merges.
mod common;
use common::*;
use serde_json::{json, Value};

fn analysis_shape() -> T {
    obj(vec![
        ("canAutoMerge", T::Bool),
        ("canFastForward", T::Bool),
        ("mergeBase", T::OptStr),
        ("commitsAhead", T::Int),
        ("commitsBehind", T::Int),
        (
            "conflicts",
            arr(obj(vec![
                ("filePath", T::Str),
                ("baseBlob", T::OptStr),
                ("targetBlob", T::OptStr),
                ("sourceBlob", T::OptStr),
                ("conflictType", T::Str),
                ("description", T::Str),
            ])),
        ),
        ("filesChangedInSource", T::Int),
        ("filesChangedInTarget", T::Int),
        ("summary", T::Str),
    ])
}

fn list_shape() -> T {
    obj(vec![("branches", arr(branch_shape())), ("defaultBranch", T::Str), ("currentBranch", T::OptStr), ("totalCount", T::Int)])
}

fn mk_branch(repo: &Repo, name: &str, from: Option<&str>) -> Value {
    let mut body = json!({"branchName": name});
    if let Some(f) = from {
        body["fromBranch"] = json!(f);
    }
    repo.post("/branches", &body).send().expect(201).json()
}

fn analyze(repo: &Repo, source: &str, target: Option<&str>) -> Resp {
    let mut r = repo.get("/branches/merge/analyze").query("sourceBranch", source);
    if let Some(t) = target {
        r = r.query("targetBranch", t);
    }
    r.send()
}

fn content(repo: &Repo, path: &str, r: &str) -> String {
    String::from_utf8(repo.get(&format!("/content/{path}")).query("ref", r).send().expect(200).body).unwrap()
}

// ------------------------------------------------------------------ list / get

#[test]
fn list_branches_empty_repository() {
    let repo = new_repo();
    let v = repo.get("/branches").send().ok();
    assert_shape(&v, &list_shape());
    assert_eq!(v, json!({"branches": [], "defaultBranch": "main", "currentBranch": null, "totalCount": 0}));
}

#[test]
fn list_and_get_branches_with_distance_to_default() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"a")]);
    mk_branch(&repo, "feature/x", Some("main"));
    push1(&repo, "feature/x", Some(&base.id), "x1", &[("a.txt", b"a"), ("x.txt", b"x")]);
    let main2 = push1(&repo, "main", Some(&base.id), "main2", &[("a.txt", b"a2")]);

    let v = repo.get("/branches").send().ok();
    assert_shape(&v, &list_shape());
    assert_eq!(v["totalCount"], json!(2));
    assert_eq!(v["defaultBranch"], json!("main"));
    let by_name = |n: &str| v["branches"].as_array().unwrap().iter().find(|b| b["branchName"] == json!(n)).unwrap().clone();
    let m = by_name("main");
    assert_eq!(m["default"], json!(true));
    assert_eq!(m["current"], json!(false));
    assert_eq!(m["headCommitId"], json!(main2.id));
    assert!(m["commitsAhead"].is_null() && m["commitsBehind"].is_null(), "no distance for the default branch");
    let f = by_name("feature/x");
    assert_eq!(f["default"], json!(false));
    assert_eq!(f["commitsAhead"], json!(1));
    assert_eq!(f["commitsBehind"], json!(1));

    // single-branch GET gives the same object
    let g = repo.get("/branches/feature/x").send().ok();
    assert_shape(&g, &branch_shape());
    assert_eq!(g, f);
    let g = repo.get("/branches/main").send().ok();
    assert_eq!(g["default"], json!(true));
}

#[test]
fn get_branch_errors() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    expect_v1_error(repo.get("/branches/nope").send(), 404, "BRANCH_NOT_FOUND");
    expect_v1_error(repo.get("/branches/no/such/branch").send(), 404, "BRANCH_NOT_FOUND");
    expect_v1_error(repo.get("/branches/a..b").send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.get("/branches/x.lock").send(), 400, "INVALID_ARGUMENT");
    // an encoded slash is refused by the HTTP layer rather than treated as '/'
    let r = req("GET", &repo.api("/branches/feature%2Fx")).auth(&repo.owner.jwt()).send();
    assert_eq!(r.status, 400, "{}", r.text());
}

#[test]
fn branch_names_with_slashes_and_dots_round_trip() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    for name in ["feature/login", "release/1.2.x", "a/b/c/d", "user.name/topic_1", "v1.0"] {
        let v = mk_branch(&repo, name, None);
        assert_eq!(v["branch"]["branchName"], json!(name));
        assert_eq!(repo.get(&format!("/branches/{name}")).send().ok()["branchName"], json!(name));
    }
    let list = repo.get("/branches").send().ok();
    assert_eq!(list["totalCount"], json!(6));
}

// ------------------------------------------------------------------ create

#[test]
fn create_branch_shape_and_start_points() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    let c2 = push1(&repo, "main", Some(&c1.id), "c2", &[("a.txt", b"2")]);

    // default start: head of the default branch
    let v = repo.post("/branches", &json!({"branchName": "b-default"})).send().expect(201).json();
    assert_shape(&v, &branch_op_shape());
    assert_eq!(v["success"], json!(true));
    assert_eq!(v["message"], json!("Branch created successfully"));
    assert_eq!(v["branch"]["headCommitId"], json!(c2.id));
    assert_eq!(v["branch"]["default"], json!(false));
    assert_eq!(v["branch"]["current"], json!(false));
    assert_eq!(v["branch"]["commitsAhead"], json!(0));
    assert_eq!(v["branch"]["commitsBehind"], json!(0));
    assert_eq!(v["details"], json!(format!("Created from commit: {}", c2.id)));

    // from a commit id
    let v = repo.post("/branches", &json!({"branchName": "b-commit", "fromCommitId": c1.id})).send().expect(201).json();
    assert_eq!(v["branch"]["headCommitId"], json!(c1.id));
    assert_eq!(v["branch"]["commitsBehind"], json!(1));
    // from another branch
    let v = mk_branch(&repo, "b-from-branch", Some("b-commit"));
    assert_eq!(v["branch"]["headCommitId"], json!(c1.id));
}

#[test]
fn create_branch_in_an_empty_repo_has_no_head() {
    let repo = new_repo();
    let v = mk_branch(&repo, "first", None);
    assert_shape(&v, &branch_op_shape());
    assert!(v["branch"]["headCommitId"].is_null());
    assert_eq!(v["details"], json!("Created from commit: repository default"));
}

#[test]
fn create_branch_errors() {
    let repo = new_repo();
    push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    expect_v1_error(repo.post("/branches", &json!({"branchName": "main"})).send(), 409, "BRANCH_ALREADY_EXISTS");
    for bad in ["a b", "a..b", "-lead", "/lead", "trail/", "x.lock", "a//b", "bad~name", "x:y"] {
        expect_v1_error(repo.post("/branches", &json!({"branchName": bad})).send(), 400, "INVALID_ARGUMENT");
    }
    expect_v1_error(repo.post("/branches", &json!({"branchName": ""})).send(), 400, "VALIDATION_ERROR");
    expect_v1_error(repo.post("/branches", &json!({})).send(), 400, "VALIDATION_ERROR");
    expect_v1_error(repo.post("/branches", &json!({"branchName": "n1", "fromBranch": "nope"})).send(), 404, "BRANCH_NOT_FOUND");
    expect_v1_error(repo.post("/branches", &json!({"branchName": "n2", "fromCommitId": "zzz"})).send(), 400, "INVALID_ARGUMENT");
    // permission
    let ro = granted_user(&repo, perms_with(true, &[("canCreateBranch", false)]));
    expect_v1_error(
        req("POST", &repo.api("/branches")).auth(&ro.jwt()).json(&json!({"branchName": "denied"})).send(),
        403,
        "PERMISSION_DENIED",
    );
}

// ------------------------------------------------------------------ switch

#[test]
fn switch_branch() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    mk_branch(&repo, "feature/s", None);
    let v = repo.post("/branches/switch", &json!({"branchName": "feature/s"})).send().ok();
    assert_shape(&v, &branch_op_shape());
    assert_eq!(v["message"], json!("Switched to branch successfully"));
    assert_eq!(v["branch"]["current"], json!(true));
    assert_eq!(v["branch"]["branchName"], json!("feature/s"));
    assert_eq!(v["details"], json!(format!("Current HEAD: {}", c1.id)));

    expect_v1_error(repo.post("/branches/switch", &json!({"branchName": "missing"})).send(), 404, "BRANCH_NOT_FOUND");
    let v = repo.post("/branches/switch", &json!({"branchName": "made/now", "createIfNotExists": true})).send().ok();
    assert_eq!(v["branch"]["headCommitId"], json!(c1.id));
    assert_eq!(v["branch"]["current"], json!(true));
    repo.get("/branches/made/now").send().expect(200);
    expect_v1_error(repo.post("/branches/switch", &json!({"branchName": "bad name"})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.post("/branches/switch", &json!({})).send(), 400, "VALIDATION_ERROR");
}

// ------------------------------------------------------------------ delete

#[test]
fn delete_branch() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    mk_branch(&repo, "topic", None);
    mk_branch(&repo, "feature/deep/name", None);

    let v = repo.delete("/branches/topic").send().ok();
    assert_shape(&v, &branch_op_shape());
    assert_eq!(v["success"], json!(true));
    assert_eq!(v["message"], json!("Branch deleted successfully"));
    assert_eq!(v["branch"]["branchName"], json!("topic"));
    assert!(v["branch"]["commitsAhead"].is_null() && v["branch"]["commitsBehind"].is_null());
    assert_eq!(v["details"], json!(format!("Deleted branch at commit: {}", c1.id)));
    expect_v1_error(repo.get("/branches/topic").send(), 404, "BRANCH_NOT_FOUND");

    let v = repo.delete("/branches/feature/deep/name").query("force", "true").send().ok();
    assert_eq!(v["branch"]["branchName"], json!("feature/deep/name"));
    assert_eq!(repo.v2get("/refs").send().ok()["branches"], json!({"main": c1.id}));
    // the commits survive the branch
    repo.get(&format!("/commits/{}", c1.id)).send().expect(200);
}

#[test]
fn delete_branch_rules() {
    let repo = new_repo();
    push1(&repo, "main", None, "c1", &[("a.txt", b"1")]);
    expect_v1_error(repo.delete("/branches/main").send(), 409, "BRANCH_OPERATION_FAILED");
    expect_v1_error(repo.delete("/branches/nope").send(), 404, "BRANCH_NOT_FOUND");
    expect_v1_error(repo.delete("/branches/a..b").send(), 400, "INVALID_ARGUMENT");
    mk_branch(&repo, "t", None);
    let no_delete = granted_user(&repo, perms_with(true, &[("canDeleteBranch", false)]));
    expect_v1_error(req("DELETE", &repo.api("/branches/t")).auth(&no_delete.jwt()).send(), 403, "PERMISSION_DENIED");
    // a moved default branch can be deleted... once it is no longer the default
    mk_branch(&repo, "other", None);
    repo.put("", &json!({"defaultBranch": "other"})).send().expect(200);
    expect_v1_error(repo.delete("/branches/other").send(), 409, "BRANCH_OPERATION_FAILED");
    repo.delete("/branches/main").send().expect(200);
}

// ------------------------------------------------------------------ merge analysis

#[test]
fn analyze_fast_forward_and_diverged() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"1\n2\n3\n"), ("b.txt", b"b\n")]);
    mk_branch(&repo, "feature/one", Some("main"));
    mk_branch(&repo, "feature/two", Some("main"));
    push1(&repo, "feature/one", Some(&base.id), "f1", &[("a.txt", b"1\n2\n3\n4\n"), ("b.txt", b"b\n"), ("n1.txt", b"n\n")]);
    push1(&repo, "feature/two", Some(&base.id), "f2", &[("a.txt", b"1\n2\n3\n"), ("b.txt", b"b2\n")]);

    let v = analyze(&repo, "feature/one", None).ok();
    assert_shape(&v, &analysis_shape());
    assert_eq!(v["canFastForward"], json!(true));
    assert_eq!(v["canAutoMerge"], json!(true));
    assert_eq!(v["mergeBase"], json!(base.id));
    assert_eq!(v["commitsAhead"], json!(1));
    assert_eq!(v["commitsBehind"], json!(0));
    assert_eq!(v["conflicts"], json!([]));
    assert_eq!(v["filesChangedInSource"], json!(2));
    assert_eq!(v["filesChangedInTarget"], json!(0));
    assert!(v["summary"].as_str().unwrap().starts_with("Fast-forward merge is possible."), "{v}");

    let v = analyze(&repo, "feature/two", Some("feature/one")).ok();
    assert_eq!(v["canFastForward"], json!(false));
    assert_eq!(v["canAutoMerge"], json!(true));
    assert_eq!(v["commitsAhead"], json!(1));
    assert_eq!(v["commitsBehind"], json!(1));
    assert_eq!(v["filesChangedInSource"], json!(1));
    assert_eq!(v["filesChangedInTarget"], json!(2));
}

#[test]
fn analyze_reports_conflicts_by_type() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("mod.txt", b"base\n"), ("del.txt", b"gone\n"), ("keep.txt", b"k\n")]);
    mk_branch(&repo, "src", Some("main"));
    // source: modify mod, modify del, add both
    push1(
        &repo,
        "src",
        Some(&base.id),
        "src",
        &[("mod.txt", b"src\n"), ("del.txt", b"changed\n"), ("keep.txt", b"k\n"), ("both.txt", b"src-added\n")],
    );
    // target (main): modify mod differently, delete del, add both differently
    push1(&repo, "main", Some(&base.id), "main", &[("mod.txt", b"main\n"), ("keep.txt", b"k\n"), ("both.txt", b"main-added\n")]);

    let v = analyze(&repo, "src", None).ok();
    assert_shape(&v, &analysis_shape());
    assert_eq!(v["canAutoMerge"], json!(false));
    assert_eq!(v["canFastForward"], json!(false));
    let conflicts = v["conflicts"].as_array().unwrap();
    let ty = |p: &str| conflicts.iter().find(|c| c["filePath"] == json!(p)).map(|c| c["conflictType"].as_str().unwrap().to_string());
    assert_eq!(ty("mod.txt").as_deref(), Some("MODIFIED_MODIFIED"));
    assert_eq!(ty("both.txt").as_deref(), Some("ADDED_ADDED"));
    let del = ty("del.txt").expect("delete/modify conflict");
    assert!(["DELETED_MODIFIED", "MODIFIED_DELETED"].contains(&del.as_str()), "{del}");
    assert_eq!(conflicts.len(), 3, "{v}");
    assert!(v["summary"].as_str().unwrap().contains("3 conflict(s)"), "{v}");
    let m = conflicts.iter().find(|c| c["filePath"] == json!("mod.txt")).unwrap();
    assert_eq!(m["baseBlob"], json!(sha256_hex(b"base\n")));
    assert_eq!(m["targetBlob"], json!(sha256_hex(b"main\n")));
    assert_eq!(m["sourceBlob"], json!(sha256_hex(b"src\n")));
    let a = conflicts.iter().find(|c| c["filePath"] == json!("both.txt")).unwrap();
    assert!(a["baseBlob"].is_null());
}

#[test]
fn analyze_errors() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"1")]);
    expect_v1_error(analyze(&repo, "nope", None), 404, "BRANCH_NOT_FOUND");
    expect_v1_error(analyze(&repo, "main", Some("nope")), 404, "BRANCH_NOT_FOUND");
    expect_v1_error(analyze(&repo, "a..b", None), 400, "INVALID_ARGUMENT");
    // a branch with no commits cannot be analysed
    let fresh = new_repo();
    mk_branch(&fresh, "a", None);
    mk_branch(&fresh, "b", None);
    expect_v1_error(analyze(&fresh, "a", Some("b")), 409, "BRANCH_OPERATION_FAILED");
}

// ------------------------------------------------------------------ merge

#[test]
fn fast_forward_merge_moves_the_target() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"1\n")]);
    mk_branch(&repo, "ff", Some("main"));
    let f = push1(&repo, "ff", Some(&base.id), "ff1", &[("a.txt", b"1\n2\n")]);
    let v = repo.post("/branches/merge", &json!({"sourceBranch": "ff", "strategy": "fast-forward"})).send().ok();
    assert_shape(&v, &branch_op_shape());
    assert_eq!(v["message"], json!("Fast-forward merge completed successfully"));
    assert_eq!(v["branch"]["branchName"], json!("main"));
    assert_eq!(v["branch"]["headCommitId"], json!(f.id));
    assert_eq!(v["details"], json!(format!("Fast-forwarded from {} to {}", base.id, f.id)));
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(f.id));
}

#[test]
fn no_ff_merge_creates_a_two_parent_commit() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"1\n2\n3\n4\n5\n"), ("b.txt", b"b\n")]);
    mk_branch(&repo, "left", Some("main"));
    mk_branch(&repo, "right", Some("main"));
    let l = push1(&repo, "left", Some(&base.id), "left", &[("a.txt", b"ONE\n2\n3\n4\n5\n"), ("b.txt", b"b\n")]);
    let r = push1(&repo, "right", Some(&base.id), "right", &[("a.txt", b"1\n2\n3\n4\nFIVE\n"), ("b.txt", b"b\n"), ("r.txt", b"r\n")]);

    let v = repo.post("/branches/merge", &json!({"sourceBranch": "right", "targetBranch": "left", "message": "merge it"})).send().ok();
    assert_shape(&v, &branch_op_shape());
    assert_eq!(v["message"], json!("Merge completed successfully"));
    assert_eq!(v["branch"]["branchName"], json!("left"));
    let head = v["branch"]["headCommitId"].as_str().unwrap().to_string();
    assert_ne!(head, l.id);
    assert!(v["details"].as_str().unwrap().contains(&head), "{v}");

    // the merge commit: parent = target head, mergeParent = source head, ms timestamp, message
    let c = repo.get(&format!("/commits/{head}")).send().ok();
    assert_eq!(c["parent"], json!(l.id));
    assert_eq!(c["mergeParent"], json!(r.id));
    assert_eq!(c["message"], json!("merge it"));
    assert_eq!(c["branch"], json!("left"));
    assert!(c["timestamp"].as_str().is_some_and(is_ts_ms), "{c}");
    assert_eq!(c["authorUid"], json!(repo.owner.uid));
    // line-level three-way merge of a.txt, plus the file added on the source side
    assert_eq!(content(&repo, "a.txt", "left"), "ONE\n2\n3\n4\nFIVE\n");
    assert_eq!(content(&repo, "r.txt", "left"), "r\n");
    assert_eq!(content(&repo, "b.txt", "left"), "b\n");
    // both parents are reachable through v2 fetch
    let f = repo.v2post("/commits/fetch", &json!({"wants": [head]})).send().ok();
    let ids: Vec<&str> = f["commits"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    for want in [&base.id, &l.id, &r.id, &head] {
        assert!(ids.contains(&want.as_str()), "{want} in {ids:?}");
    }
    // default message when none is given
    mk_branch(&repo, "r2", Some("right"));
    push1(&repo, "r2", Some(&r.id), "r2c", &[("a.txt", b"1\n2\n3\n4\nFIVE\n"), ("b.txt", b"b\n"), ("r.txt", b"r\nr2\n")]);
    push1(&repo, "main", Some(&base.id), "main-edit", &[("a.txt", b"1\n2\n3\n4\n5\n"), ("b.txt", b"b-main\n")]);
    let v = repo.post("/branches/merge", &json!({"sourceBranch": "r2"})).send().ok();
    let head = v["branch"]["headCommitId"].as_str().unwrap();
    let c = repo.get(&format!("/commits/{head}")).send().ok();
    assert_eq!(c["message"], json!("Merge branch 'r2' into 'main'"));
}

#[test]
fn merge_with_conflicts_is_409_with_the_conflict_list_and_changes_nothing() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"base\n")]);
    mk_branch(&repo, "side", Some("main"));
    push1(&repo, "side", Some(&base.id), "side", &[("a.txt", b"side\n")]);
    let m = push1(&repo, "main", Some(&base.id), "main", &[("a.txt", b"main\n")]);

    let r = repo.post("/branches/merge", &json!({"sourceBranch": "side"})).send();
    assert_eq!(r.status, 409, "{}", r.text());
    let v = r.json();
    assert_shape(
        &v,
        &obj(vec![
            ("success", T::Bool),
            ("errorCode", T::Str),
            ("message", T::Str),
            ("path", T::Str),
            ("timestamp", T::Instant),
            ("conflicts", analysis_shape_conflicts()),
        ]),
    );
    assert_eq!(v["errorCode"], json!("MERGE_CONFLICT"));
    assert_eq!(v["success"], json!(false));
    assert_eq!(v["conflicts"][0]["filePath"], json!("a.txt"));
    assert_eq!(v["conflicts"][0]["conflictType"], json!("MODIFIED_MODIFIED"));
    assert!(v["message"].as_str().unwrap().contains("1 conflict"), "{v}");
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(m.id), "target untouched");
}

fn analysis_shape_conflicts() -> T {
    match analysis_shape() {
        T::Obj(fields) => fields.into_iter().find(|(k, _)| *k == "conflicts").unwrap().1,
        _ => unreachable!(),
    }
}

#[test]
fn merge_with_auto_resolve_completes_despite_conflicts() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"base\n"), ("ok.txt", b"ok\n")]);
    mk_branch(&repo, "side", Some("main"));
    push1(&repo, "side", Some(&base.id), "side", &[("a.txt", b"side\n"), ("ok.txt", b"ok\n"), ("new.txt", b"new\n")]);
    let m = push1(&repo, "main", Some(&base.id), "main", &[("a.txt", b"main\n"), ("ok.txt", b"ok\n")]);
    let v = repo.post("/branches/merge", &json!({"sourceBranch": "side", "autoResolve": true})).send().ok();
    assert_eq!(v["message"], json!("Merge completed successfully"));
    let head = v["branch"]["headCommitId"].as_str().unwrap();
    assert_ne!(head, m.id);
    let c = repo.get(&format!("/commits/{head}")).send().ok();
    assert_eq!(c["parent"], json!(m.id));
    assert!(c["mergeParent"].is_string());
    assert_eq!(content(&repo, "new.txt", "main"), "new\n");
    assert_eq!(c["files"].as_object().unwrap().len(), 3);
}

#[test]
fn merge_already_up_to_date() {
    let repo = new_repo();
    let base = push1(&repo, "main", None, "base", &[("a.txt", b"1")]);
    mk_branch(&repo, "behind", Some("main"));
    push1(&repo, "main", Some(&base.id), "ahead", &[("a.txt", b"2")]);
    for body in [json!({"sourceBranch": "main", "targetBranch": "main"}), json!({"sourceBranch": "behind"})] {
        let v = repo.post("/branches/merge", &body).send().ok();
        assert_shape(&v, &branch_op_shape());
        assert_eq!(v["message"], json!("Already up-to-date"));
        assert_eq!(v["details"], json!("Source is already contained in target"));
    }
}

#[test]
fn merge_errors() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"1")]);
    expect_v1_error(repo.post("/branches/merge", &json!({"sourceBranch": "nope"})).send(), 404, "BRANCH_NOT_FOUND");
    mk_branch(&repo, "ok", None);
    expect_v1_error(repo.post("/branches/merge", &json!({"sourceBranch": "ok", "targetBranch": "nope"})).send(), 404, "BRANCH_NOT_FOUND");
    expect_v1_error(repo.post("/branches/merge", &json!({"sourceBranch": "a..b"})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.post("/branches/merge", &json!({})).send(), 400, "VALIDATION_ERROR");
    let v =
        expect_v1_error(repo.post("/branches/merge", &json!({"sourceBranch": "ok", "strategy": "bogus"})).send(), 400, "VALIDATION_ERROR");
    assert!(v["message"].as_str().unwrap().contains("Merge strategy must be"), "{v}");
    let no_merge = granted_user(&repo, perms_with(true, &[("canMerge", false)]));
    expect_v1_error(
        req("POST", &repo.api("/branches/merge")).auth(&no_merge.jwt()).json(&json!({"sourceBranch": "ok"})).send(),
        403,
        "PERMISSION_DENIED",
    );
    // empty branches cannot be merged
    let fresh = new_repo();
    mk_branch(&fresh, "a", None);
    mk_branch(&fresh, "b", None);
    expect_v1_error(
        fresh.post("/branches/merge", &json!({"sourceBranch": "a", "targetBranch": "b"})).send(),
        409,
        "BRANCH_OPERATION_FAILED",
    );
}
