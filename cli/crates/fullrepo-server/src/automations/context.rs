use super::{cron, queue, Automation};
use crate::{
    auth::now,
    browse::load_commit,
    error::{ApiError, Result},
    path_rules::changed_paths,
    repositories::Repository,
    rules, AppState,
};
use chrono::{Datelike, Days, NaiveDateTime};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(sqlx::FromRow)]
pub(super) struct Repo {
    pub(super) id: i64,
    pub(super) key: String,
    pub(super) name: String,
    pub(super) default_branch: String,
}

impl Repo {
    pub(super) async fn load(conn: &mut PgConnection, id: i64) -> Result<Self> {
        Ok(sqlx::query_as(
            "SELECT id,repo_key AS key,name,default_branch FROM fullrepo_repositories WHERE id=$1",
        )
        .bind(id)
        .fetch_one(conn)
        .await?)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PullContext {
    pub(crate) id: i64,
    pub(crate) title: String,
    pub(crate) source_branch: String,
    pub(crate) target_branch: String,
    pub(crate) head_commit: Option<String>,
    pub(crate) base_commit: Option<String>,
}

type Files = BTreeMap<String, String>;

async fn files(conn: &mut PgConnection, repo: i64, commit: Option<&str>) -> Result<Files> {
    match commit {
        None => Ok(Files::new()),
        Some(commit) => Ok(load_commit(conn, repo, commit)
            .await?
            .ok_or_else(|| ApiError::internal("Automation context commit is missing"))?
            .files
            .into_iter()
            .filter_map(|(path, hash)| Some((path, hash?)))
            .collect()),
    }
}

async fn changes(
    conn: &mut PgConnection,
    repo: i64,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<BTreeSet<String>> {
    if before == after {
        return Ok(BTreeSet::new());
    }
    let before = files(conn, repo, before).await?;
    let after = files(conn, repo, after).await?;
    Ok(changed_paths(&before, &after).map(str::to_owned).collect())
}

#[derive(Serialize, sqlx::FromRow)]
struct Doc {
    id: i64,
    title: String,
    paths: Vec<String>,
    outdated: bool,
}

async fn docs(
    conn: &mut PgConnection,
    repo: i64,
    changed: Option<&BTreeSet<String>>,
) -> Result<Vec<Doc>> {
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

pub(super) async fn build(
    conn: &mut PgConnection,
    repo: &Repo,
    automation: &Automation,
    pull: Option<&PullContext>,
    at: NaiveDateTime,
) -> Result<Value> {
    // Read the context anchors together without locking the branch being pushed.
    let (head, since): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT
           (SELECT NULLIF(btrim(head_commit_id),'') FROM fullrepo_branch_heads WHERE repository_id=$1 AND branch=$2),
           (SELECT context->>'head' FROM fullrepo_automation_runs WHERE automation_id=$3 AND status='completed'
            ORDER BY finished_at DESC,id DESC LIMIT 1)",
    ).bind(repo.id).bind(&repo.default_branch).bind(automation.id).fetch_one(&mut *conn).await?;
    let mut context = json!({"repository":repo.key,"defaultBranch":repo.default_branch,"head":head,"since":since});
    match automation.kind.as_str() {
        "pr_review" => {
            if let Some(pull) = pull {
                context["pull"] = json!(pull);
            }
        }
        "weekly_report" => {
            let date = cron::local_time(conn, &automation.timezone, at)
                .await?
                .date();
            let monday = date - Days::new(u64::from(date.weekday().num_days_from_monday()));
            context["period"] = json!({"from":monday-Days::new(7),"to":monday-Days::new(1)});
        }
        "docs_freshness" => {
            let changed = if since.is_some() {
                Some(changes(conn, repo.id, since.as_deref(), head.as_deref()).await?)
            } else {
                None
            };
            context["docs"] = json!(docs(conn, repo.id, changed.as_ref()).await?);
        }
        "repo_analysis" | "security_review" | "performance_review" => {
            let changed = changes(conn, repo.id, since.as_deref(), head.as_deref()).await?;
            context["changedPathCount"] = json!(changed.len());
            context["changedPaths"] = json!(changed.into_iter().take(500).collect::<Vec<_>>());
        }
        _ => {}
    }
    Ok(context)
}

enum Event {
    Opened(PullContext),
    Pushed {
        branch: String,
        before: Option<String>,
        head: String,
    },
}

pub(crate) fn pull_opened(state: &AppState, repo: &Repository, pull: PullContext) {
    dispatch(state, repo, Event::Opened(pull));
}

pub(crate) fn pushed(
    state: &AppState,
    repo: &Repository,
    branch: &str,
    before: Option<&str>,
    head: &str,
) {
    if before != Some(head) {
        dispatch(
            state,
            repo,
            Event::Pushed {
                branch: branch.into(),
                before: before.map(str::to_owned),
                head: head.into(),
            },
        );
    }
}

fn dispatch(state: &AppState, repo: &Repository, event: Event) {
    if !state.config.fullrepo.automations.enabled {
        return;
    }
    let state = state.clone();
    let repo = repo.id;
    let occurred_at = now();
    // Only committed repository changes reach this worker. Its database work is off the request path.
    tokio::spawn(async move {
        // Bound background database traffic so push and pull handlers have pool capacity.
        let Ok(_slot) = state.automation_event_slots.acquire().await else {
            return;
        };
        if let Err(error) = process(&state, repo, event, occurred_at).await {
            tracing::warn!(
                repo,
                code = error.code(),
                "could not process automation event"
            );
        }
    });
}

async fn process(
    state: &AppState,
    repo: i64,
    event: Event,
    occurred_at: NaiveDateTime,
) -> Result<()> {
    let mut tx = state.pool.begin().await?;
    let (branch, names): (&str, &[&str]) = match &event {
        Event::Opened(pull) => (&pull.source_branch, &["pull.opened"]),
        Event::Pushed { branch, .. } => (branch, &["pull.updated", "push"]),
    };
    let automations: Vec<Automation> = sqlx::query_as(
        "SELECT * FROM fullrepo_automations WHERE repository_id=$1 AND enabled AND trigger_type='event'
         AND events && $2::text[] AND created_at<=$3 ORDER BY id FOR UPDATE",
    ).bind(repo).bind(names).bind(occurred_at).fetch_all(&mut *tx).await?;
    let automations: Vec<_> = automations
        .into_iter()
        .filter(|a| {
            a.branch_filter
                .as_ref()
                .is_none_or(|pattern| rules::branch_glob_match(pattern, branch))
        })
        .collect();
    if automations.is_empty() {
        return Ok(());
    }

    let repo = Repo::load(&mut tx, repo).await?;
    let (before, head) = match &event {
        Event::Opened(pull) => (pull.base_commit.as_deref(), pull.head_commit.as_deref()),
        Event::Pushed { before, head, .. } => (before.as_deref(), Some(head.as_str())),
    };
    let changed = if automations.iter().any(|a| a.path_filter.is_some()) {
        changes(&mut tx, repo.id, before, head).await?
    } else {
        BTreeSet::new()
    };
    let pulls = match &event {
        Event::Opened(pull) => vec![pull.clone()],
        Event::Pushed { head, .. }
            if automations
                .iter()
                .any(|a| a.events.iter().any(|e| e == "pull.updated")) =>
        {
            let rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
                "SELECT p.id,p.title,p.target_branch,b.head_commit_id FROM fullrepo_pull_requests p
                 LEFT JOIN fullrepo_branch_heads b ON b.repository_id=p.repository_id AND b.branch=p.target_branch
                 WHERE p.repository_id=$1 AND p.source_branch=$2 AND p.created_at<=$3
                 AND (p.status='OPEN' OR p.closed_at>$3 OR p.merged_at>$3) ORDER BY p.id",
            ).bind(repo.id).bind(branch).bind(occurred_at).fetch_all(&mut *tx).await?;
            rows.into_iter()
                .map(|(id, title, target_branch, base_commit)| PullContext {
                    id,
                    title,
                    source_branch: branch.into(),
                    target_branch,
                    head_commit: Some(head.clone()),
                    base_commit,
                })
                .collect()
        }
        _ => Vec::new(),
    };

    let at = now();
    for automation in automations {
        if automation
            .path_filter
            .as_ref()
            .is_some_and(|pattern| !changed.iter().any(|path| rules::glob_match(pattern, path)))
        {
            continue;
        }
        if automation.events.iter().any(|event| event == names[0]) {
            for pull in &pulls {
                let dedup = format!("pull:{}:{}", pull.id, head.unwrap_or_default());
                let context = build(&mut tx, &repo, &automation, Some(pull), at).await?;
                queue::insert(
                    &mut tx,
                    &repo,
                    &automation,
                    "event",
                    context,
                    Some((&dedup, branch)),
                    at,
                )
                .await?;
            }
        }
        if names.contains(&"push") && automation.events.iter().any(|event| event == "push") {
            let mut dedup = format!("push:{branch}:{}", head.unwrap_or_default());
            if dedup.len() > 255 {
                dedup = format!("push:{:x}", Sha256::digest(dedup.as_bytes()));
            }
            let context = build(&mut tx, &repo, &automation, None, at).await?;
            queue::insert(
                &mut tx,
                &repo,
                &automation,
                "event",
                context,
                Some((&dedup, branch)),
                at,
            )
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
