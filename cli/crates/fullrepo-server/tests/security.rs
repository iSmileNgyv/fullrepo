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
        expect_error(unsupported, 405, "method_not_allowed");
        let wrong_type = http
            .req("POST", "/api/repositories")
            .auth(&repo.owner.jwt())
            .raw(b"x".to_vec(), "text/plain")
            .send();
        expect_error(wrong_type, 415, "unsupported_media_type");
        let unknown = http
            .req("GET", "/api/definitely/not/a/route")
            .auth(&repo.owner.jwt())
            .send();
        expect_error(unknown, 404, "not_found");
    })
    .await;
}

#[tokio::test]
async fn malformed_json_is_400() {
    run(|http| {
        let repo = http.new_repo();
        let r = http
            .req("POST", &repo.api("/branches"))
            .auth(&repo.auth())
            .raw(b"{nope".to_vec(), "application/json")
            .send();
        expect_error(r, 400, "invalid_request");
        let r = http
            .req("POST", &repo.api("/branches"))
            .auth(&repo.auth())
            .send();
        expect_error(r, 400, "invalid_request");
        let invalid_type = repo.post("/branches", &json!({"branchName": false})).send();
        expect_error(invalid_type, 400, "invalid_request");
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
        expect_error(r, 401, "unauthorized");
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

// Path cases for the shared validator.
repo_paths! {
    accepts_simple_file: "a.txt" => true,
    accepts_source_file: "src/main/App.java" => true,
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
    rejects_fullrepo_metadata: ".fullrepo/HEAD" => false,
    rejects_nested_uppercase_fullrepo_metadata: "a/.FullRepo/x" => false,
    rejects_git_metadata: ".git/config" => false,
    rejects_nested_mixed_case_git_metadata: "x/.Git" => false,
    rejects_backslash: "a\\b" => false,
    rejects_windows_absolute: "C:/x" => false,
    rejects_windows_relative: "c:x" => false,
    rejects_nul: "a\0b" => false,
}

#[tokio::test]
async fn exhausted_login_rate_limit_is_429() {
    run(|http| {
        let limit = 30;
        let ip = fake_ip();
        let request = || {
            http.req("GET", "/auth/login")
                .header("X-Forwarded-For", &ip)
                .send()
        };
        for _ in 0..limit {
            request().expect(302);
        }
        expect_error(request(), 429, "rate_limit_exceeded");
        // another address has its own budget
        http.req("GET", "/auth/login").fresh_ip().send().expect(302);
    })
    .await;
}
