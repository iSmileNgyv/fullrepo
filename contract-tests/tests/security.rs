//! Cross-cutting HTTP behaviour: security headers, rate limiting, CORS, request sanitisation.
mod common;
use common::*;
use serde_json::json;

fn assert_security_headers(r: &Resp) {
    let h = |n: &str| r.header(n).unwrap_or_else(|| panic!("missing header {n}; have {:?}", r.headers));
    assert_eq!(h("x-content-type-options"), "nosniff");
    assert_eq!(h("x-frame-options"), "DENY");
    assert_eq!(h("x-xss-protection"), "1; mode=block");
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
    assert_security_headers(&repo.v2post("/objects/download", &json!({"hashes": [sha256_hex(b"a")]})).send());
    // public endpoints
    assert_security_headers(&login("nobody@contract.test", "x"));
}

#[test]
fn json_error_bodies_are_application_json() {
    let repo = new_repo();
    for r in [
        req("GET", &repo.api("/info")).send(),
        repo.get("/commits/nothing-here").send(),
        login("nobody@contract.test", "x"),
        repo.v2post("/objects/missing", &json!({})).send(),
    ] {
        assert!(r.header("content-type").unwrap_or("").starts_with("application/json"), "{:?}", r.header("content-type"));
    }
}

// ------------------------------------------------------------------ rate limits (per client IP)
//
// An exhausted bucket is answered 429 RATE_LIMIT_EXCEEDED in the v1 error shape (exact tests below).
// The looser helper tests only pin down that the request is refused and has no effect.

fn limited(ip: &str, path: &str, body: serde_json::Value) -> Resp {
    req("POST", path).header("X-Forwarded-For", ip).json(&body).send()
}

fn refused(r: &Resp) -> bool {
    r.status == 429 || r.status == 401
}

fn assert_rate_limited(r: Resp, path: &str) {
    assert_eq!(r.status, 429, "{}", r.text());
    assert!(r.header("content-type").unwrap_or("").starts_with("application/json"));
    let v = r.json();
    assert_shape(&v, &v1_error_shape());
    assert_eq!(v["errorCode"], json!("RATE_LIMIT_EXCEEDED"));
    assert_eq!(v["message"], json!("Too many requests. Please try again later."));
    assert_eq!(v["success"], json!(false));
    assert_eq!(v["path"], json!(path));
}

#[test]
fn login_is_throttled_after_five_attempts_per_ip_per_minute() {
    let u = new_user();
    let ip = fake_ip();
    for i in 0..5 {
        let r = limited(&ip, "/api/auth/login", json!({"email": u.email, "password": "wrong"}));
        assert_eq!(r.status, 401, "attempt {i}: {}", r.text());
    }
    // even the right password is refused now
    let r = limited(&ip, "/api/auth/login", json!({"email": u.email, "password": u.password}));
    assert!(refused(&r), "{} {}", r.status, r.text());
    // another address has its own budget; the refresh bucket is separate from the login bucket
    limited(&fake_ip(), "/api/auth/login", json!({"email": u.email, "password": u.password})).expect(200);
    assert_eq!(limited(&ip, "/api/auth/refresh", json!({"refreshToken": "nope"})).status, 401);
    // successful logins use up the budget as well
    let ip2 = fake_ip();
    for _ in 0..5 {
        limited(&ip2, "/api/auth/login", json!({"email": u.email, "password": u.password})).expect(200);
    }
    let r = limited(&ip2, "/api/auth/login", json!({"email": u.email, "password": u.password}));
    assert!(refused(&r));
}

#[test]
fn register_is_throttled_after_three_accounts_per_ip_per_hour() {
    let ip = fake_ip();
    for _ in 0..3 {
        let body = json!({"email": format!("rl-{}@contract.test", uniq()), "password": "abcdef"});
        limited(&ip, "/api/auth/register", body).expect(200);
    }
    let email = format!("rl-{}@contract.test", uniq());
    let body = json!({"email": email, "password": "abcdef"});
    let r = limited(&ip, "/api/auth/register", body.clone());
    assert!(refused(&r), "{} {}", r.status, r.text());
    // the refused attempt created no account: another address can register the same email
    limited(&fake_ip(), "/api/auth/register", body).expect(200);
}

#[test]
fn refresh_is_throttled_after_ten_attempts_per_ip_per_minute() {
    let u = new_user();
    let ip = fake_ip();
    for i in 0..10 {
        let r = limited(&ip, "/api/auth/refresh", json!({"refreshToken": format!("nope-{i}")}));
        assert_eq!(r.status, 401);
    }
    let r = limited(&ip, "/api/auth/refresh", json!({"refreshToken": u.refresh}));
    assert!(refused(&r), "{} {}", r.status, r.text());
    // the refused call did not consume the token
    limited(&fake_ip(), "/api/auth/refresh", json!({"refreshToken": u.refresh})).expect(200);
}

#[test]
fn client_ip_is_the_first_x_forwarded_for_entry_then_x_real_ip() {
    let u = new_user();
    let bad = json!({"email": u.email, "password": "wrong"});
    let good = json!({"email": u.email, "password": u.password});
    let first = fake_ip();
    for i in 0..5 {
        let hop = format!("{first}, 10.0.0.{}", i + 1);
        assert_eq!(limited(&hop, "/api/auth/login", bad.clone()).status, 401);
    }
    // the chain differs, the first entry does not: same bucket
    assert!(refused(&limited(&format!("{first}, 10.9.9.9"), "/api/auth/login", good.clone())));
    // a different first entry is a different client
    limited(&format!("{}, {first}", fake_ip()), "/api/auth/login", good.clone()).expect(200);

    // without X-Forwarded-For, X-Real-IP is used
    let real = fake_ip();
    for _ in 0..5 {
        let r = req("POST", "/api/auth/login").header("X-Real-IP", &real).json(&bad).send();
        assert_eq!(r.status, 401);
    }
    let r = req("POST", "/api/auth/login").header("X-Real-IP", &real).json(&good).send();
    assert!(refused(&r));
}

#[test]
fn login_limit_answers_429_with_the_v1_error_shape() {
    let ip = fake_ip();
    let body = json!({"email": "nobody@contract.test", "password": "x"});
    for _ in 0..5 {
        assert_eq!(limited(&ip, "/api/auth/login", body.clone()).status, 401);
    }
    assert_rate_limited(limited(&ip, "/api/auth/login", body), "/api/auth/login");
}

#[test]
fn register_limit_answers_429_with_the_v1_error_shape() {
    let ip = fake_ip();
    for _ in 0..3 {
        limited(&ip, "/api/auth/register", json!({"email": format!("rl-{}@contract.test", uniq()), "password": "abcdef"})).expect(200);
    }
    let body = json!({"email": format!("rl-{}@contract.test", uniq()), "password": "abcdef"});
    assert_rate_limited(limited(&ip, "/api/auth/register", body), "/api/auth/register");
}

#[test]
fn refresh_limit_answers_429_with_the_v1_error_shape() {
    let ip = fake_ip();
    for i in 0..10 {
        assert_eq!(limited(&ip, "/api/auth/refresh", json!({"refreshToken": format!("nope-{i}")})).status, 401);
    }
    assert_rate_limited(limited(&ip, "/api/auth/refresh", json!({"refreshToken": "nope"})), "/api/auth/refresh");
}

#[test]
fn only_the_auth_endpoints_are_rate_limited() {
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

// ------------------------------------------------------------------ request sanitisation

#[test]
fn obviously_malicious_query_strings_are_refused() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a")]);
    for (name, value) in [
        ("path", "a' or 1=1 --"),
        ("path", "x; drop table users"),
        ("branch", "<script>alert(1)</script>"),
        ("path", "../../etc/passwd"),
        ("branch", "$(whoami)"),
        ("path", "a|b"),
        ("branch", "javascript:alert(1)"),
    ] {
        let r = repo.get("/history").query(name, value).send();
        assert!(r.status == 401 || r.status == 403, "{name}={value:?} -> {} {}", r.status, r.text());
        let v = r.json();
        assert_eq!(v["success"], json!(false), "{name}={value:?}");
    }
}

#[test]
fn ordinary_query_strings_pass_the_filter() {
    let repo = new_repo();
    push1(&repo, "main", None, "c", &[("a.txt", b"a"), ("dir/my file.txt", b"b")]);
    repo.get("/history").query("path", "dir/my file.txt").send().expect(200);
    repo.get("/commits").query("branch", "main").query("limit", "5").send().expect(200);
    repo.get("/tree").query("ref", "main").query("path", "dir").send().expect(200);
}
