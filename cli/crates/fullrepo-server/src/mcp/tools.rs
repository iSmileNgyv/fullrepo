mod authoring;
pub(super) mod workspace;

use super::{Failure, InternalUser};
use crate::{
    auth::User,
    error::ErrorMetadata,
    files::{ContentRange, ContentRef},
    pulls::PullPage,
    repositories::Access,
    AppState,
};
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::Request,
    http::{Method, StatusCode},
    Router,
};
use serde_json::{json, Value};
use std::{fmt::Write, sync::LazyLock};
use tower::ServiceExt;
use url::form_urlencoded;

const REPOSITORIES: &str = "/api/repositories";
const TREE_LIMIT: usize = 1000;

#[derive(Clone, Copy)]
enum Shape {
    Json,
    Repositories,
    Tree,
    File,
    History,
    Commit,
    Pulls,
    WriteDoc,
    Rules,
    TaskScope,
    FinishTask,
    AutomationRuns,
    Graph,
    /// Incremental context: GET with list arguments joined like graph queries.
    Context,
    /// A commit whose plain-text changes and edits become REST changes.
    CommitFiles,
    ImageProbe,
    /// S4 browser of a native session: text and, for screenshots, an image; no structuredContent.
    Browser,
}

struct Rest {
    method: Method,
    path: &'static str,
    path_arg: Option<&'static str>,
    query: &'static [&'static str],
    shape: Shape,
    // Appended after the path argument; the JSON body of a write is `body` taken from the arguments.
    suffix: &'static str,
    body: &'static [&'static str],
}

pub(super) struct Tool {
    pub name: &'static str,
    description: &'static str,
    input_schema: Value,
    output_schema: Value,
    // REST handlers enforce this permission on each dispatch.
    permission: Option<Access>,
    pub read_only: bool,
    pub write_enabled: bool,
    destructive: bool,
    rest: Rest,
}

/// Every tool this server offers.
pub(super) fn registry(state: &AppState) -> impl Iterator<Item = &'static Tool> {
    let experimental = if state.config.fullrepo.runners.enabled {
        workspace::TOOLS.as_slice()
    } else {
        &[]
    };
    TOOLS.iter().chain(experimental)
}

static TOOLS: LazyLock<[Tool; 45]> = LazyLock::new(|| {
    let string = json!({"type":"string"});
    let segment = json!({"type":"string","minLength":1});
    let reference = json!({"type":"string","description":"Branch, tag or commit ID; default branch if omitted."});
    let array = json!({"type":"array","items":{"type":"object"}});
    let nullable_string = json!({"anyOf":[{"type":"string"},{"type":"null"}]});
    let integer = json!({"type":"integer"});
    let texts = json!({"type":"array","maxItems":30,"items":{"type":"string","minLength":1}});
    let line_number = json!({"type":"integer","minimum":1});
    let object = json!({"type":"object"});
    let skip_reason = json!({"type":"string","enum":["binary","too_large","error"]});
    let coverage = json!({"type":"object","required":["pending","skipped","skippedPaths","maxFileBytes"],
        "properties":{"pending":integer,"maxFileBytes":integer,
            "skipped":{"type":"object","required":["binary","tooLarge","error"],
                "properties":{"binary":integer,"tooLarge":integer,"error":integer}},
            "skippedPaths":{"type":"array","maxItems":20,"items":{"type":"object",
                "required":["path","reason"],"properties":{"path":string,"reason":skip_reason}}}}});
    let page_size = json!({"type":"integer","minimum":1,"maximum":100,"default":30});
    let include_candidates = json!({"type":"boolean","default":false,
        "description":"Also list candidate links: guesses by unique name, not proven. Never treat them as facts."});
    let graph_output = |extra: Value| {
        let mut properties = json!({"commit":string,"ref":string,"coverage":object,
            "status":{"type":"string","enum":["ready","partial","building","failed"]}});
        properties
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        (&["commit", "status"][..], properties)
    };
    let mut get_impact = read(
        "get_impact",
        "What a change can break, before reading code: start from files (paths), one symbol (path#name) or a commit range (base and head; changed lines are mapped to symbols). Returns impacted files and symbols by distance with the weakest link on the way (exact or resolved); includeCandidates adds candidate links separately, which are guesses. dynamic (imports or calls computed at runtime) and notAnalyzed files may have dependents the graph cannot see. status building means retry in a few seconds; partial means some blobs are not indexed yet (see coverage).",
        ("/graph/impact", None, &[], Shape::Graph),
        (
            &["repo"],
            json!({"repo":segment,"ref":reference,
                "paths":{"type":"array","items":segment,"minItems":1,"maxItems":50,"description":"Repository paths."},
                "symbol":{"type":"string","minLength":1,"description":"path#name, e.g. src/a.ts#Foo.bar."},
                "base":{"type":"string","minLength":1,"description":"With head: compare two refs."},
                "head":{"type":"string","minLength":1},
                "depth":{"type":"integer","minimum":1,"maximum":5,"default":2},
                "includeCandidates":include_candidates}),
        ),
        graph_output(json!({"changed":array,"impacted":array,"candidates":array,"dynamic":array,
            "notAnalyzed":array,"depth":integer})),
    );
    get_impact.input_schema["oneOf"] =
        json!([{"required":["paths"]},{"required":["symbol"]},{"required":["base","head"]}]);
    let known = |extra: Value| {
        let mut properties = json!({"path":segment,"hash":segment});
        properties
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let required: Vec<&String> = properties.as_object().unwrap().keys().collect();
        json!({"type":"array","minItems":1,"maxItems":500,"items":{"type":"object",
            "required":required,"properties":properties,"additionalProperties":false}})
    };
    let mut read_file = read(
        "read_file",
        "Read one file at a ref, whole or a line range (startLine/endLine, 1-based, inclusive). For several files, or a whole symbol by name, use read_files. The result has the file's hash: pass it back as knownHash and an unchanged file returns unchanged=true without content.",
        ("/content/", Some("path"), &["ref", "startLine", "endLine", "knownHash"], Shape::File),
        (
            &["repo", "path"],
            json!({"repo":segment,"path":segment,"ref":reference,"startLine":line_number,"endLine":line_number,
                "knownHash":{"type":"string","minLength":1,"description":"Hash from an earlier read_file, get_code_context or get_changes_since."}}),
        ),
        (
            &[
                "path",
                "ref",
                "commit",
                "size",
                "truncated",
                "binary",
                "content",
            ],
            json!({
                "path":string,"ref":nullable_string,"commit":nullable_string,"size":integer,
                "truncated":{"type":"boolean"},"binary":{"type":"boolean"},"content":nullable_string,
                "startLine":integer,"endLine":integer,"totalLines":integer,"hash":nullable_string,
                "unchanged":{"type":"boolean"}
            }),
        ),
    );
    read_file.output_schema["anyOf"]
        .as_array_mut()
        .unwrap()
        .push(json!({"required":["path","commit","hash","unchanged"],
            "properties":{"unchanged":{"const":true}}}));
    let mut read_files = read(
        "read_files",
        "Read up to 20 files, line ranges or whole symbols at one ref in one call. Per item: path, and startLine/endLine or symbol (a name or Class.method, Rust also Type.method), and knownHash (unchanged=true, no content). Content stops at maxBytes in total, at a whole line: the cut item has truncated and an earlier endLine, later items are listed in omitted. An item error (file_not_found, symbol_not_found, ambiguous_symbol with matches to pick from, binary, too_large, not_analyzed) does not fail the others.",
        ("/context/read", None, &[], Shape::Json),
        (
            &["repo", "files"],
            json!({"repo":segment,"ref":reference,
                "files":{"type":"array","minItems":1,"maxItems":20,"items":{"type":"object","required":["path"],
                    "additionalProperties":false,"properties":{"path":segment,"startLine":line_number,"endLine":line_number,
                        "symbol":segment,"knownHash":segment}}},
                "maxBytes":{"type":"integer","minimum":1000,"default":100000,"description":"Content bytes in total, at most the response limit minus 4096."}}),
        ),
        (
            &["ref", "commit", "files"],
            json!({"ref":string,"commit":string,"files":array,"truncated":{"type":"boolean"},"omitted":{"type":"array"}}),
        ),
    );
    read_files.rest.method = Method::POST;
    read_files.rest.body = &["ref", "files", "maxBytes"];
    let mut check_freshness = read(
        "check_freshness",
        "Check whether file and symbol hashes you got earlier (read_file, read_files, get_code_context, get_changes_since) still hold at a ref, without reading code. Symbols are given as path, name (as in get_code_context) and hash. Each item comes back fresh, changed (current hash; for symbols the current lines), deleted, moved (same content at another path), missing (symbol gone) or not_analyzed. A fresh symbol also returns its current lines, which move when code above it changes.",
        ("/context/freshness", None, &[], Shape::Json),
        (
            &["repo"],
            json!({"repo":segment,"ref":reference,"files":known(json!({})),
                "symbols":known(json!({"name":{"type":"string","minLength":1}}))}),
        ),
        (
            &["ref", "commit", "fresh", "stale", "files", "symbols"],
            json!({"ref":string,"commit":string,"fresh":integer,"stale":integer,"files":array,"symbols":array}),
        ),
    );
    check_freshness.input_schema["anyOf"] =
        json!([{"required":["files"]},{"required":["symbols"]}]);
    check_freshness.rest.method = Method::POST;
    check_freshness.rest.body = &["ref", "files", "symbols"];
    let mut get_commit = read(
        "get_commit",
        "Inspect one commit by branch, tag or commit ID; patch adds its diff. includeFiles=false leaves out the path-to-hash map of the whole tree, which is large.",
        ("/commits/", Some("ref"), &[], Shape::Commit),
        (
            &["repo"],
            json!({"repo":segment,
                "ref":{"type":"string","minLength":1,"description":"Branch name, tag name, or commit ID."},
                "id":{"type":"string","minLength":1,"description":"Legacy alias for ref."},
                "patch":{"type":"boolean","default":false},
                "includeFiles":{"type":"boolean","default":true,"description":"false leaves out files, the path-to-hash map of the whole tree."}}),
        ),
        (&["id"], json!({"id":string,"diff":{"type":"object"}})),
    );
    get_commit.input_schema["oneOf"] = json!([{"required":["ref"]},{"required":["id"]}]);
    let date = json!({"type":"string","description":"UTC date in YYYY-MM-DD format."});
    let doc_section = json!({"type":"string","enum":["docs","context","reports"]});
    let doc_version = json!({"type":"integer","minimum":1,"maximum":i32::MAX});
    let mut write_doc = write(
        read(
            "write_doc",
            "Create or update a Markdown doc. Keep docs short and factual. To update, pass the baseVersion from read_doc. A 409 means someone else changed the doc: re-read it and merge your changes.",
            ("/docs", None, &[], Shape::WriteDoc),
            (
                &["repo", "title", "content"],
                json!({"repo":segment,"id":integer,"section":doc_section,
                    "contextKind":{"type":"string","enum":["overview","architecture","business_rules","coding_standards","access_rules","known_issues"]},
                    "parentId":integer,"title":segment,"content":string,"baseVersion":doc_version,"message":string}),
            ),
            (&["id", "version", "content"], json!({"id":integer,"version":integer,"content":string})),
        ),
        Access::Push,
        "",
        &["section", "contextKind", "parentId", "title", "content", "baseVersion", "message"],
    );
    let mut pull_checks = read(
        "get_pull_checks",
        "Show whether a pull request can be merged: each enabled rule as passed or failed with the reason, and the human approvals it has and needs.",
        ("/pull-requests/", Some("id"), &[], Shape::Json),
        (&["repo", "id"], json!({"repo":segment,"id":integer})),
        (
            &["mergeable", "checks", "approvals"],
            json!({"mergeable":{"type":"boolean"},"checks":array,"approvals":{"type":"object"}}),
        ),
    );
    pull_checks.rest.suffix = "/checks";
    let [create_branch, commit_files, create_pull] = authoring::tools();
    write_doc.input_schema["dependentRequired"] = json!({"id":["baseVersion"]});
    [
        read(
            "list_repositories",
            "List repositories you can read. Their key is the repo argument of the other tools.",
            ("/api/repositories", None, &[], Shape::Repositories),
            (&[], json!({})),
            (&["repositories"], json!({"repositories":array})),
        ),
        read(
            "get_tree",
            "List one directory at a ref (one level, not recursive). Up to 1000 entries per call; nextOffset continues. To find files by name use search type=path; for a summary of the whole repository use get_repo_map.",
            ("/tree", None, &["ref", "path"], Shape::Tree),
            (
                &["repo"],
                json!({"repo":segment,"ref":reference,"path":{"type":"string","description":"Directory; default the repository root."},
                    "offset":{"type":"integer","minimum":0,"default":0,"description":"nextOffset of the previous call."}}),
            ),
            (
                &["entries"],
                json!({"entries":array,"truncated":{"type":"boolean"},
                    "nextOffset":{"anyOf":[{"type":"integer"},{"type":"null"}]}}),
            ),
        ),
        read_file,
        read_files,
        read(
            "search",
            "Find code, paths, symbols, docs, commits, findings, pull requests, tasks and releases you can read. type=all (default) returns a short page per type; give one type for more results and offset. Code, path and symbol results are for one ref; branch filters commits, findings and pull requests. exact matches whole words or equal names. index.pending > 0 means indexing is still running and results may be incomplete; files in index.skipped were not searched by content. Several short queries with synonyms work better than one long query. Where a symbol is used: find_references.",
            ("/search", None, &["q", "type", "ref", "mode", "case", "exact", "path", "ext", "kind", "section", "branch", "limit", "offset", "context"], Shape::Json),
            (
                &["repo", "q"],
                json!({"repo":segment,"q":{"type":"string","minLength":1,"maxLength":200},
                    "type":{"type":"string","enum":crate::search::TYPES.into_iter().chain(["all"]).collect::<Vec<_>>()},
                    "ref":{"type":"string","description":"Branch, tag, or commit for code, path, and symbol."},
                    "mode":{"type":"string","enum":["text","regex"],"description":"Regex is available with type=code."},"case":{"type":"boolean"},
                    "exact":{"type":"boolean","description":"Match whole words in text mode and equal file or symbol names."},
                    "section":{"type":"string","enum":crate::search::DOC_SECTIONS,"description":"Filter docs by section."},
                    "branch":{"type":"string","description":"Filter commits, findings, and either branch of a pull request."},
                    "path":{"type":"string","description":"Path prefix."},
                    "ext":{"type":"string","description":"Comma-separated file extensions."},
                    "kind":{"type":"string","enum":["function","method","class","struct","interface","trait","enum","type","const","module"]},
                    "limit":{"type":"integer","minimum":1,"maximum":100,"description":"Per type; default 5 with type all, else 20."},
                    "offset":{"type":"integer","minimum":0,"description":"Use only with a single search type."},
                    "context":{"type":"integer","minimum":0,"maximum":5}}),
            ),
            (
                &["query", "type", "ref", "commit", "index"],
                json!({"query":string,"type":string,"ref":string,"commit":nullable_string,"index":coverage,
                    "code":object,"path":object,"symbol":object,"docs":object,"commits":object,"findings":object,
                    "pulls":object,"tasks":object,"releases":object}),
            ),
        ),
        read(
            "get_file_outline",
            "List the symbols of one file at a ref with kind and start line. To read one symbol whole, read_files with symbol needs no outline. status pending means the file is not indexed yet; binary, too_large or error say why it has no symbols.",
            ("/outline", None, &["path", "ref"], Shape::Json),
            (&["repo", "path"], json!({"repo":segment,"path":segment,"ref":reference})),
            (
                &["path", "ref", "commit", "indexed", "status", "symbols"],
                json!({"path":string,"ref":string,"commit":string,"indexed":coverage,"symbols":array,
                    "status":{"type":"string","enum":["text","binary","too_large","error","pending"]}}),
            ),
        ),
        read(
            "get_repo_map",
            "Overview of a repository or one directory without reading files: per directory its files, languages, symbols, main exported names, entry points (files nobody imports) and dependencies between directories (exact and resolved links; candidate links, which are guesses, are never counted). unanalyzed counts files without analysis. status building means retry in a few seconds; partial means some blobs are not indexed yet (see coverage).",
            ("/graph/map", None, &[], Shape::Graph),
            (
                &["repo"],
                json!({"repo":segment,"ref":reference,"path":{"type":"string","description":"Directory; default the repository root."},
                    "depth":{"type":"integer","minimum":1,"maximum":4,"default":2}}),
            ),
            graph_output(json!({"dirs":array,"dirDeps":array})),
        ),
        read(
            "get_dependencies",
            "What one file imports and uses, and which files use it (usedBy). exact = static import resolved to a file; resolved = name bound by an import to an existing definition; includeCandidates adds candidate links, which are guesses. ambiguous lists names with several definitions (not linked); dynamic lists imports or calls computed at runtime. Missing links prove nothing when analyzed=false (reason says why). One symbol: find_references; effects further away: get_impact.",
            ("/graph/file", None, &[], Shape::Graph),
            (
                &["repo", "path"],
                json!({"repo":segment,"path":segment,"ref":reference,
                    "direction":{"type":"string","enum":["imports","dependents","both"],"default":"both"},
                    "includeCandidates":include_candidates}),
            ),
            graph_output(json!({"path":string,"lang":nullable_string,"analyzed":{"type":"boolean"},
                "symbols":array,"imports":array,"uses":array,"usedBy":array,"ambiguous":array,"dynamic":array})),
        ),
        read(
            "find_references",
            "Find where one symbol is used. symbol is a name or Class.method; several matches in the file are refused with the list. resolved = name bound by an import to this definition; includeCandidates adds candidate references (guesses by unique name). ambiguous.count is the number of references whose name has several definitions and that were not linked.",
            ("/graph/symbol", None, &[], Shape::Graph),
            (
                &["repo", "path", "symbol"],
                json!({"repo":segment,"path":segment,"symbol":segment,"ref":reference,
                    "includeCandidates":include_candidates}),
            ),
            graph_output(json!({"definition":object,"references":array,"ambiguous":object})),
        ),
        get_impact,
        read(
            "get_code_context",
            "Facts about a set of files in one call, within budget characters: per file its hash, lines, symbols with line ranges and hashes, imports and usedBy (exact and resolved); open findings and docs bound to these files; enabled rule kinds; project context headings; hashes of the files one link away. Give paths, or taskRef for the files the task branch changed. Over budget, symbol lists and then files are left out (omitted). Keep the hashes and commit for check_freshness or knownHash later. Nothing here is written by an AI.",
            ("/context/files", None, &[], Shape::Context),
            (
                &["repo"],
                json!({"repo":segment,"ref":reference,
                    "paths":{"type":"array","items":segment,"minItems":1,"maxItems":50,"description":"Repository file paths."},
                    "taskRef":{"type":"string","minLength":1,"description":"Use the files changed on this task's branch (and that branch as ref)."},
                    "budget":{"type":"integer","minimum":1000,"maximum":200000,"default":20000,"description":"Maximum response size in characters."}}),
            ),
            (
                &["ref", "commit", "files"],
                json!({"ref":string,"commit":string,"graph":string,"files":array,"neighbors":array,"findings":array,
                    "docs":array,"rules":{"type":"array"},"projectContext":array,"missing":{"type":"array"},
                    "truncated":{"type":"boolean"},"omitted":object}),
            ),
        ),
        read(
            "get_changes_since",
            "What changed since a commit you already know (since, e.g. an earlier asOf or commit) up to ref, without patches: files with status (renames included), hashes and line counts; symbols changed, added or removed with ranges and hashes; outsideSymbols = changed line ranges inside no symbol (imports, top-level code: read them with read_file or compare); files one link away that may be affected (exact and resolved); findings and docs on the changed files; rules changed since. Use asOf as since next time. paths limits it to files or folders. For patches use compare.",
            ("/context/changes", None, &[], Shape::Context),
            (
                &["repo", "since"],
                json!({"repo":segment,"since":{"type":"string","minLength":1,"description":"Commit ID or ref you already know."},
                    "ref":reference,
                    "paths":{"type":"array","items":segment,"minItems":1,"maxItems":50,"description":"Files or folders."},
                    "limit":{"type":"integer","minimum":1,"maximum":500,"default":100}}),
            ),
            (
                &["since", "asOf", "unchanged", "files"],
                json!({"ref":string,"since":string,"asOf":string,"unchanged":{"type":"boolean"},"files":array,
                    "impact":object,"findings":array,"docs":array,"rules":array}),
            ),
        ),
        check_freshness,
        read(
            "list_commits",
            "Walk commit history from a branch tip or commit, newest first. Pass nextCursor as fromCommit for the next page. Commits leave out their file map unless includeFiles is true; for what changed use get_changes_since or compare.",
            (
                "/commits",
                None,
                &["branch", "limit", "fromCommit"],
                Shape::History,
            ),
            (
                &["repo"],
                json!({"repo":segment,"branch":{"type":"string","description":"Default branch if omitted."},
                    "fromCommit":{"type":"string","description":"Start at this commit, e.g. nextCursor of the previous page."},"limit":page_size,
                    "includeFiles":{"type":"boolean","default":false,"description":"Add each commit's path-to-hash map of the whole tree."}}),
            ),
            (
                &["commits", "hasMore", "nextCursor"],
                json!({
                    "commits":array,"hasMore":{"type":"boolean"},"nextCursor":nullable_string
                }),
            ),
        ),
        get_commit,
        read(
            "compare",
            "Diff two refs: changed files with stats and, unless patch is false, patches. paths keeps only these files or folders, which keeps patches small. Symbol-level changes and impact: get_changes_since.",
            ("/compare", None, &["base", "head", "patch", "paths"], Shape::Json),
            (
                &["repo", "base", "head"],
                json!({"repo":segment,"base":string,"head":string,"patch":{"type":"boolean","default":true},
                    "paths":{"type":"array","items":segment,"minItems":1,"maxItems":50,"description":"Files or folders."}}),
            ),
            (
                &["headCommitId", "files", "stats"],
                json!({"headCommitId":string,"files":array,"stats":{"type":"object"}}),
            ),
        ),
        read(
            "list_branches",
            "List repository branches and their tip commits.",
            ("/branches", None, &[], Shape::Json),
            (&["repo"], json!({"repo":segment})),
            (&["branches"], json!({"branches":array})),
        ),
        read(
            "list_pulls",
            "List pull requests, newest first, optionally filtered by status. Page with offset and nextOffset.",
            ("/pull-requests", None, &["status"], Shape::Pulls),
            (
                &["repo"],
                json!({"repo":segment,"status":{"type":"string","enum":["open","closed","merged"]},
                "limit":page_size,"offset":{"type":"integer","minimum":0,"maximum":i32::MAX,"default":0,"description":"nextOffset of the previous page."}}),
            ),
            (
                &["pullRequests", "totalCount", "nextOffset"],
                json!({
                    "pullRequests":array,"totalCount":integer,"nextOffset":{"anyOf":[{"type":"integer"},{"type":"null"}]}
                }),
            ),
        ),
        read(
            "get_pull",
            "Read one pull request by its numeric ID. Whether it can be merged: get_pull_checks.",
            ("/pull-requests/", Some("id"), &[], Shape::Json),
            (&["repo", "id"], json!({"repo":segment,"id":integer})),
            (&["id", "status"], json!({"id":integer,"status":string})),
        ),
        create_branch,
        commit_files,
        create_pull,
        write(
            read(
                "report_finding",
                "Report a concrete issue (bug, vulnerability, performance or quality problem) at a file and line range. \
                 Report only issues you can point to with file and lines; do not report guesses or style nits. \
                 Re-reporting an existing issue is fine: it is deduplicated and counts as a confirmation by you. \
                 You cannot close blocking (high/critical) findings; a human decides.",
                ("/findings", None, &[], Shape::Json),
                (
                    &["repo", "ref", "path", "category", "severity", "title"],
                    json!({"repo":segment,"ref":{"type":"string","minLength":1,"description":"Branch, tag or commit ID you looked at."},
                        "path":segment,"lineStart":{"type":"integer","minimum":1},"lineEnd":{"type":"integer","minimum":1},
                        "category":{"type":"string","enum":["security","bug","performance","quality","documentation","other"]},
                        "severity":{"type":"string","enum":["info","low","medium","high","critical"]},
                        "rule":string,"title":segment,"description":string,"pullId":integer}),
                ),
                (&["finding", "created"], json!({"finding":{"type":"object"},"created":{"type":"boolean"}})),
            ),
            Access::Read,
            "",
            &["ref", "path", "lineStart", "lineEnd", "category", "severity", "rule", "title", "description", "pullId"],
        ),
        read(
            "list_findings",
            "List findings of a repository, newest first, filtered by status, severity, category, path, branch, pull request or blocking. Page with before = nextBefore. Text search over findings: search type=findings.",
            (
                "/findings",
                None,
                &["status", "severity", "category", "path", "branch", "pullId", "blocking", "before", "limit"],
                Shape::Json,
            ),
            (
                &["repo"],
                json!({"repo":segment,
                    "status":{"type":"string","description":"Comma-separated: open, confirmed, dismissed, false_positive, fixed, needs_recheck."},
                    "severity":{"type":"string","description":"Comma-separated: info, low, medium, high, critical."},
                    "category":{"type":"string","description":"Comma-separated: security, bug, performance, quality, documentation, other."},
                    "path":{"type":"string","description":"File path, or a folder ending with /."},
                    "branch":string,"pullId":integer,
                    "blocking":{"type":"boolean","description":"true: high or critical and still open, confirmed or needs_recheck."},
                    "before":{"type":"integer","description":"nextBefore of the previous page."},
                    "limit":{"type":"integer","minimum":1,"maximum":200,"default":50}}),
            ),
            (&["findings", "nextBefore"], json!({"findings":array,"nextBefore":{"anyOf":[{"type":"integer"},{"type":"null"}]}})),
        ),
        read(
            "get_finding",
            "Read one finding with its reporters and status history.",
            ("/findings/", Some("id"), &[], Shape::Json),
            (&["repo", "id"], json!({"repo":segment,"id":integer})),
            (&["id", "status"], json!({"id":integer,"status":string})),
        ),
        write(
            read(
                "confirm_finding",
                "Confirm an existing finding you independently verified; you are added as a reporter. \
                 Two independent reporters make a finding more trustworthy. Only confirm what you checked yourself.",
                ("/findings/", Some("id"), &[], Shape::Json),
                (&["repo", "id"], json!({"repo":segment,"id":integer})),
                (&["finding", "created"], json!({"finding":{"type":"object"},"created":{"type":"boolean"}})),
            ),
            Access::Read,
            "/confirm",
            &[],
        ),
        write(
            read(
                "update_finding_status",
                "Change a finding's status (open, confirmed, dismissed, false_positive, fixed, needs_recheck) with a reason. \
                 Requires push permission. AI actors cannot close (dismiss, false_positive, fixed) a blocking finding \
                 (severity high/critical and still open); that needs a human.",
                ("/findings/", Some("id"), &[], Shape::Json),
                (
                    &["repo", "id", "status", "reason"],
                    json!({"repo":segment,"id":integer,
                        "status":{"type":"string","enum":["open","confirmed","dismissed","false_positive","fixed","needs_recheck"]},
                        "reason":segment}),
                ),
                (&["finding"], json!({"finding":{"type":"object"}})),
            ),
            Access::Push,
            "/status",
            &["status", "reason"],
        ),
        read(
            "get_project_context",
            "The repository's project context, written by its people: overview, architecture, business rules, coding standards, access rules and known issues. A good start on an unfamiliar repository.",
            ("/context", None, &[], Shape::Json),
            (&["repo"], json!({"repo":segment})),
            (&["sections"], json!({"sections":array})),
        ),
        read(
            "list_docs",
            "List active native docs, optionally filtered by section. Read one with read_doc; search type=docs finds text in them.",
            ("/docs", None, &["section"], Shape::Json),
            (&["repo"], json!({"repo":segment,"section":doc_section})),
            (&["pages"], json!({"pages":array})),
        ),
        read(
            "read_doc",
            "Read a Markdown doc, including its version and path bindings. Optionally select a historical version.",
            ("/docs/", Some("id"), &["version"], Shape::Json),
            (&["repo", "id"], json!({"repo":segment,"id":integer,"version":{"type":"integer","minimum":1,"maximum":i32::MAX,"description":"An earlier version; default the latest."}})),
            (&["id", "version", "content"], json!({"id":integer,"version":integer,"content":string})),
        ),
        write_doc,
        read(
            "get_rules",
            "List the repository rules that are enabled: blocked paths, protected paths and branches that need a pull request, secret scanning, required task references in commit messages, and merge gates. Check them before changing code so your commits are not rejected. AI actors cannot approve pull requests; a human must.",
            ("/rules", None, &[], Shape::Rules),
            (&["repo"], json!({"repo":segment})),
            (&["rules"], json!({"rules":array})),
        ),
        pull_checks,
        read(
            "get_task_scope",
            "For task tokens: the repository, task reference, the one branch you may change, your writable paths, whether you may merge, and when the token expires. Fails for tokens that are not task tokens. Any task of a repository: get_task.",
            ("", None, &[], Shape::TaskScope),
            (&[], json!({})),
            (
                &["repo", "taskRef", "branch", "writablePaths", "canMerge", "expiresAt"],
                json!({"repo":string,"taskRef":nullable_string,"branch":nullable_string,
                    "writablePaths":{"type":"array","items":string},"canMerge":{"type":"boolean"},"expiresAt":string}),
            ),
        ),
        write(
            read(
                "finish_task",
                "Call this when your task is over: saves your summary as the task's report page, revokes your task token and notifies \
                 subscribed webhooks. The token stops working afterwards. Only for task tokens that were created with a task reference.",
                ("", None, &[], Shape::FinishTask),
                (
                    &["status", "summary"],
                    json!({"status":{"type":"string","enum":["done","failed","cancelled"]},
                        "summary":{"type":"string","minLength":1,"description":"Markdown report of what was done, up to 50000 characters."}}),
                ),
                (&["token", "report"], json!({"token":{"type":"object"},"report":{"type":"object"}})),
            ),
            Access::Read,
            "",
            &["status", "summary"],
        ),
        read(
            "get_task",
            "Show the repository side of a task by its reference: its branch, tokens, changed files, blocked attempts, findings, pull requests and report pages.",
            ("/tasks/", Some("taskRef"), &[], Shape::Json),
            (&["repo", "taskRef"], json!({"repo":segment,"taskRef":segment})),
            (
                &["taskRef", "branch", "changes"],
                json!({"taskRef":string,"branch":string,"changes":{"type":"object"}}),
            ),
        ),
        write(
            read(
                "save_checkpoint",
                "Save where a task stands after each milestone, not only at the end (a client can stop at any time, e.g. a usage limit), so any AI client can continue without this conversation. The server records branch head, workspace, device, changed files (hashes) and executions; you add a short summary. expectedVersion: the latest version you read, 0 for the first; checkpoint_conflict means another client saved meanwhile. No secrets, logs or file contents: refer to commits, files, executions.",
                ("/checkpoints", None, &[], Shape::Json),
                (
                    &["repo", "expectedVersion", "summary"],
                    json!({"repo":segment,"taskRef":segment,"expectedVersion":{"type":"integer","minimum":0},
                        "branch":segment,"workspaceId":segment,"expectedChangesHash":segment,
                        "executionIds":{"type":"array","maxItems":20,"items":segment,"description":"Test runs; a running one is added."},
                        "summary":{"type":"object","required":["objective","nextAction"],"properties":{
                            "objective":segment,"acceptanceCriteria":texts,"completed":texts,"remaining":texts,
                            "decisions":{"type":"array","maxItems":30,"items":{"type":"object","required":["decision","reason"],
                                "properties":{"decision":segment,"reason":segment}}},
                            "blockers":texts,
                            "evidence":{"type":"array","maxItems":30,"items":{"type":"object","required":["label","ref"],
                                "properties":{"label":segment,"ref":segment}}},
                            "nextAction":segment}}}),
                ),
                (&["id", "version"], json!({"id":string,"version":integer})),
            ),
            Access::Push,
            "",
            &["taskRef", "expectedVersion", "branch", "workspaceId", "executionIds", "expectedChangesHash", "summary"],
        ),
        read(
            "get_checkpoint",
            "Continue a task: its latest checkpoint (or version) with freshness checked now: branch commits since, whether uncommitted workspace changes still match by hash, each execution's status (running, lost and interrupted are never repeated). Trust freshness over the summary; never reset or discard changes to match it. workspaceId compares another session.",
            ("/checkpoints/", Some("taskRef"), &["version", "workspaceId"], Shape::Json),
            (
                &["repo", "taskRef"],
                json!({"repo":segment,"taskRef":segment,"version":integer,"workspaceId":segment}),
            ),
            (&["id", "version", "freshness"], json!({"id":string,"version":integer,"freshness":object})),
        ),
        read(
            "list_checkpoints",
            "Your checkpoints: without taskRef the latest of each task, with taskRef its history (before pages back).",
            ("/checkpoints", None, &["taskRef", "before", "limit"], Shape::Json),
            (&["repo"], json!({"repo":segment,"taskRef":segment,"before":integer,"limit":integer})),
            (&["checkpoints"], json!({"checkpoints":array})),
        ),
        read(
            "get_repo_stats",
            "Get repository numbers for an inclusive UTC date period (default the last 7 days, at most 366). Call this before writing report commentary and use only numbers that these stats contain.",
            ("/stats", None, &["from", "to"], Shape::Json),
            (&["repo"], json!({"repo":segment,"from":date,"to":date})),
            (
                &["period", "generatedAt", "commits", "pulls", "findings", "docs", "tasks", "blocked"],
                json!({"period":{"type":"object"},"generatedAt":string,"commits":{"type":"object"},
                    "pulls":{"type":"object"},"findings":{"type":"object"},"docs":{"type":"object"},
                    "tasks":{"type":"object"},"blocked":{"type":"object"}}),
            ),
        ),
        write(
            read(
                "write_report",
                "Call get_repo_stats first and write Markdown commentary about those numbers. Never type numbers into the \
                 commentary that the stats do not contain. The server computes and attaches the real numbers to the report itself.",
                ("/reports", None, &[], Shape::Json),
                (
                    &["repo", "from", "to", "commentary"],
                    json!({"repo":segment,"from":date,"to":date,
                        "title":{"type":"string","minLength":1,"maxLength":200},
                        "commentary":{"type":"string","minLength":1,"maxLength":50000}}),
                ),
                (
                    &["id", "version", "content", "stats"],
                    json!({"id":integer,"version":integer,"content":string,"stats":{"type":"object"}}),
                ),
            ),
            Access::Push,
            "",
            &["from", "to", "title", "commentary"],
        ),
        write(
            read(
                "mark_doc_outdated",
                "Flag a doc as outdated and explain why. Flag outdated docs instead of guessing what is current.",
                ("/docs/", Some("id"), &[], Shape::Json),
                (&["repo", "id", "reason"], json!({"repo":segment,"id":integer,"reason":segment})),
                (&["id", "outdated"], json!({"id":integer,"outdated":{"type":"boolean"}})),
            ),
            Access::Push,
            "/outdated",
            &["reason"],
        ),
        read(
            "list_automation_runs",
            "List automation runs you can read, pending by default, across your repositories unless repo is given. Claim one run before starting work on it.",
            ("/automation-runs", None, &["status", "limit"], Shape::AutomationRuns),
            (&[], json!({"repo":segment,"status":{"type":"string","default":"pending",
                "enum":["pending","running","completed","failed","cancelled"]},
                "limit":{"type":"integer","minimum":1,"maximum":100}})),
            (&["runs"], json!({"runs":{"type":"array"}})),
        ),
        write(
            read(
                "claim_automation_run",
                "Claim one pending run. Follow its instructions and context, write results with the normal tools, then complete with the ids you created. Use server-computed numbers and never approve or merge.",
                ("/automation-runs/", Some("runId"), &[], Shape::Json),
                (&["repo", "runId"], json!({"repo":segment,"runId":integer})),
                (&["id", "status", "instructions", "context", "leaseExpiresAt"], json!({
                    "id":integer,"status":string,"instructions":string,"context":{"type":"object"},"leaseExpiresAt":string})),
            ),
            Access::Read,
            "/claim",
            &[],
        ),
        write(
            read(
                "complete_automation_run",
                "Complete a run you claimed with a summary and the finding, doc, and report ids you wrote during the claim.",
                ("/automation-runs/", Some("runId"), &[], Shape::Json),
                (&["repo", "runId", "status", "summary"], json!({"repo":segment,"runId":integer,
                    "status":{"type":"string","enum":["completed","failed"]},"summary":string,
                    "outputs":{"type":"object","additionalProperties":false,"properties":{
                        "findings":{"type":"array","items":integer},
                        "docs":{"type":"array","items":integer},
                        "reports":{"type":"array","items":integer}}},
                    "error":string,"retry":{"type":"boolean"}})),
                (&["id", "status"], json!({"id":integer,"status":string})),
            ),
            Access::Read,
            "/complete",
            &["status", "summary", "outputs", "error", "retry"],
        ),
    ]
});

fn read(
    name: &'static str,
    description: &'static str,
    (path, path_arg, query, shape): (
        &'static str,
        Option<&'static str>,
        &'static [&'static str],
        Shape,
    ),
    (required, properties): (&[&str], Value),
    (output_required, output_properties): (&[&str], Value),
) -> Tool {
    Tool {
        name,
        description,
        input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        output_schema: json!({"type":"object","properties":output_properties,"anyOf":[
            {"required":output_required},
            {"required":["truncated","message","partial"],"properties":{
                "truncated":{"const":true},"message":{"type":"string"},"partial":{"type":"string"}
            }},
            {"required":["error"],"properties":{"error":{"type":"string"}}}
        ]}),
        permission: if matches!(
            shape,
            Shape::Repositories | Shape::TaskScope | Shape::FinishTask | Shape::ImageProbe
        ) {
            None
        } else {
            Some(Access::Read)
        },
        read_only: true,
        write_enabled: false,
        destructive: false,
        rest: Rest {
            method: Method::GET,
            path,
            path_arg,
            query,
            shape,
            suffix: "",
            body: &[],
        },
    }
}

/// A write tool: POST with a JSON body. Permissions and rules are enforced by the REST handler.
fn write(
    mut tool: Tool,
    permission: Access,
    suffix: &'static str,
    body: &'static [&'static str],
) -> Tool {
    tool.permission = Some(permission);
    tool.read_only = false;
    tool.write_enabled = true;
    tool.rest.method = Method::POST;
    tool.rest.suffix = suffix;
    tool.rest.body = body;
    tool
}

impl Tool {
    pub(super) fn wire(&self, structured_objects: bool) -> Value {
        let mut value = json!({"name":self.name,"description":self.description,"inputSchema":self.input_schema,
            "annotations":{"readOnlyHint":self.read_only,"openWorldHint":false},
            "_meta":{"fullrepo/requiredPermission":self.permission.map(Access::flag)}});
        if !self.read_only {
            value["annotations"]["destructiveHint"] = json!(self.destructive);
        }
        if matches!(self.rest.shape, Shape::ImageProbe | Shape::Browser) {
            // S4.0: with an output schema or structuredContent, ChatGPT showed the model
            // structuredContent only; content alone (text and image) reached its vision.
        } else if structured_objects || !matches!(self.rest.shape, Shape::Repositories) {
            value["outputSchema"] = self.output_schema.clone();
        }
        value
    }

    pub(super) fn accepts(&self, args: &Value) -> bool {
        let Some(args) = args.as_object() else {
            return false;
        };
        let schema = &self.input_schema;
        let has_required = |schema: &Value| {
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .all(|key| args.contains_key(key.as_str().unwrap()))
        };
        has_required(schema)
            && schema["oneOf"].as_array().is_none_or(|choices| {
                choices.iter().filter(|choice| has_required(choice)).count() == 1
            })
            && schema["dependentRequired"].as_object().is_none_or(|rules| {
                rules.iter().all(|(key, required)| {
                    !args.contains_key(key)
                        || required
                            .as_array()
                            .unwrap()
                            .iter()
                            .all(|name| args.contains_key(name.as_str().unwrap()))
                })
            })
            && args.iter().all(|(key, value)| {
                let field = &schema["properties"][key];
                match field["type"].as_str() {
                    Some("string") => value.as_str().is_some_and(|text| {
                        (!text.is_empty() || field["minLength"].is_null())
                            && field["enum"]
                                .as_array()
                                .is_none_or(|allowed| allowed.contains(value))
                    }),
                    Some("integer") => value.as_i64().is_some_and(|n| {
                        n >= field["minimum"].as_i64().unwrap_or(i64::MIN)
                            && n <= field["maximum"].as_i64().unwrap_or(i64::MAX)
                    }),
                    Some("boolean") => value.is_boolean(),
                    Some("array") => value.as_array().is_some_and(|items| {
                        !items.is_empty()
                            && items.len() as u64 <= field["maxItems"].as_u64().unwrap_or(u64::MAX)
                            && items
                                .iter()
                                .all(|item| match field["items"]["type"].as_str() {
                                    // Objects with the required keys, no others, and typed values.
                                    Some("object") => {
                                        item.as_object().is_some_and(|fields| {
                                            let items = &field["items"];
                                            let required = items["required"].as_array();
                                            required.into_iter().flatten().all(|key| {
                                                fields.contains_key(key.as_str().unwrap())
                                            }) && fields.iter().all(|(name, value)| {
                                                let property = &items["properties"][name];
                                                match property["type"].as_str() {
                                                    Some("string") => {
                                                        value.as_str().is_some_and(|text| {
                                                            (!text.is_empty()
                                                                || property["minLength"] == 0)
                                                                && property["enum"]
                                                                    .as_array()
                                                                    .is_none_or(|allowed| {
                                                                        allowed.contains(value)
                                                                    })
                                                        })
                                                    }
                                                    Some("integer") => {
                                                        value.as_i64().is_some_and(|n| {
                                                            n >= property["minimum"]
                                                                .as_i64()
                                                                .unwrap_or(i64::MIN)
                                                                && n <= property["maximum"]
                                                                    .as_i64()
                                                                    .unwrap_or(i64::MAX)
                                                        })
                                                    }
                                                    // O1: run_batch steps (continueOnError).
                                                    Some("boolean") => value.is_boolean(),
                                                    // O2/O3: edits of one operation; the REST
                                                    // handler checks every edit.
                                                    Some("array") => {
                                                        value.as_array().is_some_and(|list| {
                                                            list.len() as u64
                                                                <= property["maxItems"]
                                                                    .as_u64()
                                                                    .unwrap_or(u64::MAX)
                                                        })
                                                    }
                                                    _ => false,
                                                }
                                            })
                                        })
                                    }
                                    _ => item.as_str().is_some_and(|text| !text.is_empty()),
                                })
                    }),
                    // A map of strings (start_execution env).
                    Some("object") if field["additionalProperties"]["type"] == "string" => {
                        value.as_object().is_some_and(|fields| {
                            fields.len() as u64
                                <= field["maxProperties"].as_u64().unwrap_or(u64::MAX)
                                && fields.values().all(Value::is_string)
                        })
                    }
                    // Declared numbers only (create_workspace limits).
                    Some("object") if field["additionalProperties"] == false => {
                        value.as_object().is_some_and(|fields| {
                            fields.iter().all(|(name, number)| {
                                let property = &field["properties"][name];
                                matches!(property["type"].as_str(), Some("integer" | "number"))
                                    && number.as_f64().is_some_and(|n| {
                                        n >= property["minimum"].as_f64().unwrap_or(f64::MIN)
                                            && n <= property["maximum"].as_f64().unwrap_or(f64::MAX)
                                    })
                                    && (property["type"] != "integer"
                                        || number.is_i64()
                                        || number.is_u64())
                            })
                        })
                    }
                    // A document with required fields (save_checkpoint summary): its REST handler
                    // checks every field, size and secret.
                    Some("object") if field["required"].is_array() => {
                        value.as_object().is_some_and(|fields| {
                            field["required"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .all(|key| fields.contains_key(key.as_str().unwrap()))
                        })
                    }
                    Some("object") => value.as_object().is_some_and(|fields| {
                        fields.iter().all(|(name, values)| {
                            field["properties"].get(name).is_some()
                                && values.as_array().is_some_and(|ids| {
                                    ids.iter().all(|id| id.as_i64().is_some_and(|id| id > 0))
                                })
                        })
                    }),
                    _ => false,
                }
            })
    }

    /// Tools that act on the calling task token; its id and repository come from the User.
    async fn run_task(
        &self,
        state: &AppState,
        router: &Router,
        user: &User,
        args: &Value,
        limit: usize,
    ) -> Result<Value, Failure> {
        let (Some(token), Some(repo)) = (user.token_id, user.task_repository_id) else {
            return Err(Failure::new(
                StatusCode::BAD_REQUEST,
                "not_task_token",
                "Not a task token",
            ));
        };
        let key = crate::repositories::key_for_id(&state.pool, repo)
            .await
            .map_err(Failure::internal)?
            .ok_or_else(|| {
                Failure::new(
                    StatusCode::NOT_FOUND,
                    "repository_not_found",
                    "Task repository not found",
                )
            })?;
        if matches!(self.rest.shape, Shape::FinishTask) {
            let uri = format!(
                "{REPOSITORIES}/{}/task-tokens/{token}/finish",
                segment(&key)
            );
            let body = json!({"status":args["status"],"summary":args["summary"]});
            let response = dispatch(router, user, Method::POST, uri, None, Some(body)).await?;
            return Ok(json_result(response.json()?, limit));
        }
        #[allow(clippy::type_complexity)]
        let (task_ref, branch, expires, can_merge, paths): (
            Option<String>,
            Option<String>,
            chrono::NaiveDateTime,
            bool,
            Vec<String>,
        ) = sqlx::query_as(
            "SELECT t.task_ref,t.task_branch,t.expires_at,p.can_merge,
                    ARRAY(SELECT path FROM fullrepo_path_rules
                          WHERE token_id=t.id AND task_scope AND access='write' ORDER BY id)
             FROM fullrepo_user_tokens t
             JOIN fullrepo_token_permissions p ON p.token_id=t.id AND p.repository_id=t.repository_id
             WHERE t.id=$1",
        )
        .bind(token)
        .fetch_one(&state.pool)
        .await
        .map_err(Failure::internal)?;
        Ok(json_result(
            json!({"repo":key,"taskRef":task_ref,"branch":branch,"writablePaths":paths,
                "canMerge":can_merge,"expiresAt":crate::api_date::format(expires)}),
            limit,
        ))
    }

    pub(super) async fn run(
        &self,
        state: &AppState,
        router: &Router,
        user: &User,
        args: &Value,
        structured_objects: bool,
    ) -> Result<Value, Failure> {
        let limit = state.config.fullrepo.mcp.max_response_bytes;
        let request = |method, uri, page| dispatch(router, user, method, uri, page, None);
        if matches!(self.rest.shape, Shape::Repositories) {
            let list = if let Some(repo) = user.task_repository_id {
                let key = crate::repositories::key_for_id(&state.pool, repo)
                    .await
                    .map_err(Failure::internal)?
                    .ok_or_else(|| {
                        Failure::new(
                            StatusCode::NOT_FOUND,
                            "repository_not_found",
                            "Task repository not found",
                        )
                    })?;
                let info = request(
                    Method::GET,
                    format!("{REPOSITORIES}/{}/info", segment(&key)),
                    None,
                )
                .await?
                .json()?;
                json!([info])
            } else {
                request(self.rest.method.clone(), self.rest.path.to_owned(), None)
                    .await?
                    .json()?
            };
            let value = if structured_objects {
                json!({"repositories":list})
            } else {
                list
            };
            return Ok(json_result(value, limit));
        }

        if matches!(self.rest.shape, Shape::ImageProbe) {
            return Ok(workspace::image_result(
                args["seed"].as_str().unwrap_or_default(),
                args["size"] == "screenshot",
                args["variant"].as_str().unwrap_or("standard"),
            ));
        }
        if matches!(self.rest.shape, Shape::TaskScope | Shape::FinishTask) {
            return self.run_task(state, router, user, args, limit).await;
        }
        let argument = |key: &str| {
            args.get(key)
                .unwrap_or(&self.input_schema["properties"][key]["default"])
        };
        let repo = format!(
            "{REPOSITORIES}/{}",
            segment(args["repo"].as_str().unwrap_or_default())
        );
        let mut uri =
            if matches!(self.rest.shape, Shape::AutomationRuns) && args.get("repo").is_none() {
                format!("/api{}", self.rest.path)
            } else {
                format!("{repo}{}", self.rest.path)
            };
        if let Some(key) = self.rest.path_arg {
            let value = if matches!(self.rest.shape, Shape::Commit) {
                args.get(key).unwrap_or(&args["id"])
            } else {
                &args[key]
            };
            uri.push_str(&value.as_str().map_or_else(|| value.to_string(), segment));
        }
        let method = match (self.rest.shape, args["id"].as_i64()) {
            (Shape::WriteDoc, Some(id)) => {
                let _ = write!(uri, "/{id}");
                Method::PUT
            }
            _ => self.rest.method.clone(),
        };
        uri.push_str(self.rest.suffix);
        // O1: cancel_execution with batchId stops a batch.
        if let (true, Some(batch)) = (self.name == "cancel_execution", args["batchId"].as_str()) {
            uri = format!("{repo}/batches/{}/cancel", segment(batch));
        }
        let query = if matches!(self.rest.shape, Shape::Graph | Shape::Context) {
            graph_query(self.name, args)
        } else {
            form_urlencoded::Serializer::new(String::new())
                .extend_pairs(self.rest.query.iter().filter_map(|&key| {
                    let value = argument(key);
                    (!value.is_null()).then(|| {
                        let text = match value {
                            Value::String(text) => text.clone(),
                            // Lists are comma-separated in REST queries.
                            Value::Array(items) => items
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(","),
                            other => other.to_string(),
                        };
                        (key, text)
                    })
                }))
                .finish()
        };
        if !query.is_empty() {
            uri.push('?');
            uri.push_str(&query);
        }
        let page = matches!(self.rest.shape, Shape::Pulls).then(|| PullPage {
            limit: argument("limit").as_i64().unwrap(),
            offset: argument("offset").as_i64().unwrap(),
        });
        let mut body = matches!(method, Method::POST | Method::PUT).then(|| {
            let fields = self
                .rest
                .body
                .iter()
                .filter_map(|&key| Some((key.to_owned(), args.get(key)?.clone())));
            let mut body = Value::Object(fields.collect());
            if self.name == "mark_doc_outdated" {
                body["outdated"] = json!(true);
            }
            body
        });
        if let (Shape::CommitFiles, Some(body)) = (self.rest.shape, &mut body) {
            body["changes"] = authoring::changes(router, user, &repo, args).await?;
        }
        let response = dispatch(router, user, method, uri, page, body).await?;
        if matches!(self.rest.shape, Shape::Browser) {
            return Ok(workspace::browser_result(response.json()?, limit));
        }
        if matches!(self.rest.shape, Shape::File) {
            return Ok(file_result(response, args["path"].as_str().unwrap(), limit));
        }

        let mut value = response.json()?;
        match self.rest.shape {
            Shape::Tree => {
                let offset = argument("offset").as_u64().unwrap_or(0) as usize;
                let entries = value["entries"]
                    .as_array_mut()
                    .ok_or_else(|| Failure::internal("tree response has no entries"))?;
                let total = entries.len();
                entries.drain(..offset.min(total));
                entries.truncate(TREE_LIMIT);
                // The blob URL is derived from blobHash; directories have no hash.
                for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
                    entry.remove("url");
                    entry.retain(|_, field| !field.is_null());
                }
                let next = offset + TREE_LIMIT;
                value["truncated"] = json!(total > next);
                value["nextOffset"] = if total > next {
                    json!(next)
                } else {
                    Value::Null
                };
                value.as_object_mut().unwrap().remove("repoKey");
            }
            Shape::History => {
                let files = argument("includeFiles") == true;
                for commit in value["commits"]
                    .as_array_mut()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object_mut)
                {
                    if !files {
                        commit.remove("files");
                    }
                    commit.remove("fileEntries");
                    commit.retain(|_, field| !field.is_null());
                }
                value["nextCursor"] = if value["hasMore"] == true {
                    value["commits"]
                        .as_array()
                        .and_then(|commits| commits.last())
                        .map_or(Value::Null, |commit| commit["parent"].clone())
                } else {
                    Value::Null
                };
            }
            Shape::Graph => {
                if self.name == "get_dependencies" {
                    let object = value.as_object_mut().unwrap();
                    match argument("direction").as_str() {
                        Some("imports") => {
                            object.remove("usedBy");
                        }
                        Some("dependents") => {
                            object.remove("uses");
                            object.remove("imports");
                        }
                        _ => {}
                    }
                }
                compact_symbols(&mut value, None);
                if value["status"] == "failed" {
                    let text = format!(
                        "The graph of commit {} could not be built ({}); it is retried later.",
                        value["commit"].as_str().unwrap_or_default(),
                        value["reason"].as_str().unwrap_or("unknown")
                    );
                    if text.len() <= limit {
                        return Ok(success(&text, value));
                    }
                }
                if value["status"] == "building" {
                    let text = format!(
                        "The graph of commit {} is being built; retry in a few seconds.",
                        value["commit"].as_str().unwrap_or_default()
                    );
                    if text.len() <= limit {
                        return Ok(success(&text, value));
                    }
                }
            }
            Shape::CommitFiles => {
                // The caller wrote the message.
                value.as_object_mut().map(|commit| commit.remove("message"));
            }
            Shape::Rules => {
                let rules = value["rules"]
                    .as_array_mut()
                    .ok_or_else(|| Failure::internal("rules response has no rules"))?;
                rules.retain(|rule| rule["enabled"] == true);
            }
            Shape::Commit => {
                let commit = value
                    .as_object_mut()
                    .ok_or_else(|| Failure::internal("commit response is not an object"))?;
                commit.remove("fileEntries");
                if argument("includeFiles") == false {
                    commit.remove("files");
                }
                if argument("patch") == true {
                    let id = commit
                        .get("id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| Failure::internal("commit response has no ID"))?;
                    let path = format!("{repo}/commits/{}/diff?patch=true", segment(id));
                    commit.insert(
                        "diff".into(),
                        request(Method::GET, path, None).await?.json()?,
                    );
                }
            }
            _ if matches!(self.name, "read_files" | "read_workspace_files") => {
                // Content as plain text: no JSON escaping of every line.
                let text = files_text(&value);
                if text.len() <= limit {
                    return Ok(success(&text, value));
                }
            }
            _ if self.name == "apply_workspace_changes" => {
                // Refused or stopped part-way: an error result that still shows each operation.
                let failed = !matches!(value["status"].as_str(), Some("applied" | "validated"));
                let mut result = json_result(value, limit);
                result["isError"] = json!(failed);
                return Ok(result);
            }
            _ if self.name == "search" => {
                // Every result is at the commit given once at the top.
                let commit = value["commit"].clone();
                for section in value
                    .as_object_mut()
                    .into_iter()
                    .flat_map(|v| v.values_mut())
                {
                    let items = section.get_mut("items").and_then(Value::as_array_mut);
                    for item in items.into_iter().flatten() {
                        if item.get("commit") == Some(&commit) {
                            item.as_object_mut().unwrap().remove("commit");
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(json_result(value, limit))
    }
}

/// `read_files` and `read_workspace_files` as text: per item a header line
/// `--- path lines a-b hash h` (or the error or `unchanged`), then its content.
fn files_text(value: &Value) -> String {
    let mut text = match value["workspaceId"].as_str() {
        Some(workspace) => format!("workspace {workspace}\n"),
        None => format!(
            "ref {} commit {}\n",
            value["ref"].as_str().unwrap_or_default(),
            value["commit"].as_str().unwrap_or_default()
        ),
    };
    for item in value["files"].as_array().into_iter().flatten() {
        let _ = write!(text, "--- {}", item["path"].as_str().unwrap_or_default());
        if let Some(symbol) = item["symbol"].as_str() {
            let _ = write!(text, " symbol {symbol}");
        }
        if let (Some(start), Some(end)) = (item["startLine"].as_u64(), item["endLine"].as_u64()) {
            let _ = write!(text, " lines {start}-{end}");
        }
        if let Some(total) = item["totalLines"].as_u64() {
            let _ = write!(text, " of {total}");
        }
        // O2/O3: a byte range of a workspace file.
        if let (Some(offset), Some(length)) = (item["offset"].as_u64(), item["length"].as_u64()) {
            let _ = write!(text, " bytes {offset}+{length} of {}", item["size"]);
            if item["encoding"] == "base64" {
                text.push_str(" base64");
            }
        }
        if let Some(hash) = item["hash"].as_str() {
            let _ = write!(text, " hash {hash}");
        }
        for flag in ["unchanged", "truncated", "binary"] {
            if item[flag] == true {
                let _ = write!(text, " {flag}");
            }
        }
        if matches!(item["status"].as_str(), Some("unchanged" | "omitted"))
            && item["unchanged"].is_null()
        {
            let _ = write!(text, " {}", item["status"].as_str().unwrap_or_default());
        }
        if let Some(error) = item["error"].as_str() {
            let _ = write!(text, " error {error}");
            if let Some(matches) = item.get("matches") {
                let _ = write!(text, " {matches}");
            }
            if let Some(message) = item["message"].as_str() {
                let _ = write!(text, " ({message})");
            }
        }
        text.push('\n');
        if let Some(content) = item["content"].as_str() {
            text.push_str(content);
            if !content.is_empty() && !content.ends_with('\n') {
                text.push('\n');
            }
        }
    }
    if let Some(omitted) = value["omitted"].as_array().filter(|list| !list.is_empty()) {
        let _ = writeln!(text, "--- omitted (maxBytes reached): {}", json!(omitted));
    }
    text
}

/// Removes `path` from symbols listed under an object with the same `path` (graph answers repeat
/// the file's path in each of its symbols).
fn compact_symbols(value: &mut Value, parent: Option<&str>) {
    match value {
        Value::Object(object) => {
            let path = object
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_owned);
            for (key, field) in object.iter_mut() {
                if key == "symbols" {
                    for symbol in field.as_array_mut().into_iter().flatten() {
                        if let Some(symbol) = symbol.as_object_mut() {
                            if path.is_some()
                                && symbol.get("path").and_then(Value::as_str) == path.as_deref()
                            {
                                symbol.remove("path");
                            }
                        }
                    }
                } else {
                    compact_symbols(field, path.as_deref().or(parent));
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                compact_symbols(item, parent);
            }
        }
        _ => {}
    }
}

/// REST query of a graph tool: `symbol` of find_references is `name`, `paths` is comma-separated and
/// `includeCandidates` is `include=candidates`.
fn graph_query(tool: &str, args: &Value) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    for key in [
        "ref", "path", "depth", "base", "head", "symbol", "since", "taskRef", "budget", "limit",
    ] {
        let Some(value) = args.get(key) else {
            continue;
        };
        let text = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        query.append_pair(
            if tool == "find_references" && key == "symbol" {
                "name"
            } else {
                key
            },
            &text,
        );
    }
    if let Some(paths) = args.get("paths").and_then(Value::as_array) {
        let paths: Vec<&str> = paths.iter().filter_map(Value::as_str).collect();
        query.append_pair("paths", &paths.join(","));
    }
    if args.get("includeCandidates") == Some(&json!(true)) {
        query.append_pair("include", "candidates");
    }
    query.finish()
}

fn segment(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

struct ReadResponse {
    body: Bytes,
    reference: Option<String>,
    commit: Option<String>,
    blob: Option<String>,
    range: Option<ContentRange>,
    /// 304: the caller's knownHash is current.
    unchanged: bool,
}

impl ReadResponse {
    fn json(self) -> Result<Value, Failure> {
        serde_json::from_slice(&self.body).map_err(Failure::internal)
    }
}

async fn dispatch(
    router: &Router,
    user: &User,
    method: Method,
    path: String,
    page: Option<PullPage>,
    body: Option<Value>,
) -> Result<ReadResponse, Failure> {
    let mut builder = Request::builder().method(method).uri(path);
    let body = match body {
        Some(body) => {
            builder = builder.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).map_err(Failure::internal)?;
    request.extensions_mut().insert(InternalUser(user.clone()));
    if let Some(page) = page {
        request.extensions_mut().insert(page);
    }
    let response = router.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX)
        .await
        .map_err(Failure::internal)?;
    let unchanged = parts.status == StatusCode::NOT_MODIFIED;
    if !parts.status.is_success() && !unchanged {
        let error = serde_json::from_slice::<Value>(&body).unwrap_or_default();
        return Err(Failure {
            status: parts.status,
            code: parts
                .extensions
                .get::<ErrorMetadata>()
                .map_or("http_error", |error| error.code),
            current_version: error["currentVersion"].as_i64(),
            current_head: error["currentHead"].as_str().map(str::to_owned),
            message: error["message"]
                .as_str()
                .unwrap_or_else(|| parts.status.canonical_reason().unwrap_or("Request failed"))
                .to_owned(),
        });
    }
    Ok(ReadResponse {
        body,
        range: parts.extensions.get::<ContentRange>().cloned(),
        reference: parts
            .extensions
            .get::<ContentRef>()
            .map(|reference| reference.0.clone()),
        commit: header(&parts.headers, "x-fullrepo-commit"),
        blob: header(&parts.headers, "x-fullrepo-blob"),
        unchanged,
    })
}

fn header(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn success(text: &str, value: Value) -> Value {
    json!({"content":[{"type":"text","text":text}],"structuredContent":value,"isError":false})
}

pub(super) fn capped_text(text: &str, limit: usize) -> String {
    const NOTE: &str = "\n[Output truncated]";
    if text.len() <= limit {
        return text.to_owned();
    }
    if let Some(prefix) = limit.checked_sub(NOTE.len()) {
        let end = text.floor_char_boundary(prefix);
        return format!("{}{NOTE}", &text[..end]);
    }
    text[..text.floor_char_boundary(limit)].to_owned()
}

fn truncated_result(partial: &str, mut value: Value, limit: usize) -> Value {
    value["truncated"] = json!(true);
    value["message"] = json!(format!(
        "Result exceeded {limit} bytes; narrow the request (e.g. path, limit, patch=false)"
    ));
    value["partial"] = json!(partial);
    success(partial, value)
}

fn json_result(value: Value, limit: usize) -> Value {
    let text = value.to_string();
    if text.len() > limit {
        let partial = capped_text(&text, limit);
        return truncated_result(&partial, json!({}), limit);
    }
    success(&text, value)
}

fn file_result(response: ReadResponse, path: &str, limit: usize) -> Value {
    if response.unchanged {
        let value = json!({"path":path,"ref":response.reference,"commit":response.commit,
            "hash":response.blob,"unchanged":true});
        return success(&value.to_string(), value);
    }
    let size = response.body.len();
    let text = std::str::from_utf8(&response.body)
        .ok()
        .filter(|text| !text.contains('\0'));
    let content = text.map(|text| &text[..text.floor_char_boundary(limit.min(size))]);
    let mut meta = json!({"path":path,"ref":response.reference,"commit":response.commit,"size":size,
        "truncated":false,"binary":content.is_none(),"content":content});
    if let Some(hash) = response.blob {
        meta["hash"] = json!(hash);
    }
    if let Some(range) = response.range {
        meta["startLine"] = json!(range.start_line);
        meta["endLine"] = json!(range.end_line);
        meta["totalLines"] = json!(range.total_lines);
        meta["size"] = json!(range.size);
    }
    if let Some(content) = content {
        return if size > limit {
            truncated_result(content, meta, limit)
        } else {
            success(content, meta)
        };
    }
    let label = format!("Binary file, {size} bytes");
    if label.len() > limit {
        truncated_result(&capped_text(&label, limit), meta, limit)
    } else {
        success(&label, meta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> impl Iterator<Item = &str> {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
    }

    #[test]
    fn descriptions_map_every_tool_and_name_only_existing_ones() {
        let instructions = crate::mcp::INSTRUCTIONS;
        let names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
        for name in &names {
            assert!(words(instructions).any(|word| word == *name), "{name}");
        }
        let verbs = [
            "get_",
            "list_",
            "read_",
            "write_",
            "find_",
            "check_",
            "report_",
            "confirm_",
            "update_",
            "mark_",
            "claim_",
            "complete_",
            "finish_",
            "create_",
            "commit_",
        ];
        for text in TOOLS
            .iter()
            .map(|tool| tool.description)
            .chain([instructions])
        {
            for word in words(text).filter(|word| verbs.iter().any(|verb| word.starts_with(verb))) {
                assert!(names.contains(&word), "unknown tool {word}");
            }
        }
        for tool in TOOLS.iter() {
            assert!(tool.description.len() <= 600, "{}", tool.name);
            let properties = &tool.input_schema["properties"];
            if let Some(reference) = properties.get("ref") {
                assert!(reference["description"].is_string(), "{}", tool.name);
            }
        }
        let listed: Vec<_> = TOOLS.iter().map(|tool| tool.wire(true)).collect();
        // tools/list is read by every client session; keep it from growing unnoticed. 55.3 KB before S5;
        // the three checkpoint tools add 4.4 KB.
        assert!(json!({"tools":listed}).to_string().len() < 60_000);
    }

    #[test]
    fn caps_text_at_a_utf8_boundary_with_a_truncation_line() {
        let text = "é".repeat(100);
        let capped = capped_text(&text, 50);
        assert!(capped.len() <= 50);
        assert!(capped.ends_with("\n[Output truncated]"));
        assert!(text.starts_with(capped.lines().next().unwrap()));
    }

    #[test]
    fn structured_results_keep_the_bounded_payload() {
        let response = |body: &'static [u8]| ReadResponse {
            body: Bytes::from_static(body),
            reference: Some("main".into()),
            commit: Some("abc".into()),
            blob: None,
            range: None,
            unchanged: false,
        };
        let text = file_result(response("1é".as_bytes()), "file.txt", 2);
        assert_eq!(text["content"][0]["text"], "1");
        assert_eq!(
            text["structuredContent"],
            json!({
                "path":"file.txt","ref":"main","commit":"abc","size":3,
                "truncated":true,"binary":false,"content":"1","partial":"1",
                "message":"Result exceeded 2 bytes; narrow the request (e.g. path, limit, patch=false)"
            })
        );
        let binary = file_result(response(b"a\0"), "file.bin", 256);
        assert_eq!(binary["content"][0]["text"], "Binary file, 2 bytes");
        assert_eq!(
            binary["structuredContent"],
            json!({
                "path":"file.bin","ref":"main","commit":"abc","size":2,
                "truncated":false,"binary":true,"content":null
            })
        );
        let bounded_binary = file_result(response(b"a\0"), "file.bin", 2);
        assert_eq!(bounded_binary["content"][0]["text"], "Bi");
        assert_eq!(bounded_binary["structuredContent"]["partial"], "Bi");
        assert_eq!(bounded_binary["structuredContent"]["truncated"], true);
        assert!(bounded_binary["structuredContent"]["content"].is_null());

        let value = json!({"value":"42".repeat(100)});
        let result = json_result(value.clone(), 40);
        let partial = capped_text(&value.to_string(), 40);
        assert_eq!(result["content"][0]["text"], partial);
        assert_eq!(
            result["structuredContent"],
            json!({
                "truncated":true,"partial":partial,
                "message":"Result exceeded 40 bytes; narrow the request (e.g. path, limit, patch=false)"
            })
        );
    }

    // Check the JSON Schema keywords used by the tool output schemas.
    fn matches_schema(value: &Value, schema: &Value) -> bool {
        let type_matches = match schema["type"].as_str() {
            Some("object") => value.is_object(),
            Some("array") => value.is_array(),
            Some("string") => value.is_string(),
            Some("integer") => value.is_i64() || value.is_u64(),
            Some("boolean") => value.is_boolean(),
            Some("null") => value.is_null(),
            None => true,
            Some(other) => panic!("Unhandled schema type {other}"),
        };
        type_matches
            && schema.get("const").is_none_or(|expected| value == expected)
            && schema["required"].as_array().is_none_or(|keys| {
                keys.iter()
                    .all(|key| value.get(key.as_str().unwrap()).is_some())
            })
            && schema["properties"].as_object().is_none_or(|properties| {
                properties.iter().all(|(name, schema)| {
                    value
                        .get(name)
                        .is_none_or(|field| matches_schema(field, schema))
                })
            })
            && schema.get("items").is_none_or(|schema| {
                value
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| matches_schema(item, schema))
            })
            && schema["anyOf"]
                .as_array()
                .is_none_or(|branches| branches.iter().any(|branch| matches_schema(value, branch)))
    }

    #[tokio::test]
    async fn every_tool_matches_its_output_schema_with_and_without_truncation() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1/unused")
            .unwrap();
        let user = User {
            user_id: 1,
            user_uid: "unit-test".into(),
            email: "unit@example.test".into(),
            display_name: None,
            is_admin: false,
            token_id: None,
            credential_fingerprint: None,
            token_name: None,
            token_prefix: None,
            actor_kind: crate::auth::ActorKind::Human,
            agent: None,
            task_branch: None,
            task_repository_id: None,
            auth_method: crate::auth::Via::Bearer,
            auth_expires_at: None,
            session_id: None,
        };
        let coverage = json!({"pending":0,"skipped":{"binary":0,"tooLarge":0,"error":0},
            "skippedPaths":[],"maxFileBytes":1048576});
        let cases = [
            ("list_repositories", json!({}), json!([])),
            ("get_tree", json!({"repo":"r"}), json!({"entries":[]})),
            (
                "read_file",
                json!({"repo":"r","path":"file.txt"}),
                json!(null),
            ),
            (
                "search",
                json!({"repo":"r","q":"demo","type":"pulls","exact":true,"branch":"feature/x","section":"reports"}),
                json!({"query":"demo","type":"pulls","ref":"main","commit":null,"index":coverage,
                    "pulls":{"total":0,"offset":0,"limit":20,"hasMore":false,"items":[]}}),
            ),
            (
                "get_file_outline",
                json!({"repo":"r","path":"file.txt"}),
                json!({"path":"file.txt","ref":"main","commit":"abc","indexed":coverage,"status":"text","symbols":[]}),
            ),
            (
                "get_repo_map",
                json!({"repo":"r","depth":1}),
                json!({"commit":"abc","status":"ready","dirs":[],"dirDeps":[]}),
            ),
            (
                "get_dependencies",
                json!({"repo":"r","path":"a.ts","direction":"imports","includeCandidates":true}),
                json!({"commit":"abc","status":"partial","path":"a.ts","uses":[],"usedBy":[]}),
            ),
            (
                "find_references",
                json!({"repo":"r","path":"a.ts","symbol":"Foo.bar"}),
                json!({"commit":"abc","status":"building"}),
            ),
            (
                "get_impact",
                json!({"repo":"r","paths":["a.ts","b.ts"],"depth":3}),
                json!({"commit":"abc","status":"ready","impacted":[]}),
            ),
            (
                "get_code_context",
                json!({"repo":"r","paths":["a.ts"],"budget":5000}),
                json!({"ref":"main","commit":"abc","files":[],"truncated":false}),
            ),
            (
                "get_changes_since",
                json!({"repo":"r","since":"abc","paths":["src"]}),
                json!({"since":"abc","asOf":"def","unchanged":false,"files":[]}),
            ),
            (
                "read_files",
                json!({"repo":"r","files":[{"path":"a.ts","symbol":"Foo.bar"},{"path":"b.ts","startLine":2,"endLine":4}]}),
                json!({"ref":"main","commit":"abc","files":[],"truncated":false,"omitted":[]}),
            ),
            (
                "check_freshness",
                json!({"repo":"r","files":[{"path":"a.ts","hash":"h"}]}),
                json!({"ref":"main","commit":"abc","fresh":1,"stale":0,"files":[],"symbols":[]}),
            ),
            (
                "list_commits",
                json!({"repo":"r"}),
                json!({"commits":[],"hasMore":false}),
            ),
            (
                "get_commit",
                json!({"repo":"r","ref":"main"}),
                json!({"id":"abc"}),
            ),
            (
                "compare",
                json!({"repo":"r","base":"main","head":"topic"}),
                json!({"headCommitId":"abc","files":[],"stats":{}}),
            ),
            ("list_branches", json!({"repo":"r"}), json!({"branches":[]})),
            (
                "list_pulls",
                json!({"repo":"r"}),
                json!({"pullRequests":[],"totalCount":0,"nextOffset":null}),
            ),
            (
                "get_pull",
                json!({"repo":"r","id":1}),
                json!({"id":1,"status":"open"}),
            ),
            (
                "report_finding",
                json!({"repo":"r","ref":"main","path":"a","category":"bug","severity":"low","title":"t"}),
                json!({"finding":{},"created":true}),
            ),
            (
                "list_findings",
                json!({"repo":"r"}),
                json!({"findings":[],"nextBefore":null}),
            ),
            (
                "get_finding",
                json!({"repo":"r","id":1}),
                json!({"id":1,"status":"open"}),
            ),
            (
                "confirm_finding",
                json!({"repo":"r","id":1}),
                json!({"finding":{},"created":false}),
            ),
            (
                "update_finding_status",
                json!({"repo":"r","id":1,"status":"fixed","reason":"x"}),
                json!({"finding":{}}),
            ),
            (
                "get_project_context",
                json!({"repo":"r"}),
                json!({"sections":[]}),
            ),
            ("list_docs", json!({"repo":"r"}), json!({"pages":[]})),
            (
                "read_doc",
                json!({"repo":"r","id":1}),
                json!({"id":1,"version":1,"content":"md"}),
            ),
            (
                "write_doc",
                json!({"repo":"r","title":"Doc","content":"md"}),
                json!({"id":1,"version":1,"content":"md"}),
            ),
            ("get_rules", json!({"repo":"r"}), json!({"rules":[]})),
            (
                "get_pull_checks",
                json!({"repo":"r","id":1}),
                json!({"mergeable":true,"checks":[],"approvals":{}}),
            ),
            (
                "mark_doc_outdated",
                json!({"repo":"r","id":1,"reason":"x"}),
                json!({"id":1,"outdated":true}),
            ),
            ("get_task_scope", json!({}), json!({})),
            (
                "finish_task",
                json!({"status":"done","summary":"s"}),
                json!({"token":{},"report":{}}),
            ),
            (
                "get_task",
                json!({"repo":"r","taskRef":"MT-1"}),
                json!({"taskRef":"MT-1","branch":"ai/MT-1","changes":{}}),
            ),
            (
                "save_checkpoint",
                json!({"repo":"r","taskRef":"MT-1","expectedVersion":0,
                    "summary":{"objective":"o","nextAction":"n"}}),
                json!({"id":"ckp_1","taskRef":"MT-1","version":1,"verified":{},"summary":{}}),
            ),
            (
                "get_checkpoint",
                json!({"repo":"r","taskRef":"MT-1","version":1}),
                json!({"id":"ckp_1","taskRef":"MT-1","version":1,"verified":{},"summary":{},
                    "freshness":{}}),
            ),
            (
                "list_checkpoints",
                json!({"repo":"r"}),
                json!({"checkpoints":[]}),
            ),
            (
                "get_repo_stats",
                json!({"repo":"r","from":"2026-12-01","to":"2026-12-02"}),
                json!({"period":{},"generatedAt":"2026-12-03T00:00:00.000Z","commits":{},
                    "pulls":{},"findings":{},"docs":{},"tasks":{},"blocked":{}}),
            ),
            (
                "write_report",
                json!({"repo":"r","from":"2026-12-01","to":"2026-12-02","commentary":"md"}),
                json!({"id":1,"version":1,"content":"md","stats":{}}),
            ),
            (
                "create_branch",
                json!({"repo":"r","branchName":"b"}),
                json!({"branch":{}}),
            ),
            (
                "commit_files",
                json!({"repo":"r","branch":"b","message":"m","changes":[{"path":"a","action":"upsert","content":""}]}),
                json!({"id":"abc","parent":null,"branch":"b","headCommitId":"abc","message":"m","changes":[]}),
            ),
            (
                "create_pull",
                json!({"repo":"r","sourceBranch":"b","title":"t"}),
                json!({"id":1,"status":"OPEN"}),
            ),
            ("list_automation_runs", json!({}), json!({"runs":[]})),
            (
                "claim_automation_run",
                json!({"repo":"r","runId":1}),
                json!({"id":1,"status":"running","instructions":"Review","context":{},"leaseExpiresAt":"2026-12-03T09:00:00.000Z"}),
            ),
            (
                "complete_automation_run",
                json!({"repo":"r","runId":1,"status":"completed","summary":"Done","outputs":{"findings":[1]}}),
                json!({"id":1,"status":"completed"}),
            ),
        ];
        assert_eq!(cases.len(), TOOLS.len());
        for tool in TOOLS.iter() {
            let (_, args, body) = cases
                .iter()
                .find(|(name, _, _)| *name == tool.name)
                .unwrap();
            // These two need the database; the task integration tests cover them.
            if matches!(tool.name, "get_task_scope" | "finish_task") {
                continue;
            }
            let body = if tool.name == "read_file" {
                "1é".to_owned()
            } else {
                body.to_string()
            };
            let router = Router::new().fallback(
                move |axum::extract::RawQuery(query): axum::extract::RawQuery| {
                    let body = body.clone();
                    async move {
                        if tool.name == "search" {
                            let query = query.unwrap();
                            let fields: std::collections::HashMap<_, _> =
                                form_urlencoded::parse(query.as_bytes()).collect();
                            for (key, value) in [
                                ("type", "pulls"),
                                ("exact", "true"),
                                ("branch", "feature/x"),
                                ("section", "reports"),
                            ] {
                                assert_eq!(
                                    fields.get(key).map(|value| value.as_ref()),
                                    Some(value)
                                );
                            }
                        }
                        body
                    }
                },
            );
            let schema = &tool.wire(true)["outputSchema"];
            for (limit, branch) in [(2, 1), (1024, 0)] {
                let mut config = crate::config::Config::default();
                config.fullrepo.mcp.max_response_bytes = limit;
                let state = AppState::new(pool.clone(), config).unwrap();
                let result = tool
                    .run(&state, &router, &user, args, true)
                    .await
                    .unwrap_or_else(|error| panic!("{}: {}", tool.name, error.message));
                let structured = &result["structuredContent"];
                assert!(
                    matches_schema(structured, schema),
                    "{}: {structured}",
                    tool.name
                );
                assert!(
                    matches_schema(structured, &schema["anyOf"][branch]),
                    "{}: {structured}",
                    tool.name
                );
                let text = result["content"][0]["text"].as_str().unwrap();
                assert!(text.len() <= limit);
                if branch == 1 {
                    assert_eq!(structured["partial"], text);
                    if tool.name == "read_file" {
                        assert_eq!(text, "1");
                    }
                } else {
                    assert!(structured.get("partial").is_none());
                }
            }
        }
    }

    #[tokio::test]
    async fn path_arguments_stay_inside_their_router_parameters() {
        use axum::{extract::Path, routing::get, Json};

        let router =
            Router::new().route(
                "/api/repositories/{repo}/content/{*path}",
                get(|Path((repo, path)): Path<(String, String)>| async move {
                    Json(json!([repo, path]))
                }),
            );
        let repo = "x/a";
        let path = "dir/../a +%?#.txt";
        let uri = format!("{REPOSITORIES}/{}/content/{}", segment(repo), segment(path));
        let response = router
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!([repo, path])
        );
    }
}
