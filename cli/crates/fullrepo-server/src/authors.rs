//! Resolves `authorUid` (Keycloak `sub`) to the user's display name and email in API responses.

use crate::error::Result;
use serde_json::{Map, Value};
use sqlx::PgPool;
use std::collections::{BTreeSet, HashMap};

fn collect<'a>(value: &'a Value, uids: &mut BTreeSet<&'a str>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(uid)) = object.get("authorUid") {
                uids.insert(uid);
            }
            object.values().for_each(|value| collect(value, uids));
        }
        Value::Array(values) => values.iter().for_each(|value| collect(value, uids)),
        _ => {}
    }
}

fn fill(value: &mut Value, users: &HashMap<String, (Option<String>, String)>) {
    match value {
        Value::Object(object) => {
            if let Some((name, email)) = author(object, users) {
                object.insert("authorName".into(), name.into());
                object.insert("authorEmail".into(), email.into());
            }
            object.values_mut().for_each(|value| fill(value, users));
        }
        Value::Array(values) => values.iter_mut().for_each(|value| fill(value, users)),
        _ => {}
    }
}

fn author(
    object: &Map<String, Value>,
    users: &HashMap<String, (Option<String>, String)>,
) -> Option<(String, String)> {
    let (name, email) = users.get(object.get("authorUid")?.as_str()?)?;
    Some((name.clone().unwrap_or_else(|| email.clone()), email.clone()))
}

/// Adds `authorName` and `authorEmail` next to every `authorUid` of a known user (one query).
pub async fn annotate(pool: &PgPool, mut value: Value) -> Result<Value> {
    let mut uids = BTreeSet::new();
    collect(&value, &mut uids);
    if uids.is_empty() {
        return Ok(value);
    }
    let uids: Vec<String> = uids.into_iter().map(str::to_owned).collect();
    let users: HashMap<_, _> = sqlx::query_as::<_, (String, Option<String>, String)>(
        "SELECT user_uid, display_name, email FROM fullrepo_users WHERE user_uid = ANY($1)",
    )
    .bind(&uids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|(uid, name, email)| (uid, (name.filter(|n| !n.trim().is_empty()), email)))
    .collect();
    fill(&mut value, &users);
    Ok(value)
}
