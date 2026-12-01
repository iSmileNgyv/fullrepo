//! CommitGraphTest scenarios via the server's branch analysis and v2 fetch endpoints.
mod common;

use common::{v1_client::Client, Server};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};

type Node<'a> = (&'a str, Option<&'a str>, Option<&'a str>);

const SAMPLE: &[Node<'_>] = &[
    ("A", None, None),
    ("B", Some("A"), None),
    ("C", Some("B"), None),
    ("D", Some("B"), None),
    ("M", Some("C"), Some("D")),
    ("E", Some("M"), None),
];

async fn seed(repo: &Client, nodes: &[Node<'_>], head: &str) {
    let commits = nodes
        .iter()
        .enumerate()
        .map(|(i, (id, parent, merge_parent))| {
            json!({"id":id,"parent":parent,"mergeParent":merge_parent,"files":{},
            "timestamp":format!("2026-01-01T00:{:02}:00.000Z", i+1)})
        })
        .collect();
    let (status, body) = repo.push("main", None, head, commits).await;
    assert_eq!(status, 200, "{body}");
}

async fn set_ref(repo: &Client, name: &str, id: &str) {
    let (status, body) = repo
        .send(
            false,
            "POST",
            "/branches",
            Some(json!({"branchName":name,"fromCommitId":id})),
        )
        .await;
    assert_eq!(status, 201, "{body}");
}

async fn analyze(repo: &Client, target: &str, source: &str) -> Value {
    let (status, body) = repo
        .send(
            false,
            "GET",
            &format!("/branches/merge/analyze?targetBranch={target}&sourceBranch={source}"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn fetch(repo: &Client, wants: &str, haves: &[&str]) -> Value {
    let (status, body) = repo
        .send(
            true,
            "POST",
            "/commits/fetch",
            Some(json!({"wants":[wants],"haves":haves})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    body
}

fn ids(body: &Value) -> impl Iterator<Item = &str> {
    body["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
}

#[tokio::test]
async fn reachability_follows_merge_parent() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "reachability").await;
    seed(&repo, SAMPLE, "E").await;
    set_ref(&repo, "side-d", "D").await;
    set_ref(&repo, "side-c", "C").await;
    set_ref(&repo, "same-tip", "E").await;
    assert_eq!(
        ids(&fetch(&repo, "E", &[]).await).collect::<BTreeSet<_>>(),
        BTreeSet::from(["A", "B", "C", "D", "M", "E"])
    );
    assert_eq!(analyze(&repo, "main", "side-d").await["commitsAhead"], 0);
    assert_eq!(analyze(&repo, "side-c", "side-d").await["commitsAhead"], 1);
    assert_eq!(analyze(&repo, "main", "same-tip").await["commitsAhead"], 0);
    server.close().await;
}

#[tokio::test]
async fn merge_base_uses_both_parents() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "merge-bases").await;
    seed(&repo, SAMPLE, "E").await;
    let (status, body) = repo
        .push("unrelated", None, "X", vec![json!({"id":"X","files":{}})])
        .await;
    assert_eq!(status, 200, "{body}");
    for (name, id) in [("side-d", "D"), ("side-c", "C"), ("root-a", "A")] {
        set_ref(&repo, name, id).await;
    }
    assert_eq!(analyze(&repo, "main", "side-d").await["mergeBase"], "D");
    assert_eq!(analyze(&repo, "side-c", "side-d").await["mergeBase"], "B");
    assert!(analyze(&repo, "root-a", "unrelated").await["mergeBase"].is_null());
    server.close().await;
}

#[tokio::test]
async fn criss_cross_picks_newest_best_candidate() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "criss-cross").await;
    let common = [
        ("R", None, None),
        ("P", Some("R"), None),
        ("Q", Some("R"), None),
        ("X", Some("P"), Some("Q")),
    ];
    seed(&repo, &common, "X").await;
    let (status, body) = repo
        .push(
            "other",
            None,
            "Y",
            vec![json!({"id":"Y","parent":"Q","mergeParent":"P","files":{}})],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(analyze(&repo, "main", "other").await["mergeBase"], "Q");
    server.close().await;
}

#[tokio::test]
async fn topo_order_is_ancestors_first_and_prunes_haves() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "topo-order").await;
    seed(&repo, SAMPLE, "E").await;
    let all = fetch(&repo, "E", &[]).await;
    let mut prefix = HashSet::new();
    for item in all["commits"].as_array().unwrap() {
        for parent in ["parent", "mergeParent"]
            .into_iter()
            .filter_map(|key| item[key].as_str())
        {
            assert!(prefix.contains(parent), "{parent} must already be fetched");
        }
        assert!(prefix.insert(item["id"].as_str().unwrap()));
    }
    assert_eq!(prefix.len(), 6);
    for (have, want, expected) in [
        ("C", "E", &["D", "E", "M"][..]),
        ("D", "E", &["C", "E", "M"][..]),
        ("E", "C", &[][..]),
        ("unknown", "E", &["A", "B", "C", "D", "E", "M"][..]),
    ] {
        let body = fetch(&repo, want, &[have]).await;
        assert_eq!(
            ids(&body).collect::<BTreeSet<_>>(),
            expected.iter().copied().collect()
        );
    }
    server.close().await;
}

#[tokio::test]
async fn deep_linear_history_does_not_overflow_the_stack() {
    let server = Server::start().await;
    let repo = Client::setup(&server, "deep-graph").await;
    sqlx::query("WITH payload AS MATERIALIZED (SELECT lo_from_bytea(0,'{}'::bytea) AS oid)
        INSERT INTO fullrepo_commits (repository_id,commit_id,parent_commit_id,branch,created_at,files_json)
        SELECT $1,'c' || i, CASE WHEN i>0 THEN 'c' || (i-1) END,'main',now(),oid
        FROM generate_series(0,199999) i CROSS JOIN payload")
        .bind(repo.id).execute(&server.state.pool).await.unwrap();
    set_ref(&repo, "early", "c100").await;
    set_ref(&repo, "tip", "c199999").await;
    assert_eq!(
        analyze(&repo, "early", "tip").await["commitsAhead"],
        199_899
    );
    let body = fetch(&repo, "c199999", &["c100"]).await;
    assert_eq!(ids(&body).count(), 199_899);
    assert_eq!(ids(&body).next(), Some("c101"));
    server.close().await;
}
