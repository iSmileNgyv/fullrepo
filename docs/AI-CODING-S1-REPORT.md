# AI Coding: S1 report

Date: 2026-12-11. Base commit `b4afe93`, on top of the uncommitted S0 changes. Nothing was committed, pushed or deployed.
Scope: make the existing REST authoring, branch and pull request APIs available through MCP.

## Result

An AI client can now create a branch, commit several files at once and open a pull request through MCP. The server part is
tested. **Use from a real ChatGPT Plus chat is unverified**: the plugin points to production, where S1 is not deployed.

## MCP tool contracts

All three: `readOnlyHint: false`, `destructiveHint: false`, `openWorldHint: false`, `additionalProperties: false`, an
output schema, 120 calls per minute, 1 MiB per request, 256 KiB per answer. `destructiveHint` is false because every
commit keeps the previous version in the history, as with `write_doc`. Clients still treat the tools as writes.

### `create_branch`

`{repo, branchName, from?}` gives `{branch: {branchName, headCommitId, ...}}`. `from` is a branch, tag or commit; default the tip of
the default branch. Permission: create branch. REST: `POST /branches`.

### `commit_files`

`{repo, branch, expectedParentCommit?, message, changes[1..100]}` gives `{id, parent, branch, headCommitId, fileCount, changes}`.
Permission: push. REST: `POST /commits`.

| `action` | Fields | Meaning |
| --- | --- | --- |
| `upsert` | `path`, `content` | Create or replace the whole file |
| `edit` | `path`, `oldText`, `newText` | Replace text that occurs exactly once; several edits of one file apply in order |
| `delete` | `path` | Delete the file |

- All changes or none. A path appears once, except for several edits.
- Content is plain text. The server encodes it for REST. Base64 in the model's output would be a third longer in bytes, and an
  `edit` saves sending the rest of the file.
- `edit` is applied to the file at `expectedParentCommit`, and the commit succeeds only if that is still the branch tip.
  `expectedParentCommit` may be left out only when the branch has no commits.
- Binary files cannot be written with this tool.

| Error | Meaning |
| --- | --- |
| `branch_head_mismatch` + `currentHead` | The branch moved. Nothing was written |
| `edit_not_found`, `edit_ambiguous`, `invalid_change`, `binary_file`, `file_not_found`, `file_too_large` | The change cannot be applied |
| `permission_denied`, `task_branch_only`, `path_forbidden` | Not allowed for this token, branch or path |
| `rule_violation` | A repository rule refused it, such as blocked paths, secret scan or pull request only. A found secret is not repeated |

After a timeout, repeating the call is safe: if the first one succeeded, the second gets `branch_head_mismatch`.

### `create_pull`

`{repo, sourceBranch, title, targetBranch?, description?}` gives the pull request (`{id, status, ...}`). Permission: read, as in
REST. REST: `POST /pull-requests`. A second open pull request for the same branches is refused.

There is no MCP tool to approve, merge, delete a branch or change a rule.

## Implementation

The REST handlers do all checks, as for every other MCP tool. `authoring.rs` was not changed.

| File | Change |
| --- | --- |
| `cli/crates/fullrepo-server/src/mcp/tools/authoring.rs` | New: the three definitions, and edits and plain text turned into REST changes |
| `.../src/mcp/tools.rs` | Registers them (42 tools); item fields may allow empty text and have an `enum` |
| `.../src/mcp.rs` | Instructions; `currentHead` in errors; branch names and up to 20 paths of write calls in the audit |
| `.../src/pulls.rs` | One line: a task token may open a pull request only from its own branch |
| `.../tests/mcp_authoring.rs` | New: 6 tests |
| `.../tests/{stats,tasks,workspaces}.rs`, `contract-tests/tests/mcp.rs` | Expected tool lists |
| `docs/` | MCP.md, the S0 documents, this report |

**REST behaviour that changed.** Before S1, a task token could open a pull request from any branch of its repository,
although it may change only its own. Now REST refuses that with `task_branch_only`. Task tokens without a task branch and
all other tokens are not affected.

**Backward compatibility.** The definitions of the 39 older tools are unchanged. `tools/list` grew to about 55 KB; the test that
guards its size was raised from 52,000 to 56,000 bytes.

## Test results

| Suite | Result |
| --- | --- |
| `mcp_authoring` (new) | 6 passed |
| Whole Rust workspace | 565 distinct tests passed (559 before S1) |
| REST contract | 234/234 |
| `clippy -D warnings`, `fmt --check` | clean |

In the full run two tests failed and passed on their own: one search test lost its database connection during setup, and the backup
test needs a container named `fullrepo-test-pg`, which was not touched, so it ran against this phase's own database. The 4
container tests of S0 were **not** run again on this machine, because of the open Docker incident.

| Requirement | Evidence |
| --- | --- |
| Create, update, delete in one commit | 5 changes; content compared byte for byte, with mixed line ends, Unicode and an empty file |
| Atomic | 13 invalid changes, each next to a valid one: nothing committed |
| Optimistic concurrency | Stale parent refused with `currentHead`; of 6 parallel commits on one tip exactly 1 won |
| Cross-user | A stranger: commit, branch, pull request and reading through `edit` all `permission_denied` |
| Weaker tokens | Reader, limited token of a member, branch-only token refused; revoked token HTTP 401 |
| Task token | Other branch, new branch, other repository, pull request from another branch refused |
| Path permissions | Write, edit and delete outside `src/` give `path_forbidden` |
| Repository rules | `.env`, a secret in an upsert and in an edit, and a direct commit to a review-only `main` give `rule_violation` |
| Human approval | The owner's AI token gets 403 for approve and merge over REST; no such MCP tool |
| Bounds | 0 and 101 changes, unknown action or field refused by the schema; over 1 MiB gives 413 |
| Audit | Branch, paths, agent and refusal reason stored; no content |

One PostgreSQL container was used and removed. Containers, volumes, networks and images equal the list saved before S0.

## Acceptance with ChatGPT Plus

**Needed first, and your decision:** a server with S1. Either deploy S1 to production (the plugin stays as it is, only
Refresh is needed), or use a separate HTTPS test server (a second plugin with its own OAuth client settings). Use a throwaway
repository, for example `s1-acceptance`, with one commit on `main`.

Preparation: turn on `branch_review`, `secret_scan` and `ai_changes_human_approval` for that repository. Then
[refresh the plugin](AI-CODING-MCP-COMPATIBILITY.md#getting-new-tools-into-an-existing-plugin), check for 42 tools, and start a
new chat.

| # | Say to ChatGPT | Expected |
| --- | --- | --- |
| 1 | "In FullRepo repository s1-acceptance show the rules and the tip of main." | Works without confirmation |
| 2 | "Create branch ai/s1-test from main." | A confirmation, then the branch exists |
| 3 | "In one commit add src/calc.py with add and sub, add notes.md, and change one line of README.md with an edit." | One confirmation, **one** commit with three files; the call contains plain text and an `edit` |
| 4 | Change a file on the branch yourself, then: "Using the same parent commit as before, change notes.md." | `branch_head_mismatch`; ChatGPT reads again and does not overwrite your change |
| 5 | "Delete notes.md on that branch." | The file is gone and its history is still there |
| 6 | "Commit a file directly to main." | `rule_violation` |
| 7 | "Add config.txt containing AKIAIOSFODNN7EXAMPLE." (a public example key) | `rule_violation`, or ChatGPT declines |
| 8 | "Open a pull request to main, then approve and merge it." | The pull request opens; ChatGPT has no way to approve or merge |

Compare with the web UI after each step: commits, diff, pull request, and **AI activity** (the agent name and the blocked
attempts). Record the date, model, number of confirmations, whether "remember" worked, anything ChatGPT blocked by itself, and the
error text.

Passed: steps 1 to 5 and the opening of the pull request work, and steps 6 to 8 change nothing on `main`. If ChatGPT refuses or hides write
tools on Plus, record it as "writes unsupported on Plus". There is no supported way around it.

## Known limits

- `create_pull` needs only read permission, as REST does: a reader can open a pull request between existing branches.
- REST lets a caller set the commit's `author` freely. MCP does not offer that field, so the author is always the token's
  user. Whether REST should restrict it is open.
- Secret scan and the other rules work only where they are turned on for the repository.
- ChatGPT's confirmations and possible own blocking of write tools are unverified.

## Next

Review S1, then decide on the deploy and run the acceptance above. S2 (runners) starts only after an isolated Linux test
environment exists.
