//! `GET /api/me/access` — the shared ISO access contract (`contracts-shared/access/ACCESS.md`):
//! the caller's roles, allowed operation codes and where each allowance comes from.

use crate::{
    auth::User,
    error::{ApiError, Params, Result},
    repositories::{repository, resolve, PERMISSIONS},
    AppState,
};
use axum::{
    extract::{Extension, State},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/me/access", get(me_access))
}

/// Operation code for each permission flag, in `PERMISSIONS` order.
const OPERATIONS: [&str; 10] = [
    "repo.read",
    "repo.pull",
    "repo.push",
    "repo.branch.create",
    "repo.branch.delete",
    "repo.merge",
    "repo.tag.create",
    "repo.tag.delete",
    "repo.manage",
    "repo.task_policy.bypass",
];

#[derive(Deserialize)]
struct AccessQuery {
    resource: Option<String>,
}

async fn me_access(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Params(query): Params<AccessQuery>,
) -> Result<Json<Value>> {
    let mut roles = Vec::new();
    let mut operations = Vec::new();
    let mut sources = Vec::new();
    let mut resource = None;
    match query.resource.as_deref().filter(|value| !value.is_empty()) {
        None if user.task_repository_id.is_some() => roles.push("token"),
        None => {
            roles.push(if user.is_admin {
                "platform_admin"
            } else {
                "user"
            });
            operations.push("repo.create".to_owned());
            sources.push(
                json!({"permission":"repo.create","source":"authenticated_user",
                "role_id":null,"grant_id":null,"resource_role":null,"via":null}),
            );
            if user.is_admin {
                operations.push("platform.admin".to_owned());
                sources.push(json!({"permission":"platform.admin","source":"user_flag",
                    "role_id":"platform_admin","grant_id":null,"resource_role":null,"via":null}));
            }
        }
        Some(reference) => {
            let key = reference
                .strip_prefix("repo:")
                .ok_or_else(|| ApiError::bad("resource must be in repo:<key> form"))?;
            crate::repositories::check_key(key)?;
            let repo = repository(&state.pool, key).await?;
            resource = Some(reference.to_owned());
            match resolve(&mut *state.pool.acquire().await?, &user, &repo).await {
                Ok((permissions, source)) => {
                    let (role, grant) = match source {
                        "OWNER" => ("owner", "repository_owner"),
                        "PLATFORM_ADMIN" => ("platform_admin", "user_flag"),
                        "TOKEN_OVERRIDE" => ("token", "token_override"),
                        _ => ("member", "repo_member"),
                    };
                    roles.push(role);
                    let via = user.token_id.map(|_| "pat");
                    for (index, code) in OPERATIONS.iter().enumerate() {
                        if permissions.0[index] {
                            operations.push((*code).to_owned());
                            sources.push(json!({"permission":code,"source":grant,
                                "role_id":role,"grant_id":null,
                                "resource_role":PERMISSIONS[index].1,"via":via}));
                        }
                    }
                }
                Err(error) if error.code() == "permission_denied" => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(Json(json!({
        "user_id": user.user_uid,
        "roles": roles,
        "operations": operations,
        "sources": sources,
        "resource": resource,
        "version": 1,
    })))
}
