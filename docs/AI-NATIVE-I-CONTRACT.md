# Phase I contract — Smart Commands (CLI)

Shared contract for I1–I4 of `docs/AI-NATIVE-PLAN.md`. Goal: everyday work in one short command, for humans and
for AI agents running the CLI. **CLI only** (`cli/crates/fullrepo-cli`, `fullrepo-core`, `fullrepo-remote`); no
server changes — every command uses existing server APIs. Decision 7: `fr task` never creates a task object; the task
lives in the external system, FullRepo only gives the repo side (task token + `ai/<taskRef>` branch).

Rules for every new command:
- Built only from existing operations (add, commit, fetch, merge/pull, push, status, reflog, fsck…) — no second
  implementation of the same logic.
- `--json` where listed: one JSON document on stdout, nothing else on stdout; human hints go to stderr.
- Exit codes: 0 ok / nothing to do, 1 the operation was refused or found a problem (conflict, doctor failure,
  dirty work tree), 2 usage error (as clap does today). Errors print one clear line plus a hint (`hint: …`).
- Never print tokens. Task token secrets are stored like PATs (file mode 0600), never in `remote.json`.

## I1. `fr save` and `fr sync`

`fr save "message" [paths…]` (alias `fr save -m "message"`)
- No paths → stage everything like `fr add -A` (respects ignore rules); paths → stage those (like `fr add <paths>`).
- Then commit with the message. Output: `Saved <short-id> on <branch>: <message> (N files)`.
- Nothing changed → `Nothing to save` (exit 0, no commit). Empty message → usage error.
- On a merge in progress (conflicts) → refuse with the same message `fr commit` gives.
- Journal entry (I4) kind `save`.

`fr sync`
- = `fr pull` for the current branch (fetch + merge `origin/<branch>`), then `fr push` if there is anything to push.
- Merge conflict → stop before pushing, list conflicted paths, hint `resolve, then fr save "…" and fr sync again`, exit 1.
- Detached HEAD or no remote configured → refuse (exit 1) with a hint.
- Server rejections on push (403 `rule_violation`, `task_branch_only`, `path_forbidden`) are printed readably
  (rule name + message from the server body), exit 1.
- Output summary: `Pulled N commits, pushed M commits` / `Already in sync`. `--json`: `{"pulled":N,"pushed":M,"branch":…,"head":…}`.

## I2. `fr changes`, `fr whoami`, `fr doctor`

`fr changes [--json] [--fetch]`
- One screen: branch (or detached id), ahead/behind `origin/<branch>` from local refs (`--fetch` runs fetch first),
  staged / modified / deleted / untracked / conflicted files grouped, stash count, active task (I3) if any.
- Clean and in sync → `Nothing changed on <branch>` (still exit 0).
- `--json`: `{"branch","head","upstream":{"ahead","behind"}|null,"staged":[…],"modified":[…],"deleted":[…],
  "untracked":[…],"conflicted":[…],"stashes":N,"task":{"taskRef","branch"}|null}` — paths repo-root relative.

`fr whoami [--json]`
- Local part (always): server URL and repository key from `remote.json`, credential source (stored PAT / env / task
  token) — never the secret.
- Remote part: `GET /api/auth/self` (and `/api/me/access` if useful for the repo's permission). Shows user name /
  email, token kind (`human`/`ai`, agent), and for a task token the taskRef, branch and expiry. Offline or 401 →
  print the local part, then the error with a hint (`fr login <server>`), exit 1.

`fr doctor [--json]` — checks, each `ok` / `warn` / `fail` with a one-line fix hint:
1. inside a repository; repository format readable;
2. integrity: quick `fsck` (objects referenced by HEAD and branches exist) — reuse `fsck`;
3. no leftover lock files from a crashed command (report, do not delete; hint shows the path);
4. remote configured; credentials present for that server;
5. server reachable (`/api/auth/config`), auth valid (`/api/auth/self`), repository access (existing handshake);
6. clock skew vs server `Date` header > 5 min → warn;
7. current branch has an upstream; ahead/behind (local refs only);
8. active task (I3): token not expired / not finished; branch matches.
Exit 1 if any `fail`. `--json`: `{"checks":[{"name","status","message","hint"}]}`.

## I3. `fr task start | status | finish`

`fr task start <taskRef> [--from <branch>] [--paths <p,…>] [--ttl <minutes>] [--can-merge] [--agent <name>]`
- Requires a clean work tree (no staged/modified tracked files) — else exit 1 with hint `fr save` or `fr stash`.
- Calls existing `POST /api/repositories/{key}/task-tokens` with the user's normal credentials:
  `{"name":"task <taskRef>","kind": "ai" if --agent else "human","agent":…,"ttlMinutes":…,"writablePaths":<--paths or ["/"]>,
  "canMerge":…,"taskRef":…,"from":…}`.
- Stores the returned token secret + metadata in `.fullrepo/task.json` (mode 0600):
  `{"taskRef","tokenId","branch","expiresAt","previousBranch","server","repository"}` with the secret in the same
  file under `token` (or in TokenStorage if it supports per-repo entries — pick one, document it).
- While `task.json` exists, remote commands of this repository (fetch/pull/push/sync/whoami) use the task token.
- Fetches and checks out `ai/<taskRef>` (server created or reused it). Output: branch, writable paths, expiry, and
  `When done: fr task finish -m "summary"`.
- A task already active → exit 1 (`task <ref> is active; finish it first`).

`fr task status [--json]` — local `task.json` + `GET /api/repositories/{key}/tasks/{taskRef}` summary (changed files,
blocked attempts, findings counts). Never prints the token.

`fr task finish -m "summary" [--status done|failed|cancelled]` (default `done`)
- Unpushed commits on the task branch → `fr sync` first; if that fails, stop (exit 1) and keep the task active.
- Calls existing `POST /api/repositories/{key}/task-tokens/{id}/finish` (body per phase F: summary + status) with the
  task token. Success → delete `task.json`, check out `previousBranch` if it still exists, print the report page link
  returned by the server.
- Token already expired/revoked → print the server error, offer `fr task finish --forget` which only deletes local
  `task.json`.

## I4. `fr undo` (operation journal)

Plan note: undo needs a journal first. Implement in `fullrepo-core`:

Journal `.fullrepo/oplog/` — append-only, one entry per mutating local command: `commit`, `save`, `merge`, `pull`
(merge part), `reset`, `checkout`/branch switch, `branch` create/delete/rename, `stash push`/`pop`, `restore --staged`,
`rm`, `add`. Entry:
`{"id":N,"kind","time","args": <short human description, no file contents>,"head_before","head_after",
 "refs":[{"name","old","new"}],"index_before": "<file name of saved index copy>"}`
- The index copy is the binary index file copied before the operation (`oplog/<N>.index`). Keep the last 50 entries;
  prune older entries and their index copies.
- Writes happen under the existing repository lock, after the operation succeeds (entry is written atomically:
  temp file + rename). A crash mid-operation leaves no entry.
- Remote operations (`push`, `fetch`) are **not** journaled and never undone.

`fr undo [--list] [--force] [--json]`
- `--list`: last 10 entries (id, kind, time, description).
- `fr undo`: undo the newest entry not yet undone:
  - restore every ref in `refs` to `old` (delete if old was absent), HEAD to `head_before`, index from `index_before`;
  - update the work tree to match: only files whose current content equals the state after the operation are changed;
    if any affected file has other local changes → refuse (exit 1) listing them, unless `--force`;
  - commits remain in the object store (reachable via reflog) — nothing is deleted.
  - If an undone commit is already on `origin/<branch>` (contained in the remote-tracking ref) → refuse with hint
    "already pushed; make a new commit that reverts it" (exit 1). `--force` does not override this.
  - Undo itself is journaled as kind `undo` (so a mistaken undo can be undone with another `fr undo`).
- Output: `Undid <kind> (<description>): HEAD <old> → <new>`.

## Tests

- `cli/crates/fullrepo-cli/tests/smart.rs` (local, no server): save (all / paths / nothing / conflict), changes
  (`--json` shape for clean, staged, modified, untracked, conflicted), undo for commit, save, merge, reset, checkout,
  branch delete, stash push; undo refuses on dirty affected file and on pushed commit (simulate origin ref);
  undo of undo; journal pruning to 50; doctor offline checks (no remote, lock file present).
- Contract tests (`contract-tests/`, against the real server): sync (pull+push, conflict stops before push, rule
  rejection message), whoami (PAT and task token), doctor all-ok, task start → push to `ai/<ref>` works and push to
  `main` is rejected (403 `task_branch_only`) → finish writes the report and revokes the token, `task.json` removed;
  finish with expired token + `--forget`.
- Update CLI help texts and `cli/DESIGN.md` (command list) and the README/CLI docs where commands are listed.
