//! Cross-cutting HTTP behaviour: security headers, rate limiting, CORS, request sanitisation.
mod common;
use common::*;
use serde_json::json;

fn assert_security_headers(r: &Resp) {
    let h = |n: &str| r.header(n).unwrap_or_else(|| panic!("missing header {n}; have {:?}", r.headers));
    assert_eq!(h("x-content-type-options"), "nosniff");
    assert_eq!(h("x-frame-options"), "DENY");
    assert!(h("content-security-policy").starts_with("default-src 'self'"), "{}", h("content-security-policy"));
    assert!(h("content-security-policy").contains("frame-ancestors 'none'"));
    assert_eq!(h("referrer-policy"), "strict-origin-when-cross-origin");
    assert!(h("permissions-policy").contains("geolocation=()"));
    assert_eq!(h("cache-control"), "no-store, no-cache, must-revalidate, private");
    assert_eq!(h("pragma"), "no-cache");
}

// ------------------------------------------------------------------ headers

#[test]
fn security_headers_on_every_kind_of_response() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    // 200 JSON
    assert_security_headers(&repo.get("/info").send());
    // 401 from the security chain
    assert_security_headers(&req("GET", &repo.api("/info")).send());
    // 403 / 404 from controllers
    let stranger = new_user();
    assert_security_headers(&req("GET", &repo.api("/info")).auth(&stranger.jwt()).send());
    assert_security_headers(&repo.get("/commits/nothing-here").send());
    // binary bodies
    assert_security_headers(&repo.get("/content/a.txt").send());
    assert_security_headers(&repo.sync_post("/objects/download", &json!({"hashes": [sha256_hex(b"a")]})).send());
    // public endpoints
    assert_security_headers(&req("GET", "/api/auth/config").send());
}

#[test]
fn json_error_bodies_are_application_json() {
    let repo = new_repo();
    for r in [
        req("GET", &repo.api("/info")).send(),
        repo.get("/commits/nothing-here").send(),
        req("GET", "/api/auth/self").send(),
        repo.sync_post("/objects/missing", &json!({})).send(),
    ] {
        assert!(r.header("content-type").unwrap_or("").starts_with("application/json"), "{:?}", r.header("content-type"));
    }
}

// ------------------------------------------------------------------ rate limits (per client IP)
//
// The browser login endpoints (`/auth/login`, `/auth/callback`) allow 30 requests per minute per
// client IP; an exhausted bucket is answered 429 in the API error shape.

fn assert_rate_limited(r: Resp) {
    assert_eq!(r.status, 429, "{}", r.text());
    assert!(r.header("content-type").unwrap_or("").starts_with("application/json"));
    let v = r.json();
    assert_shape(&v, &error_shape());
    assert_eq!(v["error"], json!("rate_limit_exceeded"));
    assert_eq!(v["message"], json!("Too many requests. Please try again later."));
}

fn start_login(header: (&str, &str)) -> Resp {
    req("GET", "/auth/login").header(header.0, header.1).send()
}

#[test]
fn web_login_is_throttled_per_ip_per_minute() {
    let ip = fake_ip();
    for _ in 0..30 {
        start_login(("X-Forwarded-For", &ip)).expect(302);
    }
    assert_rate_limited(start_login(("X-Forwarded-For", &ip)));
    // another address has its own budget
    start_login(("X-Forwarded-For", &fake_ip())).expect(302);
}

#[test]
fn client_ip_is_the_first_x_forwarded_for_entry_then_x_real_ip() {
    let first = fake_ip();
    for i in 0..30 {
        start_login(("X-Forwarded-For", &format!("{first}, 10.0.0.{}", i + 1))).expect(302);
    }
    // the chain differs, the first entry does not: same bucket
    assert_eq!(start_login(("X-Forwarded-For", &format!("{first}, 10.9.9.9"))).status, 429);
    // a different first entry is a different client
    start_login(("X-Forwarded-For", &format!("{}, {first}", fake_ip()))).expect(302);

    // without X-Forwarded-For, X-Real-IP is used
    let real = fake_ip();
    for _ in 0..30 {
        start_login(("X-Real-IP", &real)).expect(302);
    }
    assert_eq!(start_login(("X-Real-IP", &real)).status, 429);
}

#[test]
fn api_endpoints_are_not_rate_limited() {
    let repo = new_repo();
    for _ in 0..30 {
        repo.get("/info").send().expect(200);
        req("GET", "/api/auth/self").auth(&repo.owner.jwt()).send().expect(200);
    }
}

// ------------------------------------------------------------------ CORS

#[test]
fn cors_preflight_for_an_allowed_origin() {
    let r = req("OPTIONS", "/api/repositories")
        .header("Origin", "http://localhost:3000")
        .header("Access-Control-Request-Method", "POST")
        .header("Access-Control-Request-Headers", "authorization,content-type")
        .send();
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.header("access-control-allow-origin"), Some("http://localhost:3000"));
    assert_eq!(r.header("access-control-allow-credentials"), Some("true"));
    let methods = r.header("access-control-allow-methods").unwrap();
    for m in ["GET", "POST", "PUT", "DELETE", "OPTIONS"] {
        assert!(methods.contains(m), "{methods}");
    }
    assert_eq!(r.header("access-control-max-age"), Some("3600"));
}

#[test]
fn cors_preflight_for_an_unknown_origin_is_rejected() {
    let r =
        req("OPTIONS", "/api/repositories").header("Origin", "http://evil.example").header("Access-Control-Request-Method", "POST").send();
    assert_eq!(r.status, 403);
    assert!(r.header("access-control-allow-origin").is_none());
}

#[test]
fn cors_headers_on_actual_requests_from_an_allowed_origin() {
    let u = new_user();
    let r = req("GET", "/api/auth/self").bearer(&u.access).header("Origin", "http://localhost:3000").send().expect(200);
    assert_eq!(r.header("access-control-allow-origin"), Some("http://localhost:3000"));
    assert_eq!(r.header("access-control-allow-credentials"), Some("true"));
    assert_eq!(r.header("access-control-expose-headers"), Some("Authorization, Content-Type, X-Total-Count"));
}

// ------------------------------------------------------------------ query strings

#[test]
fn query_strings_with_special_characters_are_accepted() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a"), ("dir/my file.txt", b"b")]);
    repo.get(&format!("/history/{}", "dir/my file.txt")).send().expect(200);
    repo.get("/commits").query("branch", "main").query("limit", "5").send().expect(200);
    repo.get("/tree").query("ref", "main").query("path", "dir").send().expect(200);
    // values that look like SQL or shell syntax are ordinary data
    repo.post("/branches", &json!({"branchName": "fix--typo"})).send().expect(201);
    repo.get("/commits").query("branch", "fix--typo").send().expect(200);
    repo.get("/tree").query("path", "a' or 1=1 --").send().expect(200);
}
