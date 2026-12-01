//! Repositories: create / info / list / settings / update / delete, permissions, handshake.
mod common;
use common::*;
use serde_json::json;

fn create_response_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("key", T::Str),
        ("name", T::Str),
        ("description", T::OptStr),
        ("privateRepo", T::Bool),
        ("versioningMode", T::Str),
        ("defaultBranch", T::Str),
        ("releaseEnabled", T::Bool),
        ("ownerUid", T::Str),
        ("createdAt", T::LocalDt),
    ])
}

fn settings_shape() -> T {
    obj(vec![("releaseEnabled", T::Bool), ("taskRequired", T::Bool), ("autoIncrement", T::Bool), ("enforceSemanticVersioning", T::Bool)])
}

fn repo_permission_shape() -> T {
    obj(vec![
        ("repoKey", T::Str),
        ("userUid", T::Str),
        ("userEmail", T::Str),
        ("owner", T::Bool),
        ("canRead", T::Bool),
        ("canPull", T::Bool),
        ("canPush", T::Bool),
        ("canCreateBranch", T::Bool),
        ("canDeleteBranch", T::Bool),
        ("canMerge", T::Bool),
        ("canCreateTag", T::Bool),
        ("canDeleteTag", T::Bool),
        ("canManageRepo", T::Bool),
        ("canBypassTaskPolicy", T::Bool),
    ])
}

fn handshake_shape() -> T {
    obj(vec![
        ("success", T::Bool),
        ("user", obj(vec![("id", T::Int), ("userUid", T::Str), ("email", T::Str)])),
        (
            "repository",
            obj(vec![
                ("id", T::Int),
                ("repoKey", T::Str),
                ("name", T::Str),
                ("description", T::OptStr),
                ("privateRepo", T::Bool),
                ("versioningMode", T::Str),
                ("defaultBranch", T::Str),
            ]),
        ),
        ("permissions", perms_shape()),
    ])
}

// ------------------------------------------------------------------ create

#[test]
fn create_repository_defaults() {
    let u = new_user();
    let name = format!("r{}", uniq());
    let v = create_repo_resp(&u, &json!({"name": name, "versioningMode": "project"})).expect(201).json();
    assert_shape(&v, &create_response_shape());
    assert_eq!(v["key"], json!(name));
    assert_eq!(v["name"], json!(name));
    assert_eq!(v["versioningMode"], json!("PROJECT"), "mode is upper-cased in responses");
    assert_eq!(v["defaultBranch"], json!("main"));
    assert_eq!(v["privateRepo"], json!(true));
    assert_eq!(v["releaseEnabled"], json!(false));
    assert!(v["description"].is_null());
    assert_eq!(v["ownerUid"], json!(u.uid));
}

#[test]
fn create_repository_with_all_options() {
    let u = new_user();
    let name = format!("r{}", uniq());
    let v = create_repo_resp(
        &u,
        &json!({"name": name, "versioningMode": "PROJECT", "description": "hello", "privateRepo": false,
                "defaultBranch": "trunk/x", "releaseEnabled": true}),
    );
    // the pattern for versioningMode is lower-case only
    expect_v1_error(v, 400, "VALIDATION_ERROR");
    let v = create_repo_resp(
        &u,
        &json!({"name": name, "versioningMode": "project", "description": "hello", "privateRepo": false,
                "defaultBranch": "trunk/x", "releaseEnabled": true}),
    )
    .expect(201)
    .json();
    assert_eq!(v["description"], json!("hello"));
    assert_eq!(v["privateRepo"], json!(false));
    assert_eq!(v["defaultBranch"], json!("trunk/x"));
    assert_eq!(v["releaseEnabled"], json!(true));
}

#[test]
fn repository_key_is_a_slug_of_the_name() {
    let u = new_user();
    let tag = uniq();
    let v = create_repo_resp(&u, &json!({"name": format!("My_Repo-{tag}"), "versioningMode": "project"})).expect(201).json();
    assert_eq!(v["key"], json!(format!("my-repo-{tag}")), "lower-cased, runs of non [a-z0-9] become '-'");
    assert_eq!(v["name"], json!(format!("My_Repo-{tag}")));
    // lookups are by the exact (lower-case) key
    req("GET", &format!("/api/repositories/my-repo-{tag}/info")).auth(&u.jwt()).send().expect(200);
    expect_v1_error(req("GET", &format!("/api/repositories/MY-REPO-{tag}/info")).auth(&u.jwt()).send(), 404, "REPOSITORY_NOT_FOUND");
}

#[test]
fn create_repository_validation() {
    let u = new_user();
    let ok_name = format!("r{}", uniq());
    for (label, body) in [
        ("short name", json!({"name": "ab", "versioningMode": "project"})),
        ("space in name", json!({"name": "ab cd", "versioningMode": "project"})),
        ("missing name", json!({"versioningMode": "project"})),
        ("bad mode", json!({"name": ok_name, "versioningMode": "svn"})),
        ("bad default branch", json!({"name": ok_name, "versioningMode": "project", "defaultBranch": "a b"})),
        ("long description", json!({"name": ok_name, "versioningMode": "project", "description": "d".repeat(501)})),
    ] {
        let r = create_repo_resp(&u, &body);
        let v = expect_v1_error(r, 400, "VALIDATION_ERROR");
        assert!(v["message"].as_str().unwrap().starts_with("Validation failed: "), "{label}: {v}");
    }
}

#[test]
fn versioning_mode_is_required_and_object_mode_is_unavailable() {
    let u = new_user();
    let name = format!("r{}", uniq());
    let v = expect_v1_error(create_repo_resp(&u, &json!({"name": name})), 400, "INVALID_ARGUMENT");
    assert!(v["message"].as_str().unwrap().contains("Unknown versioning mode"), "{v}");
    let v = expect_v1_error(create_repo_resp(&u, &json!({"name": name, "versioningMode": "object"})), 400, "INVALID_ARGUMENT");
    assert!(v["message"].as_str().unwrap().contains("not available yet"), "{v}");
}

// ------------------------------------------------------------------ info / list

#[test]
fn info_shape_and_access_control() {
    let repo = new_repo();
    let v = repo.get("/info").send().ok();
    assert_shape(&v, &repo_info_shape());
    assert_eq!(v["key"], json!(repo.key));
    assert_eq!(v["ownerUid"], json!(repo.owner.uid));

    // PAT (Basic) works too
    req("GET", &repo.api("/info")).auth(&repo.auth()).send().expect(200);

    // a stranger is denied, an anonymous caller is unauthenticated
    let stranger = new_user();
    expect_v1_error(req("GET", &repo.api("/info")).auth(&stranger.jwt()).send(), 403, "PERMISSION_DENIED");
    assert_unauthorized(req("GET", &repo.api("/info")).send());
}

#[test]
fn unknown_repository_is_404_everywhere() {
    let u = new_user();
    let key = format!("nope-{}", uniq());
    for (m, tail) in [
        ("GET", "/info"),
        ("GET", "/settings"),
        ("GET", "/refs"),
        ("GET", "/tree"),
        ("GET", "/commits"),
        ("GET", "/branches"),
        ("GET", "/pull-requests"),
        ("GET", "/permissions"),
        ("GET", "/permissions/effective"),
        ("GET", "/tokens/permissions"),
        ("POST", "/handshake"),
    ] {
        let r = req(m, &format!("/api/repositories/{key}{tail}")).auth(&u.jwt()).send();
        let v = expect_v1_error(r, 404, "REPOSITORY_NOT_FOUND");
        assert!(v["message"].as_str().unwrap().contains(&key), "{v}");
    }
}

#[test]
fn invalid_repository_key_is_a_400() {
    let u = new_user();
    let r = req("GET", "/api/repositories/bad.key/info").auth(&u.jwt()).send();
    let v = expect_v1_error(r, 400, "VALIDATION_ERROR");
    assert!(v["message"].as_str().unwrap().contains("Invalid repository key"), "{v}");
}

#[test]
fn list_repositories_returns_owned_and_granted_only() {
    let a = new_user();
    let ra = new_repo_for(&a, json!({}));
    let rb = new_repo();
    let v = req("GET", "/api/repositories").auth(&a.jwt()).send().ok();
    assert_shape(&v, &arr(repo_info_shape()));
    let keys: Vec<&str> = v.as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert_eq!(keys, vec![ra.key.as_str()]);

    grant(&rb, &a, perms(false));
    let v = req("GET", "/api/repositories").auth(&a.jwt()).send().ok();
    let mut keys: Vec<String> = v.as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap().to_string()).collect();
    keys.sort();
    let mut want = vec![ra.key.clone(), rb.key.clone()];
    want.sort();
    assert_eq!(keys, want, "a permission row (even all-false) makes the repo visible in the list");
}

// ------------------------------------------------------------------ settings

#[test]
fn settings_defaults_and_partial_update() {
    let repo = new_repo();
    let v = repo.get("/settings").send().ok();
    assert_shape(&v, &settings_shape());
    assert_eq!(v, json!({"releaseEnabled": false, "taskRequired": false, "autoIncrement": true, "enforceSemanticVersioning": true}));

    let v = repo.put("/settings", &json!({"taskRequired": true})).send().ok();
    assert_shape(&v, &settings_shape());
    assert_eq!(v["taskRequired"], json!(true));
    assert_eq!(v["autoIncrement"], json!(true), "unspecified fields are untouched");

    let v = repo.put("/settings", &json!({"autoIncrement": false, "enforceSemanticVersioning": false, "releaseEnabled": true})).send().ok();
    assert_eq!(v, json!({"releaseEnabled": true, "taskRequired": true, "autoIncrement": false, "enforceSemanticVersioning": false}));
    assert_eq!(repo.get("/settings").send().ok(), v);
    // reflected in info
    assert_eq!(repo.get("/info").send().ok()["releaseEnabled"], json!(true));
}

#[test]
fn settings_require_manage_permission() {
    let repo = new_repo();
    let reader = granted_user(&repo, perms_with(true, &[("canManageRepo", false)]));
    expect_v1_error(req("GET", &repo.api("/settings")).auth(&reader.jwt()).send(), 403, "PERMISSION_DENIED");
    expect_v1_error(
        req("PUT", &repo.api("/settings")).auth(&reader.jwt()).json(&json!({"taskRequired": true})).send(),
        403,
        "PERMISSION_DENIED",
    );
    let manager = granted_user(&repo, perms_with(false, &[("canManageRepo", true)]));
    req("GET", &repo.api("/settings")).auth(&manager.jwt()).send().expect(200);
}

// ------------------------------------------------------------------ update / delete

#[test]
fn update_repository_info() {
    let repo = new_repo();
    let v = repo.put("", &json!({"name": "Renamed-repo", "description": "new text", "privateRepo": false})).send().ok();
    assert_shape(&v, &repo_info_shape());
    assert_eq!(v["name"], json!("Renamed-repo"));
    assert_eq!(v["key"], json!(repo.key), "the key never changes");
    assert_eq!(v["description"], json!("new text"));
    assert_eq!(v["privateRepo"], json!(false));
    assert!(v["updatedAt"].is_string());

    // default branch can be moved to a branch that does not exist yet
    let v = repo.put("", &json!({"defaultBranch": "dev"})).send().ok();
    assert_eq!(v["defaultBranch"], json!("dev"));
    let refs = repo.get("/refs").send().ok();
    assert_eq!(refs["defaultBranch"], json!("dev"));
    assert_eq!(refs["branches"], json!({}), "a branch without commits is not listed in refs");
    // an empty body changes nothing
    let v = repo.put("", &json!({})).send().ok();
    assert_eq!(v["name"], json!("Renamed-repo"));
}

#[test]
fn update_repository_validation_and_permission() {
    let repo = new_repo();
    expect_v1_error(repo.put("", &json!({"name": "a"})).send(), 400, "VALIDATION_ERROR");
    expect_v1_error(repo.put("", &json!({"versioningMode": "object"})).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.put("", &json!({"versioningMode": "Project"})).send(), 400, "VALIDATION_ERROR");
    let reader = granted_user(&repo, perms_with(true, &[("canManageRepo", false)]));
    expect_v1_error(req("PUT", &repo.api("")).auth(&reader.jwt()).json(&json!({"description": "x"})).send(), 403, "PERMISSION_DENIED");
}

#[test]
fn delete_repository_removes_everything() {
    let repo = new_repo();
    let c = push1(&repo, "main", None, "c1", &[("a.txt", b"a")]);
    let stranger = new_user();
    expect_v1_error(req("DELETE", &repo.api("")).auth(&stranger.jwt()).send(), 403, "PERMISSION_DENIED");

    let r = repo.delete("").send().expect(204);
    assert!(r.body.is_empty());
    expect_v1_error(repo.get("/info").send(), 404, "REPOSITORY_NOT_FOUND");
    expect_v1_error(repo.get(&format!("/commits/{}", c.id)).send(), 404, "REPOSITORY_NOT_FOUND");
    expect_v2_error(repo.v2get("/refs").send(), 404, "repository_not_found");
    expect_v1_error(repo.delete("").send(), 404, "REPOSITORY_NOT_FOUND");
    let list = req("GET", "/api/repositories").auth(&repo.owner.jwt()).send().ok();
    assert_eq!(list, json!([]));
}

// ------------------------------------------------------------------ handshake & permissions

#[test]
fn handshake_shape_for_owner_via_jwt_and_pat() {
    let repo = new_repo();
    for auth in [repo.owner.jwt(), repo.auth()] {
        let v = req("POST", &repo.api("/handshake")).auth(&auth).send().ok();
        assert_shape(&v, &handshake_shape());
        assert_eq!(v["success"], json!(true));
        assert_eq!(v["user"]["email"], json!(repo.owner.email));
        assert_eq!(v["user"]["userUid"], json!(repo.owner.uid));
        assert_eq!(v["repository"]["repoKey"], json!(repo.key));
        assert_eq!(v["repository"]["versioningMode"], json!("PROJECT"));
        assert_eq!(v["repository"]["defaultBranch"], json!("main"));
        assert_eq!(v["permissions"], perms(true));
    }
}

#[test]
fn handshake_does_not_require_read_permission() {
    let repo = new_repo();
    let nobody = granted_user(&repo, perms(false));
    let v = req("POST", &repo.api("/handshake")).auth(&nobody.jwt()).send().ok();
    assert_shape(&v, &handshake_shape());
    assert_eq!(v["permissions"], perms(false));
    // but a user without any permission row is denied
    let stranger = new_user();
    expect_v1_error(req("POST", &repo.api("/handshake")).auth(&stranger.jwt()).send(), 403, "PERMISSION_DENIED");
    assert_unauthorized(req("POST", &repo.api("/handshake")).send());
}

#[test]
fn token_permission_endpoints_shapes() {
    let repo = new_repo();
    let v = repo.get("/tokens/permissions").send().ok();
    assert_shape(&v, &perms_shape());
    assert_eq!(v, perms(true));

    let v = repo.get("/permissions/effective").send().ok();
    assert_shape(&v, &obj(vec![("source", T::Str), ("tokenId", T::OptInt), ("permissions", perms_shape())]));
    assert_eq!(v["source"], json!("OWNER"));
    assert!(v["tokenId"].is_null(), "JWT requests have no tokenId");

    let v = repo.post("/tokens/cli", &json!({"tokenName": "cli-token", "expiresInDays": 7})).send().ok();
    assert_shape(
        &v,
        &obj(vec![
            ("repoKey", T::Str),
            (
                "token",
                obj(vec![
                    ("id", T::Int),
                    ("tokenName", T::Str),
                    ("rawToken", T::Str),
                    ("tokenPrefix", T::Str),
                    ("expiresAt", T::OptLocalDt),
                    ("createdAt", T::LocalDt),
                    ("lastUsedAt", T::OptLocalDt),
                    ("revoked", T::Bool),
                ]),
            ),
            ("permissions", perms_shape()),
        ]),
    );
    assert_eq!(v["repoKey"], json!(repo.key));
    let raw = v["token"]["rawToken"].as_str().unwrap();
    // the freshly minted token works as Basic credentials
    req("GET", &repo.api("/info")).auth(&Auth::Basic(repo.owner.email.clone(), raw.to_string())).send().expect(200);
}

#[test]
fn cli_token_endpoint_validates_and_checks_access() {
    let repo = new_repo();
    let r = repo.post("/tokens/cli", &json!({"tokenName": "a"})).send();
    expect_v1_error(r, 400, "VALIDATION_ERROR");
    let stranger = new_user();
    let r = req("POST", &repo.api("/tokens/cli")).auth(&stranger.jwt()).json(&json!({"tokenName": "abc"})).send();
    expect_v1_error(r, 403, "PERMISSION_DENIED");
}

#[test]
fn repo_permissions_list_upsert_delete() {
    let repo = new_repo();
    let guest = new_user();

    let list = repo.get("/permissions").send().ok();
    assert_shape(&list, &arr(repo_permission_shape()));
    assert_eq!(list.as_array().unwrap().len(), 1, "only the owner at first");
    assert_eq!(list[0]["owner"], json!(true));
    assert_eq!(list[0]["userEmail"], json!(repo.owner.email));
    assert_eq!(list[0]["repoKey"], json!(repo.key));

    // upsert by email
    let mut body = perms_with(false, &[("canRead", true), ("canPull", true)]);
    body["userEmail"] = json!(guest.email);
    let v = repo.put("/permissions", &body).send().ok();
    assert_shape(&v, &repo_permission_shape());
    assert_eq!(v["userUid"], json!(guest.uid));
    assert_eq!(v["owner"], json!(false));
    assert_eq!(v["canPull"], json!(true));
    assert_eq!(v["canPush"], json!(false));

    // upsert again by uid replaces
    let mut body = perms_with(false, &[("canRead", true), ("canPush", true)]);
    body["userUid"] = json!(guest.uid);
    let v = repo.put("/permissions", &body).send().ok();
    assert_eq!(v["canPull"], json!(false));
    assert_eq!(v["canPush"], json!(true));

    let list = repo.get("/permissions").send().ok();
    assert_eq!(list.as_array().unwrap().len(), 2);

    // the guest now sees the repo
    let eff = req("GET", &repo.api("/permissions/effective")).auth(&guest.jwt()).send().ok();
    assert_eq!(eff["source"], json!("USER_REPO"));
    assert_eq!(eff["permissions"]["canPush"], json!(true));

    // delete by email, idempotent
    repo.delete("/permissions").query("userEmail", &guest.email).send().expect(204);
    repo.delete("/permissions").query("userEmail", &guest.email).send().expect(204);
    expect_v1_error(req("GET", &repo.api("/info")).auth(&guest.jwt()).send(), 403, "PERMISSION_DENIED");
    assert_eq!(repo.get("/permissions").send().ok().as_array().unwrap().len(), 1);
}

#[test]
fn repo_permissions_errors() {
    let repo = new_repo();
    // no user identifier
    expect_v1_error(repo.put("/permissions", &perms(true)).send(), 400, "INVALID_ARGUMENT");
    expect_v1_error(repo.delete("/permissions").send(), 400, "INVALID_ARGUMENT");
    // unknown user
    let mut body = perms(true);
    body["userEmail"] = json!(format!("ghost-{}@contract.test", uniq()));
    let v = expect_v1_error(repo.put("/permissions", &body).send(), 400, "INVALID_ARGUMENT");
    assert_eq!(v["message"], json!("User not found"));
    // flags are mandatory
    let guest = new_user();
    let r = repo.put("/permissions", &json!({"userEmail": guest.email, "canRead": true})).send();
    expect_v1_error(r, 400, "VALIDATION_ERROR");
    // managing needs canManageRepo
    let reader = granted_user(&repo, perms_with(true, &[("canManageRepo", false)]));
    expect_v1_error(req("GET", &repo.api("/permissions")).auth(&reader.jwt()).send(), 403, "PERMISSION_DENIED");
    let mut body = perms(true);
    body["userEmail"] = json!(guest.email);
    expect_v1_error(req("PUT", &repo.api("/permissions")).auth(&reader.jwt()).json(&body).send(), 403, "PERMISSION_DENIED");
}

#[test]
fn permission_flags_gate_actions() {
    let repo = new_repo();
    push1(&repo, "main", None, "c1", &[("a.txt", b"a")]);
    // read-only user
    let ro = granted_user(&repo, perms_with(false, &[("canRead", true), ("canPull", true)]));
    req("GET", &repo.api("/refs")).auth(&ro.jwt()).send().expect(200);
    let r = req("POST", &repo.api("/push")).auth(&ro.jwt()).json(&json!({"branch": "x", "newCommit": {"id": "abc"}})).send();
    expect_v1_error(r, 403, "PERMISSION_DENIED");
    expect_v1_error(
        req("POST", &repo.api("/branches")).auth(&ro.jwt()).json(&json!({"branchName": "b1"})).send(),
        403,
        "PERMISSION_DENIED",
    );
    // a user without read cannot read
    let none = granted_user(&repo, perms(false));
    expect_v1_error(req("GET", &repo.api("/refs")).auth(&none.jwt()).send(), 403, "PERMISSION_DENIED");
    expect_v1_error(req("GET", &repo.api("/info")).auth(&none.jwt()).send(), 403, "PERMISSION_DENIED");
    expect_v2_error(req("GET", &repo.v2("/refs")).auth(&none.jwt()).send(), 403, "permission_denied");
    // a user with canCreateBranch only can create but not read branches
    let cb = granted_user(&repo, perms_with(false, &[("canCreateBranch", true), ("canRead", true)]));
    req("POST", &repo.api("/branches")).auth(&cb.jwt()).json(&json!({"branchName": "b2"})).send().expect(201);
}
