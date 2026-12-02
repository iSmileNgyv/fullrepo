# FullRepo server HTTP API

The contract of `fullrepo-server`, verified by the black-box suite in this directory
(`contract-tests/tests/*.rs`, run with `./run.sh`). Sync protocol details: `cli/DESIGN.md` section 6.

Contents: 1 conventions - 2 authentication and permissions - 3 errors - 4 endpoints - 5 response shapes -
6 cross-cutting behaviour - 7 running the tests.

---

## 1. Conventions

* Base URL: `{base}` (e.g. `http://127.0.0.1:8081`). JSON is UTF-8 `application/json` unless stated.
* Repository key `{repoKey}`: `^[a-zA-Z0-9_-]+$`, derived from the repository *name* on creation: lower-cased, runs of
  `_`/`-` collapsed to one `-` (`Foo_Bar-1` -> `foo-bar-1`). Lookups use the exact stored key. Keys are globally
  unique. Names: 3..100 chars of `[a-zA-Z0-9_-]`.
* **Blob id**: 64 lowercase hex = SHA-256 of the raw bytes. **Commit id**: `^[0-9A-Za-z_-]{1,128}$` (client commits
  use the 64-hex canonical hash, server-created commits a 32-hex UUID). The server never recomputes a commit id.
* **Ref**: a branch name, tag name or commit id. Resolution order: commit id, branch, tag.
* **Branch name** (max 255): `^[A-Za-z0-9._/-]+$`, no `..` or `//`, must not start with `-` or `/`, must not end with
  `/` or `.lock`. Slashes are allowed (`feature/x`); in a URL they may be sent plain or as `%2F`.
* **Repo-relative file path**: not empty, no NUL, no `\`, not starting with `/`, no drive prefix, no empty component,
  no component `.` or `..`, no component equal (case-insensitive) to `.fullrepo` or `.git`.
* **Dates** (`createdAt`, `updatedAt`, `expiresAt`, `lastUsedAt`, `closedAt`, `mergedAt`): RFC 3339 UTC with
  milliseconds, `2026-11-22T23:56:38.700Z`. Commit `timestamp`s are strings stored as the client sent them
  (<= 64 chars); clients and server-created commits use the same format.
* Nulls are written, never omitted. Each response has exactly the key set given in section 5.
* Unknown request fields are ignored.
* Creating a resource answers **201**; reads and updates **200**; deletes **204** (branch delete answers 200 with
  the deleted branch).

## 2. Authentication and permissions

| Mode | Header | Notes |
|---|---|---|
| JWT bearer | `Authorization: Bearer <accessToken>` | HS256; claims `sub`=email, `userId`, `userUid`, `iat`, `exp` (15 minutes). Invalid or expired -> 401 `unauthorized`. |
| Basic email:PAT | `Authorization: Basic base64(email:fr_...)` | The password must be a personal access token (`fr_` + 43 URL-safe base64 chars); the account password is rejected. Revoked/expired/unknown -> 401. `tokenPrefix` = first 10 chars; tokens are stored hashed; `lastUsedAt` is updated on use. |
| none | - | Only `POST /api/auth/register`, `/login`, `/refresh` and CORS preflight. |

* Missing or bad credentials anywhere else: 401 `unauthorized`.
* `GET /api/auth/self` returns `tokenId` = the PAT id for Basic auth, `null` for a JWT.
* Refresh tokens: opaque 43-char string, single use (rotated on every refresh), valid 7 days.
* Emails are case-insensitive (stored lower-case).

### Permission resolution

For a repository: 404 `repository_not_found` first if the key does not exist. Then:

1. **PAT caller**: token permission row for this repository -> those flags (`source: TOKEN_OVERRIDE`); else the
   owner -> full rights (`OWNER`); else 403 `permission_denied`.
2. **JWT caller**: owner -> full rights (`OWNER`); else the user's repository permission row (`USER_REPO`); else 403.

Flags: `canRead canPull canPush canCreateBranch canDeleteBranch canMerge canCreateTag canDeleteTag canManageRepo canBypassTaskPolicy`.
A token permission can never grant a flag the user lacks (400). A missing flag -> 403 `permission_denied`.

## 3. Errors

Every error is JSON:

```json
{"error": "branch_not_found", "message": "Branch not found: nope"}
```

Some errors add fields (listed below). Clients branch on the status and `error`; `message` is human text.

| Status | `error` | Extras | When |
|---|---|---|---|
| 400 | `invalid_request` | - | malformed JSON, missing/invalid fields, bad branch/ref/path/id, bad repository key, invalid state transitions |
| 400 | `invalid_branch` | - | sync push: branch violates the name rules |
| 401 | `unauthorized` | - | missing/invalid credentials |
| 401 | `invalid_credentials` | - | login, refresh, and register of an existing email; message `Invalid email or password` |
| 403 | `permission_denied` | - | missing permission; default-branch protection in release mode |
| 403 | `cors_rejected` | - | request from an origin not in the CORS list |
| 404 | `not_found` | - | unknown route, unknown blob |
| 404 | `repository_not_found`, `branch_not_found`, `ref_not_found`, `file_not_found`, `pull_request_not_found`, `release_not_found`, `tag_not_found` | - | |
| 404 | `commit_not_found` | `missing:[ids]` (sync fetch) | |
| 404 | `object_not_found` | `missing:[ids]` | sync download of unknown blobs |
| 405 | `method_not_allowed` | - | |
| 409 | `repository_already_exists`, `branch_already_exists`, `release_already_exists`, `tag_already_exists` | - | |
| 409 | `branch_operation_failed` | - | delete of the default branch; operations on a branch without commits |
| 409 | `merge_conflict` | `conflicts:[…]` (+ `conflictingCommit` for rebase) | |
| 409 | `branch_head_mismatch` | `currentHead`, `expectedParentCommit` | server-side commit on a moved branch |
| 409 | `non_fast_forward` | `currentHead` | sync push |
| 413 | `payload_too_large` | - | |
| 415 | `unsupported_media_type` | - | JSON body without `Content-Type: application/json` |
| 422 | `corrupt_pack` | `reason` | sync upload |
| 422 | `invalid_commit` | `commit` | sync push |
| 422 | `invalid_path` | `commit`, `path` | sync push |
| 422 | `missing_objects`, `missing_parents` | `missing:[ids]` | sync push |
| 429 | `rate_limit_exceeded` | - | auth rate limits (6.2) |
| 429 | `too_many_concurrent_uploads` | - | sync upload admission (6.2) |
| 500 | `internal_error`, `storage_error` | `missing` (storage) | |
| 502 | `integration_error` | - | task integration call failed |

## 4. Endpoints

Legend: **Perm** = required repository permission (`read`, `push`, `manage`, `merge`, `createBranch`, `deleteBranch`,
`createTag`, `deleteTag`; `-` = authenticated only). `{*x}` captures the rest of the path including slashes.
Literal routes win over catch-alls (e.g. `/branches/merge/analyze`).

### 4.1 Auth - `/api/auth`

| Method & path | Request | Success |
|---|---|---|
| `POST /register` | `{email (valid, <=255), password (6..255), displayName? (<=255)}` | 200 LoginResponse |
| `POST /login` | `{email, password}` | 200 LoginResponse |
| `POST /refresh` | `{refreshToken}` | 200 LoginResponse (rotated) |
| `GET /self` | - | 200 Self |
| `POST /tokens` | `{tokenName (3..100), expiresInDays? (1..3650; absent = never expires)}` | 200 TokenResponse (`rawToken` only here) |
| `GET /tokens` | - | 200 [TokenSummary], newest first |
| `DELETE /tokens/{tokenId}` | - | 204, idempotent; another user's token -> 400 |
| `GET /tokens/{tokenId}/permissions` | - | 200 [TokenPermission] |
| `PUT /tokens/{tokenId}/permissions/{repoKey}` | all 10 flags | 200 TokenPermission (upsert) |
| `DELETE /tokens/{tokenId}/permissions/{repoKey}` | - | 204, idempotent |

### 4.2 Repositories - `/api/repositories`

| Method & path | Perm | Request | Success |
|---|---|---|---|
| `GET /` | - | - | 200 [RepositoryInfo]: owned repositories and those with a permission row |
| `POST /` | - | `{name, description? (<=500), privateRepo?=true, defaultBranch?="main", releaseEnabled?=false}` | 201 RepositoryCreated |
| `GET /{repoKey}/info` | read | - | 200 RepositoryInfo |
| `PUT /{repoKey}` | manage | `{name?, description?, defaultBranch?, privateRepo?}` | 200 RepositoryInfo; the key never changes |
| `DELETE /{repoKey}` | manage | - | 204; removes commits, blobs, branches, tags, PRs, releases, permissions |
| `GET /{repoKey}/settings` | manage | - | 200 Settings |
| `PUT /{repoKey}/settings` | manage | any of `releaseEnabled, taskRequired, autoIncrement, enforceSemanticVersioning` | 200 Settings; changing `releaseEnabled` deletes all releases |
| `POST /{repoKey}/handshake` | any permission row | - | 200 Handshake |
| `GET /{repoKey}/permissions/effective` | any permission row | - | 200 EffectivePermission |
| `GET /{repoKey}/permissions` | manage | - | 200 [RepoPermission], owner first |
| `PUT /{repoKey}/permissions` | manage | `{userEmail? \| userUid?, 10 flags}` | 200 RepoPermission |
| `DELETE /{repoKey}/permissions?userEmail=&userUid=` | manage | - | 204, idempotent |

### 4.3 Browsing (perm `read`)

| Method & path | Success |
|---|---|
| `GET /{repoKey}/tree?ref=&path=` | 200 Tree (default: default branch, root). Unknown path -> empty `entries`; a file path -> that single entry |
| `GET /{repoKey}/commits?branch=&limit=100&fromCommit=` | 200 CommitHistory, newest first along `parent`; `fromCommit` inclusive |
| `GET /{repoKey}/commits/{ref}` | 200 CommitSnapshot (with `fileEntries`) |
| `GET /{repoKey}/blobs/{hash}` | 200 raw bytes, `application/octet-stream` |
| `GET /{repoKey}/content/{*path}?ref=` | 200 raw bytes, headers `X-Fullrepo-Commit` and `X-Fullrepo-Blob` |
| `GET /{repoKey}/history/{*path}?ref=&limit=100` | 200 FileHistory: commits along `parent` that changed the file |
| `GET /{repoKey}/blame/{*path}?ref=` | 200 Blame: every line attributed to the commit that last changed it |
| `GET /{repoKey}/compare?base=&head=&patch=false&ignoreWhitespace=false` | 200 Diff |
| `GET /{repoKey}/commits/{id}/diff?patch=&ignoreWhitespace=` | 200 Diff against `parent` (root commit: `baseCommitId:null`, every file ADDED) |

Diff: `changeType` is `ADDED | MODIFIED | DELETED`, files sorted by path. A file is `binary` when either side contains a
NUL byte in its first 8000 bytes; binary files have null line counts and patch. Text files always have
`linesAdded/linesDeleted/totalChanges`; `patch` (lines prefixed ` `, `+`, `-`) only with `patch=true`.
Line counts ignore a trailing newline. Unknown refs -> 404 `ref_not_found`; a branch without commits -> 409.

### 4.4 Sync protocol - `/api/repositories/{repoKey}/sync`

Used by the CLI for clone, fetch, pull and push (DESIGN section 6).

| Method & path | Perm | Request | Success |
|---|---|---|---|
| `GET /refs` | read | - | 200 Refs |
| `POST /objects/missing` | read | `{"hashes":[…]}` (<= 10 000) | 200 `{"missing":[…]}` in request order, de-duplicated |
| `POST /objects/upload` | push | zstd-compressed pack, `Content-Type: application/x-fullrepo-pack` | 200 `{"stored":N,"alreadyPresent":M}` |
| `POST /objects/download` | read | `{"hashes":[…]}` | 200 zstd-compressed pack, objects in request order |
| `POST /commits/missing` | read | `{"ids":[…]}` | 200 `{"missing":[…]}` |
| `POST /commits/fetch` | read | `{"wants":[…] (non-empty), "haves":[…]?, "limit":N?}` | 200 `{"commits":[Commit…],"truncated":bool}` |
| `POST /push` | push | `{"branch","expectedHead":id\|null,"newHead":id,"commits":[Commit…]}` | 200 `{"branch","oldHead","newHead"}` |

**Pack**: one zstd frame containing `"FRP1" | count u32be | count x (sha256 32 bytes | len u64be | data)`. Every hash and
the count are verified; a bad pack (`reason`: `bad_magic, truncated, hash_mismatch, object_too_large, trailing_bytes,
bad_compression`) stores nothing.

**Fetch**: commits reachable from `wants` (via `parent` and `mergeParent`) minus those reachable from `haves`,
ancestors first. With `limit` the first `limit` commits are returned with `truncated:true`; the client adds them to
`haves` and repeats.

**Push**: `expectedHead` null means the branch must not exist; `newHead == expectedHead` is a no-op; commits already
stored are skipped. Check order: 400 branch/ids -> 403 protection -> 409 stale head -> 422 invalid_commit/invalid_path ->
422 missing_objects -> 422 missing_parents -> 409 newHead unknown or not a descendant. Nothing is stored on error.

### 4.5 Branches and server-side commits - `/api/repositories/{repoKey}`

| Method & path | Perm | Request | Success |
|---|---|---|---|
| `GET /branches` | read | - | 200 BranchList |
| `GET /branches/{*name}` | read | - | 200 Branch |
| `POST /branches` | createBranch | `{branchName, from?}`; `from` = any ref, default = head of the default branch | 201 BranchOperation; unknown `from` -> 404 `ref_not_found` |
| `DELETE /branches/{*name}` | deleteBranch | - | 200 BranchOperation; default branch -> 409 |
| `GET /branches/merge/analyze?sourceBranch=&targetBranch=` | read | target defaults to the default branch | 200 MergeAnalysis |
| `POST /branches/merge` | merge | `{sourceBranch, targetBranch?, message? (<=500), strategy?, autoResolve?=false, dryRun?=false}` | 200 BranchOperation |
| `POST /commits` | push | `{branch, expectedParentCommit (null = branch must be empty), message (<=10000), author?, changes:[{path, action:"upsert"\|"delete", content (base64)}]}` (1..5000 unique changes) | 201 `{id, parent, branch, message, authorUid, timestamp, headCommitId, fileCount, changes:[{path, action, blobHash}]}` |
| `POST /tags/{*name}` | createTag | `{commitId, message?}` | 201 |
| `DELETE /tags/{*name}` | deleteTag | - | 204 |

Merge strategies: `no-ff` (default, also `merge`), `fast-forward`, `squash` (like `no-ff`), `rebase`. A source already
contained in the target -> "Already up-to-date", nothing changes. A merge commit has a 32-hex id, `parent` = target head,
`mergeParent` = source head, `authorUid` = caller, message = request message or `Merge branch 'S' into 'T'`. Content
uses the per-file three-way rules with line-level merging; conflicts without `autoResolve` -> 409 `merge_conflict` and
nothing changes; with `autoResolve` the target side wins. `rebase` replays the source's first-parent commits that are
not in the target as new linear commits (or fast-forwards). `dryRun:true` reports `{dryRun, mergeable, conflicts, result}`
and writes nothing. `POST /commits` is atomic under the repository lock; a moved branch -> 409 `branch_head_mismatch`.

### 4.6 Pull requests - `/api/repositories/{repoKey}/pull-requests` (perm `read`, merge needs `merge`)

| Method & path | Request | Success |
|---|---|---|
| `POST /` | `{title (<=200), description? (<=4000), sourceBranch, targetBranch? (default branch)}` | 201 PullRequest `OPEN`; same/unknown branch or an open PR for the pair -> 400 |
| `GET /?status=` | `OPEN\|CLOSED\|MERGED` (case-insensitive), blank = all | 200 PullRequestList, newest first |
| `GET /{id}` | - | 200 PullRequest |
| `PUT /{id}` | `{title?, description?, targetBranch?}` | 200; only OPEN |
| `POST /{id}/close` | - | 200 `CLOSED`; idempotent; MERGED -> 400 |
| `POST /{id}/reopen` | - | 200 `OPEN`; only CLOSED |
| `POST /{id}/merge` | `{message?, strategy?, autoResolve?, dryRun?}` | 200 `MERGED`; conflicts -> 409, the PR stays OPEN |
| `GET /{id}/analysis` | - | 200 MergeAnalysis |

### 4.7 Releases - `/api/repositories/{repoKey}/releases` (read; create needs `push`)

| Method & path | Request | Success |
|---|---|---|
| `GET /` | - | 200 [Release], newest first |
| `GET /latest` | - | 200 Release |
| `GET /{version}` | - | 200 Release |
| `GET /recommend?jiraIssues=A-1,B-2` | - | 200 Recommend |
| `POST /` | `{version?, versionType?: MAJOR\|MINOR\|PATCH, message?, jiraIssueKeys?:[…]}` | 201 Release |

Creating a release needs release mode and a commit on the default branch (else 400). The version is the given one or the
latest bumped by `versionType` (default `MINOR`, starting from `0.0.0`); `snapshotCommitId` = default-branch head. While
release mode is on, the default branch only changes through merges (direct pushes -> 403).

### 4.8 Task integrations - `/api/task-integrations`

`POST /`, `GET /`, `GET /{id}`, `PUT /{id}`, `DELETE /{id}`, `POST /{id}/fetch-tasks`: Jira/HTTP task-source configuration
used by releases (not repository-scoped).

## 5. Response shapes

```
LoginResponse       {accessToken, refreshToken, email, userUid}
Self                {userId, userUid, email, tokenId|null}
TokenResponse       {id, tokenName, rawToken, tokenPrefix, expiresAt|null, createdAt, lastUsedAt|null, revoked}
TokenSummary        {id, tokenName, tokenPrefix, expiresAt|null, createdAt, lastUsedAt|null, revoked}
TokenPermission     {repoKey, <10 flags>}
Permissions         {<10 flags>}
RepoPermission      {repoKey, userUid, userEmail, owner, <10 flags>}
EffectivePermission {source: OWNER|USER_REPO|TOKEN_OVERRIDE, tokenId|null, permissions:Permissions}
RepositoryInfo      {id, key, name, description|null, privateRepo, defaultBranch, releaseEnabled, ownerUid, createdAt, updatedAt|null}
RepositoryCreated   {id, key, name, description|null, privateRepo, defaultBranch, releaseEnabled, ownerUid, createdAt}
Settings            {releaseEnabled, taskRequired, autoIncrement, enforceSemanticVersioning}
Handshake           {user:{id, userUid, email}, repository:{id, repoKey, name, description|null, privateRepo, defaultBranch}, permissions:Permissions}
Refs                {branches:{name:commitId}, defaultBranch, tags:{name:commitId}}
Commit              {id, parent|null, mergeParent|null, message, timestamp, authorUid|null, branch|null, files:{path:blobId}}
CommitSnapshot      Commit + fileEntries:[{path, blobHash, url}]|null   (fileEntries only on GET /commits/{ref})
CommitHistory       {commits:[CommitSnapshot], hasMore}
Tree                {repoKey, ref, commitId|null, path, entries:[{name, path, type:DIR|FILE, blobHash|null, url|null}]}   dirs first, case-insensitive by name
Branch              {branchName, headCommitId|null, default, updatedAt, commitsAhead|null, commitsBehind|null}   ahead/behind vs the default branch
BranchList          {branches:[Branch], defaultBranch, totalCount}
BranchOperation     {message, branch:Branch, details|null}
MergeAnalysis       {canAutoMerge, canFastForward, mergeBase|null, commitsAhead, commitsBehind,
                     conflicts:[{filePath, baseBlob|null, targetBlob|null, sourceBlob|null, conflictType, description}],
                     filesChangedInSource, filesChangedInTarget, summary}
                     conflictType: MODIFIED_MODIFIED | DELETED_MODIFIED | MODIFIED_DELETED | ADDED_ADDED
Diff                {baseCommitId|null, headCommitId, baseCommitMessage|null, headCommitMessage|null, files:[FileDiff],
                     stats:{filesChanged, filesAdded, filesModified, filesDeleted, totalLinesAdded, totalLinesDeleted, totalChanges}, identical}
FileDiff            {oldPath|null, newPath|null, changeType, oldBlobHash|null, newBlobHash|null, linesAdded|null, linesDeleted|null, totalChanges|null, patch|null, binary}
FileHistory         {filePath, repoKey, totalCommits, commits:[{commitId, message, authorUid|null, timestamp, branch, changeType, oldPath, newPath, blobHash|null, linesAdded|null, linesDeleted|null, createdAt}], exists, currentBlobHash|null}
Blame               {filePath, repoKey, commitId, branch, totalLines, lines:[{lineNumber, commitId, commitMessage, authorUid|null, timestamp, content}], binary, uniqueCommits, uniqueAuthors}
PullRequest         {id, title, description|null, status, sourceBranch, targetBranch, sourceHeadCommitId|null, targetHeadCommitId|null,
                     mergeCommitId|null, createdBy, mergedBy|null, createdAt, updatedAt, closedAt|null, mergedAt|null}
PullRequestList     {pullRequests:[PullRequest], totalCount}
Release             {id, version, versionType|null, message|null, snapshotCommitId, createdBy|null, createdAt, tasks:[{jiraIssueKey, jiraIssueType, versionType}]}
Recommend           {currentVersion, recommendedVersion, versionType, reason, breakdown:{MAJOR, MINOR, PATCH}}
```

## 6. Cross-cutting behaviour

### 6.1 Security headers (every response)

```
X-Content-Type-Options: nosniff
X-Frame-Options: DENY
Content-Security-Policy: default-src 'self'; …; frame-ancestors 'none'; base-uri 'self'; form-action 'self'
Referrer-Policy: strict-origin-when-cross-origin
Permissions-Policy: geolocation=(), microphone=(), camera=(), …
Cache-Control: no-store, no-cache, must-revalidate, private
Pragma: no-cache
```

### 6.2 Rate limits

Per client IP (first `X-Forwarded-For` entry, else `X-Real-IP`, else the socket address), token buckets:
`POST /api/auth/login` 5/min, `/register` 3/hour, `/refresh` 10/min (configurable, `FULLREPO_RATE_LIMITS_*`).
Exhausted -> 429 `rate_limit_exceeded`. Sync uploads: at most 8 concurrent per user across repositories; the next one
gets 429 `too_many_concurrent_uploads`.

### 6.3 CORS

Allowed origins from `fullrepo.cors.allowed-origins` (default `http://localhost:3000,http://localhost:8080`), methods
`GET,POST,PUT,DELETE,PATCH,OPTIONS`, any headers, credentials allowed, max-age 3600, exposed headers
`Authorization, Content-Type, X-Total-Count`. Other origins -> 403 `cors_rejected`.

### 6.4 Concurrency

Writes lock the repository row, then the branch row, so pushes to one repository are serialised; of two pushes with the
same expected head exactly one succeeds. Blob uploads are content-addressed and idempotent.

## 7. Running the tests

```
contract-tests/run.sh                         # start cli/target/release/fullrepo-server, run, stop
SERVER_URL=http://127.0.0.1:9000 contract-tests/run.sh   # use a running server (nothing started or reset)
contract-tests/run.sh -- --test-threads=4 sync_          # extra args go to `cargo test --no-fail-fast`
```

Environment: `FULLREPO_BASE_URL` (set by `run.sh`), `FULLREPO_BLOB_DIR` (optional). Tests: `tests/common/mod.rs`
(client, factories, pack and commit builders, `assert_shape`), `auth.rs`, `repos.rs`, `browse.rs`, `sync.rs`,
`branches.rs`, `authoring.rs`, `pulls.rs`, `releases.rs`, `diff_history.rs`, `security.rs`, `regressions.rs`.
Every test creates its own user and repository, so tests run in parallel against one database.

`run.sh` starts the server with `FULLREPO_DATABASE_URL=postgres://fullrepo_user@localhost:55432/fullrepo_contract`,
`FULLREPO_PORT=<free port>` and `FULLREPO_BLOB_PATH=<temp dir>`. PostgreSQL is the Docker container `fullrepo-test-pg`
(started if absent); only the `public` schema of `fullrepo_contract` is ever dropped.
