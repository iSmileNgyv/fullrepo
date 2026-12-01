//! Authentication: register / login / refresh / self, JWT validation, PAT CRUD and token permissions.
mod common;
use common::*;
use serde_json::json;

fn login_response_shape() -> T {
    obj(vec![("accessToken", T::Str), ("refreshToken", T::Str), ("email", T::Str), ("userUid", T::Str)])
}

fn token_response_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("tokenName", T::Str),
        ("rawToken", T::Str),
        ("tokenPrefix", T::Str),
        ("expiresAt", T::OptLocalDt),
        ("createdAt", T::LocalDt),
        ("lastUsedAt", T::OptLocalDt),
        ("revoked", T::Bool),
    ])
}

fn token_summary_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("tokenName", T::Str),
        ("tokenPrefix", T::Str),
        ("expiresAt", T::OptLocalDt),
        ("createdAt", T::LocalDt),
        ("lastUsedAt", T::OptLocalDt),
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

// ------------------------------------------------------------------ register

#[test]
fn register_returns_tokens_and_identity() {
    let email = format!("reg-{}@contract.test", uniq());
    let v = register_with(&email, "abcdef", Some("Reg User")).ok();
    assert_shape(&v, &login_response_shape());
    assert_eq!(v["email"], json!(email));
    assert!(is_uuid(v["userUid"].as_str().unwrap()), "userUid is a UUID: {v}");
    // the refresh token is an opaque URL-safe string of ~43 chars
    let rt = v["refreshToken"].as_str().unwrap();
    assert!((40..=50).contains(&rt.len()), "refresh token length {}", rt.len());
    assert!(rt.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
}

#[test]
fn access_token_is_a_jwt_with_documented_claims() {
    let u = new_user();
    assert_eq!(u.access.split('.').count(), 3, "JWT has three parts");
    let claims = jwt_claims(&u.access);
    assert_eq!(claims["sub"], json!(u.email));
    assert_eq!(claims["userUid"], json!(u.uid));
    assert!(claims["userId"].is_i64() || claims["userId"].is_u64());
    let iat = claims["iat"].as_i64().unwrap();
    let exp = claims["exp"].as_i64().unwrap();
    assert_eq!(exp - iat, 900, "access token lives 15 minutes");
    assert!((iat - now_secs()).abs() < 120, "iat is about now");
}

#[test]
fn register_without_display_name_is_allowed() {
    let email = format!("nodn-{}@contract.test", uniq());
    register_with(&email, "abcdef", None).expect(200);
}

#[test]
fn register_duplicate_email_is_rejected_as_invalid_credentials() {
    let u = new_user();
    let r = register_with(&u.email, "another-pass", None);
    let v = expect_v1_error(r, 401, "INVALID_CREDENTIALS");
    assert_eq!(v["message"], json!("Invalid email or password"));
}

#[test]
fn emails_are_case_sensitive() {
    let u = new_user();
    let upper = u.email.to_uppercase();
    let other = register_with(&upper, "abcdef", None).ok();
    assert_ne!(other["userUid"], json!(u.uid), "an upper-case spelling is a different account");
    assert_eq!(other["email"], json!(upper));
    login(&upper, "abcdef").expect(200);
}

#[test]
fn register_validation_errors_are_400_validation_error() {
    for (label, body) in [
        ("bad email", json!({"email": "not-an-email", "password": "abcdef"})),
        ("short password", json!({"email": format!("v-{}@x.io", uniq()), "password": "abc"})),
        ("missing password", json!({"email": format!("v-{}@x.io", uniq())})),
        ("missing email", json!({"password": "abcdef"})),
        ("blank email", json!({"email": "", "password": "abcdef"})),
        ("long display name", json!({"email": format!("v-{}@x.io", uniq()), "password": "abcdef", "displayName": "n".repeat(256)})),
    ] {
        let r = req("POST", "/api/auth/register").fresh_ip().json(&body).send();
        let v = expect_v1_error(r, 400, "VALIDATION_ERROR");
        assert!(v["message"].as_str().unwrap().starts_with("Validation failed: "), "{label}: {v}");
    }
}

#[test]
fn register_validation_message_names_the_field() {
    let r = req("POST", "/api/auth/register").fresh_ip().json(&json!({"email": "x@y.io", "password": "abc"})).send();
    let v = expect_v1_error(r, 400, "VALIDATION_ERROR");
    assert!(v["message"].as_str().unwrap().contains("password: Password must be between 6 and 255 characters"));
}

// ------------------------------------------------------------------ login

#[test]
fn login_returns_fresh_tokens_for_the_same_user() {
    let u = new_user();
    let v = login(&u.email, &u.password).ok();
    assert_shape(&v, &login_response_shape());
    assert_eq!(v["userUid"], json!(u.uid));
    assert_eq!(v["email"], json!(u.email));
    assert_ne!(v["refreshToken"], json!(u.refresh), "each login issues its own refresh token");
    req("GET", "/api/auth/self").bearer(v["accessToken"].as_str().unwrap()).send().expect(200);
}

#[test]
fn login_bad_credentials_are_401_with_a_generic_message() {
    let u = new_user();
    for r in [login(&u.email, "wrong-password"), login(&format!("ghost-{}@x.io", uniq()), "whatever")] {
        let v = expect_v1_error(r, 401, "INVALID_CREDENTIALS");
        assert_eq!(v["message"], json!("Invalid email or password"), "no hint which half was wrong");
    }
}

#[test]
fn login_validation_errors() {
    let r = req("POST", "/api/auth/login").fresh_ip().json(&json!({"email": "nope", "password": "x"})).send();
    expect_v1_error(r, 400, "VALIDATION_ERROR");
    let r = req("POST", "/api/auth/login").fresh_ip().json(&json!({"email": "a@b.io", "password": ""})).send();
    expect_v1_error(r, 400, "VALIDATION_ERROR");
}

// ------------------------------------------------------------------ refresh

#[test]
fn refresh_rotates_the_refresh_token() {
    let u = new_user();
    let r = req("POST", "/api/auth/refresh").fresh_ip().json(&json!({"refreshToken": u.refresh})).send();
    let v = r.ok();
    assert_shape(&v, &login_response_shape());
    assert_eq!(v["userUid"], json!(u.uid));
    assert_ne!(v["refreshToken"], json!(u.refresh));
    req("GET", "/api/auth/self").bearer(v["accessToken"].as_str().unwrap()).send().expect(200);

    // the old token is single-use
    let again = req("POST", "/api/auth/refresh").fresh_ip().json(&json!({"refreshToken": u.refresh})).send();
    expect_v1_error(again, 401, "INVALID_CREDENTIALS");
    // the new one works
    req("POST", "/api/auth/refresh").fresh_ip().json(&json!({"refreshToken": v["refreshToken"]})).send().expect(200);
}

#[test]
fn refresh_with_unknown_token_is_401() {
    let r = req("POST", "/api/auth/refresh").fresh_ip().json(&json!({"refreshToken": "definitely-not-a-token"})).send();
    expect_v1_error(r, 401, "INVALID_CREDENTIALS");
}

#[test]
fn auth_endpoints_need_no_credentials_but_everything_else_does() {
    // register/login/refresh are public (they answered above without Authorization); a sample of the rest is not.
    for (m, p) in [
        ("GET", "/api/auth/self"),
        ("GET", "/api/auth/tokens"),
        ("POST", "/api/auth/tokens"),
        ("GET", "/api/repositories"),
        ("POST", "/api/repositories"),
        ("GET", "/api/repositories/anything/info"),
        ("GET", "/api/v2/repositories/anything/refs"),
        ("GET", "/api/repositories/anything/releases"),
    ] {
        assert_unauthorized(req(m, p).send());
    }
}

// ------------------------------------------------------------------ self + JWT validation

#[test]
fn self_with_jwt() {
    let u = new_user();
    let v = req("GET", "/api/auth/self").auth(&u.jwt()).send().ok();
    assert_shape(&v, &obj(vec![("userId", T::Int), ("userUid", T::Str), ("email", T::Str), ("tokenId", T::OptInt)]));
    assert_eq!(v["email"], json!(u.email));
    assert_eq!(v["userUid"], json!(u.uid));
    assert!(v["tokenId"].is_null(), "tokenId is only set for PAT authentication");
}

#[test]
fn self_with_pat_reports_the_token_id() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    let v = req("GET", "/api/auth/self").auth(&basic(&u, &pat)).send().ok();
    assert_eq!(v["tokenId"], json!(pat.id));
    assert_eq!(v["email"], json!(u.email));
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
        assert_shape(&v, &v1_error_shape());
        assert_eq!(v["success"], json!(false));
    }
}

#[test]
fn expired_or_foreign_signed_jwts_are_401() {
    let u = new_user();
    let claims_old = json!({"sub": u.email, "userId": 1, "userUid": u.uid, "iat": now_secs() - 7200, "exp": now_secs() - 3600});
    let claims_new = json!({"sub": u.email, "userId": 1, "userUid": u.uid, "iat": now_secs(), "exp": now_secs() + 3600});
    let hdr = json!({"alg": "HS256"});
    let tokens = [
        forge_jwt(b"an-unrelated-secret-of-at-least-32-bytes!", &hdr, &claims_old),
        // right shape, wrong key
        forge_jwt(b"an-unrelated-secret-of-at-least-32-bytes!", &hdr, &claims_new),
        // alg none, unsigned
        format!("{}.{}.", base64_url(json!({"alg": "none"}).to_string().as_bytes()), base64_url(claims_new.to_string().as_bytes())),
    ];
    for t in tokens.iter() {
        assert_unauthorized(req("GET", "/api/auth/self").bearer(t).send());
    }
}

fn base64_url(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

#[test]
fn bad_basic_credentials_are_401() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    // the account password is not accepted over Basic, only a PAT
    assert_eq!(req("GET", "/api/auth/self").basic(&u.email, &u.password).send().status, 401);
    assert_eq!(req("GET", "/api/auth/self").basic(&u.email, "fr_not-a-real-token").send().status, 401);
    assert_eq!(req("GET", "/api/auth/self").basic("nobody@contract.test", &pat.raw).send().status, 401);
    let other = new_user();
    assert_eq!(req("GET", "/api/auth/self").basic(&other.email, &pat.raw).send().status, 401, "PAT of another user");
    let r = req("GET", "/api/auth/self").basic(&u.email, "fr_nope").send();
    let v = r.json();
    assert_shape(&v, &v1_error_shape());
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
    assert!(v["expiresAt"].as_str().is_some_and(is_local_dt), "{v}");
}

#[test]
fn create_token_requires_a_name() {
    let u = new_user();
    let r = req("POST", "/api/auth/tokens").auth(&u.jwt()).json(&json!({})).send();
    expect_v1_error(r, 400, "INVALID_ARGUMENT");
    let r = req("POST", "/api/auth/tokens").auth(&u.jwt()).json(&json!({"tokenName": "   "})).send();
    expect_v1_error(r, 400, "INVALID_ARGUMENT");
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
    assert!(after[0]["lastUsedAt"].as_str().is_some_and(is_local_dt), "{after}");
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
    let v = expect_v1_error(r, 400, "INVALID_ARGUMENT");
    assert_eq!(v["message"], json!("Token not found"));
    let r = req("DELETE", "/api/auth/tokens/987654321").auth(&b.jwt()).send();
    expect_v1_error(r, 400, "INVALID_ARGUMENT");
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
    let v = expect_v1_error(r, 400, "VALIDATION_ERROR");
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
    let v = expect_v1_error(r, 400, "INVALID_ARGUMENT");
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
    expect_v1_error(r, 400, "INVALID_ARGUMENT");
    let r = req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", repo.pat.id, repo.key)).auth(&other.jwt()).json(&perms(false)).send();
    expect_v1_error(r, 400, "INVALID_ARGUMENT");
    let r = req("PUT", &format!("/api/auth/tokens/{}/permissions/does-not-exist-{}", repo.pat.id, uniq()))
        .auth(&repo.owner.jwt())
        .json(&perms(false))
        .send();
    expect_v1_error(r, 404, "REPOSITORY_NOT_FOUND");
}

#[test]
fn pat_of_a_non_owner_needs_explicit_token_permissions() {
    let repo = new_repo();
    let guest = new_user();
    grant(&repo, &guest, perms(true));
    let pat = new_pat(&guest, "cli");
    let auth = basic(&guest, &pat);

    // v1: 401 TOKEN_PERMISSION_REQUIRED (the same user with a JWT would be allowed)
    expect_v1_error(req("GET", &repo.api("/info")).auth(&auth).send(), 401, "TOKEN_PERMISSION_REQUIRED");
    req("GET", &repo.api("/info")).auth(&guest.jwt()).send().expect(200);

    // grant the token read-only
    req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key))
        .auth(&guest.jwt())
        .json(&perms_with(false, &[("canRead", true)]))
        .send()
        .expect(200);
    req("GET", &repo.api("/info")).auth(&auth).send().expect(200);
    // token scope wins over the user's own full permissions
    expect_v1_error(req("POST", &repo.api("/branches")).auth(&auth).json(&json!({"branchName": "x"})).send(), 403, "PERMISSION_DENIED");
    let eff = req("GET", &repo.api("/permissions/effective")).auth(&auth).send().ok();
    assert_eq!(eff["source"], json!("TOKEN_OVERRIDE"));
    assert_eq!(eff["tokenId"], json!(pat.id));

    // removing the override falls back to "token permissions required" for non-owners
    req("DELETE", &format!("/api/auth/tokens/{}/permissions/{}", pat.id, repo.key)).auth(&guest.jwt()).send().expect(204);
    expect_v1_error(req("GET", &repo.api("/info")).auth(&auth).send(), 401, "TOKEN_PERMISSION_REQUIRED");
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
