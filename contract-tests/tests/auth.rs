//! Authentication: Keycloak bearer validation, JIT provisioning, self, PAT CRUD and token permissions.
mod common;
use common::*;
use serde_json::json;

fn token_response_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("tokenName", T::Str),
        ("rawToken", T::Str),
        ("tokenPrefix", T::Str),
        ("kind", T::Str),
        ("agent", T::OptStr),
        ("expiresAt", T::OptDt),
        ("createdAt", T::Dt),
        ("lastUsedAt", T::OptDt),
        ("revoked", T::Bool),
    ])
}

fn token_summary_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("tokenName", T::Str),
        ("tokenPrefix", T::Str),
        ("kind", T::Str),
        ("agent", T::OptStr),
        ("expiresAt", T::OptDt),
        ("createdAt", T::Dt),
        ("lastUsedAt", T::OptDt),
        ("revoked", T::Bool),
    ])
}

fn token_perm_shape() -> T {
    obj(vec![
        ("repoKey", T::Str),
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

// ------------------------------------------------------------------ bearer tokens

#[test]
fn first_request_provisions_the_user_from_the_token() {
    let sub = format!("sub-{}", uniq());
    let email = format!("Jit-{}@Contract.Test", uniq());
    let token = mint_with(&sub, &email, |c| c["name"] = json!("Jit User"));
    let v = req("GET", "/api/auth/self").bearer(&token).send().ok();
    assert_eq!(v["userUid"], json!(sub));
    assert_eq!(v["email"], json!(email.to_lowercase()));
    assert_eq!(v["displayName"], json!("Jit User"));
    assert_eq!(v["isAdmin"], json!(false));
    let again = req("GET", "/api/auth/self").bearer(&token).send().ok();
    assert_eq!(again["userId"], v["userId"], "the same row is reused");
}

#[test]
fn wrong_audience_expired_and_wrong_issuer_are_401() {
    let u = new_user();
    let bad = [
        mint_with(&u.uid, &u.email, |c| c["aud"] = json!(["aihub-api"])),
        mint_with(&u.uid, &u.email, |c| c["exp"] = json!(now_secs() - 3600)),
        mint_with(&u.uid, &u.email, |c| c["nbf"] = json!(now_secs() + 3600)),
        mint_with(&u.uid, &u.email, |c| c["iss"] = json!("https://evil.example/realms/iso")),
        mint_with(&u.uid, &u.email, |c| {
            c.as_object_mut().unwrap().remove("aud");
        }),
    ];
    for t in &bad {
        assert_unauthorized(req("GET", "/api/auth/self").bearer(t).send());
    }
    // a token whose audience list merely contains ours is accepted
    let ok = mint_with(&u.uid, &u.email, |c| c["aud"] = json!(["aihub-api", AUDIENCE]));
    req("GET", "/api/auth/self").bearer(&ok).send().expect(200);
}

#[test]
fn removed_password_endpoints_are_gone() {
    for p in ["/api/auth/register", "/api/auth/login", "/api/auth/refresh"] {
        let r = req("POST", p).json(&json!({"email": "a@b.io", "password": "abcdef"})).send();
        assert_eq!(r.status, 404, "{p} no longer exists");
    }
}

#[test]
fn only_config_and_web_login_need_no_credentials() {
    for (m, p) in [
        ("GET", "/api/auth/self"),
        ("GET", "/api/auth/tokens"),
        ("POST", "/api/auth/tokens"),
        ("GET", "/api/me/access"),
        ("GET", "/api/repositories"),
        ("POST", "/api/repositories"),
        ("GET", "/api/repositories/anything/info"),
        ("GET", "/api/repositories/anything/sync/refs"),
        ("GET", "/api/repositories/anything/releases"),
    ] {
        assert_unauthorized(req(m, p).send());
    }
    let v = req("GET", "/api/auth/config").send().ok();
    assert_shape(
        &v,
        &obj(vec![
            ("issuer", T::Str),
            ("audience", T::Str),
            ("cliClientId", T::Str),
            ("scopes", T::Str),
            ("authorizationEndpoint", T::Str),
            ("tokenEndpoint", T::Str),
            ("deviceAuthorizationEndpoint", T::Str),
            ("loginUrl", T::Str),
            ("logoutUrl", T::Str),
        ]),
    );
    assert_eq!(v["audience"], json!(AUDIENCE));
    let r = req("GET", "/auth/login").fresh_ip().send().expect(302);
    assert!(r.header("location").unwrap().contains("code_challenge_method=S256"));
}

// ------------------------------------------------------------------ self + JWT validation

#[test]
fn self_with_jwt() {
    let u = new_user();
    let v = req("GET", "/api/auth/self").auth(&u.jwt()).send().ok();
    assert_shape(
        &v,
        &obj(vec![
            ("userId", T::Int),
            ("userUid", T::Str),
            ("email", T::Str),
            ("displayName", T::OptStr),
            ("isAdmin", T::Bool),
            ("tokenId", T::OptInt),
            ("authMethod", T::Str),
            ("actorKind", T::Str),
            ("agent", T::OptStr),
        ]),
    );
    assert_eq!(v["email"], json!(u.email));
    assert_eq!(v["userUid"], json!(u.uid));
    assert_eq!(v["authMethod"], json!("bearer"));
    assert!(v["tokenId"].is_null(), "tokenId is only set for PAT authentication");
}

#[test]
fn self_with_pat_reports_the_token_id() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    let v = req("GET", "/api/auth/self").auth(&basic(&u, &pat)).send().ok();
    assert_eq!(v["tokenId"], json!(pat.id));
    assert_eq!(v["email"], json!(u.email));
    assert_eq!(v["authMethod"], json!("pat"));
}

#[test]
fn pat_creation_requires_sso() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    let r = req("POST", "/api/auth/tokens").auth(&basic(&u, &pat)).json(&json!({"tokenName": "second"})).send();
    expect_error(r, 403, "sso_required");
}

#[test]
fn garbage_and_tampered_bearer_tokens_are_401() {
    let u = new_user();
    // flip a character in the middle of the signature (the last char of a base64url signature
    // carries padding bits, so changing it may not change the decoded bytes)
    let sig_start = u.access.rfind('.').unwrap() + 1;
    let mid = sig_start + (u.access.len() - sig_start) / 2;
    let mut tampered = u.access.clone().into_bytes();
    tampered[mid] = if tampered[mid] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();
    for bad in ["garbage", "a.b.c", "", &tampered] {
        let r = req("GET", "/api/auth/self").bearer(bad).send();
        assert_eq!(r.status, 401, "bearer {bad:?}");
        let v = r.json();
        assert_shape(&v, &error_shape());
    }
}

#[test]
fn foreign_signed_hs256_and_unsigned_tokens_are_401() {
    let u = new_user();
    let claims = json!({"sub": u.uid, "iss": issuer(), "aud": [AUDIENCE], "email": u.email, "iat": now_secs(), "exp": now_secs() + 3600});
    let hdr = json!({"alg": "HS256"});
    let tokens = [
        forge_jwt(b"an-unrelated-secret-of-at-least-32-bytes!", &hdr, &claims),
        format!("{}.{}.", base64_url(json!({"alg": "none"}).to_string().as_bytes()), base64_url(claims.to_string().as_bytes())),
    ];
    for t in tokens.iter() {
        assert_unauthorized(req("GET", "/api/auth/self").bearer(t).send());
    }
}

#[test]
fn me_access_follows_the_shared_access_contract() {
    let repo = new_repo();
    let v = req("GET", "/api/me/access")
        .auth(&repo.owner.jwt())
        .query("resource", &format!("repo:{}", repo.key))
        .send()
        .ok();
    assert_shape(
        &v,
        &obj(vec![
            ("user_id", T::Str),
            ("roles", T::Any),
            ("operations", T::Any),
            ("sources", T::Any),
            ("resource", T::Str),
            ("version", T::Int),
        ]),
    );
    assert_eq!(v["user_id"], json!(repo.owner.uid));
    assert_eq!(v["roles"], json!(["owner"]));
    assert!(v["operations"].as_array().unwrap().contains(&json!("repo.push")));
}

fn base64_url(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

#[test]
fn bad_basic_credentials_are_401() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    // only a PAT is accepted over Basic
    assert_eq!(req("GET", "/api/auth/self").basic(&u.email, "Secret-pass-1").send().status, 401);
    assert_eq!(req("GET", "/api/auth/self").basic(&u.email, "fr_not-a-real-token").send().status, 401);
    assert_eq!(req("GET", "/api/auth/self").basic("nobody@contract.test", &pat.raw).send().status, 401);
    let other = new_user();
    assert_eq!(req("GET", "/api/auth/self").basic(&other.email, &pat.raw).send().status, 401, "PAT of another user");
    let r = req("GET", "/api/auth/self").basic(&u.email, "fr_nope").send();
    let v = r.json();
    assert_shape(&v, &error_shape());
}

// ------------------------------------------------------------------ personal access tokens

#[test]
fn create_token_shape_and_format() {
    let u = new_user();
    let v = req("POST", "/api/auth/tokens").auth(&u.jwt()).json(&json!({"tokenName": "laptop"})).send().ok();
    assert_shape(&v, &token_response_shape());
    let raw = v["rawToken"].as_str().unwrap();
    assert!(raw.starts_with("fr_"), "{raw}");
    assert_eq!(raw.len(), 3 + 43, "fr_ + 43 URL-safe base64 chars (32 random bytes)");
    assert_eq!(v["tokenPrefix"], json!(&raw[..10]));
    assert_eq!(v["tokenName"], json!("laptop"));
    assert_eq!(v["revoked"], json!(false));
    assert!(v["expiresAt"].is_null());
    assert!(v["lastUsedAt"].is_null());
}

#[test]
fn create_token_with_expiry_sets_expires_at() {
    let u = new_user();
    let v = req("POST", "/api/auth/tokens").auth(&u.jwt()).json(&json!({"tokenName": "short-lived", "expiresInDays": 5})).send().ok();
    assert_shape(&v, &token_response_shape());
    assert!(v["expiresAt"].as_str().is_some_and(is_api_dt), "{v}");
}

#[test]
fn create_token_requires_a_name() {
    let u = new_user();
    let r = req("POST", "/api/auth/tokens").auth(&u.jwt()).json(&json!({})).send();
    expect_error(r, 400, "invalid_request");
    let r = req("POST", "/api/auth/tokens").auth(&u.jwt()).json(&json!({"tokenName": "   "})).send();
    expect_error(r, 400, "invalid_request");
}

#[test]
fn list_tokens_newest_first_without_raw_token() {
    let u = new_user();
    let a = new_pat(&u, "first");
    let b = new_pat(&u, "second");
    let v = req("GET", "/api/auth/tokens").auth(&u.jwt()).send().ok();
    assert_shape(&v, &arr(token_summary_shape()));
    let ids: Vec<i64> = v.as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![b.id, a.id], "newest first");
    // other users do not see them
    let other = new_user();
    let theirs = req("GET", "/api/auth/tokens").auth(&other.jwt()).send().ok();
    assert_eq!(theirs, json!([]));
}

#[test]
fn pat_authenticates_and_updates_last_used() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    let before = req("GET", "/api/auth/tokens").auth(&u.jwt()).send().ok();
    assert!(before[0]["lastUsedAt"].is_null());
    req("GET", "/api/auth/self").auth(&basic(&u, &pat)).send().expect(200);
    let after = req("GET", "/api/auth/tokens").auth(&u.jwt()).send().ok();
    assert!(after[0]["lastUsedAt"].as_str().is_some_and(is_api_dt), "{after}");
}

#[test]
fn revoked_pat_stops_working_and_is_flagged() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    req("GET", "/api/auth/self").auth(&basic(&u, &pat)).send().expect(200);
    req("DELETE", &format!("/api/auth/tokens/{}", pat.id)).auth(&u.jwt()).send().expect(204);
    assert_eq!(req("GET", "/api/auth/self").auth(&basic(&u, &pat)).send().status, 401);
    let list = req("GET", "/api/auth/tokens").auth(&u.jwt()).send().ok();
    assert_eq!(list[0]["revoked"], json!(true));
    // revoking again is a no-op
    req("DELETE", &format!("/api/auth/tokens/{}", pat.id)).auth(&u.jwt()).send().expect(204);
}

#[test]
fn cannot_revoke_someone_elses_token_or_an_unknown_one() {
    let a = new_user();
    let b = new_user();
    let pat = new_pat(&a, "cli");
    let r = req("DELETE", &format!("/api/auth/tokens/{}", pat.id)).auth(&b.jwt()).send();
    let v = expect_error(r, 400, "invalid_request");
    assert_eq!(v["message"], json!("Token not found"));
    let r = req("DELETE", "/api/auth/tokens/987654321").auth(&b.jwt()).send();
    expect_error(r, 400, "invalid_request");
    // still works for its owner
    req("GET", "/api/auth/self").auth(&basic(&a, &pat)).send().expect(200);
}

// ------------------------------------------------------------------ token permissions

#[test]
fn token_permissions_crud() {
    let repo = new_repo();
    let u = &repo.owner;
    let pat = new_pat(u, "scoped");
    let url = format!("/api/auth/tokens/{}/permissions", pat.id);

    assert_eq!(req("GET", &url).auth(&u.jwt()).send().ok(), json!([]));

    let body = perms_with(false, &[("canRead", true), ("canPull", true)]);
    let put = req("PUT", &format!("{url}/{}", repo.key)).auth(&u.jwt()).json(&body).send().ok();
    assert_shape(&put, &token_perm_shape());
    assert_eq!(put["repoKey"], json!(repo.key));
    assert_eq!(put["canRead"], json!(true));
    assert_eq!(put["canPush"], json!(false));

    let list = req("GET", &url).auth(&u.jwt()).send().ok();
    assert_shape(&list, &arr(token_perm_shape()));
    assert_eq!(list.as_array().unwrap().len(), 1);

    // upsert replaces
    let body2 = perms_with(false, &[("canRead", true), ("canPush", true)]);
    let put2 = req("PUT", &format!("{url}/{}", repo.key)).auth(&u.jwt()).json(&body2).send().ok();
    assert_eq!(put2["canPull"], json!(false));
    assert_eq!(put2["canPush"], json!(true));
    assert_eq!(req("GET", &url).auth(&u.jwt()).send().ok().as_array().unwrap().len(), 1);

    req("DELETE", &format!("{url}/{}", repo.key)).auth(&u.jwt()).send().expect(204);
    assert_eq!(req("GET", &url).auth(&u.jwt()).send().ok(), json!([]));
    // idempotent
    req("DELETE", &format!("{url}/{}", repo.key)).auth(&u.jwt()).send().expect(204);
}

#[test]
fn token_permission_body_must_be_complete() {
    let repo = new_repo();
    let r = req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", repo.pat.id, repo.key))
        .auth(&repo.owner.jwt())
        .json(&json!({"canRead": true}))
        .send();
    let v = expect_error(r, 400, "invalid_request");
    assert!(v["message"].as_str().unwrap().contains("must not be null"), "{v}");
}

#[test]
fn token_permissions_cannot_exceed_the_users_own() {
    let repo = new_repo();
    let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
    let pat = new_pat(&reader, "scoped");
    let r = req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key))
        .auth(&reader.jwt())
        .json(&perms_with(false, &[("canRead", true), ("canPush", true)]))
        .send();
    let v = expect_error(r, 400, "invalid_request");
    assert!(v["message"].as_str().unwrap().contains("canPush"), "{v}");
    // a subset is fine
    req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key))
        .auth(&reader.jwt())
        .json(&perms_with(false, &[("canRead", true)]))
        .send()
        .expect(200);
}

#[test]
fn token_permissions_of_foreign_token_or_unknown_repo() {
    let repo = new_repo();
    let other = new_user();
    let r = req("GET", &format!("/api/auth/tokens/{}/permissions", repo.pat.id)).auth(&other.jwt()).send();
    expect_error(r, 400, "invalid_request");
    let r = req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", repo.pat.id, repo.key)).auth(&other.jwt()).json(&perms(false)).send();
    expect_error(r, 400, "invalid_request");
    let r = req("PUT", &format!("/api/auth/tokens/{}/permissions/does-not-exist-{}", repo.pat.id, uniq()))
        .auth(&repo.owner.jwt())
        .json(&perms(false))
        .send();
    expect_error(r, 404, "repository_not_found");
}

#[test]
fn pat_of_a_non_owner_needs_explicit_token_permissions() {
    let repo = new_repo();
    let guest = new_user();
    grant(&repo, &guest, perms(true));
    let pat = new_pat(&guest, "cli");
    let auth = basic(&guest, &pat);

    // 403 for a token without permission (the same user with a JWT would be allowed)
    expect_error(req("GET", &repo.api("/info")).auth(&auth).send(), 403, "permission_denied");
    req("GET", &repo.api("/info")).auth(&guest.jwt()).send().expect(200);

    // grant the token read-only
    req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key))
        .auth(&guest.jwt())
        .json(&perms_with(false, &[("canRead", true)]))
        .send()
        .expect(200);
    req("GET", &repo.api("/info")).auth(&auth).send().expect(200);
    // token scope wins over the user's own full permissions
    expect_error(req("POST", &repo.api("/branches")).auth(&auth).json(&json!({"branchName": "x"})).send(), 403, "permission_denied");
    let eff = req("GET", &repo.api("/permissions/effective")).auth(&auth).send().ok();
    assert_eq!(eff["source"], json!("TOKEN_OVERRIDE"));
    assert_eq!(eff["tokenId"], json!(pat.id));

    // removing the override falls back to "token permissions required" for non-owners
    req("DELETE", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key)).auth(&guest.jwt()).send().expect(204);
    expect_error(req("GET", &repo.api("/info")).auth(&auth).send(), 403, "permission_denied");
}

#[test]
fn owner_pat_without_override_has_full_rights() {
    let repo = new_repo();
    let eff = req("GET", &repo.api("/permissions/effective")).auth(&repo.auth()).send().ok();
    assert_eq!(eff["source"], json!("OWNER"));
    assert_eq!(eff["tokenId"], json!(repo.pat.id));
    // an override narrows even the owner's PAT
    req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", repo.pat.id, repo.key))
        .auth(&repo.owner.jwt())
        .json(&perms_with(false, &[("canRead", true)]))
        .send()
        .expect(200);
    let eff = req("GET", &repo.api("/permissions/effective")).auth(&repo.auth()).send().ok();
    assert_eq!(eff["source"], json!("TOKEN_OVERRIDE"));
    assert_eq!(eff["permissions"]["canPush"], json!(false));
}
