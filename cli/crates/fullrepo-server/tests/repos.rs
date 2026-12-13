mod common;

use common::*;
use serde_json::json;

#[tokio::test]
async fn duplicate_repository_name_is_409() {
    run(|http| {
        let u = http.new_user();
        let name = format!("dup{}", uniq());
        http.create_repo_resp(&u, &json!({"name": name}))
            .expect(201);
        let r = http.create_repo_resp(&u, &json!({"name": name}));
        expect_error(r, 409, "repository_already_exists");
        let r = http.create_repo_resp(&http.new_user(), &json!({"name": name.to_uppercase()}));
        expect_error(r, 409, "repository_already_exists");
    })
    .await;
}

#[tokio::test]
async fn names_of_top_level_pages_are_reserved() {
    run(|http| {
        let user = http.new_user();
        for name in ["devices", "Workspaces", "check_points", "downloads"] {
            let key = name.replace('_', "-").to_lowercase();
            let resp = http.create_repo_resp(&user, &json!({"name": name}));
            if key == "check-points" {
                resp.expect(201);
            } else {
                expect_error(resp, 400, "invalid_request");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn failed_create_leaves_no_repository() {
    run(|http| {
        let user = http.new_user();
        expect_error(
            http.create_repo_resp(&user, &json!({"name":"ab"})),
            400,
            "invalid_request",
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
