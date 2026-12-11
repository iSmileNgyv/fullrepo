//! Tools that change code: thin adapters over the REST authoring, branch and pull request handlers,
//! which check permissions, task branch, path rules, repository rules and the expected parent.
use super::{dispatch, read, segment, write, Shape, Tool};
use crate::{auth::User, mcp::Failure, repositories::Access};
use axum::{
    http::{Method, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};

const MAX_CHANGES: usize = 100;
/// Largest file an edit is applied to.
const MAX_EDIT_BYTES: usize = 1024 * 1024;

pub(super) fn tools() -> [Tool; 3] {
    let string = json!({"type":"string"});
    let nullable = json!({"anyOf":[{"type":"string"},{"type":"null"}]});
    let segment = json!({"type":"string","minLength":1});
    let text = |description: &str| json!({"type":"string","minLength":0,"description":description});
    [
        write(
            read(
                "create_branch",
                "Create a branch to work on, starting at a branch, tag or commit (default: the tip of the default branch). branch_already_exists means it is there already. A task token can only use its own branch.",
                ("/branches", None, &[], Shape::Json),
                (
                    &["repo", "branchName"],
                    json!({"repo":segment,"branchName":segment,
                        "from":{"type":"string","minLength":1,"description":"Branch, tag or commit ID to start at."}}),
                ),
                (&["branch"], json!({"branch":{"type":"object"}})),
            ),
            Access::CreateBranch,
            "",
            &["branchName", "from"],
        ),
        write(
            read(
                "commit_files",
                "Create, change and delete files of a branch in one commit: all changes or none. Send plain text, never Base64. edit replaces oldText, which must occur exactly once, so a small change needs no whole file; several edits of one file apply in order. upsert writes the whole content. branch_head_mismatch means the branch moved: read what changed and try again with currentHead. Repository rules can refuse the commit: see get_rules.",
                ("/commits", None, &[], Shape::CommitFiles),
                (
                    &["repo", "branch", "message", "changes"],
                    json!({"repo":segment,"branch":{"type":"string","minLength":1,"description":"An existing branch; in an empty repository create it first."},
                        "expectedParentCommit":{"type":"string","minLength":1,
                            "description":"The branch tip your changes are based on. Leave out only when the branch has no commits."},
                        "message":segment,
                        "changes":{"type":"array","minItems":1,"maxItems":MAX_CHANGES,"items":{"type":"object",
                            "required":["path","action"],"additionalProperties":false,"properties":{
                                "path":segment,
                                "action":{"type":"string","enum":["upsert","edit","delete"]},
                                "content":text("upsert: the whole file."),
                                "oldText":{"type":"string","minLength":1,"description":"edit: exact text with enough context to be unique."},
                                "newText":text("edit: its replacement; empty removes it.")}}}}),
                ),
                (
                    &["id", "branch", "changes"],
                    json!({"id":string,"parent":nullable,"branch":string,"headCommitId":string,
                        "changes":{"type":"array","items":{"type":"object"}}}),
                ),
            ),
            Access::Push,
            "",
            &["branch", "expectedParentCommit", "message"],
        ),
        write(
            read(
                "create_pull",
                "Open a pull request from a branch for people to review. It merges nothing: AI actors cannot approve, and merging is not a tool. Afterwards get_pull_checks shows what is still missing.",
                ("/pull-requests", None, &[], Shape::Json),
                (
                    &["repo", "sourceBranch", "title"],
                    json!({"repo":segment,"sourceBranch":segment,
                        "targetBranch":{"type":"string","minLength":1,"description":"Default branch if omitted."},
                        "title":segment,"description":{"type":"string","description":"Markdown: what changed, why, how it was tested."}}),
                ),
                (&["id", "status"], json!({"id":{"type":"integer"},"status":string})),
            ),
            Access::Read,
            "",
            &["sourceBranch", "targetBranch", "title", "description"],
        ),
    ]
}

fn invalid(code: &'static str, message: String) -> Failure {
    Failure::new(StatusCode::BAD_REQUEST, code, &message)
}

/// The `changes` of a REST commit. Edits are applied to the file at the expected parent; the commit
/// is refused unless that is still the branch tip, so nothing written meanwhile can be lost.
pub(super) async fn changes(
    router: &Router,
    user: &User,
    repo: &str,
    args: &Value,
) -> Result<Value, Failure> {
    let mut files: Vec<(&str, bool, Option<String>)> = Vec::new(); // path, edited, content or deletion
    for change in args["changes"].as_array().into_iter().flatten() {
        let path = change["path"].as_str().unwrap_or_default();
        let field = |name: &str, action: &str| {
            change[name]
                .as_str()
                .ok_or_else(|| invalid("invalid_change", format!("{path}: {action} needs {name}")))
        };
        let unused = |names: &[&str]| match names.iter().find(|name| change.get(**name).is_some()) {
            Some(name) => Err(invalid(
                "invalid_change",
                format!("{path}: {name} does not belong to this action"),
            )),
            None => Ok(()),
        };
        let known = files.iter().position(|(known, ..)| *known == path);
        if known.is_some_and(|index| change["action"] != "edit" || !files[index].1) {
            return Err(invalid(
                "invalid_change",
                format!("{path}: only edits may name a file more than once"),
            ));
        }
        match change["action"].as_str() {
            Some("upsert") => {
                unused(&["oldText", "newText"])?;
                files.push((path, false, Some(field("content", "upsert")?.to_owned())));
            }
            Some("delete") => {
                unused(&["content", "oldText", "newText"])?;
                files.push((path, false, None));
            }
            _ => {
                unused(&["content"])?;
                let old = field("oldText", "edit")?;
                let new = field("newText", "edit")?;
                let index = match known {
                    Some(index) => index,
                    None => {
                        let parent = args["expectedParentCommit"].as_str().ok_or_else(|| {
                            invalid(
                                "invalid_change",
                                "edit needs expectedParentCommit".to_owned(),
                            )
                        })?;
                        let content = current(router, user, repo, path, parent).await?;
                        files.push((path, true, Some(content)));
                        files.len() - 1
                    }
                };
                let content = files[index].2.get_or_insert_default();
                match unique(content, old) {
                    Ok(at) => content.replace_range(at..at + old.len(), new),
                    Err(0) => {
                        return Err(invalid(
                            "edit_not_found",
                            format!("{path}: oldText is not in the file; read it again and copy the text exactly"),
                        ))
                    }
                    Err(_) => {
                        return Err(invalid(
                            "edit_ambiguous",
                            format!("{path}: oldText occurs more than once; add surrounding lines"),
                        ))
                    }
                }
            }
        }
    }
    Ok(files
        .into_iter()
        .map(|(path, _, content)| match content {
            Some(text) => json!({"path":path,"action":"upsert","content":STANDARD.encode(text)}),
            None => json!({"path":path,"action":"delete"}),
        })
        .collect())
}

/// Where `needle` starts if it occurs exactly once, overlapping occurrences included ("abab" is twice
/// in "ababab"); otherwise how often it occurs, counting stops at 2.
fn unique(haystack: &str, needle: &str) -> Result<usize, usize> {
    let first = haystack.find(needle).ok_or(0usize)?;
    let next = first + needle.chars().next().map_or(1, char::len_utf8);
    match haystack[next..].contains(needle) {
        false => Ok(first),
        true => Err(2),
    }
}

async fn current(
    router: &Router,
    user: &User,
    repo: &str,
    path: &str,
    parent: &str,
) -> Result<String, Failure> {
    let uri = format!("{repo}/content/{}?ref={}", segment(path), segment(parent));
    let file = dispatch(router, user, Method::GET, uri, None, None).await?;
    if file.body.len() > MAX_EDIT_BYTES {
        return Err(invalid(
            "file_too_large",
            format!("{path}: files over {MAX_EDIT_BYTES} bytes cannot be edited"),
        ));
    }
    String::from_utf8(file.body.to_vec())
        .ok()
        .filter(|text| !text.contains('\0'))
        .ok_or_else(|| invalid("binary_file", format!("{path}: not a text file")))
}

#[cfg(test)]
mod tests {
    use super::unique;

    #[test]
    fn edits_need_one_occurrence_overlaps_included() {
        assert_eq!(unique("a = 1\nb = 2\n", "b = 2"), Ok(6));
        assert_eq!(unique("ababab", "abab"), Err(2));
        assert_eq!(unique("aaa", "aa"), Err(2));
        assert_eq!(unique("same same", "same"), Err(2));
        assert_eq!(unique("abc", "x"), Err(0));
        assert_eq!(unique("ğüş ğüş", "ğüş ğ"), Ok(0));
        assert_eq!(unique("ğğğ", "ğğ"), Err(2));
    }
}
