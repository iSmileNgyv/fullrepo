//! Experimental workspace tools, listed only when `fullrepo.runners.enabled` is on.
use super::{read, write, Shape, Tool};
use crate::repositories::Access;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(in crate::mcp) const INSTRUCTIONS: &str = concat!(
    "\n- run code (experimental): list_runners, create_workspace, then write_workspace_file, read_workspace_file and ",
    "start_execution; follow with get_execution (waitSeconds) and get_execution_logs, stop with cancel_execution; ",
    "get_workspace shows the state, destroy_workspace ends it. A workspace starts empty, has no network, is temporary ",
    "and is not connected to the repository's branches\n",
    "- get_image_probe tests whether you can see images returned by tools",
);

pub(super) static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(|| {
    let string = json!({"type":"string"});
    let segment = json!({"type":"string","minLength":1});
    let integer = json!({"type":"integer"});
    let array = json!({"type":"array","items":{"type":"object"}});
    let line = json!({"type":"integer","minimum":1});
    let key = json!({"type":"string","minLength":1,
        "description":"Your own unique text for this request: repeating the call with it returns the first result instead of doing it twice."});
    let execution = (
        &["id", "status"][..],
        json!({"id":string,"status":{"type":"string","enum":["running","completed","failed","timed_out","cancelled","lost"]},
            "logTail":string}),
    );
    let workspace = (&["id", "status"][..], json!({"id":string,"status":string}));
    let mut destroy = write(
        read(
            "destroy_workspace",
            "Delete a workspace with all its files and stop what runs in it. Files that exist only there are lost.",
            ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
            (&["repo", "workspaceId"], json!({"repo":segment,"workspaceId":segment})),
            workspace.clone(),
        ),
        Access::Read,
        "/destroy",
        &[],
    );
    destroy.destructive = true;
    let mut file = read(
        "read_workspace_file",
        "Read one text file of a workspace (up to 256 KiB), whole or a line range. This is the workspace's copy; files of the repository: read_file. Symbolic links are refused.",
        ("/workspaces/", Some("workspaceId"), &["path", "startLine", "endLine"], Shape::Json),
        (
            &["repo", "workspaceId", "path"],
            json!({"repo":segment,"workspaceId":segment,"path":segment,"startLine":line,"endLine":line}),
        ),
        (&["path", "hash"], json!({"path":string,"hash":string,"size":integer})),
    );
    file.rest.suffix = "/files";
    let mut logs = read(
        "get_execution_logs",
        "Output of an execution from the start, in order, in entries of up to 8 KB. Pass nextAfter as after to continue. The last lines are already in get_execution.",
        ("/executions/", Some("executionId"), &["after", "limit", "stream"], Shape::Json),
        (
            &["repo", "executionId"],
            json!({"repo":segment,"executionId":segment,
                "after":{"type":"integer","minimum":0,"description":"nextAfter of the previous call."},
                "limit":{"type":"integer","minimum":1,"maximum":20,"default":10},
                "stream":{"type":"string","enum":["stdout","stderr"]}}),
        ),
        (
            &["executionId", "status", "entries"],
            json!({"executionId":string,"status":string,"entries":array,"truncated":{"type":"boolean"}}),
        ),
    );
    logs.rest.suffix = "/logs";
    vec![
        read(
            "list_runners",
            "List your execution runners that may run code of a repository, with status online, offline or unsupported.",
            ("/runners", None, &[], Shape::Json),
            (&["repo"], json!({"repo":segment})),
            (&["runners"], json!({"runners":array})),
        ),
        write(
            read(
                "create_workspace",
                "Create an isolated, empty, temporary workspace on one of your online runners. It has no network and is deleted after ttlMinutes. status creating means: ask get_workspace again.",
                ("/workspaces", None, &[], Shape::Json),
                (
                    &["repo", "runnerId"],
                    json!({"repo":segment,"runnerId":segment,
                        "profile":{"type":"string","minLength":1,"default":"python","description":"Environment; python has Python 3.12 and its standard library."},
                        "ttlMinutes":{"type":"integer","minimum":1,"maximum":240,"default":60},
                        "idempotencyKey":key}),
                ),
                workspace.clone(),
            ),
            Access::Push,
            "",
            &["runnerId", "profile", "ttlMinutes", "idempotencyKey"],
        ),
        read(
            "get_workspace",
            "Show a workspace: status, runner, limits, expiry and its latest executions. Use it to pick up work after a disconnect.",
            ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
            (&["repo", "workspaceId"], json!({"repo":segment,"workspaceId":segment})),
            workspace,
        ),
        file,
        write(
            read(
                "write_workspace_file",
                "Create or replace one text file in a workspace; missing folders are created. Send plain text. When changing a file you read, pass its hash as expectedHash: conflict means it changed meanwhile.",
                ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
                (
                    &["repo", "workspaceId", "path", "content"],
                    json!({"repo":segment,"workspaceId":segment,"path":segment,"content":string,
                        "expectedHash":{"type":"string","description":"Hash from read_workspace_file or an earlier write."}}),
                ),
                (&["path", "hash"], json!({"path":string,"hash":string,"size":integer})),
            ),
            Access::Push,
            "/files",
            &["path", "content", "expectedHash"],
        ),
        write(
            read(
                "start_execution",
                "Start a shell command in a workspace and return at once with its id. One runs at a time; processes it leaves behind are stopped when it ends. Follow it with get_execution.",
                ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
                (
                    &["repo", "workspaceId", "command"],
                    json!({"repo":segment,"workspaceId":segment,"command":segment,
                        "timeoutSeconds":{"type":"integer","minimum":1,"maximum":600,"default":120},
                        "idempotencyKey":key}),
                ),
                execution.clone(),
            ),
            Access::Push,
            "/executions",
            &["command", "timeoutSeconds", "idempotencyKey"],
        ),
        read(
            "get_execution",
            "Status, exit code and last output of an execution. waitSeconds waits for the end, which saves calls. completed means the command ended: check exitCode. lost means the runner disappeared and the command may have run partly.",
            ("/executions/", Some("executionId"), &["waitSeconds"], Shape::Json),
            (
                &["repo", "executionId"],
                json!({"repo":segment,"executionId":segment,
                    "waitSeconds":{"type":"integer","minimum":0,"maximum":20,"default":0}}),
            ),
            execution.clone(),
        ),
        logs,
        write(
            read(
                "cancel_execution",
                "Stop a running execution and everything it started. Files written so far stay. Does nothing when it already ended.",
                ("/executions/", Some("executionId"), &[], Shape::Json),
                (&["repo", "executionId"], json!({"repo":segment,"executionId":segment})),
                execution,
            ),
            Access::Push,
            "/cancel",
            &[],
        ),
        destroy,
        read(
            "get_image_probe",
            "Test whether you can see images returned by tools: returns a picture that depends on seed. Describe only what you see in it; if you cannot see a picture, say so and do not guess.",
            ("", None, &[], Shape::ImageProbe),
            (&["seed"], json!({"seed":{"type":"string","minLength":1,"description":"Any short text."}})),
            (&["seed", "mimeType", "sha256"], json!({"seed":string,"mimeType":string,"sha256":string})),
        ),
    ]
});

/// The text says nothing about the picture's content, so a right description proves it was seen.
pub(super) fn image_result(seed: &str) -> Value {
    let png = crate::image_probe::png(&crate::image_probe::probe(seed));
    let value = json!({"seed":seed,"mimeType":"image/png","width":crate::image_probe::WIDTH,
        "height":crate::image_probe::HEIGHT,"size":png.len(),"sha256":fullrepo_runner::protocol::sha256_hex(&png)});
    json!({"content":[{"type":"text","text":value.to_string()},
            {"type":"image","data":STANDARD.encode(&png),"mimeType":"image/png"}],
        "structuredContent":value,"isError":false})
}
