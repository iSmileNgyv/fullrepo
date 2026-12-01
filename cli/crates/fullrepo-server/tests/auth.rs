mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn register_returns_tokens_and_identity() {
    run(|http| {
        let email = format!("reg-{}@contract.test", uniq());
        let v = http.register_with(&email, "abcdef", Some("Reg User")).ok();
        assert_shape(&v, &login_response_shape());
        assert_eq!(v["email"], json!(email));
        assert!(
            is_uuid(v["userUid"].as_str().unwrap()),
            "userUid is a UUID: {v}"
        );
        // the refresh token is an opaque URL-safe string of ~43 chars
        let rt = v["refreshToken"].as_str().unwrap();
        assert!(
            (40..=50).contains(&rt.len()),
            "refresh token length {}",
            rt.len()
        );
        assert!(rt
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    })
    .await;
}

fn login_response_shape() -> T {
    obj(vec![
        ("accessToken", T::Str),
        ("refreshToken", T::Str),
        ("email", T::Str),
        ("userUid", T::Str),
    ])
}

#[tokio::test]
async fn refresh_rotates_the_refresh_token() {
    run(|http| {
        let u = http.new_user();
        let r = http
            .req("POST", "/api/auth/refresh")
            .fresh_ip()
            .json(&json!({"refreshToken": u.refresh}))
            .send();
        let v = r.ok();
        assert_shape(&v, &login_response_shape());
        assert_eq!(v["userUid"], json!(u.uid));
        assert_ne!(v["refreshToken"], json!(u.refresh));
        http.req("GET", "/api/auth/self")
            .bearer(v["accessToken"].as_str().unwrap())
            .send()
            .expect(200);

        // the old token is single-use
        let again = http
            .req("POST", "/api/auth/refresh")
            .fresh_ip()
            .json(&json!({"refreshToken": u.refresh}))
            .send();
        expect_v1_error(again, 401, "INVALID_CREDENTIALS");
        // the new one works
        http.req("POST", "/api/auth/refresh")
            .fresh_ip()
            .json(&json!({"refreshToken": v["refreshToken"]}))
            .send()
            .expect(200);
    })
    .await;
}

#[tokio::test]
async fn self_with_pat_reports_the_token_id() {
    run(|http| {
        let u = http.new_user();
        let pat = http.new_pat(&u, "cli");
        let v = http
            .req("GET", "/api/auth/self")
            .auth(&basic(&u, &pat))
            .send()
            .ok();
        assert_eq!(v["tokenId"], json!(pat.id));
        assert_eq!(v["email"], json!(u.email));
    })
    .await;
}

#[tokio::test]
async fn application_context_loads_and_serves_requests() {
    run(|http| {
        let response = http.req("GET", "/api/auth/self").send();
        expect_v1_error(response, 401, "UNAUTHORIZED");
    })
    .await;
}
