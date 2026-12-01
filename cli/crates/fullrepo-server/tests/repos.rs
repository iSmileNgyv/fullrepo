mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn duplicate_repository_name_is_409() {
    run(|http| {
        let u = http.new_user();
        let name = format!("dup{}", uniq());
        http.create_repo_resp(&u, &json!({"name": name, "versioningMode": "project"}))
            .expect(201);
        let r = http.create_repo_resp(&u, &json!({"name": name, "versioningMode": "project"}));
        expect_v1_error(r, 409, "REPOSITORY_ALREADY_EXISTS");
        let r = http.create_repo_resp(
            &http.new_user(),
            &json!({"name": name.to_uppercase(), "versioningMode": "project"}),
        );
        expect_v1_error(r, 409, "REPOSITORY_ALREADY_EXISTS");
    })
    .await;
}

#[tokio::test]
async fn versioning_mode_is_required_and_object_mode_is_unavailable() {
    run(|http| {
        let u = http.new_user();
        let name = format!("r{}", uniq());
        let v = expect_v1_error(
            http.create_repo_resp(&u, &json!({"name": name})),
            400,
            "INVALID_ARGUMENT",
        );
        assert!(
            v["message"]
                .as_str()
                .unwrap()
                .contains("Unknown versioning mode"),
            "{v}"
        );
        let v = expect_v1_error(
            http.create_repo_resp(&u, &json!({"name": name, "versioningMode": "object"})),
            400,
            "INVALID_ARGUMENT",
        );
        assert!(
            v["message"].as_str().unwrap().contains("not available yet"),
            "{v}"
        );
    })
    .await;
}

#[tokio::test]
async fn unregistered_versioning_mode_is_unsupported() {
    run(|http| {
        let user = http.new_user();
        expect_v1_error(
            http.create_repo_resp(
                &user,
                &json!({"name":"unsupported","versioningMode":"unknown"}),
            ),
            400,
            "VALIDATION_ERROR",
        );
        assert_eq!(
            http.req("GET", "/api/repositories")
                .auth(&user.jwt())
                .send()
                .ok(),
            json!([])
        );
    })
    .await;
}
