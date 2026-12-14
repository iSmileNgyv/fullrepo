//! O2/O3: several workspace files in one call (docs/optimization/O2-O3-REPORT.md).
//!
//! `read`: up to [`MAX_READS`] files, line ranges or (native) byte ranges through the runner's
//! existing `fs.read_many`, `fs.hash` and `fs.read_range`, within a byte budget.
//!
//! `apply`: up to [`MAX_OPERATIONS`] file changes. Everything is checked first (paths, overlaps,
//! permissions, the device's capabilities, every file's current hash, every edit and patch), and
//! nothing is changed if anything fails. Then the operations run in order, each one a
//! compare-and-swap on the runner (`fs.write`, `fs.delete`, `fs.move` with the hash just checked),
//! so a file someone changed after the check is never overwritten. This is **not atomic**: a
//! failure stops at that operation and the answer names exactly what was applied and what was
//! not; nothing is rolled back and nothing is retried. An operation whose answer never came is
//! checked by reading its hash, never by sending it again.

use super::{
    apply_edits, check_key, native, patch, refusal, source, usable, workspace_path, Edit,
    Workspace, JOB_SECONDS,
};
use crate::{
    audit,
    auth::{now, User},
    error::{ApiError, Input, Result},
    repositories::Access,
    AppState,
};
use axum::{
    extract::{Extension, Path, State},
    Json,
};
use fullrepo_runner::protocol::{sha256_hex, tool, JobError, BATCH_BYTES, MAX_FILE_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};

const MAX_READS: usize = 20;
const DEFAULT_READ_BYTES: usize = 100_000;
/// A byte range as `read_workspace_file_range` allows it.
const MAX_RANGE_BYTES: u64 = 128 * 1024;
const MAX_OPERATIONS: usize = 50;
const MAX_EDITS: usize = 100;
/// Content, edits and patches of one request together.
const MAX_REQUEST_BYTES: usize = BATCH_BYTES;
/// The whole call stays inside the MCP call timeout (30 s), so its answer always arrives.
const CALL_SECONDS: u64 = 26;
/// Kept free for checking an operation whose answer did not come.
const PROBE_SECONDS: i64 = 4;
/// An unfinished request with the same key is reported as in progress this long, then as unknown.
const IN_PROGRESS_MINUTES: i64 = 10;

/// Seconds left for runner calls of this request.
struct Clock(Instant);

impl Clock {
    fn start() -> Self {
        Self(Instant::now() + Duration::from_secs(CALL_SECONDS))
    }

    fn left(&self) -> i64 {
        self.0.saturating_duration_since(Instant::now()).as_secs() as i64
    }

    /// For a runner call that may take its whole job time, with `reserve` kept back.
    fn call(&self, reserve: i64) -> Option<i64> {
        let left = self.left() - reserve;
        (left >= 1).then_some(left.min(JOB_SECONDS))
    }
}

fn code(error: JobError) -> (&'static str, String) {
    let error = refusal(error);
    (error.code(), error.message().to_owned())
}

/// What is at a path, from `fs.hash`: nothing, a regular file, or something else (link, folder).
#[derive(Clone)]
enum Found {
    Missing,
    File { hash: String, size: u64 },
    Other(String),
}

async fn hashes(
    state: &AppState,
    workspace: &Workspace,
    paths: &BTreeSet<String>,
    seconds: i64,
) -> Result<HashMap<String, Found>> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let answer = state
        .runners
        .call(
            &workspace.runner_id,
            &workspace.id,
            tool::HASH,
            json!({"worktree_id":workspace.id,"paths":paths}),
            seconds,
        )
        .await
        .map_err(refusal)?;
    Ok(paths
        .iter()
        .map(|path| {
            let item = &answer["files"][path];
            let found = match (item["sha256"].as_str(), item["type"].as_str()) {
                _ if item.is_null() => Found::Missing,
                (Some(hash), _) => Found::File {
                    hash: hash.to_owned(),
                    size: item["size"].as_u64().unwrap_or(0),
                },
                (None, kind) => Found::Other(kind.unwrap_or("other").to_owned()),
            };
            (path.clone(), found)
        })
        .collect())
}

/// Why a non-file at `path` refuses an operation.
fn not_a_file(kind: &str) -> (&'static str, String) {
    if kind == "symlink" {
        (
            "symlink_refused",
            "A symbolic link is at this path or on the way to it; links are not followed".into(),
        )
    } else {
        (
            "not_a_file",
            format!("Not a regular file (a {kind} is at this path or on the way to it)"),
        )
    }
}

fn is_native(workspace: &Workspace) -> bool {
    workspace.profile == native::PROFILE
}

// ---------------------------------------------------------------------------------- read

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReadItem {
    path: String,
    start_line: Option<usize>,
    end_line: Option<usize>,
    /// Native sessions: a byte range, as `read_workspace_file_range`.
    offset: Option<u64>,
    length: Option<u64>,
    /// The hash the caller already has: `unchanged`, no content.
    known_hash: Option<String>,
}

impl ReadItem {
    fn ranged(&self) -> bool {
        self.offset.is_some() || self.length.is_some()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Reads {
    files: Vec<ReadItem>,
    max_bytes: Option<usize>,
}

fn check_reads(reads: &Reads, max: usize) -> Result<usize> {
    if reads.files.is_empty() || reads.files.len() > MAX_READS {
        return Err(ApiError::validation(
            "files",
            &format!("Use 1 to {MAX_READS} files"),
        ));
    }
    for item in &reads.files {
        workspace_path(&item.path)?;
        if item.ranged() && (item.start_line.is_some() || item.end_line.is_some()) {
            return Err(ApiError::validation(
                "files",
                "Use either startLine/endLine or offset/length",
            ));
        }
        if item.start_line == Some(0)
            || item.end_line == Some(0)
            || item
                .start_line
                .zip(item.end_line)
                .is_some_and(|(start, end)| end < start)
        {
            return Err(ApiError::validation("files", "Invalid line range"));
        }
        if item
            .length
            .is_some_and(|length| !(1..=MAX_RANGE_BYTES).contains(&length))
        {
            return Err(ApiError::validation(
                "files.length",
                "Use 1 to 131072 bytes",
            ));
        }
    }
    let bytes = reads.max_bytes.unwrap_or(DEFAULT_READ_BYTES.min(max));
    if !(1_000..=max).contains(&bytes) {
        return Err(ApiError::validation(
            "maxBytes",
            &format!("Use 1000 to {max} bytes"),
        ));
    }
    Ok(bytes)
}

/// Several files of a workspace in one answer, in the order asked. A file that cannot be read
/// carries its error and does not fail the others; content stops at `maxBytes` in total, at a
/// whole line, and the rest is `omitted`.
pub(super) async fn read(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(reads): Input<Reads>,
) -> Result<Json<Value>> {
    // Room for the per-item header lines of the MCP text.
    let max = state.config.fullrepo.mcp.max_response_bytes;
    let mut budget = check_reads(&reads, max.saturating_sub(4096).max(1000))?;
    let (_, workspace) = usable(&state, &user, &key, &id, Access::Read).await?;
    let native = is_native(&workspace);
    // Files the caller already has are only hashed, not read.
    let known: BTreeSet<String> = reads
        .files
        .iter()
        .filter(|item| item.known_hash.is_some())
        .map(|item| item.path.clone())
        .collect();
    let current = hashes(&state, &workspace, &known, JOB_SECONDS).await?;
    let unchanged = |item: &ReadItem| match (current.get(&item.path), &item.known_hash) {
        (Some(Found::File { hash, .. }), Some(known)) => known == hash,
        _ => false,
    };
    let whole: Vec<String> = reads
        .files
        .iter()
        .filter(|item| !item.ranged() && !unchanged(item))
        .map(|item| item.path.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let contents: HashMap<&String, source::FileRead> = whole
        .iter()
        .zip(source::read_each(&state, &workspace, &whole, JOB_SECONDS).await?)
        .collect();
    let mut results = Vec::with_capacity(reads.files.len());
    let mut omitted = Vec::new();
    let mut used = 0usize;
    for item in &reads.files {
        let mut result = json!({"path":item.path});
        if unchanged(item) {
            result["status"] = json!("unchanged");
            result["hash"] = json!(item.known_hash);
            results.push(result);
            continue;
        }
        if budget == 0 {
            result["status"] = json!("omitted");
            omitted.push(item.path.clone());
            results.push(result);
            continue;
        }
        if item.ranged() {
            if !native {
                result["status"] = json!("error");
                result["error"] = json!("not_native");
                result["message"] =
                    json!("Byte ranges are for native sessions; use startLine/endLine");
                results.push(result);
                continue;
            }
            let wanted = item.length.unwrap_or(64 * 1024);
            let length = wanted.min(budget as u64);
            let job = json!({"worktree_id":id,"path":item.path,"offset":item.offset.unwrap_or(0),
                "length":length,"whole_hash":true});
            match state
                .runners
                .call(
                    &workspace.runner_id,
                    &id,
                    tool::READ_RANGE,
                    job,
                    JOB_SECONDS,
                )
                .await
            {
                Err(error) => {
                    let (code, message) = code(error);
                    result["status"] = json!("error");
                    result["error"] = json!(code);
                    result["message"] = json!(message);
                }
                Ok(answer) => {
                    let part = native::content(answer);
                    result["status"] = json!("ok");
                    for field in ["offset", "length", "size", "eof", "encoding"] {
                        result[field] = part[field].clone();
                    }
                    result["hash"] = part["sha256"].clone();
                    let text = part["text"].as_str().or(part["content"].as_str());
                    let shown = text.map_or(0, str::len);
                    result["content"] = json!(text);
                    if length < wanted && part["eof"] != true {
                        result["truncated"] = json!(true);
                    }
                    used += shown;
                    budget = budget.saturating_sub(shown.max(1));
                }
            }
            results.push(result);
            continue;
        }
        let (bytes, hash) = match contents.get(&item.path) {
            Some(Ok(read)) => read,
            Some(Err(error)) => {
                let (code, message) = code(error.clone());
                result["status"] = json!("error");
                result["error"] = json!(code);
                result["message"] = json!(message);
                results.push(result);
                continue;
            }
            None => unreachable!("every whole item was read"),
        };
        result["hash"] = json!(hash);
        result["size"] = json!(bytes.len());
        let Some(text) = std::str::from_utf8(bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
        else {
            result["status"] = json!("ok");
            result["binary"] = json!(true);
            result["message"] = json!("A binary file: read_workspace_file with encoding base64");
            results.push(result);
            continue;
        };
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let start = item.start_line.unwrap_or(1);
        let mut end = item.end_line.unwrap_or(lines.len()).min(lines.len());
        let mut content = lines.get(start - 1..end).unwrap_or_default().concat();
        if content.len() > budget {
            // Cut at the last whole line that fits; the caller continues from endLine + 1. Later
            // items are omitted so that the answer stays in request order.
            let cut = content[..content.floor_char_boundary(budget)]
                .rfind('\n')
                .map_or(0, |at| at + 1);
            budget = 0;
            if cut == 0 {
                result["status"] = json!("omitted");
                omitted.push(item.path.clone());
                results.push(result);
                continue;
            }
            end = start + content[..cut].matches('\n').count() - 1;
            content.truncate(cut);
            result["truncated"] = json!(true);
        } else {
            budget -= content.len();
        }
        used += content.len();
        result["status"] = json!("ok");
        result["startLine"] = json!(start);
        result["endLine"] = json!(end);
        result["totalLines"] = json!(lines.len());
        result["content"] = json!(content);
        results.push(result);
    }
    let truncated = !omitted.is_empty() || results.iter().any(|item| item["truncated"] == true);
    Ok(Json(
        json!({"workspaceId":id,"files":results,"bytes":used,"truncated":truncated,"omitted":omitted}),
    ))
}

// ---------------------------------------------------------------------------------- apply

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Operation {
    op: String,
    path: String,
    /// `move`: the new path, which must not exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    /// `create` and `write`: the whole new text.
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edits: Option<Vec<Edit>>,
    /// `patch`: a unified diff of this one file.
    #[serde(skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_hash: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Changes {
    operations: Vec<Operation>,
    dry_run: Option<bool>,
    idempotency_key: Option<String>,
}

const OPS: [&str; 6] = ["create", "write", "edit", "patch", "delete", "move"];

/// The request alone: operation shapes, paths, sizes and operations that contradict each other.
fn check_changes(changes: &Changes) -> Result<()> {
    let operations = &changes.operations;
    if operations.is_empty() || operations.len() > MAX_OPERATIONS {
        return Err(ApiError::validation(
            "operations",
            &format!("Use 1 to {MAX_OPERATIONS} operations"),
        ));
    }
    check_key(changes.idempotency_key.as_deref())?;
    let mut bytes = 0usize;
    // Every path an operation touches, with the operation's number (1-based).
    let mut touched: Vec<(String, usize)> = Vec::new();
    for (index, operation) in operations.iter().enumerate() {
        let number = index + 1;
        let field = |name: &str| format!("operations[{index}].{name}");
        let invalid = |name: &str, message: &str| ApiError::validation(&field(name), message);
        if !OPS.contains(&operation.op.as_str()) {
            return Err(invalid(
                "op",
                "Use create, write, edit, patch, delete or move",
            ));
        }
        workspace_path(&operation.path)?;
        let op = operation.op.as_str();
        let allowed: &[&str] = match op {
            "create" => &["content"],
            "write" => &["content", "expectedHash"],
            "edit" => &["edits", "expectedHash"],
            "patch" => &["patch", "expectedHash"],
            "delete" => &["expectedHash"],
            _ => &["to", "expectedHash"],
        };
        let given = [
            ("to", operation.to.is_some()),
            ("content", operation.content.is_some()),
            ("edits", operation.edits.is_some()),
            ("patch", operation.patch.is_some()),
            ("expectedHash", operation.expected_hash.is_some()),
        ];
        for (name, present) in given {
            if present && !allowed.contains(&name) {
                return Err(invalid(name, &format!("Not used by {op}")));
            }
        }
        // Replacing, deleting or moving a file needs the hash it was read with: never blind.
        let required: &[&str] = match op {
            "create" => &["content"],
            "write" => &["content", "expectedHash"],
            "edit" => &["edits"],
            "patch" => &["patch"],
            "delete" => &["expectedHash"],
            _ => &["to", "expectedHash"],
        };
        for name in required {
            if !given
                .iter()
                .any(|(given, present)| given == name && *present)
            {
                return Err(invalid(name, &format!("Required for {op}")));
            }
        }
        if operation
            .expected_hash
            .as_ref()
            .is_some_and(|hash| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid(
                "expectedHash",
                "A SHA-256 hash from a read (64 hex digits)",
            ));
        }
        if let Some(content) = &operation.content {
            if content.len() > MAX_FILE_BYTES {
                return Err(ApiError::new(
                    400,
                    "file_too_large",
                    format!("Operation {number}: a file may have at most {MAX_FILE_BYTES} bytes"),
                ));
            }
            bytes += content.len();
        }
        if let Some(edits) = &operation.edits {
            if edits.is_empty() || edits.len() > MAX_EDITS {
                return Err(invalid("edits", &format!("Use 1 to {MAX_EDITS} edits")));
            }
            if edits.iter().any(|edit| edit.old_text.is_empty()) {
                return Err(invalid("edits.oldText", "Must not be empty"));
            }
            bytes += edits
                .iter()
                .map(|edit| edit.old_text.len() + edit.new_text.len())
                .sum::<usize>();
        }
        if let Some(patch) = &operation.patch {
            if patch.is_empty() {
                return Err(invalid("patch", "Must not be empty"));
            }
            bytes += patch.len();
        }
        if let Some(to) = &operation.to {
            workspace_path(to)?;
            touched.push((to.clone(), number));
        }
        touched.push((operation.path.clone(), number));
    }
    if bytes > MAX_REQUEST_BYTES {
        return Err(ApiError::validation(
            "operations",
            &format!("Content, edits and patches may have at most {MAX_REQUEST_BYTES} bytes in total: split the change"),
        ));
    }
    // One operation per file, and no file inside another's path. Compared without case: on a
    // case-insensitive file system (macOS) `A.txt` and `a.txt` are one file.
    let folded: Vec<(String, usize)> = touched
        .iter()
        .map(|(path, number)| (path.to_lowercase(), *number))
        .collect();
    for (at, (path, number)) in folded.iter().enumerate() {
        for (other, other_number) in &folded[at + 1..] {
            let nested = |outer: &str, inner: &str| {
                inner
                    .strip_prefix(outer)
                    .is_some_and(|rest| rest.starts_with('/'))
            };
            if path == other || nested(path, other) || nested(other, path) {
                let (first, second) = (number.min(other_number), number.max(other_number));
                let message = if first == second {
                    format!("Operation {first} moves a file onto or into its own path")
                } else {
                    format!(
                        "Operations {first} and {second} touch the same file or one is inside the other's path: one operation per file"
                    )
                };
                return Err(ApiError::new(400, "conflicting_operations", message));
            }
        }
    }
    Ok(())
}

/// The text and hash of each file an edit or patch changes, or why it cannot be used.
type Texts = HashMap<String, std::result::Result<(String, String), (&'static str, String)>>;

/// One operation after the checks: what it expects, what it will write, or why it cannot run.
struct Planned {
    /// For the runner's compare-and-swap: the hash the file has now (`""`: must not exist).
    base: Option<String>,
    content: Option<String>,
    /// The file's hash afterwards (`None`: no file afterwards, a delete).
    hash: Option<String>,
    size: Option<u64>,
    refused: Option<(&'static str, String)>,
    current: Option<String>,
}

impl Planned {
    fn refused(code: &'static str, message: impl Into<String>, current: Option<&Found>) -> Self {
        Self {
            base: None,
            content: None,
            hash: None,
            size: None,
            refused: Some((code, message.into())),
            current: match current {
                Some(Found::File { hash, .. }) => Some(hash.clone()),
                _ => None,
            },
        }
    }

    fn writes(base: &str, content: String) -> Self {
        Self {
            base: Some(base.to_owned()),
            hash: Some(sha256_hex(content.as_bytes())),
            size: Some(content.len() as u64),
            content: Some(content),
            refused: None,
            current: None,
        }
    }
}

fn changed(hash: &str) -> (&'static str, String) {
    (
        "conflict",
        format!("The file changed since it was read: its hash is {hash}; read it again"),
    )
}

/// Checks one operation against what is in the workspace now.
fn plan(operation: &Operation, found: &HashMap<String, Found>, texts: &Texts) -> Planned {
    let at = |path: &str| found.get(path).cloned().unwrap_or(Found::Missing);
    let here = at(&operation.path);
    let refuse =
        |(code, message): (&'static str, String)| Planned::refused(code, message, Some(&here));
    match (operation.op.as_str(), &here) {
        (_, Found::Other(kind)) => refuse(not_a_file(kind)),
        ("create", Found::Missing) => {
            Planned::writes("", operation.content.clone().unwrap_or_default())
        }
        ("create", Found::File { hash, .. }) => refuse((
            "already_exists",
            format!("The file exists (hash {hash}): use write with its expectedHash to replace it"),
        )),
        (_, Found::Missing) => refuse((
            "file_not_found",
            if operation.op == "write" {
                "No such file: use create for a new file".into()
            } else {
                "No such file".into()
            },
        )),
        (op, Found::File { hash, size }) => {
            if operation
                .expected_hash
                .as_ref()
                .is_some_and(|expected| expected != hash)
            {
                return refuse(changed(hash));
            }
            match op {
                "write" => Planned::writes(hash, operation.content.clone().unwrap_or_default()),
                "delete" => Planned {
                    base: Some(hash.clone()),
                    content: None,
                    hash: None,
                    size: None,
                    refused: None,
                    current: None,
                },
                "move" => {
                    let to = operation.to.as_deref().unwrap_or_default();
                    match at(to) {
                        Found::Missing => Planned {
                            base: Some(hash.clone()),
                            content: None,
                            hash: Some(hash.clone()),
                            size: Some(*size),
                            refused: None,
                            current: None,
                        },
                        Found::File { hash: theirs, .. } => refuse((
                            "already_exists",
                            format!("{to} exists (hash {theirs}): a move never replaces a file"),
                        )),
                        Found::Other(kind) => refuse((
                            "already_exists",
                            format!("{to}: a {kind} is at the destination or on the way to it"),
                        )),
                    }
                }
                // edit, patch: the text read in the same check.
                _ => {
                    let (text, read_hash) = match texts.get(&operation.path) {
                        Some(Ok(read)) => read.clone(),
                        Some(Err(error)) => return refuse(error.clone()),
                        None => return refuse(("runner_error", "The file was not read".into())),
                    };
                    // Changed between hashing and reading: nothing is decided on mixed versions.
                    if &read_hash != hash {
                        return refuse(changed(&read_hash));
                    }
                    let mut text = text;
                    let result = if let Some(edits) = &operation.edits {
                        apply_edits(&mut text, edits)
                            .map(|()| text)
                            .map_err(|error| (error.code(), error.message().to_owned()))
                    } else {
                        patch::apply(&text, operation.patch.as_deref().unwrap_or_default())
                            .map_err(|refused| (refused.code, refused.message))
                    };
                    match result {
                        Err(error) => refuse(error),
                        Ok(text) if text.len() > MAX_FILE_BYTES => refuse((
                            "file_too_large",
                            format!("The result has more than {MAX_FILE_BYTES} bytes"),
                        )),
                        Ok(text) => Planned::writes(hash, text),
                    }
                }
            }
        }
    }
}

/// An operation in an answer: never its content. `plannedHash` is what the file will have after
/// it; `hash` (set when it is applied) what the file has.
fn view(index: usize, operation: &Operation, planned: &Planned, status: &str) -> Value {
    let mut value = json!({"index":index,"op":operation.op,"path":operation.path,"status":status});
    if let Some(to) = &operation.to {
        value["to"] = json!(to);
    }
    match (&planned.refused, planned.base.as_deref()) {
        (Some((code, message)), _) => {
            value["error"] = json!(code);
            value["message"] = json!(message);
            if let Some(current) = &planned.current {
                value["currentHash"] = json!(current);
            }
        }
        (None, base) => {
            if let Some(base) = base.filter(|base| !base.is_empty()) {
                value["previousHash"] = json!(base);
            }
            value["plannedHash"] = json!(planned.hash);
            if let Some(size) = planned.size {
                value["size"] = json!(size);
            }
        }
    }
    value
}

fn summary(operations: &[Operation], views: &[Value], counted: &[&str]) -> Value {
    let mut summary = json!({"created":0,"modified":0,"deleted":0,"moved":0,
        "applied":0,"failed":0,"unknown":0,"notApplied":0});
    for (operation, view) in operations.iter().zip(views) {
        let status = view["status"].as_str().unwrap_or_default();
        match status {
            "applied" => summary["applied"] = json!(summary["applied"].as_u64().unwrap() + 1),
            "failed" | "refused" => {
                summary["failed"] = json!(summary["failed"].as_u64().unwrap() + 1)
            }
            "unknown" => summary["unknown"] = json!(summary["unknown"].as_u64().unwrap() + 1),
            "not_applied" => {
                summary["notApplied"] = json!(summary["notApplied"].as_u64().unwrap() + 1)
            }
            _ => {}
        }
        if counted.contains(&status) {
            let kind = match operation.op.as_str() {
                "create" => "created",
                "delete" => "deleted",
                "move" => "moved",
                _ => "modified",
            };
            summary[kind] = json!(summary[kind].as_u64().unwrap() + 1);
        }
    }
    summary
}

/// The device's flags for this session's project, and whether its agent can move files.
async fn device(state: &AppState, workspace: &Workspace) -> Result<(bool, bool)> {
    let capabilities: Value =
        sqlx::query_scalar("SELECT capabilities FROM fullrepo_runners WHERE id=$1")
            .bind(&workspace.runner_id)
            .fetch_one(&state.pool)
            .await?;
    let moves = capabilities
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item == tool::MOVE));
    let writable = !is_native(workspace)
        || super::super::projects(&capabilities)
            .iter()
            .any(|project| Some(&project.name) == workspace.project.as_ref() && project.write);
    Ok((writable, moves))
}

/// Several file changes in one call: checked together, applied in order, reported per operation.
pub(super) async fn apply(
    State(state): State<AppState>,
    Extension(user): Extension<User>,
    Path((key, id)): Path<(String, String)>,
    Input(changes): Input<Changes>,
) -> Result<Json<Value>> {
    let clock = Clock::start();
    let started = Instant::now();
    check_changes(&changes)?;
    let dry_run = changes.dry_run == Some(true);
    let (repo, workspace) = usable(&state, &user, &key, &id, Access::Push).await?;
    let (writable, moves) = device(&state, &workspace).await?;
    if !writable {
        return Err(ApiError::new(
            403,
            "not_authorized",
            "The device's owner shared this project read-only: nothing was changed",
        ));
    }
    if !moves
        && changes
            .operations
            .iter()
            .any(|operation| operation.op == "move")
    {
        return Err(ApiError::new(
            409,
            "runner_unsupported",
            if is_native(&workspace) {
                "Moving files needs a newer fr agent on the device (capability fs.move): update it (fr self-update) and restart it. Nothing was changed; without move, use create and delete"
            } else {
                "Sandbox runners cannot move files yet (capability fs.move). Nothing was changed; use create and delete, or mv in an execution"
            },
        ));
    }
    let operations = &changes.operations;
    // A repeated request with the same key gets the first answer and changes nothing.
    let fingerprint = sha256_hex(&serde_json::to_vec(operations).unwrap_or_default());
    let idempotency = changes.idempotency_key.as_deref().filter(|_| !dry_run);
    if let Some(idempotency) = idempotency {
        if let Some(answer) = replay(&state, &id, idempotency, &fingerprint).await? {
            return Ok(Json(answer));
        }
    }

    // 1. Check everything against the workspace as it is now; change nothing.
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for operation in operations {
        paths.insert(operation.path.clone());
        paths.extend(operation.to.clone());
    }
    let seconds = clock
        .call(PROBE_SECONDS)
        .ok_or_else(|| ApiError::new(504, "runner_timeout", "No time left to check the files"))?;
    let found = hashes(&state, &workspace, &paths, seconds).await?;
    let textual: Vec<String> = operations
        .iter()
        .filter(|operation| matches!(operation.op.as_str(), "edit" | "patch"))
        .filter(|operation| matches!(found.get(&operation.path), Some(Found::File { .. })))
        .map(|operation| operation.path.clone())
        .collect();
    let mut texts = HashMap::new();
    if !textual.is_empty() {
        let seconds = clock.call(PROBE_SECONDS).ok_or_else(|| {
            ApiError::new(504, "runner_timeout", "No time left to read the files")
        })?;
        for (path, read) in textual
            .iter()
            .zip(source::read_each(&state, &workspace, &textual, seconds).await?)
        {
            let text = match read {
                Err(error) => Err(code(error)),
                Ok((bytes, hash)) => String::from_utf8(bytes)
                    .ok()
                    .filter(|text| !text.contains('\0'))
                    .map(|text| (text, hash))
                    .ok_or(("binary_file", "Not a text file".to_owned())),
            };
            texts.insert(path.clone(), text);
        }
    }
    let plans: Vec<Planned> = operations
        .iter()
        .map(|operation| plan(operation, &found, &texts))
        .collect();
    let refused = plans.iter().filter(|plan| plan.refused.is_some()).count();
    if refused > 0 || dry_run {
        let views: Vec<Value> = operations
            .iter()
            .zip(&plans)
            .enumerate()
            .map(|(index, (operation, plan))| {
                let status = if plan.refused.is_some() {
                    "refused"
                } else {
                    "valid"
                };
                view(index, operation, plan, status)
            })
            .collect();
        let status = if refused > 0 { "refused" } else { "validated" };
        let message = if refused > 0 {
            format!(
                "{refused} of {} operations cannot be applied; nothing was changed",
                operations.len()
            )
        } else {
            "Dry run: every operation can be applied now; nothing was changed".to_owned()
        };
        let counted: &[&str] = if refused > 0 { &[] } else { &["valid"] };
        let mut answer = json!({"workspaceId":id,"dryRun":dry_run,"status":status,"atomic":false,
            "message":message,"summary":summary(operations, &views, counted),"operations":views});
        if !dry_run {
            let request = super::super::new_id("wch");
            record(
                &state,
                &user,
                repo.id,
                &request,
                idempotency.is_some(),
                &answer,
                started,
            )
            .await;
            answer["requestId"] = json!(request);
        }
        return Ok(Json(answer));
    }

    // 2. Apply in order; each operation is a compare-and-swap on the runner.
    let mut views: Vec<Value> = operations
        .iter()
        .zip(&plans)
        .enumerate()
        .map(|(index, (operation, plan))| view(index, operation, plan, "not_applied"))
        .collect();
    // One id per applied request: the idempotency record's, the audit event's, the answer's.
    let request = super::super::new_id("wch");
    if let Some(idempotency) = idempotency {
        if !begin(&state, &request, &id, idempotency, &fingerprint, &views).await? {
            return Err(in_progress());
        }
    }
    let mut stopped: Option<String> = None;
    for (index, (operation, plan)) in operations.iter().zip(&plans).enumerate() {
        let Some(seconds) = clock.call(PROBE_SECONDS) else {
            stopped = Some(format!(
                "Stopped before operation {} to answer within the call time; operations from there on were not applied",
                index + 1
            ));
            break;
        };
        let base = plan.base.clone().unwrap_or_default();
        let (name, job) = match operation.op.as_str() {
            "delete" => (
                tool::DELETE,
                json!({"worktree_id":id,"path":operation.path,"expected_sha256":base}),
            ),
            "move" => (
                tool::MOVE,
                json!({"worktree_id":id,"path":operation.path,"to":operation.to,"expected_sha256":base}),
            ),
            _ => (
                tool::WRITE,
                json!({"worktree_id":id,"path":operation.path,"content":plan.content,"expected_sha256":base}),
            ),
        };
        let answer = state
            .runners
            .call(&workspace.runner_id, &id, name, job, seconds)
            .await;
        let view = &mut views[index];
        match answer {
            Ok(answer) => {
                view["status"] = json!("applied");
                view["hash"] = if name == tool::WRITE {
                    view["created"] = json!(answer["created"] == true);
                    answer["sha256"].clone()
                } else {
                    view["plannedHash"].clone()
                };
            }
            Err(error) if error.code == "runner_timeout" => {
                // The runner may or may not have done it: look, never send it again. A file still
                // as it was proves nothing: the runner may yet finish the job (its own check
                // still holds then), so only a finished change counts as verified.
                let outcome = verify(&state, &workspace, operation, plan, &clock).await;
                let applied = outcome == Seen::Applied;
                view["status"] = json!(if applied { "applied" } else { "unknown" });
                view["error"] = json!("runner_timeout");
                view["message"] = json!(match outcome {
                    Seen::Applied => "The runner did not answer in time; the file shows the change was made",
                    Seen::Untouched => "The runner did not answer in time; the file was unchanged when checked, but the runner may still finish this operation (only while the file stays unchanged). Read it before changing it again",
                    Seen::Unknown => "The runner did not answer in time and the file could not be checked: read it before changing it again",
                });
                view["verified"] = json!(applied);
                if applied {
                    view["hash"] = view["plannedHash"].clone();
                }
                stopped = Some(format!("Operation {} did not get an answer", index + 1));
                break;
            }
            Err(error) => {
                let (code, message) = code(error);
                view["status"] = json!("failed");
                view["error"] = json!(code);
                view["message"] = json!(message);
                // Its check happens before it changes anything: a failed operation changed nothing.
                stopped = Some(format!("Operation {} failed: {code}", index + 1));
                break;
            }
        }
    }
    // Applied as planned: the planned hash says nothing more.
    for view in views.iter_mut().filter(|view| view["status"] == "applied") {
        if view["hash"] == view["plannedHash"] {
            view.as_object_mut().map(|view| view.remove("plannedHash"));
        }
    }
    let applied = views
        .iter()
        .filter(|view| view["status"] == "applied")
        .count();
    let unknown = views.iter().any(|view| view["status"] == "unknown");
    let status = match (applied, unknown) {
        (n, false) if n == operations.len() => "applied",
        (0, false) => "failed",
        (0, true) => "unknown",
        _ => "partial",
    };
    let message = match &stopped {
        None => format!("All {applied} operations were applied"),
        Some(reason) => format!(
            "{reason}. Applied: {applied} of {}; see each operation's status. Nothing was rolled back or retried",
            operations.len()
        ),
    };
    let mut answer = json!({"workspaceId":id,"dryRun":false,"status":status,"atomic":false,
        "message":message,"summary":summary(operations, &views, &["applied"]),"operations":views});
    answer["requestId"] = json!(request);
    if idempotency.is_some() {
        finish(&state, &request, status, &answer).await;
        answer["idempotencyKey"] = json!(idempotency);
    }
    record(
        &state,
        &user,
        repo.id,
        &request,
        idempotency.is_some(),
        &answer,
        started,
    )
    .await;
    Ok(Json(answer))
}

/// The audit event of an applied or refused request (not of dry runs or repeats), for history
/// views: per operation its type, paths, status, error code and hashes. Never content, edits,
/// patches, runner messages or the idempotency key.
async fn record(
    state: &AppState,
    user: &User,
    repository: i64,
    request: &str,
    idempotent: bool,
    answer: &Value,
    started: Instant,
) {
    let operations: Vec<Value> = answer["operations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|operation| {
            let mut kept = serde_json::Map::new();
            for key in [
                "index",
                "op",
                "path",
                "to",
                "status",
                "error",
                "previousHash",
                "hash",
            ] {
                if let Some(value) = operation.get(key).filter(|value| !value.is_null()) {
                    kept.insert(key.into(), value.clone());
                }
            }
            Value::Object(kept)
        })
        .collect();
    let workspace = answer["workspaceId"].as_str().unwrap_or_default();
    audit::allowed(
        &state.pool,
        user,
        Some(repository),
        "workspace.files.apply",
        workspace,
        json!({"requestId":request,"workspaceId":workspace,"status":answer["status"],
            "durationMs":started.elapsed().as_millis() as u64,"idempotent":idempotent,
            "summary":answer["summary"],"operations":operations}),
    )
    .await;
}

/// What a read after an unanswered operation shows.
#[derive(PartialEq, Eq)]
enum Seen {
    /// The file is as the operation leaves it.
    Applied,
    /// The file is as it was before: not applied yet.
    Untouched,
    Unknown,
}

/// After an unanswered operation: is the file as it would be after it, as it was before, or
/// neither? Read-only.
async fn verify(
    state: &AppState,
    workspace: &Workspace,
    operation: &Operation,
    plan: &Planned,
    clock: &Clock,
) -> Seen {
    let seconds = clock.left().clamp(1, PROBE_SECONDS);
    let mut paths = BTreeSet::from([operation.path.clone()]);
    paths.extend(operation.to.clone());
    let Ok(found) = hashes(state, workspace, &paths, seconds).await else {
        return Seen::Unknown;
    };
    let hash_at = |path: &str| match found.get(path) {
        Some(Found::File { hash, .. }) => Some(hash.as_str()),
        _ => None,
    };
    let missing = |path: &str| matches!(found.get(path), Some(Found::Missing));
    let base = plan.base.as_deref().filter(|base| !base.is_empty());
    let here = hash_at(&operation.path);
    let (done, untouched) = match operation.op.as_str() {
        "delete" => (missing(&operation.path), here == base),
        "move" => {
            let to = operation.to.as_deref().unwrap_or_default();
            (
                missing(&operation.path) && hash_at(to) == base,
                here == base && missing(to),
            )
        }
        _ => (
            here == plan.hash.as_deref(),
            if base.is_none() {
                missing(&operation.path)
            } else {
                here == base
            },
        ),
    };
    match (done, untouched) {
        (true, _) => Seen::Applied,
        (false, true) => Seen::Untouched,
        _ => Seen::Unknown,
    }
}

// ------------------------------------------------------------------------- idempotency

fn in_progress() -> ApiError {
    ApiError::new(
        409,
        "request_in_progress",
        "A request with this idempotencyKey is being applied: ask again in a few seconds",
    )
}

/// The stored answer of an earlier request with this key, if any.
async fn replay(
    state: &AppState,
    workspace: &str,
    key: &str,
    fingerprint: &str,
) -> Result<Option<Value>> {
    let row: Option<(String, String, Option<Value>, chrono::NaiveDateTime)> = sqlx::query_as(
        "SELECT request_sha256,status,result,created_at FROM fullrepo_workspace_changes
         WHERE workspace_id=$1 AND idempotency_key=$2",
    )
    .bind(workspace)
    .bind(key)
    .fetch_optional(&state.pool)
    .await?;
    let Some((stored, status, result, created)) = row else {
        return Ok(None);
    };
    if stored != fingerprint {
        return Err(ApiError::new(
            409,
            "idempotency_key_reused",
            "This idempotencyKey was used for different changes: use a new key",
        ));
    }
    let mut answer = result.unwrap_or_else(|| json!({}));
    if status == "applying" {
        if now() - created < chrono::Duration::minutes(IN_PROGRESS_MINUTES) {
            return Err(in_progress());
        }
        // The server stopped while applying it: its outcome is unknown, and it is not repeated.
        answer["status"] = json!("unknown");
        answer["message"] = json!(
            "The first request with this key did not record its end (the server stopped). Some operations may have been applied; none is applied again. Read the files (read_workspace_files) before changing them"
        );
        for operation in answer["operations"].as_array_mut().into_iter().flatten() {
            operation["status"] = json!("unknown");
        }
    }
    answer["replayed"] = json!(true);
    Ok(Some(answer))
}

/// Records that the request is being applied; `false` when another request with this key won.
async fn begin(
    state: &AppState,
    id: &str,
    workspace: &str,
    key: &str,
    fingerprint: &str,
    planned: &[Value],
) -> Result<bool> {
    let inserted = sqlx::query(
        "INSERT INTO fullrepo_workspace_changes
           (id,workspace_id,idempotency_key,request_sha256,status,result,created_at)
         VALUES ($1,$2,$3,$4,'applying',$5,$6) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(workspace)
    .bind(key)
    .bind(fingerprint)
    .bind(json!({"workspaceId":workspace,"dryRun":false,"atomic":false,"operations":planned}))
    .bind(now())
    .execute(&state.pool)
    .await?
    .rows_affected();
    Ok(inserted == 1)
}

async fn finish(state: &AppState, record: &str, status: &str, answer: &Value) {
    let stored = sqlx::query(
        "UPDATE fullrepo_workspace_changes SET status=$2,result=$3,finished_at=$4 WHERE id=$1",
    )
    .bind(record)
    .bind(status)
    .bind(answer)
    .bind(now())
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        // The changes are made; only a repeat with this key would report them as unknown.
        tracing::warn!(%error, record, "workspace change result not recorded");
    }
}

#[cfg(test)]
mod tests {
    use super::{check_changes, Changes};
    use serde_json::json;

    fn checked(operations: serde_json::Value) -> Result<(), &'static str> {
        let changes: Changes =
            serde_json::from_value(json!({"operations":operations})).expect("shape");
        check_changes(&changes).map_err(|error| error.code())
    }

    #[test]
    fn contradictory_or_blind_operations_are_refused_before_any_file_is_looked_at() {
        let hash = "a".repeat(64);
        assert_eq!(
            checked(json!([{"op":"create","path":"a.txt","content":"x"},
                {"op":"write","path":"b.txt","content":"y","expectedHash":hash}])),
            Ok(())
        );
        // The same file twice, also in another case or as a move's destination.
        for operations in [
            json!([{"op":"create","path":"a.txt","content":"x"},{"op":"delete","path":"a.txt","expectedHash":hash}]),
            json!([{"op":"create","path":"A.txt","content":"x"},{"op":"create","path":"a.txt","content":"y"}]),
            json!([{"op":"move","path":"a.txt","to":"b.txt","expectedHash":hash},{"op":"create","path":"b.txt","content":"y"}]),
            json!([{"op":"create","path":"src","content":"x"},{"op":"create","path":"src/a.txt","content":"y"}]),
            json!([{"op":"move","path":"src","to":"src/a.txt","expectedHash":hash}]),
        ] {
            assert_eq!(checked(operations), Err("conflicting_operations"));
        }
        // Blind replacements and deletions, fields of other operations, bad paths.
        for operations in [
            json!([{"op":"write","path":"a.txt","content":"x"}]),
            json!([{"op":"delete","path":"a.txt"}]),
            json!([{"op":"move","path":"a.txt","to":"b.txt"}]),
            json!([{"op":"create","path":"a.txt","content":"x","expectedHash":hash}]),
            json!([{"op":"edit","path":"a.txt","content":"x"}]),
            json!([{"op":"delete","path":"a.txt","expectedHash":"abc"}]),
            json!([{"op":"edit","path":"a.txt","edits":[]}]),
            json!([{"op":"chmod","path":"a.txt"}]),
            json!([]),
        ] {
            assert_eq!(checked(operations), Err("invalid_request"));
        }
        assert_eq!(
            checked(json!([{"op":"create","path":"../a.txt","content":"x"}])),
            Err("invalid_path")
        );
        let many: Vec<_> = (0..51)
            .map(|n| json!({"op":"create","path":format!("f{n}"),"content":""}))
            .collect();
        assert_eq!(checked(json!(many)), Err("invalid_request"));
    }
}
