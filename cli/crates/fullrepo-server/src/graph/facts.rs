//! Per-blob facts store (`fullrepo_graph_facts`) and the database-backed builder source.

use super::{
    build::{Control, FactState, Source},
    model::{BlobFacts, Lang, EXTRACTOR_VERSION},
};
use crate::{auth::now, AppState};
use sqlx::PgPool;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

const EXTRACT_BATCH: usize = 100;
const HASH_BATCH: usize = 1000;

pub(crate) struct DbSource<'a> {
    pub state: &'a AppState,
    pub repo: i64,
    pub control: &'a Control,
}

fn encode(facts: &BlobFacts) -> anyhow::Result<Vec<u8>> {
    Ok(zstd::encode_all(serde_json::to_vec(facts)?.as_slice(), 3)?)
}

fn decode(data: &[u8]) -> anyhow::Result<BlobFacts> {
    Ok(serde_json::from_slice(&zstd::decode_all(data)?)?)
}

async fn store(pool: &PgPool, blob: i64, lang: Lang, data: &[u8]) -> anyhow::Result<()> {
    // GC may delete the blob in the meantime: then there is nothing to store.
    sqlx::query(
        "INSERT INTO fullrepo_graph_facts (blob_id,lang,version,data,created_at)
         SELECT id,$2,$3,$4,$5 FROM fullrepo_blobs WHERE id=$1 FOR KEY SHARE
         ON CONFLICT (blob_id,lang) DO UPDATE
         SET version=EXCLUDED.version,data=EXCLUDED.data,created_at=EXCLUDED.created_at",
    )
    .bind(blob)
    .bind(lang.as_str())
    .bind(EXTRACTOR_VERSION)
    .bind(data)
    .bind(now())
    .execute(pool)
    .await?;
    Ok(())
}

impl Source for DbSource<'_> {
    /// Facts with the current extractor version are decoded; otherwise the indexed text is analyzed
    /// and stored. Storage files are never read.
    async fn facts(
        &self,
        wanted: &[(String, Lang)],
    ) -> anyhow::Result<HashMap<(String, Lang), FactState>> {
        let pool = &self.state.pool;
        let hashes: Vec<&str> = wanted
            .iter()
            .map(|(hash, _)| hash.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut blobs: HashMap<String, (i64, String)> = HashMap::new();
        for chunk in hashes.chunks(HASH_BATCH) {
            let rows: Vec<(i64, String, String)> = sqlx::query_as(
                "SELECT blob_id,hash,status FROM fullrepo_search_blobs
                 WHERE repository_id=$1 AND hash=ANY($2)",
            )
            .bind(self.repo)
            .bind(chunk)
            .fetch_all(pool)
            .await?;
            blobs.extend(
                rows.into_iter()
                    .map(|(id, hash, status)| (hash, (id, status))),
            );
        }
        let mut result = HashMap::new();
        // (blob id, language) -> keys waiting for facts
        let mut text: HashMap<(i64, Lang), Vec<(String, Lang)>> = HashMap::new();
        for (hash, lang) in wanted {
            match blobs.get(hash) {
                None => {
                    result.insert((hash.clone(), *lang), FactState::Pending);
                }
                Some((_, status)) if status != "text" => {
                    result.insert((hash.clone(), *lang), FactState::Skipped);
                }
                Some((id, _)) => text
                    .entry((*id, *lang))
                    .or_default()
                    .push((hash.clone(), *lang)),
            }
        }
        let ids: Vec<i64> = text
            .keys()
            .map(|(id, _)| *id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        for chunk in ids.chunks(HASH_BATCH) {
            let rows: Vec<(i64, String, Vec<u8>)> = sqlx::query_as(
                "SELECT blob_id,lang,data FROM fullrepo_graph_facts WHERE blob_id=ANY($1) AND version=$2",
            )
            .bind(chunk)
            .bind(EXTRACTOR_VERSION)
            .fetch_all(pool)
            .await?;
            for (id, lang, data) in rows {
                let Some(lang) = Lang::ALL
                    .into_iter()
                    .find(|candidate| candidate.as_str() == lang)
                else {
                    continue;
                };
                let Some(keys) = text.get(&(id, lang)) else {
                    continue;
                };
                // A damaged row is extracted again below.
                if let Ok(facts) = decode(&data) {
                    let facts = Arc::new(facts);
                    for key in keys {
                        result.insert(key.clone(), FactState::Ready(Arc::clone(&facts)));
                    }
                }
            }
        }
        let missing: Vec<(i64, Lang)> = text
            .iter()
            .filter(|(_, keys)| !keys.iter().all(|key| result.contains_key(key)))
            .map(|(key, _)| *key)
            .collect();
        for chunk in missing.chunks(EXTRACT_BATCH) {
            self.control.check()?;
            let ids: Vec<i64> = chunk.iter().map(|(id, _)| *id).collect();
            let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
                "SELECT blob_id,content FROM fullrepo_search_blobs WHERE blob_id=ANY($1) AND status='text'",
            )
            .bind(&ids)
            .fetch_all(pool)
            .await?;
            let contents: HashMap<i64, String> = rows
                .into_iter()
                .filter_map(|(id, content)| Some((id, content?)))
                .collect();
            for &(id, lang) in chunk {
                self.control.check()?;
                let keys = &text[&(id, lang)];
                let Some(content) = contents.get(&id).cloned() else {
                    for key in keys {
                        result.insert(key.clone(), FactState::Skipped);
                    }
                    continue;
                };
                let (facts, data) = tokio::task::spawn_blocking(move || {
                    let facts = super::lang::extract(lang, &content);
                    let data = encode(&facts);
                    (facts, data)
                })
                .await?;
                store(pool, id, lang, &data?).await?;
                let facts = Arc::new(facts);
                for key in keys {
                    result.insert(key.clone(), FactState::Ready(Arc::clone(&facts)));
                }
            }
        }
        Ok(result)
    }

    async fn configs(&self, hashes: &[String]) -> anyhow::Result<HashMap<String, String>> {
        let mut result = HashMap::new();
        for chunk in hashes.chunks(HASH_BATCH) {
            let rows: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT hash,content FROM fullrepo_search_blobs
                 WHERE repository_id=$1 AND hash=ANY($2) AND status='text'",
            )
            .bind(self.repo)
            .bind(chunk)
            .fetch_all(&self.state.pool)
            .await?;
            result.extend(
                rows.into_iter()
                    .filter_map(|(hash, text)| Some((hash, text?))),
            );
        }
        Ok(result)
    }
}
