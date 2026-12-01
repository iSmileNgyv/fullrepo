mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn framework_level_errors_have_their_own_status() {
    run(|http| {
        let repo = http.new_repo();
        let info = repo.api("/info");
        let unsupported = http.req("PATCH", &info).auth(&repo.owner.jwt()).send();
        assert!(unsupported.header("allow").unwrap().contains("GET"));
        assert_eq!(
            expect_v1_error(unsupported, 405, "METHOD_NOT_ALLOWED")["path"],
            info
        );
        let wrong_type = http
            .req("POST", "/api/repositories")
            .auth(&repo.owner.jwt())
            .raw(b"x".to_vec(), "text/plain")
            .send();
        assert_eq!(
            expect_v1_error(wrong_type, 415, "UNSUPPORTED_MEDIA_TYPE")["path"],
            "/api/repositories"
        );
        let unknown = http
            .req("GET", "/api/definitely/not/a/route")
            .auth(&repo.owner.jwt())
            .send();
        assert_eq!(
            expect_v1_error(unknown, 404, "NOT_FOUND")["path"],
            "/api/definitely/not/a/route"
        );
    })
    .await;
}

#[tokio::test]
async fn malformed_json_is_400_in_v1() {
    run(|http| {
        let repo = http.new_repo();
        let r = http
            .req("POST", "/api/auth/register")
            .fresh_ip()
            .raw(b"{nope".to_vec(), "application/json")
            .send();
        expect_v1_error(r, 400, "INVALID_ARGUMENT");
        let r = http
            .req("POST", &repo.api("/push"))
            .auth(&repo.auth())
            .raw(b"{nope".to_vec(), "application/json")
            .send();
        expect_v1_error(r, 400, "INVALID_ARGUMENT");
        let r = http
            .req("POST", &repo.api("/push"))
            .auth(&repo.auth())
            .send();
        expect_v1_error(r, 400, "INVALID_ARGUMENT");
        for body in [json!({}), json!({"refreshToken":null})] {
            let response = http
                .req("POST", "/api/auth/refresh")
                .fresh_ip()
                .json(&body)
                .send();
            expect_v1_error(response, 400, "VALIDATION_ERROR");
        }
        let invalid_nested = repo
            .post(
                "/push",
                &json!({"branch":"main","newCommit":{"id":"sample","files":false}}),
            )
            .send();
        expect_v1_error(invalid_nested, 400, "INVALID_ARGUMENT");
        for body in [json!({}), json!({"hashes":null})] {
            expect_v1_error(
                repo.post("/objects/batch", &body).send(),
                400,
                "VALIDATION_ERROR",
            );
        }
    })
    .await;
}

#[tokio::test]
async fn basic_auth_failure_reports_the_request_path() {
    run(|http| {
        let u = http.new_user();
        let r = http
            .req("GET", "/api/auth/self")
            .basic(&u.email, "fr_wrong")
            .send();
        assert_eq!(r.status, 401);
        assert_eq!(r.json()["path"], json!("/api/auth/self"));
    })
    .await;
}

macro_rules! repo_paths {
    ($($name:ident: $path:literal => $valid:literal),+ $(,)?) => {
        $(
            #[test]
            fn $name() {
                assert_eq!(fullrepo_core::paths::validate_repo_path($path).is_ok(), $valid, "{:?}", $path);
            }
        )+
    };
}

// RepoPathValidatorTest parameter cases exercise the shared validator used on v1 and v2.
repo_paths! {
    accepts_simple_file: "a.txt" => true,
    accepts_java_source: "src/main/App.java" => true,
    accepts_hidden_file: "dir/.hidden" => true,
    accepts_ignore_file: ".fullrepoignore" => true,
    accepts_double_dot_in_filename: "a/b/c..d" => true,
    accepts_vcs_extension: "x.vcs" => true,
    accepts_unicode_file: "ünicode/ə.txt" => true,
    rejects_empty: "" => false,
    rejects_absolute: "/etc/passwd" => false,
    rejects_parent_prefix: "../x" => false,
    rejects_parent_segment: "a/../b" => false,
    rejects_parent_suffix: "a/.." => false,
    rejects_dot_prefix: "./a" => false,
    rejects_dot_segment: "a/./b" => false,
    rejects_empty_segment: "a//b" => false,
    rejects_trailing_slash: "a/" => false,
    rejects_vcs_metadata: ".fullrepo/HEAD" => false,
    rejects_nested_uppercase_vcs_metadata: "a/.VCS/x" => false,
    rejects_git_metadata: ".git/config" => false,
    rejects_nested_mixed_case_git_metadata: "x/.Git" => false,
    rejects_backslash: "a\\b" => false,
    rejects_windows_absolute: "C:/x" => false,
    rejects_windows_relative: "c:x" => false,
    rejects_nul: "a\0b" => false,
}

#[tokio::test]
async fn sanitizer_block_is_403_security_violation() {
    run(|http| {
        let repo = http.new_repo();
        let blocked = repo.get("/history").query("path", "a' or 1=1 --").send();
        assert_eq!(
            expect_v1_error(blocked, 403, "SECURITY_VIOLATION")["path"],
            repo.api("/history")
        );
    })
    .await;
}

#[tokio::test]
async fn exhausted_auth_rate_limits_are_429() {
    run(|http| {
        for (path, limit, expected) in [("/api/auth/login",5,401),("/api/auth/register",3,200),("/api/auth/refresh",10,401)] {
            let ip = fake_ip();
            let request = |i| {
                let input = match path {
                    "/api/auth/login" => json!({"email":"nobody@example.test","password":"wrong-password"}),
                    "/api/auth/register" => json!({"email":format!("limited-{i}@example.test"),"password":"limited-password"}),
                    _ => json!({"refreshToken":format!("missing-{i}")}),
                };
                http.req("POST",path).header("X-Forwarded-For",&ip).json(&input).send()
            };
            for i in 0..limit {
                request(i).expect(expected);
            }
            assert_eq!(expect_v1_error(request(limit),429,"RATE_LIMIT_EXCEEDED")["path"],path);
        }
    }).await;
}
