use crate::{
    auth::{now, User},
    error::{ApiError, Input, Result},
    repositories::{authorized, lock, resolve, Access, Repository},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{delete, get},
    Json, Router,
};
use chrono::NaiveDateTime;
use fullrepo_core::path_access::{validate_pattern, EffectiveAccess, PathAccess, PathRule};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/path-rules", get(list).post(create))
        .route(
            "/api/repositories/{key}/path-rules/effective",
            get(effective),
        )
        .route("/api/repositories/{key}/path-rules/{id}", delete(remove))
}

pub struct PathPolicy(EffectiveAccess);

impl PathPolicy {
    pub async fn load(conn: &mut PgConnection, repo: &Repository, user: &User) -> Result<Self> {
        let (permissions, _) = resolve(&mut *conn, user, repo).await?;
        let mut can_push = permissions.0[Access::Push as usize];
        if can_push && user.token_id.is_some() && user.user_id != repo.owner_id {
            // A saved token override may outlive a revocation of the underlying user permission.
            let member = User {
                token_id: None,
                ..user.clone()
            };
            can_push = match resolve(&mut *conn, &member, repo).await {
                Ok((permissions, _)) => permissions.0[Access::Push as usize],
                Err(error) if error.code() == "permission_denied" => false,
                Err(error) => return Err(error),
            };
        }
        if !can_push {
            return Ok(Self(EffectiveAccess {
                default: PathAccess::Read,
                rules: Vec::new(),
            }));
        }
        let rows: Vec<(String, String, Option<i64>)> = sqlx::query_as(
            "SELECT path, access, token_id FROM fullrepo_path_rules
             WHERE repository_id=$1 AND (user_id IS NULL OR user_id=$2)
             AND (token_id IS NULL OR token_id=$3)
             ORDER BY (user_id IS NOT NULL), id",
        )
        .bind(repo.id)
        .bind(user.user_id)
        .bind(user.token_id)
        .fetch_all(conn)
        .await?;
        let mut member = BTreeMap::new();
        let mut token = BTreeMap::new();
        for (path, access, token_id) in rows {
            let layer = if token_id.is_some() {
                &mut token
            } else {
                &mut member
            };
            layer.insert(path, parse_access(&access));
        }

        Ok(Self(flatten(&member, &token)))
    }

    pub fn restricted(&self) -> bool {
        self.0.default == PathAccess::Read
            || self
                .0
                .rules
                .iter()
                .any(|rule| rule.access == PathAccess::Read)
    }

    pub fn check<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Result<()> {
        if !self.restricted() {
            return Ok(());
        }
        let denied: BTreeSet<_> = paths
            .into_iter()
            .filter(|path| self.0.access(path) == PathAccess::Read)
            .collect();
        if denied.is_empty() {
            return Ok(());
        }
        let shown = denied
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let more = if denied.len() > 5 {
            format!(" and {} more", denied.len() - 5)
        } else {
            String::new()
        };
        Err(ApiError::new(
            403,
            "path_forbidden",
            format!("Read-only paths: {shown}{more}"),
        )
        .with_extra(json!({"paths": denied})))
    }
}

fn flatten(
    member: &BTreeMap<String, PathAccess>,
    token: &BTreeMap<String, PathAccess>,
) -> EffectiveAccess {
    // The intersection can change only at a pattern boundary in one of the two layers.
    // Evaluate both layers at each boundary to publish a single longest-match policy.
    let paths: BTreeSet<_> = member.keys().chain(token.keys()).collect();
    let rules = paths
        .into_iter()
        .map(|path| PathRule {
            path: path.clone(),
            access: if layer_access(member, path) == PathAccess::Read
                || layer_access(token, path) == PathAccess::Read
            {
                PathAccess::Read
            } else {
                PathAccess::Write
            },
        })
        .collect();
    EffectiveAccess {
        default: PathAccess::Write,
        rules,
    }
}

fn layer_access(layer: &BTreeMap<String, PathAccess>, path: &str) -> PathAccess {
    layer
        .get(path)
        .or_else(|| {
            path.rmatch_indices('/')
                .find_map(|(i, _)| layer.get(&path[..=i]))
        })
        .or_else(|| layer.get("/"))
        .copied()
        .unwrap_or_default()
}

pub fn changed_paths<'a, T: Eq>(
    before: &'a BTreeMap<String, T>,
    after: &'a BTreeMap<String, T>,
) -> impl Iterator<Item = &'a str> {
    before
        .iter()
        .filter(|(path, value)| after.get(*path) != Some(*value))
        .map(|(path, _)| path.as_str())
        .chain(
            after
                .keys()
                .filter(|path| !before.contains_key(*path))
                .map(String::as_str),
        )
}

fn parse_access(value: &str) -> PathAccess {
    // The database constraint admits exactly these two values.
    if value == "write" {
        PathAccess::Write
    } else {
        PathAccess::Read
    }
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Rule {
    id: i64,
    path: String,
    access: String,
    user_uid: Option<String>,
    user_email: Option<String>,
    token_id: Option<i64>,
    token_name: Option<String>,
    #[serde(serialize_with = "crate::api_date::required")]
    created_at: NaiveDateTime,
}

#[derive(Serialize)]
struct Rules {
    rules: Vec<Rule>,
}

const RULES: &str = "SELECT r.id,r.path,r.access,u.user_uid,u.email AS user_email,
    r.token_id,t.token_name,r.created_at
    FROM fullrepo_path_rules r
    LEFT JOIN fullrepo_users u ON u.id=r.user_id
    LEFT JOIN fullrepo_user_tokens t ON t.id=r.token_id
    WHERE r.repository_id=$1";

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Rules>> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let rules = sqlx::query_as(&format!("{RULES} ORDER BY r.id"))
        .bind(repo.id)
        .fetch_all(&state.pool)
        .await?;
    Ok(Json(Rules { rules }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    path: String,
    access: PathAccess,
    user_uid: Option<String>,
    email: Option<String>,
    token_id: Option<i64>,
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Rule>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    validate_pattern(&input.path)
        .map_err(|error| ApiError::validation("path", &error.to_string()))?;
    if input.path.chars().count() > 1024 {
        return Err(ApiError::validation("path", "Path exceeds 1024 characters"));
    }
    if input.user_uid.is_some() && input.email.is_some() {
        return Err(ApiError::bad("Specify either userUid or email"));
    }
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let user_id = match (input.user_uid, input.email) {
        (None, None) => None,
        (uid, email) => Some(
            sqlx::query_scalar::<_, i64>(
                "SELECT id FROM fullrepo_users WHERE user_uid=$1 OR (email=$2 AND email_verified)",
            )
            .bind(uid)
            .bind(email.map(|email| email.trim().to_lowercase()))
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::bad("User not found"))?,
        ),
    };
    if let Some(token_id) = input.token_id {
        let owner: i64 = sqlx::query_scalar("SELECT user_id FROM fullrepo_user_tokens WHERE id=$1")
            .bind(token_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::bad("Token not found"))?;
        if user_id.is_some_and(|id| id != owner) {
            return Err(ApiError::bad("Token does not belong to the selected user"));
        }
    }
    let access = match input.access {
        PathAccess::Read => "read",
        PathAccess::Write => "write",
    };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO fullrepo_path_rules (repository_id,user_id,token_id,path,access,created_at)
         VALUES ($1,$2,$3,$4,$5,$6) RETURNING id",
    )
    .bind(repo.id)
    .bind(user_id)
    .bind(input.token_id)
    .bind(input.path)
    .bind(access)
    .bind(now())
    .fetch_one(&mut *tx)
    .await?;
    let rule = sqlx::query_as(&format!("{RULES} AND r.id=$2"))
        .bind(repo.id)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(rule)))
}

async fn remove(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<StatusCode> {
    let repo = authorized(&state.pool, &user, &key, Access::Manage).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    sqlx::query("DELETE FROM fullrepo_path_rules WHERE repository_id=$1 AND id=$2")
        .bind(repo.id)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn effective(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<EffectiveAccess>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    Ok(Json(PathPolicy::load(&mut conn, &repo, &user).await?.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use PathAccess::{Read, Write};

    #[test]
    fn effective_rules_intersect_both_layers_at_each_boundary() {
        let member = BTreeMap::from([
            ("/".into(), Read),
            ("src/".into(), Write),
            ("src/config".into(), Read),
        ]);
        let token = BTreeMap::from([
            ("outside".into(), Write),
            ("src/private/".into(), Read),
            ("src/private/open".into(), Write),
            ("src/config".into(), Write),
        ]);
        let policy = flatten(&member, &token);
        for (path, access) in [
            ("other", Read),
            ("outside", Read),
            ("src/code", Write),
            ("src-sibling/code", Read),
            ("src/config", Read),
            ("src/config/nested", Write),
            ("src/private/code", Read),
            ("src/private/open", Write),
        ] {
            assert_eq!(policy.access(path), access, "{path}");
        }
    }
}
