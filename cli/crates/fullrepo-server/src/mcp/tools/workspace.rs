//! Experimental workspace tools, listed only when `fullrepo.runners.enabled` is on.
use super::{read, write, Shape, Tool};
use crate::repositories::Access;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(in crate::mcp) const INSTRUCTIONS: &str = concat!(
    "\n- run code (experimental): list_runners, then create_workspace from a branch, tag or commit (its files are ",
    "copied in). Inspect and change files with list_workspace_files, search_workspace, read_workspace_file, ",
    "edit_workspace_file, write_workspace_file and delete_workspace_file. Run commands with start_execution, then ",
    "get_execution (waitSeconds) and get_execution_logs; stop with cancel_execution. get_workspace_changes shows the ",
    "changes against the start commit, commit_workspace commits them to a branch like commit_files. A workspace has no ",
    "network unless created with network registries and the command asks for it; it is temporary: destroy_workspace ",
    "ends it\n",
    "- work on a connected device (native, experimental): list_runners shows devices (kind native) and the projects ",
    "they share. create_workspace with that runnerId and project opens a session on the project directory itself: ",
    "the same file tools act on the real files and start_execution runs a shell command on the device with its ",
    "tools (not a sandbox; only where the device's owner allowed commands). Commands may run long: poll ",
    "get_execution, read output with get_execution_logs or, for large output kept on the device, ",
    "read_execution_output. pty=true opens a terminal: send_execution_input sends keys or interrupt. Large files: ",
    "read_workspace_file_range. Process big data on the device (curl | jq, scripts) instead of reading it whole. ",
    "destroy_workspace ends the session and keeps the files. An interrupted or lost command is never repeated ",
    "automatically: check the files before running it again\n",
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
        json!({"id":string,"status":{"type":"string","enum":["running","completed","failed","timed_out","cancelled","lost","interrupted"]},
            "logTail":string,"recovered":{"type":"boolean"}}),
    );
    let workspace = (
        &["id", "status"][..],
        json!({"id":string,"status":string,"source":{"type":"object"}}),
    );
    let file_path = json!({"type":"string","minLength":1,"description":"Relative to the workspace root, e.g. src/app.py."});
    let mut destroy = write(
        read(
            "destroy_workspace",
            "Delete a sandbox workspace with all its files and stop what runs in it; files that exist only there are lost. For a native session: end it and stop what runs in it; the device's files stay.",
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
        "Read one file of a workspace (up to 256 KiB), whole or a line range, with its hash for edits. This is the workspace's copy; files of the repository: read_file. Symbolic links are refused. A binary file comes back with binary=true; encoding base64 returns it (up to 128 KiB).",
        ("/workspaces/", Some("workspaceId"), &["path", "startLine", "endLine", "encoding"], Shape::Json),
        (
            &["repo", "workspaceId", "path"],
            json!({"repo":segment,"workspaceId":segment,"path":file_path,"startLine":line,"endLine":line,
                "encoding":{"type":"string","enum":["text","base64"],"default":"text"}}),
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
    let mut tree = read(
        "list_workspace_files",
        "List files and folders of a workspace below path (default: the root) to depth levels. Ignored folders such as node_modules are shown with ignored=true and not entered.",
        ("/workspaces/", Some("workspaceId"), &["path", "depth", "limit"], Shape::Json),
        (
            &["repo", "workspaceId"],
            json!({"repo":segment,"workspaceId":segment,"path":file_path,
                "depth":{"type":"integer","minimum":1,"maximum":20,"default":2},
                "limit":{"type":"integer","minimum":1,"maximum":2000,"default":500}}),
        ),
        (&["entries"], json!({"path":string,"entries":array,"truncated":{"type":"boolean"}})),
    );
    tree.rest.suffix = "/tree";
    let mut search = read(
        "search_workspace",
        "Find lines in the workspace's files: plain text by default, regex=true for a regular expression. Skips ignored folders, binary files and files over 1 MiB. Narrow with path (a folder) and glob (e.g. *.py).",
        ("/workspaces/", Some("workspaceId"), &["query", "regex", "ignoreCase", "path", "glob", "limit"], Shape::Json),
        (
            &["repo", "workspaceId", "query"],
            json!({"repo":segment,"workspaceId":segment,"query":segment,
                "regex":{"type":"boolean","default":false},"ignoreCase":{"type":"boolean","default":false},
                "path":file_path,"glob":{"type":"string","minLength":1},
                "limit":{"type":"integer","minimum":1,"maximum":500,"default":100}}),
        ),
        (&["matches"], json!({"matches":array,"truncated":{"type":"boolean"},"filesSearched":integer})),
    );
    search.rest.suffix = "/search";
    let mut changes = read(
        "get_workspace_changes",
        "Files added, modified and deleted in a workspace since its base commit (where it started, or its last commit_workspace). diff=true adds unified diffs of text files up to 160 KiB. Ignored files (node_modules, target, .venv, .gitignore and .fullrepoignore rules) are not changes unless the commit has them. unsupported lists links and other entries that cannot be committed.",
        ("/workspaces/", Some("workspaceId"), &["diff", "paths"], Shape::Json),
        (
            &["repo", "workspaceId"],
            json!({"repo":segment,"workspaceId":segment,"diff":{"type":"boolean","default":false},
                "paths":{"type":"array","items":segment,"maxItems":100,"description":"Files or folders to show; default all."}}),
        ),
        (&["changes"], json!({"base":{"type":"object"},"counts":{"type":"object"},"changes":array,
            "unsupported":array,"diffs":{"type":"object"},"truncated":{"type":"boolean"}})),
    );
    changes.rest.suffix = "/changes";
    let mut delete = write(
        read(
            "delete_workspace_file",
            "Delete one file or link of a workspace (never what a link points to). Directories are refused: remove them with a command. expectedHash: only if unchanged.",
            ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
            (
                &["repo", "workspaceId", "path"],
                json!({"repo":segment,"workspaceId":segment,"path":file_path,"expectedHash":{"type":"string","minLength":1}}),
            ),
            (&["path", "deleted"], json!({"path":string,"deleted":{"type":"boolean"},"type":string})),
        ),
        Access::Push,
        "/files/delete",
        &["path", "expectedHash"],
    );
    delete.destructive = true;
    vec![
        read(
            "list_runners",
            "List your execution runners and connected devices that may work for a repository, with status online, offline or unsupported. kind native: a device of yours (fr agent) with the projects it shares and what each allows (write, exec, pty).",
            ("/runners", None, &[], Shape::Json),
            (&["repo"], json!({"repo":segment})),
            (&["runners"], json!({"runners":array})),
        ),
        write(
            read(
                "create_workspace",
                "Create an isolated, temporary workspace on one of your online runners with the files of a branch, tag or commit (default: the default branch); source shows the exact commit. It has no network unless network is registries, and is deleted after ttlMinutes. status creating means: ask get_workspace again. On a native device pass project instead: the session works on that shared directory itself (nothing copied); its changes are compared with the commit the checkout is on.",
                ("/workspaces", None, &[], Shape::Json),
                (
                    &["repo", "runnerId"],
                    json!({"repo":segment,"runnerId":segment,
                        "ref":{"type":"string","minLength":1,"description":"Branch, tag or commit ID to start from. Commits go to this branch by default."},
                        "profile":{"type":"string","minLength":1,"default":"python","description":"Environment: python, node, rust or php, as the runner lists in profiles."},
                        "project":{"type":"string","minLength":1,"description":"Native devices: a project from list_runners."},
                        "ttlMinutes":{"type":"integer","minimum":1,"maximum":10080,"description":"Sandbox: up to 240, default 60. Native session: up to 10080, default 480."},
                        "network":{"type":"string","enum":["none","registries"],"default":"none",
                            "description":"registries: executions that ask for it may download packages from the registries the runner's owner allows."},
                        "limits":{"type":"object","additionalProperties":false,"description":"Ask for less or more; the runner's owner sets the maximum.",
                            "properties":{"cpus":{"type":"number","minimum":0.1,"maximum":64},"memoryMb":{"type":"integer","minimum":64},
                                "pids":{"type":"integer","minimum":16},"diskMb":{"type":"integer","minimum":1},"tmpMb":{"type":"integer","minimum":1}}},
                        "idempotencyKey":key}),
                ),
                workspace.clone(),
            ),
            Access::Push,
            "",
            &["runnerId", "ref", "profile", "project", "ttlMinutes", "network", "limits", "idempotencyKey"],
        ),
        read(
            "get_workspace",
            "Show a workspace: status, runner, limits, expiry and its latest executions. Use it to pick up work after a disconnect.",
            ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
            (&["repo", "workspaceId"], json!({"repo":segment,"workspaceId":segment})),
            workspace,
        ),
        file,
        tree,
        search,
        write(
            read(
                "edit_workspace_file",
                "Change a text file of a workspace by replacing oldText, which must occur exactly once, with newText; several edits apply in order. Returns the new hash. Prefer it to write_workspace_file for small changes.",
                ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
                (
                    &["repo", "workspaceId", "path", "edits"],
                    json!({"repo":segment,"workspaceId":segment,"path":file_path,
                        "edits":{"type":"array","minItems":1,"maxItems":100,"items":{"type":"object",
                            "required":["oldText","newText"],"additionalProperties":false,
                            "properties":{"oldText":{"type":"string","minLength":1},"newText":string}}},
                        "expectedHash":{"type":"string","description":"Hash from read_workspace_file: conflict when it changed since."}}),
                ),
                (&["path", "hash"], json!({"path":string,"hash":string,"size":integer,"edits":integer})),
            ),
            Access::Push,
            "/files/edit",
            &["path", "edits", "expectedHash"],
        ),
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
                "Start a shell command in a workspace and return at once with its id. Files persist between commands; one runs at a time and processes it leaves behind are stopped when it ends. network registries (only in a workspace created with it) lets this command download packages from allowed registries over HTTPS. Follow it with get_execution.",
                ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
                (
                    &["repo", "workspaceId", "command"],
                    json!({"repo":segment,"workspaceId":segment,"command":segment,
                        "workingDirectory":{"type":"string","minLength":1,"description":"Folder relative to the workspace root."},
                        "env":{"type":"object","maxProperties":64,"additionalProperties":{"type":"string"},
                            "description":"Extra environment variables. Values are not stored, but output that prints them is."},
                        "timeoutSeconds":{"type":"integer","minimum":1,"maximum":86400,"default":120,"description":"Sandbox: up to 600. Native session: up to 86400."},
                        "pty":{"type":"boolean","default":false,"description":"Native sessions: run in a terminal that takes input (send_execution_input)."},
                        "network":{"type":"string","enum":["none","registries"],"default":"none"},
                        "maxOutputBytes":{"type":"integer","minimum":1024,"maximum":1048576,"default":1048576},
                        "idempotencyKey":key}),
                ),
                execution.clone(),
            ),
            Access::Push,
            "/executions",
            &["command", "workingDirectory", "env", "timeoutSeconds", "network", "maxOutputBytes", "pty", "idempotencyKey"],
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
        delete,
        changes,
        write(
            read(
                "commit_workspace",
                "Commit the workspace's changes to a branch in one atomic commit, with the same checks as commit_files (task branch, protected paths and branches, repository rules, secret scan). Default branch: the one the workspace started from; default expectedParentCommit: its base commit, so branch_head_mismatch means the branch moved. paths limits it to files or folders. Afterwards the workspace's base is the new commit.",
                ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
                (
                    &["repo", "workspaceId", "message"],
                    json!({"repo":segment,"workspaceId":segment,"message":segment,
                        "branch":{"type":"string","minLength":1,"description":"Branch to commit to; create it first with create_branch."},
                        "expectedParentCommit":{"type":"string","minLength":1,"description":"The branch tip the changes are based on."},
                        "paths":{"type":"array","items":segment,"minItems":1,"maxItems":100,"description":"Files or folders to commit; default every change."}}),
                ),
                (&["commit", "branch"], json!({"commit":{"type":"object"},"branch":string,"baseCommit":string,
                    "committed":array,"skipped":array})),
            ),
            Access::Push,
            "/commit",
            &["branch", "message", "expectedParentCommit", "paths"],
        ),
        destroy,
        write(
            read(
                "send_execution_input",
                "Native sessions: type data into a command started with pty=true (include \\n for Enter), and/or send a signal: interrupt (Ctrl-C), eof (Ctrl-D, terminals), terminate or kill. Output arrives in get_execution / get_execution_logs.",
                ("/executions/", Some("executionId"), &[], Shape::Json),
                (
                    &["repo", "executionId"],
                    json!({"repo":segment,"executionId":segment,"data":{"type":"string","maxLength":65536},
                        "signal":{"type":"string","enum":["interrupt","eof","terminate","kill"]}}),
                ),
                (&["executionId"], json!({"executionId":string,"bytes":integer})),
            ),
            Access::Push,
            "/input",
            &["data", "signal"],
        ),
        {
            let mut output = read(
                "read_execution_output",
                "Native sessions: a byte range of an execution's full output as kept on the device (up to 256 MiB per stream, 24 hours), when the 1 MiB log is not enough. Continue at offset+length until eof; size grows while it runs.",
                ("/executions/", Some("executionId"), &["stream", "offset", "length"], Shape::Json),
                (
                    &["repo", "executionId"],
                    json!({"repo":segment,"executionId":segment,"stream":{"type":"string","enum":["stdout","stderr"],"default":"stdout"},
                        "offset":{"type":"integer","minimum":0,"default":0},
                        "length":{"type":"integer","minimum":1,"maximum":131072,"default":65536,"description":"Bytes; at most 128 KiB per call."}}),
                ),
                (&["offset", "length", "size"], json!({"offset":integer,"length":integer,"size":integer,
                    "eof":{"type":"boolean"},"complete":{"type":"boolean"},"text":string,"encoding":string})),
            );
            output.rest.suffix = "/output";
            output
        },
        {
            let mut range = read(
                "read_workspace_file_range",
                "Native sessions: a byte range of a file of any size (e.g. a 50 MB response saved by curl), instead of the whole file. wholeHash=true returns the whole file's hash to check that later parts come from the same version.",
                ("/workspaces/", Some("workspaceId"), &["path", "offset", "length", "wholeHash"], Shape::Json),
                (
                    &["repo", "workspaceId", "path"],
                    json!({"repo":segment,"workspaceId":segment,"path":file_path,
                        "offset":{"type":"integer","minimum":0,"default":0},
                        "length":{"type":"integer","minimum":1,"maximum":131072,"default":65536,"description":"Bytes; at most 128 KiB per call."},
                        "wholeHash":{"type":"boolean","default":false}}),
                ),
                (&["path", "offset", "length", "size"], json!({"path":string,"offset":integer,"length":integer,
                    "size":integer,"eof":{"type":"boolean"},"sha256":string,"text":string,"encoding":string})),
            );
            range.rest.suffix = "/files/range";
            range
        },
        read(
            "get_image_probe",
            "Test whether you can see images returned by tools: returns a picture that depends on seed. Describe only what you see in it; if you cannot see a picture, say so and do not guess.",
            ("", None, &[], Shape::ImageProbe),
            (&["seed"], json!({"seed":{"type":"string","minLength":1,"description":"Any short text."},
                "size":{"type":"string","enum":["small","screenshot"],"default":"small",
                    "description":"small: 480x320, about 1 KB. screenshot: 1280x800, about 150 KB, like a page screenshot."},
                "variant":{"type":"string","enum":["standard","content","image","resource"],"default":"standard",
                    "description":"How the result is shaped, to find which shape you can see: standard: text, image and structuredContent; content: text and image; image: the image alone; resource: text and an embedded PNG resource."}})),
            (&["seed", "mimeType", "sha256"], json!({"seed":string,"mimeType":string,"sha256":string})),
        ),
    ]
});

/// The text says nothing about the picture's content, so a right description proves it was seen.
/// Each channel is labelled (`channel`), so a model quoting what it received shows which parts reached it.
/// The tool declares no outputSchema: only `standard` carries structuredContent.
pub(super) fn image_result(seed: &str, screenshot: bool, variant: &str) -> Value {
    use crate::image_probe::{
        png, probe, screenshot_png, HEIGHT, SCREENSHOT_HEIGHT, SCREENSHOT_WIDTH, WIDTH,
    };
    let probe = probe(seed);
    let (png, width, height) = if screenshot {
        (screenshot_png(&probe), SCREENSHOT_WIDTH, SCREENSHOT_HEIGHT)
    } else {
        (png(&probe), WIDTH, HEIGHT)
    };
    let sha256 = fullrepo_runner::protocol::sha256_hex(&png);
    let value = |channel: &str| {
        json!({"channel":channel,"variant":variant,"seed":seed,"mimeType":"image/png","width":width,
            "height":height,"size":png.len(),"sha256":sha256})
    };
    let text = json!({"type":"text","text":value("content.text").to_string()});
    let data = STANDARD.encode(&png);
    let image = json!({"type":"image","data":data,"mimeType":"image/png"});
    let content = match variant {
        "image" => json!([image]),
        "resource" => json!([text, {"type":"resource","resource":{
            "uri":format!("fullrepo://image-probe/{sha256}.png"),"mimeType":"image/png","blob":data}}]),
        _ => json!([text, image]),
    };
    let mut result = json!({"content":content,"isError":false});
    if variant == "standard" {
        result["structuredContent"] = value("structuredContent");
    }
    result
}
