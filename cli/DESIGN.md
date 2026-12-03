# FullRepo — Design Contract

This document is the single source of truth for the CLI and the
server-side sync protocol. Every crate and the server MUST follow it
exactly. If something here is ambiguous, resolve it in the direction of **correctness
first, speed second**, and write the decision back into this file.

Goals, in order:
1. **Correct.** No silent data loss, no partial writes visible to readers, no path escapes,
   every downloaded/uploaded object hash-verified, every error surfaced with exit code ≠ 0.
2. **Fast.** Native binary (no JVM), stat-cached status, parallel hashing/IO, only missing
   objects travel over the network, binary + zstd transfer.
3. **Simple.** Sync (push/fetch/clone) uses the sync protocol (§6); login (device flow), handshake, tags and
   releases use the regular API routes under `/api/`.

---

## 1. Workspace layout

```
cli/
  crates/fullrepo-core    lib  — repository format, index, status, commit, branch, checkout,
                               merge, reset, log, diff, reflog, fsck, ignore. No network.
  crates/fullrepo-remote  lib  — HTTP client, pack codec, credentials, sync protocol types.
                               Depends on fullrepo-core only for shared types (ObjectId, Commit).
  crates/fullrepo-cli     bin  `fullrepo` and `fr` — clap front end. Thin: parses args, calls libs,
                               prints, maps errors to exit codes.
  crates/fullrepo-server  bin  `fullrepo-server` — axum + sqlx + PostgreSQL.
```

Error handling: libraries use `thiserror` enums; the CLI uses `anyhow` for context. No
`unwrap()`/`expect()` on anything that depends on input, disk or network. No `panic!` paths
for user errors.

Exit codes: `0` success, `1` operation failed (incl. merge conflicts, rejected push),
`2` usage error (clap default), `128` not a repository / corrupted repository.

---

## 2. On-disk repository format (`.fullrepo/`)

```
.fullrepo/
  HEAD                    "ref: refs/heads/<branch>"  OR  "<64-hex commit id>" (detached)
  config                  INI-ish text (see §2.8)
  index.json              staging area (§2.4)
  objects/ab/cdef…        blobs, raw bytes, path = first 2 hex chars / remaining 62
  commits/<id>.json       commit objects (§2.3)
  refs/heads/<branch>     branch tips, one line: commit id, or empty file = unborn branch
  refs/remotes/origin/<branch>   remote-tracking tips (written by fetch/pull/push)
  remote.json             remote config (§2.8)
  access.json             cached path access (§6.5)
  logs/…                  reflog (§2.7)
  oplog/                  last 50 local operations and their pre-operation index copies
  MERGE_STATE             JSON, present only during a conflicted merge (§5.4)
  index.lock              exclusive lock while a mutating command runs (§2.6)
```

### 2.1 Repository discovery
Starting at the current directory, walk up parents until a directory containing a `.fullrepo`
**directory** is found. That directory is the work-tree root. Commands accept paths relative
to the **current directory**; they are converted to repo-relative paths internally. `fr access` uses repository-relative patterns.
Not found → exit 128 `fatal: not a fullrepo repository (or any parent): .fullrepo`.

### 2.2 Blobs
- `id = lowercase hex SHA-256 of the raw file bytes` (64 chars). Same as the server.
- Stored uncompressed at `objects/<id[0..2]>/<id[2..]>` (server stores raw).
- Writes are atomic: write to `objects/<xx>/.tmp-<random>` then `rename` onto the final
  name. If the final name already exists, delete the temp file (content-addressed ⇒ same).
- Readers that need integrity (fsck, before uploading, after downloading) re-hash.
- Hashing streams the file (no full-file buffering for hashing). Hash + store in a single
  read pass (`add` must read each file once).

### 2.3 Commits
File `commits/<id>.json` (pretty-printed is fine; readers must not care):

```json
{
  "id": "<64 hex>",
  "parent": "<id>" | null,
  "mergeParent": "<id>" | null,
  "message": "text",
  "timestamp": "2026-11-22T10:15:30.123Z",
  "authorUid": "<uid>" | null,
  "branch": "<branch>" | null,
  "files": { "<repo-relative path>": "<blob id>", ... }
}
```

**Commit id (canonical form).** `id = sha256_hex(canonical_bytes)` where `canonical_bytes`
is the compact JSON (no whitespace, UTF-8, serde_json escaping) of exactly these keys in this
order:

```
{"parent":…,"mergeParent":…,"message":…,"timestamp":…,"files":{…}}
```
- `null` is written as `null`, never omitted.
- `files` keys sorted by raw UTF-8 byte order (BTreeMap<String,String>).
- `timestamp` is RFC 3339 UTC with exactly millisecond precision and `Z` suffix.
- `id`, `authorUid`, `branch` are NOT part of the hash.

Server-created merge commits have UUID ids instead of the canonical hash. Readers MUST
accept unknown extra fields (`ignore unknown`) and never recompute or "fix" an existing id. Only fsck reports a
non-canonical id as `info`, never as an error.

A commit is "the snapshot": `files` lists every tracked file (no trees, no deltas).

### 2.4 Index (`index.json`)
```json
{
  "version": 2,
  "entries": {
    "<path>": { "hash": "<blob id>", "size": 123, "mtimeNs": 1732270530123456789,
                "ctimeNs": 1732270530123456789, "ino": 1234, "dev": 5 }
  }
}
```
- Written atomically (temp + rename), keys sorted.
- **Stat cache rule (status speed):** a work-tree file is considered unchanged iff
  `size, mtimeNs, ctimeNs, ino, dev` all equal the cached values AND the entry is not
  *racy*. An entry is **racy** if `mtimeNs >= index_file_mtime_ns` of the index as it was
  when loaded (same rule as git's racy-git). Racy or mismatched entries are re-hashed; if the
  hash still matches, the stat data is refreshed and the index is rewritten (opportunistic,
  only when holding the lock; `status` takes the lock non-blocking and skips refresh if busy).
- `ino`/`dev`/`ctimeNs` may be 0 on platforms where unavailable; 0 means "don't compare".

### 2.5 Paths
Repo-relative paths are stored with `/` separators, NFC is NOT applied (bytes as given by
the OS, must be valid UTF-8; non-UTF-8 names are skipped with a warning).

`validate_repo_path(p)` MUST be applied to every path read from the index, from a commit
(local or from the server) and from user input before touching the filesystem. Reject if:
empty; starts with `/` or a Windows drive/UNC prefix; contains `\`; any component is ``,
`.`, `..`; any component equals `.fullrepo` or `.git` (case-insensitive); contains NUL.
Additionally, before writing a file during checkout, verify no ancestor directory inside the
work tree is a symlink (prevents symlink escape).

Only regular files are tracked. Symlinks and special files are skipped (reported once by
`status` as "ignored: not a regular file" only with `-v`). Executable bit is not tracked
(server format has no mode).

### 2.6 Locking
Every command that mutates `.fullrepo` (add, rm, commit, checkout, merge, reset, branch
create/delete/rename, fetch, pull, push-updating-tracking-refs, clone) takes
`.fullrepo/index.lock` via `create_new` (O_EXCL). If it exists → fail fast:
`fatal: another fullrepo process is running (.fullrepo/index.lock exists)`. The lock is removed
on drop, including error paths. Refs are written atomically (temp + rename).

### 2.7 Reflog
`logs/HEAD` and `logs/refs/heads/<branch>`; one line per update, append-only:
`<old or 64 zeros> <new> <unix-millis> <action>\t<message>\n`.

### 2.8 Config & remote
- `.fullrepo/config`: INI-ish (`[repository] default_branch=…`).
- `.fullrepo/remote.json`: JSON with at least `baseUrl` and `repoKey`; unknown fields are kept.

### 2.9 Ignore rules
`.fullrepoignore` at the work-tree root (and nested `.fullrepoignore` files) with full gitignore
semantics (negation `!`, `**`, anchored `/x`, dir-only `x/`, `?`, `[abc]`), implemented with
the `ignore` crate (`ignore::gitignore`). `.fullrepo/` and `.git/` are always ignored and never
descended into. Ignored directories are never descended into (walker prunes them).
Tracked files remain tracked even if they later match an ignore rule (same as git).

---

## 3. Local command semantics

Status has three sets: **staged** (index vs HEAD commit), **unstaged** (work tree vs index),
**untracked** (not in index, not ignored). Each change is `added | modified | deleted`.

| Command | Semantics |
|---|---|
| `init [dir]` | Create layout above, `HEAD = ref: refs/heads/main`, empty `refs/heads/main`. Fails if `.fullrepo` exists. |
| `add <paths…>` / `add -A` / `add .` | Stage given files/dirs (recursively). For a directory, also stage **deletions** of tracked files under it that no longer exist. Ignored untracked files are skipped (explicitly named ignored file → error unless `-f`). Hashing is parallel (rayon). |
| `rm [--cached] <paths…>` | Remove from index (and from disk unless `--cached`). |
| `restore [--staged] <paths…>` | Unstage (index ← HEAD) or discard work-tree change (work tree ← index). |
| `commit -m <msg> [--allow-empty]` | Refuse if index == HEAD snapshot (unless `--allow-empty`). Refuse if MERGE_STATE has unresolved files; if MERGE_STATE exists and resolved, create a merge commit (`mergeParent` = MERGE_STATE.theirs) and clear state. Commit uses ONLY index content (never re-reads work tree). Detached HEAD: commit moves HEAD itself (writes HEAD), never writes a bogus ref. Writes commit, then ref, then reflog. |
| `status [-s]` | As above. Must be fast (stat cache). |
| `save "message" [paths…]` / `save -m "message" [paths…]` | Stage the selected paths (all paths by default), then commit once. Records one operation. |
| `changes [--json] [--fetch]` | Show branch or detached HEAD, origin divergence, grouped file changes, stash count and active task. Optionally fetch first. |
| `undo [--list] [--force] [--json]` | Undo the latest journal entry or list the last ten. Checks for local changes to affected paths and refuses to undo pushed commits. A successful undo can itself be undone. |
| `diff [--staged] [paths…]` | Unified diff (3 lines context), work tree vs index, or index vs HEAD with `--staged`. Binary files: `Binary files differ`. |
| `log [-n N] [--oneline] [--graph] [<path>]` | Walks both parents, newest first by timestamp, each commit once. Path filter: show commits where the path's blob differs from first parent. |
| `branch` / `branch <name> [<start>]` / `-d` / `-D` / `-m <old> <new>` / `-r` / `-a` | `-d` refuses if not merged into HEAD; `-D` forces. Branch names validated: `[A-Za-z0-9._/-]+`, no `..`, no leading `-` or `/`, no trailing `/` or `.lock`, no `//`. Nested names (`feature/x`) are allowed (stored as subdirs). |
| `checkout <branch>` / `checkout -b <name> [<start>]` / `checkout <commit>` / `checkout -- <paths…>` / `--force` | Safety check BEFORE any change: abort if any tracked file is dirty (staged or unstaged) and differs between current and target, or an untracked file would be overwritten by the target. Unrelated local modifications are carried over (like git). Then update work tree (write only files whose blob changes, delete tracked files absent in target, prune empty dirs), then index, then HEAD, then reflog. Any write failure aborts with error (no swallowing). |
| `merge <branch>` / `--continue` / `--abort` | §5. Refuses when work tree/index is dirty. |
| `reset [--soft|--mixed|--hard] <commit|branch|origin/<branch>>` | git semantics. `--hard` only touches tracked files (never deletes untracked files). |
| `reflog [-b <branch>] [-n N]` | Print reflog. |
| `fsck [-q]` | Verify every ref → commit exists, every reachable commit (both parents) parses, every blob exists and re-hashes to its id, every path valid. Report dangling commits from reflog. Exit 1 on any error. |

Revisions accepted wherever a commit is expected: full id, unique prefix (≥4 hex chars; ambiguous → error), branch name, `origin/<branch>`, `HEAD`, `HEAD~N`, `<rev>^`.

### 3.1 Machine-readable output (editor integrations)

Editors (the VS Code extension) never read `.fullrepo/`; they run these commands and parse stdout.
Every `--json` command prints exactly one JSON document followed by a newline; errors still
exit non-zero with the message on stderr and nothing on stdout. Field names are camelCase,
**paths are always repository-root relative** (whatever the current directory), change kinds
are `added | modified | deleted` (no rename detection). Fields may be added in future
versions; existing ones are never renamed or removed. Ignore rules (§2.9) are applied by the CLI.

| Command | Output |
|---|---|
| `access [path] --json` | cached path rules or the access for one path (§6.5) |
| `status --json` | `{root, branch, head, upstream, merge, staged[], unstaged[], untracked[]}` |
| `log --json [-n N] [--rev R \| --all] [--stat] [<path>]` | array of commits, newest first |
| `branch --json [-r]` | `{current, head, branches[]}` (local + remote-tracking; `-r`: remote only) |
| `show --json <rev>` | one commit object, always with `files` |
| `show <rev>:<path>` / `show :<path>` | raw bytes of the file at a commit / in the index (exit 1 if absent). Path is repo-root relative |
| `show <rev>` | human readable commit header + changed files |

`status --json` (conflicted paths appear only under `merge.conflicts`):

```json
{"root":"/home/me/proj","branch":"main","head":"1bdb…","upstream":{"name":"origin/main","commit":"9f2c…","ahead":1,"behind":0},
 "merge":{"theirs":"origin/dev","theirsCommit":"…","oursCommit":"…","message":"Merge …","conflicts":["f.txt"]},
 "staged":[{"path":"a.txt","kind":"modified"}],
 "unstaged":[{"path":"sub/b.txt","kind":"deleted"}],
 "untracked":["new.txt"]}
```
`root` is the absolute work-tree root (works from any subdirectory; editors use it to find the repository). `branch` is `null` when HEAD is detached, `head` is `null` on an unborn branch, `upstream`
is `null` when `refs/remotes/origin/<branch>` does not exist, `merge` is `null` unless a
merge is in progress.

Commit object (`log --json`, `show --json`): `{id, parents[], message, timestamp, author,
branch, files?}`; `parents` is `[first, merge]`, `author`/`branch` may be `null`. `files`
(only with `--stat` / `show`) is `[{path, kind, binary, insertions, deletions}]` vs the first
parent; with a `<path>` argument it is restricted to that path (file history).
`log --all` starts from every local and remote-tracking tip. `log --json` on an unborn
branch prints `[]`.

`branch --json` entry: `{name, commit, current, remote}`; remote-tracking names carry the
`origin/` prefix; `commit` is `null` for an unborn current branch. Local tags do not exist
(`tag` acts on the server only), so they are not listed.

### 3.2 `stash`

`stash [push] [-m <msg>]`, `stash pop`, `stash list`. Saves the **tracked** changes (index and
work tree; untracked files are left alone, like `git stash` without `-u`) into
`.fullrepo/stash.json` (`{"version":1,"entries":[…]}`, newest first) and resets those paths to HEAD.
Blobs go to the normal object store. An entry records the HEAD it was taken on, the staged
blob per changed path and the work-tree blob where it differs from the staged one (`null` =
deleted). `pop` re-applies index and work tree changes and drops the entry. It **refuses**
(exit 1, nothing changed, stash kept) when a touched path changed in HEAD since the stash
was taken, has local staged/unstaged changes, or an untracked file is in the way; also
during a merge. `stash` with nothing to save and `stash pop` with no entries exit 1.
`list` prints `stash@{N}: On <branch>: <message>`. There is no `apply`/`drop`/`-u` yet.

---

## 4. Performance requirements (verified by benchmarks in `fullrepo-cli/benches` or a script)

Measured on a 20k-file / 200 MB synthetic tree, release build, warm cache:
- `status` with nothing changed: < 80 ms.
- `add -A` first time: bounded by disk read + SHA-256 throughput, parallel across cores.
- `commit` after staging: O(index) — no work-tree reads.
- `checkout` between branches differing in K files: touches only K files.
- Process start-up: < 10 ms (no runtime init beyond clap).

---

## 5. Merge

### 5.1 Base
Merge base = best common ancestor over the full DAG (both `parent` and `mergeParent`).
Algorithm: mark ancestors of A and B with bit flags via BFS ordered by timestamp, collect
commits reachable from both, then drop any candidate that is an ancestor of another
candidate. If >1 remain (criss-cross), use the one with the newest timestamp and print a
warning. No common ancestor → refuse (unrelated histories).

### 5.2 Fast-forward / up-to-date
If base == theirs → "Already up to date". If base == ours → fast-forward (checkout semantics,
including the safety check). No merge commit.

### 5.3 Per-file three-way rules (base B, ours O, theirs T; `-` = absent)
| B | O | T | Result |
|---|---|---|---|
| any | x | x | x (identical, incl. both deleted) |
| x | x | y | y |
| x | y | x | y |
| x | - | x | deleted |
| x | x | - | deleted |
| - | - | y | y (added on theirs) |
| - | y | - | y |
| x | y | z | content merge (§5.5); conflict if it fails |
| x | - | y / x | y | - | **modify/delete conflict**: keep the modified side's content in work tree, record conflict |
| - | y | z | add/add: content merge with empty base |

Binary files (contain NUL in first 8000 bytes) are never content-merged: conflict, keep ours
in work tree, write theirs to `<path>~theirs`.

### 5.4 Conflicts and MERGE_STATE
Clean results are written to work tree AND index immediately. Conflicted text files get the
markers produced by the line merge (NOT whole-file markers). Conflicted paths are removed
from the "resolved" set; index keeps OURS for them. `.fullrepo/MERGE_STATE`:
```json
{"ours":"<id>","theirs":"<id>","base":"<id>","theirsLabel":"<branch>",
 "message":"Merge branch '<branch>' into <current>","conflicts":["path",…],
 "origHead":"<id>"}
```
`add <conflicted path>` marks it resolved (removes from `conflicts`). `merge --continue`
(or `commit`) requires `conflicts` empty, then commits the index with `mergeParent=theirs`.
`merge --abort` restores work tree + index to `ours` exactly (removing files the merge
added), deletes MERGE_STATE.

### 5.5 Line three-way merge
Implemented once in `fullrepo-core::line_merge`; the server runs the same code for pull
requests. Its behaviour is pinned by golden test vectors in
`crates/fullrepo-core/tests/merge_vectors/`; any change in output is a bug.

---

## 6. Sync protocol

Base: `{baseUrl}/api/repositories/{repoKey}/sync`. Auth: same as the rest of the API — HTTP Basic with
`email:token` (or `userUid:token`). JSON bodies are UTF-8 `application/json`.
Errors: non-2xx with JSON `{"error":"<code>","message":"…", …}`.

Permissions: read endpoints require repo read permission; `objects/upload` and `push`
require push/write permission — the same checks as the rest of the API.

### 6.1 Pack format (binary object transfer)
`Content-Type: application/x-fullrepo-pack` ; the HTTP body is a single **zstd** frame whose
decompressed content is:

```
magic   4 bytes  "FRP1"
count   u32 big-endian
repeat count times:
  id    32 bytes  raw SHA-256 of content
  len   u64 big-endian
  data  len bytes
```
Receivers MUST verify `sha256(data) == id` for every object and the exact `count` (truncated
or trailing bytes ⇒ reject the whole pack, store nothing from a bad object). Receivers stream
(never require the whole pack in memory). Per-object limit: 2 GiB.

### 6.2 Endpoints
| Method & path | Request | Response |
|---|---|---|
| `GET  /refs` | – | `{"branches":{"main":"<id>",…},"defaultBranch":"main"}` |
| `POST /objects/missing` | `{"hashes":[…]}` (≤ 10 000) | `{"missing":[…]}` — subset server does not have |
| `POST /objects/upload` | pack | `{"stored":N,"alreadyPresent":M}` |
| `POST /objects/download` | `{"hashes":[…]}` (≤ 10 000) | pack (404 JSON `{"error":"object_not_found","missing":[…]}` if any absent) |
| `POST /commits/missing` | `{"ids":[…]}` | `{"missing":[…]}` |
| `POST /commits/fetch` | `{"wants":["<id>"…],"haves":["<id>"…],"limit":N?}` | `{"commits":[Commit…]}` — every commit reachable from `wants` (via parent and mergeParent) excluding anything reachable from `haves`; **topological order, ancestors before descendants**. Commit JSON shape = §2.3. |
| `POST /push` | `{"branch":"main","expectedHead":"<id>"|null,"newHead":"<id>","commits":[Commit…]}` | `{"branch":"main","oldHead":…,"newHead":…}` |

`/push` is a single DB transaction:
1. Lock the branch head row (`SELECT … FOR UPDATE`).
2. If current head ≠ `expectedHead` → **409** `{"error":"non_fast_forward","currentHead":"<id>"}`.
3. Every commit in `commits`: id non-empty, all paths pass §2.5 validation, every blob it
   references exists on the server, its parents exist on the server or earlier in the batch.
   Otherwise **422** with `{"error":"missing_objects"|"missing_parents"|"invalid_path",…}`.
4. `newHead` must be in the batch or already on the server, and (if `expectedHead` ≠ null)
   `expectedHead` must be an ancestor of `newHead` → else 409 non_fast_forward.
5. Evaluate the caller's path rules under the repository lock (§6.5). On denial return
   **403** `{"error":"path_forbidden","message":"…","paths":["…"]}`.
6. Insert commits (idempotent by id, storing `mergeParent`), update head.

Deleting a remote branch is out of scope for the sync protocol.

### 6.3 Client flows
- **fetch**: `GET refs` → for each remote branch whose tip is not local: `commits/fetch`
  with `wants=[tip]`, `haves=[all local branch + remote-tracking tips]` → collect blob ids of
  returned commits not present locally → `objects/download` in chunks of ≤ 2 000 ids, up to
  4 concurrent requests → verify & store blobs → store commits (only after all their blobs
  are stored) → update `refs/remotes/origin/*` atomically. Interrupted fetch leaves no ref
  pointing at an incomplete commit.
- **pull** = fetch + merge `origin/<current branch>` (fast-forward when possible).
- **push**: `GET refs` → `expectedHead = remote tip` (null if branch absent). If
  `expectedHead` is non-null and not an ancestor of local HEAD (or unknown locally) → reject
  locally: "fetch/pull first". Commits to send = ancestors of HEAD not reachable from
  `expectedHead` (both parents), confirmed via `commits/missing`. Blobs = all blob ids of
  those commits → `objects/missing` → upload missing via `objects/upload` (chunks ≤ 64 MiB
  uncompressed) → `POST /push`. On success update `refs/remotes/origin/<branch>`.
- **sync** (`fr sync [--json]`, Phase I1) = pull + push of the current branch with the same flows:
  fetch → merge `origin/<branch>` → push if the remote tip is not HEAD. A merge conflict stops before
  the push (lists paths, exit 1). Detached HEAD / no remote → refuse. Push rejections (403
  `rule_violation`, `task_branch_only`, `path_forbidden`) print the code, rule names/paths and the
  server message plus a hint. `--json`: `{"pulled","pushed","branch","head"}`; all other text goes to stderr.
- **whoami** (`fr whoami [--json]`): local part (server, repository, credential source: `task` / `env` /
  `stored`; never the secret) then `GET /api/auth/self` + handshake permissions; offline or 401 → local
  part, error and hint on stderr, exit 1.
- **doctor** (`fr doctor [--json]`): checks `repository`, `integrity` (fsck), `locks`, `remote`,
  `credentials`, `server` (`/api/auth/config`), `clock` (server `Date` skew > 5 min = warn), `auth`
  (`/api/auth/self`), `access` (handshake), `upstream` (local refs only) and `task`, each `ok|warn|fail`
  with a hint; exit 1 if any fails. No remote configured is a `warn`, the network checks are then skipped.
- **task** (`fr task start|status|finish`, Phase I3): `start` needs a clean tree, calls
  `POST /task-tokens` with the user's credentials, stores the token in `.fullrepo/task.json`
  (mode 0600, with taskRef, tokenId, branch, expiresAt, previousBranch, server, repository, email;
  never in `remote.json`), fetches and checks out `ai/<taskRef>`. While `task.json` exists (and matches
  the remote), `credential_for` returns the task token for every remote command (fetch, pull, push,
  sync, tag, whoami, doctor). `finish -m` syncs unpushed task-branch commits, `POST
  /task-tokens/{id}/finish` with the task token, deletes `task.json`, switches back to
  `previousBranch` and prints the report link `<server>/<repo>/docs/<pageId>`; `finish --forget` only
  deletes the local file (expired/revoked token). `status` shows `task.json` plus
  `GET /tasks/{taskRef}` counts.
- **clone `<url> <repoKey> [dir]`**: init, write remote.json, fetch, checkout default
  branch. If `dir` exists and is non-empty → refuse. On failure remove the partially created
  directory (only if clone created it).
- **releases** (`clone/pull --release`, `revert --release`): use the release
  endpoints (`/api/repositories/{repoKey}/releases/latest|{version}`), then fetch the
  snapshot commit via the sync endpoints and checkout detached.

Retries: idempotent requests (GET, missing, download, fetch) retry up to 3× with backoff on
connection errors / 5xx. `upload` is idempotent too (content-addressed). `push` is never
retried automatically.

### 6.4 Credentials & login
Identity is Keycloak SSO (realm `iso`); the server only trusts its tokens (`contract-tests/API.md` section 2).
`fr login [server]` runs the OAuth 2.0 Device Authorization Grant (RFC 8628) against the public client `fullrepo-cli`:
`GET /api/auth/config` (unauthenticated) gives the issuer and endpoints; the CLI prints the verification URL and user
code (and opens the browser unless `--no-browser`), polls the token endpoint (`authorization_pending`, `slow_down`,
`access_denied`, `expired_token` handled), then uses the short-lived Keycloak access token once: `GET /api/auth/self`
for the email and `POST /api/auth/tokens` to mint a personal access token (`fr-cli@<host>`). The PAT is validated with
`GET /api/auth/self` (Basic) and stored; every other command keeps using it over HTTP Basic, so nothing in the CLI
deals with token renewal. `fr logout [server]` revokes the stored PAT (`DELETE /api/auth/tokens/{id}`, authenticated
by the PAT itself) and deletes the local credential even if the server is unreachable (warning printed). Without a
server argument both commands use the base URL of the repository's remote. Token storage: OS keychain via the `keyring` crate, service
`fullrepo`, account `<normalized server url>|<email>`; non-secret metadata (server, email,
userUid) in `~/.fullrepo/credentials.json` (0600). If the keychain is unavailable, fall back
to storing the token in that file (0600) and print a warning once. `FULLREPO_TOKEN` +
`FULLREPO_EMAIL` env vars override (CI use: create a PAT in the web UI or via `fr login` once). Tokens never printed or logged.

---

### 6.5 Protected paths and local access cache

The repository owner or a caller with manage permission can list, create, and delete path rules
under `/api/repositories/{repoKey}/path-rules`. See `contract-tests/API.md` §4.2.1 for the wire shapes
and matching rules. Path rules control writes. They apply to owners and can only narrow repository
push access. A token's rules can further narrow the user's effective path access.

The server loads its own rule rows inside the repository write transaction. Every new commit in a
push is checked against its first parent (against an empty tree for a root commit). A push that
advances an existing branch also checks the change from its old head to its new head. Web commits,
branch merges, and PR merges enforce the caller's policy on changes to the target. Rebase checks
each replayed commit. A move checks the deletion and addition independently.

Clone, fetch, and pull (including release variants) request `GET /path-rules/effective` with the
same credentials as sync. The result is written atomically to untracked `.fullrepo/access.json`:

```json
{"default":"write","rules":[{"path":"infra/","access":"read"}]}
```

A 404 from an older server drops any cached policy. Other refresh errors warn and retain the last
cache. A missing cache defaults to `write` with an empty rule list. `fr commit` checks staged
additions, modifications and deletions against the cache before writing a commit. An edit to the
cache affects the local check only. `fr access --json` reports the cached policy, and
`fr access <repo-relative-path> --json` returns `{"path":"…","access":"read|write"}`.

---

## 7. Testing requirements
- Unit tests per module; integration tests in `crates/*/tests/` driving real temp dirs
  (`tempfile`) and, for the CLI, the real binary (`assert_cmd`).
- Property tests (`proptest`) for: path validation, pack encode/decode round-trip and
  corruption detection, three-way merge laws (merge(b,x,x)=x, merge(b,b,y)=y, merge(b,x,b)=x).
- Golden merge vectors (§5.5).
- Server: tests for every sync endpoint incl. non-fast-forward race, corrupt pack, path
  traversal rejection, missing blobs/parents.
- `cargo clippy --all-targets -- -D warnings` and `cargo fmt --check` clean.


The Rust server integration tests use disposable schemas and blob directories in
`postgres://fullrepo_user@localhost:55432/fullrepo_rs_test`. Start the Docker-backed
test database with `bash cli/e2e/run.sh` from the project root. The E2E and remote
benchmark runners share the `fullrepo-test-pg` container and each creates its own
schema.

The Rust pack fixture lives at `crates/fullrepo-server/tests/fixtures/known.pack.hex`.

---

## Decisions (server)

Server-side decisions for §6 (`crates/fullrepo-server/src/sync.rs`). Additive only; nothing above changed.

1. **Error statuses / codes** (all bodies `{"error":…,"message":…}` + listed extras, `Content-Type: application/json`):
   - 400 `invalid_request` (malformed JSON, bad id format, >10 000 ids, empty `wants`, `limit < 1`),
     400 `invalid_branch`.
   - 401 `unauthorized`: missing/invalid credentials, rejected by the auth layer before the handler runs.
   - 403 `permission_denied` (incl. a PAT without permission for the repo).
     Also 403 when pushing to the default branch while release mode is on.
   - 404 `repository_not_found`; 404 `object_not_found` + `missing:[…]` (download);
     404 `commit_not_found` + `missing:[…]` (a `wants` id unknown to the server).
   - 409 `non_fast_forward` + `currentHead` (id or `null` if the branch does not exist).
   - 422 `corrupt_pack` + `reason` ∈ `bad_magic|truncated|hash_mismatch|object_too_large|trailing_bytes|bad_compression`;
     422 `invalid_commit` + `commit`; 422 `invalid_path` + `commit`,`path`; 422 `missing_objects` + `missing`;
     422 `missing_parents` + `missing`.
   - 500 `storage_error` + `missing` (DB row exists but blob file is gone), 500 `internal_error`.
2. **Ids.** Blob ids must be 64 lowercase hex everywhere (else 400). Commit ids: `[0-9A-Za-z_-]{1,128}` (UUID /
   32-hex ids are valid). The server does **not** recompute commit ids.
3. **Duplicates in id lists** are removed (first occurrence kept): `missing` answers and download packs list each
   id once, in request order.
4. **`/commits/fetch` response** is `{"commits":[…],"truncated":false}`. With `limit`, the server returns the first
   `limit` commits of the ancestors-first order — always closed under ancestry — and `truncated:true`; the
   client stores them and repeats the request with those ids added to `haves`. Unknown `haves` are ignored.
   Order is deterministic: DFS post-order from `wants` in request order, `parent` before `mergeParent`.
   `files` keys come sorted; clients must not depend on key order.
   Every field of §2.3 is present; absent values are `null`.
5. **`/push` check order**: 409 stale `expectedHead` → 422 `invalid_commit`/`invalid_path` → 422 `missing_objects`
   → 422 `missing_parents` (parent must be on the server or *earlier* in `commits`) → 409 (`newHead` unknown or not
   a descendant of `expectedHead`; `newHead == expectedHead` is accepted as a no-op). Duplicate ids within
   `commits` → 422 `invalid_commit`. Commits already on the server are skipped (idempotent); a commit with
   `branch: null` is stored with the pushed branch name. Field limits (DB columns): `message` ≤ 2000 chars and no
   NUL, `timestamp` ≤ 64, `authorUid` ≤ 255, `branch` ≤ 255 → else 422 `invalid_commit`. Branch names follow §3.
6. **Locking.** Every push locks the repository row, then the branch row (`SELECT … FOR UPDATE`), so
   pushes to one repository are serialized — including two pushes creating the same new branch.
7. **Upload.** The whole pack is decoded into staging files and every object verified before anything is stored;
   `stored` = blobs newly created by this request, `alreadyPresent` = `count - stored` (includes duplicates within
   the pack and blobs uploaded concurrently by someone else). Concurrent uploads of the same blob are safe. On a
   corrupt large pack the server may stop reading the body early (the client may then see a reset instead of
   the 422 body).
8. **Pack fixture.** `crates/fullrepo-server/tests/fixtures/known.pack.hex` is the *decompressed* pack for the objects
   `"hello\n"` and `""` (in that order): lowercase hex, whitespace/newlines between fields to be ignored.

---

## Decisions (remote)

Choices made by `fullrepo-remote` where §6 left room; the server must be compatible with them.

- **HTTP stack:** blocking `ureq` 2 + rustls (no async runtime → no start-up cost, small
  dependency tree; std threads give the 4-way download parallelism). Redirects are **not**
  followed (they would turn POSTs into GETs and could carry Basic credentials to another
  host); a 3xx is reported as an error. Proxy env vars are honoured. Timeouts: connect
  15 s, socket inactivity 120 s (no whole-transfer timeout, so large packs work).
- **Pack:** the encoder writes a single zstd frame with the zstd content checksum enabled.
  The decoder accepts any valid zstd stream (concatenated frames too) but nothing after it.
  An entry reader only reports EOF after its SHA-256 matched, otherwise it returns an
  `InvalidData` error, so a store that writes "until EOF" can never commit a corrupt blob.
  Objects of a bad pack that were *fully verified before* the bad one may remain stored
  (they are valid content-addressed blobs, unreferenced until a later fetch succeeds).
- **Download contract:** a download response must contain exactly the requested ids (count
  equal, no extras, no duplicates); the client rejects anything else. Retried on transport
  errors/5xx (whole chunk); hash mismatches and protocol violations are never retried.
- **Upload:** pack is spooled (memory ≤ 8 MiB, then a temp file) so it can be sent with a
  `Content-Length` and replayed on retry. The response must satisfy
  `stored + alreadyPresent == count`.
- **Fetch:** one `commits/fetch` call with all wanted remote tips at once (equivalent to one
  call per branch, fewer round trips); `limit` is not used. The client re-sorts commits
  topologically itself and requires a closed history (every parent returned or already
  local) before storing anything. Remote branch names that fail the §3 branch-name rules
  are skipped (reported), never written as ref files. Remote-tracking refs of branches
  deleted on the server are not pruned (out of scope).
- **Commit ids** are validated strings `[A-Za-z0-9-]{1,128}` (canonical hex ids and server UUIDs),
  so they are always safe as file names and URL segments. The client never recomputes or
  rejects an id because it does not match the canonical hash.
- **Push:** a remote tip that is unknown locally, or not an ancestor of the pushed head, is
  rejected locally (`NonFastForward{local: true}`) before any upload. Pushing a head equal
  to the remote tip is "up to date" (no request besides `GET refs`). The server's
  `newHead` must echo the pushed head.
- **Clone:** on failure, a directory created by the clone (including created parents) is
  removed; a pre-existing empty directory is emptied again. Default branch = `defaultBranch`
  from `/refs`, else `main`.
- **Credentials file** `~/.fullrepo/credentials.json`:
  `{"version":1,"servers":[{"server","email","userUid","tokenStorage":"keyring"|"file","token"?}]}`,
  one entry per normalized server. URL normalization: lowercase scheme
  and host, drop default port, strip trailing `/`, path case kept; query/fragment/userinfo
  rejected. Env override requires **both** `FULLREPO_TOKEN` and `FULLREPO_EMAIL`; only one
  set is an error. Lookup order: env → own store. A keychain
  entry recorded in the file but missing from the keychain is an error ("log in again").
- **Error bodies:** `{"error": code, "message": text}`. 422 and
  404 `object_not_found` map to `MissingObjects{code, missing}`.
- **Integration with fullrepo-core** (follow-up): `fullrepo-remote` depends on `fullrepo-core` and
  reuses its `ObjectId` (lowercase hex only, like the server), `Commit` (as `RemoteCommit`),
  `validate_repo_path` and `validate_branch_name`. `CommitId` remains a remote-side newtype,
  validated with core's `valid_commit_id_syntax` (`[A-Za-z0-9_-]{1,128}`, same as the server).
  Every commit received from a server passes `validate_commit` (id + parent ids + paths)
  before it is stored. `CoreRepo<'_>` / `LockedRepo` implement `LocalObjects` for a
  `fullrepo_core::Repository` and require the `.fullrepo/index.lock` guard.
- `commits/fetch` answers with `truncated: true` are continued: the batch (closed under
  ancestry) is stored, its tips are added to `haves`, and the request is repeated.
  404 `commit_not_found` maps to `MissingObjects` like `object_not_found`.
- **CLI**: `clone <url> <repoKey> [dir]` defaults `dir` to `<repoKey>` (git-like). `pull --branch <b>` merges
  `origin/<b>` when `<b>` is checked out; for another branch it only fast-forwards the ref
  (refuses if diverged). `clone/pull --release` and `revert --release` check out the
  snapshot detached. `login` is the device flow (§6.4). `FULLREPO_NO_KEYRING=1` disables the OS keychain (token in
  `~/.fullrepo/credentials.json`, 0600) — used by the e2e tests.
- Server behaviour seen in the e2e run: an unknown release version used to answer **500**
  (`RUNTIME_ERROR`), which the client retried like any 5xx; fixed on the server to **404**
  `RELEASE_NOT_FOUND` (`ReleaseNotFoundException`, test `V1CompatibilityTest`). Unchanged
  by design: disabling release mode deletes all releases; pushes to the default branch are
  403 while release mode is on.

---

## Decisions (perf)

- **Upload durability:** the server verifies a complete pack in staging before publishing
  any object. Publication uses atomic renames and a synchronous filesystem volume barrier
  when available. The fallback explicitly syncs file data and directory entries. On macOS
  the native fallback issues one hardware-cache flush after syncing the pack's files and
  directories. Blob rows are inserted in batches of at most 1,000 within one transaction,
  after storage reports success. The repository lock protects publication from competing
  uploads, pushes, and GC. Already-present objects count toward the acknowledgement.
- **Push:** blob checks use set-based hash lookups. On PostgreSQL, the server writes the
  complete snapshot as `jsonb` in the commit insert. Common fast-forwards can be proven from the push batch and its
  expected head. Other ancestry checks traverse the stored graph and both parent links.
- **Parallel uploads:** the CLI sends up to four packs at a time by default.
  `FULLREPO_UPLOAD_JOBS` accepts an unsigned integer clamped to 1–16. Packs have at most 10,000
  objects and retain the existing byte limit. If a pack fails, the CLI returns the earliest
  failed pack in input order and does not submit `/push`.
- **Upload admission:** each server instance accepts at most eight simultaneous uploads
  per authenticated user across repositories. Excess uploads return HTTP 429 with
  `error: "too_many_concurrent_uploads"`. The CLI retries uploads on 429 with exponential
  backoff, rewinding the same pack for each attempt.
- **Blob GC:** opt in with `fullrepo.gc.enabled=true`. The default grace period is
  `fullrepo.gc.grace-period=24h`, and the default interval is `fullrepo.gc.interval=1h`.
  The collector considers every stored commit snapshot, including commits unreachable from
  current refs, and protects recent uploads and reuploads. It removes orphan rows under
  the push lock and queues file deletion in the same transaction. Cleanup rechecks for
  reuploads under the lock. A push that loses an old orphan between negotiation and push
  returns a missing-object error.
