//! Experimental workspace tools, listed only when `fullrepo.runners.enabled` is on.
use super::{read, write, Shape, Tool};
use crate::repositories::Access;
use axum::http::Method;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(in crate::mcp) const INSTRUCTIONS: &str = concat!(
    "\n- run code (experimental): list_runners, then create_workspace from a branch, tag or commit (its files are ",
    "copied in). Inspect and change files with list_workspace_files, search_workspace, read_workspace_file, ",
    "edit_workspace_file, write_workspace_file and delete_workspace_file. Several files: read_workspace_files reads up ",
    "to 20 in one call, apply_workspace_changes creates, writes, edits, patches, deletes and moves up to 50 in one ",
    "call after checking all of them (dryRun to check only); it is not atomic: if it stops part-way, its answer lists ",
    "what was applied. Run commands with start_execution, then ",
    "get_execution (waitSeconds) and get_execution_logs; stop with cancel_execution. Several commands in a row (inspect, ",
    "build, test, clean up): run_batch, one call for all of them, not one start_execution each. A short command: ",
    "start_execution with waitSeconds answers with its result. get_workspace_changes shows the ",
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
    "- browser (native sessions where the device's owner allowed it): browser_navigate opens a local app (loopback ",
    "addresses, e.g. a dev server you started with start_execution) in a browser on the device; browser_screenshot ",
    "returns a picture of it (viewport desktop, tablet, mobile or WIDTHxHEIGHT). If a returned image is not visible to ",
    "you, forward it to your visual context. browser_inspect gives the accessibility tree, text, HTML or layout ",
    "(boxes, styles, covered, overflowing), browser_interact clicks and types, browser_console and browser_network ",
    "show errors and requests. After editing files, browser_navigate reload=true and take a new screenshot to verify. ",
    "When a page needs a person (sign-in, MFA, CAPTCHA), never ask for passwords or codes: browser_request_handoff gives ",
    "the browser to the person at the device in a visible window; poll browser_handoff_status (wait=20) until it says ",
    "resumed, then go on signed in. Until then every other browser tool is refused. ",
    "Full screenshots stay on the device\n",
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
    let viewport = json!({"type":"string","pattern":"^(desktop|tablet|mobile|[0-9]{3,4}x[0-9]{3,4})$",
        "description":"desktop (1280x800), tablet (820x1180, touch), mobile (390x844, touch) or WIDTHxHEIGHT. Stays until changed."});
    let target = json!({"selector":{"type":"string","maxLength":1000,"description":"CSS or Playwright selector."},
        "role":{"type":"string","maxLength":50,"description":"ARIA role, e.g. button, link, textbox; with name."},
        "name":{"type":"string","maxLength":1000},"label":{"type":"string","maxLength":1000},
        "placeholder":{"type":"string","maxLength":1000},"testId":{"type":"string","maxLength":200},
        "text":{"type":"string","maxLength":1000},"exact":{"type":"boolean","default":false},
        "index":{"type":"integer","minimum":0,"description":"Which match, when several elements match."}});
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
    let mut files = read(
        "read_workspace_files",
        "Read up to 20 workspace files in one call: whole, startLine/endLine, or (native sessions) offset/length. knownHash: status unchanged and no content if the file still has it. Item status: ok (content, hash, size), unchanged, error (file_not_found, symlink_refused...; the others still come) or omitted. Content stops at maxBytes in total at a whole line: the cut item has truncated and endLine, later ones are omitted. Binary files: binary=true, no content.",
        ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
        (
            &["repo", "workspaceId", "files"],
            json!({"repo":segment,"workspaceId":segment,
                "files":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object","required":["path"],
                    "additionalProperties":false,"properties":{"path":file_path,"startLine":line,"endLine":line,
                        "offset":{"type":"integer","minimum":0,"description":"Native sessions: first byte."},
                        "length":{"type":"integer","minimum":1,"maximum":131072,"description":"Native sessions: bytes from offset (default 65536)."},
                        "knownHash":{"type":"string","minLength":1,"description":"The hash you already have."}}}},
                "maxBytes":{"type":"integer","minimum":1000,"default":100000,"description":"Content bytes in total, at most the response limit minus 4096."}}),
        ),
        (
            &["workspaceId", "files"],
            json!({"workspaceId":string,"files":array,"bytes":integer,"truncated":{"type":"boolean"},
                "omitted":{"type":"array","items":string}}),
        ),
    );
    files.rest.method = Method::POST;
    files.rest.suffix = "/files/read";
    files.rest.body = &["files", "maxBytes"];
    let mut apply = write(
        read(
            "apply_workspace_changes",
            "Change up to 50 workspace files in one call. op: create (content; must not exist), write (content, expectedHash), edit (edits), patch (unified diff of the file), delete (expectedHash), move (to, expectedHash; never replaces). All are checked first: any problem gives status refused and changes nothing; dryRun only checks. Then they run in order, each only if its file still has the checked hash. Not atomic: after a failure the rest are skipped, nothing is rolled back; each operation says applied, failed, unknown or not_applied. idempotencyKey: a repeat returns the first answer.",
            ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
            (
                &["repo", "workspaceId", "operations"],
                json!({"repo":segment,"workspaceId":segment,
                    "operations":{"type":"array","minItems":1,"maxItems":50,"items":{"type":"object",
                        "required":["op","path"],"additionalProperties":false,"properties":{
                            "op":{"type":"string","enum":["create","write","edit","patch","delete","move"]},
                            "path":file_path,
                            "to":{"type":"string","minLength":1,"description":"move: the new path; it must not exist."},
                            "content":{"type":"string","minLength":0,"description":"create, write: the whole text (up to 256 KiB)."},
                            "edits":{"type":"array","minItems":1,"maxItems":100,"items":{"type":"object",
                                "required":["oldText","newText"],"additionalProperties":false,
                                "properties":{"oldText":{"type":"string","minLength":1},"newText":string}},
                                "description":"edit: oldText must occur exactly once; edits apply in order."},
                            "patch":{"type":"string","minLength":1,"description":"patch: unified diff hunks (@@ -a,b +c,d @@) of this one file."},
                            "expectedHash":{"type":"string","minLength":1,"description":"The hash from a read. Required for write, delete and move; optional for edit and patch."}}}},
                    "dryRun":{"type":"boolean","default":false,"description":"Check every operation against the files now and change nothing."},
                    "idempotencyKey":key}),
            ),
            (
                &["status", "operations"],
                json!({"workspaceId":string,"dryRun":{"type":"boolean"},
                    "status":{"type":"string","enum":["validated","refused","applied","partial","failed","unknown"]},
                    "atomic":{"type":"boolean"},"message":string,"summary":{"type":"object"},"operations":array,
                    "replayed":{"type":"boolean"}}),
            ),
        ),
        Access::Push,
        "/files/apply",
        &["operations", "dryRun", "idempotencyKey"],
    );
    apply.destructive = true;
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
        files,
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
                "Start a shell command in a workspace. Without waitSeconds it returns at once with its id; with waitSeconds (up to 20) it answers with the result when the command ends within that, else with its id and status running (it keeps running). Files persist between commands; one runs at a time and processes it leaves behind are stopped when it ends. network registries (only in a workspace created with it) lets this command download packages from allowed registries. Several commands: run_batch.",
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
                        "waitSeconds":{"type":"integer","minimum":0,"maximum":20,"default":0,
                            "description":"Wait up to this long for the end and answer with the result (logTail). Expired: the id and status running; it keeps running."},
                        "idempotencyKey":key}),
                ),
                execution.clone(),
            ),
            Access::Push,
            "/executions",
            &["command", "workingDirectory", "env", "timeoutSeconds", "network", "maxOutputBytes", "pty", "idempotencyKey", "waitSeconds"],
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
        {
            let mut cancel = write(
                read(
                    "cancel_execution",
                    "Stop a running execution and everything it started, or with batchId a batch: its running step stops and no further step starts. Files written so far stay. Does nothing when it already ended.",
                    ("/executions/", Some("executionId"), &[], Shape::Json),
                    (&["repo"], json!({"repo":segment,"executionId":segment,
                        "batchId":{"type":"string","minLength":1,"description":"A batch from run_batch, instead of executionId."}})),
                    execution.clone(),
                ),
                Access::Push,
                "/cancel",
                &[],
            );
            cancel.input_schema["oneOf"] =
                json!([{"required":["executionId"]},{"required":["batchId"]}]);
            cancel
        },
        write(
            read(
                "run_batch",
                "Run up to 20 shell commands one after another in a workspace with one call: a whole phase such as inspect, build, test and clean up. Each step is a normal execution with its own exit code, duration and last lines; a failing step stops the rest unless continueOnError. Prefer the project's scripts (make, npm, cargo, docker compose). waitSeconds (up to 20) answers when the batch ends within it; else follow with get_batch. A lost or interrupted step is never run again.",
                ("/workspaces/", Some("workspaceId"), &[], Shape::Json),
                (
                    &["repo", "workspaceId", "steps", "idempotencyKey"],
                    json!({"repo":segment,"workspaceId":segment,
                        "steps":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object",
                            "required":["command"],"additionalProperties":false,"properties":{
                                "name":{"type":"string","minLength":1,"maxLength":80},
                                "command":{"type":"string","minLength":1,"description":"A shell command, as for start_execution."},
                                "workingDirectory":{"type":"string","minLength":1},
                                "timeoutSeconds":{"type":"integer","minimum":1,"maximum":86400,"description":"Sandbox: up to 600. Native session: up to 86400. Default 120."},
                                "continueOnError":{"type":"boolean","default":false,"description":"Run the next step even when this one exits non-zero."},
                                "tailLines":{"type":"integer","minimum":0,"maximum":200,"default":20,"description":"Last lines of output in the result."}}}},
                        "env":{"type":"object","maxProperties":64,"additionalProperties":{"type":"string"},
                            "description":"Environment for every step. Values are not stored, but output that prints them is."},
                        "maxOutputBytes":{"type":"integer","minimum":1024,"maximum":1048576,"default":1048576,"description":"Per step."},
                        "waitSeconds":{"type":"integer","minimum":0,"maximum":20,"default":0},
                        "idempotencyKey":key}),
                ),
                (&["id", "status", "steps"], json!({"id":string,"workspaceId":string,
                    "status":{"type":"string","enum":["running","completed","failed","cancelled","interrupted"]},
                    "currentStep":integer,"stepCount":integer,"failedSteps":integer,"error":{"anyOf":[string,{"type":"null"}]},
                    "steps":array,"truncated":{"type":"boolean"}})),
            ),
            Access::Push,
            "/batches",
            &["steps", "env", "maxOutputBytes", "waitSeconds", "idempotencyKey"],
        ),
        read(
            "get_batch",
            "Status and per-step results of a batch from run_batch: each step's status (pending, running, completed, failed, cancelled, interrupted, skipped), exit code, duration, executionId and last lines. waitSeconds (up to 20) waits for the end. A step's full output: get_execution_logs with its executionId.",
            ("/batches/", Some("batchId"), &["waitSeconds"], Shape::Json),
            (
                &["repo", "batchId"],
                json!({"repo":segment,"batchId":segment,
                    "waitSeconds":{"type":"integer","minimum":0,"maximum":20,"default":0}}),
            ),
            (&["id", "status", "steps"], json!({"id":string,"status":string,"steps":array})),
        ),
        delete,
        apply,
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
        browser(
            "browser_navigate",
            "Native sessions: open a URL in the session's browser on the device (loopback addresses such as http://localhost:5173/, and origins the device's owner allowed), or reload=true (after code changes), back or forward. viewport switches device size, engine the browser (chromium by default, firefox, webkit). Returns url, title, HTTP status and new console errors and failed requests; screenshot=true adds a picture.",
            "/browser/navigate",
            &["url", "reload", "back", "forward", "viewport", "engine", "waitUntil", "screenshot", "fullPage"],
            json!({"url":{"type":"string","maxLength":4096},"reload":{"type":"boolean"},"back":{"type":"boolean"},
                "forward":{"type":"boolean"},"viewport":viewport.clone(),
                "engine":{"type":"string","enum":["chromium","firefox","webkit"],"description":"Browser engine; default chromium. Switching reopens the page in that engine (one the device's owner installed). Stays until changed."},
                "waitUntil":{"type":"string","enum":["load","domcontentloaded","networkidle","commit"],"default":"load"},
                "screenshot":{"type":"boolean","default":false},"fullPage":{"type":"boolean","default":false}}),
        ),
        browser(
            "browser_screenshot",
            "Native sessions: a picture of the current page (PNG, or JPEG when large) that you can look at, plus where the full-size file is kept on the device. fullPage for the whole page (up to 8000 px), a target (selector, role+name, text...) for one element, viewport for another device size.",
            "/browser/screenshot",
            &["viewport", "fullPage", "format", "selector", "role", "name", "label", "placeholder", "testId", "text", "exact", "index"],
            {
                let mut properties = target.clone();
                properties["viewport"] = viewport.clone();
                properties["fullPage"] = json!({"type":"boolean","default":false});
                properties["format"] = json!({"type":"string","enum":["auto","png","jpeg"],"default":"auto"});
                properties
            },
        ),
        browser(
            "browser_inspect",
            "Native sessions: the current page as text. mode aria: accessibility tree (roles, names, states); text: visible text; html: outerHTML; layout: per element its box, visibility, whether it is covered by another element or overflowing, and key styles (colors, font, display), plus page overflow. selector narrows it (CSS or Playwright selector).",
            "/browser/inspect",
            &["mode", "selector", "limit", "maxBytes"],
            json!({"mode":{"type":"string","enum":["aria","text","html","layout"],"default":"aria"},
                "selector":{"type":"string","maxLength":1000},
                "limit":{"type":"integer","minimum":1,"maximum":100,"default":20,"description":"layout: elements returned."},
                "maxBytes":{"type":"integer","minimum":1024,"maximum":131072,"default":32768}}),
        ),
        browser(
            "browser_interact",
            "Native sessions: act on the page like a user. action click, hover, focus, fill (value), type (value, key by key), clear, press (key, e.g. Enter), select (value/values), check, uncheck, scroll (target, or x/y), wait (target state, or ms). Target an element by selector, role+name, label, placeholder, testId or text. Returns new console errors and failed requests; screenshot=true adds a picture.",
            "/browser/interact",
            &["action", "selector", "role", "name", "label", "placeholder", "testId", "text", "exact", "index",
              "value", "values", "key", "x", "y", "ms", "state", "clickCount", "button", "screenshot"],
            {
                let mut properties = target.clone();
                for (name, schema) in [
                    ("action", json!({"type":"string","enum":["click","hover","focus","fill","type","clear","press","select","check","uncheck","scroll","wait"]})),
                    ("value", json!({"type":"string","maxLength":65536})),
                    ("values", json!({"type":"array","items":{"type":"string"},"maxItems":100})),
                    ("key", json!({"type":"string","maxLength":64,"description":"Playwright key name: Enter, Tab, Escape, ArrowDown, Control+A..."})),
                    ("x", json!({"type":"number"})),
                    ("y", json!({"type":"number","description":"scroll: pixels to scroll down."})),
                    ("ms", json!({"type":"integer","minimum":0,"maximum":15000})),
                    ("state", json!({"type":"string","enum":["visible","hidden","attached","detached"]})),
                    ("clickCount", json!({"type":"integer","minimum":1,"maximum":3})),
                    ("button", json!({"type":"string","enum":["left","right","middle"]})),
                    ("screenshot", json!({"type":"boolean","default":false})),
                ] {
                    properties[name] = schema;
                }
                properties
            },
        ),
        browser(
            "browser_console",
            "Native sessions: console messages and uncaught page errors (level pageerror) of the session's browser, oldest first, and navigations it blocked. Pass nextAfter as after to get only newer ones.",
            "/browser/console",
            &["after", "levels", "limit"],
            json!({"after":{"type":"integer","minimum":0},
                "levels":{"type":"array","items":{"type":"string","enum":["log","debug","info","error","warning","pageerror","blocked"]}},
                "limit":{"type":"integer","minimum":1,"maximum":200,"default":50}}),
        ),
        browser(
            "browser_network",
            "Native sessions: requests of the session's browser with method, URL, type, status, time and failure, oldest first (secret-looking headers and query values redacted). failedOnly for errors, headers=true for headers, bodyOf=<seq> for one response body (text, bounded). Pass nextAfter as after for newer ones.",
            "/browser/network",
            &["after", "failedOnly", "urlContains", "types", "limit", "headers", "bodyOf", "maxBytes"],
            json!({"after":{"type":"integer","minimum":0},"failedOnly":{"type":"boolean","default":false},
                "urlContains":{"type":"string","maxLength":500},
                "types":{"type":"array","items":{"type":"string","enum":["document","stylesheet","image","media","font","script","xhr","fetch","websocket","manifest","other"]}},
                "limit":{"type":"integer","minimum":1,"maximum":200,"default":50},"headers":{"type":"boolean","default":false},
                "bodyOf":{"type":"integer","minimum":1},"maxBytes":{"type":"integer","minimum":1024,"maximum":131072,"default":32768}}),
        ),
        browser(
            "browser_request_handoff",
            "Native sessions: hand the browser to the person at the device for what you must not do or see: signing in, MFA, a CAPTCHA. Opens the page (url, or the current one) in a visible window there with the same profile and allowed origins; you see nothing of it. Until they press Resume AI or Cancel, other browser tools answer handoff_active. Never ask for credentials instead. Then call browser_handoff_status with wait=20.",
            "/browser/handoff",
            &["url", "reason", "timeoutSeconds"],
            json!({"url":{"type":"string","maxLength":4096,"description":"Where the person starts, e.g. the app's sign-in page. Default: the current page."},
                "reason":{"type":"string","maxLength":300,"description":"Shown to the person, e.g. 'Sign in to ProcuraX so I can check the orders page'."},
                "timeoutSeconds":{"type":"integer","minimum":30,"maximum":1800,"default":600,"description":"After this the window closes and the handoff counts as timed_out."}}),
        ),
        browser(
            "browser_handoff_status",
            "Native sessions: whether the person handed the browser back. handoff: waiting, resuming, resumed (the browser is yours again, signed in; page tells where), cancelled, timed_out, failed or none. wait (seconds, up to 20) returns as soon as it ends. Never contains what the person typed or which pages they saw.",
            "/browser/handoff_status",
            &["wait"],
            json!({"wait":{"type":"integer","minimum":0,"maximum":20,"default":0}}),
        ),
        browser(
            "browser_read_artifact",
            "Read the original PNG of a screenshot in this native workspace, using its artifactId. Returns a bounded Base64 chunk, total bytes, SHA-256, nextOffset and eof. No shell, network, arbitrary path or other workspace access. Only while the workspace remains authorized and screenshot retained.",
            "/browser/artifact_read",
            &["artifactId", "offset", "length"],
            json!({"artifactId":{"type":"string","minLength":106,"maxLength":106},
                "offset":{"type":"integer","minimum":0,"default":0},
                "length":{"type":"integer","minimum":1,"maximum":65536,"default":65536}}),
        ),
        browser(
            "browser_upload_artifact_notion",
            "Upload an original screenshot directly to a prepared Notion file upload. Requires explicit authorization to send this artifact to Notion, the short-lived upload_url and authorization header from Notion create_file_upload. Fixed HTTPS api.notion.com endpoint, no redirects. Returns provider receipt, not file bytes. Never place credentials in shell commands.",
            "/browser/artifact_upload_notion",
            &["artifactId", "uploadUrl", "authorization"],
            json!({"artifactId":{"type":"string","minLength":106,"maxLength":106},
                "uploadUrl":{"type":"string","maxLength":512},
                "authorization":{"type":"string","maxLength":4096}}),
        ),
        browser(
            "browser_close",
            "Native sessions: close the session's browser (it also closes when the session ends, or after 30 idle minutes); during a handoff it cancels it and closes the person's window. Its profile, with cookies, stays on the device for the next time.",
            "/browser/close",
            &[],
            json!({}),
        ),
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

/// A browser tool (S4): POST to the session's browser endpoint, `push` access, content-only result.
fn browser(
    name: &'static str,
    description: &'static str,
    suffix: &'static str,
    body: &'static [&'static str],
    mut properties: Value,
) -> Tool {
    properties["repo"] = json!({"type":"string","minLength":1});
    properties["workspaceId"] = json!({"type":"string","minLength":1});
    let required: &[&str] = match suffix {
        "/browser/artifact_read" => &["repo", "workspaceId", "artifactId"],
        "/browser/artifact_upload_notion" => &[
            "repo",
            "workspaceId",
            "artifactId",
            "uploadUrl",
            "authorization",
        ],
        _ => &["repo", "workspaceId"],
    };
    let mut tool = write(
        read(
            name,
            description,
            ("/workspaces/", Some("workspaceId"), &[], Shape::Browser),
            (required, properties),
            (&["url"], json!({"url":{"type":"string"}})),
        ),
        Access::Push,
        suffix,
        body,
    );
    tool.destructive = false;
    // They only look (the app's state stays as it is): no confirmation needed in clients. The
    // REST handler still requires push access, like every browser operation.
    tool.read_only = matches!(
        suffix,
        "/browser/screenshot"
            | "/browser/inspect"
            | "/browser/console"
            | "/browser/network"
            | "/browser/handoff_status"
            | "/browser/artifact_read"
    );
    tool
}

/// A browser answer as MCP content: the JSON as text and, when it holds a screenshot, the picture
/// as an image block after it. No structuredContent: ChatGPT then shows the model only that
/// (S4.0). A picture that does not fit next to the text is left out, with a note.
pub(super) fn browser_result(mut value: Value, limit: usize) -> Value {
    let image = value
        .get_mut("screenshot")
        .and_then(Value::as_object_mut)
        .and_then(|shot| shot.remove("image"));
    let data_len = image
        .as_ref()
        .and_then(|image| image["data"].as_str())
        .map_or(0, str::len);
    let fits = data_len + 1024 < limit;
    if image.is_some() && !fits {
        value["screenshot"]["inline"] = json!(false);
        value["screenshot"]["note"] = json!(
            "Too large for one answer; kept on the device. Use a selector or a smaller viewport."
        );
    }
    let room = if fits {
        limit - data_len - 1024
    } else {
        limit - 1024
    };
    let mut text = value.to_string();
    if text.len() > room {
        let mut end = room.saturating_sub(120);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(" … [truncated: ask for less, e.g. a selector, limit or maxBytes]");
    }
    let mut content = vec![json!({"type":"text","text":text})];
    if let (Some(image), true) = (image, fits) {
        content.push(json!({"type":"image","data":image["data"],"mimeType":image["mimeType"]}));
    }
    json!({"content":content,"isError":false})
}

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
