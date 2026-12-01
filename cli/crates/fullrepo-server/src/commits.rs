use crate::{
    auth::now,
    error::{ApiError, Result},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    #[serde(default, deserialize_with = "nullable_id")]
    pub id: String,
    pub parent: Option<String>,
    pub merge_parent: Option<String>,
    pub message: Option<String>,
    pub timestamp: Option<String>,
    pub author_uid: Option<String>,
    pub branch: Option<String>,
    #[serde(default, deserialize_with = "nullable_files")]
    pub files: BTreeMap<String, Option<String>>,
    #[serde(skip)]
    pub created_at: Option<chrono::NaiveDateTime>,
}

fn nullable_id<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<String, D::Error> {
    Ok(Option::deserialize(input)?.unwrap_or_default())
}

fn nullable_files<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<BTreeMap<String, Option<String>>, D::Error> {
    Ok(Option::deserialize(input)?.unwrap_or_default())
}

impl Snapshot {
    pub fn parents(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.parent
            .as_deref()
            .into_iter()
            .chain(self.merge_parent.as_deref())
            .filter(|id| !id.trim().is_empty())
    }
}

#[derive(sqlx::FromRow)]
pub struct Stored {
    pub commit_id: String,
    pub parent_commit_id: Option<String>,
    pub merge_parent_commit_id: Option<String>,
    pub timestamp: Option<String>,
    pub message: Option<String>,
    pub author_uid: Option<String>,
    pub branch: String,
    pub files: String,
    pub created_at: chrono::NaiveDateTime,
}

impl Stored {
    pub fn snapshot(self) -> Result<Snapshot> {
        let files = if self.files.trim().is_empty() {
            BTreeMap::new()
        } else {
            serde_json::from_str(&self.files).map_err(ApiError::internal)?
        };
        Ok(Snapshot {
            id: self.commit_id,
            parent: self.parent_commit_id.filter(|id| !id.trim().is_empty()),
            merge_parent: self
                .merge_parent_commit_id
                .filter(|id| !id.trim().is_empty()),
            message: self.message,
            timestamp: self.timestamp,
            author_uid: self.author_uid,
            branch: Some(self.branch),
            files,
            created_at: Some(self.created_at),
        })
    }
}

pub const SELECT: &str =
    "SELECT commit_id,parent_commit_id,merge_parent_commit_id,timestamp,message,author_uid,branch,created_at,
    convert_from(lo_get(files_json),'UTF8') AS files FROM fullrepo_commits";

pub async fn save(
    connection: &mut PgConnection,
    repo: i64,
    branch: &str,
    commits: &[Snapshot],
) -> Result<()> {
    for chunk in commits.chunks(500) {
        let files = chunk
            .iter()
            .map(|commit| serde_json::to_vec(&commit.files))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(ApiError::internal)?;
        let created = now();
        let mut query = QueryBuilder::<Postgres>::new("INSERT INTO fullrepo_commits
            (repository_id,commit_id,parent_commit_id,merge_parent_commit_id,timestamp,message,author_uid,branch,created_at,files_json) ");
        query.push_values(chunk.iter().zip(files), |mut row, (commit, files)| {
            row.push_bind(repo)
                .push_bind(&commit.id)
                .push_bind(&commit.parent)
                .push_bind(&commit.merge_parent)
                .push_bind(&commit.timestamp)
                .push_bind(&commit.message)
                .push_bind(&commit.author_uid)
                .push_bind(commit.branch.as_deref().unwrap_or(branch))
                .push_bind(created)
                .push("lo_from_bytea(0,")
                .push_bind_unseparated(files)
                .push_unseparated(")");
        });
        query.build().execute(&mut *connection).await?;
    }
    Ok(())
}

pub async fn head(
    connection: &mut PgConnection,
    repo: i64,
    branch: &str,
) -> Result<Option<String>> {
    let head: Option<Option<String>> = sqlx::query_scalar(
        "SELECT head_commit_id FROM fullrepo_branch_heads WHERE repository_id=$1 AND branch=$2 FOR UPDATE")
        .bind(repo).bind(branch).fetch_optional(connection).await?;
    Ok(head.flatten().filter(|id| !id.trim().is_empty()))
}

pub async fn set_head(
    connection: &mut PgConnection,
    repo: i64,
    branch: &str,
    head: Option<&str>,
) -> Result<()> {
    sqlx::query("INSERT INTO fullrepo_branch_heads (repository_id,branch,head_commit_id,updated_at) VALUES ($1,$2,$3,$4)
        ON CONFLICT (repository_id,branch) DO UPDATE SET head_commit_id=excluded.head_commit_id,updated_at=excluded.updated_at")
        .bind(repo).bind(branch).bind(head).bind(now()).execute(connection).await?;
    Ok(())
}

struct Node {
    parent: Option<String>,
    merge: Option<String>,
    time: i64,
}

#[derive(Default)]
pub struct Graph {
    nodes: HashMap<String, Node>,
}

impl Graph {
    pub async fn load(connection: &mut PgConnection, repo: i64) -> Result<Self> {
        let rows = sqlx::query_as::<_, (String,Option<String>,Option<String>,Option<String>)>(
            "SELECT commit_id,parent_commit_id,merge_parent_commit_id,timestamp FROM fullrepo_commits WHERE repository_id=$1")
            .bind(repo).fetch_all(connection).await?;
        let mut graph = Self::default();
        for (id, parent, merge, time) in rows {
            graph.put(id, parent, merge, time.as_deref());
        }
        Ok(graph)
    }

    pub fn put(
        &mut self,
        id: String,
        parent: Option<String>,
        merge: Option<String>,
        time: Option<&str>,
    ) {
        self.nodes.insert(
            id,
            Node {
                parent,
                merge,
                time: time.map_or(0, fullrepo_core::commit::timestamp_millis),
            },
        );
    }

    pub fn insert(&mut self, id: String, parent: Option<String>, merge: Option<String>) {
        self.put(id, parent, merge, None);
    }

    pub fn contains(&self, id: &str) -> bool {
        self.nodes.contains_key(id)
    }

    fn parents(&self, id: &str) -> impl DoubleEndedIterator<Item = &str> {
        self.nodes.get(id).into_iter().flat_map(|node| {
            node.parent
                .as_deref()
                .into_iter()
                .chain(node.merge.as_deref())
        })
    }

    pub fn distance(&self, target: &str, source: &str) -> (usize, usize) {
        let target = self.ancestors([target]);
        let source = self.ancestors([source]);
        (
            source.difference(&target).count(),
            target.difference(&source).count(),
        )
    }

    pub fn merge_base<'a>(&'a self, target: &'a str, source: &'a str) -> Option<&'a str> {
        if target == source {
            return Some(target);
        }
        let target = self.ancestors([target]);
        let source = self.ancestors([source]);
        let common: HashSet<&str> = target.intersection(&source).copied().collect();
        let dominated: HashSet<_> = common
            .iter()
            .flat_map(|id| self.parents(id))
            .filter(|parent| common.contains(parent))
            .collect();
        common.difference(&dominated).copied().min_by_key(|id| {
            (
                std::cmp::Reverse(self.nodes.get(*id).map_or(0, |node| node.time)),
                *id,
            )
        })
    }

    /// First-parent chain starting at `from` (newest first), stopping before any id in `stop`.
    pub fn first_parent_chain(&self, from: &str, stop: &HashSet<&str>) -> Vec<String> {
        let mut chain = Vec::new();
        let mut next = Some(from);
        while let Some(id) = next.filter(|id| !stop.contains(id) && self.contains(id)) {
            chain.push(id.to_owned());
            next = self.nodes.get(id).and_then(|node| node.parent.as_deref());
        }
        chain
    }

    pub fn ancestors<'a>(&'a self, start: impl IntoIterator<Item = &'a str>) -> HashSet<&'a str> {
        let mut pending: Vec<_> = start.into_iter().collect();
        let mut visited = HashSet::new();
        while let Some(id) = pending.pop() {
            if self.contains(id) && visited.insert(id) {
                pending.extend(self.parents(id));
            }
        }
        visited
    }

    pub fn topo_missing<'a>(&'a self, wants: &'a [String], haves: &'a [String]) -> Vec<&'a str> {
        let mut visited = self.ancestors(haves.iter().map(String::as_str));
        let mut result = Vec::new();
        let mut pending: Vec<_> = wants.iter().rev().map(|id| (id.as_str(), false)).collect();
        while let Some((id, expanded)) = pending.pop() {
            if expanded {
                result.push(id);
            } else if self.contains(id) && visited.insert(id) {
                pending.push((id, true));
                pending.extend(self.parents(id).rev().map(|parent| (parent, false)));
            }
        }
        result
    }
}
