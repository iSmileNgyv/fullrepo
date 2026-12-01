# AI Hub: push mirror to a Git remote (design note, not implemented)

Status: **not implemented**. FullRepo has no Git interoperability anywhere (server, CLI, or core);
the only mentions of `.git` are path-reservation rules. The server image
(`deploy/Dockerfile.server`) is `debian:bookworm-slim` with `ca-certificates` and `curl` only: no
`git` binary and no Git library in `cli/Cargo.lock`. Building a mirror is therefore a feature of its
own, not a thin layer over existing code.

## Why it is not a small job

| FullRepo | Git |
|---|---|
| Blob id = SHA-256 of raw bytes (`ObjectId`) | Blob id = SHA-1 of `blob <len>\0<bytes>` (or SHA-256 in experimental sha256 repos) |
| Commit = flat snapshot `{path -> blobHash}` (table `fullrepo_commits.files_json`) | Commit -> tree objects (nested, one per directory) -> blobs |
| Commit id = UUID (server-made) or SHA-256 of canonical JSON (CLI); fixed, never recomputed | Commit id = hash of the commit object including tree, parents, author/committer with timezone |
| Author = opaque `author_uid` string, timestamp = ISO-8601 millis | Author/committer = `name <email> unix-ts tz` |
| Branch = row in `fullrepo_branch_heads` | `refs/heads/*` |
| Tags = `fullrepo_tags` | `refs/tags/*` (lightweight; annotated needs tag objects) |
| Merge commit has `parent` + `mergeParent` | N parents, same order semantics (first = target) |
| File modes not tracked | Needs a mode per entry (`100644` assumed; no exec bit, no symlinks, no submodules) |

Mapping is deterministic and one-directional (FullRepo -> Git), so Git ids can be derived, but they
cannot be stored in the existing commit rows without breaking "never recompute or fix an id"
(`cli/DESIGN.md` 2.3), so they live in a side table.

## Required components

### 1. Storage (new migration `0003_repository_mirror.sql`)

```sql
CREATE TABLE fullrepo_repository_mirrors (
  repository_id    bigint PRIMARY KEY REFERENCES fullrepo_repositories(id) ON DELETE CASCADE,
  remote_url       text    NOT NULL,           -- https://github.com/org/repo.git (https only)
  token_encrypted  text    NOT NULL,           -- AES-256-GCM via integrations::MasterKey (iv||ct, base64)
  branch_filter    text,                       -- optional glob list, default all branches
  push_tags        boolean NOT NULL DEFAULT true,
  force            boolean NOT NULL DEFAULT false,
  enabled          boolean NOT NULL DEFAULT true,
  last_status      varchar(16),                -- idle|running|ok|failed
  last_error       text,
  last_started_at  timestamp, last_finished_at timestamp,
  last_pushed      jsonb                       -- {branch: gitSha}
);
CREATE TABLE fullrepo_git_commit_map (        -- FullRepo commit -> Git commit (+ tree cache)
  repository_id bigint, commit_id varchar(128), git_sha char(40), tree_sha char(40),
  PRIMARY KEY (repository_id, commit_id)
);
CREATE TABLE fullrepo_git_blob_map (          -- SHA-256 blob -> git blob sha, avoids rehashing
  repository_id bigint, blob_hash char(64), git_sha char(40),
  PRIMARY KEY (repository_id, blob_hash)
);
```

The master key already exists (`FULLREPO_SECURITY_MASTER_KEY`, used for task-integration
credentials). Reuse `integrations::MasterKey::{encrypt,decrypt}` (make them `pub(crate)`); never return
the token on reads (return `tokenSet: true`). Delete the three tables' rows in
`repositories::remove` next to the other per-repo tables.

### 2. Git object writer

Convert a snapshot into Git objects, bottom-up, memoising on `fullrepo_git_commit_map`:

1. For every blob in the snapshot: `sha1("blob {len}\0" + bytes)` (read via `files::read_blob`).
2. Group paths by directory, emit trees sorted by Git's byte order (directories compare as
   `name + "/"`), mode `100644`, entries `mode name\0<20-byte sha>`.
3. Commit object: `tree`, `parent` lines (parent, then mergeParent), `author`/`committer` =
   `{author_uid-or-"FullRepo"} <{author_uid}@fullrepo.invalid> {unix_ts} +0000`, blank line, message.
   Process commits in topological order (`Graph::topo_missing`) so parents are mapped first.
4. Pack the missing objects into a version-2 packfile (zlib, no deltas is valid) for the push.

Two options: (a) the `gix` crate (pure Rust object writing, pack writing, and HTTP transport) or
(b) shell out to `git` (add `git` to the Dockerfile, build a temporary bare repo per run with
`git hash-object -w --stdin-paths`, `git mktree`, `git commit-tree`, then `git push`). (b) is far
less code and uses a vetted transport; (a) avoids a runtime dependency. Recommendation: (b) first,
run as a subprocess with a hard timeout, a temp dir under `base_path/.mirror/<repo>`, and
`GIT_ASKPASS`/`http.extraHeader` carrying the token (never in argv or the remote URL, so it cannot
leak through `ps` or logs).

### 3. Push semantics

* Incremental: per branch, push only commits whose `git_commit_map` row is missing; first run seeds
  the full history.
* Fast-forward only by default (`force=false`): a rejected non-FF push marks the run `failed` with
  the remote message; AI Hub decides whether to set `force`. Use `--force-with-lease=<ref>:<last pushed sha>`
  when `force=true`, never plain `--force`.
* Branch deletions in FullRepo are not propagated unless `deleteMissing` is added explicitly.
* Rebase merges in AI Hub rewrite nothing on the target, so a mirror stays fast-forward; only squash/
  rewritten branches would need `force`.
* One run per repository at a time: take `lock(repo)` only to snapshot the branch heads, release it
  before the network push; guard re-entry with `last_status='running'` (compare-and-set update).
* Run in a `tokio::spawn`ed task; the HTTP trigger returns immediately.

### 4. API (v1 style, camelCase, errors via `ApiError`)

| Endpoint | Perm | Body / result |
|---|---|---|
| `PUT /api/repositories/{key}/mirror` | manage | `{remoteUrl, token?, branchFilter?, pushTags?, force?, enabled?}` -> 200 config without token (`tokenSet`). Validate `https://` scheme and host allow-list (SSRF: reject private/loopback IPs after DNS resolution; `github.com` by default). `token` omitted on update keeps the stored one. |
| `GET /api/repositories/{key}/mirror` | manage | config + status; 404 `MIRROR_NOT_CONFIGURED` |
| `DELETE /api/repositories/{key}/mirror` | manage | 204 |
| `POST /api/repositories/{key}/mirror/sync` | push | 202 `{status:"running"}`; 409 `MIRROR_BUSY` when running; optional `{branches:[...]}` |
| `GET /api/repositories/{key}/mirror/status` | read | `{status, lastError, lastStartedAt, lastFinishedAt, pushed:{branch: {commitId, gitSha}}, pending:{branch: n}}` |

Redact tokens from every error/log string before storing `last_error`. Optionally auto-sync after
`POST /commits` and merges by enqueueing a debounced run.

### 5. Tests

* Unit: tree/commit serialisation against known `git` output (golden SHAs from
  `git hash-object`/`git mktree` in a fixture), path ordering edge cases (`a`, `a.txt`, `a/b`).
* Integration (`cli/crates/fullrepo-server/tests/mirror.rs`): spin a local bare repo over `file://`
  (allow `file://` only under a test flag), push, then `git clone` + `git fsck` + compare the file
  tree; second sync pushes only new commits; non-FF rejection; token never appears in responses.
* Contract (`contract-tests/tests/mirror.rs`): config round-trip, permission matrix, 409 on busy.

### 6. Open questions for AI Hub

* Author identity: FullRepo has only `author_uid`; AI Hub should pass a real `name <email>` string in
  `author` (the new `POST /commits` stores it verbatim) so the mirror can split it.
* Executable bits / symlinks: not representable today; decide whether to add a mode to snapshots
  (a format change touching CLI and server) or accept `100644` everywhere.
* Large files: a blob >100 MB is rejected by GitHub; the mirror should fail that branch with a clear
  error rather than half-push.
