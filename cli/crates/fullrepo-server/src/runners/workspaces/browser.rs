//! Browser of a native session (S4, docs/NATIVE-AGENT.md#browser): Playwright's Chromium on the
//! device, driven through `fr agent`. One endpoint per operation,
//! `POST /api/repositories/{key}/workspaces/{id}/browser/{op}`; the device does the work and keeps
//! large artifacts (full screenshots, logs, bodies) on itself, the server passes bounded answers.
//!
//! Same rules as native commands: the caller's own session on a device they own, `push` access to
//! the repository, and a project for which the device's owner allowed a browser
//! (`fr agent share --allow-browser`). Pages are limited to loopback addresses and the origins the
//! owner listed; the device enforces it.
//!
//! Browser handoff (`handoff`, `handoff_status`): the AI asks the person at the device to take over
//! the browser in a visible window (sign-in, MFA, CAPTCHA). Until they hand it back, the device
//! refuses every other operation (`handoff_active`) and records nothing; the AI learns only whether
//! and when control came back. `close` withdraws the request.

use super::{native::PROFILE, refusal, usable, JOB_SECONDS};
use crate::{
    audit,
    auth::User,
    error::{ApiError, Input, Result},
    repositories::Access,
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    Json,
};
use fullrepo_runner::protocol::tool;
use serde_json::{json, Map, Value};
mod artifact;

/// The operations and the arguments each takes.
const OPERATIONS: [(&str, &[&str]); 11] = [
    (
        "navigate",
        &[
            "url",
            "reload",
            "back",
            "forward",
            "viewport",
            "engine",
            "waitUntil",
            "screenshot",
            "fullPage",
            "format",
        ],
    ),
    (
        "screenshot",
        &[
            "viewport",
            "fullPage",
            "format",
            "selector",
            "role",
            "name",
            "label",
            "placeholder",
            "testId",
            "text",
            "exact",
            "index",
        ],
    ),
    ("inspect", &["mode", "selector", "limit", "maxBytes"]),
    (
        "interact",
        &[
            "action",
            "selector",
            "role",
            "name",
            "label",
            "placeholder",
            "testId",
            "text",
            "exact",
            "index",
            "value",
            "values",
            "key",
            "x",
            "y",
            "ms",
            "state",
            "clickCount",
            "button",
            "screenshot",
        ],
    ),
    ("console", &["after", "levels", "limit"]),
    (
        "network",
        &[
            "after",
            "failedOnly",
            "urlContains",
            "types",
            "limit",
            "headers",
            "bodyOf",
            "maxBytes",
        ],
    ),
    ("close", &[]),
    ("handoff", &["url", "reason", "timeoutSeconds"]),
    ("handoff_status", &["wait"]),
    ("artifact_read", &["artifactId", "offset", "length"]),
    (
        "artifact_upload_notion",
        &["artifactId", "uploadUrl", "authorization"],
    ),
];
/// What changes the browser's state is audited; reading it is not.
const AUDITED: [&str; 5] = ["navigate", "interact", "close", "handoff", "artifact_read"];
/// The longest wait of one `handoff_status`: the answer must come within the job's 25 seconds.
const HANDOFF_WAIT_MAX: u64 = 20;
const MAX_TEXT: usize = 64 * 1024;
/// Room for the answer's text next to the picture in one MCP response.
const TEXT_ROOM: usize = 24 * 1024;

pub(super) async fn operate(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id, op)): Path<(String, String, String)>,
    Input(body): Input<Value>,
) -> Result<Json<Value>> {
    let (_, allowed) = OPERATIONS
        .iter()
        .find(|(name, _)| *name == op)
        .ok_or_else(|| {
            ApiError::new(
                404,
                "not_found",
                "Browser operations: navigate, screenshot, inspect, interact, console, network, close, handoff, handoff_status, artifact_read, artifact_upload_notion",
            )
        })?;
    let fields = check(&op, allowed, body)?;
    let (repo, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    if workspace.profile != PROFILE {
        return Err(ApiError::new(
            409,
            "not_native",
            "The browser runs on a connected device: open a native session (create_workspace with a device and project)",
        ));
    }
    check_device(&state, &workspace, &op).await?;
    if op == "artifact_upload_notion" {
        let result = artifact::upload_notion(&state, &workspace, &fields).await;
        audit::allowed(&state.pool, &user, Some(repo.id), "browser.artifact.upload", &workspace.id,
            json!({"artifactId": fields["artifactId"], "provider":"notion", "success":result.is_ok()})).await;
        return result.map(Json);
    }
    let mut job = Value::Object(fields.clone());
    job["op"] = json!(op);
    job["worktree_id"] = json!(workspace.id);
    // A picture must fit in one MCP answer as Base64, next to its text.
    let limit = state.config.fullrepo.mcp.max_response_bytes;
    job["maxImageBytes"] = json!(limit.saturating_sub(TEXT_ROOM) / 4 * 3);
    // A wait for the handoff to end needs its seconds on top of the usual answer time.
    let wait = fields.get("wait").and_then(Value::as_i64).unwrap_or(0);
    let mut answer = state
        .runners
        .call(
            &workspace.runner_id,
            &workspace.id,
            tool::BROWSER,
            job,
            JOB_SECONDS + wait,
        )
        .await
        .map_err(refusal)?;
    if AUDITED.contains(&op.as_str()) {
        // Typed text may be a secret: only its size is recorded.
        let mut details = json!({"workspaceId":workspace.id,"op":op,"url":answer["url"]});
        if op == "navigate" {
            details["requested"] = fields.get("url").cloned().unwrap_or(Value::Null);
        }
        if op == "handoff" {
            details["requested"] = fields.get("url").cloned().unwrap_or(Value::Null);
            details["reason"] = fields.get("reason").cloned().unwrap_or(Value::Null);
            details["handoffId"] = answer["handoffId"].clone();
            details["origin"] = answer["origin"].clone();
            details["expiresAt"] = answer["expiresAt"].clone();
        }
        if op == "artifact_read" {
            details["artifactId"] = answer["artifactId"].clone();
            details["offset"] = answer["offset"].clone();
            details["nextOffset"] = answer["nextOffset"].clone();
        }
        if op == "interact" {
            details["action"] = fields.get("action").cloned().unwrap_or(Value::Null);
            details["valueBytes"] = json!(fields
                .get("value")
                .and_then(Value::as_str)
                .map_or(0, str::len));
        }
        audit::allowed(
            &state.pool,
            &user,
            Some(repo.id),
            "browser.operate",
            &workspace.id,
            details,
        )
        .await;
    }
    if op != "artifact_read" {
        redact(&mut answer);
    }
    Ok(Json(answer))
}

/// Known argument names with values of a plausible type and size; the device checks the rest.
fn check(op: &str, allowed: &[&str], body: Value) -> Result<Map<String, Value>> {
    let fields = match body {
        Value::Object(fields) => fields,
        Value::Null => Map::new(),
        _ => return Err(ApiError::validation("body", "Send a JSON object")),
    };
    for (name, value) in &fields {
        if !allowed.contains(&name.as_str()) {
            return Err(ApiError::validation(
                name,
                &format!("{op} takes {}", allowed.join(", ")),
            ));
        }
        let fits = match value {
            Value::String(text) => text.len() <= MAX_TEXT && !text.contains('\0'),
            Value::Array(items) => {
                items.len() <= 100
                    && items
                        .iter()
                        .all(|item| item.as_str().is_some_and(|text| text.len() <= 1000))
            }
            Value::Bool(_) | Value::Number(_) | Value::Null => true,
            Value::Object(_) => false,
        };
        if !fits {
            return Err(ApiError::validation(
                name,
                "A string up to 64 KiB, a list of up to 100 strings, a number or a boolean",
            ));
        }
    }
    if let Some(url) = fields.get("url").and_then(Value::as_str) {
        let scheme = url.split(':').next().unwrap_or_default();
        if url.len() > 4096 || !matches!(scheme, "http" | "https") {
            return Err(ApiError::validation(
                "url",
                "An http or https URL, such as http://localhost:5173/",
            ));
        }
    }
    if let Some(engine) = fields.get("engine") {
        if !matches!(engine.as_str(), Some("chromium" | "firefox" | "webkit")) {
            return Err(ApiError::validation(
                "engine",
                "chromium, firefox or webkit",
            ));
        }
    }
    if let Some(reason) = fields.get("reason") {
        if !reason
            .as_str()
            .is_some_and(|text| text.chars().count() <= 300)
        {
            return Err(ApiError::validation(
                "reason",
                "Text up to 300 characters, shown to the person",
            ));
        }
    }
    if let Some(seconds) = fields.get("timeoutSeconds") {
        if !seconds
            .as_u64()
            .is_some_and(|value| (30..=1800).contains(&value))
        {
            return Err(ApiError::validation(
                "timeoutSeconds",
                "Whole seconds from 30 to 1800",
            ));
        }
    }
    if let Some(wait) = fields.get("wait") {
        if !wait.as_u64().is_some_and(|value| value <= HANDOFF_WAIT_MAX) {
            return Err(ApiError::validation("wait", "Whole seconds from 0 to 20"));
        }
    }
    if op == "interact" && !fields.contains_key("action") {
        return Err(ApiError::validation(
            "action",
            "click, hover, focus, fill, type, clear, press, select, check, uncheck, scroll or wait",
        ));
    }
    Ok(fields)
}

/// The device must still share the project with a browser allowed, and run an agent that has one
/// (and, for a handoff, an agent that knows it).
async fn check_device(state: &AppState, workspace: &super::Workspace, op: &str) -> Result<()> {
    let capabilities: Value =
        sqlx::query_scalar("SELECT capabilities FROM fullrepo_runners WHERE id=$1")
            .bind(&workspace.runner_id)
            .fetch_one(&state.pool)
            .await?;
    if !capabilities
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item == tool::BROWSER))
    {
        return Err(ApiError::new(
            409,
            "runner_unsupported",
            "The device's fr agent has no browser yet: update it (fr self-update) and restart it",
        ));
    }
    if op.starts_with("handoff") && !reports(&capabilities, tool::BROWSER_HANDOFF) {
        return Err(ApiError::new(
            409,
            "runner_unsupported",
            "The device's fr agent cannot hand the browser to a person yet (0.8.0 or later): its owner runs fr self-update. Nothing was sent to the device",
        ));
    }
    if op.starts_with("artifact_") && !reports(&capabilities, tool::BROWSER_ARTIFACT) {
        return Err(ApiError::new(
            409,
            "runner_unsupported",
            "Update the agent to read screenshot artifacts",
        ));
    }
    let project = super::super::projects(&capabilities)
        .into_iter()
        .find(|project| Some(&project.name) == workspace.project.as_ref());
    match project {
        None => Err(ApiError::new(
            409,
            "project_missing",
            "The device no longer shares this project",
        )),
        Some(project) if !project.browser => Err(ApiError::new(
            403,
            "not_authorized",
            "The browser is off for this project; the device's owner allows it with fr agent share --allow-browser",
        )),
        Some(_) => Ok(()),
    }
}

fn reports(capabilities: &Value, capability: &str) -> bool {
    capabilities
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item == capability))
}

/// Known credential shapes in the text the page produced (console, bodies, HTML) are replaced, as in
/// logs. The picture is left alone.
fn redact(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let std::borrow::Cow::Owned(clean) = crate::rules::redact_secrets(text) {
                *text = clean;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        Value::Object(fields) => {
            for (name, item) in fields.iter_mut() {
                if name != "image" {
                    redact(item);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_checked_per_operation() {
        let navigate = OPERATIONS[0].1;
        assert!(check(
            "navigate",
            navigate,
            json!({"url":"http://localhost:5173/"})
        )
        .is_ok());
        assert!(check("navigate", navigate, json!({"url":"file:///etc/passwd"})).is_err());
        assert!(check("navigate", navigate, json!({"url":"javascript:alert(1)"})).is_err());
        assert!(check("navigate", navigate, json!({"command":"rm -rf /"})).is_err());
        assert!(check("navigate", navigate, json!({"url":{"x":1}})).is_err());
        let interact = OPERATIONS[3].1;
        assert!(check("interact", interact, json!({"selector":"button"})).is_err());
        assert!(check(
            "interact",
            interact,
            json!({"action":"click","role":"button","name":"Save"})
        )
        .is_ok());
        assert!(check("close", OPERATIONS[6].1, Value::Null).is_ok());
        let handoff = OPERATIONS[7].1;
        assert!(check(
            "handoff",
            handoff,
            json!({"url":"https://app.example/","reason":"Sign in, please","timeoutSeconds":600})
        )
        .is_ok());
        assert!(check("handoff", handoff, Value::Null).is_ok());
        assert!(check("handoff", handoff, json!({"url":"javascript:alert(1)"})).is_err());
        assert!(check("handoff", handoff, json!({"timeoutSeconds":5})).is_err());
        assert!(check("handoff", handoff, json!({"timeoutSeconds":7200})).is_err());
        assert!(check("handoff", handoff, json!({"reason":"x".repeat(301)})).is_err());
        assert!(check("handoff", handoff, json!({"password":"hunter2"})).is_err());
        let status = OPERATIONS[8].1;
        assert!(check("handoff_status", status, json!({"wait":20})).is_ok());
        assert!(check("handoff_status", status, json!({"wait":21})).is_err());
        assert!(check("handoff_status", status, json!({"wait":-1})).is_err());
    }

    #[test]
    fn page_text_is_redacted_but_not_the_picture() {
        let token = format!("ghp_{}", "a".repeat(36));
        let mut answer = json!({"entries":[{"text":format!("token {token}")}],
            "screenshot":{"image":{"data":token.clone()}}});
        redact(&mut answer);
        assert!(!answer["entries"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&token));
        assert_eq!(answer["screenshot"]["image"]["data"], json!(token));
    }
}
