//! Repository-native Markdown pages and the fixed project context.
use crate::{
    api_date, audit,
    auth::{now, User},
    browse::load_commit,
    error::{ApiError, Input, Params, Result},
    path_rules::{changed_paths, validate_rule_path},
    repositories::{authorized, lock, Access, Repository},
    stats::{self, Period},
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    routing::{get, post, put},
    Json, Router,
};
use chrono::NaiveDateTime;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

const SECTIONS: [&str; 3] = ["docs", "context", "reports"];
const CONTEXT: [(&str, &str); 6] = [
    ("overview", "Overview"),
    ("architecture", "Architecture"),
    ("business_rules", "Business rules"),
    ("coding_standards", "Coding standards"),
    ("access_rules", "Access rules"),
    ("known_issues", "Known issues"),
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/repositories/{key}/docs", get(list).post(create))
        .route("/api/repositories/{key}/docs/{id}", get(read).put(update))
        .route("/api/repositories/{key}/docs/{id}/versions", get(versions))
        .route("/api/repositories/{key}/docs/{id}/paths", put(set_paths))
        .route(
            "/api/repositories/{key}/docs/{id}/outdated",
            post(set_outdated),
        )
        .route("/api/repositories/{key}/docs/{id}/archive", post(archive))
        .route("/api/repositories/{key}/docs/{id}/events", get(events))
        .route("/api/repositories/{key}/context", get(context))
        .route("/api/repositories/{key}/reports", post(write_report))
}

#[derive(sqlx::FromRow)]
struct Summary {
    id: i64,
    section: String,
    context_kind: Option<String>,
    parent_id: Option<i64>,
    slug: String,
    title: String,
    stats: Option<Value>,
    position: i32,
    version: i32,
    outdated: bool,
    outdated_reason: Option<String>,
    outdated_at: Option<NaiveDateTime>,
    archived: bool,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
    email: String,
    actor_kind: String,
    agent: Option<String>,
}

const SUMMARY: &str = "p.id,p.section,p.context_kind,p.parent_id,p.slug,v.title,v.stats,p.position,v.version,
    p.outdated,p.outdated_reason,p.outdated_at,p.archived,p.created_at,p.updated_at,u.email,v.actor_kind,v.agent";

impl Summary {
    fn json(self) -> Value {
        json!({
            "id":self.id,"section":self.section,"contextKind":self.context_kind,"parentId":self.parent_id,
            "slug":self.slug,"title":self.title,"stats":self.stats,"position":self.position,"version":self.version,
            "outdated":self.outdated,"outdatedReason":self.outdated_reason,"outdatedAt":self.outdated_at.map(api_date::format),
            "archived":self.archived,"createdAt":api_date::format(self.created_at),
            "updatedAt":api_date::format(self.updated_at),"updatedBy":actor(self.email,self.actor_kind,self.agent),
        })
    }
}

fn actor(
    email: impl serde::Serialize,
    kind: impl serde::Serialize,
    agent: Option<String>,
) -> Value {
    json!({"email":email,"actorKind":kind,"agent":agent})
}

#[derive(sqlx::FromRow)]
struct Page {
    #[sqlx(flatten)]
    summary: Summary,
    content: String,
    paths: Vec<String>,
}

impl Page {
    fn json(self) -> Value {
        let mut value = self.summary.json();
        value["content"] = json!(self.content);
        value["paths"] = json!(self.paths);
        value
    }
}

fn not_found(id: i64) -> ApiError {
    ApiError::new(404, "doc_not_found", format!("Doc page not found: {id}"))
}

async fn page(conn: &mut PgConnection, repo: i64, id: i64, version: Option<i32>) -> Result<Page> {
    sqlx::query_as(&format!(
        "SELECT {SUMMARY},v.content,
           ARRAY(SELECT path FROM fullrepo_doc_paths WHERE page_id=p.id ORDER BY path) AS paths
         FROM fullrepo_doc_pages p
         JOIN fullrepo_doc_versions v ON v.page_id=p.id AND v.version=coalesce($3,p.version)
         JOIN fullrepo_users u ON u.id=v.user_id
         WHERE p.repository_id=$1 AND p.id=$2"
    ))
    .bind(repo)
    .bind(id)
    .bind(version)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| not_found(id))
}

async fn ensure_page(conn: &mut PgConnection, repo: i64, id: i64) -> Result<()> {
    sqlx::query_scalar::<_, i64>(
        "SELECT id FROM fullrepo_doc_pages WHERE repository_id=$1 AND id=$2",
    )
    .bind(repo)
    .bind(id)
    .fetch_optional(conn)
    .await?
    .map(|_| ())
    .ok_or_else(|| not_found(id))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct List {
    section: Option<String>,
    #[serde(default)]
    include_archived: bool,
}

fn validate_section(section: &str) -> Result<()> {
    if !SECTIONS.contains(&section) {
        return Err(ApiError::validation(
            "section",
            "Use docs, context, or reports",
        ));
    }
    Ok(())
}

async fn list(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Params(input): Params<List>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    if let Some(section) = &input.section {
        validate_section(section)?;
    }
    let pages: Vec<Summary> = sqlx::query_as(&format!(
        "SELECT {SUMMARY} FROM fullrepo_doc_pages p
         JOIN fullrepo_doc_versions v ON v.page_id=p.id AND v.version=p.version
         JOIN fullrepo_users u ON u.id=v.user_id
         WHERE p.repository_id=$1 AND ($2::text IS NULL OR p.section=$2) AND ($3 OR NOT p.archived)
         ORDER BY p.section,p.parent_id NULLS FIRST,p.position,p.title,p.id"
    ))
    .bind(repo.id)
    .bind(input.section)
    .bind(input.include_archived)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        json!({"pages":pages.into_iter().map(Summary::json).collect::<Vec<_>>()}),
    ))
}

#[derive(Deserialize)]
struct Read {
    version: Option<i32>,
}

async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Params(input): Params<Read>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    Ok(Json(
        page(&mut conn, repo.id, id, input.version).await?.json(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    section: Option<String>,
    context_kind: Option<String>,
    parent_id: Option<i64>,
    title: Option<String>,
    slug: Option<String>,
    content: String,
    message: Option<String>,
    position: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    title: Option<String>,
    content: String,
    base_version: i32,
    message: Option<String>,
    #[serde(default, deserialize_with = "present_parent")]
    parent_id: Option<Option<i64>>,
    position: Option<i32>,
}

fn present_parent<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<i64>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

fn validate_text(field: &str, text: &str, min: usize, max: usize) -> Result<()> {
    if !(min..=max).contains(&text.chars().count())
        || (min > 0 && text.trim().is_empty())
        || text.contains('\0')
    {
        return Err(ApiError::validation(
            field,
            &format!("Use {min}–{max} characters without NUL"),
        ));
    }
    Ok(())
}

fn validate_version(title: &str, content: &str, message: Option<&str>) -> Result<()> {
    validate_text("title", title, 1, 200)?;
    validate_text("content", content, 0, 200_000)?;
    if let Some(message) = message {
        validate_text("message", message, 0, 500)?;
    }
    Ok(())
}

fn default_slug(title: &str) -> String {
    let slug = title
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_ascii_lowercase();
    let slug = slug[..slug.len().min(100)].trim_end_matches('-');
    if slug.is_empty() {
        "page".into()
    } else {
        slug.into()
    }
}

fn conflicts(error: sqlx::Error) -> ApiError {
    match error
        .as_database_error()
        .and_then(|error| error.constraint())
    {
        Some("doc_pages_context_idx") => {
            ApiError::new(409, "context_exists", "Context section already exists")
        }
        Some("doc_pages_slug_idx") => ApiError::new(
            409,
            "doc_slug_conflict",
            "A sibling page already uses that slug",
        ),
        _ => error.into(),
    }
}

// The repository lock serializes parent validation with moves and archival.
async fn validate_parent(
    conn: &mut PgConnection,
    repo: i64,
    section: &str,
    parent: Option<i64>,
    child: Option<i64>,
) -> Result<()> {
    let Some(parent) = parent else {
        return Ok(());
    };
    if section != "docs" {
        return Err(ApiError::validation(
            "parentId",
            "Only docs pages can have a parent",
        ));
    }
    let (valid, cycle): (bool, bool) = sqlx::query_as(
        "WITH RECURSIVE ancestors AS (
           SELECT id,parent_id FROM fullrepo_doc_pages
           WHERE id=$2 AND repository_id=$1 AND section='docs' AND NOT archived
           UNION
           SELECT p.id,p.parent_id FROM fullrepo_doc_pages p JOIN ancestors a ON p.id=a.parent_id
           WHERE p.repository_id=$1
         )
         SELECT EXISTS (SELECT FROM ancestors), EXISTS (SELECT FROM ancestors WHERE id=$3)",
    )
    .bind(repo)
    .bind(parent)
    .bind(child)
    .fetch_one(conn)
    .await?;
    if !valid || cycle {
        return Err(ApiError::validation(
            "parentId",
            "Use an active docs page in this repository without creating a cycle",
        ));
    }
    Ok(())
}

async fn save_version(
    conn: &mut PgConnection,
    id: i64,
    user: &User,
    message: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO fullrepo_doc_versions (page_id,version,title,content,message,user_id,token_id,actor_kind,agent,created_at,stats,credential_fingerprint)
         SELECT id,version,title,content,$2,$3,$4,$5,$6,updated_at,stats,$7 FROM fullrepo_doc_pages WHERE id=$1",
    )
    .bind(id)
    .bind(message)
    .bind(user.user_id)
    .bind(user.token_id)
    .bind(user.actor_kind.as_str())
    .bind(&user.agent)
    .bind(user.credential_fingerprint.as_deref())
    .execute(conn)
    .await?;
    Ok(())
}

/// Creates the `Task <taskRef>` report page, or saves a new version of it. Runs in the caller's
/// transaction under the repository lock; returns the page id and its new version.
pub(crate) async fn save_report(
    conn: &mut PgConnection,
    repo: i64,
    user: &User,
    task_ref: &str,
    content: &str,
    message: &str,
) -> Result<(i64, i32)> {
    let title = format!("Task {task_ref}");
    let existing: Option<(i64, i32)> = sqlx::query_as(
        "SELECT id,version FROM fullrepo_doc_pages
         WHERE repository_id=$1 AND section='reports' AND title=$2 AND stats IS NULL AND NOT archived
         ORDER BY id LIMIT 1 FOR UPDATE",
    )
    .bind(repo)
    .bind(&title)
    .fetch_optional(&mut *conn)
    .await?;
    let (id, version) = if let Some((id, version)) = existing {
        sqlx::query(
            "UPDATE fullrepo_doc_pages SET content=$2,version=$3,updated_at=$4,
               outdated=false,outdated_reason=NULL,outdated_at=NULL WHERE id=$1",
        )
        .bind(id)
        .bind(content)
        .bind(version + 1)
        .bind(now())
        .execute(&mut *conn)
        .await?;
        (id, version + 1)
    } else {
        let base: String = title
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_ascii_lowercase();
        let base = base[..base.len().min(90)].trim_end_matches('-').to_owned();
        let mut slug = base.clone();
        let mut number = 1;
        while sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM fullrepo_doc_pages
             WHERE repository_id=$1 AND parent_id IS NULL AND slug=$2 AND NOT archived)",
        )
        .bind(repo)
        .bind(&slug)
        .fetch_one(&mut *conn)
        .await?
        {
            number += 1;
            slug = format!("{base}-{number}");
        }
        let id = sqlx::query_scalar(
            "INSERT INTO fullrepo_doc_pages
             (repository_id,section,title,slug,content,position,version,created_at,updated_at)
             VALUES ($1,'reports',$2,$3,$4,0,1,$5,$5) RETURNING id",
        )
        .bind(repo)
        .bind(&title)
        .bind(&slug)
        .bind(content)
        .bind(now())
        .fetch_one(&mut *conn)
        .await
        .map_err(conflicts)?;
        (id, 1)
    };
    save_version(conn, id, user, Some(message)).await?;
    Ok((id, version))
}

/// Report pages of a task, for the task view.
pub(crate) async fn task_reports(
    conn: &mut PgConnection,
    repo: i64,
    task_ref: &str,
) -> Result<Vec<Value>> {
    let rows: Vec<(i64, String, i32, NaiveDateTime)> = sqlx::query_as(
        "SELECT id,title,version,updated_at FROM fullrepo_doc_pages
         WHERE repository_id=$1 AND section='reports' AND title=$2 AND stats IS NULL AND NOT archived ORDER BY id",
    )
    .bind(repo)
    .bind(format!("Task {task_ref}"))
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, title, version, at)| {
            json!({"pageId":id,"title":title,"version":version,"updatedAt":api_date::format(at)})
        })
        .collect())
}

async fn audit_page(
    state: &AppState,
    user: &User,
    repo: i64,
    action: &'static str,
    id: i64,
    details: Value,
) {
    audit::allowed(
        &state.pool,
        user,
        Some(repo),
        action,
        &id.to_string(),
        details,
    )
    .await;
}

async fn create(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Create>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let section = input.section.as_deref().unwrap_or("docs");
    validate_section(section)?;
    let context_title = match (section, input.context_kind.as_deref()) {
        ("context", Some(kind)) => Some(
            CONTEXT
                .iter()
                .find(|(name, _)| *name == kind)
                .map(|(_, title)| *title)
                .ok_or_else(|| ApiError::validation("contextKind", "Unknown context kind"))?,
        ),
        ("context", None) => {
            return Err(ApiError::validation(
                "contextKind",
                "Required for context pages",
            ))
        }
        (_, Some(_)) => {
            return Err(ApiError::validation(
                "contextKind",
                "Only context pages have a context kind",
            ))
        }
        (_, None) => None,
    };
    let title = input
        .title
        .as_deref()
        .or(context_title)
        .ok_or_else(|| ApiError::validation("title", "Title is required"))?;
    validate_version(title, &input.content, input.message.as_deref())?;
    let title = title.trim();
    let slug = input.slug.unwrap_or_else(|| default_slug(title));
    if !(1..=100).contains(&slug.len())
        || !slug
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
    {
        return Err(ApiError::validation(
            "slug",
            "Use 1–100 lowercase letters, digits, or hyphens",
        ));
    }

    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    validate_parent(&mut tx, repo.id, section, input.parent_id, None).await?;
    if let Some(kind) = &input.context_kind {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM fullrepo_doc_pages WHERE repository_id=$1 AND context_kind=$2 AND NOT archived)",
        )
        .bind(repo.id)
        .bind(kind)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            return Err(ApiError::new(
                409,
                "context_exists",
                "Context section already exists",
            ));
        }
    }
    let id = insert_page(
        &mut tx,
        repo.id,
        &user,
        NewPage {
            section,
            context_kind: input.context_kind.as_deref(),
            parent_id: input.parent_id,
            title,
            slug: &slug,
            content: &input.content,
            position: input.position.unwrap_or_default(),
            message: input.message.as_deref(),
            stats: None,
        },
    )
    .await?;
    let result = page(&mut tx, repo.id, id, None).await?;
    tx.commit().await?;
    audit_page(
        &state,
        &user,
        repo.id,
        "doc.create",
        id,
        json!({"pageId":id,"version":1}),
    )
    .await;
    Ok((StatusCode::CREATED, Json(result.json())))
}

async fn update(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Update>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let (version, title, section): (i32, String, String) = sqlx::query_as(
        "SELECT version,title,section FROM fullrepo_doc_pages WHERE repository_id=$1 AND id=$2",
    )
    .bind(repo.id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| not_found(id))?;
    if version != input.base_version {
        return Err(
            ApiError::new(409, "doc_version_conflict", "Document version has changed")
                .with_extra(json!({"currentVersion":version})),
        );
    }
    let title = input.title.as_deref().unwrap_or(&title);
    validate_version(title, &input.content, input.message.as_deref())?;
    if let Some(parent) = input.parent_id {
        validate_parent(&mut tx, repo.id, &section, parent, Some(id)).await?;
    }
    let version = edit_page(&mut tx, id, &user, &input, title, None).await?;
    let result = page(&mut tx, repo.id, id, None).await?;
    tx.commit().await?;
    audit_page(
        &state,
        &user,
        repo.id,
        "doc.update",
        id,
        json!({"pageId":id,"version":version}),
    )
    .await;
    Ok(Json(result.json()))
}

struct NewPage<'a> {
    section: &'a str,
    context_kind: Option<&'a str>,
    parent_id: Option<i64>,
    title: &'a str,
    slug: &'a str,
    content: &'a str,
    position: i32,
    message: Option<&'a str>,
    stats: Option<&'a Value>,
}

async fn insert_page(
    conn: &mut PgConnection,
    repo: i64,
    user: &User,
    input: NewPage<'_>,
) -> Result<i64> {
    let id = sqlx::query_scalar(
        "INSERT INTO fullrepo_doc_pages
         (repository_id,section,context_kind,parent_id,title,slug,content,position,version,created_at,updated_at,stats)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,1,$9,$9,$10) RETURNING id",
    )
    .bind(repo)
    .bind(input.section)
    .bind(input.context_kind)
    .bind(input.parent_id)
    .bind(input.title)
    .bind(input.slug)
    .bind(input.content)
    .bind(input.position)
    .bind(now())
    .bind(input.stats)
    .fetch_one(&mut *conn)
    .await
    .map_err(conflicts)?;
    save_version(conn, id, user, input.message).await?;
    Ok(id)
}

async fn edit_page(
    conn: &mut PgConnection,
    id: i64,
    user: &User,
    input: &Update,
    title: &str,
    stats: Option<&Value>,
) -> Result<i32> {
    let version = input.base_version + 1;
    sqlx::query(
        "UPDATE fullrepo_doc_pages SET title=$2,content=$3,version=$4,updated_at=$5,
           parent_id=CASE WHEN $6 THEN $7 ELSE parent_id END,position=coalesce($8,position),
           outdated=false,outdated_reason=NULL,outdated_at=NULL,stats=coalesce($9,stats) WHERE id=$1",
    )
    .bind(id)
    .bind(title.trim())
    .bind(&input.content)
    .bind(version)
    .bind(now())
    .bind(input.parent_id.is_some())
    .bind(input.parent_id.flatten())
    .bind(input.position)
    .bind(stats)
    .execute(&mut *conn)
    .await
    .map_err(conflicts)?;
    save_version(conn, id, user, input.message.as_deref()).await?;
    add_event(
        conn,
        id,
        "current",
        &format!("updated to v{version}"),
        Some(user),
    )
    .await?;
    Ok(version)
}

#[derive(Deserialize)]
struct Report {
    from: Option<String>,
    to: Option<String>,
    title: Option<String>,
    commentary: String,
}

async fn write_report(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
    Input(input): Input<Report>,
) -> Result<(StatusCode, Json<Value>)> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    let from = input
        .from
        .as_deref()
        .ok_or_else(|| stats::invalid_field("from", "Required"))?;
    let to = input
        .to
        .as_deref()
        .ok_or_else(|| stats::invalid_field("to", "Required"))?;
    let period = Period::parse(from, to)?;
    validate_text("commentary", &input.commentary, 1, 50_000)?;
    let title = input
        .title
        .unwrap_or_else(|| format!("Report {from} – {to}"));
    validate_text("title", &title, 1, 200)?;
    let slug = format!("report-{from}-{to}");

    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let numbers = stats::collect(&mut tx, repo.id, &period, now()).await?;
    let existing: Option<(i64, i32)> = sqlx::query_as(
        "SELECT id,version FROM fullrepo_doc_pages
         WHERE repository_id=$1 AND section='reports' AND slug=$2 AND NOT archived",
    )
    .bind(repo.id)
    .bind(&slug)
    .fetch_optional(&mut *tx)
    .await?;
    let (id, version, status, action) = if let Some((id, base_version)) = existing {
        let edit = Update {
            title: None,
            content: input.commentary,
            base_version,
            message: None,
            parent_id: None,
            position: None,
        };
        let version = edit_page(&mut tx, id, &user, &edit, &title, Some(&numbers)).await?;
        (id, version, StatusCode::OK, "doc.update")
    } else {
        let id = insert_page(
            &mut tx,
            repo.id,
            &user,
            NewPage {
                section: "reports",
                context_kind: None,
                parent_id: None,
                title: title.trim(),
                slug: &slug,
                content: &input.commentary,
                position: 0,
                message: None,
                stats: Some(&numbers),
            },
        )
        .await?;
        (id, 1, StatusCode::CREATED, "doc.create")
    };
    let result = page(&mut tx, repo.id, id, None).await?;
    tx.commit().await?;
    audit_page(
        &state,
        &user,
        repo.id,
        action,
        id,
        json!({"pageId":id,"version":version}),
    )
    .await;
    audit_page(
        &state,
        &user,
        repo.id,
        "report.write",
        id,
        json!({"pageId":id,"version":version,"from":from,"to":to}),
    )
    .await;
    Ok((status, Json(result.json())))
}

async fn versions(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    ensure_page(&mut conn, repo.id, id).await?;
    #[derive(sqlx::FromRow)]
    struct Version {
        version: i32,
        title: String,
        message: Option<String>,
        email: String,
        actor_kind: String,
        agent: Option<String>,
        created_at: NaiveDateTime,
    }
    let versions: Vec<Version> = sqlx::query_as(
        "SELECT v.version,v.title,v.message,u.email,v.actor_kind,v.agent,v.created_at
         FROM fullrepo_doc_versions v JOIN fullrepo_users u ON u.id=v.user_id
         WHERE v.page_id=$1 ORDER BY v.version DESC",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let versions: Vec<_> = versions.into_iter().map(|v| json!({
        "version":v.version,"title":v.title,"message":v.message,"createdAt":api_date::format(v.created_at),
        "author":actor(v.email,v.actor_kind,v.agent),
    })).collect();
    Ok(Json(json!({"versions":versions})))
}

async fn add_event(
    conn: &mut PgConnection,
    id: i64,
    kind: &str,
    reason: &str,
    user: Option<&User>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO fullrepo_doc_events (page_id,kind,reason,user_id,token_id,actor_kind,agent,created_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(id)
    .bind(kind)
    .bind(reason)
    .bind(user.map(|user| user.user_id))
    .bind(user.and_then(|user| user.token_id))
    .bind(user.map(|user| user.actor_kind.as_str()))
    .bind(user.and_then(|user| user.agent.as_deref()))
    .bind(now())
    .execute(conn)
    .await?;
    Ok(())
}

async fn events(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    let mut conn = state.pool.acquire().await?;
    ensure_page(&mut conn, repo.id, id).await?;
    #[derive(sqlx::FromRow)]
    struct Event {
        id: i64,
        kind: String,
        reason: String,
        email: Option<String>,
        actor_kind: Option<String>,
        agent: Option<String>,
        created_at: NaiveDateTime,
    }
    let events: Vec<Event> = sqlx::query_as(
        "SELECT e.id,e.kind,e.reason,u.email,e.actor_kind,e.agent,e.created_at
         FROM fullrepo_doc_events e LEFT JOIN fullrepo_users u ON u.id=e.user_id
         WHERE e.page_id=$1 ORDER BY e.id",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    let events: Vec<_> = events.into_iter().map(|event| json!({
        "id":event.id,"kind":event.kind,"reason":event.reason,"createdAt":api_date::format(event.created_at),
        "actor":actor(event.email,event.actor_kind,event.agent),
    })).collect();
    Ok(Json(json!({"events":events})))
}

#[derive(Deserialize)]
struct Paths {
    paths: Vec<String>,
}

async fn set_paths(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Paths>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    if input.paths.len() > 50 {
        return Err(ApiError::validation("paths", "Use at most 50 paths"));
    }
    for path in &input.paths {
        validate_rule_path("paths", path)?;
    }
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    ensure_page(&mut tx, repo.id, id).await?;
    sqlx::query("DELETE FROM fullrepo_doc_paths WHERE page_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO fullrepo_doc_paths (page_id,path) SELECT $1,path FROM unnest($2::text[]) AS paths(path) ON CONFLICT DO NOTHING")
        .bind(id)
        .bind(&input.paths)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE fullrepo_doc_pages SET updated_at=$2 WHERE id=$1")
        .bind(id)
        .bind(now())
        .execute(&mut *tx)
        .await?;
    add_event(&mut tx, id, "paths", "updated path bindings", Some(&user)).await?;
    let result = page(&mut tx, repo.id, id, None).await?;
    tx.commit().await?;
    audit_page(
        &state,
        &user,
        repo.id,
        "doc.paths",
        id,
        json!({"pageId":id}),
    )
    .await;
    Ok(Json(result.json()))
}

#[derive(Deserialize)]
struct Outdated {
    outdated: bool,
    reason: String,
}

async fn set_outdated(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Outdated>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    validate_text("reason", &input.reason, 1, 2000)?;
    let reason = input.reason.trim();
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let at = now();
    let changed = sqlx::query(
        "UPDATE fullrepo_doc_pages SET outdated=$3,outdated_reason=$4,outdated_at=$5,updated_at=$6
         WHERE repository_id=$1 AND id=$2",
    )
    .bind(repo.id)
    .bind(id)
    .bind(input.outdated)
    .bind(input.outdated.then_some(reason))
    .bind(input.outdated.then_some(at))
    .bind(at)
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() == 0 {
        return Err(not_found(id));
    }
    let kind = if input.outdated {
        "outdated"
    } else {
        "current"
    };
    add_event(&mut tx, id, kind, reason, Some(&user)).await?;
    let result = page(&mut tx, repo.id, id, None).await?;
    tx.commit().await?;
    audit_page(
        &state,
        &user,
        repo.id,
        "doc.outdated",
        id,
        json!({"pageId":id,"outdated":input.outdated}),
    )
    .await;
    Ok(Json(result.json()))
}

#[derive(Deserialize)]
struct Archive {
    reason: String,
}

async fn archive(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, i64)>,
    Input(input): Input<Archive>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Push).await?;
    validate_text("reason", &input.reason, 1, 2000)?;
    let reason = input.reason.trim();
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo.id).await?;
    let changed = sqlx::query(
        "UPDATE fullrepo_doc_pages SET archived=true,updated_at=$3 WHERE repository_id=$1 AND id=$2 AND NOT archived",
    )
    .bind(repo.id)
    .bind(id)
    .bind(now())
    .execute(&mut *tx)
    .await?
    .rows_affected() != 0;
    if changed {
        add_event(&mut tx, id, "archived", reason, Some(&user)).await?;
    }
    let result = page(&mut tx, repo.id, id, None).await?;
    tx.commit().await?;
    if changed {
        audit_page(
            &state,
            &user,
            repo.id,
            "doc.archive",
            id,
            json!({"pageId":id}),
        )
        .await;
    }
    Ok(Json(result.json()))
}

async fn context(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path(key): Path<String>,
) -> Result<Json<Value>> {
    let repo = authorized(&state.pool, &user, &key, Access::Read).await?;
    #[derive(sqlx::FromRow)]
    struct ContextPage {
        context_kind: String,
        id: i64,
        title: String,
        content: String,
        version: i32,
        outdated: bool,
        updated_at: NaiveDateTime,
    }
    let pages: Vec<ContextPage> = sqlx::query_as(
        "SELECT context_kind,id,title,content,version,outdated,updated_at FROM fullrepo_doc_pages
         WHERE repository_id=$1 AND section='context' AND NOT archived",
    )
    .bind(repo.id)
    .fetch_all(&state.pool)
    .await?;
    let sections: Vec<_> = CONTEXT.iter().map(|(kind, title)| {
        match pages.iter().find(|page| page.context_kind == *kind) {
            Some(page) => json!({"kind":kind,"title":page.title,"pageId":page.id,"content":page.content,
                "version":page.version,"outdated":page.outdated,"updatedAt":api_date::format(page.updated_at)}),
            None => json!({"kind":kind,"title":title,"pageId":null,"content":null,
                "version":null,"outdated":false,"updatedAt":null}),
        }
    }).collect();
    Ok(Json(json!({"sections":sections})))
}

/// Flags bound pages after a committed default-branch update.
pub async fn recheck(
    state: &AppState,
    repo: &Repository,
    branch: &str,
    old: Option<&str>,
    new: &str,
) {
    if branch != repo.default_branch || old == Some(new) {
        return;
    }
    if let Err(error) = try_recheck(state, repo.id, old, new).await {
        tracing::warn!(
            repo = repo.id,
            branch,
            code = error.code(),
            "could not flag outdated docs"
        );
    }
}

async fn try_recheck(state: &AppState, repo: i64, old: Option<&str>, new: &str) -> Result<()> {
    let mut tx = state.pool.begin().await?;
    lock(&mut tx, repo).await?;
    let bindings: Vec<(i64, String)> = sqlx::query_as(
        "SELECT p.id,b.path FROM fullrepo_doc_pages p JOIN fullrepo_doc_paths b ON b.page_id=p.id
         WHERE p.repository_id=$1 AND NOT p.archived AND NOT p.outdated ORDER BY p.id,b.path",
    )
    .bind(repo)
    .fetch_all(&mut *tx)
    .await?;
    if bindings.is_empty() {
        return Ok(());
    }
    let mut before = match old {
        Some(old) => {
            load_commit(&mut *tx, repo, old)
                .await?
                .ok_or_else(|| ApiError::internal("previous doc re-check commit is missing"))?
                .files
        }
        None => BTreeMap::new(),
    };
    let mut after = load_commit(&mut *tx, repo, new)
        .await?
        .ok_or_else(|| ApiError::internal("new doc re-check commit is missing"))?
        .files;
    before.retain(|_, hash| hash.is_some());
    after.retain(|_, hash| hash.is_some());
    let changed: BTreeSet<_> = changed_paths(&before, &after).collect();

    for bindings in bindings.chunk_by(|a, b| a.0 == b.0) {
        let hits: BTreeSet<_> = bindings
            .iter()
            .flat_map(|(_, pattern)| {
                // Sorted paths make a folder prefix a contiguous range; "/" covers the whole tree.
                let start = if pattern == "/" { "" } else { pattern.as_str() };
                changed.range(start..).copied().take_while(move |path| {
                    pattern == "/"
                        || *path == pattern
                        || (pattern.ends_with('/') && path.starts_with(pattern))
                })
            })
            .collect();
        if hits.is_empty() {
            continue;
        }
        let id = bindings[0].0;
        let shown = hits.iter().take(3).copied().collect::<Vec<_>>().join(", ");
        let more = if hits.len() > 3 {
            format!(" and {} more", hits.len() - 3)
        } else {
            String::new()
        };
        let reason = format!("{shown}{more} changed in {}", &new[..new.len().min(8)]);
        sqlx::query(
            "UPDATE fullrepo_doc_pages SET outdated=true,outdated_reason=$2,outdated_at=$3,updated_at=$3 WHERE id=$1",
        )
        .bind(id)
        .bind(&reason)
        .bind(now())
        .execute(&mut *tx)
        .await?;
        add_event(&mut tx, id, "outdated", &reason, None).await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct BoundDoc {
    id: i64,
    title: String,
    paths: Vec<String>,
    outdated: bool,
}

/// Active docs bound to one of `changed` (exact path or folder prefix), or to any path when None.
pub(crate) async fn bound(
    conn: &mut PgConnection,
    repo: i64,
    changed: Option<&BTreeSet<String>>,
) -> Result<Vec<BoundDoc>> {
    // The path bindings use the same exact path and folder-prefix syntax as doc rechecks.
    let changed: Option<Vec<&str>> =
        changed.map(|paths| paths.iter().map(String::as_str).collect());
    Ok(sqlx::query_as(
        "SELECT p.id,p.title,p.outdated,ARRAY(
            SELECT d.path FROM fullrepo_doc_paths d WHERE d.page_id=p.id ORDER BY d.path
         ) AS paths FROM fullrepo_doc_pages p WHERE p.repository_id=$1 AND NOT p.archived
         AND EXISTS (
            SELECT FROM fullrepo_doc_paths d WHERE d.page_id=p.id
            AND ($2::text[] IS NULL OR EXISTS (
                SELECT FROM unnest($2::text[]) AS changed(path)
                WHERE d.path='/' OR changed.path=d.path
                OR (right(d.path,1)='/' AND starts_with(changed.path,d.path))
            ))
         ) ORDER BY p.id LIMIT 100",
    )
    .bind(repo)
    .bind(changed)
    .fetch_all(conn)
    .await?)
}
