# Phase F contract — AI Task Workspace

Shared contract for F1–F5 of `docs/AI-NATIVE-PLAN.md`. Decision 7: **FullRepo has no task entity.**
Tasks live in an external system; FullRepo stores only a plain-text reference (`taskRef`, e.g.
`MT-227`) on task tokens and shows the repository side of that task. Decision 8: no client is
hardcoded — the only integration points are the task token API, the `task.finished` webhook and MCP.

## F1. Task reference + task branch (migration `0010_task_workspace.sql`)

```sql
ALTER TABLE fullrepo_user_tokens
    ADD COLUMN task_ref    varchar(100),
    ADD COLUMN task_branch varchar(255),
    ADD COLUMN finished_at timestamp,
    ADD COLUMN finish_status varchar(10) CHECK (finish_status IN ('done','failed','cancelled')),
    ADD CHECK (task_branch IS NULL OR task_ref IS NOT NULL);
CREATE INDEX user_tokens_task_ref_idx ON fullrepo_user_tokens (repository_id, task_ref) WHERE task_ref IS NOT NULL;
```

`POST /api/repositories/{key}/task-tokens` gains optional `taskRef` and `from`:
- `taskRef`: `[A-Za-z0-9][A-Za-z0-9._-]{0,99}`; invalid → 400 field `taskRef`.
- With `taskRef`, the token's branch is `ai/<taskRef>`. If the branch does not exist it is created from
  `from` (any ref; default = default-branch head) — this needs the caller's `createBranch` permission
  (403 otherwise) and writes the usual `branch.create` audit + `branch.created` webhook. If it exists it
  is reused (several tokens may work on one task over time).
- Without `taskRef` everything behaves exactly as today (no branch restriction).
- `TaskTokenCreated` / `TaskTokenSummary` add `taskRef`, `branch`, `finishedAt`, `finishStatus`.

## F2. Branch lock (server-side)

A token with `task_branch` (and every token derived from it) may move **only that branch head**:
push, web commit, branch delete, tag create/delete and merges whose *target* is another branch → 403
`task_branch_only` (message names the allowed branch). Creating other branches → same 403. Reading
and opening PRs (which moves no head) stay allowed. Its `writablePaths` still apply inside the branch.
Repository rules (phase E) still apply on top.

## F3. Finish

`POST /api/repositories/{key}/task-tokens/{id}/finish` — caller: the task token itself, its owner, or a
repo manager. Body `{"status": "done"|"failed"|"cancelled", "summary": "<markdown, 1–50000 chars>"}`.
Effects, in one transaction:
1. A Docs page in section `reports` (phase D tables) titled `Task <taskRef>` (slug `task-<taskref-lowercased>`;
   if it exists, a new **version** of that page is saved instead) with the summary, written as the caller.
2. `finished_at`, `finish_status` set; the token and its descendants are revoked (existing revoke logic).
3. Audit `task.finish` (details `{tokenId, taskRef, status, reportPageId}`; never the summary).
4. Webhook event **`task.finished`** (add to the allowed event list; branch filter applies to the task
   branch): `{"event":"task.finished","deliveryId","repository":{key,name},"taskRef","branch","status",
   "tokenId","report":{"pageId","version"},"sender":{uid,email,name},"finishedAt"}`.
Finishing an already finished/revoked token → 409 `task_already_finished`. Tokens without `taskRef` → 400.
Response 200 `{"token": TaskTokenSummary, "report": {"pageId", "version"}}`.

## F4. Task view API

| Method | Path | Permission | Result |
|---|---|---|---|
| GET | `/api/repositories/{key}/tasks?before=&limit=` | read | `{"tasks":[{taskRef, branch, tokens, activeTokens, lastActivityAt, finishStatus}], "nextBefore"}` — distinct taskRefs from task tokens (incl. purged? no: only retained rows), newest activity first |
| GET | `/api/repositories/{key}/tasks/{taskRef}` | read | see below; unknown taskRef → 404 `task_not_found` |

Detail: `{taskRef, branch, branchHead, defaultBranch,
 tokens:[TaskTokenSummary…],
 changes:{baseCommitId, headCommitId, files:[{path, change}]}`   ← default branch merge-base..task branch head (reuse compare; max 1000 files + truncated flag),
 `blocked:[audit events with outcome blocked for this task's token ids, newest first, max 100]`,
 `findings:[Finding…]` (branch = task branch),
 `pulls:[{id,title,status,targetBranch}]` (source = task branch),
 `reports:[{pageId, title, version, updatedAt}]}` (reports pages for this taskRef).
Token secrets never appear. Visibility of `tokens` follows the existing task-token list rule (own or manage);
other users see `tokens: []` but the rest of the view.

## F5. MCP tools

| tool | input | behaviour | flags |
|---|---|---|---|
| `get_task_scope` | `{}` | for a task token: `{repo, taskRef, branch, writablePaths, canMerge, expiresAt}`; for any other caller: isError "not a task token" | read-only |
| `finish_task` | `{status, summary}` | finishes the calling task token (POST …/finish with its own id) | write_enabled |
| `get_task` | `{repo, taskRef}` | GET /tasks/{taskRef} | read-only |

`get_task_scope` / `finish_task` need the token's id and repo: take them from the authenticated User
(token_id, task_repository_id), not from input. Update `initialize` instructions: a task token should call
`get_task_scope` first and `finish_task` at the end.

## Web UI

- Task token create form (settings/TaskTokens.tsx): optional "Task reference" + "Start from" ref; list
  shows taskRef/branch/finished status; a "Finish" action (status + summary) for own tokens/managers.
- Repo tab **"Tasks"** (`:repo/tasks`, read): list from /tasks; detail `:repo/tasks/:taskRef`: branch
  (link to tree), tokens (status, expiry, writable paths), changed files (link to compare), blocked attempts
  (from audit: time, action, reason, paths), findings (reuse finding rows), PRs, reports (link to docs page).
